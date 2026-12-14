//! A spawner reads and answers its own children's prompts: a composer session's asks through its
//! driver, a PTY agent's numbered prompt by driving its screen. Never above the spawner's own mode.

use std::time::Duration;

use hyprlayer_models::session::QuestionAnswers;
use hyprlayer_models::{
    PendingPrompt, PermissionMode, PromptAnswer, PromptOption, PtyAgentState, ScreenAsk,
    ScreenPrompt,
};
use tokio::time::Instant;

use super::antigravity;
use super::notices::RelayedAsk;
use super::permission_holds;
use super::pty_agents::{ANTIGRAVITY_ENGINE, PtySnapshot, asking};
use super::pty_controls::{NumberedPrompt, choose_with, numbered_prompt};
use super::spawn::author;
use super::{AgentControlService, AgentIdentity, denied};
use crate::agent::{AskReply, AskTaken};
use crate::error::{CoreError, Result};
use crate::terminal::screen::Screen;
use crate::{SessionEvent, SessionLogEntry};

const EDIT_TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
const QUESTION_TOOL: &str = "AskUserQuestion";
const PAINT_WAIT: Duration = Duration::from_secs(5);
/// How much of an unparsed prompt's screen `read_prompt` quotes, from the bottom.
const UNPARSED_ROWS: usize = 24;

/// Single-call permission approvals observed on Antigravity CLI 1.5.27.
/// Everything else (e.g. "Yes, and always allow ...", "Yes, elevate", "Yes, use Auto mode ...")
/// is treated as a standing or elevated grant and refused.
const AGY_SINGLE_ALLOW: [&str; 7] = [
    "Yes",
    "Yes, run command",
    "Yes, accept this change",
    "Yes, allow creation",
    "Yes, allow access",
    "Yes, allow tool call",
    "Yes, grant permission",
];

/// Whether a spawner in `mode` may approve `tool` for its child; denying is always open to it.
/// Approving ExitPlanMode changes the child's mode, so that stays the user's.
/// An empty/unknown tool fails closed for every non-bypass mode.
fn may_approve(mode: PermissionMode, tool: &str) -> bool {
    tool != "ExitPlanMode"
        && match mode {
            PermissionMode::BypassPermissions => true,
            _ if tool.is_empty() => false,
            PermissionMode::Plan | PermissionMode::DontAsk | PermissionMode::Default => false,
            PermissionMode::AcceptEdits => EDIT_TOOLS.contains(&tool),
            PermissionMode::Auto => true,
        }
}

/// A PTY permission option: one approval, a refusal, or a standing grant ("don't ask again").
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Allow,
    Deny,
    Standing,
}

fn choice(engine_id: &str, label: &str) -> Choice {
    match engine_id {
        ANTIGRAVITY_ENGINE => {
            if AGY_SINGLE_ALLOW.contains(&label) {
                Choice::Allow
            } else if label.starts_with("No") && !label.to_ascii_lowercase().contains("always") {
                Choice::Deny
            } else {
                Choice::Standing
            }
        }
        // Claude's exact allowlist from main: only bare "Yes" is single-call.
        _ => match label {
            "Yes" => Choice::Allow,
            l if l.starts_with("No") => Choice::Deny,
            _ => Choice::Standing,
        },
    }
}

fn screen_gone() -> CoreError {
    CoreError::PromptAnswered {
        detail: "the prompt you read is no longer showing: it was answered or withdrawn".into(),
    }
}

/// The screen of an ask no hook holds and hyprlayer can't parse: its text, and never a guessed option.
fn unparsed(screen: &Screen) -> CoreError {
    let rows = screen.rows().unwrap_or_default();
    let shown: Vec<&str> = rows
        .iter()
        .map(|r| r.trim_end())
        .skip_while(|r| r.is_empty())
        .collect();
    let tail = &shown[shown.len().saturating_sub(UNPARSED_ROWS)..];
    not_found(format!(
        "that agent shows a prompt hyprlayer couldn't parse, so it offers no options to pick; \
         relay it to the user. Its screen:\n{}",
        tail.join("\n").trim()
    ))
}

