use std::time::Instant;

use gpui::Context;
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::{RuntimeEvent, SessionEvent, SessionState};
use hyprlayer_models::{RewindReach, SessionContext, ThoughtsIndexUpdateKind};
use hyprlayer_proto::WireError;
use hyprlayer_server::streams::SessionFrame;
use tokio::sync::mpsc::UnboundedReceiver;

use super::super::store::{self, Ctx, Link};
use super::super::written;
use super::effects::received;
use super::{
    FRAME_BATCH, FrameApplied, Msg, Opened, SessionModel, SessionNotice, StreamGuard, mint, now_ms,
};
use crate::connection::Notice;
use crate::navigation::toast::Tone;

fn frame_event(frame: &SessionFrame) -> &SessionEvent {
    match frame {
        SessionFrame::Bare(event) => event,
        SessionFrame::Item(item) => &item.event,
    }
}

impl SessionModel {
    pub(super) fn notice(&mut self, notice: &Notice, cx: &mut Context<Self>) {
        match notice {
            // A dropped connection ends every stream without an `Exited`.
            Notice::Connected => {
                self.tail_reads = true;
                self.read_context(cx);
                if self.sign_in_at(cx) == super::SignInAt::Unknown {
                    self.check_logins(cx);
                }
                if self.entry.is_some() {
                    self.liveness(Msg::Reattach, cx);
                } else if self.meta.is_some() {
                    // The open read failed, or the link dropped under it.
                    self.read_open(cx);
                }
            }
            Notice::Runtime(event) => self.runtime(event, cx),
            Notice::EventsMissed => self.read_context(cx),
            Notice::Lost => {}
        }
    }

