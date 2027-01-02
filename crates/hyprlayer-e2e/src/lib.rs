//! End-to-end harness: the real `hyprlayer-server` binary in a sandboxed
//! profile, driven over its socket with the desktop's own `RpcClient`.

pub mod agent_stub;
pub mod agy_stub;
pub mod claude_stubs;
mod cli_assets;
pub mod cloud;
pub mod codex_lead_stub;
pub mod containers;
#[cfg(feature = "gpui")]
pub mod desktop;
pub mod fake_gh;
pub mod flows;
pub mod goal_stub;
mod journey;
mod keeper;
pub mod launch_capture;
pub mod leads;
pub mod link;
pub mod mid_turn;
pub mod plans;
pub mod proxy;
mod sandbox;
mod server;
pub mod shell;
pub mod symlinks;
mod terminal;
pub mod windows_cli;
pub mod wire;

use std::collections::BTreeSet;

pub use hyprlayer_core::{RuntimeEvent, SessionEvent};
pub use hyprlayer_server::rpc::Request;
pub use journey::{Journey, artifact_dir};
pub use sandbox::Sandbox;
pub use serde_json::{Value, json};
pub use server::{Server, Stopped, server_binary};
pub use terminal::{
    FLOOD, keystrokes, next_output, read_until, shell_print, shell_print_size, wait_for_exit,
};

/// What a desktop from before screen frames announces. A test that reads the lines a shell
/// printed takes it too: a frame of the screen doesn't keep them as written.
pub const RAW_DESKTOP: hyprlayer_proto::Features = hyprlayer_proto::Features {
    screen_frames: false,
    size_owner: false,
    ..hyprlayer_proto::Features::ALL
};

/// Polls `check` until it holds or `within` passes.
pub async fn eventually(within: std::time::Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if check() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Collects runtime events until `stop` matches one or `within` passes, and
/// returns everything seen. The server pushes these; nothing else in the
/// harness observes them, so a scenario that wants one has to wait for it.
pub async fn events_until(
    rx: &mut tokio::sync::mpsc::Receiver<RuntimeEvent>,
    within: std::time::Duration,
    stop: impl Fn(&RuntimeEvent) -> bool,
) -> Vec<RuntimeEvent> {
    let mut seen = Vec::new();
    let _ = tokio::time::timeout(within, async {
        while let Some(event) = rx.recv().await {
            let done = stop(&event);
            seen.push(event);
            if done {
                return;
            }
        }
    })
    .await;
    seen
}

/// The string at a JSON pointer, or `""` when absent.
pub fn text(value: &Value, pointer: &str) -> String {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Sorted object keys of `value`, independent of `serde_json`'s `preserve_order`.
pub fn sorted_keys(value: &Value) -> Vec<String> {
    value
        .as_object()
        .map(|o| {
            o.keys()
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        })
        .unwrap_or_default()
}

// WHY: the server names a doc with the platform's separator, so a `/` joined into its path would not match on Windows.
pub fn native(rel: &str) -> std::path::PathBuf {
    rel.split('/').collect()
}
