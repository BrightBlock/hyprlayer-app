//! Antigravity's hooks only load from the user's repo or global config, so its state is read off
//! its screen and folded like another engine's hook signals.

use std::sync::{Arc, Weak};
use std::time::Duration;

use hyprlayer_models::AgentSignal;

use crate::runtime::HyprlayerRuntime;
use crate::terminal::PtySession;

// Antigravity CLI 1.5.24's footer and menu text.
const BUSY_FOOTER: &str = "esc to cancel";
const EMPTY_FOOTER: &str = "? for shortcuts";
const MENU_KEYS: &str = "↑/↓ Navigate";
const COMPLETION_KEY: &str = "tab Complete";
const PERMISSION_TITLE: &str = "Requesting permission for:";
const QUESTION_PREFIX: &str = "Question ";
/// A background task's row, listed between the input box and the footer.
const TASK_ROW: &str = "● [";
const INTERRUPTED: &str = "Interrupted · What should Antigravity CLI do instead?";

/// One repaint arrives over many writes.
const COALESCE: Duration = Duration::from_millis(100);
/// How long a finished turn has to stay on screen before it counts.
const IDLE_HOLD: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Seen {
    Ready,
    /// Idle, with text in the input box.
    Drafting,
    Interrupted,
    Working,
    Permission,
    Question,
}

impl Seen {
    fn idle(self) -> bool {
        matches!(self, Self::Ready | Self::Drafting | Self::Interrupted)
    }
}

/// `None` for a screen that says nothing about the turn: starting up, folder trust, a command menu.
pub(super) fn classify(rows: &[String]) -> Option<Seen> {
    let rows: Vec<&str> = rows
        .iter()
        .map(|r| r.trim_end())
        .filter(|r| !r.is_empty())
        .collect();
    input_box(&rows).or_else(|| prompt(&rows))
}

fn is_rule(row: &str) -> bool {
    row.starts_with("────")
}

/// The turn as the input box and the footer under it show it.
fn input_box(rows: &[&str]) -> Option<Seen> {
    let rules: Vec<usize> = (0..rows.len()).filter(|&i| is_rule(rows[i])).collect();
    let (top, footer) = rules.windows(2).rev().find_map(|pair| {
        let (footer, between) = rows[pair[1] + 1..].split_last()?;
        let boxed = rows[pair[0] + 1].starts_with('>')
            && between
                .iter()
                .all(|r| is_rule(r) || r.trim_start().starts_with(TASK_ROW));
        boxed.then_some((pair[0], *footer))
    })?;
    if footer.starts_with(BUSY_FOOTER) {
        return Some(Seen::Working);
    }
    let interrupted = rows[..top].last().is_some_and(|r| r.contains(INTERRUPTED));
    match (footer.starts_with(EMPTY_FOOTER), footer.starts_with(' ')) {
        (true, _) if interrupted => Some(Seen::Interrupted),
        (true, _) => Some(Seen::Ready),
        // A draft empties the footer's left side.
        (false, true) => Some(Seen::Drafting),
        (false, false) => None,
    }
}

fn prompt(rows: &[&str]) -> Option<Seen> {
    let keys = rows
        .iter()
        .rposition(|r| r.contains(MENU_KEYS) && !r.contains(COMPLETION_KEY))?;
    rows[..keys].iter().rev().find_map(|r| {
        let r = r.trim();
        if r == PERMISSION_TITLE {
            Some(Seen::Permission)
        } else {
            r.strip_prefix(QUESTION_PREFIX)
                .and_then(|rest| rest.split_once(": "))
                .filter(|(count, _)| count.contains('/'))
                .map(|_| Seen::Question)
        }
    })
}

/// Why a paste now would not land as a message of its own; `None` when it may go.
pub(super) fn paste_refusal(rows: &[String]) -> Option<&'static str> {
    match classify(rows) {
        Some(Seen::Ready | Seen::Interrupted | Seen::Working) => None,
        Some(Seen::Drafting) => {
            Some("the agent's input holds a person's draft, which a message would send")
        }
        Some(Seen::Permission | Seen::Question) | None => Some("the agent is showing a prompt"),
    }
}

/// The input box is up with nothing over it, so Enter sends what it holds.
pub(super) fn composing(rows: &[String]) -> bool {
    classify(rows).is_some_and(|seen| !matches!(seen, Seen::Permission | Seen::Question))
}

