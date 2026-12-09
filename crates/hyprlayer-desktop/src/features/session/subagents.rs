//! A session's running subagents, whatever the harness: the `Agent`/`Task` calls in its
//! transcript (claude, and codex's and OpenCode's mapped onto it), and the agents it spawned
//! through hyprlayer. GPUI-free.

use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_models::{AgentCaller, PtyAgent, PtyAgentState, SessionState};
use serde_json::Value;

use super::background;
use super::store::{self, SessionEntry};
use super::tools::{self, Naming};
use crate::format;

/// What a subagent waits on the user for: the words, then the command or target in mono.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub words: String,
    pub code: Option<String>,
}

impl Ask {
    fn words(words: &str) -> Self {
        Self {
            words: words.into(),
            code: None,
        }
    }

    pub fn permission(tool: &str, input: &str, naming: Naming) -> Self {
        let summary = tools::summary(tool, input, naming);
        let words = match tool {
            "Bash" => "Wants to run".to_string(),
            _ => format!("Wants {}", tools::display_name(tool, naming)),
        };
        Self {
            words,
            code: Some(summary).filter(|s| !s.is_empty()),
        }
    }

    pub fn question() -> Self {
        Self::words("Waiting on an answer")
    }

    pub fn line(&self) -> String {
        match &self.code {
            Some(code) => format!("{} {code}", self.words),
            None => self.words.clone(),
        }
    }
}

/// A subagent run inside the session's own transcript.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub tool_use_id: String,
    pub title: String,
    pub step: String,
    /// When its call was logged.
    pub started: Option<f64>,
    /// Its latest calls, oldest first, which its drawer row opens on.
    pub steps: Vec<String>,
    /// What it waits on, with the permission item holding it; a question has none to show.
    pub ask: Option<(Option<String>, Ask)>,
}

const STEPS: usize = 5;

fn title(input: &str) -> String {
    let obj = tools::parse_input(input);
    ["description", "subagent_type", "title", "prompt"]
        .iter()
        .find_map(|key| {
            obj.as_ref()?
                .get(*key)
                .and_then(Value::as_str)
                .and_then(|s| s.trim().lines().next())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "Subagent".into())
}

fn step_line(name: &str, input: &str, naming: Naming) -> String {
    let label = tools::display_name(name, naming);
    match tools::summary(name, input, naming) {
        summary if summary.is_empty() => label,
        summary => format!("{label} · {summary}"),
    }
}

/// In spawn order. A backgrounded run lasts until its task closes; a foreground one, until its
/// result, and only while the turn that made it is still going.
pub fn runs(entry: &SessionEntry, naming: Naming) -> Vec<Run> {
    let view = &entry.view;
    if !entry.live || hyprlayer_client::session::transcript::is_terminal(view.state) {
        return Vec::new();
    }
    let questions: Vec<&str> = (view.pending_question.iter())
        .chain(&view.queued_questions)
        .filter_map(|q| q.tool_use_id.as_deref())
        .collect();
    running(&view.items, store::is_busy(view), &questions, naming)
        .into_iter()
        .map(|run| Run {
            started: view
                .call_times
                .get(&run.tool_use_id)
                .map(|(start, _)| *start),
            ..run
        })
        .collect()
}

fn running(items: &[TranscriptItem], busy: bool, questions: &[&str], naming: Naming) -> Vec<Run> {
    let open = background::tasks(items);
    let current = &items[boundary(items)..];
    current
        .iter()
        .filter_map(|item| {
            let ItemKind::Tool {
                tool_use_id,
                name,
                input,
                result,
                parent_id: None,
                ..
            } = &item.kind
            else {
                return None;
            };
            let alive = match background::is_spawn(name, input) {
                true => open.iter().any(|t| &t.tool_use_id == tool_use_id),
                false => busy && result.is_none(),
            };
            (matches!(name.as_str(), "Agent" | "Task") && alive)
                .then(|| run(current, tool_use_id, input, questions, naming))
        })
        .collect()
}

fn run(
    items: &[TranscriptItem],
    spawn: &str,
    input: &str,
    questions: &[&str],
    naming: Naming,
) -> Run {
    let calls: Vec<(&str, &str, &str)> = items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Tool {
                tool_use_id,
                name,
                input,
                parent_id: Some(parent),
                ..
            } if parent == spawn => Some((tool_use_id.as_str(), name.as_str(), input.as_str())),
            _ => None,
        })
        .collect();
    let permission = items.iter().find_map(|it| match &it.kind {
        ItemKind::Permission {
            tool_name,
            input,
            tool_use_id: Some(id),
            decision: None,
            ..
        } if id == spawn || calls.iter().any(|(call, ..)| call == id) => Some((
            Some(it.id.clone()),
            Ask::permission(tool_name, input, naming),
        )),
        _ => None,
    });
    let question = || {
        (calls.iter())
            .any(|(call, ..)| questions.contains(call))
            .then(|| (None, Ask::question()))
    };
    let ask = permission.or_else(question);
    Run {
        started: None,
        tool_use_id: spawn.to_string(),
        title: title(input),
        step: calls.last().map_or_else(
            || "starting…".into(),
            |(_, name, input)| step_line(name, input, naming),
        ),
        steps: calls[calls.len().saturating_sub(STEPS)..]
            .iter()
            .map(|(_, name, input)| step_line(name, input, naming))
            .collect(),
        ask,
    }
}

