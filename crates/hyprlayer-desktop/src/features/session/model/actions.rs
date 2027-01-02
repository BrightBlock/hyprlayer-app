use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Context, Entity};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::Attachment;
use hyprlayer_core::models::{LeadCodexSignIn, QuestionAnswers};
use hyprlayer_core::{Harness, PermissionMode};
use hyprlayer_proto::WireError;

use super::super::question::QuestionDraft;
use super::super::store::{
    self, Ctx, Effect, Link, Logins, Outgoing, QueuedMessage, SessionEntry, Timing,
};
use super::{
    AUTH_POLL, Ack, Delivery, Job, Msg, SessionModel, SessionNotice, SignInAt, mint, now_ms,
};
use crate::error::UiError;
use crate::features::session::lead_sign_in;
use crate::navigation::{SignIns, SignedIn};

impl SessionModel {
    pub(super) fn signed_in(&mut self, cx: &mut Context<Self>) {
        let wanted = self
            .auth_card()
            .and_then(|harness| match self.sign_in_at(cx) {
                SignInAt::Harness => Some(SignedIn::Harness(harness.into())),
                SignInAt::Lead => Some(SignedIn::LeadCodex(
                    self.connection.read(cx).target().name(),
                )),
                SignInAt::Unknown => None,
            });
        if wanted.is_some() && wanted == cx.global::<SignIns>().latest && !self.lead_signed_out() {
            self.retry_auth(cx);
        }
    }

    pub fn send_message(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        prompt_name: Option<String>,
        cx: &mut Context<Self>,
    ) -> Delivery {
        self.send_queued(QueuedMessage::new(text, attachments, prompt_name), cx)
    }

    fn send_queued(&mut self, message: QueuedMessage, cx: &mut Context<Self>) -> Delivery {
        if self.entry.is_none() {
            return Delivery::Dropped;
        }
        self.step(cx, |e, ctx| store::send_message(e, message, ctx));
        match self.resumed() {
            Some(_) => Delivery::Taken,
            None => Delivery::Resuming,
        }
    }

    fn ticket(&mut self) -> u64 {
        self.tickets += 1;
        self.tickets
    }

    /// `await sendMessage`: `take_ack` reads how it settled. `None` with no entry to take it.
    pub fn send_tracked(
        &mut self,
        text: String,
        prompt_name: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.entry.as_ref()?;
        let ticket = self.ticket();
        self.acks.insert(ticket, Ack::Pending);
        let message = QueuedMessage {
            ticket: Some(ticket),
            ..QueuedMessage::new(text, Vec::new(), prompt_name)
        };
        self.send_queued(message, cx);
        Some(ticket)
    }

    /// A settled ack is handed over once; an unknown ticket reads as dropped.
    pub fn take_ack(&mut self, ticket: u64) -> Ack {
        match self.acks.get(&ticket) {
            Some(Ack::Pending) => Ack::Pending,
            _ => self.acks.remove(&ticket).unwrap_or(Ack::Dropped),
        }
    }

    pub(super) fn settle_acks(&mut self) {
        let Some(entry) = &self.entry else {
            return;
        };
        self.acks
            .iter_mut()
            .filter(|(ticket, ack)| **ack == Ack::Pending && !self.sending.contains(ticket))
            .for_each(|(ticket, ack)| match store::held(entry, *ticket) {
                Some(store::Held::Pending) => {}
                Some(store::Held::Queued) => *ack = Ack::Queued,
                None => *ack = Ack::Dropped,
            });
    }

    pub fn arm_resume(&mut self, goal: String) {
        self.armed = Some(goal);
    }

