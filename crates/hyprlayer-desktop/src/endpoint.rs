//! A local endpoint per profile and name: a Unix socket in a short private dir, or a named pipe on
//! Windows. The single-instance focus request and the drive bridge each serve one.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(unix)]
pub type Stream = tokio::net::UnixStream;
#[cfg(windows)]
pub type Stream = tokio::net::windows::named_pipe::NamedPipeServer;

pub const NATIVE: &str = "native";
pub const DRIVE: &str = "drive";

/// Not the server's `hyprlayer-<hash>` pipe, which shares the profile hash.
#[cfg(windows)]
pub fn path(data: &Path, name: &str) -> PathBuf {
    let hash = hyprlayer_server::socket::profile_hash(data);
    PathBuf::from(format!(r"\\.\pipe\hl-native-{hash}-{name}"))
}

#[cfg(unix)]
pub fn path(data: &Path, name: &str) -> PathBuf {
    socket_dir(data).join(format!("{name}.sock"))
}

/// A short private dir, since `sun_path` caps a socket path near 104 bytes. Not the server's
/// `socket::runtime_dir`: a server starting on this profile deletes every socket in that one.
#[cfg(unix)]
fn socket_dir(data: &Path) -> PathBuf {
    let dir = socket_dir_path(data);
    match make_private(&dir) {
        Ok(()) => dir,
        Err(_) => data.to_path_buf(),
    }
}

#[cfg(unix)]
fn make_private(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(unix)]
fn socket_dir_path(data: &Path) -> PathBuf {
    let base = match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(xdg) if cfg!(target_os = "linux") => PathBuf::from(xdg).join("hyprlayer"),
        _ => std::env::temp_dir(),
    };
    let hash = hyprlayer_server::socket::profile_hash(data);
    base.join(format!("hl-native-{hash}"))
}

// WHY: call it while this process holds the profile's instance lock, or it takes the next client's sockets.
pub fn remove(data: &Path) {
    #[cfg(unix)]
    {
        let dir = socket_dir_path(data);
        for name in [NATIVE, DRIVE] {
            let _ = std::fs::remove_file(dir.join(format!("{name}.sock")));
        }
        let _ = std::fs::remove_dir(&dir);
    }
    #[cfg(windows)]
    let _ = data;
}

pub struct Listener {
    #[cfg(unix)]
    inner: tokio::net::UnixListener,
    #[cfg(windows)]
    name: PathBuf,
    #[cfg(windows)]
    next: Stream,
}

impl Listener {
    /// Call inside the io runtime. Only the profile lock's holder binds, so a socket left by a
    /// quit (which skips destructors) is safe to remove.
    pub fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            // WHY: a relaunch resolves its path before the quitting client removes the dir.
            if let Some(dir) = path.parent().filter(|dir| !dir.exists()) {
                make_private(dir)?;
            }
            let _ = std::fs::remove_file(path);
            Ok(Self {
                inner: tokio::net::UnixListener::bind(path)?,
            })
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            let next = ServerOptions::new()
                .first_pipe_instance(true)
                .create(path)?;
            Ok(Self {
                name: path.to_path_buf(),
                next,
            })
        }
    }

    pub async fn accept(&mut self) -> io::Result<Stream> {
        #[cfg(unix)]
        {
            self.inner.accept().await.map(|(stream, _)| stream)
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            // ERROR_NO_DATA: the client wrote and closed before the connect; it still came.
            match self.next.connect().await {
                Ok(()) => {}
                Err(e) if e.raw_os_error() == Some(232) => {}
                Err(e) => return Err(e),
            }
            let next = ServerOptions::new().create(&self.name)?;
            Ok(std::mem::replace(&mut self.next, next))
        }
    }
}

/// Writes `message` to the endpoint, retrying while its owner is still starting up.
pub fn send(path: &Path, message: &[u8]) -> bool {
    for _ in 0..50 {
        #[cfg(unix)]
        let opened = std::os::unix::net::UnixStream::connect(path);
        // Opening a pipe needs no runtime; a busy or not-yet-created one fails and is retried.
        #[cfg(windows)]
        let opened = std::fs::OpenOptions::new().write(true).open(path);
        if let Ok(mut stream) = opened {
            return stream.write_all(message).is_ok();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}
