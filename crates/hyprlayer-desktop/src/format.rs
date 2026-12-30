//! Shared display formatting.

use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Local, Locale, TimeZone, Utc};
use hyprlayer_models::Harness;
use regex::Regex;

/// True when an optional string is present and non-empty.
pub fn truthy(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|s| !s.is_empty())
}

/// Formats a count with a regular English plural (`1 file`, `3 files`).
pub fn plural(n: impl TryInto<u64> + std::fmt::Display + Copy, word: &str) -> String {
    let suffix = if n.try_into().ok() == Some(1) {
        ""
    } else {
        "s"
    };
    format!("{n} {word}{suffix}")
}

/// `Date.now()`.
pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.)
}

fn age_token(minutes: u64) -> String {
    let (hours, days) = (minutes / 60, minutes / 1440);
    match () {
        _ if minutes < 60 => format!("{minutes}m"),
        _ if hours < 24 => format!("{hours}h"),
        _ if days < 7 => format!("{days}d"),
        _ if days / 7 < 5 => format!("{}w", days / 7),
        _ if days < 365 => format!("{}mo", days / 30),
        _ => format!("{}y", days / 365),
    }
}

/// Compact age token (`4m`, `2h`, `3d`) against an explicit `now` epoch in milliseconds.
pub fn compact_age_at(epoch_ms: f64, now: f64) -> String {
    age_token(((now - epoch_ms) / 60_000.0).max(0.0).floor() as u64)
}

/// Compact age token (`4m`, `2h`, `3d`) for an epoch in milliseconds.
pub fn compact_age(epoch_ms: f64) -> String {
    compact_age_at(epoch_ms, now_ms())
}

/// `formatRelativeTime` against an explicit `now` epoch in milliseconds.
pub fn relative_time_at(epoch_ms: f64, now: f64) -> String {
    let seconds = ((now - epoch_ms) / 1000.).max(0.0).floor() as u64;
    match seconds {
        0..10 => "just now".into(),
        10..60 => format!("{seconds}s ago"),
        _ => format!("{} ago", age_token(seconds / 60)),
    }
}

/// `formatRelativeTime` for an epoch in milliseconds.
pub fn relative_time(epoch_ms: f64) -> String {
    relative_time_at(epoch_ms, now_ms())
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

/// A subagent's run, as a stopwatch reads: `2:41`, `1:02:05`.
pub fn stopwatch(ms: f64) -> String {
    let seconds = (ms.max(0.) / 1000.) as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match hours {
        0 => format!("{minutes}:{seconds:02}"),
        _ => format!("{hours}:{minutes:02}:{seconds:02}"),
    }
}

/// `formatRunningElapsed`: whole seconds under a minute, as a ticking clock shows them.
pub fn running_elapsed(ms: f64) -> String {
    match ms.max(0.) / 1000. {
        seconds if seconds < 60. => format!("{}s", seconds.floor() as u64),
        _ => elapsed(ms),
    }
}

/// `formatCompactCount`: floors at every step, so a count never reads larger than it is.
pub fn compact_count(n: f64) -> String {
    if !n.is_finite() || n < 0.0 {
        return "0".into();
    }
    let whole = n.floor() as u64;
    let unit = [(1_000_000u64, "M"), (1_000, "k")]
        .into_iter()
        .find(|(size, _)| whole >= *size);
    let Some((size, suffix)) = unit else {
        return whole.to_string();
    };
    let tenths = whole / (size / 10);
    let (units, tenth) = (tenths / 10, tenths % 10);
    if units >= 10 || tenth == 0 {
        format!("{units}{suffix}")
    } else {
        format!("{units}.{tenth}{suffix}")
    }
}

/// `toLocaleTimeString`'s `hour` option: `numeric` or `2-digit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hour {
    Numeric,
    TwoDigit,
}

/// `toLocaleTimeString([], { hour, minute: "2-digit" })` in the user's locale.
pub fn clock_time(epoch_ms: f64, hour: Hour) -> String {
    Local
        .timestamp_millis_opt(epoch_ms as i64)
        .single()
        .map(|at| clock(&at, user_locale(), hour))
        .unwrap_or_default()
}