/// The agents this session spawned through hyprlayer, by session or terminal id.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spawned {
    pub running: BTreeSet<String>,
    pub ended: BTreeMap<String, Ended>,
}

/// How a finished one left, and how long it ran.
#[derive(Clone, Debug, PartialEq)]
pub struct Ended {
    pub outcome: &'static str,
    pub took: Option<f64>,
}

/// The word a spawned session's line ends on.
pub fn ended(state: SessionState) -> &'static str {
    match state {
        SessionState::Crashed | SessionState::SpawnFailed => "failed",
        SessionState::Killed | SessionState::Interrupted => "stopped",
        SessionState::Idle
        | SessionState::Starting
        | SessionState::Running
        | SessionState::AwaitingPermission
        | SessionState::AwaitingQuestion
        | SessionState::Completed => "done",
    }
}

/// How the transcript draws a call whose subagent the drawer owns, by tool use id: not at all
/// while it runs (`None`), then as the one line it leaves.
pub type Lines = HashMap<String, Option<Left>>;

/// A finished subagent's line: whose it was, and how and when it ended.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Left {
    pub name: String,
    pub outcome: String,
}

impl Left {
    pub fn text(&self) -> String {
        format!("{} · {}", self.name, self.outcome)
    }
}

fn spawns_through_hyprlayer(name: &str) -> bool {
    name.contains("hyprlayer")
        && ["spawn_agent", "approve_plan", "validate_plan"]
            .iter()
            .any(|tool| name.ends_with(tool))
}

fn line(title: &str, outcome: &str, ms: Option<f64>) -> Left {
    Left {
        name: format!("Agent · {title}"),
        outcome: match ms {
            Some(ms) => format!("{outcome} in {}", format::stopwatch(ms)),
            None => outcome.into(),
        },
    }
}

pub fn lines(entry: &SessionEntry, spawned: &Spawned) -> Lines {
    let view = &entry.view;
    let running: HashSet<String> = runs(entry, Naming::default())
        .into_iter()
        .map(|r| r.tool_use_id)
        .collect();
    let open_tasks: LazyCell<HashSet<String>, _> = LazyCell::new(|| {
        background::tasks(&view.items)
            .into_iter()
            .map(|t| t.tool_use_id)
            .collect()
    });
    let updates: HashMap<&str, &str> = view
        .items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::TaskUpdate {
                tool_use_id: Some(of),
                status,
                ..
            } if status != "running" => Some((of.as_str(), status.as_str())),
            _ => None,
        })
        .collect();
    let cut = cut_off(&view.items);
    view.items
        .iter()
        .filter_map(|item| {
            let ItemKind::Tool {
                tool_use_id: id,
                name,
                input,
                result,
                parent_id: None,
                ..
            } = &item.kind
            else {
                return None;
            };
            if spawns_through_hyprlayer(name) {
                let result = result.as_ref().filter(|r| !r.is_error)?;
                let named = |child: &&String| result.content.contains(child.as_str());
                let shown = match spawned.running.iter().any(|c| named(&c)) {
                    true => None,
                    false => {
                        let ended = spawned.ended.iter().find(|(c, _)| named(c));
                        let (outcome, took) =
                            ended.map_or(("ended", None), |(_, e)| (e.outcome, e.took));
                        Some(line(&title(input), outcome, took))
                    }
                };
                return Some((id.clone(), shown));
            }
            if !matches!(name.as_str(), "Agent" | "Task") {
                return None;
            }
            if running.contains(id) {
                return Some((id.clone(), None));
            }
            let update = updates.get(id.as_str()).copied();
            let background = background::is_spawn(name, input);
            let dropped =
                cut.contains(id) || (background && update.is_none() && open_tasks.contains(id));
            let outcome = match (update, result) {
                (Some("failed" | "errored"), _) => "failed",
                (Some("completed"), _) => "done",
                (Some(_), _) => "stopped",
                (None, Some(r)) if r.is_error => "failed",
                (None, None) => "stopped",
                (None, Some(_)) if dropped => "stopped",
                (None, Some(_)) => "done",
            };
            // A backgrounded call's result is only its launch ack.
            let timed = !background || update.is_some();
            let took = view
                .call_times
                .get(id)
                .filter(|_| timed)
                .and_then(|(start, end)| end.map(|end| end - start));
            Some((id.clone(), Some(line(&title(input), outcome, took))))
        })
        .collect()
}

