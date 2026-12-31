use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Weak};

use hyprlayer_models::Harness;
use hyprlayer_models::agent_control::AgentCaller;
use hyprlayer_models::session::ClientRef;

use crate::agent::AgentDriver;
use crate::claude::driver::messages_read;
use crate::error::Result;
use crate::runtime::HyprlayerRuntime;
use crate::runtime::agent_control::notice_author;
use crate::runtime::agent_control::notices::is_stale_notice;
use crate::store::{Db, HeldMessage};

use super::service::blocking;
use super::wake::{client_environment, is_a_goals, stays_stopped};

const EXCERPT_CHARS: usize = 200;

/// Who sent an agent's message, so it hears back if the message is never read.
#[derive(Debug, Clone)]
pub struct MessageSender {
    pub caller: AgentCaller,
    pub project_path: String,
}

/// A message no client keeps a copy of, recorded until claude takes it in.
pub(super) struct Hold<'a> {
    pub nonce: &'a str,
    pub text: &'a str,
    pub prompt_name: Option<&'a str>,
    pub attachments: &'a [String],
    pub author: Option<ClientRef>,
    pub sender: Option<MessageSender>,
    pub from_person: bool,
}

pub(super) async fn hold(rt: &HyprlayerRuntime, session_id: &str, hold: Hold<'_>) {
    let (sender, project_path) = match hold.sender {
        Some(sender) => (Some(sender.caller), Some(sender.project_path)),
        None => (None, None),
    };
    let held = HeldMessage {
        session_id: session_id.to_string(),
        nonce: hold.nonce.to_string(),
        text: hold.text.to_string(),
        prompt_name: hold.prompt_name.map(str::to_string),
        attachments: hold.attachments.to_vec(),
        author: hold.author,
        sender,
        project_path,
        resent: false,
        from_person: hold.from_person,
    };
    let db = rt.db.clone();
    if let Err(e) = blocking(move || db.hold_message(&held)).await {
        tracing::warn!("session {session_id}: a held message was not recorded: {e}");
    }
}

pub(super) async fn release(rt: &HyprlayerRuntime, session_id: &str, nonce: &str) {
    let (db, sid, nonce) = (rt.db.clone(), session_id.to_string(), nonce.to_string());
    if let Err(e) = blocking(move || db.release_held(&sid, &nonce)).await {
        tracing::warn!("session {session_id}: a delivered message stays recorded as held: {e}");
    }
}

// WHY: the echo that shows the message may still be on its way to the log, and a crash that found
// neither the echo nor the row would lose the message.
pub(super) async fn read(rt: &HyprlayerRuntime, session_id: &str, id: &str) {
    if let Err(e) = rt.session_actors.settle_arrivals(session_id).await {
        tracing::warn!("session {session_id}: message {id} was read, and stays held: {e}");
        return;
    }
    if let Err(e) = rt.agent_control().note_held_read(session_id, id).await {
        tracing::warn!("session {session_id}: message {id} was read, and stays held: {e}");
    }
}

/// Holds `text` for the session's next relaunch, or sends it now if one has come meanwhile.
pub(crate) async fn keep_for_relaunch(
    rt: &HyprlayerRuntime,
    session_id: &str,
    text: &str,
    author: ClientRef,
) {
    let nonce = keep_across_restart(rt, session_id, text, author).await;
    if !rt.child_notices.is_server_stopping() {
        recover_late_hold(rt, session_id, &nonce).await;
    }
}

pub(crate) async fn keep_across_restart(
    rt: &HyprlayerRuntime,
    session_id: &str,
    text: &str,
    author: ClientRef,
) -> String {
    let nonce = uuid::Uuid::new_v4().to_string();
    let kept = Hold {
        nonce: &nonce,
        text,
        prompt_name: None,
        attachments: &[],
        author: Some(author),
        sender: None,
        from_person: false,
    };
    hold(rt, session_id, kept).await;
    nonce
}

pub(crate) async fn has_notices(rt: &HyprlayerRuntime, session_id: &str) -> bool {
    let (db, sid) = (rt.db.clone(), session_id.to_string());
    blocking(move || db.held_messages(&sid))
        .await
        .is_ok_and(|held| held.iter().any(is_notice))
}