fn clock<Tz: TimeZone>(at: &DateTime<Tz>, locale: Locale, hour: Hour) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let pattern = match (twelve_hour(locale), hour) {
        (false, _) => "%H:%M",
        (true, Hour::Numeric) => "%-I:%M %p",
        (true, Hour::TwoDigit) => "%I:%M %p",
    };
    at.format_localized(pattern, locale).to_string()
}

fn twelve_hour(locale: Locale) -> bool {
    Utc.timestamp_opt(13 * 3600, 0)
        .single()
        .is_some_and(|one_pm| {
            !one_pm
                .format_localized("%X", locale)
                .to_string()
                .contains("13")
        })
}

/// The environment's time locale, else the system's: a Dock-launched app has no `LANG`.
fn user_locale() -> Locale {
    ["LC_ALL", "LC_TIME", "LANG"]
        .into_iter()
        .filter_map(|var| std::env::var(var).ok())
        .find(|tag| !tag.is_empty())
        .or_else(sys_locale::get_locale)
        .and_then(|tag| parse_locale(&tag))
        .unwrap_or(Locale::en_US)
}

/// `en_GB.UTF-8` and `zh-Hans-CN` alike name a language and, last, a region.
fn parse_locale(tag: &str) -> Option<Locale> {
    let base = tag.split(['.', '@']).next()?;
    let mut parts = base.split(['-', '_']);
    let language = parts.next()?;
    let region = parts
        .rfind(|part| part.len() == 2)
        .map_or_else(|| language.to_ascii_uppercase(), str::to_ascii_uppercase);
    Locale::try_from(format!("{language}_{region}").as_str()).ok()
}

/// `formatBytes`: decimal units, never "1000 MB" where "1.0 GB" fits.
pub fn format_bytes(bytes: f64) -> String {
    const UNITS: [(f64, &str, usize); 4] = [
        (1e12, "TB", 1),
        (1e9, "GB", 1),
        (1e6, "MB", 0),
        (1e3, "KB", 0),
    ];
    if !bytes.is_finite() || bytes <= 0.0 {
        return "0 B".into();
    }
    if bytes < 1e3 {
        return format!("{} B", bytes.round() as u64);
    }
    let at = UNITS
        .iter()
        .position(|(size, _, _)| bytes >= *size)
        .unwrap_or(UNITS.len() - 1);
    let rounds_up = |i: usize| {
        let (size, _, digits) = UNITS[i];
        let scale = 10f64.powi(digits as i32);
        (bytes / size * scale).round() / scale >= 1000.0
    };
    let (size, suffix, digits) = UNITS[if at > 0 && rounds_up(at) { at - 1 } else { at }];
    format!("{:.*} {suffix}", digits, bytes / size)
}

/// `formatTokens`: compact token count (`1.2k`, `3.4M`).
pub fn format_tokens(n: u32) -> String {
    let n = f64::from(n);
    if n >= 1_000_000.0 {
        format!("{:.1}M", n / 1_000_000.0)
    } else if n >= 1_000.0 {
        format!("{:.1}k", n / 1_000.0)
    } else {
        format!("{n}")
    }
}

/// The last path segment on either `/` or `\` separator.
pub fn basename(path: &str) -> &str {
    match path.rsplit(['/', '\\']).next() {
        Some(name) if !name.is_empty() => name,
        _ => path,
    }
}

/// Everything before the last `/` or `\` separator; empty for a bare name.
pub fn dirname(path: &str) -> &str {
    path.rsplit_once(['/', '\\']).map_or("", |(dir, _)| dir)
}

fn project_base_name<'a>(
    projects: &'a [hyprlayer_core::runtime::projects::ProjectView],
    path: &'a str,
) -> &'a str {
    projects
        .iter()
        .find(|p| p.path == path)
        .map(|p| p.mapped_name.as_str())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| basename(path.trim_end_matches(['/', '\\'])))
}

fn parent_folder(path: &str) -> Option<&str> {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let parent = dirname(trimmed).trim_end_matches(['/', '\\']);
    let name = basename(parent);
    (!name.is_empty()).then_some(name)
}

