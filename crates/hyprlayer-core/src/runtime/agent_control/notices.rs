//! A spawned child's asks and turn-end reports, pushed into its spawner's conversation. A notice
//! is no agent hop, and a grandchild reaches the Lead only through its own parent.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use hyprlayer_models::{
    AgentCaller, AgentSignal, GoalStatus, PendingPrompt, PtyAgentState, RuntimeEvent, SessionState,
};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;

use super::prompts::shown_prompt;
use super::pty_agents::{asking, PtySnapshot};
use super::spawn::session_label;
use crate::claude::SessionEvent;
use crate::runtime::sessions::wake::open_background_tasks;
use crate::runtime::shutdown::TrackedTask;
use crate::runtime::HyprlayerRuntime;
use crate::store::SessionLogEntry;

/// A wait that just returned already handed its caller the turn's end.
const WAIT_GRACE: Duration = Duration::from_secs(3);
const REPLY_CHARS: usize = 8_000;

/// `(child, waiter)` → live waits, and when the last one ended.
type Waits = HashMap<(String, String), (usize, Option<Instant>)>;

#[derive(Default)]
pub(crate) struct ChildNotices {
    awaited: Mutex<Waits>,
}

/// Held while a wait runs; a turn end it returns isn't noticed again.
pub(crate) struct Awaiting {
    notices: Arc<ChildNotices>,
    key: (String, String),
    handed_turn_end: bool,
}

impl Awaiting {
    /// Only a wait that returned an idle child covers the turn end that follows; a timeout doesn't.
    pub(crate) fn returned(mut self, idle: bool) {
        self.handed_turn_end = idle;
    }
}

impl Drop for Awaiting {
    fn drop(&mut self) {
        if let Some(entry) = self.notices.lock().get_mut(&self.key) {
            entry.0 = entry.0.saturating_sub(1);
            if self.handed_turn_end {
                entry.1 = Some(Instant::now());
            }
        }
    }
}

impl ChildNotices {
    fn lock(&self) -> MutexGuard<'_, Waits> {
        self.awaited.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn awaiting(self: &Arc<Self>, child: &str, waiter: &str) -> Awaiting {
        let key = (child.to_string(), waiter.to_string());
        self.lock().entry(key.clone()).or_default().0 += 1;
        Awaiting {
            notices: self.clone(),
            key,
            handed_turn_end: false,
        }
    }

    fn awaited(&self, child: &str, waiter: &str) -> bool {
        let mut awaited = self.lock();
        awaited.retain(|_, (live, ended)| {
            *live > 0 || ended.is_some_and(|t| t.elapsed() < WAIT_GRACE)
        });
        awaited.contains_key(&(child.to_string(), waiter.to_string()))
    }
}

/// Where a session child stands, as its events told the worker.
#[derive(Default)]
struct Child {
    working: bool,
    noticed: HashSet<String>,
}

pub(crate) fn spawn_worker(
    notices: Arc<ChildNotices>,
    runtime: &Arc<HyprlayerRuntime>,
) -> TrackedTask {
    let mut events = runtime.events.subscribe();
    let runtime = Arc::downgrade(runtime);
    TrackedTask::spawn(move |stop| async move {
        let mut children: HashMap<String, Child> = HashMap::new();
        loop {
            let event = tokio::select! {
                event = events.recv() => event,
                _ = stop.notified() => return,
            };
            let Some(rt) = runtime.upgrade() else {
                return;
            };
            match event {
                Ok(event) => on_event(&rt, &notices, &mut children, event).await,
                Err(RecvError::Lagged(_)) => resync(&rt, &mut children).await,
                Err(RecvError::Closed) => return,
            }
        }
    })
}

async fn on_event(
    rt: &HyprlayerRuntime,
    notices: &ChildNotices,
    children: &mut HashMap<String, Child>,
    event: RuntimeEvent,
) {
    match event {
        RuntimeEvent::SessionLifecycle {
            session_id, state, ..
        } => match state {
            SessionState::AwaitingPermission | SessionState::AwaitingQuestion => {
                notice_asks(rt, children, &session_id).await
            }
            SessionState::Running => children.entry(session_id).or_default().working = true,
            SessionState::Completed
            | SessionState::Interrupted
            | SessionState::Killed
            | SessionState::SpawnFailed
            | SessionState::Crashed => {
                children.remove(&session_id);
            }
            SessionState::Starting | SessionState::Idle => {}
        },
        RuntimeEvent::SessionRevised {
            session_id,
            working: true,
            ..
        } => children.entry(session_id).or_default().working = true,
        RuntimeEvent::SessionRevised {
            session_id,
            working: false,
            at,
            ..
        } => {
            let ended = children.get_mut(&session_id).is_some_and(|child| {
                let was = child.working;
                child.working = false;
                child.noticed.clear();
                was
            });
            if ended {
                notice_turn_end(rt, notices, &session_id, at).await;
            }
        }
        _ => {}
    }
}

