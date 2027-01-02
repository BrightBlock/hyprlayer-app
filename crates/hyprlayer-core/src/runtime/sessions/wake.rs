use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hyprlayer_models::{
    CommandCause, CutBy, ExitOutcome, GoalStatus, Harness, SessionEvent, WorkstreamStatus,
};
use serde_json::Value;
use tokio::task::JoinSet;

use crate::antigravity::stop_note::stop_unanswered;
use crate::error::Result;
use crate::pipeline::RESTART_PROMPT_NAME;
use crate::runtime::HyprlayerRuntime;
use crate::runtime::agent_control::resume::resume_after_restart;
use crate::runtime::goals::{GoalRunners, MAX_RESTART_RESUMES, OVERLAY_WAIT, resume_running};
use crate::runtime::shutdown::TrackedTask;
use crate::slash;
use crate::store::{Session, SessionLogEntry, utc_date};

use super::goal_loop::Watch;
use super::held::is_notice;
use super::service::{AppTurn, blocking};

const CONCURRENT_WAKES: usize = 2;
const CARRY_ON: &str = "Re-check what you were waiting on and carry on.";
const QUOTED_CHARS: usize = 80;
const STARTED_WAIT: Duration = Duration::from_secs(60);

struct Wake {
    session: Session,
    project_path: String,
    tasks: Vec<String>,
    carry_on: bool,
    was_stopped: bool,
    chat_ends: Option<String>,
}

enum Checked {
    Wake(Box<Wake>),
    Stopped(String),
    Skip,
}

pub(crate) fn spawn_after_restart(
    runners: Arc<GoalRunners>,
    runtime: Weak<HyprlayerRuntime>,
) -> TrackedTask {
    let restarted_at = utc_minute(SystemTime::now());
    TrackedTask::spawn(async move |stop| {
        // Waking only after the resumer's pass: a goal it skipped as paused is then this pass's to wake.
        let sessions = async {
            let goals = resume_running(&runners, &runtime).await;
            wake_stopped(&runtime, &restarted_at, &goals).await;
            super::held::sweep_after_restart(&runtime, &goals).await;
        };
        let pickup = async {
            tokio::join!(sessions, resume_after_restart(&runtime));
        };
        tokio::select! {
            () = pickup => {}
            () = stop.notified() => {}
        }
    })
}

async fn wake_stopped(
    runtime: &Weak<HyprlayerRuntime>,
    restarted_at: &str,
    goals: &HashSet<String>,
) {
    let Some(rt) = runtime.upgrade() else {
        return;
    };
    let db = rt.db.clone();
    let pending = match blocking(move || db.pending_wakes()).await {
        Ok(pending) if pending.is_empty() => return,
        Ok(pending) => pending,
        Err(e) => {
            tracing::warn!("could not read the sessions to wake after the restart: {e}");
            return;
        }
    };
    drop(rt);
    let Some(rt) = client_environment(runtime).await else {
        return;
    };
    let mut due = Vec::new();
    let mut stopped_children = Vec::new();
    for (id, mid_turn) in &pending {
        match check(&rt, id, *mid_turn, goals).await {
            Ok(Checked::Wake(wake)) => {
                due.push(*wake);
                continue;
            }
            Ok(Checked::Stopped(id)) => stopped_children.push(id),
            Ok(Checked::Skip) => {}
            Err(e) => tracing::warn!("session {id}: not checked for a wake after the restart: {e}"),
        }
        forget(&rt, id).await;
    }
    let texts: Vec<String> = due
        .iter()
        .map(|wake| wake_text(wake, &children(wake, &due), restarted_at))
        .collect();
    let mut running = JoinSet::new();
    let mut woken = 0;
    for (wake, text) in due.into_iter().zip(texts) {
        if running.len() >= CONCURRENT_WAKES {
            woken += usize::from(matches!(running.join_next().await, Some(Ok(true))));
        }
        running.spawn(wake_and_forget(rt.clone(), wake, text));
    }
    while let Some(result) = running.join_next().await {
        woken += usize::from(matches!(result, Ok(true)));
    }
    let stopped_set: HashSet<String> = stopped_children.iter().cloned().collect();
    for id in &stopped_children {
        crate::runtime::agent_control::notices::notify_stopped_not_resumed(&rt, id, &stopped_set)
            .await;
    }
    let stopped = pending.len();
    tracing::info!("woke {woken} of {stopped} session(s) the last server stopped");
}

