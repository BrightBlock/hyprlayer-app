use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::contract::support::{LeadGuardContext, StructuredLeadGuard};

use super::guard::{
    LEAD_GUARD_WATCHDOG_SECS, command_line, is_lead_file_edit_tool, lead_guard_timeout_deny_json,
};

pub struct AntigravityLeadGuard;

pub static GUARD: &AntigravityLeadGuard = &AntigravityLeadGuard;

impl StructuredLeadGuard for AntigravityLeadGuard {
    fn evaluate(&self, ctx: &dyn LeadGuardContext, payload: &Value) -> Option<String> {
        eval_lead_guard(ctx, payload)
    }

    fn answer(&self, refusal: Option<&str>) -> String {
        match refusal {
            None => json!({ "decision": "allow" }).to_string(),
            Some(reason) => json!({ "decision": "deny", "reason": reason }).to_string(),
        }
    }

    fn watchdog(&self) -> Option<(Duration, String)> {
        // WHY: agy lets the call through when its hook times out, so the watchdog must answer deny well before 300 s.
        Some((
            Duration::from_secs(LEAD_GUARD_WATCHDOG_SECS),
            lead_guard_timeout_deny_json(),
        ))
    }
}

enum AgyToolCall<'a> {
    Allowed,
    InvokeSubagent {
        isolated: bool,
    },
    ManageTask {
        action: Option<&'a str>,
    },
    SendCommandInput,
    RunWorkflow,
    Swarm,
    RunCommand {
        persistent: bool,
        command: Option<&'a str>,
        cwd: Option<&'a str>,
    },
    FileEdit {
        paths: Vec<&'a str>,
    },
    Unknown(&'a str),
}

fn arg_value<'a>(args: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    let args = args?;
    keys.iter().find_map(|key| args.get(*key))
}

fn arg_str<'a>(args: Option<&'a Value>, keys: &[&str]) -> Option<&'a str> {
    arg_value(args, keys).and_then(Value::as_str)
}

impl<'a> AgyToolCall<'a> {
    fn parse(tool_name: &'a str, args: Option<&'a Value>) -> Self {
        if matches!(
            tool_name,
            "call_mcp_tool"
                | "list_resources"
                | "read_resource"
                | "read_file"
                | "view_file"
                | "view_file_outline"
                | "view_code_item"
                | "list_dir"
                | "find_by_name"
                | "grep_search"
                | "glob"
                | "search_web"
                | "read_url_content"
                | "ask_question"
                | "update_steps"
                | "send_message"
                | "manage_subagents"
                | "schedule"
                | "define_subagent"
        ) || tool_name.starts_with("mcp__")
        {
            return Self::Allowed;
        }
        match tool_name {
            "invoke_subagent" => {
                let isolated = match arg_value(args, &["Workspace", "workspace"]) {
                    None | Some(Value::Null) => false,
                    Some(Value::String(s)) => !s.is_empty() && s != "inherit",
                    Some(_) => true,
                };
                Self::InvokeSubagent { isolated }
            }
            "manage_task" => Self::ManageTask {
                action: arg_str(args, &["Action", "action"]),
            },
            "send_command_input" => Self::SendCommandInput,
            "run_workflow" => Self::RunWorkflow,
            "swarm" => Self::Swarm,
            "run_command" => {
                let persistent =
                    arg_value(args, &["RunPersistent", "runPersistent", "run_persistent"])
                        .and_then(Value::as_bool)
                        == Some(true)
                        || arg_str(
                            args,
                            &[
                                "RequestedTerminalID",
                                "requestedTerminalId",
                                "requested_terminal_id",
                            ],
                        )
                        .is_some_and(|id| !id.is_empty());
                Self::RunCommand {
                    persistent,
                    command: command_line(args),
                    cwd: arg_str(args, &["Cwd", "cwd"]).filter(|s| !s.is_empty()),
                }
            }
            name if is_lead_file_edit_tool(name) => {
                let paths = args
                    .map(|a| {
                        [
                            "Path",
                            "TargetFile",
                            "file_path",
                            "path",
                            "AbsolutePath",
                            "NotebookPath",
                            "notebook_path",
                        ]
                        .iter()
                        .filter_map(|key| a.get(*key)?.as_str())
                        .filter(|p| !p.is_empty())
                        .collect()
                    })
                    .unwrap_or_default();
                Self::FileEdit { paths }
            }
            other => Self::Unknown(other),
        }
    }
}

