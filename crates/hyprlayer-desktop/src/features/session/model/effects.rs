use std::sync::Arc;
use std::task::Poll;

use gpui::Context;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::SessionEvent;
use hyprlayer_core::models::{QuestionAnswers, RewindReach, SessionRev};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::WatchedSession;
use hyprlayer_server::streams::{SessionEvents, SessionFrame, StreamRequest, StreamResponse};

use super::super::store::{
    self, Attached, Effect, Fetched, Fold, QueuedMessage, ReadFor, Relaunch, SendHow,
};
#[cfg(feature = "test-support")]
use super::HOLD_STOP_CHECKS;
use super::pagination::{PULL_PAGE, read_open as read_open_log, read_turns, read_whole};
use super::{
    Answered, Msg, Opened, SYNCED_FLASH, SessionModel, SessionNotice, Stream, now_ms, refused,
};

impl SessionModel {
    pub(super) fn read_open(&mut self, cx: &mut Context<Self>) {
        let (id, synced, tail) = (self.id.clone(), self.synced(cx), self.tail_reads);
        self.rpc(
            cx,
            move |client| async move {
                let (opened, active) = tokio::join!(
                    read_open_log(&client, &id, synced, tail),
                    client.list_active_sessions()
                );
                let (read, tail_refused) = opened?;
                // The server outlives the app (ADR-0009): a session it still runs is attached to.
                let live = active
                    .unwrap_or_else(|e| {
                        log::warn!(
                            "listing live sessions failed; restoring as if none were live: {}",
                            e.message
                        );
                        Vec::new()
                    })
                    .into_iter()
                    .find(|a| a.session.id == id);
                Ok(Opened {
                    read,
                    tail_refused,
                    live: live.is_some(),
                    requested: live.and_then(|a| a.session.requested_permission_mode),
                })
            },
            Msg::Opened,
        );
    }

    pub(super) fn liveness(&self, done: fn(Result<bool, WireError>) -> Msg, cx: &Context<Self>) {
        let id = self.id.clone();
        self.rpc(
            cx,
            move |client| async move {
                let active = client.list_active_sessions().await?;
                Ok(active.iter().any(|a| a.session.id == id))
            },
            done,
        );
    }

    pub(super) fn run(&mut self, effects: Vec<Effect>, cx: &mut Context<Self>) {
        for effect in effects {
            self.run_one(effect, cx);
        }
    }