pub(super) async fn client_environment(
    runtime: &Weak<HyprlayerRuntime>,
) -> Option<Arc<HyprlayerRuntime>> {
    let mut arrived = runtime.upgrade()?.overlay_arrived.subscribe();
    if tokio::time::timeout(OVERLAY_WAIT, arrived.wait_for(|arrived| *arrived))
        .await
        .is_err()
    {
        tracing::info!("no client environment within {OVERLAY_WAIT:?}; waking sessions without it");
    }
    runtime.upgrade()
}

fn children(wake: &Wake, due: &[Wake]) -> Vec<String> {
    due.iter()
        .filter(|child| {
            child.carry_on && child.session.spawn_parent() == Some(wake.session.id.as_str())
        })
        .map(|child| {
            child
                .session
                .title
                .clone()
                .unwrap_or_else(|| child.session.id.clone())
        })
        .collect()
}

async fn wake_and_forget(rt: Arc<HyprlayerRuntime>, wake: Wake, text: String) -> bool {
    let id = wake.session.id.clone();
    let mut watch = Watch::attach(rt.session_actors.clone(), &id).await.ok();
    let woken = match wake_one(&rt, &wake, &text).await {
        Ok(woken) => woken,
        Err(e) => {
            tracing::warn!("session {id}: not woken after the server restart: {e}");
            false
        }
    };
    if woken {
        tracing::info!("session {id}: woken after the server restart");
        if let Some(watch) = watch.as_mut() {
            let _ = tokio::time::timeout(STARTED_WAIT, started(watch)).await;
        }
    }
    forget(&rt, &id).await;
    woken
}

async fn started(watch: &mut Watch) {
    while let Some(event) = watch.next().await {
        if matches!(
            event,
            SessionEvent::Init { .. } | SessionEvent::Exited { .. }
        ) {
            return;
        }
    }
}

async fn forget(rt: &HyprlayerRuntime, id: &str) {
    let (db, sid) = (rt.db.clone(), id.to_string());
    if let Err(e) = blocking(move || db.delete_pending_wake(&sid)).await {
        tracing::warn!("session {id}: its wake stays queued: {e}");
    }
}

pub(super) fn is_a_goals(session: &Session, handed_over: &HashSet<String>) -> bool {
    handed_over.contains(&session.id)
        || matches!(&session.goal, Some(goal) if goal.status == GoalStatus::Running)
}

pub(super) async fn stays_stopped(rt: &HyprlayerRuntime, session: &Session) -> Result<bool> {
    let log = rt.sessions().log(&session.id).await?;
    let (db, sid) = (rt.db.clone(), session.id.clone());
    let stops = blocking(move || db.session_stops(&sid)).await?;
    Ok(stop_stands(session.harness, &log) || stop_unanswered(log, stops))
}

async fn check(
    rt: &HyprlayerRuntime,
    id: &str,
    mid_turn: bool,
    goals: &HashSet<String>,
) -> Result<Checked> {
    let sessions = rt.sessions();
    let Some(session) = sessions.get(id).await? else {
        return Ok(Checked::Skip);
    };
    // A running goal is the goal resumer's; a paused one's session is woken like any other.
    if session.ended_at.is_some() || session.archived_at.is_some() || is_a_goals(&session, goals) {
        return Ok(Checked::Skip);
    }
    let workstream = rt.workstreams().find(&session.workstream_id).await?;
    if workstream.status == WorkstreamStatus::Archived {
        return Ok(Checked::Skip);
    }
    let log = sessions.log(id).await?;
    let tasks = open_background_tasks(&log);
    if !mid_turn && tasks.is_empty() {
        return Ok(Checked::Skip);
    }
    let was_stopped = stop_stands(session.harness, &log);
    let (db, sid) = (rt.db.clone(), id.to_string());
    let (stops, held) =
        blocking(move || Ok((db.session_stops(&sid)?, db.held_messages(&sid)?))).await?;
    let chat_ends = mid_turn.then(|| chat_ends(&log));
    let carry_on = !stop_unanswered(log, stops);
    if !carry_on && held.iter().all(is_notice) {
        tracing::info!("session {id}: not woken: its turn was stopped");
        return Ok(Checked::Stopped(id.to_string()));
    }
    if session.provider_session_id.is_none() {
        tracing::warn!("session {id}: not woken: it never started a conversation to resume");
        return Ok(Checked::Skip);
    }
    let (db, sid) = (rt.db.clone(), id.to_string());
    let unanswered = blocking(move || db.unanswered_restart_wakes(&sid)).await?;
    if unanswered >= MAX_RESTART_RESUMES {
        tracing::warn!(
            "session {id}: not woken: the last {unanswered} restart wakes never finished a turn"
        );
        return Ok(Checked::Skip);
    }
    Ok(Checked::Wake(Box::new(Wake {
        session,
        project_path: workstream.project_path,
        tasks,
        carry_on,
        was_stopped,
        chat_ends,
    })))
}