/// The background calls still open when an exit or relaunch dropped them.
fn cut_off(items: &[TranscriptItem]) -> BTreeSet<String> {
    items
        .iter()
        .enumerate()
        .filter(|(_, it)| ends_runs(it))
        .flat_map(|(at, _)| background::tasks(&items[..at]))
        .map(|task| task.tool_use_id)
        .collect()
}

fn ends_runs(item: &TranscriptItem) -> bool {
    matches!(
        item.kind,
        ItemKind::Exit { .. } | ItemKind::Relaunched { .. }
    )
}

/// Past the last exit or relaunch, before which nothing still runs.
fn boundary(items: &[TranscriptItem]) -> usize {
    items.iter().rposition(ends_runs).map_or(0, |at| at + 1)
}

/// What a spawned session's own transcript says it waits on.
pub fn session_ask(entry: &SessionEntry, naming: Naming) -> Ask {
    let view = &entry.view;
    match &view.pending_permission {
        Some(p) if view.pending_question.is_none() => {
            Ask::permission(&p.tool_name, &p.input, naming)
        }
        _ => Ask::question(),
    }
}

/// A PTY agent `session` spawned that still has work: working, or waiting on the user.
pub fn pty_spawned_by<'a>(
    agents: &'a [PtyAgent],
    session: &'a str,
) -> impl Iterator<Item = &'a PtyAgent> {
    agents.iter().filter(move |a| {
        matches!(&a.spawned_by, Some(AgentCaller::Session { session_id }) if session_id == session)
            && !matches!(a.state, PtyAgentState::Idle | PtyAgentState::Exited)
    })
}

pub fn pty_ask(state: PtyAgentState) -> Option<Ask> {
    match state {
        PtyAgentState::AwaitingPermission => Some(Ask::words("Wants a permission")),
        PtyAgentState::AwaitingQuestion => Some(Ask::question()),
        PtyAgentState::Starting
        | PtyAgentState::Working
        | PtyAgentState::Idle
        | PtyAgentState::Exited => None,
    }
}

