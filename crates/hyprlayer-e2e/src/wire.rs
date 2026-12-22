use std::io;
use std::path::{Path, PathBuf};

pub use hyprlayer_server::socket::{ClientStream, Stream, connect};

#[cfg(unix)]
pub type ReadHalf = tokio::net::unix::OwnedReadHalf;
#[cfg(unix)]
pub type WriteHalf = tokio::net::unix::OwnedWriteHalf;
#[cfg(windows)]
pub type ReadHalf = tokio::io::ReadHalf<ClientStream>;
#[cfg(windows)]
pub type WriteHalf = tokio::io::WriteHalf<ClientStream>;

// WHY: a Unix write half shuts the socket's write side when dropped; a pipe closes only once both halves are gone.
pub async fn connect_split(path: &Path) -> io::Result<(ReadHalf, WriteHalf)> {
    let stream = connect(path).await?;
    #[cfg(unix)]
    let halves = stream.into_split();
    #[cfg(windows)]
    let halves = tokio::io::split(stream);
    Ok(halves)
}

pub struct Listener {
    #[cfg(unix)]
    inner: tokio::net::UnixListener,
    #[cfg(windows)]
    next: Option<Stream>,
    path: PathBuf,
}

impl Listener {
    #[cfg(unix)]
    pub fn bind(dir: &Path, name: &str) -> io::Result<Self> {
        let path = dir.join(format!("{name}.sock"));
        let inner = tokio::net::UnixListener::bind(&path)?;
        Ok(Self { inner, path })
    }

    // WHY: a pipe name is global to the machine, so the sandbox dir's hash keeps parallel tests apart.
    #[cfg(windows)]
    pub fn bind(dir: &Path, name: &str) -> io::Result<Self> {
        let path = PathBuf::from(format!(
            r"\\.\pipe\hl-e2e-{}-{name}",
            hyprlayer_server::socket::profile_hash(dir)
        ));
        let first = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .create(&path)?;
        Ok(Self {
            next: Some(first),
            path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(unix)]
    pub async fn accept(&mut self) -> io::Result<Stream> {
        self.inner.accept().await.map(|(stream, _)| stream)
    }

    #[cfg(windows)]
    pub async fn accept(&mut self) -> io::Result<Stream> {
        let options = tokio::net::windows::named_pipe::ServerOptions::new();
        let server = match self.next.take() {
            Some(server) => server,
            None => options.create(&self.path)?,
        };
        server.connect().await?;
        self.next = options.create(&self.path).ok();
        Ok(server)
    }
}

#[cfg(unix)]
impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