fn not_found(detail: impl Into<String>) -> CoreError {
    CoreError::PromptNotFound {
        detail: detail.into(),
    }
}

/// Asks the log shows open, oldest first.
fn open_asks(log: &[SessionLogEntry]) -> Vec<PendingPrompt> {
    log.iter().fold(Vec::new(), |mut open, entry| {
        match &entry.event {
            SessionEvent::PermissionAsk {
                request_id,
                tool_name,
                input,
                ..
            } => open.push(PendingPrompt::Permission {
                request_id: request_id.clone(),
                tool: tool_name.clone(),
                input: input.clone(),
            }),
            SessionEvent::QuestionAsk {
                request_id,
                questions,
                ..
            } => open.push(PendingPrompt::Question {
                request_id: request_id.clone(),
                questions: questions.clone(),
            }),
            SessionEvent::PermissionResolved { request_id, .. }
            | SessionEvent::QuestionAnswered { request_id, .. } => {
                open.retain(|p| prompt_id(p) != request_id)
            }
            _ => {}
        }
        open
    })
}

fn prompt_id(prompt: &PendingPrompt) -> &str {
    match prompt {
        PendingPrompt::Permission { request_id, .. }
        | PendingPrompt::Question { request_id, .. } => request_id,
    }
}

/// The tool a request asked for, `None` when the log never saw it asked.
fn asked(log: &[SessionLogEntry], request_id: &str) -> Option<String> {
    log.iter().find_map(|entry| match &entry.event {
        SessionEvent::PermissionAsk {
            request_id: id,
            tool_name,
            ..
        } if id == request_id => Some(tool_name.clone()),
        SessionEvent::QuestionAsk { request_id: id, .. } if id == request_id => {
            Some(QUESTION_TOOL.to_string())
        }
        _ => None,
    })
}

/// Hooked claude and Antigravity mirrored screens show numbered prompts hyprlayer can read and answer.
fn readable(target: &PtySnapshot) -> Result<std::sync::Arc<Screen>> {
    let screen = target.screen.clone().or_else(|| {
        (target.agent.engine_id == ANTIGRAVITY_ENGINE).then(|| target.session.screen())
    });
    target
        .agent
        .hooked
        .then_some(screen)
        .flatten()
        .ok_or_else(|| {
            denied("that agent's screen isn't one hyprlayer reads, so its prompts are the user's")
        })
}

fn parse_prompt(engine_id: &str, rows: &[String]) -> Option<NumberedPrompt> {
    match engine_id {
        ANTIGRAVITY_ENGINE => antigravity::numbered_prompt(rows),
        _ => numbered_prompt(rows),
    }
}