/// "3 agents", and how many of them wait on the user.
pub fn counts(total: usize, needy: usize) -> (String, Option<String>) {
    let agents = format!("{total} agent{}", if total == 1 { "" } else { "s" });
    let needs = (needy > 0).then(|| {
        let verb = if needy == 1 { "needs" } else { "need" };
        format!("{needy} {verb} you")
    });
    (agents, needs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::session::store::tests::restored;
    use hyprlayer_client::session::transcript::ToolResult;
    use hyprlayer_models::{ExitOutcome, SessionEvent};

    fn tool(id: &str, name: &str, input: &str, parent: Option<&str>, done: bool) -> TranscriptItem {
        TranscriptItem {
            id: format!("i-{id}"),
            seq: None,
            kind: ItemKind::Tool {
                tool_use_id: id.into(),
                name: name.into(),
                input: input.into(),
                result: done.then(|| ToolResult {
                    content: "ok".into(),
                    is_error: false,
                }),
                parent_id: parent.map(str::to_string),
                skill_body: None,
            },
        }
    }

    fn ask(tool: &str, command: &str) -> TranscriptItem {
        TranscriptItem {
            id: "ask".into(),
            seq: None,
            kind: ItemKind::Permission {
                request_id: "r".into(),
                tool_name: "Bash".into(),
                input: format!(r#"{{"command":"{command}"}}"#),
                tool_use_id: Some(tool.into()),
                decision: None,
            },
        }
    }

    #[test]
    fn a_foreground_run_shows_its_latest_call_while_the_turn_goes() {
        let items = [
            tool(
                "a",
                "Task",
                r#"{"description":"Reproduce the flake","run_in_background":false}"#,
                None,
                false,
            ),
            tool("b", "Read", r#"{"file_path":"/w/a.rs"}"#, Some("a"), true),
            tool("c", "Bash", r#"{"command":"cargo test"}"#, Some("a"), false),
        ];
        let found = running(&items, true, &[], Naming::default());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Reproduce the flake");
        assert_eq!(found[0].step, "Bash · cargo test");
        assert_eq!(found[0].ask, None);
        assert!(running(&items, false, &[], Naming::default()).is_empty());
    }

    #[test]
    fn a_background_run_waits_on_its_own_calls_ask_until_its_task_closes() {
        let mut items = vec![
            tool(
                "a",
                "Agent",
                r#"{"description":"Check the model"}"#,
                None,
                true,
            ),
            tool("b", "Bash", r#"{"command":"tlc.sh"}"#, Some("a"), false),
            ask("b", "tlc.sh"),
        ];
        let found = running(&items, false, &[], Naming::default());
        let (item, ask) = found[0].ask.clone().expect("an ask");
        assert_eq!(
            (item.as_deref(), ask.line().as_str()),
            (Some("ask"), "Wants to run tlc.sh")
        );
        items.push(TranscriptItem {
            id: "u".into(),
            seq: None,
            kind: ItemKind::TaskUpdate {
                task_id: "t".into(),
                tool_use_id: Some("a".into()),
                status: "completed".into(),
            },
        });
        assert!(running(&items, false, &[], Naming::default()).is_empty());
    }

    fn spawn(id: &str) -> Vec<SessionEvent> {
        vec![
            call(id, "Agent", r#"{"description":"Check the model"}"#, None),
            ack(id),
        ]
    }

    fn call(id: &str, name: &str, input: &str, parent: Option<&str>) -> SessionEvent {
        SessionEvent::ToolUse {
            id: id.into(),
            name: name.into(),
            input: input.into(),
            parent_id: parent.map(str::to_string),
        }
    }

    fn ack(id: &str) -> SessionEvent {
        SessionEvent::ToolResult {
            tool_use_id: id.into(),
            content: "Async agent launched".into(),
            is_error: false,
            parent_id: None,
        }
    }

    fn line_of(entry: &SessionEntry, spawned: &Spawned) -> String {
        let left = lines(entry, spawned).remove("a").flatten().expect("a line");
        left.text()
    }

    #[test]
    fn a_killed_background_agent_is_not_done() {
        let mut events = spawn("a");
        events.push(SessionEvent::Exited {
            outcome: ExitOutcome::Killed,
            code: None,
            stderr_tail: String::new(),
        });
        let entry = restored(events, false);
        assert_eq!(
            line_of(&entry, &Spawned::default()),
            "Agent · Check the model · stopped"
        );
    }

    #[test]
    fn a_relaunch_stops_the_background_agent_it_dropped() {
        let mut events = spawn("a");
        events.push(SessionEvent::Relaunched {
            quiet: false,
            reason: None,
        });
        let entry = restored(events, true);
        assert!(entry.live);
        assert_eq!(
            line_of(&entry, &Spawned::default()),
            "Agent · Check the model · stopped"
        );
    }

    #[test]
    fn a_spawned_agent_leaves_how_it_ended() {
        assert_eq!(ended(SessionState::Crashed), "failed");
        assert_eq!(ended(SessionState::SpawnFailed), "failed");
        assert_eq!(ended(SessionState::Killed), "stopped");
        assert_eq!(ended(SessionState::Interrupted), "stopped");
        assert_eq!(ended(SessionState::Completed), "done");
        assert_eq!(ended(SessionState::Running), "done");
        let events = vec![
            call(
                "a",
                "mcp__hyprlayer__spawn_agent",
                r#"{"title":"Child review"}"#,
                None,
            ),
            SessionEvent::ToolResult {
                tool_use_id: "a".into(),
                content: r#"{"sessionId":"child"}"#.into(),
                is_error: false,
                parent_id: None,
            },
        ];
        let spawned = Spawned {
            ended: [(
                "child".to_string(),
                Ended {
                    outcome: "failed",
                    took: Some(4_000.),
                },
            )]
            .into(),
            ..Spawned::default()
        };
        assert_eq!(
            line_of(&restored(events, false), &spawned),
            "Agent · Child review · failed in 0:04"
        );
    }

    #[test]
    fn a_run_is_timed_from_its_call_in_the_log() {
        let entry = restored(spawn("a"), true);
        assert_eq!(runs(&entry, Naming::default())[0].started, Some(1_000.));
    }

    #[test]
    fn a_subagents_question_turns_its_run_amber() {
        let mut events = spawn("a");
        events.push(call("q", "AskUserQuestion", "{}", Some("a")));
        events.push(SessionEvent::QuestionAsk {
            request_id: "r".into(),
            questions: Vec::new(),
            subject: None,
        });
        let found = runs(&restored(events, true), Naming::default());
        assert_eq!(
            found[0].ask.as_ref().map(|(_, ask)| ask.line()),
            Some("Waiting on an answer".into())
        );
    }

    #[test]
    fn counts_name_who_needs_the_user() {
        assert_eq!(counts(1, 0), ("1 agent".into(), None));
        assert_eq!(
            counts(3, 1),
            ("3 agents".into(), Some("1 needs you".into()))
        );
        assert_eq!(counts(3, 2).1.as_deref(), Some("2 need you"));
    }
}
