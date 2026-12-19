//! The release's output: one style for every step, and timed phases with a summary at the end.

use std::io::Write;
use std::time::Instant;

pub fn say(msg: impl AsRef<str>) {
    let _ = writeln!(std::io::stdout(), "\x1b[1;36m→ {}\x1b[0m", msg.as_ref());
}

pub fn ok(msg: impl AsRef<str>) {
    let _ = writeln!(std::io::stdout(), "\x1b[1;32m✓ {}\x1b[0m", msg.as_ref());
}

pub fn say_plain(line: impl AsRef<str>) {
    let _ = writeln!(std::io::stdout(), "{}", line.as_ref());
}

pub fn warn(msg: impl AsRef<str>) {
    let _ = writeln!(std::io::stderr(), "\x1b[1;33m! {}\x1b[0m", msg.as_ref());
}

pub fn fail(msg: impl AsRef<str>) {
    let _ = writeln!(std::io::stderr(), "\x1b[1;31m✗ {}\x1b[0m", msg.as_ref());
}

/// Each phase's name and seconds, in order; `begin` ends the one before.
#[derive(Default)]
pub struct Timer {
    done: Vec<(String, u64)>,
    current: Option<(String, Instant)>,
}

impl Timer {
    pub fn begin(&mut self, name: &str) {
        self.end();
        say(name);
        self.current = Some((name.to_string(), Instant::now()));
    }

    pub fn end(&mut self) -> Option<(String, u64)> {
        let (name, start) = self.current.take()?;
        let entry = (name, start.elapsed().as_secs());
        self.done.push(entry.clone());
        Some(entry)
    }

    /// The table of phases, and on failure the phase it stopped in.
    pub fn summary(&mut self, failed: bool) {
        let stopped = self.current.as_ref().map(|(name, _)| name.clone());
        self.end();
        if self.done.is_empty() {
            return;
        }
        let width = self
            .done
            .iter()
            .map(|(name, _)| name.chars().count())
            .max()
            .unwrap_or(0)
            .max(5);
        let _ = writeln!(std::io::stdout(), "\nPhases:");
        self.done.iter().for_each(|(name, secs)| {
            let _ = writeln!(
                std::io::stdout(),
                "  {name:<width$} {:>8}",
                format_secs(*secs)
            );
        });
        let total: u64 = self.done.iter().map(|(_, s)| s).sum();
        let _ = writeln!(
            std::io::stdout(),
            "  {:<width$} {:>8}",
            "total",
            format_secs(total)
        );
        if let (true, Some(name)) = (failed, stopped) {
            fail(format!("stopped in \"{name}\""));
        }
    }
}

pub fn format_secs(secs: u64) -> String {
    match secs {
        s if s >= 3600 => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
        s if s >= 60 => format!("{}m{:02}s", s / 60, s % 60),
        s => format!("{s}s"),
    }
}