/// An ask signal can arrive before the TUI paints the prompt, so a read right after it waits for one.
async fn painted_prompt(
    screen: &Screen,
    engine_id: &str,
    wait: Duration,
) -> Option<NumberedPrompt> {
    let deadline = Instant::now() + wait;
    loop {
        let shown = screen
            .rows()
            .and_then(|rows| parse_prompt(engine_id, &rows));
        if shown.is_some() || Instant::now() >= deadline {
            return shown;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// agy draws menus of its own (folder trust, its survey) that no hook reports, so its screen alone
/// says whether it asks; another engine's prompt is read only while its hooks say it asks.
fn shows_prompts(target: &PtySnapshot) -> bool {
    target.agent.engine_id == ANTIGRAVITY_ENGINE || asking(target.agent.state)
}

fn screen_ask(target: &PtySnapshot, shown: &NumberedPrompt) -> ScreenAsk {
    if target.agent.engine_id == ANTIGRAVITY_ENGINE {
        return antigravity::ask_kind(shown);
    }
    match (target.agent.state, target.asks.last().map(String::as_str)) {
        (PtyAgentState::AwaitingQuestion, _) | (_, Some(QUESTION_TOOL)) => ScreenAsk::Question,
        _ => ScreenAsk::Permission,
    }
}

impl AgentControlService<'_> {
    /// The asks a session the caller spawned waits on.
    pub async fn read_session_prompts(
        &self,
        identity: &AgentIdentity,
        session_id: &str,
    ) -> Result<Vec<PendingPrompt>> {
        self.check_session(identity, session_id).await?;
        self.check_descendant(identity, session_id, false).await?;
        let prompts = self.open_session_prompts(session_id).await?;
        match prompts.is_empty() {
            true => Err(not_found("that session isn't asking anything")),
            false => Ok(prompts),
        }
    }

    /// The asks a session waits on, as its log and live driver both show them.
    pub(super) async fn open_session_prompts(
        &self,
        session_id: &str,
    ) -> Result<Vec<PendingPrompt>> {
        let live = match self.runtime.sessions().live_driver(session_id).await {
            Some(driver) => driver.pending_requests(),
            None => Some(Vec::new()),
        };
        let log = self.runtime.sessions().log(session_id).await?;
        Ok(open_asks(&log)
            .into_iter()
            .filter(|p| {
                live.as_ref()
                    .is_none_or(|ids| ids.iter().any(|id| id == prompt_id(p)))
            })
            .collect())
    }

    /// The numbered prompt a PTY agent the caller spawned shows.
    pub async fn read_pty_prompt(
        &self,
        identity: &AgentIdentity,
        terminal_id: &str,
    ) -> Result<ScreenPrompt> {
        let target = self.pty_target(identity, terminal_id).await?;
        self.check_descendant(identity, terminal_id, false).await?;
        shown_prompt(&target).await
    }

    pub async fn answer_prompt(
        &self,
        identity: &AgentIdentity,
        answer: PromptAnswer,
    ) -> Result<()> {
        match answer {
            PromptAnswer::Permission {
                session_id,
                request_id,
                allow,
                message,
            } => {
                self.answer_session(
                    identity,
                    &session_id,
                    &request_id,
                    AskReply::Permission { allow, message },
                )
                .await
            }
            PromptAnswer::Screen {
                terminal_id,
                prompt_id,
                option,
            } => {
                self.answer_screen(identity, &terminal_id, &prompt_id, option)
                    .await
            }
        }
    }

    /// `answer_question` from an agent: only a question still pending.
    pub async fn answer_session_question(
        &self,
        identity: &AgentIdentity,
        session_id: &str,
        request_id: &str,
        answers: QuestionAnswers,
    ) -> Result<()> {
        self.answer_session(identity, session_id, request_id, AskReply::Answers(answers))
            .await
    }

    async fn answer_session(
        &self,
        identity: &AgentIdentity,
        session_id: &str,
        request_id: &str,
        reply: AskReply,
    ) -> Result<()> {
        self.require_full(identity).await?;
        self.check_session(identity, session_id).await?;
        self.check_descendant(identity, session_id, false).await?;
        let log = self.runtime.sessions().log(session_id).await?;
        let tool = asked(&log, request_id)
            .ok_or_else(|| not_found(format!("that session never asked {request_id}")))?;
        if let AskReply::Permission { allow: true, .. } = reply {
            self.check_ceiling(identity, &tool).await?;
        }
        let gone = || CoreError::PromptAnswered {
            detail: format!("{request_id} was already answered or withdrawn"),
        };
        let label = self.caller_label(identity).await;
        let by = author(identity, label.clone());
        let wanted = if reply.answers_question() {
            "a permission prompt: answer it with answer_prompt"
        } else {
            "a question: answer it with answer_question"
        };
        let ask = RelayedAsk::Session {
            session_id: session_id.to_string(),
            request_id: request_id.to_string(),
        };
        self.answering(ask, async {
            let driver = self
                .runtime
                .sessions()
                .live_driver(session_id)
                .await
                .ok_or_else(gone)?;
            match driver.reply_as(request_id, reply, by)? {
                AskTaken::Answered => {
                    tracing::info!(
                        "session {session_id}: {request_id} answered by {label} ({})",
                        identity.caller.id()
                    );
                    Ok(())
                }
                AskTaken::NotPending => Err(gone()),
                AskTaken::OtherKind => Err(not_found(format!("{request_id} is {wanted}"))),
            }
        })
        .await
    }

    async fn answer_screen(
        &self,
        identity: &AgentIdentity,
        terminal_id: &str,
        prompt_id: &str,
        option: u32,
    ) -> Result<()> {
        self.require_full(identity).await?;
        let target = self.pty_target(identity, terminal_id).await?;
        self.check_descendant(identity, terminal_id, false).await?;
        if let Some(held) = target.held.clone().filter(|h| h.id == prompt_id) {
            return self.answer_held(identity, &target, held, option).await;
        }
        if hook_backed(&target) {
            return Err(screen_gone());
        }
        let screen = readable(&target)?;
        let _input = target.input.lock().await;
        let now = self
            .runtime
            .pty_agents
            .snapshot(terminal_id)
            .ok_or_else(screen_gone)?;
        let ask = RelayedAsk::Pty {
            terminal_id: terminal_id.to_string(),
            ask: now.ask,
        };
        let choose = self.choose_on_screen(identity, &screen, now, prompt_id, option);
        self.answering(ask, choose).await
    }

    /// Decides a held permission ask through its hook, which closes the engine's dialog itself.
    async fn answer_held(
        &self,
        identity: &AgentIdentity,
        target: &PtySnapshot,
        held: permission_holds::HeldAsk,
        option: u32,
    ) -> Result<()> {
        let terminal_id = target.agent.terminal_id.as_str();
        let label = self.caller_label(identity).await;
        let decision = permission_holds::decision(option, &label).ok_or_else(|| {
            not_found(format!(
                "the prompt has no option {option}; it offers 1 (allow this call) and 2 (deny it)"
            ))
        })?;
        if decision.allow {
            self.check_ceiling(identity, &held.tool).await?;
        }
        let allow = decision.allow;
        let ask = RelayedAsk::Pty {
            terminal_id: terminal_id.to_string(),
            ask: target.ask,
        };
        let agents = &self.runtime.pty_agents;
        self.answering(ask, async {
            if !agents.decide(terminal_id, &held.id, decision) {
                return Err(screen_gone());
            }
            agents.answered(terminal_id, target.ask);
            tracing::info!(
                "terminal {terminal_id}: {} {} by {label} ({}) through its hook",
                held.tool,
                if allow { "allowed" } else { "denied" },
                identity.caller.id()
            );
            Ok(())
        })
        .await
    }

    /// Picks `option` on the prompt `now` shows, never above the caller's own mode.
    async fn choose_on_screen(
        &self,
        identity: &AgentIdentity,
        screen: &std::sync::Arc<Screen>,
        now: PtySnapshot,
        prompt_id: &str,
        option: u32,
    ) -> Result<()> {
        let terminal_id = now.agent.terminal_id.as_str();
        let ask = now.ask;
        let agents = &self.runtime.pty_agents;
        let engine_id = now.agent.engine_id.clone();
        let shown = shows_prompts(&now)
            .then(|| screen.rows())
            .flatten()
            .and_then(|rows| parse_prompt(&engine_id, &rows))
            .filter(|p| p.id() == prompt_id)
            .ok_or_else(screen_gone)?;
        let label = shown
            .options
            .iter()
            .find(|(n, _)| *n == option)
            .map(|(_, label)| label.clone())
            .ok_or_else(|| {
                not_found(format!(
                    "the prompt has no option {option}; it offers 1 to {}",
                    shown.options.len()
                ))
            })?;
        let kind = screen_ask(&now, &shown);
        if kind == ScreenAsk::Unknown {
            return Err(denied(
                "that prompt isn't one hyprlayer recognises, so only the user answers it",
            ));
        }
        if kind == ScreenAsk::Permission {
            match choice(&engine_id, &label) {
                Choice::Allow => {
                    let tool = if engine_id == ANTIGRAVITY_ENGINE {
                        antigravity::permission_tool(&shown.text)
                            .map(str::to_string)
                            .unwrap_or_default()
                    } else {
                        now.asks.last().cloned().unwrap_or_default()
                    };
                    self.check_ceiling(identity, &tool).await?
                }
                Choice::Deny => {}
                Choice::Standing => {
                    return Err(denied(&format!(
                        "option {option}, \"{label}\", grants more than this one call, which only the user gives"
                    )));
                }
            }
        }
        choose_with(screen, &now.session, prompt_id, option, |rows| {
            parse_prompt(&engine_id, rows)
        })
        .await?;
        agents.answered(terminal_id, ask);
        // claude fires no hook after a deny; the settle idles it once its input box is back.
        agents.note_input(terminal_id);
        tracing::info!(
            "terminal {terminal_id}: prompt answered by {} ({}): option {option} \"{label}\"",
            self.caller_label(identity).await,
            identity.caller.id()
        );
        Ok(())
    }

    async fn check_ceiling(&self, identity: &AgentIdentity, tool: &str) -> Result<()> {
        if tool == QUESTION_TOOL {
            return Ok(());
        }
        let mode = self
            .mode_of(identity)
            .await
            .unwrap_or(PermissionMode::Default);
        match may_approve(mode, tool) {
            true => Ok(()),
            false => Err(denied(&format!(
                "approving {} is above what this agent's own {} mode allows; deny it, or ask the user",
                if tool.is_empty() { "this prompt" } else { tool },
                mode.as_str()
            ))),
        }
    }
}

/// A permission ask a hook holds, as the hook gave it; else the numbered prompt a hooked claude's
/// screen shows while it asks, or any menu an Antigravity screen shows.
pub(super) async fn shown_prompt(target: &PtySnapshot) -> Result<ScreenPrompt> {
    if let Some(held) = target.held.as_ref().filter(|_| target.agent.hooked) {
        return Ok(permission_holds::prompt(held));
    }
    if hook_backed(target) {
        return Err(match asking(target.agent.state) {
            true => not_found(
                "that agent asks something its hooks don't hold, so only the user answers it in its tab",
            ),
            false => not_found("that agent isn't asking anything"),
        });
    }
    let screen = readable(target)?;
    if !shows_prompts(target) {
        return Err(not_found("that agent isn't asking anything"));
    }
    let asked = asking(target.agent.state);
    let wait = if asked { PAINT_WAIT } else { Duration::ZERO };
    let shown = painted_prompt(&screen, &target.agent.engine_id, wait)
        .await
        .ok_or_else(|| match asked {
            true => unparsed(&screen),
            false => not_found("that agent isn't asking anything"),
        })?;
    let kind = screen_ask(target, &shown);
    let tool = match target.agent.engine_id.as_str() {
        ANTIGRAVITY_ENGINE => match kind {
            ScreenAsk::Permission => antigravity::permission_tool(&shown.text).map(str::to_string),
            ScreenAsk::Question | ScreenAsk::Unknown => None,
        },
        _ => target.asks.last().cloned(),
    };
    let prompt_id = shown.id();
    // An unrecognised prompt is relayed as its text alone: no option of it is hyprlayer's to pick.
    let options = match kind {
        ScreenAsk::Unknown => Vec::new(),
        _ => shown
            .options
            .into_iter()
            .map(|(number, label)| PromptOption { number, label })
            .collect(),
    };
    Ok(ScreenPrompt {
        kind,
        prompt_id,
        tool,
        text: shown.text,
        options,
    })
}

/// An engine whose asks reach hyprlayer only through its hooks or its own API, never its screen:
/// opencode, and a codex over its app-server. What no hold carries stays the user's.
fn hook_backed(target: &PtySnapshot) -> bool {
    target.agent.hooked
        && (target.remote.is_some() || target.agent.engine_id == super::pty_agents::OPENCODE_ENGINE)
}
