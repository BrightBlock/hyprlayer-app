use std::sync::Arc;

use hyprlayer_models::agent_control::AgentCaller;
use hyprlayer_models::session::ClientRef;

use crate::agent::AgentDriver;
use crate::runtime::agent_control::notice_author;
use crate::runtime::agent_control::notices::is_stale_notice;
use crate::runtime::HyprlayerRuntime;
use crate::store::HeldMessage;

use super::service::blocking;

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
    pub author: Option<ClientRef>,
    pub sender: Option<MessageSender>,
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
        author: hold.author,
        sender,
        project_path,
        resent: false,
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

/// Holds `text` for the session's next relaunch, or sends it now if one has come meanwhile.
pub(crate) async fn keep_for_relaunch(
    rt: &HyprlayerRuntime,
    session_id: &str,
    text: &str,
    author: ClientRef,
) {
    let nonce = uuid::Uuid::new_v4().to_string();
    let kept = Hold {
        nonce: &nonce,
        text,
        prompt_name: None,
        author: Some(author),
        sender: None,
    };
    hold(rt, session_id, kept).await;
    recover_late_hold(rt, session_id, &nonce).await;
}

/// Gives `to` what hyprlayer told `from` and it never read, still held until `to` reads it.
pub(crate) async fn reassign_notices(rt: &HyprlayerRuntime, from: &str, to: &str) {
    let (db, from_id, to_id) = (rt.db.clone(), from.to_string(), to.to_string());
    if let Err(e) =
        blocking(move || db.reassign_held(&from_id, &to_id, &notice_author().client_id)).await
    {
        tracing::warn!("session {from}: its held messages did not move to {to}: {e}");
    }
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
fn is_notice(held: &HeldMessage) -> bool {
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
            .find(|held| held.nonce == nonce && !held.resent),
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
    let reserved = rt
        .session_actors
        .reserve_user_turn(
            session_id,
            held.nonce.clone(),
            None,
            held.author.clone(),
            false,
        )
        .await;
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

async fn unmark_resent(rt: &HyprlayerRuntime, session_id: &str, nonce: &str) {
    let (db, sid, nonce) = (rt.db.clone(), session_id.to_string(), nonce.to_string());
    if let Err(e) = blocking(move || db.unmark_resent(&sid, &nonce)).await {
        tracing::warn!("session {session_id}: a held message stays marked resent: {e}");
    }
}

/// After a restart's wakes: messages held by a session nothing relaunched will never be read.
pub(crate) async fn sweep_after_restart(rt: &HyprlayerRuntime) {
    let db = rt.db.clone();
    let ids = match blocking(move || db.held_session_ids()).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!("held messages were not checked after the restart: {e}");
            return;
        }
    };
    for id in ids {
        if !rt.sessions().is_live(&id).await {
            // A Lead is relaunched by the next message, so what no one would hear about waits.
            let lead = matches!(rt.sessions().get(&id).await, Ok(Some(s)) if s.lead);
            report_undelivered(
                rt,
                &id,
                lead,
                "hyprlayer restarted and did not resume that session",
            )
            .await;
        }
    }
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use hyprlayer_models::session::QuestionAnswers;
    use hyprlayer_models::{AgentControlLevel, Harness};
    use tokio::sync::broadcast;

    use super::*;
    use crate::claude::SessionEvent;
    use crate::error::{CoreError, Result};
    use crate::pipeline::Stage;
    use crate::runtime::agent_control::test_runtime_with_path;
    use crate::store::{NewSession, NewWorkstream, WorktreeMode};

    /// A live harness that refuses its first `refusals` messages and never echoes the rest.
    #[derive(Default)]
    struct Fake {
        refusals: AtomicUsize,
        took: Mutex<Vec<String>>,
    }

    impl AgentDriver for Fake {
        fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
            broadcast::channel(1).1
        }
        fn send_user_turn(
            &self,
            text: &str,
            _: Option<&str>,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<()> {
            if self.refusals.load(Ordering::SeqCst) > 0 {
                self.refusals.fetch_sub(1, Ordering::SeqCst);
                return Err(CoreError::Io(std::io::Error::other("not now")));
            }
            self.took.lock().unwrap().push(text.to_string());
            Ok(())
        }
        fn respond_permission(&self, _: &str, _: bool, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        fn answer_question(&self, _: &str, _: QuestionAnswers) -> Result<()> {
            Ok(())
        }
        fn interrupt(&self) -> Result<()> {
            Ok(())
        }
        fn kill(&self) {}
        fn kill_detached(&self) {}
        fn pid(&self) -> Option<u32> {
            None
        }
    }

    async fn live_lead(
        root: &std::path::Path,
        refusals: usize,
    ) -> (Arc<HyprlayerRuntime>, Arc<Fake>) {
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
        rt.db
            .insert_session(NewSession {
                id: "lead".into(),
                workstream_id: main,
                stage: Stage::General,
                harness: Harness::Claude,
                cwd: project,
                first_input: None,
            })
            .unwrap();
        rt.db.mark_session_lead("lead").unwrap();
        rt.db.settle_session("lead").unwrap();
        let driver = Arc::new(Fake {
            refusals: AtomicUsize::new(refusals),
            ..Fake::default()
        });
        rt.session_registry
            .insert("lead".into(), driver.clone(), None)
            .await;
        (rt, driver)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_report_held_as_a_relaunch_resends_reaches_the_harness_once() {
        let root = tempfile::tempdir().unwrap();
        let (rt, driver) = live_lead(root.path(), 0).await;

        keep_for_relaunch(&rt, "lead", "REPORT", notice_author()).await;
        let live = rt.session_registry.get("lead").await.unwrap();
        resend(&rt, "lead", &live).await;

        assert_eq!(*driver.took.lock().unwrap(), ["REPORT"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_report_a_live_lead_refuses_twice_is_tried_again() {
        let root = tempfile::tempdir().unwrap();
        let (rt, driver) = live_lead(root.path(), 2).await;

        keep_for_relaunch(&rt, "lead", "REPORT", notice_author()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while driver.took.lock().unwrap().is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(*driver.took.lock().unwrap(), ["REPORT"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_moved_notice_is_released_by_the_harness_that_was_given_it() {
        let root = tempfile::tempdir().unwrap();
        let (rt, driver) = live_lead(root.path(), 0).await;
        keep_for_relaunch(&rt, "lead", "REPORT", notice_author()).await;
        let nonce = rt.db.held_messages("lead").unwrap()[0].nonce.clone();

        reassign_notices(&rt, "lead", "successor").await;
        assert_eq!(rt.db.held_messages("successor").unwrap().len(), 1);
        release(&rt, "lead", &nonce).await;

        assert!(rt.db.held_messages("successor").unwrap().is_empty());
        assert_eq!(*driver.took.lock().unwrap(), ["REPORT"]);
    }
}