    /// `handleSend`'s `takeArmedResume`: the reply carries the armed goal, resumed once its send
    /// lands (so the goal's boundary waits for the reply's turn), even after a requeue. One
    /// queued behind the running turn resumes at once.
    pub fn send_armed(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        prompt_name: Option<String>,
        timing: Timing,
        cx: &mut Context<Self>,
    ) -> Delivery {
        let ticket = self.ticket();
        let message = QueuedMessage {
            ticket: Some(ticket),
            timing,
            resume: self.armed.take(),
            ..QueuedMessage::new(text, attachments, prompt_name)
        };
        // `takeArmedResume` skips a dropped send, so the goal stays armed.
        if self.entry.is_none() {
            self.armed = message.resume;
            return Delivery::Dropped;
        }
        let delivery = self.send_queued(message, cx);
        let queued = self
            .entry
            .as_mut()
            .and_then(|e| store::take_queued_resume(e, ticket));
        if let Some(goal) = queued {
            self.resume(goal, cx);
        }
        delivery
    }

    pub(super) fn resume(&self, goal: String, cx: &Context<Self>) {
        self.fire(cx, |client| async move {
            if let Err(e) = client.resume_goal(goal).await {
                log::warn!("resuming the goal after a reply failed: {}", e.message);
            }
        });
    }

    /// How a `Delivery::Resuming` send settled: `None` while its resume runs, `Some(false)` once
    /// a failed resume handed it back.
    pub fn resumed(&self) -> Option<bool> {
        let entry = self.entry.as_ref()?;
        let waiting = entry
            .deferred
            .iter()
            .any(|d| d.until == store::Until::Resumed);
        (!waiting).then_some(entry.link == Link::Attached)
    }

    pub fn send_waiting_now(&mut self, cx: &mut Context<Self>) {
        self.step(cx, store::send_waiting_now);
    }

    pub fn cancel_queued(&mut self, index: usize, cx: &mut Context<Self>) {
        self.step(cx, |e, _| store::cancel_queued_message(e, index));
    }

    /// `setDivider(sid, null)`: a send has read past the other device's turns.
    pub fn clear_divider(&mut self, cx: &mut Context<Self>) {
        if let Some(entry) = self.entry.as_mut().filter(|e| e.divider.is_some()) {
            entry.divider = None;
            self.structural_rev += 1;
            cx.notify();
        }
    }

    /// Only steps when the draft empties or fills: a step per keystroke rebuilt the transcript.
    pub fn note_composer_input(&mut self, draft: &str, cx: &mut Context<Self>) {
        let drafting = !draft.trim().is_empty();
        let flips = self.entry.as_ref().is_some_and(|e| {
            e.draft != drafting || e.sync.as_ref().is_some_and(|s| s.draft != drafting)
        });
        if flips {
            self.step(cx, |e, ctx| store::note_composer_input(e, draft, ctx));
        }
    }

    pub fn respond_permission(
        &mut self,
        request_id: &str,
        allow: bool,
        message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.step(cx, |e, ctx| {
            store::respond_permission(e, request_id, allow, message, ctx)
        });
    }

    pub fn allow_for_session(&mut self, request_id: &str, tool_name: &str, cx: &mut Context<Self>) {
        self.step(cx, |e, ctx| {
            store::allow_for_session(e, request_id, tool_name, ctx)
        });
    }

    pub fn answer_question(
        &mut self,
        request_id: &str,
        answers: QuestionAnswers,
        cx: &mut Context<Self>,
    ) {
        self.question_drafts.remove(request_id);
        self.step(cx, |e, ctx| {
            store::answer_question(e, request_id, answers, ctx)
        });
    }

    /// The ask's answers so far, made on first want. Drafts of asks no longer open are dropped.
    pub fn question_draft(
        &mut self,
        request_id: &str,
        cx: &mut Context<Self>,
    ) -> Entity<QuestionDraft> {
        let open: HashSet<&str> = (self.entry.iter())
            .flat_map(|e| {
                e.view
                    .pending_question
                    .iter()
                    .chain(&e.view.queued_questions)
            })
            .map(|q| q.request_id.as_str())
            .collect();
        self.question_drafts
            .retain(|id, _| id == request_id || open.contains(id.as_str()));
        self.question_drafts
            .entry(request_id.to_string())
            .or_insert_with(|| cx.new(|_| QuestionDraft::default()))
            .clone()
    }

