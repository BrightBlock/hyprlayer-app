//! `deliverReview` and `useReviewDelivery`: a change request handed to the implement agent,
//! resumed if it ended, and marked delivered only once the agent has the text.

use std::cell::Cell;
use std::collections::HashMap;
use std::time::Duration;

use gpui::{App, AsyncApp, Context, Global, Subscription};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::models::session::ExitOutcome;
use hyprlayer_core::runtime::reviews::ReviewRound;
use hyprlayer_core::{Harness, SessionEvent};
use hyprlayer_models::session::SessionLogEntry;
use hyprlayer_models::{Session, SessionState, Stage};
use hyprlayer_proto::WireError;
use hyprlayer_server::streams::StreamStartOpts;

use super::ReviewTab;
use super::flow::{harness_label, newest_implement};
use crate::error::UiError;
use crate::features::terminal::{ActionAgent, launch_in_cli, runs_in_cli};
use crate::navigation::ShellServices;
use crate::navigation::toast::{Toast, Tone};

const REVIEW_PROMPT: &str = "hyprlayer:review";
/// How long a relaunched failed start has to replay its first turn.
const REPLAY_WAIT: Duration = Duration::from_secs(30);

/// The session a round's text went to, which Resend checks before it sends or starts anything.
#[derive(Clone, Debug)]
struct Target {
    session: String,
    title: String,
    /// The `client_message_id` it went with; `None` when only its text is known.
    message_id: Option<String>,
}

/// What the last attempt at a round left.
#[derive(Clone, Debug)]
enum Prior {
    /// Nothing can hold it yet.
    None,
    /// A Resend with no record of an attempt, as after a restart: the implement session may hold it.
    Unknown,
    At(Target),
    /// A CLI agent took it, so a Resend only marks the round.
    Handed,
}

#[derive(Clone, Debug)]
enum Delivery {
    Sending,
    Stopped(Prior),
}

/// Per (workstream, round), across every surface, so no round goes out twice.
#[derive(Default)]
struct Deliveries {
    rounds: HashMap<(String, u32), Delivery>,
    /// Bumped as each attempt ends, for the surfaces that reread its mark.
    settled: u64,
}

impl Global for Deliveries {}

pub fn delivering(ws: &str, cx: &App) -> bool {
    cx.try_global::<Deliveries>().is_some_and(|d| {
        d.rounds
            .iter()
            .any(|((w, _), s)| w == ws && matches!(s, Delivery::Sending))
    })
}

/// Where a delivery got to: the session that holds or may hold the text, whether it surely took
/// it, and the error that stopped it short.
struct Outcome {
    target: Option<Target>,
    handed: bool,
    /// The implement session's, which names the agent.
    harness: Option<Harness>,
    error: Option<UiError>,
    /// The text no session took, left to a CLI agent tab, which the app opens.
    cli: Option<String>,
}

/// Where `hand_over` left the text.
enum Reached {
    /// A session holds it, or may.
    Session(Option<Target>, Result<(), UiError>),
    /// None took it, so a new session must, under this message id.
    Nothing(String),
}

/// Why a send into a session stopped short.
enum Stop {
    /// The session can't be resumed, so it won't take the text.
    Unresumable(UiError),
    /// It may hold the text, or take it on a later try.
    Failed(UiError),
}

impl Stop {
    fn error(self) -> UiError {
        match self {
            Self::Unresumable(e) | Self::Failed(e) => e,
        }
    }
}

