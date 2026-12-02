# Send a message in an agent session

A user types a prompt into an Agent tab's composer and clicks the send arrow. The app starts a session on the tab's harness and model. The transcript shows the prompt, the streamed reply and one row per tool call, and the activity line above the composer says what the agent is doing. Once the session is running, the same button sends follow-ups, or queues them while a turn is open. `Stop` interrupts the turn and kills the harness if it hasn't stopped within 3s. An ended session offers `Resume` and `New session`, and `Clear context` ends the session and empties the tab.

## Sub-features

- `send-start` starts a session from an unstarted tab.
- `send-followup` sends a second message to the running session.
- `send-queue` queues a message mid-turn as a dashed `Queued` row, which can be cancelled.
- `send-tool-rows` shows tool rows and folded tool groups, and expands them to show input and result.
- `send-stop` interrupts a running turn.
- `send-ended` shows the `Session ended.` bar with `Resume` and `New session`.
- `send-clear` clears context, ending the session and resetting the tab.

## How to get to it (user POV)

- Open a workstream. Its first tab is `Agent`. <!-- src: src/features/session/workstreamTabs.ts:101 -->
- Type in the composer at the bottom, then click the arrow button or press Enter (Shift+Enter adds a newline). <!-- src: src/features/session/SessionChat.tsx:1247 -->

## Driving it with the MCP bridge

Preconditions:

- **Isolated** instance seeded with `verify-demo`, plus the `Verify map seed` folder workstream from [workstream-create.md](./workstream-create.md).
- **Cost: $0.** The harness is the container's stub claude (README, The container). The container has no `opencode`.
- Turn tab titles and recaps off, or every tab retitles to `Goal E2E` and each turn adds the stub's fixed recap. Raw IPC doesn't refresh `bootstrap`, so reload afterwards. <!-- src: crates/hyprlayer-core/src/settings.rs:152 --> <!-- src: crates/hyprlayer-core/src/settings.rs:191 -->
  ```js
  (async () => { const inv = window.__TAURI__.core.invoke; const s = await inv('get_app_settings');
    s.tabTitles = { enabled: false, model: null }; s.recaps = { enabled: false };
    await inv('set_app_settings', { settings: s }); location.reload(); })()
  ```

- **Open the tab.** Click the `Verify map seed` text in the sidebar. `[role="tab"][aria-selected="true"]` reads `Agent`. <!-- src: src/routes/ProjectPage.tsx:1099 -->
- **Type.** Use `webview_keyboard` `type` on `[data-pane-content] textarea` with `VERIFY-SEND-<nonce>`. `button[aria-label="Start"]` becomes enabled. <!-- src: src/routes/ProjectPage.tsx:1730 --> <!-- src: src/features/session/SessionChat.tsx:1654 -->
- **Start.** Click `button[aria-label="Start"]`. The activity line reads `Connecting to Claude Code…`, then `Writing…` or `Working…`. The prompt shows as a user row. Empty `div[role="status"]` live regions come before the activity line, so read the first one with text: `[...document.querySelectorAll('div[role="status"]')].find(e => e.textContent.trim())`. <!-- src: src/features/session/ActivityBar.tsx:28 --> <!-- src: src/features/session/activityStatus.ts:141 -->
- **Turn end.** Poll until `button[aria-label="Send"]` exists (it reads `Queue message` while the turn is open) and the reply reads `counter is 1`. <!-- src: src/features/session/SessionChat.tsx:1654 -->
- **Read back.** `list_workstreams` (`{ projectPath, includeArchived: false }`) gives the workstream's `item.id`. `list_sessions` (`{ workstreamId }`) returns one row with `harness: "claude"` and `stage: "general"`. `get_session_log` (`{ sessionId }`) has a `userMessage` event containing the nonce and a later `turnDone`. `$C sh <BOX> 'cat verify-demo/counter.txt'` reads `1`. <!-- src: src/lib/bindings.ts:151 --> <!-- src: src/lib/bindings.ts:152 -->
- **Follow-up.** Type a second nonce and click `button[aria-label="Send"]`. The reply reads `counter is 2`, and the log gains a second `userMessage` and a second `turnDone`.
- **Stop.** Turn on the stub's `slow` control (`$C sh <BOX> 'mkdir -p <G> && touch <G>/slow'`) and send. The stub replies `working` and holds the turn open until it reads an interrupt. Click `button[aria-label="Stop"]`. Within ~3s the Stop button is gone, and the log ends the turn with a `turnDone`; the session stays live. Remove `<G>/slow`. <!-- src: src/features/session/SessionChat.tsx:1627 --> <!-- src: src/features/session/sessionStore.ts:1934 --> <!-- src: crates/hyprlayer-e2e/src/bin/goal_claude.rs:279 -->
- **Queue and tool rows.** Turn on `queue` and send. The turn starts a Bash `sleep 600` tool call and never ends on its own. <!-- src: crates/hyprlayer-e2e/src/bin/goal_claude.rs:304 -->
  - Type `VERIFY-QUEUE` and click `button[aria-label="Queue message"]`. A dashed row reads `Queued` with `button[aria-label="Cancel queued message"]`. The app holds the message: the stub's `stdin.log` never gets it. Click it: the row goes away, the composer stays empty, and the message never reaches `get_session_log`. <!-- src: src/features/session/TranscriptView.tsx:225 --> <!-- src: src/features/session/TranscriptView.tsx:231 -->
  - The Bash call renders as `[data-tooluse-id] > [role="button"]` with `aria-expanded="false"`. Clicking it sets `true` and shows the input `<pre>` (`sleep 600`). This call has no result; session-permissions.md's `ask` gives a call with one. If the call sits in a folded group, first click the group row (`N tool calls`, or `read N files`/`searched for …` for an explore run). <!-- src: src/features/session/TranscriptView.tsx:460 --> <!-- src: src/features/session/TranscriptView.tsx:462 --> <!-- src: src/features/session/TranscriptView.tsx:1147 -->
  - Click `Stop`. The queue stub ignores the interrupt, so after ~3s the harness is killed, the log gains `exited`, and the `Session ended.` bar shows. Remove `<G>/queue`.