    pub fn interrupt(&mut self, cx: &mut Context<Self>) {
        self.step(cx, |e, _| store::interrupt_session(e));
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.step(cx, store::stop_session);
    }

    /// Stop's escalation check, which `HOLD_STOP_CHECKS` keeps from running on its own.
    #[cfg(feature = "test-support")]
    pub fn stop_due(&mut self, cx: &mut Context<Self>) {
        self.step(cx, |e, ctx| match e.stop_unsettled {
            Some(stop) => store::stop_check(e, stop, ctx),
            None => Vec::new(),
        });
    }

    pub fn kill(&mut self, cx: &mut Context<Self>) {
        self.step(cx, store::kill_session);
    }

    pub fn pull_now(&mut self, cx: &mut Context<Self>) {
        self.step(cx, store::pull_now);
    }

    /// The status bar's permission pill.
    pub fn apply_permission_mode(
        &mut self,
        mode: PermissionMode,
        in_place: bool,
        cx: &mut Context<Self>,
    ) {
        self.step(cx, |e, _| store::apply_permission_mode(e, mode, in_place));
    }

    /// The status bar's model picker, for a harness that reads its model only at launch.
    pub fn apply_model(
        &mut self,
        model: String,
        effort: Option<String>,
        mode: Option<PermissionMode>,
        cx: &mut Context<Self>,
    ) {
        self.step(cx, |e, _| store::apply_model(e, model, effort, mode));
    }

    /// `onRewind`. Every page is read before the entry exists, so TS's `rewindRefusal` never applies.
    pub fn rewind(&mut self, item_id: &str, text: &str, cx: &mut Context<Self>) {
        let Some(entry) = &self.entry else {
            return;
        };
        let user_turn = store::user_turn(&entry.view.items, item_id);
        let first = user_turn == 1;
        // A stream already opening would race the rewind's.
        if user_turn == 0 || (!first && entry.link == Link::Resuming) {
            return;
        }
        cx.emit(SessionNotice::Rewind {
            text: text.to_string(),
            first,
        });
        if !first {
            self.step(cx, |e, ctx| store::rewind(e, user_turn, ctx));
        }
    }

    /// The sign-in card's Retry.
    pub fn retry_auth(&mut self, cx: &mut Context<Self>) {
        self.step(cx, |e, _| store::retry_auth(e));
    }

    pub fn retry_lead_auth(&mut self, cx: &mut Context<Self>) {
        self.clear_error(cx);
        self.retry_auth(cx);
        cx.notify();
    }

    /// The window came forward: the user may have just signed in elsewhere.
    pub fn check_auth(&mut self, cx: &mut Context<Self>) {
        self.check_logins(cx);
    }

    /// `forgetCard`: the turn settled with no sign-in card left.
    pub fn sign_in_card_closed(&self) -> bool {
        self.entry
            .as_ref()
            .is_some_and(|e| !store::is_working(&e.view))
            && self.auth_card().is_none()
    }

    fn auth_card(&self) -> Option<Harness> {
        let entry = self.entry.as_ref()?;
        store::open_auth_prompt(&entry.view).and(entry.harness)
    }

    pub fn lead_signed_out(&self) -> bool {
        self.error.as_ref().is_some_and(lead_sign_in::needed)
    }

    pub fn sign_in_at(&self, cx: &App) -> SignInAt {
        let features = self.connection.read(cx).server_features();
        let in_app = self.auth_card().is_some_and(|h| {
            crate::features::lead::harness::lead_sign_in_step(h, features.as_ref())
                == crate::features::lead::harness::LeadSignInStep::InAppFlow
        });
        match self.lead && in_app {
            true => self.sign_in_at,
            false => SignInAt::Harness,
        }
    }

