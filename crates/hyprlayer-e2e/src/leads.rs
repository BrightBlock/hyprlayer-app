use std::time::Duration;

use hyprlayer_server::client::RpcClient;

use crate::agent_stub::{McpDriver, agent_env, env_var, tool_failed, tool_text};
use crate::{Journey, Request, Sandbox, SessionEvent, Value, eventually, json, text};

pub const IO: Duration = Duration::from_secs(60);

pub async fn import(j: &mut Journey, c: &RpcClient, sandbox: &Sandbox, name: &str) -> String {
    let repo = sandbox.fixture_repo(name, &[("README.md", "# demo\n")]);
    add(j, c, &sandbox.as_given(&repo).display().to_string()).await
}

pub async fn add(j: &mut Journey, c: &RpcClient, path: &str) -> String {
    let project = j
        .call(
            c,
            Request::ImportProject {
                path: path.to_string(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: None,
                bootstrap_user: None,
            },
        )
        .await
        .expect("import_project");
    text(&project, "/path")
}

pub async fn message_lead(j: &mut Journey, c: &RpcClient, project: &str) -> String {
    let lead = j
        .call(
            c,
            Request::MessageLead {
                project_path: project.to_string(),
                text: "E2E_LEAD".into(),
            },
        )
        .await
        .expect("message_lead");
    text(&lead, "")
}

pub fn token(sandbox: &Sandbox, id: &str) -> String {
    env_var(&agent_env(sandbox, id), "HYPRLAYER_AGENT_TOKEN").to_string()
}

pub async fn lead_mcp(
    j: &mut Journey,
    sandbox: &Sandbox,
    id: &str,
    alias: &str,
    not: &str,
) -> McpDriver {
    eventually(IO, || {
        let now = token(sandbox, id);
        !now.is_empty() && now != not
    })
    .await;
    let env = agent_env(sandbox, id);
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), alias);
    let mut mcp = McpDriver::start(&env, false);
    mcp.initialize("2025-06-18").await;
    mcp
}

async fn user_messages(c: &RpcClient, session: &str) -> Vec<String> {
    c.get_session_log(session.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::UserMessage {
                text,
                client_message_id,
                ..
            } => Some(format!("{text}\n{}", client_message_id.unwrap_or_default())),
            _ => None,
        })
        .collect()
}

pub async fn count(c: &RpcClient, session: &str, part: &str) -> usize {
    user_messages(c, session)
        .await
        .iter()
        .filter(|m| m.lines().last() == Some(part) || (part.len() != 36 && m.contains(part)))
        .count()
}

pub async fn message_with(c: &RpcClient, session: &str, id: &str) -> String {
    user_messages(c, session)
        .await
        .into_iter()
        .find(|m| m.lines().last() == Some(id))
        .unwrap_or_default()
}

pub async fn positions(c: &RpcClient, session: &str, ids: &[&str]) -> Vec<usize> {
    let messages = user_messages(c, session).await;
    ids.iter()
        .filter_map(|id| messages.iter().position(|m| m.lines().last() == Some(*id)))
        .collect()
}

pub async fn arrives(c: &RpcClient, session: &str, part: &str, within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < deadline {
        if count(c, session, part).await > 0 {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

pub fn parsed(result: &Value) -> Value {
    match tool_failed(result) {
        true => json!({ "error": tool_text(result) }),
        false => serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null),
    }
}
