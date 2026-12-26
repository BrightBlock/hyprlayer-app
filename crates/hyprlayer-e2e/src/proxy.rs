//! A socket proxy in front of the server, for a client that connects by profile path (the GPUI
//! desktop), so a scenario can stall or cut that client's link while the server runs on.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyprlayer_proto::frame::encode_control;
use hyprlayer_server::socket;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::runtime::Handle;
use tokio::sync::watch;

#[derive(Clone, Default)]
enum HelloOs {
    #[default]
    PassThrough,
    Hide,
    Replace(String),
}

/// Forwards each connection to the server's socket; `stalled` stops the server's half.
pub struct Proxy {
    pub stalled: Arc<AtomicBool>,
    cut: watch::Sender<bool>,
    hidden: Arc<Mutex<Vec<String>>>,
    unnamed: Arc<Mutex<Option<String>>>,
    hello_os: Arc<Mutex<HelloOs>>,
}

impl Proxy {
    /// Listens where a client looks for `profile`'s server, as the server itself would.
    pub fn start(rt: &Handle, profile: &Path, upstream: PathBuf) -> Self {
        std::fs::create_dir_all(profile).expect("create the proxy dir");
        let mut listener = rt
            .block_on(async { socket::Listener::bind(profile) })
            .expect("bind the proxy socket");
        let stalled = Arc::new(AtomicBool::new(false));
        let (cut, cuts) = watch::channel(false);
        let pipes = stalled.clone();
        let hidden = Arc::new(Mutex::new(Vec::new()));
        let hides = hidden.clone();
        let unnamed = Arc::new(Mutex::new(None));
        let unnames = unnamed.clone();
        let hello_os = Arc::new(Mutex::new(HelloOs::PassThrough));
        let os_rewrites = hello_os.clone();
        rt.spawn(async move {
            while let Ok(down) = listener.accept().await {
                // Dropping `down`, cut or with the server down, is the refused connect the client sees.
                if *cuts.borrow() {
                    continue;
                }
                if let Ok(up) = socket::connect(&upstream).await {
                    let hide = hides.lock().expect("the hidden features").clone();
                    let os = os_rewrites.lock().expect("the hello os").clone();
                    let key = unnames.lock().expect("the unnamed key").clone();
                    let edits = Edits { hide, os, key };
                    tokio::spawn(pipe(down, up, pipes.clone(), cuts.clone(), edits));
                }
            }
        });
        Self {
            stalled,
            cut,
            hidden,
            unnamed,
            hello_os,
        }
    }

    pub fn hide_features(&self, features: &[&str]) {
        *self.hidden.lock().expect("the hidden features") =
            features.iter().map(|f| f.to_string()).collect();
    }

    /// Renames `key` in every reply and event, as a server that has never heard of it.
    pub fn hide_key(&self, key: &str) {
        *self.unnamed.lock().expect("the unnamed key") = Some(key.to_string());
    }

    pub fn hide_os(&self) {
        *self.hello_os.lock().expect("the hello os") = HelloOs::Hide;
    }

    pub fn spoof_os(&self, os: &str) {
        *self.hello_os.lock().expect("the hello os") = HelloOs::Replace(os.to_string());
    }

    pub fn restore_os(&self) {
        *self.hello_os.lock().expect("the hello os") = HelloOs::PassThrough;
    }

    /// Closes every connection it carries and refuses new ones, until called with `false`.
    pub fn cut(&self, cut: bool) {
        self.cut.send_replace(cut);
    }
}

struct Edits {
    hide: Vec<String>,
    os: HelloOs,
    key: Option<String>,
}

/// Blanks a JSON key in a byte stream, keeping every frame's length.
struct Blank {
    key: Vec<u8>,
    held: Vec<u8>,
}

impl Blank {
    fn new(key: &str) -> Self {
        Self {
            key: format!("\"{key}\":").into_bytes(),
            held: Vec::new(),
        }
    }

    fn pass(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = std::mem::take(&mut self.held);
        out.extend_from_slice(bytes);
        while let Some(at) = out.windows(self.key.len()).position(|w| w == self.key) {
            out[at + 1] = b'_';
        }
        let split = (1..self.key.len().min(out.len() + 1))
            .rev()
            .find(|&n| out.ends_with(&self.key[..n]))
            .unwrap_or(0);
        self.held = out.split_off(out.len() - split);
        out
    }
}

async fn pipe(
    down: impl AsyncRead + AsyncWrite,
    up: impl AsyncRead + AsyncWrite,
    stalled: Arc<AtomicBool>,
    mut cut: watch::Receiver<bool>,
    edits: Edits,
) {
    let Edits {
        hide: hidden,
        os: hello_os,
        key,
    } = edits;
    let mut blank = key.as_deref().map(Blank::new);
    let (mut down_rd, mut down_wr) = tokio::io::split(down);
    let (mut up_rd, mut up_wr) = tokio::io::split(up);
    let to_server = async {
        let _ = tokio::io::copy(&mut down_rd, &mut up_wr).await;
    };
    let to_client = async {
        if !hidden.is_empty() || !matches!(hello_os, HelloOs::PassThrough) {
            let Some(hello) = read_line(&mut up_rd).await else {
                return;
            };
            if down_wr
                .write_all(&rewrite_hello(&hello, &hidden, &hello_os))
                .await
                .is_err()
            {
                return;
            }
        }
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            unstalled(&stalled).await;
            let n = match up_rd.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            // A read already parked when the stall began holds its bytes too.
            unstalled(&stalled).await;
            let passed = match &mut blank {
                Some(blank) => blank.pass(&buf[..n]),
                None => buf[..n].to_vec(),
            };
            if down_wr.write_all(&passed).await.is_err() {
                break;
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

async fn read_line(from: &mut (impl AsyncRead + Unpin)) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let byte = from.read_u8().await.ok()?;
        line.push(byte);
        if byte == b'\n' {
            return Some(line);
        }
    }
}

fn rewrite_hello(hello: &[u8], hidden: &[String], hello_os: &HelloOs) -> Vec<u8> {
    let rewritten = hello
        .strip_prefix(b"C")
        .and_then(|rest| rest.strip_suffix(b"\n"))
        .and_then(|json| serde_json::from_slice::<serde_json::Value>(json).ok())
        .map(|mut frame| {
            if let Some(features) = frame["hello"]["features"].as_array_mut() {
                features.retain(|f| !f.as_str().is_some_and(|f| hidden.iter().any(|h| h == f)));
            }
            if let Some(obj) = frame["hello"].as_object_mut() {
                match hello_os {
                    HelloOs::PassThrough => {}
                    HelloOs::Hide => {
                        obj.remove("os");
                    }
                    HelloOs::Replace(os) => {
                        obj.insert("os".into(), serde_json::Value::String(os.clone()));
                    }
                }
            }
            encode_control(&frame.to_string())
        });
    rewritten.unwrap_or_else(|| hello.to_vec())
}

async fn unstalled(stalled: &AtomicBool) {
    while stalled.load(Relaxed) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