/// Sends the session's live harness each notice it has not been given, in order. False when
/// one was refused or the rows are unreadable.
pub(crate) async fn send_notices(rt: &HyprlayerRuntime, session_id: &str) -> bool {
    let (db, sid) = (rt.db.clone(), session_id.to_string());
    let held = match blocking(move || db.held_messages(&sid)).await {
        Ok(held) => held,
        Err(e) => {
            tracing::warn!("session {session_id}: its held messages were not read: {e}");
            return false;
        }
    };
    for notice in held.into_iter().filter(is_notice) {
        if is_stale_notice(rt, &notice.text).await {
            tracing::debug!(
                "session {session_id}: dropping stale held notice {}",
                notice.nonce
            );
            release(rt, session_id, &notice.nonce).await;
            continue;
        }
        if let Err(e) = rt.sessions().send_held(session_id, notice).await {
            tracing::warn!("session {session_id}: a held notice was not sent: {e}");
            return false;
        }
    }
    true
}

/// What hyprlayer itself said, with no sender to tell if it is lost.
pub(super) fn is_notice(held: &HeldMessage) -> bool {
    held.sender.is_none() && held.author.as_ref() == Some(&notice_author())
}

/// Tells each sender its message was never read, and forgets the messages. With `told_only`,
/// a message no one would be told about stays for the next relaunch to resend.
pub(crate) async fn report_undelivered(
    rt: &HyprlayerRuntime,
    session_id: &str,
    told_only: bool,
    why: &str,
) {
    let (db, sid) = (rt.db.clone(), session_id.to_string());
    match blocking(move || db.take_held(&sid, told_only)).await {
        Ok(held) => report(rt, held, why),
        Err(e) => tracing::warn!("session {session_id}: its held messages were not read: {e}"),
    }
}

/// A message recorded after its driver left: the relay's report, or a relaunch's resend, may
/// already have run without it.
pub(super) async fn recover_late_hold(rt: &HyprlayerRuntime, session_id: &str, nonce: &str) {
    let (db, sid) = (rt.db.clone(), session_id.to_string());
    let held = match blocking(move || db.held_messages(&sid)).await {
        Ok(held) => held
            .into_iter()
            .find(|held| held.nonce == nonce && !held.resent && !held.from_person),
        Err(e) => {
            tracing::warn!("session {session_id}: its held messages were not read: {e}");
            return;
        }
    };
    let Some(held) = held else { return };
    match rt.session_registry.get(session_id).await {
        Some(driver) => {
            send_again(
                rt,
                session_id,
                &driver,
                held,
                "the relaunched session refused it",
            )
            .await
        }
        None if held.sender.is_some() => {
            release(rt, session_id, nonce).await;
            report(rt, vec![held], "the session exited before reading it");
        }
        None => {}
    }
}

pub(crate) fn settle_read(db: &Db, claude_config_dir: &Path, lead_enabled: bool) -> Result<usize> {
    let mut settled = 0;
    for id in db.held_session_ids()? {
        let Some(session) = db.get_session(&id)? else {
            continue;
        };
        let held = db.held_messages(&id)?;
        let read: HashSet<String> = match session.harness {
            Harness::Claude => {
                let ids: Vec<String> = held.iter().map(|held| held.nonce.clone()).collect();
                messages_read(&id, claude_config_dir, Path::new(&session.cwd), &ids)
            }
            _ => {
                let mut shown = HashSet::new();
                for held in &held {
                    if db.shows_message(&id, &held.nonce)? {
                        shown.insert(held.nonce.clone());
                    }
                }
                shown
            }
        };
        for held in held.iter().filter(|held| read.contains(&held.nonce)) {
            db.settle_held(held, lead_enabled)?;
            settled += 1;
        }
    }
    Ok(settled)
}

/// On a relaunch: sends each held message again, once, in order; one already resent is reported lost.
pub(super) async fn resend(rt: &HyprlayerRuntime, session_id: &str, driver: &Arc<dyn AgentDriver>) {
    let (db, sid) = (rt.db.clone(), session_id.to_string());
    let (resend, lost) = match blocking(move || db.relaunch_held(&sid)).await {
        Ok(held) => held,
        Err(e) => {
            tracing::warn!("session {session_id}: its held messages were not read: {e}");
            return;
        }
    };
    report(
        rt,
        lost,
        "it was sent again after the session restarted, and the session stopped again before reading it",
    );
    for held in resend {
        let sent_by_desktop = held.from_person && !is_shown(rt, session_id, &held.nonce).await;
        if sent_by_desktop {
            release(rt, session_id, &held.nonce).await;
            continue;
        }
        send_again(
            rt,
            session_id,
            driver,
            held,
            "the relaunched session refused it",
        )
        .await;
    }
}