    fn run_one(&mut self, effect: Effect, cx: &mut Context<Self>) {
        let id = self.id.clone();
        match effect {
            Effect::ReadLog { fold, purpose } => self.read_log(fold, purpose, cx),
            Effect::Attach { attempt } => self.attach(attempt, cx),
            Effect::Restart { relaunch, resend } => self.restart(relaunch, resend, cx),
            Effect::SetPermissionMode(mode) => {
                self.rpc(
                    cx,
                    move |client| async move {
                        client.set_session_permission_mode(id, Some(mode)).await
                    },
                    move |result| Msg::PermissionModeSet { mode, result },
                )
            }
            Effect::SetModel { model, effort } => self.fire(cx, move |client| async move {
                let wrote = match client.set_session_model(id.clone(), Some(model)).await {
                    Ok(()) => client.set_session_effort(id.clone(), effort).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = wrote {
                    log::warn!("storing {id}'s model failed: {}", e.message);
                }
            }),
            Effect::Rewind { user_turn } => self.rewind_stream(user_turn, cx),
            Effect::Detach => self.detach(),
            Effect::Send(send) => {
                let message = send.message.clone();
                let (cmid, base_rev) = (send.client_message_id.clone(), send.base_rev);
                let refused = refused(base_rev);
                if let Some(entry) = self.entry.as_mut() {
                    entry.send_receipts.insert(cmid.clone(), false);
                }
                if let Some(t) = send.message.ticket {
                    self.sending.insert(t);
                }
                let now = matches!(send.how, SendHow::HandOver { now: true });
                self.rpc_in_order(
                    cx,
                    move |client| async move {
                        if let Some(error) = refused {
                            return Err(error);
                        }
                        let docs = message.attachments.into_iter().map(|a| a.path).collect();
                        if now {
                            return client
                                // server-compat: gated on send_now
                                .send_message_now(
                                    id,
                                    message.text,
                                    docs,
                                    message.prompt_name,
                                    Some(cmid),
                                    base_rev,
                                )
                                .await;
                        }
                        client
                            .send_desktop_message(
                                id,
                                message.text,
                                docs,
                                message.prompt_name,
                                Some(cmid),
                                base_rev,
                            )
                            .await
                    },
                    move |result| Msg::Sent(send, result),
                );
            }
            Effect::SendWaitingNow => self.fire_in_order(cx, move |client| async move {
                // server-compat: gated on send_now
                if let Err(e) = client.send_queued_now(id.clone()).await {
                    log::warn!("sending {id}'s waiting messages now failed: {}", e.message);
                }
            }),
            Effect::Cancel { client_message_id } => {
                let cmid = client_message_id.clone();
                self.rpc_in_order(
                    cx,
                    move |client| async move { client.cancel_queued_message(id, cmid).await },
                    move |result| {
                        let withdrawn = result.inspect_err(|e| {
                            log::warn!("withdrawing a queued message failed: {}", e.message)
                        });
                        Msg::Cancelled(client_message_id, withdrawn.ok())
                    },
                );
            }
            Effect::Withdraw { client_message_ids } => self.rpc_in_order(
                cx,
                move |client| async move {
                    let mut taken = Vec::new();
                    for cmid in client_message_ids {
                        match client.cancel_queued_message(id.clone(), cmid.clone()).await {
                            Ok(true) => taken.push(cmid),
                            Ok(false) => {}
                            Err(e) => {
                                log::warn!("withdrawing a queued message failed: {}", e.message)
                            }
                        }
                    }
                    Ok(taken)
                },
                |result: Result<Vec<String>, WireError>| Msg::Withdrawn(result.unwrap_or_default()),
            ),
            Effect::Respond {
                request_id,
                allow,
                message,
                undo,
            } => self.rpc(
                cx,
                move |client| async move {
                    client
                        .respond_permission(id, request_id, allow, message)
                        .await
                },
                move |result| {
                    let title = if allow {
                        "Allow didn't reach the agent"
                    } else {
                        "Deny didn't reach the agent"
                    };
                    Msg::Answered(undo, title, result)
                },
            ),
            Effect::Answer {
                request_id,
                answers,
                undo,
            } => self.rpc(
                cx,
                move |client| async move { client.answer_question(id, request_id, answers).await },
                move |result| Msg::Answered(undo, "Your answer didn't reach the agent", result),
            ),
            Effect::Interrupt { declines, check } => {
                let tx = self.tx.clone();
                self.fire(cx, move |client| async move {
                    for decline in declines {
                        let declined = match decline {
                            store::Decline::Question(request_id) => {
                                let none = QuestionAnswers::default();
                                client.answer_question(id.clone(), request_id, none).await
                            }
                            store::Decline::Permission(request_id) => {
                                client
                                    .respond_permission(id.clone(), request_id, false, None)
                                    .await
                            }
                        };
                        if let Err(e) = declined {
                            log::warn!("declining {id}'s open prompt failed: {}", e.message);
                        }
                    }
                    if let Err(e) = client.interrupt_session(id.clone()).await {
                        log::warn!("interrupting {id} failed: {}", e.message);
                    }
                    if let Some(stop) = check {
                        #[cfg(feature = "test-support")]
                        if HOLD_STOP_CHECKS.load(std::sync::atomic::Ordering::Relaxed) {
                            return;
                        }
                        tokio::time::sleep(store::STOP_ESCALATION).await;
                        let _ = tx.send(Msg::StopDue(stop));
                    }
                });
            }
            Effect::Kill { for_stop } => self.fire(cx, move |client| async move {
                let killed = match for_stop && client.server_features().force_stop {
                    // server-compat: gated on force_stop
                    true => client.force_stop_session(id.clone()).await,
                    false => client.kill_session(id.clone()).await,
                };
                if let Err(e) = killed {
                    log::warn!("killing {id} failed: {}", e.message);
                }
            }),
            Effect::ReadPage { cursor } => self.rpc(
                cx,
                move |client| async move { client.list_session_turns(id, cursor, PULL_PAGE).await },
                Msg::Page,
            ),
            Effect::Reload => self.liveness(Msg::Reload, cx),
            Effect::RetryIn(delay) => {
                self.retry += 1;
                self.after(delay, Msg::RetryDue(self.retry));
            }
            Effect::Watch => self.watch.update(cx, |w, _| w.schedule()),
            Effect::FlashSynced { device } => self.after(SYNCED_FLASH, Msg::Unflash(device)),
            Effect::Returned(messages) => {
                // A handed-back reply re-arms its goal for the next composer send only.
                if let Some(goal) = messages.iter().find_map(|m| m.resume.clone()) {
                    self.armed = Some(goal);
                }
                let mine: Vec<_> = messages
                    .into_iter()
                    .filter(|m| !m.ticket.is_some_and(|t| self.acks.contains_key(&t)))
                    .collect();
                if !mine.is_empty() {
                    self.returned.extend(mine);
                    cx.emit(SessionNotice::Returned);
                }
            }
            Effect::Failed(error) => {
                cx.emit(SessionNotice::Failed(error.clone().into()));
                self.fail(error);
            }
            Effect::NeedsYou => cx.emit(SessionNotice::NeedsYou),
        }
    }

    fn read_log(&mut self, fold: Fold, purpose: ReadFor, cx: &mut Context<Self>) {
        let Some(entry) = &self.entry else {
            return;
        };
        let epoch = self.epoch;
        let (id, synced) = (self.id.clone(), self.synced(cx));
        let from = entry.sync.as_ref().map(|s| (entry.cursor, s.reset_rev));
        let catch_up = (fold == Fold::CatchUp && synced).then_some(from).flatten();
        self.rpc(
            cx,
            move |client| async move {
                if let Some((cursor, reset_rev)) = catch_up {
                    match read_turns(&client, &id, cursor, Some(reset_rev)).await {
                        Ok(Some(read)) => return Ok(Fetched::Onto(read)),
                        Ok(None) => {}
                        Err(e) if e.code == "session_epoch_advanced" => {}
                        Err(e) => return Err(e),
                    }
                }
                read_whole(&client, &id, synced).await.map(Fetched::Whole)
            },
            move |result| Msg::Read(epoch, purpose, result),
        );
    }

    fn attach(&mut self, attempt: u8, cx: &mut Context<Self>) {
        let epoch = self.epoch;
        if let Some(pre) = self.pre_opened.take() {
            let attached = Attached {
                harness: pre.harness,
                permission_mode: pre.permission_mode,
                turn_started_at: Some(now_ms()),
            };
            let _ = self.tx.send(Msg::Attached(
                epoch,
                attempt,
                Ok((attached, pre.stream_id, pre.events, pre.client)),
            ));
            return;
        }
        let Some(entry) = &self.entry else {
            return;
        };
        let request = StreamRequest::ResumeSession {
            session_id: self.id.clone(),
            model: None,
            effort: None,
            permission_mode: entry.permission_mode,
            cursor: Some(entry.cursor),
            echo_user_messages: true,
            with_meta: self.synced(cx),
            all_partials: false,
        };
        let done = move |result| Msg::Attached(epoch, attempt, result);
        self.open_stream(request, attached_answer, done, cx);
    }

    fn restart(
        &mut self,
        relaunch: Relaunch,
        resend: Option<QueuedMessage>,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = &self.entry else {
            return;
        };
        let lead_retry = (self.lead
            && relaunch.model.is_none()
            && relaunch.effort.is_none()
            && resend.is_none())
        .then(|| {
            store::failed_first_message(&entry.view)
                .map(|first| (entry.workstream_id.clone(), entry.opened_as, first))
        })
        .flatten();
        let session_id = self.id.clone();
        let epoch = self.epoch;
        let request = StreamRequest::RestartSession {
            session_id: session_id.clone(),
            model: relaunch.model,
            effort: relaunch.effort,
            permission_mode: entry.permission_mode,
            echo_user_messages: true,
            with_meta: self.synced(cx),
            all_partials: false,
        };
        if let Some((workstream_id, opened_as, first)) = lead_retry {
            enum RetryOutcome {
                Attached(super::Attach),
                LeadSwitched(String),
            }
            let command = request.command();
            self.rpc(
                cx,
                move |client| async move {
                    if client.server_features().lead_clear
                        && let Ok(leads) = client.list_leads().await
                        && let Some(lead) = leads
                            .into_iter()
                            .find(|l| l.workstream_id.as_deref() == Some(workstream_id.as_str()))
                        && lead.harness != opened_as
                    {
                        let cid = first
                            .client_message_id
                            .unwrap_or_else(|| format!("retry-{session_id}"));
                        let send = hyprlayer_models::LeadSend {
                            text: first.text,
                            docs: first.attachments.into_iter().map(|a| a.path).collect(),
                            prompt_name: first.prompt_name,
                            client_message_id: Some(cid.clone()),
                            launch: None,
                        };
                        // server-compat: gated on lead_clear
                        let id = match client.send_to_lead(lead.project_path.clone(), send).await {
                            Ok(id) => id,
                            Err(err) => {
                                match crate::features::lead::confirm_lead_message_stored(
                                    &client,
                                    &lead.project_path,
                                    &cid,
                                )
                                .await
                                {
                                    Some((_, id)) if id != session_id => id,
                                    _ => return Err(err),
                                }
                            }
                        };
                        return Ok(RetryOutcome::LeadSwitched(id));
                    }
                    let (response, stream_id, events) = client.open_session_stream(request).await?;
                    let Some(answered) = attached_answer(response) else {
                        let _ = client.cancel_stream(stream_id).await;
                        return Err(WireError::protocol(format!(
                            "{command} was answered with another command's response"
                        )));
                    };
                    Ok(RetryOutcome::Attached((
                        answered, stream_id, events, client,
                    )))
                },
                move |result| match result {
                    Ok(RetryOutcome::LeadSwitched(id)) => Msg::LeadRetried(epoch, Ok(id)),
                    Ok(RetryOutcome::Attached(attach)) => Msg::Restarted(epoch, None, Ok(attach)),
                    Err(err) => Msg::Restarted(epoch, None, Err(err)),
                },
            );
            return;
        }
        let done = move |result| Msg::Restarted(epoch, resend, result);
        self.open_stream(request, attached_answer, done, cx);
    }

    fn rewind_stream(&mut self, user_turn: u32, cx: &mut Context<Self>) {
        let Some(entry) = &self.entry else {
            return;
        };
        let request = StreamRequest::RewindSession {
            session_id: self.id.clone(),
            user_turn,
            permission_mode: entry.permission_mode,
            echo_user_messages: true,
            with_meta: self.synced(cx),
            all_partials: false,
        };
        let answer = |response: StreamResponse| match response {
            StreamResponse::RewindSession {
                live_rewound,
                agent_rewound,
                ..
            } => Some(RewindReach::answered(live_rewound, agent_rewound)),
            _ => None,
        };
        let done = move |result| Msg::Rewound(user_turn, result);
        self.open_stream(request, answer, done, cx);
    }

    fn open_stream<T: Send + 'static>(
        &self,
        request: StreamRequest,
        answer: fn(StreamResponse) -> Option<T>,
        done: impl FnOnce(Result<Answered<T>, WireError>) -> Msg + Send + 'static,
        cx: &Context<Self>,
    ) {
        let command = request.command();
        self.rpc(
            cx,
            move |client| async move {
                let (response, stream_id, events) = client.open_session_stream(request).await?;
                let Some(answered) = answer(response) else {
                    let _ = client.cancel_stream(stream_id).await;
                    return Err(WireError::protocol(format!(
                        "{command} was answered with another command's response"
                    )));
                };
                Ok((answered, stream_id, events, client))
            },
            done,
        );
    }