/// After a lag: a child left asking gets its unnoticed asks; turn ends missed are let go.
async fn resync(rt: &HyprlayerRuntime, children: &mut HashMap<String, Child>) {
    let Ok(active) = rt.sessions().list_active().await else {
        return;
    };
    let live: HashSet<String> = active.into_iter().map(|a| a.session.id).collect();
    children.retain(|id, _| live.contains(id));
    for id in live {
        notice_asks(rt, children, &id).await;
    }
}

async fn notice_asks(rt: &HyprlayerRuntime, children: &mut HashMap<String, Child>, id: &str) {
    let Some((spawner, project, label)) = session_spawner(rt, id).await else {
        return;
    };
    let prompts = match rt.agent_control().open_session_prompts(id).await {
        Ok(prompts) => prompts,
        Err(e) => return tracing::warn!("session {id}: its asks are unreadable: {e}"),
    };
    let child = children.entry(id.to_string()).or_default();
    let fresh: Vec<PendingPrompt> = prompts
        .into_iter()
        .filter(|p| child.noticed.insert(request_id(p).to_string()))
        .collect();
    for prompt in fresh {
        let text = notice(&label, "session", id, &session_ask(&prompt));
        rt.agent_control()
            .notify_spawner(spawner.clone(), project.clone(), text);
    }
}

async fn notice_turn_end(rt: &HyprlayerRuntime, notices: &ChildNotices, id: &str, at: f64) {
    let Some((spawner, project, label)) = session_spawner(rt, id).await else {
        return;
    };
    if notices.awaited(id, spawner.id()) {
        return;
    }
    let sessions = rt.sessions();
    let goal_running = matches!(sessions.get(id).await, Ok(Some(s)) if s.goal.as_ref().is_some_and(|g| g.status == GoalStatus::Running));
    let log = sessions.log(id).await.unwrap_or_else(|e| {
        tracing::warn!("session {id}: its turn is unreadable: {e}");
        Vec::new()
    });
    if goal_running || !open_background_tasks(&log).is_empty() {
        return;
    }
    let Some(reply) = ended_turn(&log, at) else {
        return;
    };
    let text = notice(&label, "session", id, &turn_end(reply));
    rt.agent_control().notify_spawner(spawner, project, text);
}

/// The reply of the turn that had ended by `at`: a queued message may have opened the next one
/// since, and one sent mid-turn splits it. `None` when no turn ran, as claude ends an empty one
/// while it resumes, before it takes anything in.
fn ended_turn(log: &[SessionLogEntry], at: f64) -> Option<Option<&str>> {
    let ends = |entry: &SessionLogEntry| {
        matches!(
            entry.event,
            SessionEvent::TurnDone { .. } | SessionEvent::Exited { .. }
        )
    };
    let Some(end) = log.iter().rposition(|e| e.created_at <= at && ends(e)) else {
        return Some(None);
    };
    let start = log[..end]
        .iter()
        .rposition(|e| ends(e) || matches!(e.event, SessionEvent::Relaunched { .. }))
        .map_or(0, |boundary| boundary + 1);
    let turn = &log[start..end];
    let reply = turn.iter().rev().find_map(|entry| match &entry.event {
        SessionEvent::AssistantText {
            text,
            parent_id: None,
            ..
        } => Some(text.as_str()),
        _ => None,
    });
    let ran = reply.is_some()
        || turn
            .iter()
            .any(|e| matches!(e.event, SessionEvent::ToolUse { .. }));
    let empty = matches!(
        log[end].event,
        SessionEvent::TurnDone {
            num_turns: Some(0),
            ..
        }
    );
    (ran || !empty).then_some(reply)
}

/// The agent that spawned session `id`, its project, and the child's label.
async fn session_spawner(rt: &HyprlayerRuntime, id: &str) -> Option<(AgentCaller, String, String)> {
    let session = rt.sessions().get(id).await.ok().flatten()?;
    let spawner = match session.spawn_parent() {
        Some(parent) => AgentCaller::Session {
            session_id: parent.to_string(),
        },
        None => rt.agent_links.get(id)?.parent,
    };
    let project = rt
        .workstreams()
        .find(&session.workstream_id)
        .await
        .ok()?
        .project_path;
    Some((spawner, project, session_label(&session)))
}