pub(super) async fn send_dropped(rt: &HyprlayerRuntime, session_id: &str, nonces: Vec<String>) {
    let Some(driver) = rt.session_registry.get(session_id).await else {
        return;
    };
    let (db, sid) = (rt.db.clone(), session_id.to_string());
    let held = match blocking(move || db.held_messages(&sid)).await {
        Ok(held) => held,
        Err(e) => {
            tracing::warn!("session {session_id}: its held messages were not read: {e}");
            return;
        }
    };
    for held in held.into_iter().filter(|h| nonces.contains(&h.nonce)) {
        if held.from_person {
            release(rt, session_id, &held.nonce).await;
            continue;
        }
        rt.session_registry.unclaim(session_id, &held.nonce).await;
        send_again(
            rt,
            session_id,
            &driver,
            held,
            "the session dropped it unread and then refused it",
        )
        .await;
    }
}

async fn send_again(
    rt: &HyprlayerRuntime,
    session_id: &str,
    driver: &Arc<dyn AgentDriver>,
    held: HeldMessage,
    refused: &str,
) {
    if is_notice(&held) && is_stale_notice(rt, &held.text).await {
        tracing::debug!(
            "session {session_id}: dropping stale held notice {}",
            held.nonce
        );
        release(rt, session_id, &held.nonce).await;
        return;
    }
    if !rt
        .session_registry
        .claim(session_id, driver, &held.nonce)
        .await
    {
        // This harness already has it, so finding it again was no second resend.
        return unmark_resent(rt, session_id, &held.nonce).await;
    }
    let shown = is_shown(rt, session_id, &held.nonce).await;
    let reserved = rt
        .session_actors
        .reserve_user_turn(
            session_id,
            held.nonce.clone(),
            None,
            held.author.clone(),
            shown,
        )
        .await;
    rt.session_actors.sent_docs.record(
        session_id,
        Some(&held.nonce),
        &held.text,
        &held.attachments,
    );
    let is_letter = held.sender.is_none() && !held.from_person && !is_notice(&held);
    let _cleared = match is_letter {
        true => match rt
            .agent_control()
            .clear_letter(session_id, &held.nonce)
            .await
        {
            Ok(cleared) => cleared,
            Err(e) => {
                tracing::info!("session {session_id}: a held message stays unsent: {e}");
                rt.session_actors
                    .sent_docs
                    .take(session_id, Some(&held.nonce), &held.text);
                rt.session_actors
                    .release_user_turn(session_id, held.nonce.clone())
                    .await;
                rt.session_registry.unclaim(session_id, &held.nonce).await;
                release(rt, session_id, &held.nonce).await;
                return rt.agent_control().letter_withheld(&held.nonce).await;
            }
        },
        false => None,
    };
    let sent = reserved.and_then(|()| {
        driver.send_user_turn(
            &held.text,
            None,
            held.prompt_name.as_deref(),
            Some(&held.nonce),
        )
    });
    match sent {
        Ok(()) => tracing::info!("session {session_id}: sent a held message again"),
        Err(e) => {
            tracing::warn!("session {session_id}: a held message was not sent again: {e}");
            rt.session_actors
                .sent_docs
                .take(session_id, Some(&held.nonce), &held.text);
            rt.session_registry.unclaim(session_id, &held.nonce).await;
            // Left reserved, the session would read as busy and a retry would wait it out.
            rt.session_actors
                .release_user_turn(session_id, held.nonce.clone())
                .await;
            // One no one would hear about waits instead, and a notice is tried again.
            if held.sender.is_some() {
                release(rt, session_id, &held.nonce).await;
            } else if is_notice(&held) {
                unmark_resent(rt, session_id, &held.nonce).await;
                rt.agent_control().retry_notices(session_id.to_string());
                return;
            }
            report(rt, vec![held], refused);
        }
    }
}

pub(super) async fn drop_persons(rt: &HyprlayerRuntime, session_id: &str) {
    let (db, sid) = (rt.db.clone(), session_id.to_string());
    if let Err(e) = blocking(move || db.drop_persons_held(&sid)).await {
        tracing::warn!("session {session_id}: a killed session's messages stay held: {e}");
    }
}

