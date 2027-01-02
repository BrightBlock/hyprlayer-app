use std::sync::Arc;
use std::time::Duration;

use gpui::{App, Context, Focusable as _, Window};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::error::AppError;
use hyprlayer_client::session::transcript::{Attachment, AttachmentKind, is_terminal};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::CustomPrompt;
use hyprlayer_models::{GoalSource, LeadLaunch, LeadSend, Session, Stage, Workstream};
use hyprlayer_proto::WireError;
use hyprlayer_server::streams::{StreamRequest, StreamResponse, StreamStartOpts};
use hyprlayer_ui::input::InputContent;

use super::super::complete;
use super::super::drafts::{self, DraftToken};
use super::super::history::{self, Nav, Recall, Shown};
use super::super::store::{self, QueuedMessage, Timing};
use super::{Composer, ComposerEvent, ComposerLaunch, LEAD_OFF};
use crate::features::goals::{Launch, StartRequest, Target as GoalTarget};

const RETRY_DRAFT: Duration = Duration::from_secs(2);

#[derive(Clone, PartialEq, Eq)]
pub struct Draft {
    text: String,
    tokens: Vec<DraftToken>,
    files: Vec<Attachment>,
}

impl Draft {
    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty() && self.files.is_empty()
    }

    fn paths(&self) -> Vec<String> {
        self.files.iter().map(|f| f.path.clone()).collect()
    }
}

#[derive(Clone)]
pub(super) struct Attempt {
    id: String,
    draft: Draft,
    text: String,
    prompt_name: Option<String>,
}

pub struct Unsent {
    draft: Draft,
    error: Option<crate::error::UiError>,
    attempt: Option<Attempt>,
}

impl Composer {
    pub(super) fn end_walk(&mut self) {
        self.walk = Nav::default();
        self.recalled = None;
    }

    pub(super) fn prompts(&self, cx: &App) -> Vec<String> {
        self.entry(cx)
            .map(|e| history::user_prompts(&e.view.items))
            .unwrap_or_default()
    }

    /// What the history stack shows; `None` with no prompts, an ended session or a question.
    pub fn history(&self, cx: &App) -> Option<Shown> {
        let entry = self.entry(cx)?;
        let gone = entry.sync.as_ref().is_some_and(|s| s.gone);
        if gone || is_terminal(entry.view.state) || self.question.is_some() {
            return None;
        }
        let prompts = history::user_prompts(&entry.view.items);
        (!prompts.is_empty()).then_some(Shown {
            prompts,
            active: self.walk.index,
            hovered: self.hovered,
        })
    }

