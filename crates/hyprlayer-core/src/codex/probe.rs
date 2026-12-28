use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::protocol::{Incoming, decode_line};
use crate::error::{CoreError, Result};

const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAuthStatus {
    pub method: Option<String>,
    pub email: Option<String>,
    pub plan: Option<String>,
}

impl CodexAuthStatus {
    pub fn signed_in(&self) -> bool {
        self.method.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexModel {
    pub id: String,
    pub display_name: String,
    pub supported_efforts: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexProbe {
    pub auth: CodexAuthStatus,
    pub models: Vec<CodexModel>,
}

pub async fn probe(bin: &Path, path_env: &OsString) -> Result<CodexProbe> {
    let replies = ask(
        bin,
        path_env,
        None,
        &[("account/read", json!({})), ("model/list", json!({}))],
    )
    .await?;
    Ok(CodexProbe {
        auth: parse_auth(&replies[0]),
        models: parse_models(&replies[1]),
    })
}

pub(crate) async fn signed_in_at(bin: &Path, path_env: &OsString, home: &Path) -> Result<bool> {
    let replies = ask(bin, path_env, Some(home), &[("account/read", json!({}))]).await?;
    Ok(parse_auth(&replies[0]).signed_in() || replies[0]["requiresOpenaiAuth"] == false)
}

fn parse_auth(result: &Value) -> CodexAuthStatus {
    let account = result.get("account").filter(|a| !a.is_null());
    let field = |k: &str| {
        account
            .and_then(|a| a.get(k))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    CodexAuthStatus {
        method: field("type"),
        email: field("email"),
        plan: field("planType"),
    }
}

pub(crate) fn parse_models(result: &Value) -> Vec<CodexModel> {
    result
        .get("data")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter(|m| m.get("hidden").and_then(Value::as_bool) != Some(true))
                .filter_map(|m| {
                    let id = m.get("id").and_then(Value::as_str)?.to_string();
                    Some(CodexModel {
                        display_name: m
                            .get("displayName")
                            .and_then(Value::as_str)
                            .unwrap_or(&id)
                            .to_string(),
                        supported_efforts: m
                            .get("supportedReasoningEfforts")
                            .and_then(Value::as_array)
                            .map(|efforts| {
                                efforts
                                    .iter()
                                    .filter_map(|e| {
                                        e.get("reasoningEffort")
                                            .and_then(Value::as_str)
                                            .or_else(|| e.as_str())
                                            .map(str::to_string)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                        id,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn ask(
    bin: &Path,
    path_env: &OsString,
    home: Option<&Path>,
    calls: &[(&str, Value)],
) -> Result<Vec<Value>> {
    let label = calls
        .iter()
        .map(|(m, _)| *m)
        .collect::<Vec<_>>()
        .join(" + ");
    tokio::time::timeout(PROBE_TIMEOUT, ask_inner(bin, path_env, home, calls))
        .await
        .unwrap_or_else(|_| {
            Err(CoreError::ExecTimeout {
                program: format!("codex app-server {label}"),
                seconds: PROBE_TIMEOUT.as_secs(),
            })
        })
}

async fn ask_inner(
    bin: &Path,
    path_env: &OsString,
    home: Option<&Path>,
    calls: &[(&str, Value)],
) -> Result<Vec<Value>> {
    let _startup = super::startup_lock().lock().await;

    let mut child = crate::process::Exec::new(bin)
        .args(["app-server", "--stdio"])
        .args(home.into_iter().flat_map(|_| ["-c", super::FILE_SIGN_IN]))
        .envs(home.map(|home| ("CODEX_HOME", home)))
        .env("PATH", path_env)
        .spawn_interactive()
        .map_err(|e| match e {
            CoreError::BinaryMissing { .. } => CoreError::BinaryMissing {
                name: "codex".into(),
            },
            e => e,
        })?;
    let stdin = child.take_stdin().expect("stdin piped");
    let stdout = child.take_stdout().expect("stdout piped");

    let out = exchange(stdin, stdout, calls).await;
    child.end().await;
    out
}

async fn exchange(
    mut stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
    calls: &[(&str, Value)],
) -> Result<Vec<Value>> {
    let mut script = format!(
        "{}\n{}\n",
        json!({
            "id": 1,
            "method": "initialize",
            "params": { "clientInfo": {
                "name": "hyprlayer",
                "title": "Hyprlayer",
                "version": env!("CARGO_PKG_VERSION"),
            } }
        }),
        json!({ "method": "initialized", "params": {} }),
    );
    for (i, (method, params)) in calls.iter().enumerate() {
        script.push_str(&format!(
            "{}\n",
            json!({ "id": i + 2, "method": method, "params": params })
        ));
    }
    stdin.write_all(script.as_bytes()).await?;
    stdin.flush().await?;

    let mut out: Vec<Option<Value>> = vec![None; calls.len()];
    let mut remaining = calls.len();
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        match decode_line(&line) {
            Some(Incoming::Response {
                id: 1,
                result: Err(e),
            }) => {
                return Err(CoreError::OutputParse {
                    program: "codex".into(),
                    detail: format!("initialize: {e}"),
                });
            }
            Some(Incoming::Response { id, result }) if id >= 2 => {
                let idx = (id - 2) as usize;
                let Some(slot) = out.get_mut(idx) else {
                    continue;
                };
                if slot.is_some() {
                    continue;
                }
                let (method, _) = calls[idx];
                *slot = Some(result.map_err(|e| CoreError::OutputParse {
                    program: "codex".into(),
                    detail: format!("{method}: {e}"),
                })?);
                remaining -= 1;
                if remaining == 0 {
                    return Ok(out.into_iter().map(Option::unwrap).collect());
                }
            }
            _ => continue,
        }
    }

    let missing = calls
        .iter()
        .zip(&out)
        .filter(|(_, slot)| slot.is_none())
        .map(|((m, _), _)| *m)
        .collect::<Vec<_>>()
        .join(", ");
    Err(CoreError::OutputParse {
        program: "codex".into(),
        detail: format!("app-server exited without answering: {missing}"),
    })
}
