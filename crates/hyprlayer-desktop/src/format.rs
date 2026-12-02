//! Shared display formatting.

use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Local, TimeZone as _};

/// `Date.now()`.
pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.)
}

/// `formatRelativeTime` for an epoch in milliseconds.
pub fn relative_time(epoch_ms: f64) -> String {
    let seconds = ((now_ms() - epoch_ms) / 1000.).max(0.0).floor() as u64;
    if seconds < 10 {
        return "just now".into();
    }
    let minutes = seconds / 60;
    let (hours, days) = (minutes / 60, minutes / 1440);
    let age = match () {
        _ if seconds < 60 => format!("{seconds}s"),
        _ if minutes < 60 => format!("{minutes}m"),
        _ if hours < 24 => format!("{hours}h"),
        _ if days < 7 => format!("{days}d"),
        _ if days / 7 < 5 => format!("{}w", days / 7),
        _ if days < 365 => format!("{}mo", days / 30),
        _ => format!("{}y", days / 365),
    };
    format!("{age} ago")
}

/// `formatElapsed`.
pub fn elapsed(ms: f64) -> String {
    let seconds = ms.max(0.) / 1000.;
    if seconds < 60. {
        return format!("{seconds:.1}s");
    }
    let minutes = (seconds / 60.).floor() as u64;
    match minutes {
        m if m < 60 => format!("{m}m {:02}s", (seconds % 60.).floor() as u64),
        m => format!("{}h {:02}m", m / 60, m % 60),
    }
}

/// `formatRunningElapsed`: whole seconds under a minute, as a ticking clock shows them.
pub fn running_elapsed(ms: f64) -> String {
    match ms.max(0.) / 1000. {
        seconds if seconds < 60. => format!("{}s", seconds.floor() as u64),
        _ => elapsed(ms),
    }
}

/// `toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })`, as en-US writes it.
pub fn clock_time(epoch_ms: f64) -> String {
    Local
        .timestamp_millis_opt(epoch_ms as i64)
        .single()
        .map(|at| at.format("%-I:%M %p").to_string())
        .unwrap_or_default()
}

/// `formatUsd`: en-US currency.
pub fn format_usd(n: f64) -> String {
    let n = if n.is_finite() { n } else { 0.0 };
    let cents = (n.abs() * 100.0).round() as u64;
    let whole = (cents / 100).to_string();
    let grouped: Vec<String> = whole
        .as_bytes()
        .rchunks(3)
        .rev()
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect();
    let sign = if n < 0.0 && cents > 0 { "-" } else { "" };
    format!("{sign}${}.{:02}", grouped.join(","), cents % 100)
}