fn mint() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// The session the round last reached, else the implement session (resumed if it ended).
async fn hand_over(
    c: &RpcClient,
    ws: &str,
    implement: Option<&Session>,
    prior: Prior,
    message: &str,
) -> Reached {
    let usable = implement.filter(|s| s.state != SessionState::SpawnFailed);
    match &prior {
        Prior::At(t) => {
            if let Some((target, sent)) = retry(c, ws, t, message).await {
                return Reached::Session(target, sent);
            }
        }
        Prior::Unknown => {
            if let Some(s) = usable {
                match logged(c, &s.id, None, message).await {
                    Ok(Logged::Holds) => return Reached::Session(Some(target(s, None)), Ok(())),
                    Ok(_) => {}
                    Err(e) => return Reached::Session(None, Err(e)),
                }
            }
        }
        Prior::Handed => return Reached::Session(None, Ok(())),
        Prior::None => {}
    }
    let id = mint();
    if let Some(s) = usable {
        match send_to(c, s, &id, message).await {
            Err(Stop::Unresumable(e)) => log::warn!(
                "resuming {} for a review failed, so a new session takes it: {}",
                s.id,
                e.message
            ),
            sent => return Reached::Session(Some(target(s, Some(id))), sent.map_err(Stop::error)),
        }
    }
    Reached::Nothing(id)
}

fn target(s: &Session, message_id: Option<String>) -> Target {
    Target {
        session: s.id.clone(),
        title: s.title.clone().unwrap_or_else(|| "Implement".into()),
        message_id,
    }
}

/// Into the session the round last reached. A review's own session takes it again, its failed
/// start relaunched; `None` passes over an implement session that can't be resumed, as a first try
/// does, or one that is gone.
async fn retry(
    c: &RpcClient,
    ws: &str,
    t: &Target,
    message: &str,
) -> Option<(Option<Target>, Result<(), UiError>)> {
    let sessions = match c.list_sessions(ws.into()).await {
        Ok(sessions) => sessions,
        Err(e) => return Some((Some(t.clone()), Err(e.into()))),
    };
    let s = sessions.into_iter().find(|s| s.id == t.session)?;
    let own = s.stage == Stage::General;
    match s.state {
        SessionState::SpawnFailed if !own => return None,
        // A start whose launch reply was lost may still be taking the text in.
        SessionState::Starting => {
            let starting = UiError {
                code: "session_starting".into(),
                message: "The session is still starting.".into(),
                remedy: None,
            };
            return Some((Some(t.clone()), Err(starting)));
        }
        _ => {}
    }
    match logged(c, &s.id, t.message_id.as_deref(), message).await {
        Ok(Logged::Holds) => return Some((Some(t.clone()), Ok(()))),
        Ok(Logged::Owed) if own => {
            let replayed = replay(c, &s, t.message_id.as_deref()).await;
            return Some((Some(t.clone()), replayed));
        }
        Ok(_) => {}
        Err(e) => return Some((Some(t.clone()), Err(e))),
    }
    let id = t.message_id.clone().unwrap_or_else(mint);
    let again = Target {
        message_id: Some(id.clone()),
        ..t.clone()
    };
    match send_to(c, &s, &id, message).await {
        Err(Stop::Unresumable(_)) if !own => None,
        sent => Some((Some(again), sent.map_err(Stop::error))),
    }
}

/// What a session's log says of the round's text.
enum Logged {
    /// Its echo, by id or else by text, with no failed start after it: a failed start logs its
    /// prompt too.
    Holds,
    /// The prompt of a start that failed before any init, which its resume replays.
    Owed,
    Missing,
}

async fn logged(
    c: &RpcClient,
    session: &str,
    id: Option<&str>,
    message: &str,
) -> Result<Logged, UiError> {
    let log = c.get_session_log(session.into()).await?;
    let echo = log.iter().rposition(|e| match &e.event {
        SessionEvent::UserMessage {
            text,
            client_message_id,
            ..
        } => match id {
            Some(id) => client_message_id.as_deref() == Some(id),
            None => text == message,
        },
        _ => false,
    });
    let Some(at) = echo else {
        return Ok(Logged::Missing);
    };
    let failed = |e: &SessionLogEntry| {
        matches!(
            e.event,
            SessionEvent::Exited {
                outcome: ExitOutcome::SpawnFailed,
                ..
            }
        )
    };
    if !log[at..].iter().any(failed) {
        return Ok(Logged::Holds);
    }
    // The server's `owes_first_turn`.
    let inited = log
        .iter()
        .any(|e| matches!(e.event, SessionEvent::Init { .. }));
    let last_exit = log.iter().rev().find_map(|e| match &e.event {
        SessionEvent::Exited { outcome, .. } => Some(*outcome),
        _ => None,
    });
    Ok(
        if !inited
            && matches!(
                last_exit,
                Some(ExitOutcome::SpawnFailed | ExitOutcome::Crashed)
            )
        {
            Logged::Owed
        } else {
            Logged::Missing
        },
    )
}

