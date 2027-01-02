pub const MCP_SERVER: &str = "hyprlayer";
pub const AGENT_CTL_ENV: &str = "HYPRLAYER_CTL";

pub const AGENT_ENV: [&str; 6] = [
    "HYPRLAYER_CTL",
    "HYPRLAYER_SOCKET",
    "HYPRLAYER_AGENT_TOKEN",
    "HYPRLAYER_WORKSTREAM_ID",
    "HYPRLAYER_SESSION_ID",
    "HYPRLAYER_TERMINAL_ID",
];

pub const READ_TOOLS: [&str; 14] = [
    "whoami",
    "list_workstreams",
    "list_agents",
    "read_agent",
    "list_docs",
    "read_doc",
    "pr_status",
    "git_status",
    "script_output",
    "notify_user",
    "request_attention",
    "read_terminal",
    "wake_when",
    "read_prompt",
];

pub const ACTION_TOOLS: [&str; 38] = [
    "answer_prompt",
    "spawn_agent",
    "wait_agent",
    "message_agent",
    "prompt_and_wait",
    "stop_agent",
    "kill_agent",
    "archive_agent",
    "archive_workstream",
    "answer_question",
    "set_agent_title",
    "lead_memory",
    "list_leads",
    "read_lead_thread",
    "message_lead",
    "hand_over",
    "update_handover",
    "commit_workstream",
    "queue_add",
    "queue_list",
    "queue_start",
    "queue_done",
    "queue_remove",
    "merge_line",
    "merge_line_join",
    "merge_line_move",
    "merge_line_take_out",
    "merge_line_resume",
    "create_workstream",
    "approve_plan",
    "validate_plan",
    "start_goal",
    "stop_goal",
    "run_script",
    "stop_script",
    "comment",
    "resolve_comment",
    "reveal",
];

pub fn all_mcp_tools() -> impl Iterator<Item = &'static str> {
    READ_TOOLS.into_iter().chain(ACTION_TOOLS)
}

pub fn is_mcp_tool(name: &str) -> bool {
    READ_TOOLS.contains(&name) || ACTION_TOOLS.contains(&name)
}

pub fn is_hyprlayer_mcp_tool(tool_name: &str) -> bool {
    tool_name
        .strip_prefix("mcp__hyprlayer__")
        .is_some_and(is_mcp_tool)
}

pub fn mcp_allow_rules() -> Vec<String> {
    all_mcp_tools()
        .map(|tool| format!("mcp__{MCP_SERVER}__{tool}"))
        .collect()
}

// WHY: leaves the ctl path out because it is the command.
pub fn mcp_env(identity_env: &[(String, String)]) -> impl Iterator<Item = &(String, String)> {
    identity_env.iter().filter(|(k, _)| k != AGENT_CTL_ENV)
}
