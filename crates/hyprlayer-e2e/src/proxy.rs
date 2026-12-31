//! A socket proxy in front of the server, for a client that connects by profile path (the GPUI
//! desktop), so a scenario can stall or cut that client's link while the server runs on.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyprlayer_proto::frame::{Decoder, Frame, encode_control, encode_data};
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
    rewrite: Arc<Mutex<Option<(String, String)>>>,
    hello_os: Arc<Mutex<HelloOs>>,
    said: Arc<Mutex<Vec<u8>>>,
    commands: Arc<Mutex<Vec<String>>>,
    held: Arc<Mutex<Option<String>>>,
    replies: Arc<Mutex<Replies>>,
}

#[derive(Default)]
struct Replies {
    watched: bool,
    command: Option<String>,
    ids: HashSet<u64>,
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
        let rewrite = Arc::new(Mutex::new(None));
        let rewrites = rewrite.clone();
        let hello_os = Arc::new(Mutex::new(HelloOs::PassThrough));
        let os_rewrites = hello_os.clone();
        let said = Arc::new(Mutex::new(Vec::new()));
        let says = said.clone();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let recorded = commands.clone();
        let held = Arc::new(Mutex::new(None));
        let holds = held.clone();
        let replies = Arc::new(Mutex::new(Replies::default()));
        let late = replies.clone();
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
                    let replace = rewrites.lock().expect("the rewrite").clone();
                    let edits = Edits {
                        hide,
                        os,
                        key,
                        replace,
                        held: holds.clone(),
                        replies: late.clone(),
                    };
                    tokio::spawn(pipe(
                        down,
                        up,
                        pipes.clone(),
                        cuts.clone(),
                        edits,
                        says.clone(),
                        recorded.clone(),
                    ));
                }
            }
        });
        Self {
            stalled,
            cut,
            hidden,
            unnamed,
            rewrite,
            hello_os,
            said,
            commands,
            held,
            replies,
        }
    }

    pub fn watch_replies(&self) {
        self.replies.lock().expect("the held replies").watched = true;
    }

    pub fn hold_replies(&self, command: &str) {
        self.replies.lock().expect("the held replies").command = Some(command.to_string());
    }

    pub fn release_replies(&self) {
        let mut replies = self.replies.lock().expect("the held replies");
        replies.command = None;
        replies.ids.clear();
    }

    pub fn hold_requests(&self, command: &str) {
        *self.held.lock().expect("the held command") = Some(command.to_string());
    }

    pub fn release_requests(&self) {
        *self.held.lock().expect("the held command") = None;
    }

    pub fn said(&self, text: &str) -> usize {
        String::from_utf8_lossy(&self.said.lock().expect("what the client said"))
            .matches(text)
            .count()
    }

    pub fn hide_features(&self, features: &[&str]) {
        *self.hidden.lock().expect("the hidden features") =
            features.iter().map(|f| f.to_string()).collect();
    }

    pub fn hide_key(&self, key: &str) {
        *self.unnamed.lock().expect("the unnamed key") = Some(key.to_string());
    }

    pub fn replace_text(&self, from: &str, to: &str) {
        *self.rewrite.lock().expect("the rewrite") = Some((from.to_string(), to.to_string()));
    }

    pub fn clear_replace_text(&self) {
        *self.rewrite.lock().expect("the rewrite") = None;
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

    pub fn take_commands(&self) -> Vec<String> {
        std::mem::take(&mut *self.commands.lock().expect("recorded commands"))
    }
}

struct Edits {
    hide: Vec<String>,
    os: HelloOs,
    key: Option<String>,
    replace: Option<(String, String)>,
    held: Arc<Mutex<Option<String>>>,
    replies: Arc<Mutex<Replies>>,
}

struct ReplaceStream {
    from: Vec<u8>,
    to: Vec<u8>,
    held: Vec<u8>,
}

impl ReplaceStream {
    fn new(from: &str, to: &str) -> Self {
        Self {
            from: from.as_bytes().to_vec(),
            to: to.as_bytes().to_vec(),
            held: Vec::new(),
        }
    }