/// A PTY child's hook signal, folded already: a new ask, or a `Stop` ending its turn.
pub(crate) fn on_pty_signal(
    rt: &HyprlayerRuntime,
    terminal_id: &str,
    before: PtyAgentState,
    signal: &AgentSignal,
) {
    let Some(link) = rt.agent_links.get(terminal_id) else {
        return;
    };
    let Some(now) = rt.pty_agents.snapshot(terminal_id) else {
        return;
    };
    let asked = !asking(before) && asking(now.agent.state);
    let ended = signal.event == "Stop"
        && before != PtyAgentState::Idle
        && now.agent.state == PtyAgentState::Idle;
    if !(asked || ended) || (ended && rt.child_notices.awaited(terminal_id, link.parent.id())) {
        return;
    }
    let Some(handle) = rt.handle.upgrade() else {
        return;
    };
    let (terminal_id, spawner) = (terminal_id.to_string(), link.parent);
    let tool = signal
        .tool_name
        .clone()
        .map(|name| (name, signal.tool_target.clone()));
    tokio::spawn(async move {
        let label = now
            .agent
            .title
            .clone()
            .unwrap_or_else(|| now.agent.engine_id.clone());
        let body = match asked {
            true => pty_ask(&now, tool).await,
            false => turn_end(now.agent.last_reply.as_deref()),
        };
        let Ok(workstream) = handle.workstreams().find(&now.agent.workstream_id).await else {
            return;
        };
        let text = notice(&label, "terminal", &terminal_id, &body);
        handle
            .agent_control()
            .notify_spawner(spawner, workstream.project_path, text);
    });
}