async fn wake_one(rt: &HyprlayerRuntime, wake: &Wake, text: &str) -> Result<bool> {
    let sessions = rt.sessions();
    let id = &wake.session.id;
    let op = sessions.op_lock(id).await;
    let guard = op.lock().await;
    let Some(session) = sessions.get(id).await? else {
        return Ok(false);
    };
    // Under the op lock, which a person's resume (the mark's only clearer) also takes.
    let (db, sid) = (rt.db.clone(), id.clone());
    if blocking(move || db.session_person_stopped(&sid)).await? {
        tracing::info!("session {id}: not woken: a person stopped it");
        return Ok(false);
    }
    if sessions
        .resume_if_exited_held(session, wake.project_path.clone(), &guard)
        .await?
        .is_none()
    {
        return Ok(false);
    }
    if !wake.carry_on {
        return Ok(true);
    }
    // Before the send: a server that stops before the actor stores the wake's echo must still count it.
    let (db, sid) = (rt.db.clone(), id.clone());
    blocking(move || db.record_restart_wake(&sid)).await?;
    let turn = AppTurn {
        text,
        prompt_name: Some(RESTART_PROMPT_NAME),
        author: None,
        nonce: uuid::Uuid::new_v4().to_string(),
        collab_mode: None,
    };
    sessions.send_app_turn_held(id, turn, &guard).await?;
    Ok(true)
}

fn wake_text(wake: &Wake, children: &[String], restarted_at: &str) -> String {
    let harness = wake.session.harness.as_str();
    let stopped = if wake.tasks.is_empty() {
        stopped(harness)
    } else {
        format!(
            "Your {harness} process and its background tasks ({}) were stopped.",
            wake.tasks.join(", ")
        )
    };
    let next = match wake.was_stopped {
        true => {
            "Before that, you had been stopped before you had finished, and the user has not written \
             since. Say what ended, but do not start or go on with the stopped work until they write; \
             offer to, once."
        }
        false => CARRY_ON,
    };
    let mut text =
        format!("[from hyprlayer]\n\nhyprlayer restarted at {restarted_at}. {stopped} {next}");
    if let Some(chat_ends) = &wake.chat_ends {
        text.push_str(&format!("\n\n{chat_ends}"));
    }
    if !children.is_empty() {
        text.push_str(&format!(
            "\n\nThe agents you spawned were stopped too and are being woken the same way: {}.",
            children.join(", ")
        ));
    }
    text
}

fn stopped(harness: &str) -> String {
    format!("Your {harness} process was stopped mid-turn.")
}

pub(super) fn stopped_mid_turn(harness: Harness, log: &[SessionLogEntry]) -> String {
    let (stopped, ends) = (stopped(harness.as_str()), chat_ends(log));
    format!("[from hyprlayer]\n\n{stopped} {CARRY_ON}\n\n{ends}")
}

// WHY: claude outlives a killed server, finishes its reply and keeps the whole of it as said.
fn chat_ends(log: &[SessionLogEntry]) -> String {
    let last_reply = log.iter().rev().find_map(|entry| match &entry.event {
        SessionEvent::AssistantText {
            text,
            parent_id: None,
            injected: false,
            ..
        } => Some(last_words(text)),
        _ => None,
    });
    match last_reply {
        Some(words) => format!(
            "The last words of yours in the chat are \"{words}\". If your history shows that you \
             wrote more after them, it is not in the chat."
        ),
        None => "The chat has no reply of yours. If your history shows one, it is not in the chat."
            .to_string(),
    }
}