    fn pass(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut src = std::mem::take(&mut self.held);
        src.extend_from_slice(bytes);
        let mut out = Vec::with_capacity(src.len());
        let mut i = 0;
        while i + self.from.len() <= src.len() {
            if &src[i..i + self.from.len()] == self.from.as_slice() {
                out.extend_from_slice(&self.to);
                i += self.from.len();
            } else {
                out.push(src[i]);
                i += 1;
            }
        }
        let tail = &src[i..];
        let keep = (1..self.from.len().min(tail.len() + 1))
            .rev()
            .find(|&n| tail.ends_with(&self.from[..n]))
            .unwrap_or(0);
        let emit_end = tail.len() - keep;
        out.extend_from_slice(&tail[..emit_end]);
        self.held = tail[emit_end..].to_vec();
        out
    }
}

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
    said: Arc<Mutex<Vec<u8>>>,
    commands: Arc<Mutex<Vec<String>>>,
) {
    let Edits {
        hide: hidden,
        os: hello_os,
        key,
        replace,
        held,
        replies,
    } = edits;
    let watched = replies.lock().expect("the held replies").watched;
    let holds = held.lock().expect("the held command").is_some();
    let mut blank = key.as_deref().map(Blank::new);
    let mut replacer = replace
        .as_ref()
        .map(|(from, to)| ReplaceStream::new(from, to));
    let (mut down_rd, mut down_wr) = tokio::io::split(down);
    let (mut up_rd, mut up_wr) = tokio::io::split(up);
    let severed = cut.clone();
    let to_server = async {
        let mut buf = vec![0u8; 16 * 1024];
        let mut line = Vec::new();
        let (mut decoder, mut waiting) = (Decoder::new(), Vec::new());
        loop {
            let held = held.lock().expect("the held command").clone();
            if held.is_none() && !waiting.is_empty() {
                let sent = std::mem::take(&mut waiting);
                if up_wr.write_all(&sent).await.is_err() {
                    break;
                }
            }
            let read = down_rd.read(&mut buf);
            let Ok(read) = tokio::time::timeout(Duration::from_millis(50), read).await else {
                continue;
            };
            let n = match read {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            (said.lock().expect("what the client said")).extend_from_slice(&buf[..n]);
            for &byte in &buf[..n] {
                if byte == b'\n' {
                    if let Some(cmd) = extract_command(&line) {
                        let mut replies = replies.lock().expect("the held replies");
                        if replies.command.as_ref() == Some(&cmd) {
                            replies.ids.extend(frame_id(&line, "request"));
                        }
                        drop(replies);
                        commands.lock().expect("recorded commands").push(cmd);
                    }
                    line.clear();
                } else {
                    line.push(byte);
                }
            }
            let mut sent = buf[..n].to_vec();
            if holds {
                decoder.feed(&buf[..n]);
                sent.clear();
                while let Ok(Some(frame)) = decoder.next_frame() {
                    let bytes = match &frame {
                        Frame::Control(line) => encode_control(line),
                        Frame::Data(payload) => encode_data(payload),
                    };
                    let command = extract_command(&bytes[..bytes.len() - 1]);
                    match held.is_some() && command == held {
                        true => waiting.extend(bytes),
                        false => sent.extend(bytes),
                    }
                }
            }
            if up_wr.write_all(&sent).await.is_err() {
                break;
            }
        }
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
        let (mut decoder, mut late) = (Decoder::new(), Vec::new());
        loop {
            unstalled(&stalled).await;
            if !late.is_empty() && replies.lock().expect("the held replies").command.is_none() {
                let sent = std::mem::take(&mut late);
                if down_wr.write_all(&sent).await.is_err() {
                    break;
                }
            }
            let read = up_rd.read(&mut buf);
            let Ok(read) = tokio::time::timeout(Duration::from_millis(50), read).await else {
                continue;
            };
            let n = match read {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            // A read already parked when the stall began holds its bytes too.
            unstalled(&stalled).await;
            // WHY: a test cuts, then lifts the stall; `select!` may poll this side before the cut.
            if *severed.borrow() {
                break;
            }
            let passed = match &mut blank {
                Some(blank) => blank.pass(&buf[..n]),
                None => buf[..n].to_vec(),
            };
            let passed = match &mut replacer {
                Some(replacer) => replacer.pass(&passed),
                None => passed,
            };
            let passed = match watched {
                true => {
                    decoder.feed(&passed);
                    let mut sent = Vec::new();
                    while let Ok(Some(frame)) = decoder.next_frame() {
                        let (bytes, id) = match &frame {
                            Frame::Control(line) => {
                                let bytes = encode_control(line);
                                let id = frame_id(&bytes[..bytes.len() - 1], "response");
                                (bytes, id)
                            }
                            Frame::Data(payload) => (encode_data(payload), None),
                        };
                        let replies = replies.lock().expect("the held replies");
                        match id.is_some_and(|id| replies.ids.contains(&id)) {
                            true => late.extend(bytes),
                            false => sent.extend(bytes),
                        }
                    }
                    sent
                }
                false => passed,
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

fn frame_id(frame: &[u8], kind: &str) -> Option<u64> {
    let json: serde_json::Value = serde_json::from_slice(frame.strip_prefix(b"C")?).ok()?;
    json.get(kind)?.get("id")?.as_u64()
}

fn extract_command(frame: &[u8]) -> Option<String> {
    let json = frame.strip_prefix(b"C")?;
    let val: serde_json::Value = serde_json::from_slice(json).ok()?;
    let body = val
        .get("request")
        .or_else(|| val.get("stream_request"))?
        .get("body")?;
    let name = body
        .as_object()
        .and_then(|map| map.keys().next())
        .map(String::as_str)?;
    let has_practice = std::str::from_utf8(json)
        .is_ok_and(|s| s.contains("practice://") || s.contains("practice-"));
    Some(if has_practice {
        format!("{name}:practice")
    } else {
        name.to_string()
    })
}