/// Relaunches a failed start, whose resume replays its first turn; done once that turn echoes.
async fn replay(c: &RpcClient, s: &Session, id: Option<&str>) -> Result<(), UiError> {
    let (_, _, _, mut events) = c
        .resume_session_stream(s.id.clone(), None, None, s.requested_permission_mode, None)
        .await?;
    let echoed = async {
        while let Some(event) = events.recv().await {
            match event {
                SessionEvent::UserMessage {
                    client_message_id, ..
                } if id.is_none() || client_message_id.as_deref() == id => return Ok(()),
                SessionEvent::Exited { .. } => break,
                _ => {}
            }
        }
        Err(UiError {
            code: "replay_failed".into(),
            message: "The session ended before it took the review.".into(),
            remedy: None,
        })
    };
    tokio::time::timeout(REPLAY_WAIT, echoed)
        .await
        .unwrap_or_else(|_| {
            Err(UiError {
                code: "replay_timed_out".into(),
                message: "The session didn't take the review in time.".into(),
                remedy: None,
            })
        })
}

/// Into `s`, resumed first unless it is live.
async fn send_to(c: &RpcClient, s: &Session, id: &str, message: &str) -> Result<(), Stop> {
    let send = || {
        c.send_user_message(
            s.id.clone(),
            message.into(),
            vec![],
            Some(REVIEW_PROMPT.into()),
            Some(id.into()),
            None,
        )
    };
    if !is_terminal(s.state) {
        match send().await {
            // Not live, as an idle row is after a server restart.
            Err(e) if e.code == "session_not_found" => {}
            sent => return sent.map_err(|e| Stop::Failed(e.into())),
        }
    }
    let resumed = c
        .resume_session_stream(s.id.clone(), None, None, s.requested_permission_mode, None)
        .await;
    match resumed {
        // Held until the text is in, as a start is held until its launch.
        Ok((_, _, _, events)) => {
            let sent = send().await;
            drop(events);
            sent.map_err(|e| Stop::Failed(e.into()))
        }
        // It may have relaunched; the next Resend checks it again.
        Err(e) if e.code == WireError::disconnected().code => Err(Stop::Failed(e.into())),
        Err(e) => Err(Stop::Unresumable(e.into())),
    }
}

/// A general session with the text as its first turn. A start is only prepared until
/// `launch_and_converse` lands, so its stream stays open until then.
async fn fresh(
    c: &RpcClient,
    ws: String,
    implement: Option<&Session>,
    id: String,
    message: String,
) -> (Option<Target>, Result<(), UiError>) {
    let opts = StreamStartOpts {
        harness: fresh_harness(c, implement).await,
        prompt_name: Some(REVIEW_PROMPT.into()),
        client_message_id: Some(id.clone()),
        ..Default::default()
    };
    let (session, _, _, events) = match c
        .start_stage_session_stream(ws, Stage::General, message, vec![], opts)
        .await
    {
        Ok(started) => started,
        Err(e) => return (None, Err(e.into())),
    };
    let target = Target {
        session: session.id.clone(),
        title: "Review".into(),
        message_id: Some(id),
    };
    let launched = c.launch_and_converse(session.id).await;
    drop(events);
    (Some(target), launched.map_err(Into::into))
}

