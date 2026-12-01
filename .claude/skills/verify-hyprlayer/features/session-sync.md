# Sync notices across clients

Two desktops attached to one server can both show the same session. Turns another client sends aren't applied live: the composer shows a strip, `N new turns from <device>`, with `Load` and a dismiss `×`. If the user has a draft when they arrive, a warning card replaces the strip: `This session moved on from another client`, with `Pull N turns` and `Send anyway`, and the send button waits. Pulling inserts the turns under a `New from <device>` divider and flashes `Synced with <device>`. The draft stays.

## Sub-features

- `sync-behind` shows the `N new turns from <device>` strip, with `Load` and `Dismiss`. <!-- src: src/features/session/SyncComposerNotice.tsx:120 --> <!-- src: src/features/session/SyncComposerNotice.tsx:130 -->
- `sync-load` pulls the held turns in, under a `New from <device>` divider, then shows `Synced with <device>`. <!-- src: src/features/session/SyncComposerNotice.tsx:160 -->
- `sync-guard` shows the warning card when a draft exists, and holds Send. <!-- src: src/features/session/SyncComposerNotice.tsx:168 --> <!-- src: src/features/session/SyncComposerNotice.tsx:59 --> <!-- src: src/features/session/SyncComposerNotice.tsx:187 -->
- `sync-route` holds another client's turns; agent-authored turns apply live. <!-- src: src/features/session/transcriptSync.ts:262 --> <!-- src: src/features/session/transcriptSync.ts:267 -->

## How to get to it (user POV)

- Open the same session on two desktops connected to one server (a remote host, or a second app sharing a local profile).
- On the second desktop, open the session from the status bar's `Agent sessions` popover and send a message. The first desktop's composer shows the notice. <!-- src: src/features/session/AgentSessionsButton.tsx:39 -->

## Driving it with the MCP bridge

Preconditions:

- **App A:** a doctor-passed `verify.sh launch isolated` instance with a folder workstream. Start a stub session there from the composer (`bump`); the stub answers `counter is 1`. `BOX` in A's `run.env` is its container.
- **App B:** a second debug app on A's container, never a second server: `verify.sh launch container <A's BOX>`. Read B's `VITE_PORT` and `BRIDGE_PORT` from its `run.env`.
  - Ready is `connected to` in B's `dev.log`, and `announced this client as <device>; transcript sync on`.
  - B's doctor checks that B reached the container and spawned no server of its own. Clean up B with `verify.sh cleanup` on B's run dir first: it leaves A's container running. A's cleanup stops it.
  - Drive each app with `appIdentifier` set to its port.
- **Cost:** none. Every turn is the stub's.

- **Open in B.** Click the workstream, then `button[aria-label="Agent sessions"]`, then the session row's title in the popover. A new tab named after the first prompt opens on A's transcript.
- **Behind.** With A's composer empty, send `bump` from B. Within ~5s A's composer reads `2 new turns from <device> · just now` with `Load`, and A's transcript doesn't show B's turn yet.
- **Load.** In A, click `Load` (`//*[@data-pane-content]//button[normalize-space()="Load"]`). B's turn appears under `New from <device>`, and the notice reads `Synced with <device>`. The divider is styled uppercase, so `innerText` reads `NEW FROM`; match it with `textContent` or `//*[@data-pane-content]//span[starts-with(normalize-space(),"New from ")]`.
- **Guard.** Type a draft into A's composer without sending, then send `bump` from B. A shows the warning card: `This session moved on from another client`, `<device> added 2 turns while you were drafting.`, `Pull 2 turns`, `Send anyway`. `button[aria-label="Send"]` is `disabled`.
- **Pull.** Click `Pull 2 turns`. B's turn is in A's transcript, the draft is unchanged, and Send is enabled again.
- **Read back.** `get_session_log` (`{ sessionId }`) lists each `userMessage` once, in order.
- **Turn time.** After `Load`, A's activity line times the pulled turn by its rows, from its `userMessage` to its `turnDone` (`createdAt`), not by when A pulled it: a turn of a few seconds reads a few seconds. <!-- src: src/features/session/sessionStore.ts:416 --> <!-- src: src/features/session/transcriptSync.ts:373 -->
- **B's controls.** B's status bar shows the session's own model, effort and permission mode (for example `Accept edits` for a session started so in A), not B's defaults. `list_sessions` carries the mode as `requestedPermissionMode`; null is Auto. <!-- src: src/features/session/SessionChat.tsx:414 --> <!-- src: src/features/session/SessionChat.tsx:443 -->
- **Teardown.** `driver_session stop` for B's port, then `verify.sh cleanup <B run-dir>`. It removes only B's profile dir, and A keeps running. Doctor A afterwards.
- **Proof.** Screenshot A's strip, the guard card and the synced transcript. Save the log.

## Gotchas

- The device label is the machine name, so both apps on one Mac read the same `<device>`.
- B's controls follow the session only while B's tab has no pick of its own. A pick in B wins, as it does in A.
- An ended view that missed a revision catches up on the watch poll (#418); this recipe doesn't drive it. An idle poll runs once a minute, so allow up to 60s. EventsMissed, a reconnect and window focus watch at once.
