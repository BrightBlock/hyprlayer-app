//! `lib/domain/hosts.ts`, `failures.ts` and `serverInstall.ts`: destinations, server rows and the
//! words a failure code gets.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use hyprlayer_client::hosts::{Host, HostsFile, LOCAL_PROFILE};
use hyprlayer_client::provision::ProvisionStep;
use hyprlayer_server::APP_IDENTIFIER;

use crate::error::UiError;

/// The failure a host can be provisioned out of.
pub const NO_SERVER: &str = "remote_cli_missing";
/// A host server below this app's minimum; an update fixes it.
pub const SERVER_OUTDATED: &str = "remote_server_outdated";
/// Its way out is a command the user runs, so a row shows its remedy.
pub const HOST_KEY_CHANGED: &str = "remote_host_key_changed";

pub fn step_label(step: ProvisionStep) -> &'static str {
    match step {
        ProvisionStep::Probe => "Checking the host",
        ProvisionStep::Download => "Downloading the server",
        ProvisionStep::Verify => "Verifying the download",
        ProvisionStep::Upload => "Copying to the host",
        ProvisionStep::Install => "Installing",
        ProvisionStep::Done => "Installed",
    }
}

/// Codes from `supervisor::classify_ssh_failure`; anything else is "Failed".
pub fn short_failure(code: Option<&str>) -> &'static str {
    match code {
        Some("remote_cli_missing") => "No server",
        Some("remote_auth_failed") => "Auth failed",
        Some("remote_sign_in_required") => "Sign-in needed",
        Some("remote_sign_in_cancelled") => "Sign-in cancelled",
        Some("remote_host_key_changed") => "Host key changed",
        Some("remote_unreachable") => "Unreachable",
        Some("remote_platform_unsupported") => "Unsupported",
        Some("protocol_version_mismatch") => "Version mismatch",
        Some("server_disconnected") => "Disconnected",
        _ => "Failed",
    }
}

/// Failures another attempt can get past by asking the user, and its button.
pub fn sign_in_action(code: Option<&str>) -> Option<&'static str> {
    match code {
        Some("remote_sign_in_required" | "remote_sign_in_cancelled") => Some("Sign in"),
        Some("remote_auth_failed" | "remote_host_key_changed") => Some("Try again"),
        _ => None,
    }
}

/// ssh accepts its own `ssh://` form; any other scheme means a URL was pasted.
fn url_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once("://") else {
        return false;
    };
    scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

/// The first rule a non-blank destination breaks, in `validateDestination`'s order.
fn validate_destination(destination: &str) -> Option<String> {
    let trimmed = destination.trim();
    let rules = [
        (
            trimmed.chars().any(char::is_whitespace),
            "cannot contain spaces".to_string(),
        ),
        (
            trimmed.starts_with('-'),
            "cannot start with \"-\" — ssh would read it as an option".to_string(),
        ),
        (
            url_scheme(trimmed) && !trimmed.to_ascii_lowercase().starts_with("ssh://"),
            "must be an SSH destination like user@host, not a URL".to_string(),
        ),
        (
            trimmed == LOCAL_PROFILE,
            format!("cannot be \"{LOCAL_PROFILE}\" — that name is this machine"),
        ),
    ];
    rules
        .into_iter()
        .filter(|_| !trimmed.is_empty())
        .find_map(|(broken, why)| broken.then_some(why))
}

pub fn destination_problem<'a>(
    destination: &str,
    mut others: impl Iterator<Item = &'a Host>,
) -> Option<String> {
    let trimmed = destination.trim();
    match (trimmed.is_empty(), validate_destination(trimmed)) {
        (true, _) => None,
        (false, Some(why)) => Some(format!("Destination {why}.")),
        (false, None) => others
            .any(|h| h.destination == trimmed)
            .then(|| "Another server already uses this destination.".to_string()),
    }
}

pub fn not_saved(host: &Host) -> String {
    match (host.label.as_str(), host.destination.as_str()) {
        ("", "") => String::new(),
        (label, "") => format!("Not saved: {label}."),
        (label, destination) if label == destination => format!("Not saved: {destination}."),
        (label, destination) => format!("Not saved: {label} ({destination})."),
    }
}

pub fn rebuilt(damaged_copy: Option<&Path>, restored: bool) -> Option<(String, String)> {
    let title = match (damaged_copy, restored) {
        (Some(_), _) => "hosts.json was damaged.",
        (None, true) => "hosts.json was missing.",
        (None, false) => return None,
    };
    let list = restored.then(|| {
        "The list was put back as this window last read it, without what other windows changed since."
            .to_string()
    });
    let copy = damaged_copy.map(|at| format!("The damaged file is at {}.", at.display()));
    let body: Vec<String> = list.into_iter().chain(copy).collect();
    Some((title.to_string(), body.join(" ")))
}

/// A blank label becomes the destination: the backend names a host by its label in every error.
pub fn to_host(destination: &str, label: &str) -> Host {
    let destination = destination.trim().to_string();
    let label = match label.trim() {
        "" => destination.clone(),
        l => l.to_string(),
    };
    Host { destination, label }
}

pub fn host_name(host: &Host) -> &str {
    if host.label.is_empty() {
        &host.destination
    } else {
        &host.label
    }
}

/// One test of a host this session, keyed by destination.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub ok: bool,
    pub code: Option<String>,
    pub short: String,
    pub detail: Option<String>,
    pub remedy: Option<String>,
    pub release: Option<String>,
}

