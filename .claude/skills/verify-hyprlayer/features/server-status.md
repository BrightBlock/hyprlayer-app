# Server status

The status bar's bottom-right button tells the user whether the app is connected to its server and which one. Clicking it while connected opens a popover listing the configured servers. While disconnected, it opens the server dialog instead.

## Sub-features

- `status-connected` shows `connected` with a green dot and the title `Server: <name>`.
- `status-menu` opens the Servers popover, with the connected server marked current.

## How to get to it (user POV)

- Look at the status bar's right end.
- Click the server button there.

## Driving it with the MCP bridge

Preconditions:

- Any launched instance whose doctor passed (no seed needed).

- **Read the label.** Run `webview_find_element` with selector `[aria-label="Status bar"] button[aria-haspopup="dialog"]:not([aria-label="Agent sessions"])`. With a workstream open, `Agent sessions` also has `aria-haspopup="dialog"` and comes first. Its text contains `connected`. Its `aria-label` names the server: `Server: hl-verify-<suffix>` on macOS, where the container is the active host and its label is `NAME` from `<BOX>/run.env`; `Server: <generated name>` on Linux, where `localProfile` names the server; `Server: this machine` only for the app's own local server. During an update the label becomes `Updating the server on <name>` or `Server update available on <name>`, so don't match on the `Server: ` prefix. <!-- src: src/features/statusbar/statusBarState.ts:72 --> <!-- src: src/features/statusbar/statusBarState.ts:83 --> <!-- src: crates/hyprlayer-client/src/hosts.rs:49 -->
- **Open the menu.** Run `webview_interact` `click` on that selector. A `ul[aria-label="Servers"]` appears with one `button[aria-current="true"]` row, the connected server, which is `disabled`. On macOS it's the container's row, and `This machine` is a second row. The version is the server's own release (v0.8.21 beside app 0.8.24), not the app's. The rows' exact text against a container is unproven.
- **Proof.** Save a screenshot of the open popover, plus the `webview_find_element` JSON of the button and the list.

## Gotchas

- In `compact` layouts the label text is hidden and only the dot shows. Check the `aria-label`, not the text.
- A server update in progress reads `updating` with a warn tone. That's not a failure, so wait it out.
- The popover reads live host checks. Remote hosts in a shared profile may show as unreachable while the local row is fine.
- In an isolated run, never switch to `This machine`: it would start a server on the machine. On macOS its row is enabled, since only the default row is locked; clicking it asks `Switch server?` first, so `Cancel` there. <!-- src: src/features/hosts/ServerMenu.tsx:121 --> <!-- src: src/features/hosts/ServerMenu.tsx:73 -->
