//! The stream-json claude stubs that several scenarios share.

/// A claude that only reads as installed: `--version` answers, anything else fails with no output,
/// so no agent ever runs. A server whose required claude is missing stops once its last announced
/// client leaves, so a scenario that quits its shell and opens another against the same server
/// stages this to keep the server up across the gap.
pub const PRESENT: &str =
    "#!/bin/sh\n[ \"$1\" = --version ] && { echo '2.1.322 (Claude Code)'; exit 0; }\nexit 1\n";

/// Replies to each user turn with a numbered marker, and asks for permission
/// once the turn text carries `ASK_PERMISSION`. Every line it is handed is
/// appended to `<sandbox>/harness.log` — reached from `$0` because the server's
/// environment is the profile's, with nothing this scenario can add to it — so
/// a scenario can assert what the provider actually received rather than what
/// the client believes it sent. Like claude, it inits on reading its first turn, so the
/// init never races the app's echo of that turn.
pub const SESSION_LIFECYCLE: &str = r#"#!/bin/sh
sid=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id) sid="$2"; shift 2 ;;
    *) shift ;;
  esac
done
log="$(dirname "$0")/../harness.log"
turn=0
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  case "$line" in
    *control_response*|*'"subtype":"initialize"'*) continue ;;
  esac
  turn=$((turn + 1))
  [ "$turn" = 1 ] && printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[]}\n' "$sid"
  case "$line" in
    *ASK_QUESTION*)
      printf '{"type":"control_request","request_id":"q-%s","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Ship it?","header":"Ship","multiSelect":false,"options":[{"label":"Yes","description":"ship now"},{"label":"No","description":"hold"}]}]}}}\n' "$turn"
      IFS= read -r response || break
      printf '%s\n' "$response" >> "$log"
      ;;
    *ASK_PERMISSION*)
      printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"echo hi"}}}\n' "$turn"
      IFS= read -r response || break
      printf '%s\n' "$response" >> "$log"
      ;;
  esac
  printf '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"E2E_PARTIAL_%s"}},"session_id":"%s","parent_tool_use_id":null}\n' "$turn" "$sid"
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"E2E_REPLY_%s"}]},"session_id":"%s"}\n' "$turn" "$sid"
  printf '{"type":"result","subtype":"success","is_error":false,"result":"E2E_REPLY_%s","session_id":"%s","num_turns":%s,"total_cost_usd":0.01,"usage":{"input_tokens":11,"output_tokens":4,"cache_read_input_tokens":0,"cache_creation_input_tokens":7},"modelUsage":{"claude-e2e":{"contextWindow":200000}}}\n' "$turn" "$sid" "$turn"
done
"#;

/// On a `PARALLEL_ASKS` turn, calls one tool twice, asks for both, and returns
/// each call's result only once its own ask is answered. On an `ELICIT` turn, an MCP
/// tool asks the user for input and returns whatever action the reply carried.
pub const PARALLEL_ASKS: &str = r#"#!/bin/sh
sid=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id) sid="$2"; shift 2 ;;
    *) shift ;;
  esac