    pub(super) fn pump(
        &mut self,
        client: Arc<RpcClient>,
        stream_id: u64,
        mut events: SessionEvents,
        from: Drained,
    ) {
        self.detach();
        let (epoch, tx) = (self.epoch, self.tx.clone());
        let pump = self.io.handle().spawn(async move {
            match from {
                Drained::Exited => return,
                Drained::Ended => {}
                Drained::Waiting => {
                    while let Some(frame) = events.recv().await {
                        let exited = exits(&frame);
                        if tx.send(Msg::Frame(epoch, frame)).is_err() || exited {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(Msg::Ended(epoch));
        });
        self.stream = Some(Stream {
            id: stream_id,
            client,
            pump,
        });
    }

    /// Releasing also ends its server stream, which would otherwise run until the session exits.
    pub(super) fn detach(&mut self) {
        self.epoch += 1;
        if let Some(stream) = self.stream.take() {
            stream.pump.abort();
            self.io.handle().spawn(async move {
                let _ = stream.client.cancel_stream(stream.id).await;
            });
        }
    }

    /// What `watch_sessions` sends for this session.
    pub(super) fn watched(&self) -> Option<WatchedSession> {
        let entry = self.entry.as_ref()?;
        Some(WatchedSession {
            session_id: self.id.clone(),
            rev: entry.sync.as_ref().map_or(0, |s| s.local_rev),
        })
    }

    // A reply naming a revision or a turn this client hadn't heard of.
    pub(super) fn stirred(&self, reply: &SessionRev) -> bool {
        let sync = self.entry.as_ref().and_then(|e| e.sync.as_ref());
        let heard = sync.map_or(0, |s| s.local_rev.max(s.remote_rev));
        reply.working
            || reply.in_flight > 0
            || reply.rev > heard
            || reply.reset_rev > sync.map_or(0, |s| s.reset_rev)
    }

    pub(super) fn polled(&mut self, reply: Option<&SessionRev>, sent: u64, cx: &mut Context<Self>) {
        match reply {
            Some(reply) => {
                self.viewers.polled(&reply.viewers, sent);
                self.step(cx, |e, ctx| store::polled(e, reply, ctx));
            }
            None => self.step(cx, store::gone),
        }
    }
}

/// What a resume or a restart answered.
fn attached_answer(response: StreamResponse) -> Option<Attached> {
    match response {
        StreamResponse::Session {
            session,
            permission_mode,
            turn_started_at,
            ..
        } => Some(Attached {
            harness: session.harness,
            permission_mode,
            turn_started_at,
        }),
        _ => None,
    }
}

/// An exit is a stream's last frame.
fn exits(frame: &SessionFrame) -> bool {
    match frame {
        SessionFrame::Item(item) => matches!(item.event, SessionEvent::Exited { .. }),
        SessionFrame::Bare(event) => matches!(event, SessionEvent::Exited { .. }),
    }
}

/// Where `received` stopped.
pub(super) enum Drained {
    Waiting,
    Exited,
    Ended,
}

/// The frames already here when the attach is handled, as TS's `bufferedChannel` holds what
/// arrives before the resume answers. One still in flight lands after, as in TS.
pub(super) fn received(events: &mut SessionEvents) -> (Vec<SessionFrame>, Drained) {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut frames = Vec::new();
    loop {
        // Cancel-safe, so a pending poll loses nothing.
        match std::pin::pin!(events.recv()).poll(&mut cx) {
            Poll::Pending => return (frames, Drained::Waiting),
            Poll::Ready(None) => return (frames, Drained::Ended),
            Poll::Ready(Some(frame)) => {
                let exited = exits(&frame);
                frames.push(frame);
                if exited {
                    return (frames, Drained::Exited);
                }
            }
        }
    }
}