/// The ended implement session's harness, else `effectiveHarnessKey` of the settings' default.
async fn fresh_harness(c: &RpcClient, implement: Option<&Session>) -> Option<Harness> {
    if let Some(s) = implement {
        return Some(s.harness);
    }
    let settings = c.get_bootstrap().await.ok()?.settings;
    Some(match settings.providers.default_harness.as_deref() {
        Some("opencode" | "ollama") => Harness::Opencode,
        Some("codex") => Harness::Codex,
        Some("antigravity") if c.server_features().antigravity_harness => Harness::Antigravity,
        _ => Harness::Claude,
    })
}

/// `useReviewDelivery`'s `deliver` for `ws`'s round `number`, from any surface. A round goes out
/// once across all of them; `resend` is a Resend with no attempt on record, as after a restart.
pub fn deliver(
    ws: &str,
    number: u32,
    comments: usize,
    message: String,
    resend: bool,
    cx: &mut App,
) {
    let Some(services) = cx.try_global::<ShellServices>().cloned() else {
        return;
    };
    let fail = |e: UiError, cx: &mut App| {
        let _ = services.nav.update(cx, |n, cx| n.fail(&e, cx));
    };
    let key = (ws.to_string(), number);
    let prior = match cx.default_global::<Deliveries>().rounds.get(&key) {
        Some(Delivery::Sending) => return,
        Some(Delivery::Stopped(prior)) => prior.clone(),
        None if resend => Prior::Unknown,
        None => Prior::None,
    };
    let Some(client) = services.connection.read(cx).client() else {
        return fail(
            UiError {
                code: "server_disconnected".into(),
                message: "Not delivered: not connected to the Hyprlayer server.".into(),
                remedy: None,
            },
            cx,
        );
    };
    cx.default_global::<Deliveries>()
        .rounds
        .insert(key.clone(), Delivery::Sending);
    let unknown = matches!(prior, Prior::Unknown);
    let cli = runs_in_cli(Stage::General, cx);
    let ws = ws.to_string();
    // On the io thread, so closing a surface never drops a launch or skips the mark.
    let landed = services.io.spawn(async move {
        let implement = match client.list_sessions(ws.clone()).await {
            Ok(sessions) => newest_implement(&sessions).cloned(),
            Err(e) => return stopped(None, e.into()),
        };
        let harness = implement.as_ref().map(|s| s.harness);
        let reached = hand_over(&client, &ws, implement.as_ref(), prior, &message).await;
        let (target, handed) = match reached {
            Reached::Session(target, handed) => (target, handed),
            Reached::Nothing(_) if cli => {
                return Outcome {
                    target: None,
                    handed: false,
                    harness,
                    error: None,
                    cli: Some(message),
                };
            }
            Reached::Nothing(id) => {
                fresh(&client, ws.clone(), implement.as_ref(), id, message).await
            }
        };
        let (handed, error) = match handed {
            Ok(()) => {
                let marked = client.mark_review_round_delivered(ws, number).await;
                (true, marked.err().map(UiError::from))
            }
            Err(e) => (false, Some(e)),
        };
        Outcome {
            target,
            handed,
            harness,
            error,
            cli: None,
        }
    });
    cx.spawn(async move |cx| {
        let landed = landed
            .await
            .unwrap_or_else(|_| stopped(None, UiError::cancelled()));
        let outcome = match landed.cli {
            Some(message) => by_cli(&services, &key, message, landed.harness, cx).await,
            None => landed,
        };
        cx.update(|cx| {
            let deliveries = cx.default_global::<Deliveries>();
            deliveries.settled += 1;
            match (&outcome.error, &outcome.target) {
                (None, _) => {
                    deliveries.rounds.remove(&key);
                }
                (Some(_), Some(t)) => {
                    deliveries
                        .rounds
                        .insert(key.clone(), Delivery::Stopped(Prior::At(t.clone())));
                }
                (Some(_), None) => {
                    let prior = match (outcome.handed, unknown) {
                        (true, _) => Prior::Handed,
                        (false, true) => Prior::Unknown,
                        (false, false) => Prior::None,
                    };
                    deliveries
                        .rounds
                        .insert(key.clone(), Delivery::Stopped(prior));
                }
            }
            let agent = outcome
                .harness
                .map_or("the agent", |h| harness_label(Some(h)));
            let nav = services.nav.clone();
            let _ = services.nav.update(cx, |n, cx| {
                if let Some(t) = outcome.target.as_ref().filter(|_| outcome.handed) {
                    n.select_agent_tab(&key.0, &t.session, &t.title, cx);
                }
                match &outcome.error {
                    None => n.show_toast(
                        Toast::new(
                            format!(
                                "{} sent to {agent}",
                                crate::format::plural(comments, "comment")
                            ),
                            Tone::Ok,
                        )
                        .action("Back to chat", move |_, cx| {
                            let _ = nav.update(cx, super::close);
                        })
                        .timed(),
                        cx,
                    ),
                    Some(e) => n.fail(
                        &UiError {
                            message: format!(
                                "Not delivered: {agent} didn't receive the review. {}",
                                e.message
                            ),
                            ..e.clone()
                        },
                        cx,
                    ),
                }
            });
        })
    })
    .detach();
}