pub(super) async fn is_shown(rt: &HyprlayerRuntime, session_id: &str, nonce: &str) -> bool {
    let (db, sid, nonce) = (rt.db.clone(), session_id.to_string(), nonce.to_string());
    blocking(move || db.shows_message(&sid, &nonce))
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("session {session_id}: its log was not checked for a message: {e}");
            false
        })
}

// WHY: a desktop sends what it hears declined again under a new id, so the old one is spent.
pub(super) async fn is_known(rt: &HyprlayerRuntime, session_id: &str, nonce: &str) -> bool {
    let (db, sid, nonce) = (rt.db.clone(), session_id.to_string(), nonce.to_string());
    blocking(move || db.knows_message(&sid, &nonce))
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("session {session_id}: its log was not checked for a message: {e}");
            false
        })
}

async fn unmark_resent(rt: &HyprlayerRuntime, session_id: &str, nonce: &str) {
    let (db, sid, nonce) = (rt.db.clone(), session_id.to_string(), nonce.to_string());
    if let Err(e) = blocking(move || db.unmark_resent(&sid, &nonce)).await {
        tracing::warn!("session {session_id}: a held message stays marked resent: {e}");
    }
}

pub(crate) async fn sweep_after_restart(runtime: &Weak<HyprlayerRuntime>, goals: &HashSet<String>) {
    let Some(rt) = runtime.upgrade() else {
        return;
    };
    let db = rt.db.clone();
    let ids = match blocking(move || db.held_session_ids()).await {
        Ok(ids) if ids.is_empty() => return,
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!("held messages were not checked after the restart: {e}");
            return;
        }
    };
    drop(rt);
    let Some(rt) = client_environment(runtime).await else {
        return;
    };
    for id in ids {
        let relaunchable = match rt.sessions().get(&id).await {
            Ok(Some(session)) => {
                if is_a_goals(&session, goals) || rt.sessions().is_live(&id).await {
                    continue;
                }
                let waiting = waiting(&rt, &id).await;
                let stopped = stays_stopped(&rt, &session).await.unwrap_or(true);
                if waiting.message || (waiting.notice && !stopped) {
                    match rt.agent_control().revive_for_held(&id).await {
                        Ok(()) => continue,
                        Err(e) => {
                            tracing::info!("session {id}: not resumed for what it holds: {e}")
                        }
                    }
                }
                session.lead
                    || (session.archived_at.is_none() && (waiting.notice || waiting.from_person))
            }
            _ => false,
        };
        report_undelivered(
            &rt,
            &id,
            relaunchable,
            "hyprlayer restarted and did not resume that session",
        )
        .await;
    }
}

#[derive(Default)]
struct Waiting {
    message: bool,
    notice: bool,
    from_person: bool,
}

async fn waiting(rt: &HyprlayerRuntime, session_id: &str) -> Waiting {
    let (db, sid) = (rt.db.clone(), session_id.to_string());
    let held = blocking(move || db.held_messages(&sid))
        .await
        .unwrap_or_default();
    let mut waiting = Waiting::default();
    for held in held {
        if held.from_person {
            waiting.from_person = true;
        } else if is_notice(&held) {
            waiting.notice |= !is_stale_notice(rt, &held.text).await;
        } else {
            waiting.message |= held.author.as_ref().is_some_and(ClientRef::is_agent);
        }
    }
    waiting
}

fn report(rt: &HyprlayerRuntime, held: Vec<HeldMessage>, why: &str) {
    for message in held {
        let (Some(sender), Some(project_path)) = (message.sender, message.project_path) else {
            tracing::warn!(
                "session {}: a message no one sent was not delivered: {why}",
                message.session_id
            );
            continue;
        };
        let excerpt: String = message.text.chars().take(EXCERPT_CHARS).collect();
        let more = if message.text.chars().count() > EXCERPT_CHARS {
            "…"
        } else {
            ""
        };
        tracing::info!(
            "session {}: a message from {} was not delivered: {why}",
            message.session_id,
            sender.id()
        );
        rt.agent_control().report_to(
            sender,
            project_path,
            format!(
                "Your message to session {} was not delivered: {why}. It read:\n\n{excerpt}{more}",
                message.session_id
            ),
        );
    }
}