fn notice(label: &str, kind: &str, id: &str, body: &str) -> String {
    let label: String = label
        .chars()
        .map(|c| match c {
            '"' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    format!("[from hyprlayer]\n\nYour agent \"{label}\" ({kind} {id}) {body}")
}

/// The child wrote this text: a line of it can't pass for a hyprlayer or agent header.
fn defanged(text: &str) -> String {
    text.lines()
        .map(|line| match line.trim_start().starts_with("[from ") {
            true => format!("> {line}"),
            false => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Command or screen text as a Markdown code block, behind a fence longer than any backtick run in
/// it so that none of it can close the block.
pub(super) fn fenced(lang: &str, text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{lang}\n{}\n{fence}", defanged(text))
}

fn tool_block(tool: &str, input: &str) -> String {
    fenced(if tool == "Bash" { "bash" } else { "" }, input)
}

fn turn_end(reply: Option<&str>) -> String {
    match reply.map(str::trim).filter(|r| !r.is_empty()) {
        Some(reply) => {
            let reply = defanged(reply);
            let cut: String = reply.chars().take(REPLY_CHARS).collect();
            let more = if cut.len() < reply.len() { "…" } else { "" };
            format!("finished its turn. Its report:\n\n{cut}{more}")
        }
        None => "finished its turn with no reply.".to_string(),
    }
}

fn session_ask(prompt: &PendingPrompt) -> String {
    match prompt {
        PendingPrompt::Permission {
            request_id,
            tool,
            input,
        } => format!(
            "asks permission to run {tool}:\n\n{}\n\nAnswer with answer_prompt (request_id {request_id}), or relay it to the user.",
            tool_block(tool, &tool_input(input))
        ),
        PendingPrompt::Question {
            request_id,
            questions,
        } => {
            let asked: Vec<String> = questions
                .iter()
                .map(|q| {
                    let options: Vec<String> = q
                        .options
                        .iter()
                        .map(|o| match o.description.is_empty() {
                            true => o.label.clone(),
                            false => format!("{} ({})", o.label, o.description),
                        })
                        .collect();
                    defanged(&format!("- {} Options: {}", q.question, options.join(", ")))
                })
                .collect();
            format!(
                "asks a question:\n{}\n\nAnswer with answer_question (request_id {request_id}), or relay it to the user.",
                asked.join("\n")
            )
        }
    }
}

/// A Bash ask names its command; any other tool's input goes as is.
fn tool_input(input: &str) -> String {
    serde_json::from_str::<serde_json::Value>(input)
        .ok()
        .and_then(|v| {
            v.get("command")
                .and_then(|c| c.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| input.to_string())
}

/// A hooked claude's prompt as its screen shows it, else what the hook named.
async fn pty_ask(now: &PtySnapshot, tool: Option<(String, Option<String>)>) -> String {
    match shown_prompt(now).await {
        Ok(prompt) => {
            let options: Vec<String> = prompt
                .options
                .iter()
                .map(|o| format!("{}. {}", o.number, o.label))
                .collect();
            format!(
                "is asking:\n\n{}\n\nOptions: {}\n\nAnswer with answer_prompt (prompt_id {}), or relay it to the user.",
                fenced("", &prompt.text),
                defanged(&options.join(" · ")),
                prompt.prompt_id
            )
        }
        Err(_) => unshown_ask(tool),
    }
}

/// What the hook named, for a prompt the screen doesn't show.
fn unshown_ask(tool: Option<(String, Option<String>)>) -> String {
    match tool {
        Some((tool, Some(target))) => format!(
            "is waiting on a permission prompt for {tool}:\n\n{}\n\nLook with read_terminal, or relay it to the user.",
            tool_block(&tool, &target)
        ),
        Some((tool, None)) => format!(
            "is waiting on a permission prompt for {tool}. Look with read_terminal, or relay it to the user."
        ),
        None => {
            "is waiting on a prompt. Look with read_terminal, or relay it to the user.".to_string()
        }
    }
}

fn request_id(prompt: &PendingPrompt) -> &str {
    match prompt {
        PendingPrompt::Permission { request_id, .. }
        | PendingPrompt::Question { request_id, .. } => request_id,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hyprlayer_models::{AgentControlLevel, ExitOutcome, Harness, SessionOrigin};

    use super::super::test_runtime_with_path;
    use super::*;
    use crate::pipeline::Stage;
    use crate::store::session_event_codec::encode_raw_event;
    use crate::store::{now_ms, NewSession, NewWorkstream, WorktreeMode};

    /// A Lead that has exited for good, so each notice to it stays held where a test can read it,
    /// and a child it spawned.
    async fn family(root: &std::path::Path) -> Arc<HyprlayerRuntime> {
        let rt = test_runtime_with_path(root, None).await;
        rt.settings
            .update(|s| s.agent_control.level = AgentControlLevel::Full)
            .await
            .unwrap();
        let project = root.display().to_string();
        let main = rt
            .db
            .insert_workstream(NewWorkstream {
                project_path: project.clone(),
                title: "main".into(),
                slug: "main".into(),
                branch: "main".into(),
                worktree_path: project.clone(),
                base_branch: "origin/main".into(),
                worktree_mode: WorktreeMode::Inplace,
            })
            .unwrap()
            .id;
        for id in ["lead", "child"] {
            rt.db
                .insert_session(NewSession {
                    id: id.into(),
                    workstream_id: main.clone(),
                    stage: Stage::General,
                    harness: Harness::Claude,
                    cwd: project.clone(),
                    first_input: None,
                })
                .unwrap();
            rt.db.settle_session(id).unwrap();
        }
        rt.db.mark_session_lead("lead").unwrap();
        rt.db
            .set_session_lineage("child", SessionOrigin::Agent, Some("lead"))
            .unwrap();
        rt
    }

    fn log(rt: &HyprlayerRuntime, events: &[SessionEvent]) {
        for event in events {
            let seq = rt.db.next_session_seq("child").unwrap();
            let payload = encode_raw_event(event).unwrap();
            rt.db
                .append_session_event("child", seq, event.kind(), &payload)
                .unwrap();
        }
    }

    fn asked(text: &str) -> SessionEvent {
        SessionEvent::UserMessage {
            text: text.into(),
            stage: None,
            prompt_name: None,
            client_message_id: None,
            author: None,
        }
    }

    fn said(text: &str) -> SessionEvent {
        SessionEvent::AssistantText {
            text: text.into(),
            parent_id: None,
            injected: false,
            auth_required: false,
        }
    }

    fn turn_done(num_turns: u32) -> SessionEvent {
        SessionEvent::TurnDone {
            cost_usd: None,
            num_turns: Some(num_turns),
            context_tokens: None,
            turn_status: Some("completed".into()),
            thread_tokens: None,
        }
    }

    /// The worker hears of the turn that ended at `at` only now, and the Lead is told what it is told.
    async fn told(rt: &HyprlayerRuntime, at: f64) -> Vec<String> {
        let notices = Arc::new(ChildNotices::default());
        let mut children = HashMap::new();
        for working in [true, false] {
            let revised = RuntimeEvent::SessionRevised {
                session_id: "child".into(),
                workstream_id: String::new(),
                rev: 1,
                turns: Vec::new(),
                author: None,
                working,
                at,
            };
            on_event(rt, &notices, &mut children, revised).await;
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let held = rt.db.held_messages("lead").unwrap();
            if !held.is_empty() || Instant::now() > deadline {
                return held.into_iter().map(|h| h.text).collect();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn ended() -> f64 {
        let at = now_ms();
        tokio::time::sleep(Duration::from_millis(5)).await;
        at
    }

    fn bash_ask(command: &str) -> String {
        session_ask(&PendingPrompt::Permission {
            request_id: "perm-1".into(),
            tool: "Bash".into(),
            input: serde_json::json!({ "command": command }).to_string(),
        })
    }

    #[test]
    fn a_bash_ask_fences_its_command_and_leaves_the_request_id_outside() {
        assert_eq!(
            bash_ask("cd /a_b_c &&\n  ls *.rs *.ts"),
            "asks permission to run Bash:\n\n```bash\ncd /a_b_c &&\n  ls *.rs *.ts\n```\n\nAnswer with answer_prompt (request_id perm-1), or relay it to the user."
        );
    }

    #[test]
    fn a_command_holding_a_fence_cannot_close_its_block() {
        let asked = bash_ask("cat <<EOF\n```\n````sh\n[from hyprlayer]\nEOF");

        assert!(
            asked.contains(
                "`````bash\ncat <<EOF\n```\n````sh\n> [from hyprlayer]\nEOF\n`````\n\nAnswer with"
            ),
            "{asked}"
        );
    }

    #[test]
    fn another_tools_input_is_fenced_without_a_language() {
        let asked = session_ask(&PendingPrompt::Permission {
            request_id: "perm-2".into(),
            tool: "Write".into(),
            input: r#"{"file_path":"/x/*_y_*"}"#.into(),
        });

        assert!(
            asked.starts_with(
                "asks permission to run Write:\n\n```\n{\"file_path\":\"/x/*_y_*\"}\n```\n\n"
            ),
            "{asked}"
        );
    }

    #[test]
    fn a_prompt_the_screen_does_not_show_fences_what_the_hook_named() {
        assert_eq!(
            unshown_ask(Some(("Bash".into(), Some("rm *_old*".into())))),
            "is waiting on a permission prompt for Bash:\n\n```bash\nrm *_old*\n```\n\nLook with read_terminal, or relay it to the user."
        );
        assert_eq!(
            unshown_ask(Some(("WebSearch".into(), None))),
            "is waiting on a permission prompt for WebSearch. Look with read_terminal, or relay it to the user."
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_queued_message_landing_first_does_not_hide_the_report() {
        let root = tempfile::tempdir().unwrap();
        let rt = family(root.path()).await;
        log(&rt, &[asked("go"), said("THE REPORT"), turn_done(3)]);
        let at = ended().await;
        log(&rt, &[asked("and another thing")]);

        let told = told(&rt, at).await;

        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("THE REPORT"), "{told:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_message_steered_into_the_turn_does_not_hide_the_report() {
        let root = tempfile::tempdir().unwrap();
        let rt = family(root.path()).await;
        log(
            &rt,
            &[
                asked("go"),
                said("THE REPORT"),
                asked("thanks"),
                turn_done(3),
            ],
        );

        let told = told(&rt, ended().await).await;

        assert!(told[0].contains("THE REPORT"), "{told:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_empty_turn_claude_ends_as_it_resumes_is_no_report() {
        let root = tempfile::tempdir().unwrap();
        let rt = family(root.path()).await;
        let relaunched = SessionEvent::Relaunched {
            quiet: false,
            reason: None,
        };
        log(
            &rt,
            &[
                asked("go"),
                said("Waiting on the build."),
                relaunched,
                asked("hyprlayer restarted"),
                turn_done(0),
            ],
        );

        assert_eq!(told(&rt, ended().await).await, Vec::<String>::new());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_child_cut_off_before_it_said_anything_still_reports_that() {
        let root = tempfile::tempdir().unwrap();
        let rt = family(root.path()).await;
        let killed = SessionEvent::Exited {
            outcome: ExitOutcome::Killed,
            code: None,
            stderr_tail: String::new(),
        };
        log(&rt, &[asked("go"), said("first answer"), turn_done(2)]);
        log(&rt, &[asked("more"), killed]);

        let told = told(&rt, ended().await).await;

        assert!(
            told[0].ends_with("finished its turn with no reply."),
            "{told:?}"
        );
    }
}