- **Ended.** On `Session ended.`, click `Resume` (`strategy: "text"`). The composer returns, and `list_active_sessions` lists the session. `New session` instead resets the tab to `Start`. On a failed start, Resume retries the launch instead; see session-failed-start.md. <!-- src: src/features/session/SessionChat.tsx:1454 --> <!-- src: src/features/session/SessionChat.tsx:1458 --> <!-- src: src/features/session/SessionChat.tsx:1487 -->
- **Clear context.** Click `button[aria-label="Clear context"]`. While the session is live, a dialog titled `Clear context?` opens; on an ended session the tab resets with no dialog. <!-- src: src/features/session/SessionChat.tsx:1182 --> Click `Clear` (`strategy: "text"`). The transcript empties and `button[aria-label="Start"]` is back. The `list_sessions` row is no longer live (state `killed` or `completed`). <!-- src: src/features/session/SessionChat.tsx:1607 --> <!-- src: src/features/session/SessionChat.tsx:1188 --> <!-- src: src/features/session/SessionChat.tsx:1190 -->
- **Proof.** Screenshot the typed prompt, the streaming activity line, the finished reply, the queued row, the expanded tool row and the ended bar. Save the `list_sessions` and `get_session_log` JSON.

## Gotchas

- `Stop` first withdraws any queued messages back into the composer, then interrupts the turn. <!-- src: src/features/session/sessionStore.ts:1941 -->
- A server restart during a turn no longer just ends the session: the server relaunches it with `--resume` and posts one `[from hyprlayer]` turn (#476). Don't restart the server mid-recipe, or the log gains turns you didn't send.
- A user turn whose first line is `[from hyprlayer]`, `[from hyprlayer · wake <id>]` or `[from agent "<name>" · <id>]`, or whose last line is the agent header, renders as a compact incoming-message card, not a user bubble. That holds for text you type too, so don't start a recipe's prompt with `[from `. <!-- src: src/features/session/incomingMessage.ts:44 --> <!-- src: src/features/session/TranscriptView.tsx:169 -->

- The composer `<textarea>` has no label, placeholder or testid. Scope it with `[data-pane-content] textarea`, or `[data-pane="p1"] [data-pane-content] textarea` once panes are split. <!-- src: src/features/session/SessionChat.tsx:1561 -->
- Click `Start`/`Send` rather than pressing Enter. Whether bridge keystrokes reach the textarea's `onKeyDown` isn't established. When the `/` or `@` autocomplete is open, Enter picks the suggestion instead of sending. <!-- src: src/features/session/ComposerAutocomplete.tsx:296 -->
- Mid-turn, Enter and the button both queue. ⌘Enter (Ctrl on other platforms) steers the message into the agent's next step instead, and its row reads `Steering`. <!-- src: src/features/session/SessionChat.tsx:1250 -->
- Streamed text is revealed by a `requestAnimationFrame` loop in 33ms steps. If the window is occluded, the visible reply lags the store, so read the text from `get_session_log`, not the DOM. <!-- src: src/features/session/TranscriptView.tsx:254 -->
- `webview_wait_for` text matches stale transcript text. Use a fresh nonce per step.
- The send button is also disabled while a question is pending, while a `/prompt` still needs its argument, and while the sync guard holds sends. <!-- src: src/features/session/SessionChat.tsx:1635 -->
- When a tab first sees an ended session, it resumes it once on its own, spawning a fresh harness. Reopening an ended tab isn't a no-op. A failed start (`spawn_failed`) waits for Resume instead (session-failed-start.md), and sessions ended by archiving the workstream stay idle after a restore. <!-- src: src/features/session/transcript.ts:269 --> <!-- src: src/features/session/SessionChat.tsx:684 -->
- Each stub turn writes `counter.txt` into the workstream folder, so a later `ls -A verify-demo` shows it.
- OpenCode runs only on shared, since the container has no `opencode`. A known bug there (seen once on `beam-free`): after Stop, the log gets `turnDone` (`turnStatus: "interrupted"`) and then the aborted call's `toolResult`. That late result sets `streaming` back to true, so the tab stays `Working…` with Stop showing. A second Stop kills the harness. Report it, don't count it as a pass. <!-- src: src/features/session/transcript.ts:411 -->
- The Stop button renders only while `busy && started`, so it needs a turn that's still open. <!-- src: src/features/session/SessionChat.tsx:1622 -->