pub fn project_name(
    projects: &[hyprlayer_core::runtime::projects::ProjectView],
    path: &str,
) -> String {
    let base = project_base_name(projects, path);
    let duplicate = projects.iter().any(|p| {
        p.path != path && {
            let other = if p.mapped_name.is_empty() {
                basename(p.path.trim_end_matches(['/', '\\']))
            } else {
                p.mapped_name.as_str()
            };
            other == base
        }
    });
    match duplicate.then(|| parent_folder(path)).flatten() {
        Some(parent) => format!("{parent}/{base}"),
        None => base.to_string(),
    }
}

/// Human-readable title derived from a thoughts doc path (`YYYY-MM-DD-foo-bar.md` -> `foo bar`).
pub fn doc_title(path: &str) -> String {
    static DATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}[-_]?").expect("a valid pattern"));
    static SEPARATORS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[-_]+").expect("a valid pattern"));
    let file = basename(path);
    let stem = file
        .strip_suffix(".md")
        .or_else(|| file.strip_suffix(".MD"))
        .unwrap_or(file);
    let title = SEPARATORS
        .replace_all(&DATE.replace(stem, ""), " ")
        .trim()
        .to_string();
    if title.is_empty() { file.into() } else { title }
}

/// Full display name for a harness (`Claude Code`, `Codex`, `OpenCode`).
pub fn harness_name(harness: Harness) -> &'static str {
    match harness {
        Harness::Codex => "Codex",
        Harness::Opencode => "OpenCode",
        Harness::Antigravity => "Antigravity",
        Harness::Claude => "Claude Code",
    }
}

/// Short display name for a harness (`Claude`, `Codex`, `OpenCode`), used in compact chips.
pub fn harness_short_name(harness: Harness) -> &'static str {
    match harness {
        Harness::Codex => "Codex",
        Harness::Opencode => "OpenCode",
        Harness::Antigravity => "Antigravity",
        Harness::Claude => "Claude",
    }
}

/// Display name for a harness in sentence-start copy (`The agent` when unknown).
pub fn harness_label(harness: Option<Harness>) -> &'static str {
    harness.map_or("The agent", harness_name)
}

/// Maps a harness/provider key (`"codex"`, `"opencode"`, `"ollama"`, default Claude) to its brand mark.
pub fn harness_brand(key: &str) -> hyprlayer_ui::brand::Brand {
    match key {
        "codex" => hyprlayer_ui::brand::Brand::OpenAi,
        "antigravity" | "agy" => hyprlayer_ui::brand::Brand::Antigravity,
        "opencode" => hyprlayer_ui::brand::Brand::OpenCode,
        "ollama" => hyprlayer_ui::brand::Brand::Ollama,
        _ => hyprlayer_ui::brand::Brand::Claude,
    }
}

pub fn stage_label(stage: hyprlayer_core::Stage) -> &'static str {
    match stage {
        hyprlayer_core::Stage::Research => "Research",
        hyprlayer_core::Stage::Plan => "Plan",
        hyprlayer_core::Stage::Implement => "Implement",
        hyprlayer_core::Stage::Validate => "Validate",
        hyprlayer_core::Stage::Commit => "Commit",
        hyprlayer_core::Stage::Ship => "Ship",
        hyprlayer_core::Stage::Revise => "Revise",
        hyprlayer_core::Stage::General => "General",
    }
}

pub fn stage_color(stage: hyprlayer_core::Stage, t: &hyprlayer_ui::theme::Tokens) -> gpui::Hsla {
    let s = &t.stages;
    match stage {
        hyprlayer_core::Stage::General => s.working,
        hyprlayer_core::Stage::Research => s.research,
        hyprlayer_core::Stage::Plan => s.plan,
        hyprlayer_core::Stage::Implement => s.implement,
        hyprlayer_core::Stage::Validate => s.validate,
        hyprlayer_core::Stage::Commit => s.commit,
        hyprlayer_core::Stage::Ship => s.ship,
        hyprlayer_core::Stage::Revise => s.revise,
    }
}

/// A composer mode's step in the spec flow: research, then plan, implement and validate.
pub fn mode_purpose(stage: hyprlayer_core::Stage) -> &'static str {
    use hyprlayer_core::Stage;
    match stage {
        Stage::Research => "Maps how the code works today into a research doc",
        Stage::Plan => "Turns research into a phased implementation plan",
        Stage::Implement => "Builds an approved plan, phase by phase",
        Stage::Validate => "Checks the work against its plan and reports gaps",
        _ => "Open chat outside the spec flow",
    }
}

