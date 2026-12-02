# Permission prompts and agent questions

When the agent wants a tool its permission mode doesn't allow, the transcript shows a `Permission required` card naming the tool and its file or command. The card offers `Allow once`, `Allow for this agent` and `Deny`. While it waits, the activity line reads `Waiting for approval`. A denied call collapses to `<tool> · denied`, and an allowed one disappears. When the agent asks the user a question, a card above the composer reads `The agent is asking`. It lists the options, with `Other…` for a typed answer, plus `Back`/`Next` for multi-question asks, `Submit answer(s)` and `Skip`. The composer is disabled until the question is answered.

## Sub-features

- `perm-card` renders the card for a pending tool call.
- `perm-allow-once` runs the call once.
- `perm-allow-session` allows the call and every later call to the same tool in this session, including parallel ones already waiting.
- `perm-deny` declines the call.
- `ask-single` picks an option and submits.
- `ask-other` types a custom answer.
- `ask-skip` dismisses the question with no answer.
- `ask-blocks-composer` disables the composer textarea while a question is pending.

## How to get to it (user POV)

- Run a Claude session in `Ask each time` mode and ask for something that writes a file. The card appears in the transcript.
- Ask the agent to ask you something. The question card sits above the composer.

## Driving it with the MCP bridge

Preconditions:

- **Isolated** instance with the `Verify map seed` workstream ([workstream-create.md](./workstream-create.md)), on a fresh `Agent` tab in mode `General`.
- **Free.** The stub claude asks on cue, whatever the prompt or permission mode (README, The container). Its `ask` control sends a Bash `echo hi` permission request and, while it waits, streams a parallel `Edit` call and a subagent's text. `ask-question` sends one AskUserQuestion, `Ship it?`, with options `Yes` and `No`. `ask` wins when both are on. <!-- src: crates/hyprlayer-e2e/src/bin/goal_claude.rs:326 --> Turn tab titles and recaps off (session-send.md seed).
- Real Claude asks (a `Write` in `Ask each time` mode) run only on shared. No OpenCode path: the OpenCode runtime forwards `permission.asked` and `question.asked`, but nothing in this repo makes OpenCode ask, and OpenCode has no permission-mode menu. <!-- src: crates/hyprlayer-core/src/opencode/runtime.rs:1472 --> <!-- src: crates/hyprlayer-core/src/opencode/runtime.rs:1489 --> <!-- src: src/features/session/SessionChat.tsx:1334 -->

- **Card.** Turn on `ask` (`$C sh <BOX> 'mkdir -p <G> && touch <G>/ask'`) and send `perm check`. The transcript shows `Permission required` with `Bash` and `echo hi`, and `div[role="status"]` reads `Waiting for approval · Bash`. <!-- src: src/features/session/TranscriptView.tsx:577 --> <!-- src: src/features/session/activityStatus.ts:153 -->
- **Allow once.** Click `Allow once` (`strategy: "text"`). The card disappears, the Bash row gets the result `hi`, and the turn ends `counter is 1`. <!-- src: src/features/session/TranscriptView.tsx:591 -->
- **Deny.** Send again and click `Deny`. The card collapses to `Bash · denied`. The stub returns `hi` after any answer, so the row is no proof of the call: read the answer in `<G>/<session id>/stdin.log`, whose `control_response` carries `"behavior":"deny"`. <!-- src: src/features/session/TranscriptView.tsx:597 --> <!-- src: src/features/session/TranscriptView.tsx:568 --> <!-- src: crates/hyprlayer-core/src/claude/protocol.rs:474 -->
- **Allow for this agent.** Send again and click `Allow for this agent`. Send once more: that turn's Bash request gets no card. The stub asks once per turn, so the parallel half of `perm-allow-session` needs shared (or `crates/hyprlayer-e2e/tests/parallel_permission_asks.rs`). <!-- src: src/features/session/TranscriptView.tsx:594 --> <!-- src: src/features/session/sessionStore.ts:1912 --> Remove `<G>/ask`.
- **Permission read-back.** In `get_session_log` (`{ sessionId }`), each card is a `permissionAsk` entry whose `event.requestId` (`perm-<turn>`) the answer used. The call that `Allow for this agent` approved without a card still logs its own `permissionAsk`, so the four turns above leave four. <!-- src: src/lib/bindings.ts:2017 -->
- **Question.** Turn on `ask-question` and send. A card reads `The agent is asking`, with `Yes`, `No` and `Other…`. `[data-pane-content] textarea` is `disabled`, and the activity line reads `Waiting for your answer`. <!-- src: src/features/session/QuestionPrompt.tsx:103 --> <!-- src: src/features/session/SessionChat.tsx:1580 --> <!-- src: src/features/session/activityStatus.ts:146 -->
- **Pick and submit.** Click `No` (`strategy: "text"`); its button gets `aria-pressed="true"`. Click `Submit answer`. The card goes away and the turn ends `counter is <n>`; the stub doesn't echo the answer. The log has a `questionAsk`, and `stdin.log` holds `No` in the `control_response`. <!-- src: src/features/session/QuestionPrompt.tsx:129 --> <!-- src: src/features/session/QuestionPrompt.tsx:216 -->
- **Other.** Send again, click `Other…`, type `Green` into `input[aria-label="Custom answer"]` (placeholder `Type your answer…`), then click `Submit answer`. `stdin.log` holds `Green`. <!-- src: src/features/session/QuestionPrompt.tsx:180 --> <!-- src: src/features/session/QuestionPrompt.tsx:190 -->
- **Skip.** Send again and click `Skip`. The card closes with an empty answer, and the composer is enabled again. Remove `<G>/ask-question`. <!-- src: src/features/session/QuestionPrompt.tsx:219 -->
- **Proof.** Screenshot each card before and after the click. Save the log's `permissionAsk`/`questionAsk` events and `$C sh <BOX> 'cat <G>/<session id>/stdin.log'`.

## Gotchas

- `Submit answer` stays disabled until an option is chosen or `Other…` has text. It reads `Next` until the last question of a multi-question ask. <!-- src: src/features/session/QuestionPrompt.tsx:216 -->
- Enter in the `Custom answer` input advances. Clicking `Submit answer` is safer under the bridge. <!-- src: src/features/session/QuestionPrompt.tsx:184 -->
- `Allow for this agent` only lasts for this session. A relaunch (a model or mode switch) clears it, so the next call asks again. <!-- src: src/features/session/sessionStore.ts:1397 -->
- `Stop` during a pending card declines it (or answers a pending question with nothing) before interrupting. <!-- src: src/features/session/sessionStore.ts:1949 -->
- On a real claude (shared), `Stage default`, `Accept edits`, `Auto`, `Don't ask` or `Bypass permissions` may not ask for `Write`: `Don't ask` refuses it without a card. Check the pill reads `Permission mode: Ask each time` before sending. The stub ignores the mode. <!-- src: src/lib/domain/permissions.ts:14 -->
- After an `ask` turn the activity line reads `Waiting for 1 background agent to finish`: the stub's subagent stream has no end. The next send still works.
- A card whose request the harness no longer holds renders `· expired` with no buttons. <!-- src: src/features/session/TranscriptView.tsx:558 -->
