use std::time::Duration;

use hyprlayer_core::SessionEvent;
use hyprlayer_core::models::CutBy;
use hyprlayer_server::client::{EventStream, RpcClient};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout, timeout_at};

use crate::{Journey, Request};

const IO: Duration = Duration::from_secs(20);
const QUIET: Duration = Duration::from_millis(1000);

#[derive(Debug, Default)]
pub struct Heard {
    ends: Vec<(String, Option<CutBy>)>,
    echoes: usize,
    ends_before_echo: usize,
    replied: bool,
    tool_killed: bool,
    handed_back: bool,
    ask_closed: bool,
}

impl Heard {
    fn joined_the_turn(&self) -> bool {
        !self.tool_killed && self.answered_once(&[("completed", None)])
    }

    pub fn cut_in(&self) -> bool {
        !self.tool_killed && self.answered_after_a_cut(CutBy::SendNow)
    }

    fn cut_in_past_an_ask(&self) -> bool {
        self.ask_closed && self.answered_after_a_cut(CutBy::SendNow)
    }

    pub fn answered_after_a_stop(&self) -> bool {
        self.answered_after_a_cut(CutBy::User)
    }

    pub fn answered_next(&self) -> bool {
        self.answered_once(&[("completed", None), ("completed", None)])
    }

    pub fn stopped_and_handed_back(&self) -> bool {
        self.ends == [("interrupted".to_string(), Some(CutBy::User))]
            && self.echoes == 0
            && self.handed_back
    }

    fn answered_after_a_cut(&self, by: CutBy) -> bool {
        self.answered_once(&[("interrupted", Some(by)), ("completed", None)])
    }

    fn answered_once(&self, ends: &[(&str, Option<CutBy>)]) -> bool {
        let same = self
            .ends
            .iter()
            .map(|(status, by)| (status.as_str(), *by))
            .eq(ends.iter().copied());
        same && self.echoes == 1
            && self.ends_before_echo == ends.len() - 1
            && self.replied
            && !self.handed_back
    }

    pub fn report(&self) -> Value {
        json!({
            "turnEnds": self.ends.iter().map(|(status, by)| json!({ "status": status, "cutBy": by })).collect::<Vec<_>>(),
            "echoes": self.echoes,
            "endsBeforeEcho": self.ends_before_echo,
            "repliedAfterEcho": self.replied,
            "toolKilled": self.tool_killed,
            "handedBack": self.handed_back,
            "askClosed": self.ask_closed,
        })
    }

    fn note(&mut self, event: SessionEvent, id: &str) {
        match event {
            SessionEvent::UserMessage {
                client_message_id: Some(sent),
                ..
            } if sent == id => {
                self.echoes += 1;
                self.ends_before_echo = self.ends.len();
            }
            SessionEvent::AssistantText { .. } => self.replied |= self.echoes > 0,
            SessionEvent::ToolResult { is_error, .. } => self.tool_killed |= is_error,
            SessionEvent::CommandLifecycle {
                command_uuid,
                state,
                ..
            } => self.handed_back |= command_uuid == id && state == "cancelled",
            SessionEvent::PermissionResolved { allow, .. } => self.ask_closed |= !allow,
            SessionEvent::TurnDone {
                turn_status,
                cut_by,
                ..
            } => self
                .ends
                .push((turn_status.unwrap_or_else(|| "completed".into()), cut_by)),
            _ => {}
        }
    }

    fn answered(&self) -> bool {
        self.echoes > 0 && self.ends.len() > self.ends_before_echo
    }
}

pub async fn hear(events: &mut EventStream<SessionEvent>, client_message_id: &str) -> Heard {
    listen(events, client_message_id, Heard::answered).await
}

pub async fn hear_stop(events: &mut EventStream<SessionEvent>, client_message_id: &str) -> Heard {
    listen(events, client_message_id, |heard| !heard.ends.is_empty()).await
}

async fn listen(
    events: &mut EventStream<SessionEvent>,
    client_message_id: &str,
    settled: impl Fn(&Heard) -> bool,
) -> Heard {
    let mut heard = Heard::default();
    let deadline = Instant::now() + IO;
    while !settled(&heard)
        && let Ok(Some(event)) = timeout_at(deadline, events.recv()).await
    {
        heard.note(event, client_message_id);
    }
    while let Ok(Some(event)) = timeout(QUIET, events.recv()).await {
        heard.note(event, client_message_id);
    }
    heard
}

pub async fn wait_for(
    events: &mut EventStream<SessionEvent>,
    what: impl Fn(&SessionEvent) -> bool,
) -> bool {
    let deadline = Instant::now() + IO;
    while let Ok(Some(event)) = timeout_at(deadline, events.recv()).await {
        if what(&event) {
            return true;
        }
    }
    false
}