/// What a composer mode may do on its harness. Mirrors `pipeline::policy_for` for Claude and
/// `capability::codex_posture` for Codex; OpenCode's native chat keeps the user's own rules.
pub fn mode_rules(stage: hyprlayer_core::Stage, harness: Harness) -> &'static str {
    use hyprlayer_core::Stage;
    match (harness, stage) {
        (Harness::Claude, Stage::Research | Stage::Plan) => {
            "Edits files; asks before commands; never pushes"
        }
        (Harness::Claude, Stage::Implement) => {
            "Edits and commits; asks before other commands; never pushes"
        }
        (Harness::Claude, Stage::Validate) => "Asks before edits; never creates files or commits",
        (Harness::Codex, Stage::Research) => "Edits the worktree; asks to leave the sandbox",
        (Harness::Codex, Stage::Plan | Stage::Implement) => {
            "Edits the worktree and runs commands without asking"
        }
        (Harness::Codex, Stage::Validate) => "Read-only sandbox; asks before any change",
        (Harness::Codex, _) => "Edits files; asks before most commands",
        (Harness::Opencode, _) => "Follows your OpenCode permission settings",
        (Harness::Antigravity, Stage::Validate) => {
            "Read-only; asks before commands and unknown tools"
        }
        (Harness::Antigravity, Stage::Commit) => "Edits files; asks before every command",
        (Harness::Antigravity, Stage::Plan | Stage::Implement) => {
            "Edits files; asks before commands"
        }
        (Harness::Antigravity, _) => "Asks before edits and commands",
        (Harness::Claude, _) => "Asks before edits and commands",
    }
}

pub fn session_title(s: &hyprlayer_models::Session) -> String {
    s.title
        .clone()
        .or_else(|| s.preview.clone())
        .unwrap_or_else(|| stage_label(s.stage).to_string())
}

pub fn title_in<'a>(
    sessions: impl IntoIterator<Item = &'a hyprlayer_core::runtime::sessions::ActiveSession>,
    ptys: impl IntoIterator<Item = &'a hyprlayer_models::PtyAgent>,
    id: &str,
) -> Option<String> {
    let session = sessions
        .into_iter()
        .find(|a| a.session.id == id)
        .map(|a| &a.session.title);
    let pty = || {
        ptys.into_iter()
            .find(|a| a.terminal_id == id)
            .map(|a| &a.title)
    };
    session.or_else(pty)?.clone()
}

/// Who a notification says is waiting: the session's title, else its harness.
pub fn agent_name(s: &hyprlayer_models::Session) -> String {
    s.title
        .clone()
        .unwrap_or_else(|| harness_name(s.harness).to_string())
}

/// The newest unarchived session of `stage` (`newestImplementSession`).
pub fn newest_session<'a>(
    sessions: impl Iterator<Item = &'a hyprlayer_models::Session>,
    stage: hyprlayer_core::Stage,
) -> Option<&'a hyprlayer_models::Session> {
    sessions
        .filter(|s| s.stage == stage && s.archived_at.is_none())
        .fold(
            None,
            |newest: Option<&hyprlayer_models::Session>, s| match newest {
                Some(n) if s.started_at <= n.started_at => Some(n),
                _ => Some(s),
            },
        )
}

/// Why `hyprlayer ai status` reports the agents not installed: which harness folders lack the
/// links, and where the agents they should point at live.
pub fn unlinked_agents(status: &hyprlayer_core::hyprcli::AiStatus) -> String {
    let unlinked: Vec<String> = status
        .platforms
        .iter()
        .filter(|p| !p.installed)
        .map(|p| {
            let name = if p.name.is_empty() { &p.id } else { &p.name };
            match &p.location {
                Some(at) => format!("{name} ({at})"),
                None => name.clone(),
            }
        })
        .collect();
    let who = match unlinked.as_slice() {
        [] => "Claude Code and Codex".to_string(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let target = status
        .location
        .as_deref()
        .map_or_else(String::new, |l| format!(" in {l}"));
    let (verb, path) = if unlinked.len() == 1 {
        ("isn't", "that path")
    } else {
        ("aren't", "those paths")
    };
    format!(
        "{who} {verb} linked to Hyprlayer's agents{target}. A link or file already at {path} \
         is in the way."
    )
}
