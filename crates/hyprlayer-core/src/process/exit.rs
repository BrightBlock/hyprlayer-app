use hyprlayer_models::session::ExitOutcome;

const EXTERNALLY_TERMINATED: i32 = 0x4001_0004;

#[cfg(unix)]
fn is_stop_signal(signal: i32) -> bool {
    matches!(
        signal,
        libc::SIGHUP | libc::SIGINT | libc::SIGTERM | libc::SIGKILL
    )
}

#[cfg(not(unix))]
fn is_stop_signal(_signal: i32) -> bool {
    false
}

fn is_stop_exit_code(code: i32) -> bool {
    matches!(code, 129 | 130 | 137 | 143)
}

pub fn outcome_from_unclean_exit(code: Option<i32>, signal: Option<i32>) -> ExitOutcome {
    if let Some(signal) = signal {
        return if is_stop_signal(signal) {
            ExitOutcome::Killed
        } else {
            ExitOutcome::Crashed
        };
    }
    match code {
        Some(EXTERNALLY_TERMINATED) => ExitOutcome::Killed,
        Some(code) if is_stop_exit_code(code) => ExitOutcome::Killed,
        _ => ExitOutcome::Crashed,
    }
}

pub fn outcome_from_status(status: &std::process::ExitStatus) -> ExitOutcome {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(status);
    #[cfg(not(unix))]
    let signal = None;
    outcome_from_unclean_exit(status.code(), signal)
}