    pub fn draws_sign_in_card(&self, cx: &App) -> bool {
        self.sign_in_at(cx) != SignInAt::Unknown && !self.lead_signed_out()
    }

    pub(super) fn sign_in_placed(
        &mut self,
        check: u64,
        result: Result<LeadCodexSignIn, WireError>,
        cx: &mut Context<Self>,
    ) {
        if check != self.auth_check {
            return;
        }
        match result {
            Ok(LeadCodexSignIn { own: true, .. }) => {
                self.sign_in_at = SignInAt::Lead;
                self.structural_rev += 1;
                cx.notify();
                self.check_logins(cx);
            }
            Ok(_) => {
                self.sign_in_at = SignInAt::Harness;
                self.structural_rev += 1;
                cx.notify();
                self.check_logins(cx);
            }
            Err(e) => {
                log::warn!("reading {}'s sign-in home failed: {}", self.id, e.message);
                if self.auth_card().is_some() {
                    self.after(AUTH_POLL, Msg::AuthDue(check));
                } else {
                    self.auth_polling = false;
                }
            }
        }
    }

    /// Starts the poll when a card shows; it stops itself once none does.
    pub(super) fn watch_auth(&mut self, cx: &mut Context<Self>) {
        if !self.auth_polling {
            self.check_logins(cx);
        }
    }

    pub(super) fn check_logins(&mut self, cx: &mut Context<Self>) {
        let Some(harness) = self.auth_card() else {
            return;
        };
        self.auth_polling = true;
        self.auth_check += 1;
        let (check, id) = (self.auth_check, self.id.clone());
        match self.sign_in_at(cx) {
            SignInAt::Unknown => self.rpc(
                cx,
                // server-compat: gated on lead_codex_sign_in
                move |client| async move { client.get_lead_codex_sign_in(id).await },
                move |result| Msg::SignInPlaced(check, result),
            ),
            SignInAt::Lead => self.rpc(
                cx,
                move |client| async move { lead_login(&client, id).await },
                move |result| Msg::AuthChecked(check, result),
            ),
            SignInAt::Harness => self.rpc(
                cx,
                move |client| async move { logins(&client, harness).await },
                move |result| Msg::AuthChecked(check, result),
            ),
        }
    }

    pub(super) fn auth_checked(
        &mut self,
        check: u64,
        result: Result<Logins, WireError>,
        cx: &mut Context<Self>,
    ) {
        if check != self.auth_check {
            return;
        }
        match result {
            Ok(logins) => {
                let mut watch = std::mem::take(&mut self.auth);
                self.step(cx, |e, _| watch.checked(e, logins));
                self.auth = watch;
            }
            Err(e) => log::warn!("checking {}'s sign-in failed: {}", self.id, e.message),
        }
        if self.auth_card().is_some() {
            self.after(AUTH_POLL, Msg::AuthDue(check));
        } else {
            self.auth_polling = false;
            self.sign_in_at = SignInAt::Unknown;
        }
    }