    /// A session resumed by someone else while this tab was detached (a server restart's wake
    /// lands just after the reconnect's own check): attach to it, as that check would have.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let detached = self
            .entry
            .as_ref()
            .is_some_and(|e| e.link == Link::Detached);
        if !detached || self.following {
            return;
        }
        self.following = true;
        self.liveness(Msg::Followed, cx);
    }

    fn runtime(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        match event {
            RuntimeEvent::SessionRevised {
                session_id,
                rev,
                turns,
                author,
                working,
                ..
            } if *session_id == self.id => {
                self.step(cx, |e, ctx| {
                    store::revised(e, *rev, turns, author.as_ref(), *working, ctx)
                });
                if *working {
                    self.follow(cx);
                }
            }
            RuntimeEvent::SessionReset {
                session_id, rev, ..
            } if *session_id == self.id => self.step(cx, |e, ctx| store::reset(e, *rev, ctx)),
            RuntimeEvent::SessionViewers {
                session_id,
                viewers,
            } if *session_id == self.id => {
                self.viewers.heard(viewers);
                self.structural_rev += 1;
                cx.notify();
            }
            RuntimeEvent::SessionLifecycle {
                session_id, state, ..
            } if *session_id == self.id => {
                if !is_terminal(*state) {
                    self.follow(cx);
                }
                if self.synced(cx) {
                    self.step(cx, |e, ctx| store::lifecycle(e, *state, ctx));
                }
            }
            RuntimeEvent::SessionGlance {
                session_id, glance, ..
            } if *session_id == self.id => {
                self.contexts_heard += 1;
                self.measured(glance.context, cx);
            }
            RuntimeEvent::ThoughtsIndexUpdated { update, ids } => match update {
                ThoughtsIndexUpdateKind::Updated => {
                    if let Some(ws) = self.credited() {
                        written::record(ids, &ws, cx);
                    }
                }
                ThoughtsIndexUpdateKind::Removed => written::forget(ids, cx),
                ThoughtsIndexUpdateKind::Rescanned => {}
            },
            _ => {}
        }
    }

    fn measured(&mut self, context: Option<SessionContext>, cx: &mut Context<Self>) {
        let measured = context.filter(|c| c.percent.is_some());
        if let Some(entry) = self.entry.as_mut().filter(|e| e.measured != measured) {
            entry.measured = measured;
            self.structural_rev += 1;
            cx.notify();
        }
    }

    fn read_context(&self, cx: &Context<Self>) {
        if self.entry.is_none() {
            return;
        }
        let (id, heard) = (self.id.clone(), self.contexts_heard);
        self.rpc(
            cx,
            move |client| async move {
                if !client.server_features().session_context {
                    return Ok(None);
                }
                // server-compat: gated on session_context
                client.get_session_context(id).await
            },
            move |read| Msg::ContextRead(heard, read),
        );
    }

    /// Lifecycle edge observers (`Composer`'s turn clock, `Ready`) transition on: a frame burst
    /// flushes whenever this changes so no turn start, wait or end is coalesced away.
    fn phase_key(&self) -> Option<(SessionState, bool, bool)> {
        self.entry.as_ref().map(|e| {
            (
                e.view.state,
                store::is_busy(&e.view),
                store::is_working(&e.view),
            )
        })
    }

    /// Handles `first`, then drains consecutive queued `Frame`s up to `FRAME_BATCH` while the
    /// lifecycle edge holds, settling acks, unsent persistence and notifications once for the
    /// batch. A batch containing only in-place `PartialText` appends bumps `stream_rev` alone,
    /// letting observers skip structural rebuilds. A peeked non-frame message is returned for the
    /// next update.
    pub(super) fn drain_batch(
        &mut self,
        first: Msg,
        rx: &mut UnboundedReceiver<Msg>,
        cx: &mut Context<Self>,
    ) -> Option<Msg> {
        let Msg::Frame(epoch, frame) = first else {
            self.handle(first, cx);
            return None;
        };
        let before = self.phase_key();
        let (mut any_stream, mut any_structural) = (false, false);
        let mut record = |res: FrameApplied| match res {
            FrameApplied::Ignored => {}
            FrameApplied::Stream => any_stream = true,
            FrameApplied::Structural => any_structural = true,
        };
        record(self.apply_frame(epoch, frame, cx));
        let mut next_non_frame = None;
        if self.phase_key() == before {
            for _ in 1..FRAME_BATCH {
                let Ok(next) = rx.try_recv() else {
                    break;
                };
                match next {
                    Msg::Frame(epoch, frame) => {
                        record(self.apply_frame(epoch, frame, cx));
                        if self.phase_key() != before {
                            break;
                        }
                    }
                    other => {
                        next_non_frame = Some(other);
                        break;
                    }
                }
            }
        }
        if any_structural {
            self.structural_rev += 1;
            self.finish_step(cx);
        } else if any_stream {
            self.stream_rev += 1;
            if self
                .entry
                .as_ref()
                .is_some_and(|e| store::is_working(&e.view))
            {
                self.worked_at = Some(Instant::now());
            }
            cx.notify();
        }
        next_non_frame
    }

    fn apply_frame(
        &mut self,
        epoch: u64,
        frame: SessionFrame,
        cx: &mut Context<Self>,
    ) -> FrameApplied {
        if epoch != self.epoch {
            return FrameApplied::Ignored;
        }
        let partial = match frame_event(&frame) {
            SessionEvent::PartialText { text, parent_id } => {
                Some(!text.is_empty() && parent_id.as_deref().is_none_or(str::is_empty))
            }
            _ => None,
        };
        let before = self.entry.as_ref().map(StreamGuard::of);
        let (send_now, asks_again) = (self.sends_now(cx), self.asks_again(cx));
        let effects = {
            let Some(entry) = self.entry.as_mut() else {
                return FrameApplied::Ignored;
            };
            let ctx = Ctx {
                now: now_ms(),
                self_id: Some(&self.self_id),
                mint: &mint,
                send_now,
                asks_again,
            };
            store::dispatch(entry, frame, &ctx)
        };
        let effects_empty = effects.is_empty();
        self.run(effects, cx);
        let after = self.entry.as_ref().map(StreamGuard::of);
        match (partial, effects_empty, before) {
            (Some(true), true, Some(b)) if b.open_assistant.is_some() && Some(b) == after => {
                FrameApplied::Stream
            }
            (Some(false), true, Some(b)) if Some(b) == after => FrameApplied::Ignored,
            _ => FrameApplied::Structural,
        }
    }

    fn handle_read_landed(
        &mut self,
        purpose: store::ReadFor,
        fetched: store::Fetched,
        cx: &mut Context<Self>,
    ) {
        let refresh = purpose == store::ReadFor::Refresh;
        let mut failed = false;
        self.step(cx, |e, ctx| {
            let effects = store::read_landed(e, purpose, fetched, ctx);
            failed = effects
                .iter()
                .any(|ef| matches!(ef, store::Effect::Failed(_)));
            effects
        });
        if refresh
            && !failed
            && self
                .entry
                .as_ref()
                .is_some_and(|e| store::open_failed_start(&e.view).is_some())
        {
            self.clear_error(cx);
        }
    }

    fn handle_lead_retried(&mut self, result: Result<String, WireError>, cx: &mut Context<Self>) {
        match result {
            Ok(successor) => {
                self.clear_error(cx);
                self.step(cx, |e, _| {
                    e.link = Link::Detached;
                    e.live = false;
                    Vec::new()
                });
                cx.emit(SessionNotice::LeadHandoff(successor));
            }
            Err(error) => {
                self.step(cx, |e, ctx| store::attach_failed(e, error, 0, ctx));
            }
        }
    }

    pub(super) fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Opened(result) => self.opened(result, cx),
            Msg::Read(epoch, purpose, _)
                if matches!(purpose, store::ReadFor::Resume { .. }) && epoch != self.epoch => {}
            Msg::Read(_, purpose, Ok(fetched)) => self.handle_read_landed(purpose, fetched, cx),
            Msg::Read(_, purpose, Err(error)) => {
                self.step(cx, |e, ctx| store::read_failed(e, purpose, error, ctx))
            }
            Msg::Attached(epoch, _, result) if epoch != self.epoch => {
                if let Ok((_, stream_id, _, client)) = result {
                    self.io.handle().spawn(async move {
                        let _ = client.cancel_stream(stream_id).await;
                    });
                }
            }
            Msg::Attached(_, _, Ok((attach, stream_id, mut events, client))) => {
                if self.entry.is_none() {
                    return;
                }
                self.clear_error(cx);
                let (replayed, drained) = received(&mut events);
                self.pump(client, stream_id, events, drained);
                self.step(cx, |e, ctx| store::attached(e, attach, replayed, ctx));
            }
            Msg::Attached(_, attempt, Err(error)) => {
                self.step(cx, |e, ctx| store::attach_failed(e, error, attempt, ctx))
            }
            Msg::Restarted(epoch, _, result) if epoch != self.epoch => {
                if let Ok((_, stream_id, _, client)) = result {
                    self.io.handle().spawn(async move {
                        let _ = client.cancel_stream(stream_id).await;
                    });
                }
            }
            Msg::Restarted(_, resend, Ok((attach, stream_id, mut events, client))) => {
                if self.entry.is_none() {
                    return;
                }
                self.clear_error(cx);
                let (replayed, drained) = received(&mut events);
                self.pump(client, stream_id, events, drained);
                self.step(cx, |e, ctx| store::restarted(e, attach, replayed, ctx));
                if let Some(message) = resend {
                    self.step(cx, |e, ctx| store::send_message(e, message, ctx));
                }
            }
            // Not attempt 1: a failed restart or rewind leaves the session idle rather than resuming it.
            Msg::Restarted(_, resend, Err(error)) => {
                self.step(cx, |e, ctx| {
                    // WHY: a message a sign-in stopped is in the chat, and Retry sends it again.
                    let stopped = store::message_stopped_by_auth(&e.view.items);
                    let unsent = resend.filter(|m| stopped.is_none_or(|s| s.text != m.text));
                    let mut effects = store::attach_failed(e, error, 0, ctx);
                    effects.extend(unsent.map(|m| store::Effect::Returned(vec![m])));
                    effects
                });
            }
            Msg::LeadRetried(epoch, _) if epoch != self.epoch => {}
            Msg::LeadRetried(_, result) => self.handle_lead_retried(result, cx),
            Msg::Rewound(_, Err(error)) => {
                // WHY: the session runs on, so the reattach that follows clears the composer's error.
                if error.code == "rewind_refused" {
                    let said = std::iter::once(&error.message).chain(&error.remedy);
                    cx.emit(SessionNotice::Toast {
                        title: "Not rewound",
                        body: said.cloned().collect::<Vec<_>>().join(" "),
                        tone: Tone::Warn,
                    });
                }
                self.step(cx, |e, ctx| store::attach_failed(e, error, 0, ctx))
            }
            Msg::Rewound(user_turn, Ok((reach, stream_id, mut events, client))) => {
                if self.entry.is_none() {
                    return;
                }
                self.clear_error(cx);
                if reach == RewindReach::LogOnly {
                    cx.emit(SessionNotice::Toast {
                        title: "Rewound the transcript only",
                        body: "The agent still remembers the removed turns. Its memory couldn't be truncated in place.".into(),
                        tone: Tone::Warn,
                    });
                }
                let (replayed, drained) = received(&mut events);
                self.pump(client, stream_id, events, drained);
                self.step(cx, |e, ctx| {
                    store::rewound(e, user_turn, reach, replayed, ctx)
                });
            }
            Msg::Frame(epoch, frame) if epoch == self.epoch => {
                self.step(cx, |e, ctx| store::dispatch(e, frame, ctx))
            }
            Msg::Ended(epoch) if epoch == self.epoch => {
                log::info!("session {}'s stream ended before it exited", self.id);
                self.stream = None;
                self.step(cx, |e, _| {
                    store::stream_lost(e);
                    Vec::new()
                });
            }
            Msg::Frame(..) | Msg::Ended(_) => {}
            Msg::Page(Ok(page)) => self.step(cx, |e, ctx| store::pull_page(e, page, ctx)),
            Msg::Page(Err(error)) => self.step(cx, |e, ctx| store::pull_failed(e, error, ctx)),
            Msg::Sent(send, result) => self.sent(send, result, cx),
            Msg::PermissionModeSet {
                mode,
                result: Ok(()),
            } => {
                if let Some(entry) = self.entry.as_mut() {
                    entry.confirmed_permission_mode = Some(mode);
                }
            }
            Msg::PermissionModeSet {
                result: Err(error), ..
            } if error.code == "session_not_found" => {
                if let Some(entry) = self.entry.as_mut() {
                    entry.live = false;
                }
            }
            Msg::PermissionModeSet {
                mode,
                result: Err(error),
            } => {
                log::warn!("switching {}'s mode failed: {}", self.id, error.message);
                cx.emit(SessionNotice::Toast {
                    title: "Permission mode not changed",
                    body: error.message.clone(),
                    tone: Tone::Bad,
                });
                if let Some(entry) = self.entry.as_mut()
                    && entry.permission_mode == Some(mode)
                {
                    let confirmed = entry.confirmed_permission_mode;
                    entry.permission_mode = confirmed;
                    self.structural_rev += 1;
                    cx.emit(SessionNotice::PermissionModeRolledBack {
                        rejected: mode,
                        confirmed,
                    });
                    cx.notify();
                }
            }
            Msg::Answered(_, _, Ok(())) => {}
            Msg::Answered(undo, title, Err(error)) => {
                cx.emit(SessionNotice::Toast {
                    title,
                    body: error.message.clone(),
                    tone: Tone::Bad,
                });
                self.fail(error);
                self.step(cx, |e, ctx| {
                    store::reopen_ask(e, undo, ctx);
                    Vec::new()
                });
            }
            Msg::Cancelled(_, None) => {}
            Msg::Cancelled(id, Some(withdrawn)) => {
                self.step(cx, |e, ctx| store::cancelled(e, &id, withdrawn, ctx))
            }
            Msg::Withdrawn(taken) => self.step(cx, |e, ctx| store::withdrawn(e, &taken, ctx)),
            Msg::StopDue(stop) => self.step(cx, |e, ctx| store::stop_check(e, stop, ctx)),
            Msg::Reload(Ok(live)) => self.step(cx, |e, _| store::reload(e, live)),
            Msg::Reload(Err(error)) => self.step(cx, |e, ctx| store::reload_failed(e, error, ctx)),
            Msg::Reattach(Ok(live)) => self.step(cx, |e, _| store::resync(e, live, true)),
            Msg::Followed(result) => {
                self.following = false;
                match result {
                    Ok(true) => self.step(cx, |e, _| store::follow(e)),
                    Ok(false) => {}
                    Err(error) => log::warn!(
                        "checking whether {} runs again failed: {}",
                        self.id,
                        error.message
                    ),
                }
            }
            Msg::Reattach(Err(error)) => {
                log::warn!(
                    "reattaching {} after a reconnect failed: {}",
                    self.id,
                    error.message
                )
            }
            Msg::ContextRead(heard, Ok(context)) => {
                if heard == self.contexts_heard {
                    self.measured(context, cx);
                }
            }
            Msg::ContextRead(_, Err(error)) => {
                log::warn!("reading {}'s context failed: {}", self.id, error.message)
            }
            Msg::RetryDue(retry) if retry == self.retry => self.step(cx, store::retry_due),
            Msg::RetryDue(_) => {}
            Msg::Unflash(device) => self.step(cx, |e, _| {
                store::unflash(e, &device);
                Vec::new()
            }),
            Msg::AuthChecked(check, result) => self.auth_checked(check, result, cx),
            Msg::SignInPlaced(check, result) => self.sign_in_placed(check, result, cx),
            Msg::AuthDue(check) if check == self.auth_check => {
                self.auth_polling = false;
                self.watch_auth(cx);
            }
            Msg::AuthDue(_) => {}
        }
    }

    pub(super) fn opened(&mut self, result: Result<Opened, WireError>, cx: &mut Context<Self>) {
        let Some(mut meta) = self.meta.take() else {
            return;
        };
        let opened = match result {
            Ok(opened) => opened,
            Err(error) => {
                log::error!("restoring {} failed: {}", self.id, error.message);
                self.fail(error);
                self.meta = Some(meta);
                self.structural_rev += 1;
                cx.notify();
                return;
            }
        };
        self.clear_error(cx);
        if opened.tail_refused {
            self.tail_reads = false;
        }
        // A pick of the session's own: it relaunches in the mode it last asked for.
        if opened.live {
            meta.permission_mode = opened.requested;
        }
        let ctx = Ctx {
            now: now_ms(),
            self_id: Some(&self.self_id),
            mint: &mint,
            send_now: self.sends_now(cx),
            asks_again: self.asks_again(cx),
        };
        let returned = std::mem::take(&mut meta.unsent.returned);
        let (entry, effects) = store::restore(meta, &opened.read, opened.live, &ctx);
        self.entry = Some(entry);
        if !returned.is_empty() {
            self.run(vec![store::Effect::Returned(returned)], cx);
        }
        self.watch.update(cx, |w, _| w.schedule());
        self.run(effects, cx);
        self.returned_on_open = !self.returned.is_empty();
        self.read_context(cx);
        self.keep_unsent(cx);
        self.structural_rev += 1;
        cx.notify();
    }

    pub fn clear_error(&mut self, cx: &mut Context<Self>) {
        if self.error.take().is_some() {
            cx.emit(SessionNotice::ErrorCleared);
        }
    }

    pub(super) fn fail(&mut self, error: WireError) {
        log::warn!("session {}: {}: {}", self.id, error.code, error.message);
        self.error = Some(error.into());
    }
}
