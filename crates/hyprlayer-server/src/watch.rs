use std::io::{self, Write as _};
use std::time::Duration;

use hyprlayer_models::{WatchDown, WatchLine};
use tokio::sync::watch;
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

fn emit_down(
    stdout: &mut io::Stdout,
    last_down: &mut Option<WatchDown>,
    reason: WatchDown,
) -> io::Result<()> {
    if *last_down != Some(reason) {
        *last_down = Some(reason);
        write_line(stdout, &WatchLine::Down { reason })?;
    }
    Ok(())
}

async fn wait_eof(stdin: &mut watch::Receiver<StdinState>) {
    loop {
        if *stdin.borrow_and_update() == StdinState::Eof {
            return;
        }
        if stdin.changed().await.is_err() {
            return;
        }
    }
}

async fn sleep_or_eof(delay: Duration, stdin: &mut watch::Receiver<StdinState>) -> bool {
    tokio::select! {
        () = tokio::time::sleep(delay) => false,
        () = wait_eof(stdin) => true,
    }
}

pub(crate) async fn run() -> i32 {
    let (_, data_dir) = app_dirs();
    let mut stdin = spawn_stdin_reader();
    let mut stdout = io::stdout();
    let mut last_down: Option<WatchDown> = None;
    let mut attempt: usize = 0;

    loop {
        if *stdin.borrow() == StdinState::Eof {
            return 0;
        }
        let path = socket::socket_path(&data_dir);
        let connected = tokio::select! {
            res = RpcClient::connect_socket(&path) => res,
            () = wait_eof(&mut stdin) => return 0,
        };
        let client = match connected {
            Ok(client) => {
                attempt = 0;
                client
            }
            Err(ConnectError::Refused(_)) => {
                if emit_down(&mut stdout, &mut last_down, WatchDown::Refused).is_err() {
                    return 0;
                }
                let delay = BACKOFF[attempt.min(BACKOFF.len() - 1)];
                attempt = attempt.saturating_add(1);
                if sleep_or_eof(delay, &mut stdin).await {
                    return 0;
                }
                continue;
            }
            Err(ConnectError::Io(_) | ConnectError::Protocol(_)) => {
                if emit_down(&mut stdout, &mut last_down, WatchDown::NotRunning).is_err() {
                    return 0;
                }
                let delay = BACKOFF[attempt.min(BACKOFF.len() - 1)];
                attempt = attempt.saturating_add(1);
                if sleep_or_eof(delay, &mut stdin).await {
                    return 0;
                }
                continue;
            }
        };

        let mut panel_open = *stdin.borrow_and_update() == StdinState::Open;
        let opened = tokio::select! {
            res = client.watch_stream(panel_open) => res,
            () = wait_eof(&mut stdin) => return 0,
        };
        let (stream_id, mut stream) = match opened {
            Ok(pair) => pair,
            Err(error) if error.code == "unsupported_command" => {
                if emit_down(&mut stdout, &mut last_down, WatchDown::TooOld).is_err() {
                    return 0;
                }
                // WHY: hold the connection until the old server exits so we do not retry-storm it.
                if let Some(mut events) = client.take_events() {
                    loop {
                        tokio::select! {
                            ev = events.recv() => if ev.is_none() { break; },
                            () = wait_eof(&mut stdin) => return 0,
                        }
                    }
                } else if sleep_or_eof(BACKOFF[BACKOFF.len() - 1], &mut stdin).await {
                    return 0;
                }
                continue;
            }
            Err(_) => {
                if emit_down(&mut stdout, &mut last_down, WatchDown::NotRunning).is_err() {
                    return 0;
                }
                if sleep_or_eof(BACKOFF[0], &mut stdin).await {
                    return 0;
                }
                continue;
            }
        };

        let mut stats_tick = tokio::time::interval(STATS_INTERVAL);
        stats_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        if panel_open {
            if let Ok(stats) = client.host_stats().await
                && write_line(&mut stdout, &WatchLine::Stats(stats)).is_err()
            {
                let _ = client.cancel_stream(stream_id).await;
                return 0;
            }
            stats_tick.reset();
        }

        loop {
            tokio::select! {
                next = stream.recv() => match next {
                    Some(snapshot) => {
                        last_down = None;
                        if write_line(&mut stdout, &WatchLine::Snapshot(snapshot)).is_err() {
                            let _ = client.cancel_stream(stream_id).await;
                            return 0;
                        }
                    }
                    None => {
                        if emit_down(&mut stdout, &mut last_down, WatchDown::NotRunning).is_err() {
                            return 0;
                        }
                        break;
                    }
                },
                changed = stdin.changed() => {
                    if changed.is_err() {
                        let _ = client.cancel_stream(stream_id).await;
                        return 0;
                    }
                    match *stdin.borrow_and_update() {
                        StdinState::Eof => {
                            let _ = client.cancel_stream(stream_id).await;
                            return 0;
                        }
                        StdinState::Open if !panel_open => {
                            panel_open = true;
                            let _ = client.set_watch_open(stream_id, true).await;
                            if let Ok(stats) = client.host_stats().await
                                && write_line(&mut stdout, &WatchLine::Stats(stats)).is_err()
                            {
                                let _ = client.cancel_stream(stream_id).await;
                                return 0;
                            }
                            stats_tick.reset();
                        }
                        StdinState::Closed if panel_open => {
                            panel_open = false;
                            let _ = client.set_watch_open(stream_id, false).await;
                        }
                        _ => {}
                    }
                },
                _ = stats_tick.tick(), if panel_open => {
                    if let Ok(stats) = client.host_stats().await
                        && write_line(&mut stdout, &WatchLine::Stats(stats)).is_err()
                    {
                        let _ = client.cancel_stream(stream_id).await;
                        return 0;
                    }
                },
            }
        }
    }
}