    /// The whole log again, attached anew if the server still runs it (Refresh).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.liveness(Msg::Reload, cx);
    }

    /// `activeWorkstreamIds`: a doc the index updates belongs to a workstream working now or lately.
    pub(super) fn credited(&self) -> Option<String> {
        const GRACE: Duration = Duration::from_secs(30);
        let entry = self.entry.as_ref()?;
        let recent = self.worked_at.is_some_and(|at| at.elapsed() <= GRACE);
        (store::is_working(&entry.view) || recent).then(|| entry.workstream_id.clone())
    }

    pub(super) fn apply_step(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SessionEntry, &Ctx) -> Vec<Effect>,
    ) -> Option<bool> {
        let (send_now, asks_again) = (self.sends_now(cx), self.asks_again(cx));
        let effects = {
            let Some(entry) = self.entry.as_mut() else {
                return None;
            };
            let ctx = Ctx {
                now: now_ms(),
                self_id: Some(&self.self_id),
                mint: &mint,
                send_now,
                asks_again,
            };
            f(entry, &ctx)
        };
        let failed = effects
            .iter()
            .any(|ef| matches!(ef, store::Effect::Failed(_)));
        self.run(effects, cx);
        Some(failed)
    }

    pub(super) fn finish_step(&mut self, cx: &mut Context<Self>) {
        if self
            .entry
            .as_ref()
            .is_some_and(|e| store::is_working(&e.view))
        {
            self.worked_at = Some(Instant::now());
            if !self.lead_signed_out() {
                self.clear_error(cx);
            }
        }
        self.settle_acks();
        self.keep_unsent(cx);
        self.watch_auth(cx);
        cx.notify();
    }

    pub(super) fn step_checked(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SessionEntry, &Ctx) -> Vec<Effect>,
    ) -> bool {
        let Some(failed) = self.apply_step(cx, f) else {
            return false;
        };
        self.structural_rev += 1;
        self.finish_step(cx);
        failed
    }

    pub(super) fn step(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SessionEntry, &Ctx) -> Vec<Effect>,
    ) {
        let _ = self.step_checked(cx, f);
    }

    pub(super) fn sent(
        &mut self,
        send: Outgoing,
        result: Result<Option<String>, WireError>,
        cx: &mut Context<Self>,
    ) {
        let ticket = send.message.ticket;
        if let Some(t) = ticket {
            self.sending.remove(&t);
        }
        let owned = ticket.filter(|t| self.acks.contains_key(t));
        let handed_back = self
            .entry
            .as_mut()
            .and_then(|entry| entry.send_receipts.remove(&send.client_message_id))
            .unwrap_or(false);
        let error = match result {
            Ok(successor) => {
                self.step(cx, |entry, ctx| {
                    if successor.is_some() {
                        store::forwarded(entry, &send.client_message_id, ctx)
                    } else {
                        store::landed(entry, &send.client_message_id);
                        if handed_back {
                            store::reask(entry, &send.client_message_id, ctx)
                        } else {
                            Vec::new()
                        }
                    }
                });
                if let Some(successor) = successor {
                    cx.emit(SessionNotice::LeadHandoff(successor));
                }
                if let Some(goal) = send.message.resume {
                    self.resume(goal, cx);
                }
                if let Some(ack) = owned.and_then(|t| self.acks.get_mut(&t)) {
                    *ack = Ack::Sent;
                }
                return;
            }
            Err(error) => error,
        };
        let shown = UiError::from(error.clone());
        // The caller toasts its own refusal, as TS's awaited send throws to it.
        self.step(cx, |e, ctx| {
            let effects = store::send_failed(e, send, error, ctx);
            match owned {
                Some(_) => effects
                    .into_iter()
                    .filter(|effect| !matches!(effect, Effect::Failed(_)))
                    .collect(),
                None => effects,
            }
        });
        if let Some(ack) = owned
            .and_then(|t| self.acks.get_mut(&t))
            .filter(|ack| **ack == Ack::Dropped)
        {
            *ack = Ack::Failed(shown);
        }
    }

    /// `keepUnsent`: the saved copy follows every change to the sends the entry holds.
    pub(super) fn keep_unsent(&mut self, cx: &mut Context<Self>) {
        let Some(unsent) = self.entry.as_ref().map(|entry| store::Unsent {
            returned: self.returned.clone(),
            ..store::unsent(entry)
        }) else {
            return;
        };
        if unsent != self.kept_last {
            self.kept_last = unsent.clone();
            let key = self.kept_key.clone();
            self.kept.update(cx, |k, _| k.set(&key, unsent));
        }
    }

    pub(super) fn client(&self, cx: &Context<Self>) -> Option<Arc<RpcClient>> {
        self.connection.read(cx).client()
    }

    pub fn sends_now(&self, cx: &App) -> bool {
        (self.entry.as_ref()).is_none_or(store::can_cut_to_send)
            && (self.connection.read(cx).client())
                .is_some_and(|client| client.server_features().send_now)
    }

    // WHY: a server without `send_repeats` forgets the ids it took in once it restarts.
    pub(super) fn asks_again(&self, cx: &App) -> bool {
        self.sends_now(cx)
            && (self.connection.read(cx).client())
                .is_some_and(|client| client.server_features().send_repeats)
    }

    pub(super) fn synced(&self, cx: &Context<Self>) -> bool {
        self.connection.read(cx).transcript_sync()
    }

    /// Runs `call` on the io thread and reports through `done`; no client fails it at once.
    pub(super) fn rpc<T, Fut>(
        &self,
        cx: &Context<Self>,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(Result<T, WireError>) -> Msg + Send + 'static,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        if let Some(job) = self.job(cx, call, done) {
            self.io.handle().spawn(job);
        }
    }

    pub(super) fn rpc_in_order<T, Fut>(
        &self,
        cx: &Context<Self>,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(Result<T, WireError>) -> Msg + Send + 'static,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        if let Some(job) = self.job(cx, call, done) {
            let _ = self.lane.send(job);
        }
    }

    fn job<T, Fut>(
        &self,
        cx: &Context<Self>,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(Result<T, WireError>) -> Msg + Send + 'static,
    ) -> Option<Job>
    where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        let tx = self.tx.clone();
        let Some(client) = self.client(cx) else {
            let _ = tx.send(done(Err(WireError::disconnected())));
            return None;
        };
        Some(Box::pin(async move {
            let _ = tx.send(done(call(client).await));
        }))
    }

    /// `rpc` with nothing to report; a call with no client is dropped.
    pub(super) fn fire<Fut>(&self, cx: &Context<Self>, call: impl FnOnce(Arc<RpcClient>) -> Fut)
    where
        Fut: Future<Output = ()> + Send + 'static,
    {
        if let Some(client) = self.client(cx) {
            self.io.handle().spawn(call(client));
        }
    }

    pub(super) fn fire_in_order<Fut>(
        &self,
        cx: &Context<Self>,
        call: impl FnOnce(Arc<RpcClient>) -> Fut,
    ) where
        Fut: Future<Output = ()> + Send + 'static,
    {
        if let Some(client) = self.client(cx) {
            let _ = self.lane.send(Box::pin(call(client)));
        }
    }

    pub(super) fn after(&self, delay: Duration, msg: Msg) {
        let tx = self.tx.clone();
        self.io.handle().spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.send(msg);
        });
    }
}