    /// `applyRecall`: the text in, focus back, the caret at its end.
    fn recall(&mut self, recall: Option<Recall>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Recall { nav, draft }) = recall else {
            return;
        };
        self.walk = nav;
        self.recalled = Some(draft.clone());
        self.set_text(&draft, draft.len(), window, cx);
        self.focus(window, cx);
    }

    /// `session.historyPrev`: only from a focused composer, with no question open.
    pub fn history_prev(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = (self.input.read(cx).focus_handle(cx)).contains_focused(window, cx);
        if !focused || self.question.is_some() {
            return;
        }
        let recall = history::prev(&self.prompts(cx), &self.walk, &self.text(cx));
        self.recall(recall, window, cx);
    }

    pub fn walking(&self) -> bool {
        self.walk.index.is_some()
    }

    /// `session.historyNext`: only while walking.
    pub fn history_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let recall = history::next(&self.prompts(cx), &self.walk);
        self.recall(recall, window, cx);
    }

    /// A stack bar's click.
    pub fn recall_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let recall = history::at(&self.prompts(cx), &self.walk, &self.text(cx), index);
        self.recall(recall, window, cx);
    }

    pub fn hover_prompt(&mut self, index: usize, over: bool, cx: &mut Context<Self>) {
        let hovered = match over {
            true => Some(index),
            false => self.hovered.filter(|&i| i != index),
        };
        if hovered != self.hovered {
            self.hovered = hovered;
            cx.notify();
        }
    }

    pub fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    pub(super) fn changed(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let tokens = self.draft_tokens(cx);
        if !self.suppress_typed_flag && !text.is_empty() && !self.default_agent_applied {
            self.person_typed = true;
        }
        let has_chat_agent = self.session.is_none() && !tokens.is_empty();
        if self.session.is_none() && self.had_chat_agent && !has_chat_agent {
            self.mark_default_agent_dismissed(cx);
        }
        self.had_chat_agent = has_chat_agent;
        // Any other text ends the walk; a recall's own change events carry the recalled text.
        if self.walk.index.is_some() && self.recalled.as_deref() != Some(text.as_str()) {
            self.end_walk();
        }
        // Kept only while that very token stays: deleted and typed again, it is a new one.
        if self.menu.dismissed != self.trigger(cx).map(|t| t.key()) {
            self.menu.dismissed = None;
        }
        self.attempt.take_if(|a| a.draft.text != text);
        let key = self.draft_key.clone();
        self.drafts
            .update(cx, |d, _| d.set_with_tokens(&key, &text, tokens));
        self.settle_returned(cx);
        self.update_session(cx, |m, cx| m.note_composer_input(&text, cx));
        self.search_files(cx);
        self.sync_agent_change(cx);
        cx.notify();
    }

    pub(super) fn set_content(
        &mut self,
        content: InputContent,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let len = content.text().len();
        let caret = caret.min(len);
        self.input.update(cx, |s, cx| {
            s.set_value(content, window, cx);
            s.set_selected_range(caret..caret, cx);
        });
        self.changed(cx);
    }

    pub(super) fn set_text(
        &mut self,
        text: &str,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_content(InputContent::new(text.to_string()), caret, window, cx);
    }

    /// Replaces the draft, caret at its end.
    pub fn set_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.set_text(text, text.len(), window, cx);
    }

    pub fn append(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let own = self.text(cx);
        let text = match own.trim().is_empty() {
            true => text.to_string(),
            false => format!("{}\n{text}", own.trim_end_matches('\n')),
        };
        self.set_draft(&text, window, cx);
    }

    pub fn type_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.insert(text.to_string(), window, cx);
        });
        self.changed(cx);
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    pub fn asking(&self, cx: &App) -> Option<(String, gpui::FocusHandle)> {
        let question = self.question.as_ref()?.read(cx);
        Some((question.request_id().to_string(), question.focus.clone()))
    }

    pub fn input_focused(&self, window: &Window, cx: &App) -> bool {
        self.input
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
    }

    pub(super) fn take_returned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (returned, on_open) = self
            .update_session(cx, |m, cx| m.returned(cx))
            .unwrap_or_default();
        if returned.is_empty() {
            return;
        }
        self.put_back(returned, on_open, window, cx);
        if self.settle_returned(cx) {
            return;
        }
        self._keep_returned = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(RETRY_DRAFT).await;
                if this
                    .update(cx, |c, cx| c.settle_returned(cx))
                    .unwrap_or(true)
                {
                    return;
                }
            }
        }));
    }

    fn put_back(
        &mut self,
        returned: Vec<QueuedMessage>,
        on_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.text(cx);
        let current_tokens = self.draft_tokens(cx);
        let current_wire = self.serialized_running_text(cx);
        let missing = (returned.iter().map(|m| m.text.as_str())).filter(|text| {
            !(on_open && (drafts::holds(&current, text) || drafts::holds(&current_wire, text)))
        });
        let mut prefix = String::new();
        let mut prefix_tokens: Vec<DraftToken> = Vec::new();
        for raw in missing {
            let (restored, r_tokens) = self.restore_helper_mentions(raw, cx);
            let trimmed = restored.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lead = restored.len() - restored.trim_start().len();
            if !prefix.is_empty() {
                prefix.push_str("\n\n");
            }
            let base = prefix.len();
            prefix.push_str(trimmed);
            for mut tok in r_tokens {
                if tok.start >= lead && tok.end <= lead + trimmed.len() {
                    tok.start = tok.start - lead + base;
                    tok.end = tok.end - lead + base;
                    prefix_tokens.push(tok);
                }
            }
        }
        let current_trimmed = current.trim();
        let (text, tokens) = if prefix.is_empty() {
            let lead = current.len() - current.trim_start().len();
            let shifted = current_tokens
                .into_iter()
                .filter_map(|mut tok| {
                    tok.start = tok.start.checked_sub(lead)?;
                    tok.end = tok.end.checked_sub(lead)?;
                    tok.matches_text(current_trimmed).then_some(tok)
                })
                .collect();
            (current_trimmed.to_string(), shifted)
        } else if current_trimmed.is_empty() {
            (prefix, prefix_tokens)
        } else {
            let lead = current.len() - current.trim_start().len();
            let shift = prefix.len() + 2;
            let joined = format!("{prefix}\n\n{current_trimmed}");
            let mut combined = prefix_tokens;
            for mut tok in current_tokens {
                if tok.start >= lead && tok.end <= lead + current_trimmed.len() {
                    tok.start = tok.start - lead + shift;
                    tok.end = tok.end - lead + shift;
                    if tok.matches_text(&joined) {
                        combined.push(tok);
                    }
                }
            }
            (joined, combined)
        };
        let had_mentions = returned
            .iter()
            .any(|m| complete::has_helper_mentions(&m.text));
        for message in returned {
            self.attachments.extend(message.attachments);
        }
        let caret = text.len();
        let content = Self::content_from_draft(&text, &tokens);
        self.set_content(content, caret, window, cx);
        if had_mentions {
            self.agents.update(cx, |q, cx| q.invalidate(cx));
        }
    }

    pub fn take_over(
        &mut self,
        unsent: Vec<QueuedMessage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !unsent.is_empty() {
            self.put_back(unsent, false, window, cx);
        }
        self.keep_draft(cx)
    }

    // WHY: what came back stays in the saved queue until the draft is on disk, or the user cleared or sent it.
    fn settle_returned(&mut self, cx: &mut Context<Self>) -> bool {
        let held = (self.session.as_ref()).is_some_and(|m| m.read(cx).holds_returned());
        let settled = !held || self.keep_draft(cx) || self.text(cx).trim().is_empty();
        if held && settled {
            self.update_session(cx, |m, cx| m.returned_kept(cx));
        }
        settled
    }

    // WHY: a rewind deletes the text from the log, so a crash must find it on disk.
    pub fn keep_draft(&self, cx: &App) -> bool {
        self.drafts.read(cx).flush()
    }

    fn sync_blocks(&self, cx: &App) -> bool {
        self.entry(cx)
            .and_then(|e| e.sync.as_ref())
            .is_some_and(|s| !s.can_send())
    }

    pub(super) fn lead_signed_out(&self, cx: &App) -> bool {
        (self.session.as_ref()).is_some_and(|m| m.read(cx).lead_signed_out())
    }

    pub(super) fn retry_lead(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.text(cx).trim().is_empty() && self.attachments.is_empty() {
            self.update_session(cx, |m, cx| m.retry_lead_auth(cx));
        } else {
            self.submit(Timing::NextStep, window, cx);
        }
    }

    pub(super) fn submit(&mut self, timing: Timing, window: &mut Window, cx: &mut Context<Self>) {
        self.send(timing, true, window, cx);
    }

    /// `handleSend`; `guarded` is false for "Send anyway", which the store defers behind a pull.
    pub(super) fn send(
        &mut self,
        timing: Timing,
        guarded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_none() && self.agent_block(cx).is_some() {
            return;
        }
        let sendable = self.has_sendable_content(cx);
        let text = if self.session.is_none() {
            self.effective_message_text(cx)
        } else {
            self.serialized_running_text(cx)
        };
        if self.clearing {
            self.after_clear = sendable.then_some(timing);
            self.error = None;
            self.sync_activity(cx);
            cx.notify();
            return;
        }
        if timing == Timing::Now && self.text(cx).trim().is_empty() && self.attachments.is_empty() {
            self.update_session(cx, |m, cx| m.send_waiting_now(cx));
            return;
        }
        if !sendable || (text.is_empty() && self.attachments.is_empty()) {
            return;
        }
        if self.question.is_some() || (guarded && self.sync_blocks(cx)) {
            return;
        }
        if self.attachments.is_empty() && self.ran_builtin(&text, window, cx) {
            return;
        }
        let project = self.project().to_string();
        let matched = complete::match_prompt(&text, &self.offered(cx))
            .map(|(prompt, typed)| (prompt.clone(), typed));
        let Some((prompt, typed)) = matched else {
            self.deliver(text, None, timing, window, cx);
            return;
        };
        if complete::pending_arg(&prompt, &typed, &project).is_some() {
            return;
        }
        self.run_prompt(
            prompt,
            typed,
            window,
            cx,
            move |this, resolved, window, cx| this.deliver_prompt(resolved, timing, window, cx),
        );
    }

    /// `pickPrompt`'s `runCustomPrompt`: a chip whose `/command` isn't its own sends its prompt
    /// straight to the session, leaving the draft as it was.
    pub fn run_pinned(
        &mut self,
        prompt: CustomPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.clearing || (self.session.is_none() && self.agent_block(cx).is_some()) {
            return;
        }
        if let Some(arg) = complete::pending_arg(&prompt, "", self.project()) {
            self.error = Some(crate::error::UiError::local(format!(
                "{} takes an argument ({arg}), which this composer can't ask for yet.",
                prompt.name
            )));
            cx.notify();
            return;
        }
        self.run_prompt(
            prompt,
            String::new(),
            window,
            cx,
            |this, resolved, window, cx| {
                if resolved.text.trim().is_empty() {
                    return;
                }
                this.error = None;
                let prompt = Some(resolved.title.clone());
                let retries = this.tried(&resolved.text, &prompt, cx).is_some();
                match this.session.clone().filter(|_| !retries) {
                    Some(model) => model.update(cx, |m, cx| {
                        m.send_message(resolved.text, Vec::new(), Some(resolved.title), cx);
                    }),
                    None => this.start(resolved.text, Some(resolved.title), window, cx),
                }
            },
        );
    }

    /// `resolveCustomPrompt`, reading the workstream's context only when the body names it.
    fn run_prompt(
        &mut self,
        prompt: CustomPrompt,
        typed: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, complete::Resolved, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let project = self.project().to_string();
        let body = complete::effective_body(&prompt, &project).to_string();
        if complete::prompt_inputs(&body).len() > 1 {
            self.error = Some(crate::error::UiError::local(format!(
                "{} takes more than one argument, which this composer can't ask for yet.",
                prompt.name
            )));
            cx.notify();
            return;
        }
        if !complete::has_vars(&body) {
            let resolved = complete::resolve(&prompt, &typed, &project, None);
            done(self, resolved, window, cx);
            return;
        }
        let Some(client) = self.client(cx) else {
            return;
        };
        let id = self.workstream.id.clone();
        let context = self
            .io
            .spawn(async move { client.workstream_prompt_context(id).await });
        cx.spawn_in(window, async move |this, cx| {
            let context = context
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let _ = this.update_in(cx, |this, window, cx| match context {
                Ok(ctx) => {
                    let resolved = complete::resolve(&prompt, &typed, &project, Some(&ctx));
                    done(this, resolved, window, cx);
                }
                Err(e) => {
                    this.error = Some(crate::error::UiError::from(e));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn deliver_prompt(
        &mut self,
        resolved: complete::Resolved,
        timing: Timing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if resolved.text.trim().is_empty() {
            self.error = Some(crate::error::UiError::local(format!(
                "{} needs an argument, so nothing to send.",
                resolved.title
            )));
            cx.notify();
            return;
        }
        self.deliver(resolved.text, Some(resolved.title), timing, window, cx);
    }

    fn deliver(
        &mut self,
        text: String,
        prompt_name: Option<String>,
        timing: Timing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        let retries = self.tried(&text, &prompt_name, cx).is_some();
        let Some(model) = self.session.clone().filter(|_| !retries) else {
            return self.start(text, prompt_name, window, cx);
        };
        let attachments = std::mem::take(&mut self.attachments);
        // While behind, `send_message` defers this send behind a pull, which sets the line again.
        self.unmark_after_pull = self.sync_blocks(cx);
        model.update(cx, |m, cx| {
            m.clear_divider(cx);
            m.clear_error(cx);
            m.send_armed(text, attachments, prompt_name, timing, cx);
        });
        self.set_text("", 0, window, cx);
        cx.emit(ComposerEvent::Sent);
    }

    pub fn draft(&self, cx: &App) -> Draft {
        let chips = self.chips(cx).into_iter().map(|chip| Attachment {
            kind: AttachmentKind::of(&chip.path),
            path: chip.path,
            name: chip.title,
        });
        Draft {
            text: self.text(cx),
            tokens: self.draft_tokens(cx),
            files: chips.chain(self.attachments.iter().cloned()).collect(),
        }
    }

    pub fn has_attachments(&self) -> bool {
        !self.attachments.is_empty()
    }

    pub fn holds_typed(&self, cx: &App) -> bool {
        !self.effective_message_text(cx).trim().is_empty() || self.has_attachments()
    }

    pub fn holds_unsent(&self, cx: &App) -> bool {
        self.holds_typed(cx) || self.chips(cx).iter().any(|chip| !chip.suggested)
    }

    pub fn keep_docs(&mut self, cx: &mut Context<Self>) {
        self.attachments = self.draft(cx).files;
        cx.notify();
    }

    fn tried(&self, text: &str, prompt_name: &Option<String>, cx: &App) -> Option<Attempt> {
        let client = self.client(cx)?;
        (self.attempt.clone())
            .filter(|_| client.server_features().lead_clear)
            .filter(|a| a.text == text && a.prompt_name == *prompt_name)
            .filter(|a| a.draft == self.draft(cx))
    }

    fn take_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Draft {
        let draft = self.draft(cx);
        self.attachments.clear();
        self.set_text("", 0, window, cx);
        draft
    }

    pub fn hand_over(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Unsent {
        let (error, attempt) = (self.error.take(), self.attempt.take());
        Unsent {
            draft: self.take_draft(window, cx),
            error,
            attempt,
        }
    }

    pub fn receive(&mut self, unsent: Unsent, window: &mut Window, cx: &mut Context<Self>) {
        let Draft {
            text,
            tokens,
            files,
        } = unsent.draft;
        let own = self.text(cx);
        let own_tokens = self.draft_tokens(cx);
        let (text, merged_tokens) = match own.trim().is_empty() {
            true => (text, tokens),
            false => {
                let (joined, mut shifted_own) =
                    drafts::ahead_of_with_tokens([text.as_str()], &own, &own_tokens);
                let leading_trim = text.len() - text.trim_start().len();
                let mut combined: Vec<DraftToken> = tokens
                    .into_iter()
                    .filter_map(|t| {
                        let start = t.start.checked_sub(leading_trim)?;
                        let end = t.end.checked_sub(leading_trim)?;
                        let next = DraftToken {
                            key: t.key,
                            name: t.name,
                            start,
                            end,
                        };
                        next.matches_text(&joined).then_some(next)
                    })
                    .collect();
                combined.append(&mut shifted_own);
                (joined, combined)
            }
        };
        for file in files {
            if !self.attachments.iter().any(|a| a.path == file.path) {
                self.attachments.push(file);
            }
        }
        self.error = unsent.error.or(self.error.take());
        let content = Self::content_from_draft(&text, &merged_tokens);
        self.set_content(content, text.len(), window, cx);
        self.attempt = unsent.attempt.filter(|a| a.draft == self.draft(cx));
    }

    /// `handleStart`: the text and attachments stay until the start succeeds.
    fn start(
        &mut self,
        text: String,
        prompt_name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_none() && self.agent_block(cx).is_some() {
            return;
        }
        let Some(client) = self.client(cx).filter(|_| !self.starting) else {
            return;
        };
        if self.panel.is_some() && !client.server_features().lead_clear {
            self.error = Some(
                AppError::server_unavailable_with(
                    "This Hyprlayer server can't start the Lead from its chat.",
                    "Update it from the Hyprlayer server panel.",
                )
                .into(),
            );
            return cx.notify();
        }
        self.starting = true;
        self.sync_activity(cx);
        let launch = self.launch.as_ref().and_then(|f| f(self.stage, cx));
        let agent_key = (self.session.is_none() && self.panel.is_none())
            .then(|| self.active_chat_token(cx).map(|(_, key, _)| key))
            .flatten();
        let harness = self.harness_for(cx);
        let allow_network = agent_key
            .as_deref()
            .is_some_and(|key| self.network_allowed_for(key, harness));
        let (workstream, stage) = (self.workstream.clone(), self.stage);
        let draft = self.draft(cx);
        let docs = draft.paths();
        let with_meta = self.connection.read(cx).transcript_sync();
        let drafted = draft.text.clone();
        let bound = self.session.is_some();
        let to_lead = bound || self.panel.is_some();
        self.attempt = (to_lead && client.server_features().lead_clear).then(|| {
            (self.tried(&text, &prompt_name, cx)).unwrap_or_else(|| Attempt {
                id: uuid::Uuid::new_v4().to_string(),
                draft,
                text: text.clone(),
                prompt_name: prompt_name.clone(),
            })
        });
        let attached = self.attachments.len();
        let reply = (self.io).spawn(start(
            client,
            workstream,
            stage,
            launch,
            agent_key,
            allow_network,
            text,
            docs,
            prompt_name,
            with_meta,
            self.attempt.clone(),
        ));
        cx.spawn_in(window, async move |this, cx| {
            let result = reply
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let _ = this.update_in(cx, |this, window, cx| {
                this.starting = false;
                this.sync_activity(cx);
                match result {
                    Ok((session, stream)) => {
                        this.attempt = None;
                        this.allow_network_for = None;
                        this.attachments
                            .drain(..attached.min(this.attachments.len()));
                        let now = this.text(cx);
                        let typed_since = match now.strip_prefix(drafted.as_str()) {
                            Some(rest) => rest.trim_start().to_string(),
                            None => now,
                        };
                        this.set_text(&typed_since, typed_since.len(), window, cx);
                        cx.emit(match bound {
                            true => ComposerEvent::Sent,
                            false => ComposerEvent::Started(
                                Box::new(session),
                                std::rc::Rc::new(std::cell::RefCell::new(stream)),
                            ),
                        });
                    }
                    Err(e) => {
                        this.attempt.take_if(|_| e.code == LEAD_OFF);
                        if e.code.starts_with("chat_agent_") {
                            this.agents.update(cx, |q, cx| q.invalidate(cx));
                        }
                        this.error = Some(crate::error::UiError::from(e));
                        cx.emit(ComposerEvent::NotStarted);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Whether there was a turn to interrupt.
    pub(super) fn interrupt(&mut self, cx: &mut Context<Self>) -> bool {
        let busy = self.entry(cx).is_some_and(|e| store::is_busy(&e.view));
        if busy {
            self.update_session(cx, |m, cx| m.interrupt(cx));
        }
        busy
    }

    /// `openGoalFromDraft`: a running session's goal targets it; an unstarted tab's starts one.
    pub(super) fn goal(&mut self, cx: &mut Context<Self>) {
        if self.clearing || (self.panel.is_some() && self.session.is_none()) {
            return;
        }
        let text = if self.session.is_none() {
            self.effective_message_text(cx)
        } else {
            self.serialized_running_text(cx)
        };
        let target = match &self.session {
            Some(model) => GoalTarget::Session {
                id: model.read(cx).id().to_string(),
            },
            None => GoalTarget::NewSession {
                stage: self.stage,
                attached: Vec::new(),
            },
        };
        cx.emit(ComposerEvent::Goal(Box::new(StartRequest {
            source: GoalSource::Composer,
            text: (!text.is_empty()).then_some(text),
            plan: None,
            phases: Vec::new(),
            manual: None,
            spec: None,
            target,
            findings: Vec::new(),
            with_validation: false,
            from_tab: None,
        })));
    }
}

/// `startSession`: opens the session, launches its harness, and hands back both its row and the
/// live stream so `SessionModel` consumes it directly without cancelling and re-opening.
/// A launch that fails still binds the tab, as `startSession` does: the session records the exit.
#[expect(clippy::too_many_arguments)]
async fn start(
    client: Arc<RpcClient>,
    workstream: Workstream,
    stage: Stage,
    launch: Option<ComposerLaunch>,
    agent_key: Option<String>,
    allow_network: bool,
    input: String,
    attached_docs: Vec<String>,
    prompt_name: Option<String>,
    with_meta: bool,
    attempt: Option<Attempt>,
) -> Result<(ActiveSession, Option<super::super::model::PreOpenedStream>), WireError> {
    if let Some(attempt) = attempt {
        let send = LeadSend {
            docs: attempt.draft.paths(),
            text: attempt.text,
            prompt_name: attempt.prompt_name,
            client_message_id: Some(attempt.id),
            launch: launch.as_ref().map(|launch| LeadLaunch {
                harness: launch.normal.harness,
                model: launch.normal.model.clone(),
                effort: launch.normal.effort.clone(),
                permission_mode: launch.normal.permission,
            }),
        };
        return (send_to_lead(&client, &workstream, send).await).map(|row| (row, None));
    }
    let (opts, fallback_model, fallback_permission) = match (agent_key, launch) {
        (
            Some(key),
            Some(ComposerLaunch {
                normal,
                agent_overrides,
            }),
        ) => (
            StreamStartOpts {
                harness: agent_overrides.harness,
                model: agent_overrides.model,
                effort: agent_overrides.effort,
                permission_mode: agent_overrides.permission,
                prompt_name,
                agent_key: Some(key),
                allow_network,
                ..StreamStartOpts::default()
            },
            normal.model,
            normal.permission,
        ),
        (Some(key), None) => (
            StreamStartOpts {
                prompt_name,
                agent_key: Some(key),
                allow_network,
                ..StreamStartOpts::default()
            },
            None,
            None,
        ),
        (None, launch) => {
            let launch = match launch {
                Some(launch) => launch.normal,
                None => Launch::from_settings(
                    client.get_app_settings().await.ok().as_ref(),
                    client.server_features().antigravity_harness,
                ),
            };
            let fallback_model = launch.model.clone();
            let fallback_permission = launch.permission;
            (
                StreamStartOpts {
                    harness: Some(launch.harness),
                    model: launch.model,
                    effort: launch.effort,
                    permission_mode: launch.permission,
                    prompt_name,
                    ..StreamStartOpts::default()
                },
                fallback_model,
                fallback_permission,
            )
        }
    };
    let request = StreamRequest::StartStageSession {
        workstream_id: workstream.id.clone(),
        stage,
        input,
        attached_docs,
        opts,
        echo_user_messages: true,
        with_meta,
        all_partials: false,
    };
    let (response, stream_id, events) = client.open_session_stream(request).await?;
    let StreamResponse::StartStageSession { session, .. } = response else {
        let _ = client.cancel_stream(stream_id).await;
        return Err(WireError::protocol(
            "start_stage_session was answered with another command's response",
        ));
    };
    if let Err(e) = client.launch_and_converse(session.id.clone()).await {
        log::warn!("session {} failed to launch: {}", session.id, e.message);
    }
    let stream = super::super::model::PreOpenedStream {
        client,
        stream_id,
        events,
        harness: session.harness,
        permission_mode: session.requested_permission_mode.or(fallback_permission),
    };
    Ok((
        ActiveSession {
            session: Session {
                model: session.model.or(fallback_model),
                ..session
            },
            workstream,
            background_pending: false,
            glance: None,
        },
        Some(stream),
    ))
}

async fn send_to_lead(
    client: &RpcClient,
    workstream: &Workstream,
    send: LeadSend,
) -> Result<ActiveSession, WireError> {
    let nonce = send.client_message_id.clone();
    // server-compat: gated on lead_clear
    let id = match (client.send_to_lead(workstream.project_path.clone(), send)).await {
        Ok(id) => id,
        Err(err) => {
            if let Some(nonce) = nonce
                && let Some((_, id)) = crate::features::lead::confirm_lead_message_stored(
                    client,
                    &workstream.project_path,
                    &nonce,
                )
                .await
            {
                id
            } else {
                return Err(err);
            }
        }
    };
    let session = (client.list_sessions(workstream.id.clone()).await?)
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| WireError::internal("the Lead is not listed"))?;
    Ok(ActiveSession {
        session,
        workstream: workstream.clone(),
        background_pending: false,
        glance: None,
    })
}