/// The hook events that take a launch from what was last seen to what shows now.
fn events(last: Option<Seen>, now: Seen) -> &'static [(&'static str, Option<&'static str>)] {
    match (last, now) {
        (None, seen) if seen.idle() => &[("SessionStart", None)],
        (Some(last), seen) if seen.idle() && last.idle() => &[],
        (_, Seen::Interrupted) => &[("Interrupt", None)],
        (_, Seen::Ready | Seen::Drafting) => &[("Stop", None)],
        (Some(Seen::Working), Seen::Working)
        | (Some(Seen::Permission), Seen::Permission)
        | (Some(Seen::Question), Seen::Question) => &[],
        (_, Seen::Working) => &[("UserPromptSubmit", None)],
        (_, Seen::Permission) => &[("PermissionRequest", None)],
        (_, Seen::Question) => &[("PreToolUse", Some("AskUserQuestion"))],
    }
}

/// Reports what the launch's screen shows until its PTY ends.
pub(crate) fn watch(runtime: Weak<HyprlayerRuntime>, terminal_id: String, pty: Arc<PtySession>) {
    let screen = pty.screen();
    let mut reader = pty.subscribe();
    drop(pty);
    let seen_now = move || screen.rows().and_then(|rows| classify(&rows));
    tokio::spawn(async move {
        let mut last = None;
        while reader.skip().await {
            tokio::time::sleep(COALESCE).await;
            let Some(mut now) = seen_now() else {
                continue;
            };
            if now.idle() && last.is_some_and(|l: Seen| !l.idle()) {
                tokio::time::sleep(IDLE_HOLD).await;
                match seen_now().filter(|again| again.idle()) {
                    Some(again) => now = again,
                    None => continue,
                }
            }
            let Some(rt) = runtime.upgrade() else {
                return;
            };
            for (event, tool) in events(last, now) {
                let signal = AgentSignal {
                    event: event.to_string(),
                    tool_name: tool.map(str::to_string),
                    ..Default::default()
                };
                rt.agent_control().report_pty_signal(&terminal_id, &signal);
            }
            last = Some(now);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured from Antigravity CLI 1.5.24 at 100 columns.
    const RULE: &str = "────────────────────────────────────────────────────────────────";
    const MODEL: &str = "                              auto · Gemini 4 Hydrogen · low";

    fn rows(lines: &[&str]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.replace("{rule}", RULE).replace("{model}", MODEL))
            .collect()
    }

    fn ready() -> Vec<String> {
        rows(&[
            " ┃ Gemini 4 Carbon now available!",
            " ┃ esc to dismiss",
            "{rule}",
            "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)",
            "{rule}",
            "? for shortcuts{model}",
        ])
    }

    fn drafting() -> Vec<String> {
        rows(&[
            "{rule}",
            "> Reply with exactly the word: ok",
            "  second line of the same message",
            "{rule}",
            "{model}",
        ])
    }

    fn working() -> Vec<String> {
        rows(&[
            "────────────────────────────",
            "> Run the shell command: curl -sI https://example.com",
            "⣯  Generating...",
            "{rule}",
            ">",
            "{rule}",
            "esc to cancel{model}",
        ])
    }

    fn permission() -> Vec<String> {
        rows(&[
            "────────────────────────────",
            "> Run the shell command: rm probe.txt",
            "● Ran (rm probe.txt) (ctrl+o to expand)",
            "Command",
            "{rule}",
            "Requesting permission for:",
            "   rm probe.txt",
            "Run this command?",
            "> 1. Yes, run command",
            "  4. No, cancel",
            "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
            "esc to cancel{model}",
        ])
    }

    fn question() -> Vec<String> {
        rows(&[
            "? Do you prefer red or blue?",
            "Question",
            "{rule}",
            "Question 1/1: Do you prefer red or blue?",
            "> 1. Red",
            "  2. Blue",
            "  3. Write-in...",
            "  ↑/↓ Navigate · enter Select · esc Skip",
            "esc to cancel{model}",
        ])
    }

    fn interrupted() -> Vec<String> {
        rows(&[
            "> Write a long story",
            "  ⎿  Interrupted · What should Antigravity CLI do instead?",
            "{rule}",
            ">",
            "{rule}",
            "? for shortcuts{model}",
        ])
    }

    fn background_task() -> Vec<String> {
        rows(&[
            "> Run exactly this shell command: rm -i outside.txt",
            "  The command is waiting for interactive confirmation.",
            "{rule}",
            ">",
            "{rule}",
            "  ● [12:12:43] rm -i outside.txt running",
            "{rule}",
            "? for shortcuts{model} · 1 task(s) · /tasks",
        ])
    }

    fn command_menu() -> Vec<String> {
        rows(&[
            "{rule}",
            "> /mo",
            "{rule}",
            "> /model                   Set a model",
            "  /permissions             Manage tool permissions",
            "  ↑/↓ Navigate · enter Select · tab Complete",
            "esc to cancel{model}",
        ])
    }

    fn folder_trust() -> Vec<String> {
        rows(&[
            "Accessing workspace:",
            "/path/to/ws",
            "Do you trust the contents of this project?",
            "> Yes, I trust this folder",
            "  No, exit",
            "  ↑/↓ Navigate · enter Confirm",
            "{model}",
        ])
    }

    #[test]
    fn an_empty_input_box_reads_as_ready_and_takes_a_paste() {
        assert_eq!(classify(&ready()), Some(Seen::Ready));
        assert_eq!(paste_refusal(&ready()), None);
    }

    #[test]
    fn a_draft_reads_as_idle_and_refuses_a_paste_but_not_its_enter() {
        assert_eq!(classify(&drafting()), Some(Seen::Drafting));
        assert!(paste_refusal(&drafting()).unwrap().contains("draft"));
        assert!(composing(&drafting()));
    }

    #[test]
    fn a_running_turn_reads_as_working() {
        assert_eq!(classify(&working()), Some(Seen::Working));
    }

    #[test]
    fn a_background_task_under_the_box_leaves_the_turn_ready() {
        assert_eq!(classify(&background_task()), Some(Seen::Ready));
        assert_eq!(paste_refusal(&background_task()), None);
    }

    #[test]
    fn a_permission_menu_refuses_a_paste_and_its_enter() {
        assert_eq!(classify(&permission()), Some(Seen::Permission));
        assert!(paste_refusal(&permission()).is_some());
        assert!(!composing(&permission()));
    }

    #[test]
    fn a_question_menu_refuses_a_paste_and_its_enter() {
        assert_eq!(classify(&question()), Some(Seen::Question));
        assert!(paste_refusal(&question()).is_some());
        assert!(!composing(&question()));
    }

    #[test]
    fn an_interrupted_turn_reads_as_interrupted_until_the_next_one() {
        assert_eq!(classify(&interrupted()), Some(Seen::Interrupted));
        let mut later = interrupted();
        later.insert(2, "  a later answer".into());
        assert_eq!(classify(&later), Some(Seen::Ready));
    }

    #[test]
    fn folder_trust_and_command_menus_say_nothing_and_take_no_paste() {
        for screen in [folder_trust(), command_menu(), rows(&[])] {
            assert_eq!(classify(&screen), None, "{screen:?}");
            assert!(paste_refusal(&screen).is_some());
        }
        assert!(super::super::pty_controls::folder_trust(&folder_trust()).is_some());
    }

    #[test]
    fn what_shows_next_becomes_the_events_that_get_the_agent_there() {
        let names = |last, now| -> Vec<&str> { events(last, now).iter().map(|e| e.0).collect() };
        assert_eq!(names(None, Seen::Ready), ["SessionStart"]);
        assert_eq!(names(Some(Seen::Ready), Seen::Drafting), [""; 0]);
        assert_eq!(
            names(Some(Seen::Drafting), Seen::Working),
            ["UserPromptSubmit"]
        );
        assert_eq!(names(Some(Seen::Working), Seen::Working), [""; 0]);
        assert_eq!(
            names(Some(Seen::Working), Seen::Permission),
            ["PermissionRequest"]
        );
        assert_eq!(
            names(Some(Seen::Permission), Seen::Working),
            ["UserPromptSubmit"]
        );
        assert_eq!(names(Some(Seen::Working), Seen::Question), ["PreToolUse"]);
        assert_eq!(names(Some(Seen::Working), Seen::Ready), ["Stop"]);
        assert_eq!(names(Some(Seen::Working), Seen::Interrupted), ["Interrupt"]);
        assert_eq!(names(Some(Seen::Interrupted), Seen::Ready), [""; 0]);
    }
}