async fn lead_login(client: &RpcClient, id: String) -> Result<Logins, WireError> {
    // server-compat: gated on lead_codex_sign_in
    let status = client.get_lead_codex_sign_in(id).await?;
    Ok(status
        .signed_in
        .then(|| "codex-lead".to_string())
        .into_iter()
        .collect())
}

/// The logins `harness`'s sign-in check reports.
async fn logins(client: &RpcClient, harness: Harness) -> Result<Logins, WireError> {
    Ok(match harness {
        Harness::Claude => {
            let status = client.claude_auth_status().await?;
            status
                .connected
                .then(|| "claude".to_string())
                .into_iter()
                .collect()
        }
        Harness::Codex => {
            let probe = client.codex_probe().await?;
            probe
                .auth
                .signed_in()
                .then(|| "codex".to_string())
                .into_iter()
                .collect()
        }
        Harness::Opencode => client
            .opencode_auth_list()
            .await?
            .into_iter()
            .filter(|e| e.remedy.is_none())
            .map(|e| e.provider)
            .collect(),
        Harness::Antigravity => {
            if !client.server_features().antigravity_harness {
                return Ok(Logins::new());
            }
            // server-compat: gated on antigravity_harness
            let probe = client.antigravity_probe().await?;
            probe
                .signed_in
                .then(|| "antigravity".to_string())
                .into_iter()
                .collect()
        }
    })
}