done
turn=0
while IFS= read -r line; do
  case "$line" in
    *control_response*) continue ;;
  esac
  turn=$((turn + 1))
  [ "$turn" = 1 ] && printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[],"mcp_servers":[{"name":"claude.ai Atlassian Rovo","status":"connected","source":"claudeai"}]}\n' "$sid"
  case "$line" in
    *PARALLEL_ASKS*)
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_a","name":"mcp__claude_ai_Atlassian_Rovo__getJiraIssue","input":{"key":"A"}},{"type":"tool_use","id":"toolu_b","name":"mcp__claude_ai_Atlassian_Rovo__getJiraIssue","input":{"key":"B"}}]},"session_id":"%s"}\n' "$sid"
      for t in a b; do
        printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"mcp__claude_ai_Atlassian_Rovo__getJiraIssue","input":{"key":"%s"},"tool_use_id":"toolu_%s"}}\n' "$t" "$t" "$t"
      done
      for _ in 1 2; do
        IFS= read -r response || exit 0
        case "$response" in
          *'"req-a"'*) t=a ;;
          *) t=b ;;
        esac
        printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_%s","content":"issue %s","is_error":false}]},"session_id":"%s"}\n' "$t" "$t" "$sid"
      done
      ;;
    *LONG_ASK*)
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_l","name":"WebSearch","input":{"query":"First line\\n\\nsecond line"}}]},"session_id":"%s"}\n' "$sid"
      printf '{"type":"control_request","request_id":"req-l","request":{"subtype":"can_use_tool","tool_name":"WebSearch","input":{"query":"First line\\n\\nsecond line"},"tool_use_id":"toolu_l"}}\n'
      IFS= read -r response || exit 0
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_l","content":"issue l","is_error":false}]},"session_id":"%s"}\n' "$sid"
      ;;
    *ELICIT*)
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_e","name":"mcp__probe__confirm","input":{}}]},"session_id":"%s"}\n' "$sid"
      printf '{"type":"control_request","request_id":"req-e","request":{"subtype":"elicitation","mcp_server_name":"probe","message":"Deploy to production?","mode":"form","requested_schema":{"type":"object","properties":{"ok":{"type":"boolean"}}}}}\n'
      IFS= read -r response || exit 0
      case "$response" in
        *'"req-e"'*'"decline"'*) action=decline ;;
        *) action=none ;;
      esac
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_e","content":"elicitation %s","is_error":false}]},"session_id":"%s"}\n' "$action" "$sid"
      ;;
  esac
  printf '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"%s","num_turns":%s,"total_cost_usd":0,"usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}\n' "$sid" "$turn"
done
"#;

/// Logs each session spawn's `--permission-mode` to `<sandbox>/spawns.log`
/// (the binary probe passes none, so it is not logged). An
/// `EXIT_PLAN` turn asks to run ExitPlanMode and, once allowed, sends the
/// `status` line claude 2.1.281 sends at that moment, verbatim. An in-place
/// `set_permission_mode` is answered with a `status` line naming the new mode.
/// A `PRESENT_PLAN` turn runs ExitPlanMode outright with a two-phase inline
/// plan, then a reply long enough to scroll its card out of view.
pub const PLAN_MODE: &str = r##"#!/bin/sh
sid=""
mode=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id) sid="$2"; shift 2 ;;
    --resume) sid="$2"; shift 2 ;;
    --permission-mode) mode="$2"; shift 2 ;;
    *) shift ;;
  esac
done
[ -n "$mode" ] && printf 'spawn %s\n' "$mode" >> "$(dirname "$0")/../spawns.log"
turn=0
while IFS= read -r line; do
  case "$line" in
    *control_response*) continue ;;
    *set_permission_mode*)
      to=$(printf '%s' "$line" | sed -n 's/.*"mode":"\([A-Za-z]*\)".*/\1/p')
      printf '{"type":"system","subtype":"status","status":null,"permissionMode":"%s","session_id":"%s"}\n' "$to" "$sid"
      mode=$to
      continue ;;
  esac
  turn=$((turn + 1))
  [ "$turn" = 1 ] && printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","permissionMode":"%s","tools":[]}\n' "$sid" "$mode"
  case "$line" in
    *PRESENT_PLAN*)
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_phases","name":"ExitPlanMode","input":{"plan":"# Hello plan\\n\\n## Phase 1: Write it\\n\\n- [ ] Create hello.txt\\n\\n## Phase 2: Check it\\n\\n- [ ] Read hello.txt back\\n"}}]},"session_id":"%s"}\n' "$sid"
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_phases","content":"presented"}]},"session_id":"%s"}\n' "$sid"
      tail=""
      i=0
      while [ $i -lt 60 ]; do
        tail="$tail\\n\\nPLAN_TAIL_$i"
        i=$((i + 1))
      done
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"After the plan%s"}]},"session_id":"%s"}\n' "$tail" "$sid"
      ;;
    *EXIT_PLAN*)
      printf '{"type":"control_request","request_id":"plan-%s","request":{"subtype":"can_use_tool","tool_name":"ExitPlanMode","input":{"plan":"Create hello.txt"},"tool_use_id":"toolu_plan","requires_user_interaction":true}}\n' "$turn"
      IFS= read -r response || break
      case "$response" in
        *'"allow"'*)
          printf '{"type":"system","subtype":"status","status":null,"permissionMode":"default","uuid":"39419917-7c47-4a09-bb3b-077ccac12720","session_id":"%s"}\n' "$sid"
          ;;
      esac
      ;;
  esac
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"E2E_REPLY_%s"}]},"session_id":"%s"}\n' "$turn" "$sid"
  printf '{"type":"result","subtype":"success","is_error":false,"result":"E2E_REPLY_%s","session_id":"%s","num_turns":%s,"total_cost_usd":0.01,"usage":{"input_tokens":11,"output_tokens":4,"cache_read_input_tokens":0,"cache_creation_input_tokens":7}}\n' "$turn" "$sid" "$turn"