pub fn eval_lead_guard(ctx: &dyn LeadGuardContext, payload: &Value) -> Option<String> {
    let Some(tool_name) = payload
        .pointer("/toolCall/name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Some(ctx.unreadable_reason().into());
    };
    let args = payload.pointer("/toolCall/args");
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map_or_else(|| ctx.checkout().to_path_buf(), PathBuf::from);
    let artifact_dir = payload
        .get("artifactDirectoryPath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    match AgyToolCall::parse(tool_name, args) {
        AgyToolCall::Allowed => None,
        AgyToolCall::InvokeSubagent { isolated: false } => None,
        AgyToolCall::InvokeSubagent { isolated: true } => Some(
            "Refused `invoke_subagent` with an isolated workspace: use `create_workstream` and \
`spawn_agent` to create worktrees under Hyprlayer."
                .into(),
        ),
        AgyToolCall::ManageTask {
            action: Some("list" | "status" | "kill"),
        } => None,
        AgyToolCall::ManageTask { .. } => Some(
            "Refused `manage_task` input to a running shell: the guard cannot inspect commands \
sent to a running task. Run a new `run_command` instead."
                .into(),
        ),
        AgyToolCall::SendCommandInput => Some(
            "Refused `send_command_input`: the guard cannot inspect commands sent to a running \
shell. Run a new `run_command` instead."
                .into(),
        ),
        AgyToolCall::RunWorkflow => Some(
            "Refused `run_workflow`: workflows execute Python outside the Lead guard. Use \
hyprlayer MCP tools or spawn an agent in a workstream instead."
                .into(),
        ),
        AgyToolCall::Swarm => Some(
            "Refused `swarm`: use `create_workstream` and `spawn_agent` to run agents under \
Hyprlayer."
                .into(),
        ),
        AgyToolCall::RunCommand {
            persistent: true, ..
        } => Some(
            "Refused `run_command` with a persistent terminal: the guard cannot track state \
across persistent terminals. Run a plain `run_command` instead."
                .into(),
        ),
        AgyToolCall::RunCommand {
            persistent: false,
            command,
            cwd: raw_cwd,
        } => {
            let Some(command) = command else {
                return Some(ctx.unreadable_reason().into());
            };
            if ctx.names_protected_root(command) {
                return Some("The Lead cannot touch Hyprlayer's guard configuration.".into());
            }
            let cmd_cwd = match raw_cwd {
                Some(raw) => match ctx.resolve_path(&cwd, raw) {
                    Some(path) => path,
                    None => return Some(ctx.unreadable_reason().into()),
                },
                None => cwd,
            };
            ctx.shell_refusal(&cmd_cwd, command)
                .map(|what| ctx.format_refusal(&what))
        }
        AgyToolCall::FileEdit { paths } => {
            if paths.is_empty() {
                return Some(ctx.unreadable_reason().into());
            }
            let allowed = paths.iter().all(|raw| {
                ctx.resolve_path(&cwd, raw).is_some_and(|resolved| {
                    ctx.may_edit(&resolved, false)
                        || ctx.may_edit_artifact(&resolved, artifact_dir.as_deref())
                })
            });
            (!allowed).then(|| ctx.format_refusal("a file edit"))
        }
        AgyToolCall::Unknown(other) => Some(format!(
            "The Lead's guard does not recognize tool `{other}`, so it refused it. Use a \
standard read, edit, or shell tool or a hyprlayer MCP tool instead."
        )),
    }
}
