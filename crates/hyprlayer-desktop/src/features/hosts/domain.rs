//! `lib/domain/hosts.ts`, `failures.ts` and `serverInstall.ts`: destinations, server rows and the
//! words a failure code gets.

use std::collections::HashMap;

use hyprlayer_client::hosts::{Host, HostsFile, LOCAL_PROFILE};
use hyprlayer_client::provision::ProvisionStep;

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
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

pub fn validate_destination(destination: &str) -> Option<String> {
    let trimmed = destination.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Some("cannot contain spaces".into());
    }
    if trimmed.starts_with('-') {
        return Some("cannot start with \"-\" — ssh would read it as an option".into());
    }
    if url_scheme(trimmed) && !trimmed.to_ascii_lowercase().starts_with("ssh://") {
        return Some("must be an SSH destination like user@host, not a URL".into());
    }
    if trimmed == LOCAL_PROFILE {
        return Some(format!(
            "cannot be \"{LOCAL_PROFILE}\" — that name is this machine"
        ));
    }
    None
}

/// Per row, the destination's problem.
pub fn validate_host_list(rows: &[(String, String)]) -> HashMap<usize, String> {
    let mut errors = HashMap::new();
    let mut seen = HashMap::new();
    for (i, (_, destination)) in rows.iter().enumerate() {
        let destination = destination.trim();
        if destination.is_empty() {
            errors.insert(i, "SSH destination required.".to_string());
            continue;
        }
        if let Some(why) = validate_destination(destination) {
            errors.insert(i, format!("Destination {why}."));
            continue;
        }
        if seen.contains_key(destination) {
            errors.insert(i, "Already used by another host.".to_string());
        } else {
            seen.insert(destination.to_string(), i);
        }
    }
    errors
}

/// The Servers page's check: `None` for a blank destination.
pub fn destination_problem(destination: &str, hosts: &[Host], own: Option<&str>) -> Option<String> {
    let trimmed = destination.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(why) = validate_destination(trimmed) {
        return Some(format!("Destination {why}."));
    }
    hosts
        .iter()
        .any(|h| h.destination == trimmed && Some(h.destination.as_str()) != own)
        .then(|| "Another server already uses this destination.".to_string())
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
    pub release: Option<String>,
    pub outdated: bool,
    pub error: Option<UiError>,
    /// While lost: the last retry met a changed host key.
    pub key_changed: Option<UiError>,
}

impl Link {
    /// `connectionName`: `None` for this app's own local server.
    pub fn name(&self) -> Option<String> {
        match &self.host {
            Some(host) => Some(host_name(host).to_string()),
            None => self.local_name.clone(),
        }
    }

    pub fn where_(&self) -> String {
        self.name().unwrap_or_else(|| "this machine".into())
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
        let mut row = ServerRow {
            name: host.map_or("This machine".to_string(), |h| host_name(h).to_string()),
            is_default: host.map(|h| h.destination.as_str()) == active,
            host: host.cloned(),
            is_connected,
            state: RowState::Unknown,
            release: None,
            failure_code: None,
            key,
        };
        match (is_connected, link) {
            (true, Some(link)) if link.state == LinkState::Connected => {
                row.state = RowState::Ok;
                row.release = link.release.clone();
            }
            (true, Some(link)) => {
                row.state = RowState::Unreachable;
                row.failure_code = link.code().map(str::to_string);
            }
            _ => match host.and_then(|h| checks.get(&h.destination)) {
                Some(check) if check.ok => {
                    row.state = RowState::Ok;
                    row.release = check.release.clone();
                }
                Some(check) => {
                    row.state = RowState::Unreachable;
                    row.failure_code = check.code.clone();
                }
                None => {}
            },
        }
        row
    };
    std::iter::once(row(None))
        .chain(file.hosts.iter().map(|h| row(Some(h))))
        .collect()
}