fn stopped(harness: Option<Harness>, error: UiError) -> Outcome {
    Outcome {
        target: None,
        handed: false,
        harness,
        error: Some(error),
        cli: None,
    }
}

/// `deliverReview`'s CLI fallback: a Review agent tab takes the text, then the round is marked.
async fn by_cli(
    services: &ShellServices,
    (ws, number): &(String, u32),
    message: String,
    harness: Option<Harness>,
    cx: &mut AsyncApp,
) -> Outcome {
    let action = ActionAgent::new(Stage::General, "Review").input(message);
    let launched = cx.update(|cx| launch_in_cli(ws, action, cx));
    let started = match launched {
        Some(launched) => launched.wait().await,
        None => false,
    };
    if !started {
        let error = UiError {
            code: "agent_not_started".into(),
            message: "The review agent didn't start.".into(),
            remedy: None,
        };
        return stopped(harness, error);
    }
    let client = cx.update(|cx| services.connection.read(cx).client());
    let (ws, number) = (ws.clone(), *number);
    let marked = match client {
        Some(c) => (services
            .io
            .spawn(async move { c.mark_review_round_delivered(ws, number).await }))
        .await
        .map_err(|_| UiError::cancelled())
        .and_then(|marked| marked.map_err(UiError::from)),
        None => Err(UiError::disconnected()),
    };
    Outcome {
        target: None,
        handed: true,
        harness,
        error: marked.err(),
        cli: None,
    }
}

/// Calls `reread` on `cx`'s view each time a delivery settles, since its round's mark changed.
pub fn observe_settled<V: 'static>(
    reread: impl Fn(&mut V, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> Subscription {
    let seen = Cell::new(settled(cx));
    cx.observe_global::<Deliveries>(move |this, cx| {
        let now = settled(cx);
        if seen.replace(now) != now {
            reread(this, cx);
        }
    })
}

fn settled(cx: &App) -> u64 {
    cx.try_global::<Deliveries>().map_or(0, |d| d.settled)
}

impl ReviewTab {
    /// "Not delivered · Resend": the latest round, from wherever its last attempt stopped.
    pub(super) fn resend(&mut self, cx: &mut Context<Self>) {
        let Some(round) = self.data(cx).and_then(|r| r.rounds.last()).cloned() else {
            return;
        };
        if let Some(message) = round.message.clone() {
            self.deliver(&round, message, true, cx);
        }
    }

    pub(super) fn deliver(
        &mut self,
        round: &ReviewRound,
        message: String,
        resend: bool,
        cx: &mut Context<Self>,
    ) {
        let count = round.comment_count as usize;
        deliver(&self.ws, round.number, count, message, resend, cx);
        cx.notify();
    }
}
