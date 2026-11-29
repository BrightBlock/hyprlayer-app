//! A socket proxy in front of the server, for a client that connects by profile path (the GPUI
//! desktop), so a scenario can stall or cut that client's link while the server runs on.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};
use tokio::runtime::Handle;
use tokio::sync::watch;

/// Forwards each connection to the server's socket; `stalled` stops the server's half.
pub struct Proxy {
    pub stalled: Arc<AtomicBool>,
    cut: watch::Sender<bool>,
}

impl Proxy {
    pub fn start(rt: &Handle, listen: &Path, upstream: PathBuf) -> Self {
        std::fs::create_dir_all(listen.parent().expect("socket dir"))
            .expect("create the proxy dir");
        let listener = rt
            .block_on(async { UnixListener::bind(listen) })
            .expect("bind the proxy socket");
        let stalled = Arc::new(AtomicBool::new(false));
        let (cut, cuts) = watch::channel(false);
        let pipes = stalled.clone();
        rt.spawn(async move {
            while let Ok((down, _)) = listener.accept().await {
                // Dropping `down`, cut or with the server down, is the refused connect the client sees.
                if *cuts.borrow() {
                    continue;
                }
                if let Ok(up) = UnixStream::connect(&upstream).await {
                    tokio::spawn(pipe(down, up, pipes.clone(), cuts.clone()));
                }
            }
        });
        Self { stalled, cut }
    }

    /// Closes every connection it carries and refuses new ones, until called with `false`.
    pub fn cut(&self, cut: bool) {
        self.cut.send_replace(cut);
    }
}

async fn pipe(
    down: UnixStream,
    up: UnixStream,
    stalled: Arc<AtomicBool>,
    mut cut: watch::Receiver<bool>,
) {
    let (mut down_rd, mut down_wr) = down.into_split();
    let (mut up_rd, mut up_wr) = up.into_split();
    let to_server = async {
        let _ = tokio::io::copy(&mut down_rd, &mut up_wr).await;
    };
    let to_client = async {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            while stalled.load(Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            match up_rd.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) if down_wr.write_all(&buf[..n]).await.is_err() => break,
                Ok(_) => {}
            }
        }
    };
    let cut = async {
        let _ = cut.wait_for(|cut| *cut).await;
    };
    tokio::select! {
        () = to_server => {}
        () = to_client => {}
        () = cut => {}
    }
}