impl Check {
    pub fn passed(release: Option<String>) -> Self {
        Self {
            ok: true,
            code: None,
            short: String::new(),
            detail: None,
            remedy: None,
            release,
        }
    }

    pub fn failed(error: Option<&UiError>) -> Self {
        let code = error.map(|e| e.code.clone());
        Self {
            ok: false,
            short: short_failure(code.as_deref()).to_string(),
            detail: Some(
                error
                    .map(|e| e.message.clone())
                    .unwrap_or_else(|| "Could not connect.".into()),
            ),
            remedy: error.and_then(|e| e.remedy.clone()),
            code,
            release: None,
        }
    }
}

/// `ConnectionStatus` as the hosts surfaces read it.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkState {
    Connected,
    /// Never established this launch.
    Failed,
    Lost,
}

#[derive(Clone, Debug)]
pub struct Link {
    pub state: LinkState,
    /// `None` for a server on this machine.
    pub host: Option<Host>,
    /// Set when attached to another profile's server on this machine.
    pub local_name: Option<String>,
    pub local_path: Option<PathBuf>,
    pub release: Option<String>,
    pub outdated: bool,
    pub error: Option<UiError>,
    /// While lost: the last retry met a changed host key.
    pub key_changed: Option<UiError>,
}

pub fn local_profile_label(dir: &Path) -> String {
    let known = dir.file_name().and_then(|n| n.to_str()).and_then(|name| {
        if name == APP_IDENTIFIER {
            Some("Hyprlayer".to_string())
        } else {
            name.strip_prefix(APP_IDENTIFIER)
                .and_then(|rest| rest.strip_prefix('.'))
                .filter(|suffix| !suffix.is_empty())
                .map(|suffix| format!("Hyprlayer ({suffix})"))
        }
    });
    known.unwrap_or_else(|| {
        match std::env::home_dir().and_then(|h| dir.strip_prefix(h).ok().map(Path::to_path_buf)) {
            Some(rel) if !rel.as_os_str().is_empty() => format!("~/{}", rel.display()),
            Some(_) => "~".to_string(),
            None => dir.display().to_string(),
        }
    })
}

impl Link {
    /// `connectionName`: `None` for this app's own local server.
    pub fn name(&self) -> Option<String> {
        match &self.host {
            Some(host) => Some(host_name(host).to_string()),
            None => self.local_name.clone(),
        }
    }

    pub fn dialog_name(&self) -> Option<String> {
        match (&self.host, &self.local_path) {
            (Some(host), _) => Some(host_name(host).to_string()),
            (None, Some(dir)) => Some(local_profile_label(dir)),
            (None, None) => None,
        }
    }

    pub fn where_(&self) -> String {
        self.dialog_name().unwrap_or_else(|| "this machine".into())
    }

    pub fn code(&self) -> Option<&str> {
        self.error.as_ref().map(|e| e.code.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    Ok,
    Unreachable,
    Unknown,
}

#[derive(Clone, Debug)]
pub struct ServerRow {
    /// `LOCAL_PROFILE` for this machine, else the destination.
    pub key: String,
    pub host: Option<Host>,
    pub name: String,
    pub is_default: bool,
    pub is_connected: bool,
    pub state: RowState,
    pub release: Option<String>,
    pub failure_code: Option<String>,
}

/// An active destination naming no listed host counts as none (`hosts::target`).
pub fn active(file: &HostsFile) -> Option<&str> {
    let active = file.active.as_deref()?;
    file.hosts
        .iter()
        .any(|h| h.destination == active)
        .then_some(active)
}

pub fn servers_headline(rows: &[ServerRow]) -> String {
    let total = rows.len();
    let s = if total == 1 { "" } else { "s" };
    let unreachable = rows
        .iter()
        .filter(|r| r.state == RowState::Unreachable)
        .count();
    match unreachable {
        0 => format!("{total} server{s}"),
        n => format!("{total} server{s} · {n} unreachable"),
    }
}

pub fn server_rows(
    file: &HostsFile,
    link: Option<&Link>,
    checks: &HashMap<String, Check>,
) -> Vec<ServerRow> {
    let active = active(file);
    let connected_key = link.map(|l| {
        l.host
            .as_ref()
            .map_or(LOCAL_PROFILE.to_string(), |h| h.destination.clone())
    });
    let row = |host: Option<&Host>| {
        let key = host.map_or(LOCAL_PROFILE.to_string(), |h| h.destination.clone());
        let is_connected = connected_key.as_deref() == Some(key.as_str());
        // The live connection outranks any test of the host it is connected to.
        let (state, release, failure_code) = match (is_connected, link) {
            (true, Some(link)) if link.state == LinkState::Connected => {
                (RowState::Ok, link.release.clone(), None)
            }
            (true, Some(link)) => (RowState::Unreachable, None, link.code().map(str::to_string)),
            _ => match host.and_then(|h| checks.get(&h.destination)) {
                Some(check) if check.ok => (RowState::Ok, check.release.clone(), None),
                Some(check) => (RowState::Unreachable, None, check.code.clone()),
                None => (RowState::Unknown, None, None),
            },
        };
        ServerRow {
            name: host.map_or("This machine".to_string(), |h| host_name(h).to_string()),
            is_default: host.map(|h| h.destination.as_str()) == active,
            host: host.cloned(),
            is_connected,
            state,
            release,
            failure_code,
            key,
        }
    };
    std::iter::once(row(None))
        .chain(file.hosts.iter().map(|h| row(Some(h))))
        .collect()
}
