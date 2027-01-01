use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::AsyncReadExt as _;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::endpoint;
use crate::io::Io;
use crate::notify::{self, MAX_OPEN_TARGET_BYTES, Target};

const SOCKET_READ_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SOCKET_LINE_BYTES: usize = MAX_OPEN_TARGET_BYTES + 16;

pub enum Instance {
    First(Guard),
    /// Another client holds the profile and was asked to focus.
    Second,
}

pub struct Guard {
    lock: std::fs::File,
    endpoint: PathBuf,
}

pub fn encode_request(open: Option<&Target>) -> Vec<u8> {
    if let Some(json) = open.and_then(Target::to_open_arg) {
        let mut bytes = Vec::with_capacity(5 + json.len() + 1);
        bytes.extend_from_slice(b"open ");
        bytes.extend_from_slice(json.as_bytes());
        bytes.push(b'\n');
        bytes
    } else {
        b"focus\n".to_vec()
    }
}

pub fn acquire(data: &Path, open: Option<&Target>) -> std::io::Result<Instance> {
    let lock = std::fs::File::create(data.join("native-instance.lock"))?;
    let endpoint = endpoint::path(data, endpoint::NATIVE);
    let deadline = crate::relaunch::lock_deadline();
    let mut taken = lock.try_lock();
    while matches!(taken, Err(std::fs::TryLockError::WouldBlock))
        && deadline.is_some_and(|d| std::time::Instant::now() < d)
    {
        std::thread::sleep(std::time::Duration::from_millis(100));
        taken = lock.try_lock();
    }
    match taken {
        Ok(()) => Ok(Instance::First(Guard { lock, endpoint })),
        Err(std::fs::TryLockError::WouldBlock) => {
            let payload = encode_request(open);
            if !endpoint::send(&endpoint, &payload) {
                log::warn!(
                    "another client holds this profile but did not answer at {}",
                    endpoint.display()
                );
            }
            Ok(Instance::Second)
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

async fn read_line_capped(mut stream: endpoint::Stream) -> Result<String, &'static str> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte).await {
            Ok(0) => break,
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                if buf.len() >= MAX_SOCKET_LINE_BYTES {
                    return Err("line exceeds maximum length");
                }
                buf.push(byte[0]);
            }
            Err(_) => return Err("failed to read request"),
        }
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    String::from_utf8(buf).map_err(|_| "request is not valid UTF-8")
}

impl Guard {
    /// Yields once per later launch; the receiver lives as long as the app.
    pub fn serve(self, io: &Io) -> UnboundedReceiver<()> {
        let (tx, rx) = unbounded_channel();
        // Held until the process exits: a quit skips destructors anyway.
        std::mem::forget(self.lock);
        let bound = {
            let _runtime = io.handle().enter();
            endpoint::Listener::bind(&self.endpoint)
        };
        match bound {
            Ok(mut listener) => {
                let handle = io.handle().clone();
                io.handle().spawn(async move {
                    while let Ok(stream) = listener.accept().await {
                        if tx.is_closed() {
                            return;
                        }
                        let tx = tx.clone();
                        handle.spawn(async move {
                            let line = match tokio::time::timeout(
                                SOCKET_READ_TIMEOUT,
                                read_line_capped(stream),
                            )
                            .await
                            {
                                Ok(Ok(line)) => line,
                                Ok(Err(reason)) => {
                                    log::warn!("ignoring single-instance socket request: {reason}");
                                    return;
                                }
                                Err(_) => {
                                    log::warn!("single-instance socket request timed out");
                                    return;
                                }
                            };
                            if line.is_empty() || line == "focus" {
                                let _ = tx.send(());
                                return;
                            }
                            if let Some(raw) = line.strip_prefix("open ") {
                                match notify::parse_open_target(raw) {
                                    Ok(target) => notify::click(target),
                                    Err(e) => {
                                        log::warn!(
                                            "ignoring invalid single-instance open target: {e}"
                                        );
                                    }
                                }
                                return;
                            }
                            log::warn!("ignoring unknown single-instance socket command");
                        });
                    }
                });
            }
            Err(e) => log::error!(
                "a later launch cannot reach this one at {}: {e}",
                self.endpoint.display()
            ),
        }
        rx
    }
}
