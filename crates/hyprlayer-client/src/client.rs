//! The desktop's RPC client (ADR-0009). It never hosts a server itself —
//! `supervisor` finds or spawns one, then hands this a socket to connect to.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub use hyprlayer_server::client::{ConnectError, RpcClient};
use hyprlayer_server::socket;

/// A server on this machine answers the hello as soon as it listens, so one that stays silent
/// this long is hung. The handshake's own 60s is for a relay starting over ssh.
pub const LOCAL_HELLO: Duration = Duration::from_secs(10);

/// A silent server is an `Io` error of kind `TimedOut`.
pub async fn connect(app_data_dir: &Path) -> Result<Arc<RpcClient>, ConnectError> {
    let stream = socket::connect(&socket::socket_path(app_data_dir)).await?;
    tokio::time::timeout(LOCAL_HELLO, RpcClient::connect(stream))
        .await
        .unwrap_or_else(|_| {
            Err(ConnectError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "the server took the connection but didn't answer within {}s",
                    LOCAL_HELLO.as_secs()
                ),
            )))
        })
}

/// The pid of the process listening on this profile's socket, from the socket itself, so a
/// server too stuck to answer still has one.
#[cfg(unix)]
pub async fn server_pid(app_data_dir: &Path) -> Option<u32> {
    let stream = socket::connect(&socket::socket_path(app_data_dir))
        .await
        .ok()?;
    let pid = stream.peer_cred().ok()?.pid()?;
    u32::try_from(pid).ok()
}

#[cfg(not(unix))]
pub async fn server_pid(_app_data_dir: &Path) -> Option<u32> {
    None
}