done
"##;

/// Speaks claude's queue protocol (`uuid` in, `command_lifecycle` out) and appends every line it
/// reads to `<sandbox>/harness.log`. A turn whose text carries `E2E_STEER` or `E2E_WITHDRAW` starts
/// a tool and reads the next line while it "runs", the way claude queues input that arrives
/// mid-turn. `E2E_STOP` ends on that line as 2.1.330 ends a turn stopped mid-tool.
// WHY: 2.1.358 asks a registered prompt hook before every turn and waits for the answer. A background
// command that ends starts a turn, which goes on with stopped work unless the answer forbids it.
pub const MID_TURN: &str = r#"#!/bin/sh
sid=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id|--resume) sid="$2"; shift 2 ;;
    *) shift ;;
  esac
done
root="$(dirname "$0")/.."
log="$root/harness.log"
if [ -n "$sid" ] && [ -e "$root/boot-slow" ]; then sleep 1; fi
if [ -n "$sid" ] && [ -e "$root/boot-dies" ]; then sleep 2; exit 1; fi
moved=""
move_aside() { moved="$1"; printf '{"type":"system","subtype":"task_updated","task_id":"task-%s","patch":{"is_backgrounded":true},"session_id":"%s"}\n' "$1" "$sid"; }
moved_ends() { printf '{"type":"system","subtype":"task_notification","task_id":"task-%s","tool_use_id":"%s","status":"completed","summary":"slept","session_id":"%s"}\n' "$moved" "$moved" "$sid"; moved=""; }
field() { printf '%s' "$1" | sed -n "s/.*\"$2\":\"\([^\"]*\)\".*/\1/p"; }
lifecycle() { printf '{"type":"command_lifecycle","command_uuid":"%s","state":"%s","uuid":"lc-%s","session_id":"%s"}\n' "$1" "$2" "$2" "$sid"; }
init() { printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[]}\n' "$sid"; }
reply() { printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"%s"}]},"session_id":"%s"}\n' "$1" "$sid"; }
result() { printf '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"%s","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}\n' "$sid"; }
tool_use() { printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"%s","name":"Bash","input":{"command":"sleep 8"}}]},"session_id":"%s"}\n' "$1" "$sid"; }
tool_result() { printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"%s","content":"slept","is_error":false}]},"session_id":"%s"}\n' "$1" "$sid"; }
rejected() { printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"%s","content":"The user doesn'\''t want to proceed with this tool use.","is_error":true}]},"session_id":"%s"}\n' "$1" "$sid"; }
started() { printf '{"type":"system","subtype":"task_started","task_id":"task-%s","tool_use_id":"%s","description":"sleep 8","task_type":"local_bash","session_id":"%s"}\n' "$1" "$1" "$sid"; }
user_text() { printf '{"type":"user","message":{"role":"user","content":[{"type":"text","text":"%s"}]},"session_id":"%s"}\n' "$1" "$sid"; }
answer() { printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":%s}}\n' "$(field "$1" request_id)" "$2"; }
hooked=""
hook_asked() { hooked=1; answer "$1" '{"commands":[]}'; }
nl='
'
waiting=""
next_line() {
  if [ -n "$waiting" ]; then got="${waiting%%"$nl"*}"; waiting="${waiting#*"$nl"}"; return 0; fi
  IFS= read -r got || return 1
  printf '%s\n' "$got" >> "$log"
}
take() {
  next_line || exit 0
  case "$got" in *'"subtype":"initialize"'*) hook_asked "$got"; take ;; esac
}
ask_hook() {
  reminded=""
  [ -n "$hooked" ] || return 0
  printf '{"type":"control_request","request_id":"hook-%s","request":{"subtype":"hook_callback","callback_id":"stopped","input":{"hook_event_name":"UserPromptSubmit","prompt":"%s"}}}\n' "$2" "$1"
  while :; do
    IFS= read -r got || exit 0
    printf '%s\n' "$got" >> "$log"
    case "$got" in
      *"hook-$2"*) break ;;
      *'"subtype":"initialize"'*) hook_asked "$got" ;;
      *) waiting="$waiting$got$nl" ;;
    esac
  done
  case "$got" in *"hook-$2"*"do not start or go on with the stopped work"*) reminded=1 ;; esac
}
background_ends() {
  printf '{"type":"system","subtype":"task_notification","task_id":"bg-%s","status":"completed","summary":"slept","session_id":"%s"}\n' "$1" "$sid"
  ask_hook "<task-notification>\\n<task-id>bg-$1</task-id>\\n</task-notification>" "bg-$1"
  init
  if [ -n "$reminded" ]; then reply "E2E_OFFERS_$1"; else reply "E2E_GOES_ON_$1"; fi
  result
}
hold_next() { take; next=$(field "$got" uuid); lifecycle "$next" queued; }
aborted() { printf '{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"%s","num_turns":1,"total_cost_usd":0.01,"terminal_reason":"%s","usage":{"input_tokens":1,"output_tokens":1}}\n' "$sid" "$1"; lifecycle "$uuid" cancelled; }
echoed() { printf '{"type":"user","message":{"role":"user","content":"E2E_ECHOED"},"uuid":"%s","isReplay":true,"origin":{"kind":"human"},"session_id":"%s"}\n' "$1" "$sid"; }
own_turn() { lifecycle "$next" started; ask_hook typed "$next"; init; echoed "$next"; reply "$1"; result; lifecycle "$next" completed; }
while next_line; do
  line="$got"
  [ -z "$moved" ] || moved_ends
  case "$line" in *'"subtype":"initialize"'*) hook_asked "$line"; continue ;; esac
  uuid=$(field "$line" uuid)
  lifecycle "$uuid" queued
  lifecycle "$uuid" started
  ask_hook typed "$uuid"
  init
  echoed "$uuid"
  [ -z "$reminded" ] || reply "E2E_REMINDED_THE_PERSON"
  case "$line" in
    *E2E_STEER*)
      tool_use toolu_steer
      IFS= read -r steer || break
      printf '%s\n' "$steer" >> "$log"
      next=$(field "$steer" uuid)
      lifecycle "$next" queued
      tool_result toolu_steer
      echoed "$next"
      lifecycle "$next" started
      reply "E2E_HEARD_STEER"
      result
      lifecycle "$next" completed
      ;;
    *E2E_WITHDRAW*)
      tool_use toolu_hold
      IFS= read -r steer || break
      printf '%s\n' "$steer" >> "$log"
      next=$(field "$steer" uuid)
      lifecycle "$next" queued
      IFS= read -r cancel || break
      printf '%s\n' "$cancel" >> "$log"
      lifecycle "$next" cancelled
      printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"cancelled":true}}}\n' "$(field "$cancel" request_id)"
      tool_result toolu_hold
      reply "E2E_HEARD_NOTHING"
      result
      ;;
    *E2E_STOP*)
      tool_use toolu_stop
      take
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_stop","content":"[Request interrupted by user for tool use]","is_error":true}]},"session_id":"%s"}\n' "$sid"
      printf '{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]},"session_id":"%s"}\n' "$sid"
      printf '{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"%s","num_turns":1,"total_cost_usd":0.01,"terminal_reason":"aborted_tools","usage":{"input_tokens":1,"output_tokens":1}}\n' "$sid"
      ;;
    *E2E_LONG*)
      tool_use toolu_long
      started toolu_long
      hold_next
      sent="$got"
      take
      move_aside toolu_long
      answer "$got" '{"backgrounded":true}'
      tool_result toolu_long
      case "$sent" in
        *E2E_NOW*)
          take
          answer "$got" '{"send_now":"stopped"}'
          user_text "[Request interrupted by user]"
          aborted aborted_streaming
          own_turn "E2E_HEARD_NOW"
          continue
          ;;
      esac
      echoed "$next"
      lifecycle "$next" started
      reply "E2E_HEARD_ENTER"
      result
      lifecycle "$next" completed
      ;;
    *E2E_CUT_AS_IT_MOVES*)
      tool_use toolu_gap
      started toolu_gap
      hold_next
      take
      move_aside toolu_gap
      answer "$got" '{"backgrounded":true}'
      take
      answer "$got" '{"still_queued":[]}'
      rejected toolu_gap
      user_text "[Request interrupted by user for tool use]"
      aborted aborted_tools
      own_turn "E2E_HEARD_AFTER_STOP"
      continue
      ;;
    *E2E_ASKS*)
      tool_use toolu_ask
      printf '{"type":"control_request","request_id":"req-ask","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"sleep 8"},"tool_use_id":"toolu_ask"}}\n'
      hold_next
      take
      printf '{"type":"control_cancel_request","request_id":"req-ask"}\n'
      answer "$got" '{"send_now":"stopped"}'
      rejected toolu_ask
      user_text "[Request interrupted by user for tool use]"
      aborted aborted_tools
      own_turn "E2E_HEARD_NOW"
      continue
      ;;
    *E2E_CROWDED*)
      reply "E2E_WRITING"
      hold_next
      other="$next"
      hold_next
      take
      answer "$got" '{"send_now":"stopped"}'
      user_text "[Request interrupted by user]"
      aborted aborted_streaming
      lifecycle "$other" started
      own_turn "E2E_HEARD_BOTH"
      continue
      ;;
    *E2E_WRITES*)
      reply "E2E_WRITING"
      hold_next
      take
      answer "$got" '{"still_queued":[]}'
      user_text "[Request interrupted by user]"
      aborted aborted_streaming
      own_turn "E2E_HEARD_WAITING"
      continue
      ;;
    *E2E_CUT_SHORT*)
      reply "E2E_WRITING"
      take
      answer "$got" '{"still_queued":[]}'
      user_text "[Request interrupted by user]"
      aborted aborted_streaming
      background_ends 1
      background_ends 2
      continue
      ;;
    *E2E_THEN_ENDS*)
      reply "E2E_REPLY"
      result
      background_ends 3
      ;;
    *E2E_DONE_FIRST*)
      reply "E2E_WRITING"
      take
      result
      answer "$got" '{"still_queued":[]}'
      background_ends 4
      ;;
    *)
      reply "E2E_REPLY"
      result
      ;;
  esac
  lifecycle "$uuid" completed
