use std::io::{self, Write as _};
use std::path::PathBuf;
use std::time::Duration;

use hyprlayer_models::{WatchDown, WatchLine};
use tokio::sync::{mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::client::{ConnectError, RpcClient};
use crate::{app_dirs, socket};

const BACKOFF: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(5),
];
const STATS_INTERVAL: Duration = Duration::from_secs(3);
const EOF_EXIT_GRACE: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Eq)]
enum StdinState {
    Closed,
    Open,
    Eof,
}

fn spawn_stdin_reader() -> watch::Receiver<StdinState> {
    let (tx, rx) = watch::channel(StdinState::Closed);
    // WHY: a blocked stdout write_all holds the runtime task, so EOF watches on its own OS thread.
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut line = String::new();
        loop {
            line.clear();
            match stdin.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(StdinState::Eof);
                    std::thread::sleep(EOF_EXIT_GRACE);
                    std::process::exit(0);
                }
                Ok(_) => match line.trim() {
                    "open" => {
                        let _ = tx.send(StdinState::Open);
                    }
                    "closed" => {
                        let _ = tx.send(StdinState::Closed);
                    }
                    _ => {}
                },
            }
        }
    });
    rx
}

fn write_line(stdout: &mut io::Stdout, line: &WatchLine) -> io::Result<()> {
    let mut bytes =
        serde_json::to_vec(line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    bytes.push(b'\n');
    stdout.write_all(&bytes)?;
    stdout.flush()
}

async fn emit_down(
    out: &mpsc::Sender<WatchLine>,
    last_down: &mut Option<WatchDown>,
    reason: WatchDown,
) -> bool {
    if *last_down != Some(reason) {
        *last_down = Some(reason);
        if out.send(WatchLine::Down { reason }).await.is_err() {
            return false;
        }
    }
    true
}

async fn sleep_or_closed(delay: Duration, out: &mpsc::Sender<WatchLine>) -> bool {
    tokio::select! {
        () = tokio::time::sleep(delay) => false,
        () = out.closed() => true,
    }
}

pub async fn stream_local(
    data_dir: PathBuf,
    mut open_rx: watch::Receiver<bool>,
    out: mpsc::Sender<WatchLine>,
) {
    let mut last_down: Option<WatchDown> = None;
    let mut attempt: usize = 0;

    loop {
        if out.is_closed() {
            return;
        }
        let path = socket::socket_path(&data_dir);
        let connected = tokio::select! {
            res = RpcClient::connect_socket(&path) => res,
            () = out.closed() => return,
        };
        let client = match connected {
            Ok(client) => {
                attempt = 0;
                client
            }
            Err(ConnectError::Refused(_)) => {
                if !emit_down(&out, &mut last_down, WatchDown::Refused).await {
                    return;
                }
                let delay = BACKOFF[attempt.min(BACKOFF.len() - 1)];
                attempt = attempt.saturating_add(1);
                if sleep_or_closed(delay, &out).await {
                    return;
                }
                continue;
            }
            Err(ConnectError::Io(_) | ConnectError::Protocol(_)) => {
                if !emit_down(&out, &mut last_down, WatchDown::NotRunning).await {
                    return;
                }
                let delay = BACKOFF[attempt.min(BACKOFF.len() - 1)];
                attempt = attempt.saturating_add(1);
                if sleep_or_closed(delay, &out).await {
                    return;
                }
                continue;
            }
        };

        let mut panel_open = *open_rx.borrow_and_update();
        let opened = tokio::select! {
            res = client.watch_stream(panel_open) => res,
            () = out.closed() => return,
        };
        let (stream_id, mut stream) = match opened {
            Ok(pair) => pair,
            Err(error) if error.code == "unsupported_command" => {
                if !emit_down(&out, &mut last_down, WatchDown::TooOld).await {
                    return;
                }
                // WHY: hold the connection until the old server exits so we do not retry-storm it.
                if let Some(mut events) = client.take_events() {
                    loop {
                        tokio::select! {
                            ev = events.recv() => if ev.is_none() { break; },
                            () = out.closed() => return,
                        }
                    }
                } else if sleep_or_closed(BACKOFF[BACKOFF.len() - 1], &out).await {
                    return;
                }
                continue;
            }
            Err(_) => {
                if !emit_down(&out, &mut last_down, WatchDown::NotRunning).await {
                    return;
                }
                if sleep_or_closed(BACKOFF[0], &out).await {
                    return;
                }
                continue;
            }
        };

        let mut stats_tick = tokio::time::interval(STATS_INTERVAL);
        stats_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        if panel_open {
            if let Ok(stats) = client.host_stats().await
                && out.send(WatchLine::Stats(stats)).await.is_err()
            {
                let _ = client.cancel_stream(stream_id).await;
                return;
            }
            stats_tick.reset();
        }

        loop {
            tokio::select! {
                next = stream.recv() => match next {
                    Some(snapshot) => {
                        last_down = None;
                        if out
                            .send(WatchLine::Snapshot(Box::new(snapshot)))
                            .await
                            .is_err()
                        {
                            let _ = client.cancel_stream(stream_id).await;
                            return;
                        }
                    }
                    None => {
                        if !emit_down(&out, &mut last_down, WatchDown::NotRunning).await {
                            return;
                        }
                        break;
                    }
                },
                changed = open_rx.changed() => {
                    if changed.is_err() {
                        let _ = client.cancel_stream(stream_id).await;
                        return;
                    }
                    let next_open = *open_rx.borrow_and_update();
                    if next_open && !panel_open {
                        panel_open = true;
                        let _ = client.set_watch_open(stream_id, true).await;
                        if let Ok(stats) = client.host_stats().await
                            && out.send(WatchLine::Stats(stats)).await.is_err()
                        {
                            let _ = client.cancel_stream(stream_id).await;
                            return;
                        }
                        stats_tick.reset();
                    } else if !next_open && panel_open {
                        panel_open = false;
                        let _ = client.set_watch_open(stream_id, false).await;
                    }
                },
                _ = stats_tick.tick(), if panel_open => {
                    if let Ok(stats) = client.host_stats().await
                        && out.send(WatchLine::Stats(stats)).await.is_err()
                    {
                        let _ = client.cancel_stream(stream_id).await;
                        return;
                    }
                },
                () = out.closed() => {
                    let _ = client.cancel_stream(stream_id).await;
                    return;
                }
            }
        }
    }
}

pub(crate) async fn run() -> i32 {
    let (_, data_dir) = app_dirs();
    let mut stdin = spawn_stdin_reader();
    let (open_tx, open_rx) = watch::channel(*stdin.borrow() == StdinState::Open);
    let (line_tx, mut line_rx) = mpsc::channel::<WatchLine>(32);
    let worker = tokio::spawn(stream_local(data_dir, open_rx, line_tx));
    let mut stdout = io::stdout();

    loop {
        if *stdin.borrow() == StdinState::Eof {
            break;
        }
        tokio::select! {
            line = line_rx.recv() => match line {
                Some(line) => {
                    if write_line(&mut stdout, &line).is_err() {
                        break;
                    }
                }
                None => break,
            },
            changed = stdin.changed() => {
                if changed.is_err() {
                    break;
                }
                match *stdin.borrow_and_update() {
                    StdinState::Eof => break,
                    StdinState::Open => {
                        let _ = open_tx.send(true);
                    }
                    StdinState::Closed => {
                        let _ = open_tx.send(false);
                    }
                }
            }
        }
    }
    drop(line_rx);
    drop(open_tx);
    let _ = tokio::time::timeout(Duration::from_millis(200), worker).await;
    0
}