fn last_words(text: &str) -> String {
    let said = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match said.char_indices().rev().nth(QUOTED_CHARS) {
        Some((at, _)) => format!("…{}", said[at..].trim_start()),
        None => said,
    }
}

pub(crate) fn stop_stands(harness: Harness, log: &[SessionLogEntry]) -> bool {
    let instructed = log.iter().rposition(|entry| match &entry.event {
        SessionEvent::UserMessage { text, .. } => {
            slash::instructs(&crate::agent::support(harness).slash, text)
        }
        event => is_agents_message(event),
    });
    log[instructed.unwrap_or(0)..]
        .iter()
        .fold((false, false), |(open, stopped), entry| {
            match &entry.event {
                SessionEvent::UserMessage { .. } => (true, stopped),
                event if is_agents_message(event) => (true, stopped),
                SessionEvent::TurnDone { cut_by, .. } => {
                    (false, stopped || cut_by.is_some_and(CutBy::is_stop))
                }
                SessionEvent::Exited { outcome, .. } => {
                    (false, stopped || (open && *outcome == ExitOutcome::Killed))
                }
                _ => (open, stopped),
            }
        })
        .1
}

fn is_agents_message(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::CommandLifecycle {
            state,
            cause: Some(CommandCause::Message { .. }),
            ..
        } if state == "started"
    )
}

pub(crate) fn open_background_tasks(log: &[SessionLogEntry]) -> Vec<String> {
    let since = log
        .iter()
        .rposition(|entry| {
            matches!(
                entry.event,
                SessionEvent::Relaunched { .. }
                    | SessionEvent::Exited { .. }
                    | SessionEvent::Rewound { .. }
            )
        })
        .map_or(0, |boundary| boundary + 1);
    let mut open: Vec<(&str, String)> = Vec::new();
    let mut calls: HashMap<&str, (&str, &str)> = HashMap::new();
    let mut moved: HashSet<&str> = HashSet::new();
    for entry in &log[since..] {
        match &entry.event {
            SessionEvent::ToolUse {
                id,
                name,
                input,
                parent_id: None,
            } => {
                calls.insert(id, (name, input));
                if spawned(name, input) {
                    open.push((id, label(name, input)));
                }
            }
            SessionEvent::ToolResult {
                tool_use_id,
                is_error: true,
                ..
            } if !moved.contains(tool_use_id.as_str()) => open.retain(|(id, _)| id != tool_use_id),
            SessionEvent::BackgroundTaskUpdate {
                tool_use_id: Some(tool_use_id),
                status,
                ..
            } => {
                open.retain(|(id, _)| id != tool_use_id);
                if status == "running"
                    && let Some((name, input)) = calls.get(tool_use_id.as_str())
                {
                    // WHY: claude sends an error result for a call it moved, whose command runs on.
                    moved.insert(tool_use_id);
                    open.push((tool_use_id, label(name, input)));
                }
            }
            _ => {}
        }
    }
    open.into_iter().map(|(_, label)| label).collect()
}

fn spawned(name: &str, input: &str) -> bool {
    let input: Value = serde_json::from_str(input).unwrap_or_default();
    let background = input.get("run_in_background").and_then(Value::as_bool);
    // As the client's task list reads it: an agent backgrounds unless told not to, a shell command only when told to.
    match name {
        "Workflow" => true,
        "Agent" | "Task" => background != Some(false),
        "Bash" => background == Some(true),
        _ => false,
    }
}

fn label(name: &str, input: &str) -> String {
    let input: Value = serde_json::from_str(input).unwrap_or_default();
    input
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .unwrap_or(name)
        .to_string()
}

fn utc_minute(at: SystemTime) -> String {
    let secs = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format!(
        "{} {:02}:{:02} UTC",
        utc_date(secs),
        secs % 86_400 / 3_600,
        secs % 3_600 / 60
    )
}