done
"#;

/// Rejects every turn until `<sandbox>/signed-in` exists, or while `<sandbox>/revoked` does
/// (a login whose key was revoked), with the lines claude 2.1.322 sends for an expired login;
/// `auth status --json` reports the login. A `SUBAGENT` turn fails inside a subagent
/// instead. Each spawn is logged to `<sandbox>/spawns.log` as `new|resume <id>`.
pub const AUTH_REQUIRED: &str = r#"#!/bin/sh
root="$(dirname "$0")/.."
if [ "$1" = auth ]; then
  if [ -e "$root/signed-in" ]; then echo '{"loggedIn":true}'; else echo '{"loggedIn":false}'; fi
  exit 0
fi
sid=""
how="new"
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id) sid="$2"; shift 2 ;;
    --resume) sid="$2"; how="resume"; shift 2 ;;
    *) shift ;;
  esac
done
[ -n "$sid" ] && printf '%s %s\n' "$how" "$sid" >> "$root/spawns.log"
turn=0
while IFS= read -r line; do
  case "$line" in
    *control_response*) continue ;;
  esac
  turn=$((turn + 1))
  printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[]}\n' "$sid"
  case "$line" in
    *SUBAGENT*)
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Please run /login"}]},"parent_tool_use_id":"toolu_sub","error":"authentication_failed","session_id":"%s"}\n' "$sid"
      ;;
    *)
      if [ ! -e "$root/signed-in" ] || [ -e "$root/revoked" ]; then
        printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Invalid API key \302\267 Please run /login"}]},"parent_tool_use_id":null,"error":"authentication_failed","session_id":"%s"}\n' "$sid"
        printf '{"type":"result","subtype":"success","is_error":true,"result":"Invalid API key \302\267 Please run /login","session_id":"%s","num_turns":1,"total_cost_usd":0}\n' "$sid"
        continue
      fi
      ;;
  esac
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"E2E_REPLY_%s"}]},"session_id":"%s"}\n' "$turn" "$sid"
  printf '{"type":"result","subtype":"success","is_error":false,"result":"E2E_REPLY_%s","session_id":"%s","num_turns":%s,"total_cost_usd":0.01,"usage":{"input_tokens":11,"output_tokens":4,"cache_read_input_tokens":0,"cache_creation_input_tokens":7}}\n' "$turn" "$sid" "$turn"
done
"#;
