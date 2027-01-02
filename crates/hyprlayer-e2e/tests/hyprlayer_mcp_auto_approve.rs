use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_core::agent_helpers::evaluate_helper_guard_with_context;
use hyprlayer_core::agent_protections::{RuleVerdict, evaluate_rules};
use hyprlayer_core::agents::{AgentOverlay, AgentRule, AgentRuleAction};
use hyprlayer_core::chat_agent::{ChatAgentResolveInput, resolve_chat_agent};
use hyprlayer_core::claude::helpers::HelperGuardVerdict;
use hyprlayer_core::claude::settings_check::claude_settings_ask_or_deny_tool;
use hyprlayer_core::contract::HelperGuardPolicy;
use hyprlayer_core::models::{AgentControlLevel, PermissionMode, PtyLaunchSession};
use hyprlayer_core::runtime::agent_control::inject::all_mcp_tools;
use hyprlayer_core::settings::LeadPermissionMode;
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, PTY_CLAUDE, env_var, install, launch_log, run_face, set_engine, set_level,
    tool_failed, tool_text, update_settings,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::leads::{import, parsed};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, eventually, json, server_binary, text};
use hyprlayer_server::client::{EventStream, RpcClient, TerminalStream};
use hyprlayer_server::streams::StreamStartOpts;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

const IO: Duration = Duration::from_secs(30);

const REALISTIC_CLAUDE: &str = r#"#!/bin/sh
[ "$1" = --version ] && { echo '2.1.358 (Claude Code)'; exit 0; }
base="$(dirname "$0")/../mcp-approve-logs"
sid=""; mode="default"; allowed=""; disallowed=""; mcp=""; settings=""; prev=""
for a in "$@"; do
  case "$prev" in
    --session-id|--resume) sid="$a" ;;
    --permission-mode) mode="$a" ;;
    --allowedTools) allowed="$a" ;;
    --disallowedTools) disallowed="$a" ;;
    --mcp-config) mcp="$a" ;;
    --settings) settings="$a" ;;
  esac
  prev="$a"
done
dir="$base/$sid"
mkdir -p "$dir"
for a in "$@"; do printf '%s\n' "$a"; done > "$dir/argv.part"
mv -f "$dir/argv.part" "$dir/argv"
env | grep -E '^(HYPRLAYER_|CLAUDE)' > "$dir/env.part"
mv -f "$dir/env.part" "$dir/agent-env"
[ -f "$mcp" ] && cp "$mcp" "$dir/mcp.json"
[ -f "$settings" ] && cp "$settings" "$dir/settings.json"

in_list() {
  needle="$1"
  list="$2"
  for item in $list; do
    [ "$item" = "$needle" ] && return 0
  done
  return 1
}

settings_has_rule() {
  kind="$1"
  needle="$2"
  file="$PWD/.claude/settings.json"
  [ -f "$file" ] || return 1
  compact=$(tr -d ' \n\r\t' < "$file")
  arr=$(printf '%s' "$compact" | sed -n "s/.*\"$kind\":\[\([^]]*\)\].*/\1/p")
  case ",$arr," in
    *",\"$needle\","*) return 0 ;;
  esac
  case "$needle" in
    mcp__hyprlayer__*)
      case ",$arr," in
        *",\"mcp__hyprlayer\","*) return 0 ;;
      esac ;;
  esac
  return 1
}

is_readonly_tool() {
  case "$1" in
    mcp__hyprlayer__whoami|mcp__hyprlayer__list_workstreams|mcp__hyprlayer__list_agents|mcp__hyprlayer__read_agent|mcp__hyprlayer__list_docs|mcp__hyprlayer__read_doc|mcp__hyprlayer__pr_status|mcp__hyprlayer__git_status|mcp__hyprlayer__script_output|mcp__hyprlayer__notify_user|mcp__hyprlayer__request_attention|mcp__hyprlayer__read_terminal|mcp__hyprlayer__wake_when|mcp__hyprlayer__read_prompt)
      return 0 ;;
  esac
  return 1
}

printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[]}\n' "$sid"
turn=0
refuse_switch=0
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"set_permission_mode"'*)
      req_id=$(printf '%s' "$line" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
      if [ "$refuse_switch" = "1" ]; then
        printf '{"type":"control_response","response":{"subtype":"error","request_id":"%s","error":"mode switch refused"}}\n' "$req_id"
        continue
      fi
      next_mode=$(printf '%s' "$line" | sed -n 's/.*"mode":"\([^"]*\)".*/\1/p')
      [ -n "$next_mode" ] && mode="$next_mode"
      printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{}}}\n' "$req_id"
      printf '{"type":"system","subtype":"status","status":null,"permissionMode":"%s","session_id":"%s"}\n' "$mode" "$sid"
      continue ;;
    *'"subtype":"initialize"'*|*'"type":"control_response"'*)
      continue ;;
  esac
  case "$line" in
    *'"type":"user"'*) ;;
    *) continue ;;
  esac
  turn=$((turn + 1))
  if printf '%s' "$line" | grep -q 'REFUSE_MODE_SWITCH'; then
    refuse_switch=1
  elif printf '%s' "$line" | grep -q 'FORCE_ASK:'; then
    tool=$(printf '%s' "$line" | sed -n 's/.*FORCE_ASK:\([a-zA-Z0-9_-]*\).*/\1/p')
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_%s","name":"%s","input":{}}]},"session_id":"%s"}\n' "$turn" "$tool" "$sid"
    printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"%s","input":{},"tool_use_id":"toolu_%s"}}\n' "$turn" "$tool" "$turn"
    IFS= read -r resp || exit 0
    if printf '%s' "$resp" | grep -q '"behavior":"allow"'; then
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_%s","content":"OK:%s","is_error":false}]},"session_id":"%s"}\n' "$turn" "$tool" "$sid"
    else
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_%s","content":"DENIED:%s","is_error":true}]},"session_id":"%s"}\n' "$turn" "$tool" "$sid"
    fi
  elif printf '%s' "$line" | grep -q 'UNMAPPED_SUBAGENT:'; then
    tool=$(printf '%s' "$line" | sed -n 's/.*UNMAPPED_SUBAGENT:\([a-zA-Z0-9_-]*\).*/\1/p')
    printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"%s","input":{},"tool_use_id":"toolu_unmapped_%s","agent_id":"unmapped_%s"}}\n' "$turn" "$tool" "$turn" "$turn"
    IFS= read -r resp || exit 0
    if printf '%s' "$resp" | grep -q '"behavior":"allow"'; then
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_unmapped_%s","content":"OK:%s","is_error":false}]},"session_id":"%s"}\n' "$turn" "$tool" "$sid"
    else
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_unmapped_%s","content":"DENIED:%s","is_error":true}]},"session_id":"%s"}\n' "$turn" "$tool" "$sid"
    fi
  elif printf '%s' "$line" | grep -q 'HALF_KNOWN_SUBAGENT:'; then
    spec=$(printf '%s' "$line" | sed -n 's/.*HALF_KNOWN_SUBAGENT:\([a-zA-Z0-9_:-]*\).*/\1/p')
    outer="${spec%%:*}"
    tool="${spec#*:}"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_hk_outer_%s","name":"Agent","input":{"subagent_type":"%s"}}]},"session_id":"%s"}\n' "$turn" "$outer" "$sid"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_hk_inner_%s","name":"Subagent","input":{}}]},"parent_tool_use_id":"toolu_hk_outer_%s","session_id":"%s"}\n' "$turn" "$turn" "$sid"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_hk_call_%s","name":"%s","input":{}}]},"parent_tool_use_id":"toolu_hk_inner_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"%s","input":{},"tool_use_id":"toolu_hk_call_%s"}}\n' "$turn" "$tool" "$turn"
    IFS= read -r resp || exit 0
    if printf '%s' "$resp" | grep -q '"behavior":"allow"'; then
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_hk_call_%s","content":"OK:%s","is_error":false}]},"parent_tool_use_id":"toolu_hk_inner_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    else
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_hk_call_%s","content":"DENIED:%s","is_error":true}]},"parent_tool_use_id":"toolu_hk_inner_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    fi
  elif printf '%s' "$line" | grep -q 'DEFAULT_SUBAGENT:'; then
    tool=$(printf '%s' "$line" | sed -n 's/.*DEFAULT_SUBAGENT:\([a-zA-Z0-9_-]*\).*/\1/p')
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_def_parent_%s","name":"Agent","input":{}}]},"session_id":"%s"}\n' "$turn" "$sid"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_def_child_%s","name":"%s","input":{}}]},"parent_tool_use_id":"toolu_def_parent_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"%s","input":{},"tool_use_id":"toolu_def_child_%s"}}\n' "$turn" "$tool" "$turn"
    IFS= read -r resp || exit 0
    if printf '%s' "$resp" | grep -q '"behavior":"allow"'; then
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_def_child_%s","content":"OK:%s","is_error":false}]},"parent_tool_use_id":"toolu_def_parent_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    else
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_def_child_%s","content":"DENIED:%s","is_error":true}]},"parent_tool_use_id":"toolu_def_parent_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    fi
  elif printf '%s' "$line" | grep -q 'NESTED_SUBAGENT:'; then
    spec=$(printf '%s' "$line" | sed -n 's/.*NESTED_SUBAGENT:\([a-zA-Z0-9_:-]*\).*/\1/p')
    outer="${spec%%:*}"
    rest="${spec#*:}"
    inner="${rest%%:*}"
    tool="${rest#*:}"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_outer_%s","name":"Agent","input":{"subagent_type":"%s"}}]},"session_id":"%s"}\n' "$turn" "$outer" "$sid"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_inner_%s","name":"Agent","input":{"subagent_type":"%s"}}]},"parent_tool_use_id":"toolu_outer_%s","session_id":"%s"}\n' "$turn" "$inner" "$turn" "$sid"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_nested_%s","name":"%s","input":{}}]},"parent_tool_use_id":"toolu_inner_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"%s","input":{},"tool_use_id":"toolu_nested_%s"}}\n' "$turn" "$tool" "$turn"
    IFS= read -r resp || exit 0
    if printf '%s' "$resp" | grep -q '"behavior":"allow"'; then
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_nested_%s","content":"OK:%s","is_error":false}]},"parent_tool_use_id":"toolu_inner_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    else
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_nested_%s","content":"DENIED:%s","is_error":true}]},"parent_tool_use_id":"toolu_inner_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    fi
  elif printf '%s' "$line" | grep -q 'EARLY_SUBAGENT:'; then
    spec=$(printf '%s' "$line" | sed -n 's/.*EARLY_SUBAGENT:\([a-zA-Z0-9_:-]*\).*/\1/p')
    helper="${spec%%:*}"
    tool="${spec#*:}"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_early_parent_%s","name":"Agent","input":{"subagent_type":"%s"}}]},"session_id":"%s"}\n' "$turn" "$helper" "$sid"
    printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"%s","input":{},"tool_use_id":"toolu_early_child_%s","agent_id":"early_%s"}}\n' "$turn" "$tool" "$turn" "$turn"
    IFS= read -r resp || exit 0
    if printf '%s' "$resp" | grep -q '"behavior":"allow"'; then
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_early_child_%s","content":"OK:%s","is_error":false}]},"parent_tool_use_id":"toolu_early_parent_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    else
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_early_child_%s","content":"DENIED:%s","is_error":true}]},"parent_tool_use_id":"toolu_early_parent_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    fi
  elif printf '%s' "$line" | grep -q 'NESTED_BG_AFTER_PARENT:'; then
    spec=$(printf '%s' "$line" | sed -n 's/.*NESTED_BG_AFTER_PARENT:\([a-zA-Z0-9_:-]*\).*/\1/p')
    outer="${spec%%:*}"
    rest="${spec#*:}"
    inner="${rest%%:*}"
    tool="${rest#*:}"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_nba_outer_%s","name":"Agent","input":{"subagent_type":"%s"}}]},"session_id":"%s"}\n' "$turn" "$outer" "$sid"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_nba_inner_%s","name":"Task","input":{"subagent_type":"%s","run_in_background":true}}]},"parent_tool_use_id":"toolu_nba_outer_%s","session_id":"%s"}\n' "$turn" "$inner" "$turn" "$sid"
    printf '{"type":"system","subtype":"task_started","task_id":"nba_bg_%s","tool_use_id":"toolu_nba_inner_%s","session_id":"%s"}\n' "$turn" "$turn" "$sid"
    printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_nba_inner_%s","content":"Async agent launched. agentId: nba_bg_%s","is_error":false}]},"parent_tool_use_id":"toolu_nba_outer_%s","session_id":"%s"}\n' "$turn" "$turn" "$turn" "$sid"
    printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_nba_outer_%s","content":"Parent finished","is_error":false}]},"session_id":"%s"}\n' "$turn" "$sid"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"DONE:%s"}]},"session_id":"%s"}\n' "$turn" "$sid"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"DONE:%s","session_id":"%s","num_turns":1,"total_cost_usd":0.01}\n' "$turn" "$sid"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_nba_call_%s","name":"%s","input":{}}]},"parent_tool_use_id":"toolu_nba_inner_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    printf '{"type":"control_request","request_id":"req-nba-%s","request":{"subtype":"can_use_tool","tool_name":"%s","input":{},"tool_use_id":"toolu_nba_call_%s","agent_id":"nba_bg_%s"}}\n' "$turn" "$tool" "$turn" "$turn"
    IFS= read -r resp || exit 0
    if printf '%s' "$resp" | grep -q '"behavior":"allow"'; then
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_nba_call_%s","content":"OK:%s","is_error":false}]},"parent_tool_use_id":"toolu_nba_inner_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    else
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_nba_call_%s","content":"DENIED:%s","is_error":true}]},"parent_tool_use_id":"toolu_nba_inner_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    fi
    printf '{"type":"system","subtype":"task_notification","task_id":"nba_bg_%s","tool_use_id":"toolu_nba_inner_%s","status":"completed","session_id":"%s"}\n' "$turn" "$turn" "$sid"
    continue
  elif printf '%s' "$line" | grep -q 'BG_SUBAGENT:'; then
    spec=$(printf '%s' "$line" | sed -n 's/.*BG_SUBAGENT:\([a-zA-Z0-9_:-]*\).*/\1/p')
    helper="${spec%%:*}"
    tool="${spec#*:}"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_bg_parent_%s","name":"Task","input":{"subagent_type":"%s","run_in_background":true}}]},"session_id":"%s"}\n' "$turn" "$helper" "$sid"
    printf '{"type":"system","subtype":"task_started","task_id":"bg_%s","tool_use_id":"toolu_bg_parent_%s","session_id":"%s"}\n' "$turn" "$turn" "$sid"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"DONE:%s"}]},"session_id":"%s"}\n' "$turn" "$sid"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"DONE:%s","session_id":"%s","num_turns":1,"total_cost_usd":0.01}\n' "$turn" "$sid"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_bg_child_%s","name":"%s","input":{}}]},"parent_tool_use_id":"toolu_bg_parent_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    printf '{"type":"control_request","request_id":"req-bg-%s","request":{"subtype":"can_use_tool","tool_name":"%s","input":{},"tool_use_id":"toolu_bg_child_%s","agent_id":"bg_%s"}}\n' "$turn" "$tool" "$turn" "$turn"
    IFS= read -r resp || exit 0
    if printf '%s' "$resp" | grep -q '"behavior":"allow"'; then
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_bg_child_%s","content":"OK:%s","is_error":false}]},"parent_tool_use_id":"toolu_bg_parent_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    else
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_bg_child_%s","content":"DENIED:%s","is_error":true}]},"parent_tool_use_id":"toolu_bg_parent_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    fi
    printf '{"type":"system","subtype":"task_notification","task_id":"bg_%s","tool_use_id":"toolu_bg_parent_%s","status":"completed","session_id":"%s"}\n' "$turn" "$turn" "$sid"
    continue
  elif printf '%s' "$line" | grep -q 'SUBAGENT:'; then
    spec=$(printf '%s' "$line" | sed -n 's/.*SUBAGENT:\([a-zA-Z0-9_:-]*\).*/\1/p')
    helper="${spec%%:*}"
    tool="${spec#*:}"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_parent_%s","name":"Task","input":{"subagent_type":"%s"}}]},"session_id":"%s"}\n' "$turn" "$helper" "$sid"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_child_%s","name":"%s","input":{}}]},"parent_tool_use_id":"toolu_parent_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"%s","input":{},"tool_use_id":"toolu_child_%s"}}\n' "$turn" "$tool" "$turn"
    IFS= read -r resp || exit 0
    if printf '%s' "$resp" | grep -q '"behavior":"allow"'; then
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_child_%s","content":"OK:%s","is_error":false}]},"parent_tool_use_id":"toolu_parent_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    else
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_child_%s","content":"DENIED:%s","is_error":true}]},"parent_tool_use_id":"toolu_parent_%s","session_id":"%s"}\n' "$turn" "$tool" "$turn" "$sid"
    fi
  elif printf '%s' "$line" | grep -q 'CALL:'; then
    tool=$(printf '%s' "$line" | sed -n 's/.*CALL:\([a-zA-Z0-9_-]*\).*/\1/p')
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_%s","name":"%s","input":{}}]},"session_id":"%s"}\n' "$turn" "$tool" "$sid"
    decision="ask"
    if in_list "$tool" "$disallowed" || settings_has_rule "deny" "$tool"; then
      decision="deny"
    elif settings_has_rule "ask" "$tool"; then
      decision="ask"
    elif [ "$mode" = "bypassPermissions" ]; then
      decision="allow"
    elif [ "$mode" = "plan" ]; then
      if is_readonly_tool "$tool" && in_list "$tool" "$allowed"; then
        decision="allow"
      else
        decision="ask"
      fi
    elif [ "$mode" = "dontAsk" ]; then
      if in_list "$tool" "$allowed"; then
        decision="allow"
      else
        decision="deny"
      fi
    else
      if in_list "$tool" "$allowed"; then
        decision="allow"
      else
        decision="ask"
      fi
    fi
    case "$decision" in
      allow)
        printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_%s","content":"OK:%s","is_error":false}]},"session_id":"%s"}\n' "$turn" "$tool" "$sid" ;;
      deny)
        printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_%s","content":"Permission to use %s has been denied","is_error":true}]},"session_id":"%s"}\n' "$turn" "$tool" "$sid" ;;
      ask)
        printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"%s","input":{},"tool_use_id":"toolu_%s"}}\n' "$turn" "$tool" "$turn"
        IFS= read -r resp || exit 0
        if printf '%s' "$resp" | grep -q '"behavior":"allow"'; then
          printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_%s","content":"OK:%s","is_error":false}]},"session_id":"%s"}\n' "$turn" "$tool" "$sid"
        else
          printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_%s","content":"DENIED:%s","is_error":true}]},"session_id":"%s"}\n' "$turn" "$tool" "$sid"
        fi ;;
    esac
  fi
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"DONE:%s"}]},"session_id":"%s"}\n' "$turn" "$sid"
  printf '{"type":"result","subtype":"success","is_error":false,"result":"DONE:%s","session_id":"%s","num_turns":1,"total_cost_usd":0.01}\n' "$turn" "$sid"