pub async fn enter(j: &mut Journey, client: &RpcClient, session: &str, text: &str, id: &str) {
    j.call(
        client,
        Request::SendUserMessage {
            session_id: session.to_string(),
            text: text.into(),
            attached_docs: vec![],
            prompt_name: None,
            client_message_id: Some(id.into()),
            base_rev: None,
        },
    )
    .await
    .expect("send_user_message");
}

pub async fn send_now(j: &mut Journey, client: &RpcClient, session: &str, text: &str, id: &str) {
    j.call(
        client,
        Request::SendMessageNow {
            session_id: session.to_string(),
            text: text.into(),
            attached_docs: vec![],
            prompt_name: None,
            client_message_id: Some(id.into()),
            base_rev: None,
        },
    )
    .await
    .expect("send_message_now");
}

async fn send_waiting_now(j: &mut Journey, client: &RpcClient, session: &str) {
    j.call(
        client,
        Request::SendQueuedNow {
            session_id: session.to_string(),
        },
    )
    .await
    .expect("send_queued_now");
}

pub async fn cut_or_join(
    j: &mut Journey,
    client: &RpcClient,
    session: &str,
    events: &mut EventStream<SessionEvent>,
    harness: &str,
) {
    let id = |name: &str| format!("{harness}-{name}");

    j.step(&format!(
        "{harness}: Enter during a command is answered in the same turn"
    ));
    enter(
        j,
        client,
        session,
        "E2E_LONG run the slow command",
        &id("long"),
    )
    .await;
    wait_for(events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    enter(j, client, session, "E2E_ENTER how far is it?", &id("enter")).await;
    let heard = hear(events, &id("enter")).await;
    j.guard(
        "it joins the running turn, which ends once, and the command is not killed",
        heard.joined_the_turn(),
        heard.report(),
    );
    let moves = harness != "codex";
    if moves {
        let pending = background_pending(client, session).await;
        j.guard(
            "the command it moved aside counts as background work, so no update stops the server",
            pending == Some(true),
            json!({ "backgroundPending": pending }),
        );
    }

    j.step(&format!(
        "{harness}: send now during a command cuts the turn and is answered next"
    ));
    enter(
        j,
        client,
        session,
        "E2E_LONG run it again",
        &id("long-again"),
    )
    .await;
    wait_for(events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    send_now(j, client, session, "E2E_NOW do this instead", &id("now")).await;
    let heard = hear(events, &id("now")).await;
    j.guard(
        "the user's cut ends the turn, the message is answered once, and the command is not killed",
        heard.cut_in(),
        heard.report(),
    );
    if harness == "claude" {
        let pending = background_pending(client, session).await;
        j.guard(
            "the command send now moved aside counts as background work while it runs",
            pending == Some(true),
            json!({ "backgroundPending": pending }),
        );
    }

    j.step(&format!(
        "{harness}: send now with an ask open closes the ask"
    ));
    enter(
        j,
        client,
        session,
        "E2E_ASKS for leave to run it",
        &id("asks"),
    )
    .await;
    wait_for(events, |e| matches!(e, SessionEvent::PermissionAsk { .. })).await;
    send_now(j, client, session, "E2E_NOW never mind", &id("past-ask")).await;
    let heard = hear(events, &id("past-ask")).await;
    j.guard(
        "the ask closes and the message is answered once",
        heard.cut_in_past_an_ask(),
        heard.report(),
    );

    j.step(&format!(
        "{harness}: send now with an empty box sends the message already waiting"
    ));
    enter(
        j,
        client,
        session,
        "E2E_WRITES a long answer",
        &id("writes"),
    )
    .await;
    wait_for(events, is_writing).await;
    enter(j, client, session, "E2E_WAITS its turn", &id("waits")).await;
    send_waiting_now(j, client, session).await;
    let heard = hear(events, &id("waits")).await;
    j.guard(
        "the waiting message cuts the turn and is answered once",
        heard.cut_in(),
        heard.report(),
    );
    if moves {
        let pending = background_pending(client, session).await;
        j.guard(
            "the commands it moved aside have ended, and none counts any more",
            pending == Some(false),
            json!({ "backgroundPending": pending }),
        );
    }
}

pub async fn background_pending(client: &RpcClient, session: &str) -> Option<bool> {
    let active = client
        .list_active_sessions()
        .await
        .expect("list_active_sessions");
    active
        .iter()
        .find(|row| row.session.id == session)
        .map(|row| row.background_pending)
}

pub fn is_writing(e: &SessionEvent) -> bool {
    matches!(
        e,
        SessionEvent::PartialText { .. } | SessionEvent::AssistantText { .. }
    )
}