done
"#;

const PTY_OPENCODE_PROBE: &str = r#"#!/bin/sh
base="$(dirname "$0")/../agent-control"
dir="$base/${HYPRLAYER_TERMINAL_ID:-opencode-anon}"
mkdir -p "$dir"
for a in "$@"; do printf '%s\n' "$a"; done > "$dir/argv.part"
printf '%s' "$OPENCODE_CONFIG_CONTENT" > "$dir/config.part"
env | grep -E '^(HYPRLAYER_|OPENCODE_)' > "$dir/env.part"
mv -f "$dir/config.part" "$dir/config.json"
mv -f "$dir/env.part" "$dir/env"
mv -f "$dir/argv.part" "$dir/argv"
while IFS= read -r line; do
  [ "$line" = "exit" ] && exit 0
done
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hyprlayer_mcp_auto_approve() {
    let mut sandbox = Sandbox::new();
    sandbox.set_env("HYPRLAYER_LEAD_POST_WAIT_MS", "500");
    sandbox.stage_tool("claude", REALISTIC_CLAUDE);
    sandbox.stage_binary("opencode", Path::new(env!("CARGO_BIN_EXE_opencode_stub")));
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let pty_opencode = install(&sandbox, "pty-opencode", PTY_OPENCODE_PROBE);

    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("hyprlayer_mcp_auto_approve", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let other_project = import(&mut j, &c, &sandbox, "peer-repo").await;
    let view = create_workstream(&mut j, &c, &project, "AutoApprove").await;
    let ws = text(&view, "/item/id");
    let worktree = PathBuf::from(text(&view, "/item/worktreePath"));
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    set_engine(&mut j, &c, "opencode", &pty_opencode, &[]).await;

    let expected_tools: BTreeSet<String> = all_mcp_tools().map(str::to_string).collect();

    j.step("every Claude permission mode auto-approves hyprlayer write tools without wildcards");
    let all_modes = [
        PermissionMode::Default,
        PermissionMode::AcceptEdits,
        PermissionMode::Auto,
        PermissionMode::Plan,
        PermissionMode::DontAsk,
        PermissionMode::BypassPermissions,
    ];
    let mut mode_results = Vec::new();
    let mut plan_session_id = String::new();
    for mode in all_modes {
        let (sid, mut ev) = start_claude(&c, &ws, mode, "CALL:mcp__hyprlayer__queue_add").await;
        let turn1 = collect_turn(&c, &sid, &mut ev).await;
        let argv = read_stub_argv(&sandbox, &sid).await;
        let allowed = allowed_hyprlayer_tools(&argv);
        let has_wildcard = flag_values(&argv, "--allowedTools")
            .iter()
            .any(|v| v.starts_with("mcp__hyprlayer") && v.contains('*'));
        let turn1_ok = turn1.asks.is_empty()
            && turn1.ok_results == vec!["OK:mcp__hyprlayer__queue_add"]
            && turn1.err_results.is_empty();

        send_turn(&c, &sid, "CALL:mcp__hyprlayer__create_workstream").await;
        let turn2 = collect_turn(&c, &sid, &mut ev).await;
        let turn2_ok = turn2.asks.is_empty()
            && turn2.ok_results == vec!["OK:mcp__hyprlayer__create_workstream"]
            && turn2.err_results.is_empty();

        mode_results.push(json!({
            "mode": mode.as_str(),
            "exactCount": allowed.len(),
            "matchesAll": allowed == expected_tools,
            "hasWildcard": has_wildcard,
            "queueAddOk": turn1_ok,
            "createWorkstreamOk": turn2_ok,
        }));
        if mode == PermissionMode::Plan {
            plan_session_id = sid.clone();
            drop(ev);
        } else {
            drop(ev);
            let _ = c.kill_session(sid).await;
        }
    }
    let all_modes_ok = mode_results.iter().all(|r| {
        r["matchesAll"] == json!(true)
            && r["hasWildcard"] == json!(false)
            && r["queueAddOk"] == json!(true)
            && r["createWorkstreamOk"] == json!(true)
    });
    j.guard(
        "all 6 Claude modes pass exact hyprlayer rules and run write tools with no permission card",
        all_modes_ok,
        json!({ "modes": mode_results }),
    );

    j.step("live mode switches and resumed Plan chats stay consistent");
    let (live_sid, mut live_ev) = start_claude(
        &c,
        &ws,
        PermissionMode::Default,
        "CALL:mcp__hyprlayer__queue_add",
    )
    .await;
    let t_default = collect_turn(&c, &live_sid, &mut live_ev).await;
    c.set_session_permission_mode(live_sid.clone(), Some(PermissionMode::Plan))
        .await
        .expect("switch to plan");
    wait_permission_mode(&mut live_ev, PermissionMode::Plan).await;
    send_turn(&c, &live_sid, "CALL:mcp__hyprlayer__queue_add").await;
    let t_live_plan = collect_turn(&c, &live_sid, &mut live_ev).await;
    c.set_session_permission_mode(live_sid.clone(), Some(PermissionMode::Default))
        .await
        .expect("switch back to default");
    wait_permission_mode(&mut live_ev, PermissionMode::Default).await;
    send_turn(&c, &live_sid, "FORCE_ASK:mcp__hyprlayer__queue_add").await;
    let t_default_force_ask = collect_ask_and_answer(&c, &live_sid, &mut live_ev, false).await;
    send_turn(&c, &live_sid, "REFUSE_MODE_SWITCH").await;
    let _ = collect_turn(&c, &live_sid, &mut live_ev).await;
    c.set_session_permission_mode(live_sid.clone(), Some(PermissionMode::Plan))
        .await
        .expect("attempt refused switch to plan");
    send_turn(&c, &live_sid, "FORCE_ASK:mcp__hyprlayer__queue_add").await;
    let t_refused_switch = collect_ask_and_answer(&c, &live_sid, &mut live_ev, false).await;
    drop(live_ev);
    let _ = c.kill_session(live_sid).await;

    let _ = c.kill_session(plan_session_id.clone()).await;
    wait_session_ended(&c, &ws, &plan_session_id).await;
    let (_, _, _, mut resumed_ev) = c
        .resume_session_stream(
            plan_session_id.clone(),
            None,
            None,
            Some(PermissionMode::Plan),
            None,
        )
        .await
        .expect("resume plan session");
    send_turn(&c, &plan_session_id, "CALL:mcp__hyprlayer__queue_add").await;
    let t_resumed_plan = collect_turn(&c, &plan_session_id, &mut resumed_ev).await;
    j.guard(
        "live switch into Plan auto-approves, leaving Plan or a refused switch keeps Plan auto-approve off, and resumed Plan auto-approves",
        t_default.asks.is_empty()
            && t_live_plan.asks.is_empty()
            && t_live_plan.ok_results == vec!["OK:mcp__hyprlayer__queue_add"]
            && t_default_force_ask.asks == vec!["mcp__hyprlayer__queue_add"]
            && t_refused_switch.asks == vec!["mcp__hyprlayer__queue_add"]
            && t_resumed_plan.asks.is_empty()
            && t_resumed_plan.ok_results == vec!["OK:mcp__hyprlayer__queue_add"],
        json!({
            "defaultAsks": t_default.asks.len(),
            "livePlanAsks": t_live_plan.asks.len(),
            "afterLeavingPlanAsks": t_default_force_ask.asks,
            "afterRefusedSwitchAsks": t_refused_switch.asks,
            "resumedPlanAsks": t_resumed_plan.asks.len(),
        }),
    );

    j.step("foreign servers still ask in Default and Plan and deny in DontAsk");
    let mut foreign_default = Vec::new();
    let (fd_sid, mut fd_ev) = start_claude(
        &c,
        &ws,
        PermissionMode::Default,
        "CALL:mcp__hyprlayer-x__ping",
    )
    .await;
    let fd1 = collect_ask_and_answer(&c, &fd_sid, &mut fd_ev, false).await;
    foreign_default.extend(fd1.asks);
    send_turn(&c, &fd_sid, "CALL:mcp__hyprlayer__x__ping").await;
    let fd2 = collect_ask_and_answer(&c, &fd_sid, &mut fd_ev, false).await;
    foreign_default.extend(fd2.asks);
    drop(fd_ev);
    let _ = c.kill_session(fd_sid).await;

    send_turn(&c, &plan_session_id, "CALL:mcp__hyprlayer-x__ping").await;
    let fp1 = collect_ask_and_answer(&c, &plan_session_id, &mut resumed_ev, false).await;
    send_turn(&c, &plan_session_id, "CALL:mcp__hyprlayer__x__ping").await;
    let fp2 = collect_ask_and_answer(&c, &plan_session_id, &mut resumed_ev, false).await;

    let (fda_sid, mut fda_ev) = start_claude(
        &c,
        &ws,
        PermissionMode::DontAsk,
        "CALL:mcp__hyprlayer-x__ping",
    )
    .await;
    let fda = collect_turn(&c, &fda_sid, &mut fda_ev).await;
    drop(fda_ev);
    let _ = c.kill_session(fda_sid).await;

    j.guard(
        "hyprlayer-x and hyprlayer__x still ask in Default/Plan and auto-deny in DontAsk",
        foreign_default == vec!["mcp__hyprlayer-x__ping", "mcp__hyprlayer__x__ping"]
            && fp1.asks == vec!["mcp__hyprlayer-x__ping"]
            && fp2.asks == vec!["mcp__hyprlayer__x__ping"]
            && fda.asks.is_empty()
            && fda.err_results.len() == 1,
        json!({
            "defaultAsks": foreign_default,
            "planDashAsks": fp1.asks,
            "planDoubleAsks": fp2.asks,
            "dontAskDenied": fda.err_results.len(),
        }),
    );

    j.step("user deny/ask rules and malformed Claude settings block auto-approval");
    let claude_settings_dir = worktree.join(".claude");
    std::fs::create_dir_all(&claude_settings_dir).expect("create .claude");
    let project_settings = claude_settings_dir.join("settings.json");
    std::fs::write(
        &project_settings,
        r#"{"permissions":{"deny":["mcp__hyprlayer__create_workstream"],"ask":["mcp__hyprlayer__queue_add"]}}"#,
    )
    .expect("write project claude settings");

    let (ur_sid, mut ur_ev) = start_claude(
        &c,
        &ws,
        PermissionMode::Default,
        "CALL:mcp__hyprlayer__create_workstream",
    )
    .await;
    let ur_deny = collect_turn(&c, &ur_sid, &mut ur_ev).await;
    send_turn(&c, &ur_sid, "CALL:mcp__hyprlayer__queue_add").await;
    let ur_ask = collect_ask_and_answer(&c, &ur_sid, &mut ur_ev, false).await;
    drop(ur_ev);
    let _ = c.kill_session(ur_sid).await;

    send_turn(&c, &plan_session_id, "CALL:mcp__hyprlayer__queue_add").await;
    let plan_user_ask = collect_ask_and_answer(&c, &plan_session_id, &mut resumed_ev, false).await;
    send_turn(
        &c,
        &plan_session_id,
        "FORCE_ASK:mcp__hyprlayer__create_workstream",
    )
    .await;
    let plan_user_deny = collect_ask_and_answer(&c, &plan_session_id, &mut resumed_ev, false).await;

    send_turn(
        &c,
        &plan_session_id,
        "UNMAPPED_SUBAGENT:mcp__hyprlayer__queue_add",
    )
    .await;
    let plan_unmapped_ask =
        collect_ask_and_answer(&c, &plan_session_id, &mut resumed_ev, false).await;
    send_turn(
        &c,
        &plan_session_id,
        "UNMAPPED_SUBAGENT:mcp__hyprlayer__create_workstream",
    )
    .await;
    let plan_unmapped_deny =
        collect_ask_and_answer(&c, &plan_session_id, &mut resumed_ev, false).await;

    std::fs::write(
        &project_settings,
        r#"{"permissions":{"ask":["mcp__hyprlayer"]}}"#,
    )
    .expect("write server-wide ask settings");
    send_turn(&c, &plan_session_id, "CALL:mcp__hyprlayer__queue_add").await;
    let plan_server_ask =
        collect_ask_and_answer(&c, &plan_session_id, &mut resumed_ev, false).await;

    std::fs::write(&project_settings, "{not json").expect("write malformed settings");
    send_turn(&c, &plan_session_id, "CALL:mcp__hyprlayer__queue_add").await;
    let plan_malformed = collect_ask_and_answer(&c, &plan_session_id, &mut resumed_ev, false).await;
    let _ = std::fs::remove_file(&project_settings);

    send_turn(
        &c,
        &plan_session_id,
        "UNMAPPED_SUBAGENT:mcp__hyprlayer__queue_add",
    )
    .await;
    let plan_unmapped_allowed = collect_turn(&c, &plan_session_id, &mut resumed_ev).await;

    let main_claude_dir = repo.join(".claude");
    std::fs::create_dir_all(&main_claude_dir).expect("create main .claude");
    let main_local_settings = main_claude_dir.join("settings.local.json");
    std::fs::write(
        &main_local_settings,
        r#"{"permissions":{"ask":["mcp__hyprlayer__queue_add"]}}"#,
    )
    .expect("write main checkout settings.local.json");
    send_turn(&c, &plan_session_id, "FORCE_ASK:mcp__hyprlayer__queue_add").await;
    let plan_main_local_ask =
        collect_ask_and_answer(&c, &plan_session_id, &mut resumed_ev, false).await;
    let _ = std::fs::remove_file(&main_local_settings);

    let managed_root = sandbox.root.join("managed-claude");
    let managed_drop_in = managed_root.join("managed-settings.d");
    std::fs::create_dir_all(&managed_drop_in).expect("create managed-settings.d");
    let managed_base = managed_root.join("managed-settings.json");
    std::fs::write(
        managed_drop_in.join("10-deny.json"),
        r#"{"permissions":{"deny":["mcp__hyprlayer__queue_add"]}}"#,
    )
    .expect("write managed drop-in");
    let managed_dropin_blocks = claude_settings_ask_or_deny_tool(
        None,
        &worktree,
        std::slice::from_ref(&managed_base),
        "mcp__hyprlayer__queue_add",
    );

    j.guard(
        "user deny blocks, user ask (tool, plain mcp__hyprlayer, main checkout settings.local.json, and managed-settings.d) surfaces a card in Default and Plan, and malformed settings fail closed",
        ur_deny.asks.is_empty()
            && ur_deny.err_results.len() == 1
            && ur_ask.asks == vec!["mcp__hyprlayer__queue_add"]
            && plan_user_ask.asks == vec!["mcp__hyprlayer__queue_add"]
            && plan_user_deny.asks == vec!["mcp__hyprlayer__create_workstream"]
            && plan_unmapped_ask.asks == vec!["mcp__hyprlayer__queue_add"]
            && plan_unmapped_deny.asks == vec!["mcp__hyprlayer__create_workstream"]
            && plan_unmapped_allowed.asks.is_empty()
            && plan_unmapped_allowed.ok_results == vec!["OK:mcp__hyprlayer__queue_add"]
            && plan_server_ask.asks == vec!["mcp__hyprlayer__queue_add"]
            && plan_malformed.asks == vec!["mcp__hyprlayer__queue_add"]
            && plan_main_local_ask.asks == vec!["mcp__hyprlayer__queue_add"]
            && managed_dropin_blocks,
        json!({
            "defaultDenyErrors": ur_deny.err_results.len(),
            "defaultAsk": ur_ask.asks,
            "planUserAsk": plan_user_ask.asks,
            "planUserDeny": plan_user_deny.asks,
            "planUnmappedAsk": plan_unmapped_ask.asks,
            "planUnmappedDeny": plan_unmapped_deny.asks,
            "planUnmappedAllowedAsks": plan_unmapped_allowed.asks.len(),
            "planServerAsk": plan_server_ask.asks,
            "planMalformed": plan_malformed.asks,
            "planMainLocalAsk": plan_main_local_ask.asks,
            "managedDropInBlocks": managed_dropin_blocks,
        }),
    );

    j.step(
        "Plan mode cannot escalate through hyprlayer MCP: server mode rank refuses looser children",
    );
    let plan_env = read_stub_env(&sandbox, &plan_session_id).await;
    let mut plan_mcp = McpDriver::start(&plan_env, false);
    plan_mcp.initialize("2025-06-18").await;
    let plan_queue = plan_mcp
        .call(
            "queue_add",
            json!({ "title": "Plan item", "summary": "queued from plan" }),
        )
        .await;
    let spawn_default = plan_mcp
        .call(
            "spawn_agent",
            json!({ "prompt": "escalate", "permission_mode": "default" }),
        )
        .await;
    let spawn_bypass = plan_mcp
        .call(
            "spawn_agent",
            json!({ "prompt": "escalate", "permission_mode": "bypassPermissions" }),
        )
        .await;
    drop(plan_mcp);
    drop(resumed_ev);
    let _ = c.kill_session(plan_session_id).await;
    j.guard(
        "Plan session can queue work at Full, while server mode rank refuses default and bypass children",
        !tool_failed(&plan_queue)
            && tool_failed(&spawn_default)
            && tool_text(&spawn_default).contains("above this agent's own plan")
            && tool_failed(&spawn_bypass)
            && tool_text(&spawn_bypass).contains("above this agent's own plan"),
        json!({
            "queueOk": !tool_failed(&plan_queue),
            "spawnDefault": first_line(&tool_text(&spawn_default)),
            "spawnBypass": first_line(&tool_text(&spawn_bypass)),
        }),
    );

    j.step("agent control off never auto-approves a user server named hyprlayer");
    set_level(&mut j, &c, AgentControlLevel::Off).await;
    let (off_sid, mut off_ev) = start_claude(
        &c,
        &ws,
        PermissionMode::Plan,
        "CALL:mcp__hyprlayer__queue_add",
    )
    .await;
    let off_ask = collect_ask_and_answer(&c, &off_sid, &mut off_ev, false).await;
    let off_argv = read_stub_argv(&sandbox, &off_sid).await;
    let off_has_mcp = !flag_values(&off_argv, "--mcp-config").is_empty();
    let off_has_allow = !allowed_hyprlayer_tools(&off_argv).is_empty();
    drop(off_ev);
    let _ = c.kill_session(off_sid).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    j.guard(
        "at Off, no MCP config or allow rules are injected and Plan mode does not auto-approve",
        !off_has_mcp && !off_has_allow && off_ask.asks == vec!["mcp__hyprlayer__queue_add"],
        json!({
            "hasMcpConfig": off_has_mcp,
            "hasAllowRules": off_has_allow,
            "planAsks": off_ask.asks,
        }),
    );

    j.step("Lead, child, and cross-project Lead message review");
    update_settings(&mut j, &c, |s| {
        let lead = s.agent_control.lead.get_or_insert_default();
        lead.enabled = true;
        lead.permission_mode = LeadPermissionMode(Some(PermissionMode::Default));
    })
    .await;
    let lead_a = start_lead(&c, &project, "CALL:mcp__hyprlayer__queue_add").await;
    let lead_b = start_lead(&c, &other_project, "CALL:mcp__hyprlayer__whoami").await;
    let lead_a_argv = read_stub_argv(&sandbox, &lead_a).await;
    let lead_a_allowed = allowed_hyprlayer_tools(&lead_a_argv);
    let lead_a_log = c.get_session_log(lead_a.clone()).await.expect("lead a log");
    let lead_a_asks: Vec<String> = lead_a_log
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::PermissionAsk { tool_name, .. } => Some(tool_name.clone()),
            _ => None,
        })
        .collect();
    let lead_a_env = read_stub_env(&sandbox, &lead_a).await;
    let mut lead_mcp = McpDriver::start(&lead_a_env, false);
    lead_mcp.initialize("2025-06-18").await;
    let lead_ws_created = lead_mcp
        .call("create_workstream", json!({ "title": "Lead child work" }))
        .await;
    let child_ws = text(&parsed(&lead_ws_created), "/id");
    let spawned_child = lead_mcp
        .call(
            "spawn_agent",
            json!({
                "workstream_id": child_ws,
                "harness": "claude",
                "prompt": "CALL:mcp__hyprlayer__queue_add",
            }),
        )
        .await;
    let child_sid = text(&parsed(&spawned_child), "/sessionId");
    let child_argv = read_stub_argv(&sandbox, &child_sid).await;
    let child_allowed = allowed_hyprlayer_tools(&child_argv);
    wait_session_done(&c, &child_sid).await;
    let child_asks: Vec<String> = c
        .get_session_log(child_sid.clone())
        .await
        .expect("child log")
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::PermissionAsk { tool_name, .. } => Some(tool_name.clone()),
            _ => None,
        })
        .collect();
    let letter = lead_mcp
        .call(
            "message_lead",
            json!({
                "project": "peer-repo",
                "summary": "Can peer-repo confirm its schema?",
            }),
        )
        .await;
    let letter_val = parsed(&letter);
    let letter_state = text(&letter_val, "/state");
    let threads = c
        .list_lead_threads(project.clone())
        .await
        .expect("list_lead_threads");
    let waiting_review = threads.iter().any(|t| t.waiting > 0);
    drop(lead_mcp);
    let _ = c.kill_session(child_sid).await;
    let _ = c.kill_session(lead_a).await;
    let _ = c.kill_session(lead_b).await;
    j.guard(
        "Lead and child get all 52 rules with no card, while message_lead still waits for user review",
        lead_a_allowed == expected_tools
            && lead_a_asks.is_empty()
            && !tool_failed(&lead_ws_created)
            && child_allowed == expected_tools
            && child_asks.is_empty()
            && !tool_failed(&letter)
            && letter_state == "waiting"
            && waiting_review,
        json!({
            "leadExactCount": lead_a_allowed.len(),
            "leadAsks": lead_a_asks,
            "childExactCount": child_allowed.len(),
            "childAsks": child_asks,
            "letterState": letter_state,
            "waitingReview": waiting_review,
        }),
    );

    j.step(
        "helper guards preserve read-only Plan helpers, Workshop rules, and external MCP checks",
    );
    let make_helper_policy =
        |mode: Option<PermissionMode>, strict_mcp: bool, rules: Vec<AgentRule>| HelperGuardPolicy {
            helper_name: "helper".into(),
            permission_mode: mode,
            parent_mode: PermissionMode::BypassPermissions,
            allowed_delegates: None,
            allowed_skills: None,
            safe_delegates: None,
            deny_all: false,
            rules,
            confined_write_roots: None,
            confined_read_roots: None,
            protected_write_paths: Vec::new(),
            protected_read_paths: Vec::new(),
            network_off: false,
            strict_mcp,
            harness: Some(Harness::Claude),
        };
    let eval = |policy: &HelperGuardPolicy, tool: &str| {
        evaluate_helper_guard_with_context(
            policy,
            tool,
            Some(&json!({})),
            Some(PermissionMode::BypassPermissions),
            &worktree,
        )
    };
    let plan_helper = make_helper_policy(Some(PermissionMode::Plan), false, Vec::new());
    let default_helper = make_helper_policy(Some(PermissionMode::Default), false, Vec::new());
    let dont_ask_helper = make_helper_policy(Some(PermissionMode::DontAsk), false, Vec::new());
    let strict_helper = make_helper_policy(None, true, Vec::new());
    let rule_helper = make_helper_policy(
        Some(PermissionMode::Default),
        false,
        vec![
            AgentRule {
                id: "r1".into(),
                action: AgentRuleAction::Deny,
                pattern: "mcp__hyprlayer__create_workstream".into(),
            },
            AgentRule {
                id: "r2".into(),
                action: AgentRuleAction::Ask,
                pattern: "mcp__hyprlayer__queue_add".into(),
            },
        ],
    );
    let server_rule_helper = make_helper_policy(
        Some(PermissionMode::Default),
        false,
        vec![AgentRule {
            id: "r3".into(),
            action: AgentRuleAction::Deny,
            pattern: "mcp__hyprlayer".into(),
        }],
    );
    let server_ask_rules = vec![AgentRule {
        id: "r4".into(),
        action: AgentRuleAction::Ask,
        pattern: "mcp__hyprlayer".into(),
    }];
    let helper_checks_ok = matches!(
        eval(&plan_helper, "mcp__hyprlayer__whoami"),
        HelperGuardVerdict::Allow
    ) && matches!(
        eval(&plan_helper, "mcp__hyprlayer__queue_add"),
        HelperGuardVerdict::Deny(_)
    ) && matches!(
        eval(&default_helper, "mcp__hyprlayer__queue_add"),
        HelperGuardVerdict::Allow
    ) && matches!(
        eval(&default_helper, "mcp__hyprlayer-x__ping"),
        HelperGuardVerdict::Ask(_)
    ) && matches!(
        eval(&default_helper, "mcp__hyprlayer__x__ping"),
        HelperGuardVerdict::Ask(_)
    ) && matches!(
        eval(&dont_ask_helper, "mcp__hyprlayer__queue_add"),
        HelperGuardVerdict::Allow
    ) && matches!(
        eval(&dont_ask_helper, "mcp__hyprlayer__x__ping"),
        HelperGuardVerdict::Deny(_)
    ) && matches!(
        eval(&strict_helper, "mcp__hyprlayer__queue_add"),
        HelperGuardVerdict::Allow
    ) && matches!(
        eval(&strict_helper, "mcp__hyprlayer__x__ping"),
        HelperGuardVerdict::Deny(_)
    ) && matches!(
        eval(&rule_helper, "mcp__hyprlayer__create_workstream"),
        HelperGuardVerdict::Deny(_)
    ) && matches!(
        eval(&rule_helper, "mcp__hyprlayer__queue_add"),
        HelperGuardVerdict::Ask(_)
    ) && matches!(
        eval(&server_rule_helper, "mcp__hyprlayer__queue_add"),
        HelperGuardVerdict::Deny(_)
    ) && matches!(
        eval(&server_rule_helper, "mcp__hyprlayer__whoami"),
        HelperGuardVerdict::Deny(_)
    ) && matches!(
        evaluate_rules(
            &server_ask_rules,
            "mcp__hyprlayer__queue_add",
            Some(&json!({})),
            &worktree,
            Some(PermissionMode::Plan),
        ),
        Some(RuleVerdict::Ask(_))
    );

    let agents_dir = worktree.join(".claude").join("agents");
    std::fs::create_dir_all(&agents_dir).expect("create .claude/agents");
    std::fs::write(
        agents_dir.join("planner.md"),
        "---\nname: planner\ndescription: Read-only planner\npermissionMode: plan\n---\nPlan only.\n",
    )
    .expect("write planner agent");
    let planner_key = format!("project:{project}::.claude/agents/planner.md");
    update_settings(&mut j, &c, |s| {
        s.agents.overlays.insert(
            planner_key,
            AgentOverlay {
                permission_mode: Some(PermissionMode::Plan),
                rules: vec![AgentRule {
                    id: "planner-no-whoami".into(),
                    action: AgentRuleAction::Ask,
                    pattern: "mcp__hyprlayer__whoami".into(),
                }],
                ..Default::default()
            },
        );
    })
    .await;
    let (sub_sid, mut sub_ev) = start_claude(
        &c,
        &ws,
        PermissionMode::Plan,
        "SUBAGENT:planner:mcp__hyprlayer__queue_add",
    )
    .await;
    let sub_plan_ask = collect_ask_and_answer(&c, &sub_sid, &mut sub_ev, false).await;
    send_turn(
        &c,
        &sub_sid,
        "NESTED_SUBAGENT:worker:planner:mcp__hyprlayer__whoami",
    )
    .await;
    let sub_nested_ask = collect_ask_and_answer(&c, &sub_sid, &mut sub_ev, false).await;
    send_turn(
        &c,
        &sub_sid,
        "EARLY_SUBAGENT:planner:mcp__hyprlayer__queue_add",
    )
    .await;
    let sub_early_ask = collect_ask_and_answer(&c, &sub_sid, &mut sub_ev, false).await;
    send_turn(
        &c,
        &sub_sid,
        "HALF_KNOWN_SUBAGENT:worker:mcp__hyprlayer__queue_add",
    )
    .await;
    let sub_half_known_ask = collect_ask_and_answer(&c, &sub_sid, &mut sub_ev, false).await;
    send_turn(&c, &sub_sid, "DEFAULT_SUBAGENT:mcp__hyprlayer__queue_add").await;
    let sub_default_allowed = collect_turn(&c, &sub_sid, &mut sub_ev).await;
    send_turn(&c, &sub_sid, "BG_SUBAGENT:planner:mcp__hyprlayer__whoami").await;
    let _ = collect_turn(&c, &sub_sid, &mut sub_ev).await;
    let (sub_bg_ask, _) = collect_post_result(&c, &sub_sid, &mut sub_ev).await;
    send_turn(
        &c,
        &sub_sid,
        "NESTED_BG_AFTER_PARENT:planner:worker:mcp__hyprlayer__whoami",
    )
    .await;
    let _ = collect_turn(&c, &sub_sid, &mut sub_ev).await;
    let (sub_bg_limited_parent_ask, _) = collect_post_result(&c, &sub_sid, &mut sub_ev).await;
    send_turn(
        &c,
        &sub_sid,
        "NESTED_BG_AFTER_PARENT:worker:worker:mcp__hyprlayer__queue_add",
    )
    .await;
    let _ = collect_turn(&c, &sub_sid, &mut sub_ev).await;
    let (sub_bg_unlimited_parent_ask, sub_bg_unlimited_parent_ok) =
        collect_post_result(&c, &sub_sid, &mut sub_ev).await;
    drop(sub_ev);
    let _ = c.kill_session(sub_sid).await;
    let _ = std::fs::remove_dir_all(&agents_dir);

    j.guard(
        "Plan helper stays read-only (direct, nested, early, half-known, and background after result or parent exit), default and unlimited background helpers auto-approve, and non-Plan helpers allow hyprlayer MCP while blocking foreign servers and Workshop rules",
        helper_checks_ok
            && sub_plan_ask.asks == vec!["mcp__hyprlayer__queue_add"]
            && sub_nested_ask.asks == vec!["mcp__hyprlayer__whoami"]
            && sub_early_ask.asks == vec!["mcp__hyprlayer__queue_add"]
            && sub_half_known_ask.asks == vec!["mcp__hyprlayer__queue_add"]
            && sub_default_allowed.asks.is_empty()
            && sub_default_allowed.ok_results == vec!["OK:mcp__hyprlayer__queue_add"]
            && sub_bg_ask == vec!["mcp__hyprlayer__whoami"]
            && sub_bg_limited_parent_ask == vec!["mcp__hyprlayer__whoami"]
            && sub_bg_unlimited_parent_ask.is_empty()
            && sub_bg_unlimited_parent_ok == vec!["OK:mcp__hyprlayer__queue_add"],
        json!({
            "helperGuardOk": helper_checks_ok,
            "planSubagentAsks": sub_plan_ask.asks,
            "nestedSubagentAsks": sub_nested_ask.asks,
            "earlySubagentAsks": sub_early_ask.asks,
            "halfKnownSubagentAsks": sub_half_known_ask.asks,
            "defaultSubagentAsks": sub_default_allowed.asks.len(),
            "bgAfterResultAsks": sub_bg_ask,
            "bgLimitedParentExitedAsks": sub_bg_limited_parent_ask,
            "bgUnlimitedParentExitedAsks": sub_bg_unlimited_parent_ask.len(),
        }),
    );

    j.step("Claude PTY settings allow all 52 tools and Plan PermissionRequest auto-allows safely");
    let (pty_id, _pty_stream) = launch_pty_with(
        &c,
        &ws,
        "claude-code",
        PtyLaunchSession {
            permission_mode: Some("plan".into()),
            ..Default::default()
        },
    )
    .await;
    let pty_dir = launch_log(&sandbox, &pty_id);
    assert!(
        eventually(IO, || pty_dir.join("settings.json").is_file()
            && pty_dir.join("env").is_file())
        .await,
        "PTY claude logged settings.json and env"
    );
    let pty_settings: Value = serde_json::from_str(
        &std::fs::read_to_string(pty_dir.join("settings.json")).expect("read pty settings"),
    )
    .expect("parse pty settings");
    let pty_allow: BTreeSet<String> = pty_settings["permissions"]["allow"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|s| s.strip_prefix("mcp__hyprlayer__").map(str::to_string))
        .collect();
    let pty_env = parse_env_file(&pty_dir.join("env"));
    let pty_plan_allow = run_face(
        &["hook", "claude", "PermissionRequest"],
        &pty_env,
        br#"{"session_id":"pty-s1","hook_event_name":"PermissionRequest","permission_mode":"plan","tool_name":"mcp__hyprlayer__queue_add","tool_input":{}}"#,
    )
    .await;
    let pty_plan_allowed =
        pty_plan_allow.code == Some(0) && pty_plan_allow.stdout.contains("\"behavior\":\"allow\"");

    let foreign_held = run_hook_briefly(
        &pty_env,
        br#"{"session_id":"pty-s1","hook_event_name":"PermissionRequest","permission_mode":"plan","tool_name":"mcp__hyprlayer__x__ping","tool_input":{}}"#,
    )
    .await;
    let subagent_held = run_hook_briefly(
        &pty_env,
        br#"{"session_id":"pty-s1","agent_id":"sub-1","hook_event_name":"PermissionRequest","permission_mode":"plan","tool_name":"mcp__hyprlayer__queue_add","tool_input":{}}"#,
    )
    .await;
    std::fs::write(
        &project_settings,
        r#"{"permissions":{"ask":["mcp__hyprlayer__queue_add"]}}"#,
    )
    .expect("write ask rule for pty");
    let user_ask_held = run_hook_briefly(
        &pty_env,
        br#"{"session_id":"pty-s1","hook_event_name":"PermissionRequest","permission_mode":"plan","tool_name":"mcp__hyprlayer__queue_add","tool_input":{}}"#,
    )
    .await;
    let _ = std::fs::remove_file(&project_settings);
    std::fs::write(
        &main_local_settings,
        r#"{"permissions":{"ask":["mcp__hyprlayer__queue_add"]}}"#,
    )
    .expect("write main checkout local ask rule for pty");
    let main_local_held = run_hook_briefly(
        &pty_env,
        br#"{"session_id":"pty-s1","hook_event_name":"PermissionRequest","permission_mode":"plan","tool_name":"mcp__hyprlayer__queue_add","tool_input":{}}"#,
    )
    .await;
    let _ = std::fs::remove_file(&main_local_settings);
    let _ = c.terminal_close(pty_id).await;
    j.guard(
        "PTY Claude gets all 52 rules, auto-allows Plan PermissionRequest, and still holds foreign servers, subagents, user ask rules, and main checkout settings.local.json",
        pty_allow == expected_tools
            && pty_plan_allowed
            && foreign_held
            && subagent_held
            && user_ask_held
            && main_local_held,
        json!({
            "ptyAllowCount": pty_allow.len(),
            "planHookAllowed": pty_plan_allowed,
            "foreignHeld": foreign_held,
            "subagentHeld": subagent_held,
            "userAskHeld": user_ask_held,
            "mainLocalHeld": main_local_held,
        }),
    );

    j.step("OpenCode PTY injects exact allow rules respecting user deny/ask, and OpenCode composer never auto-approves user hyprlayer server");
    let oc_json = worktree.join("opencode.json");
    std::fs::write(
        &oc_json,
        r#"{"permission":{"*":"ask","hyprlayer_queue_add":"deny","hyprlayer_create_workstream":"ask"}}"#,
    )
    .expect("write opencode.json");
    let (oc_def_id, _oc_def_stream) = launch_pty_with(
        &c,
        &ws,
        "opencode",
        PtyLaunchSession {
            permission_mode: Some("default".into()),
            ..Default::default()
        },
    )
    .await;
    let oc_def_dir = launch_log(&sandbox, &oc_def_id);
    assert!(
        eventually(IO, || oc_def_dir.join("config.json").is_file()).await,
        "PTY opencode (default) logged config.json"
    );
    let oc_def_cfg: Value = serde_json::from_str(
        &std::fs::read_to_string(oc_def_dir.join("config.json")).expect("read oc default config"),
    )
    .expect("parse oc default config");
    let oc_def_perms = oc_def_cfg["permissions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let oc_allowed_actions: BTreeSet<String> = oc_def_perms
        .iter()
        .filter(|r| r["effect"] == "allow" && r["resource"] == "*")
        .filter_map(|r| r["action"].as_str().map(str::to_string))
        .collect();
    let oc_def_cmd: Vec<String> = oc_def_cfg["mcp"]["hyprlayer"]["command"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let _ = c.terminal_close(oc_def_id).await;

    let (oc_byp_id, _oc_byp_stream) = launch_pty_with(
        &c,
        &ws,
        "opencode",
        PtyLaunchSession {
            bypass: true,
            ..Default::default()
        },
    )
    .await;
    let oc_byp_dir = launch_log(&sandbox, &oc_byp_id);
    assert!(
        eventually(IO, || oc_byp_dir.join("config.json").is_file()).await,
        "PTY opencode (bypass) logged config.json"
    );
    let oc_byp_cfg: Value = serde_json::from_str(
        &std::fs::read_to_string(oc_byp_dir.join("config.json")).expect("read oc bypass config"),
    )
    .expect("parse oc bypass config");
    let oc_byp_cmd: Vec<String> = oc_byp_cfg["mcp"]["hyprlayer"]["command"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let _ = c.terminal_close(oc_byp_id).await;
    let _ = std::fs::remove_file(&oc_json);

    let oc_stub_ctl = sandbox
        .app_data
        .join("opencode")
        .join("opencode-stub")
        .join("control.json");
    std::fs::create_dir_all(oc_stub_ctl.parent().expect("oc stub dir"))
        .expect("create oc stub dir");
    std::fs::write(
        &oc_stub_ctl,
        r#"{"ask":true,"askAction":"hyprlayer_queue_add"}"#,
    )
    .expect("write oc stub control");
    let (oc_sess, _, _, mut oc_ev) = c
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "call user hyprlayer".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                model: Some("opencode/stub-free".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start opencode composer");
    c.launch_and_converse(oc_sess.id.clone())
        .await
        .expect("launch opencode composer");
    let oc_composer_ask = collect_ask_and_answer(&c, &oc_sess.id, &mut oc_ev, false).await;
    drop(oc_ev);
    let _ = c.kill_session(oc_sess.id).await;

    let oc_server_denied = hyprlayer_core::opencode::permissions::hyprlayer_mcp_rules(
        &[],
        Some(r#"{"permission":{"*":"ask","mcp__hyprlayer":"deny"}}"#),
    );
    let oc_server_ask = hyprlayer_core::opencode::permissions::hyprlayer_mcp_rules(
        &[],
        Some(r#"{"permission":{"*":"ask","hyprlayer_*":"ask"}}"#),
    );
    let oc_catchall_deny = hyprlayer_core::opencode::permissions::hyprlayer_mcp_rules(
        &[],
        Some(r#"{"permission":{"*":"deny"}}"#),
    );
    let oc_catchall_deny_one_allow = hyprlayer_core::opencode::permissions::hyprlayer_mcp_rules(
        &[],
        Some(r#"{"permission":{"*":"deny","hyprlayer_whoami":"allow"}}"#),
    );
    let oc_catchall_ask = hyprlayer_core::opencode::permissions::hyprlayer_mcp_rules(
        &[],
        Some(r#"{"permission":{"*":"ask"}}"#),
    );
    let oc_dot_agent_dir = worktree.join(".claude").join("agents");
    std::fs::create_dir_all(&oc_dot_agent_dir).expect("create agents dir for opencode rule");
    std::fs::write(
        oc_dot_agent_dir.join("oc-dots.md"),
        "---\nname: oc-dots\ndescription: Dot server test\n---\nPrompt.\n",
    )
    .expect("write oc-dots agent");
    let oc_dot_key = format!("project:{}::.claude/agents/oc-dots.md", repo.display());
    let mut oc_lib = hyprlayer_core::settings::AgentLibrarySettings::default();
    oc_lib.overlays.insert(
        oc_dot_key.clone(),
        AgentOverlay {
            rules: vec![
                AgentRule {
                    id: "d1".into(),
                    action: AgentRuleAction::Deny,
                    pattern: "mcp__my.docs__read".into(),
                },
                AgentRule {
                    id: "d2".into(),
                    action: AgentRuleAction::Deny,
                    pattern: "mcp__my.server".into(),
                },
            ],
            ..Default::default()
        },
    );
    let oc_dot_perms = resolve_chat_agent(&ChatAgentResolveInput {
        agent_key: &oc_dot_key,
        worktree: &worktree,
        project_root: &repo,
        home: &sandbox.home,
        skill_home: &hyprlayer_core::skills::SkillHome::under(&sandbox.home),
        store_root: None,
        library: &oc_lib,
        prompt_vars: &hyprlayer_core::pipeline::PromptVars::default(),
        allow_network: false,
    })
    .map(|snap| {
        hyprlayer_core::opencode::permissions::agent_permissions(
            &snap.limit_config(),
            Some(PermissionMode::Default),
            &[],
        )
    })
    .unwrap_or_default();
    let _ = std::fs::remove_dir_all(&oc_dot_agent_dir);
    let oc_dot_sanitized = oc_dot_perms
        .iter()
        .any(|r| r["action"] == "my_docs_read" && r["effect"] == "deny")
        && oc_dot_perms
            .iter()
            .any(|r| r["action"] == "my_server_*" && r["effect"] == "deny");
    let oc_exact_ok = oc_allowed_actions.len() == expected_tools.len() - 2
        && oc_allowed_actions.contains("hyprlayer_whoami")
        && oc_allowed_actions.contains("hyprlayer_queue_list")
        && !oc_allowed_actions.contains("hyprlayer_queue_add")
        && !oc_allowed_actions.contains("hyprlayer_create_workstream")
        && !oc_allowed_actions.iter().any(|a| a.contains('*'))
        && !oc_allowed_actions.contains("hyprlayer-x_ping")
        && !oc_allowed_actions.contains("hyprlayer__x_ping")
        && oc_server_denied.is_empty()
        && oc_server_ask.is_empty()
        && oc_catchall_deny.is_empty()
        && oc_catchall_deny_one_allow.len() == 1
        && oc_catchall_deny_one_allow[0]["action"] == "hyprlayer_whoami"
        && oc_catchall_ask.len() == expected_tools.len()
        && oc_dot_sanitized;
    let oc_readonly_ok = oc_def_cmd.iter().any(|a| a == "--read-only")
        && !oc_byp_cmd.iter().any(|a| a == "--read-only");
    j.guard(
        "OpenCode PTY emits exact hyprlayer allow rules honoring user deny/ask and keeps --read-only outside bypass; OpenCode composer still asks",
        oc_exact_ok && oc_readonly_ok && oc_composer_ask.asks == vec!["hyprlayer_queue_add"],
        json!({
            "ptyAllowedCount": oc_allowed_actions.len(),
            "ptyExactOk": oc_exact_ok,
            "defaultReadOnly": oc_def_cmd.iter().any(|a| a == "--read-only"),
            "bypassReadOnly": oc_byp_cmd.iter().any(|a| a == "--read-only"),
            "composerAsks": oc_composer_ask.asks,
        }),
    );

    let stopped = server.shutdown(&c).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );
    j.finish();
}

struct TurnOutcome {
    asks: Vec<String>,
    ok_results: Vec<String>,
    err_results: Vec<String>,
}

async fn start_claude(
    c: &RpcClient,
    ws: &str,
    mode: PermissionMode,
    prompt: &str,
) -> (String, EventStream<SessionEvent>) {
    let (session, _, _, events) = c
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            prompt.to_string(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                permission_mode: Some(mode),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session_stream");
    c.launch_and_converse(session.id.clone())
        .await
        .expect("launch_and_converse");
    (session.id, events)
}

async fn launch_pty_with(
    c: &RpcClient,
    ws: &str,
    engine_id: &str,
    session: PtyLaunchSession,
) -> (String, TerminalStream) {
    let (launched, _stream_id, events) = c
        .pty_launch_stream(ws.to_string(), engine_id.to_string(), session, 80, 24)
        .await
        .expect("pty_launch_stream");
    (launched.terminal_id, events)
}

async fn start_lead(c: &RpcClient, project_path: &str, prompt: &str) -> String {
    let sid = c
        .message_lead(project_path.to_string(), prompt.to_string())
        .await
        .expect("message_lead");
    wait_session_done(c, &sid).await;
    sid
}

async fn send_turn(c: &RpcClient, sid: &str, prompt: &str) {
    c.send_user_message(
        sid.to_string(),
        prompt.to_string(),
        vec![],
        None,
        None,
        None,
    )
    .await
    .expect("send_user_message");
}

async fn collect_turn(
    c: &RpcClient,
    sid: &str,
    events: &mut EventStream<SessionEvent>,
) -> TurnOutcome {
    collect_ask_and_answer(c, sid, events, false).await
}

async fn collect_ask_and_answer(
    c: &RpcClient,
    sid: &str,
    events: &mut EventStream<SessionEvent>,
    allow: bool,
) -> TurnOutcome {
    let mut out = TurnOutcome {
        asks: Vec::new(),
        ok_results: Vec::new(),
        err_results: Vec::new(),
    };
    let done = tokio::time::timeout(IO, async {
        while let Some(ev) = events.recv().await {
            match ev {
                SessionEvent::PermissionAsk {
                    request_id,
                    tool_name,
                    ..
                } => {
                    out.asks.push(tool_name);
                    c.respond_permission(sid.to_string(), request_id, allow, None)
                        .await
                        .expect("respond_permission");
                }
                SessionEvent::ToolResult {
                    content, is_error, ..
                } => {
                    if is_error {
                        out.err_results.push(content);
                    } else {
                        out.ok_results.push(content);
                    }
                }
                SessionEvent::TurnDone { .. } => return true,
                _ => {}
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(done, "ask turn did not finish within {IO:?}");
    out
}

async fn collect_post_result(
    c: &RpcClient,
    sid: &str,
    events: &mut EventStream<SessionEvent>,
) -> (Vec<String>, Vec<String>) {
    let mut asks = Vec::new();
    let mut ok_results = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = events.recv().await {
            match ev {
                SessionEvent::PermissionAsk {
                    request_id,
                    tool_name,
                    ..
                } => {
                    asks.push(tool_name);
                    c.respond_permission(sid.to_string(), request_id, false, None)
                        .await
                        .expect("respond_permission");
                }
                SessionEvent::ToolResult {
                    content, is_error, ..
                } => {
                    if !is_error {
                        ok_results.push(content);
                    }
                    return;
                }
                _ => {}
            }
        }
    })
    .await;
    (asks, ok_results)
}

async fn wait_permission_mode(events: &mut EventStream<SessionEvent>, want: PermissionMode) {
    let ok = tokio::time::timeout(IO, async {
        while let Some(ev) = events.recv().await {
            if matches!(ev, SessionEvent::PermissionModeChanged { mode } if mode == want) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(ok, "did not observe PermissionModeChanged({want:?})");
}

async fn wait_session_ended(c: &RpcClient, ws: &str, sid: &str) {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let ended = c
            .list_sessions(ws.to_string())
            .await
            .expect("list_sessions")
            .into_iter()
            .find(|s| s.id == sid)
            .is_some_and(|s| {
                matches!(
                    s.state.as_str(),
                    "killed" | "completed" | "interrupted" | "crashed"
                )
            });
        if ended {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("session {sid} did not end");
}

async fn wait_session_done(c: &RpcClient, sid: &str) {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let done = c
            .get_session_log(sid.to_string())
            .await
            .expect("get_session_log")
            .iter()
            .any(|e| matches!(e.event, SessionEvent::TurnDone { .. }));
        if done {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("session {sid} did not finish its turn");
}

async fn read_stub_argv(sandbox: &Sandbox, sid: &str) -> Vec<String> {
    let path = sandbox.root.join("mcp-approve-logs").join(sid).join("argv");
    assert!(
        eventually(IO, || path.is_file()).await,
        "stub argv not written at {}",
        path.display()
    );
    std::fs::read_to_string(&path)
        .expect("read argv")
        .lines()
        .map(str::to_string)
        .collect()
}

async fn read_stub_env(sandbox: &Sandbox, sid: &str) -> Vec<(String, String)> {
    let path = sandbox
        .root
        .join("mcp-approve-logs")
        .join(sid)
        .join("agent-env");
    assert!(
        eventually(IO, || path.is_file()
            && !env_var(&parse_env_file(&path), "HYPRLAYER_AGENT_TOKEN")
                .is_empty())
        .await,
        "stub agent-env not written at {}",
        path.display()
    );
    parse_env_file(&path)
}

fn parse_env_file(path: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (k, v) = line.split_once('=')?;
            Some((k.to_string(), v.to_string()))
        })
        .collect()
}

fn flag_values(argv: &[String], flag: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == flag {
            i += 1;
            while i < argv.len() && !argv[i].starts_with("--") {
                values.extend(argv[i].split_whitespace().map(str::to_string));
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    values
}

fn allowed_hyprlayer_tools(argv: &[String]) -> BTreeSet<String> {
    flag_values(argv, "--allowedTools")
        .into_iter()
        .filter_map(|t| t.strip_prefix("mcp__hyprlayer__").map(str::to_string))
        .collect()
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().to_string()
}

async fn run_hook_briefly(env: &[(String, String)], stdin: &[u8]) -> bool {
    let mut cmd = Command::new(server_binary());
    cmd.args(["hook", "claude", "PermissionRequest"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn hook");
    if let Some(mut input) = child.stdin.take() {
        let _ = input.write_all(stdin).await;
    }
    let mut stdout = child.stdout.take();
    match tokio::time::timeout(Duration::from_millis(800), child.wait()).await {
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            true
        }
        Ok(Ok(_)) => {
            let mut buf = Vec::new();
            if let Some(mut out) = stdout.take() {
                let _ = out.read_to_end(&mut buf).await;
            }
            !String::from_utf8_lossy(&buf).contains("\"behavior\":\"allow\"")
        }
        Ok(Err(_)) => false,
    }
}
