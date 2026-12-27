use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::ssh::{RESOLVE_TIMEOUT, Ssh};

mod legacy;
mod remote_ssh;

pub use legacy::resolve_saved;
use remote_ssh::{Extension, Reading};

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;
#[cfg(not(any(target_os = "macos", windows)))]
#[path = "xdg.rs"]
mod platform;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditorKind {
    Files,
    Editor,
    Terminal,
    Browser,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorTarget {
    pub id: String,
    pub name: String,
    pub kind: EditorKind,
    pub open_with: Option<String>,
    pub icon_data_url: Option<String>,
}
#[derive(Clone, Debug, Default)]
pub struct Registry {
    pub launch_services: bool,
    pub app_dirs: Vec<PathBuf>,
    pub data_dirs: Vec<PathBuf>,
    pub software_keys: Vec<String>,
    pub hive: Option<PathBuf>,
    pub install_roots: Vec<PathBuf>,
    pub path: Vec<PathBuf>,
    pub home: Option<PathBuf>,
}

impl Registry {
    pub fn system() -> Self {
        let path = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        let home = std::env::home_dir();
        Self {
            path,
            home: home.clone(),
            ..platform::system(home)
        }
    }
}

struct Found {
    open_with: String,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    bundle: Option<PathBuf>,
    icon: Option<String>,
}

struct App {
    id: &'static str,
    name: &'static str,
    kind: EditorKind,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    bundle_ids: &'static [&'static str],
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    macos_app: &'static str,
    #[cfg_attr(any(target_os = "macos", windows), allow(dead_code))]
    desktop_ids: &'static [&'static str],
    #[cfg_attr(not(windows), allow(dead_code))]
    windows_names: &'static [&'static str],
    #[cfg_attr(not(windows), allow(dead_code))]
    windows_paths: &'static [&'static str],
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    bins: &'static [&'static str],
    remote: Remote,
}

#[derive(Clone, Copy)]
enum Remote {
    None,
    Url,
    Flag {
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        clis: &'static [&'static str],
        extensions: Extensions,
    },
}

#[derive(Clone, Copy)]
enum Extensions {
    BuiltIn(Extension),
    In(&'static str, &'static [(&'static str, Extension)]),
}

const MICROSOFT: (&str, Extension) = ("ms-vscode-remote.remote-ssh", Extension::Microsoft);

const NONE: &[&str] = &[];

const APPS: &[App] = &[
    App {
        id: "cursor",
        name: "Cursor",
        kind: EditorKind::Editor,
        bundle_ids: &["com.todesktop.230313mzl4w4u92"],
        macos_app: "Cursor",
        desktop_ids: &["cursor", "co.anysphere.cursor", "cursor_cursor"],
        windows_names: &["Cursor"],
        windows_paths: &["cursor\\Cursor.exe"],
        bins: &["cursor"],
        remote: Remote::Flag {
            clis: &["cursor", "code"],
            extensions: Extensions::In(
                ".cursor/extensions",
                &[("anysphere.remote-ssh", Extension::Cursor), MICROSOFT],
            ),
        },
    },
    App {
        id: "vscode",
        name: "VS Code",
        kind: EditorKind::Editor,
        bundle_ids: &["com.microsoft.VSCode"],
        macos_app: "Visual Studio Code",
        desktop_ids: &[
            "com.microsoft.VSCode",
            "code",
            "com.visualstudio.code",
            "code_code",
            "visual-studio-code",
        ],
        windows_names: &["Microsoft Visual Studio Code"],
        windows_paths: &["Microsoft VS Code\\Code.exe"],
        bins: &["code"],
        remote: Remote::Flag {
            clis: &["code"],
            extensions: Extensions::In(".vscode/extensions", &[MICROSOFT]),
        },
    },
    App {
        id: "vscode-insiders",
        name: "VS Code Insiders",
        kind: EditorKind::Editor,
        bundle_ids: &["com.microsoft.VSCodeInsiders"],
        macos_app: "Visual Studio Code - Insiders",
        desktop_ids: &[
            "code-insiders",
            "com.visualstudio.code.insiders",
            "code-insiders_code-insiders",
        ],
        windows_names: &["Microsoft Visual Studio Code - Insiders"],
        windows_paths: &["Microsoft VS Code Insiders\\Code - Insiders.exe"],
        bins: &["code-insiders"],
        remote: Remote::None,
    },
    App {
        id: "code-oss",
        name: "Code - OSS",
        kind: EditorKind::Editor,
        bundle_ids: &["com.visualstudio.code.oss"],
        macos_app: "Code - OSS",
        desktop_ids: &["code-oss", "com.visualstudio.code-oss"],
        windows_names: NONE,
        windows_paths: NONE,
        bins: &["code-oss"],
        remote: Remote::None,
    },
    App {
        id: "vscodium",
        name: "VSCodium",
        kind: EditorKind::Editor,
        bundle_ids: &["com.vscodium"],
        macos_app: "VSCodium",
        desktop_ids: &["codium", "com.vscodium.codium", "codium_codium", "vscodium"],
        windows_names: &["VSCodium"],
        windows_paths: &["VSCodium\\VSCodium.exe"],
        bins: &["codium"],
        remote: Remote::None,
    },
    App {
        id: "windsurf",
        name: "Windsurf",
        kind: EditorKind::Editor,
        bundle_ids: &["com.exafunction.windsurf"],
        macos_app: "Windsurf",
        desktop_ids: &["windsurf"],
        windows_names: &["Windsurf"],
        windows_paths: &["Windsurf\\Windsurf.exe"],
        bins: &["windsurf"],
        remote: Remote::Flag {
            clis: &["windsurf", "devin-desktop", "code"],
            extensions: Extensions::BuiltIn(Extension::Windsurf),
        },
    },
    App {
        id: "zed",
        name: "Zed",
        kind: EditorKind::Editor,
        bundle_ids: &["dev.zed.Zed", "dev.zed.Zed-Preview"],
        macos_app: "Zed",
        desktop_ids: &["dev.zed.Zed", "zed", "dev.zed.Zed-Preview"],
        windows_names: &["Zed"],
        windows_paths: &["Zed\\Zed.exe"],
        bins: &["zeditor", "zed"],
        remote: Remote::Url,
    },
    App {
        id: "sublime",
        name: "Sublime Text",
        kind: EditorKind::Editor,
        bundle_ids: &["com.sublimetext.4", "com.sublimetext.3"],
        macos_app: "Sublime Text",
        desktop_ids: &["sublime_text", "com.sublimetext.three", "sublime-text"],
        windows_names: &["Sublime Text", "Sublime Text 4", "Sublime Text 3"],
        windows_paths: &[
            "Sublime Text\\sublime_text.exe",
            "Sublime Text 3\\sublime_text.exe",
        ],
        bins: &["subl"],
        remote: Remote::None,
    },
    App {
        id: "ghostty",
        name: "Ghostty",
        kind: EditorKind::Terminal,
        bundle_ids: &["com.mitchellh.ghostty"],
        macos_app: "Ghostty",
        desktop_ids: &["com.mitchellh.ghostty", "ghostty"],
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "iterm",
        name: "iTerm",
        kind: EditorKind::Terminal,
        bundle_ids: &["com.googlecode.iterm2"],
        macos_app: "iTerm",
        desktop_ids: NONE,
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "warp",
        name: "Warp",
        kind: EditorKind::Terminal,
        bundle_ids: &["dev.warp.Warp-Stable"],
        macos_app: "Warp",
        desktop_ids: &["dev.warp.Warp"],
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "wezterm",
        name: "WezTerm",
        kind: EditorKind::Terminal,
        bundle_ids: &["com.github.wez.wezterm"],
        macos_app: "WezTerm",
        desktop_ids: &["org.wezfurlong.wezterm", "wezterm"],
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "kitty",
        name: "kitty",
        kind: EditorKind::Terminal,
        bundle_ids: &["net.kovidgoyal.kitty"],
        macos_app: "kitty",
        desktop_ids: &["kitty"],
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "alacritty",
        name: "Alacritty",
        kind: EditorKind::Terminal,
        bundle_ids: &["org.alacritty"],
        macos_app: "Alacritty",
        desktop_ids: &["Alacritty", "org.alacritty.Alacritty", "alacritty"],
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "foot",
        name: "foot",
        kind: EditorKind::Terminal,
        bundle_ids: NONE,
        macos_app: "",
        desktop_ids: &["foot"],
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "gnome-terminal",
        name: "GNOME Terminal",
        kind: EditorKind::Terminal,
        bundle_ids: NONE,
        macos_app: "",
        desktop_ids: &["org.gnome.Terminal"],
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "konsole",
        name: "Konsole",
        kind: EditorKind::Terminal,
        bundle_ids: NONE,
        macos_app: "",
        desktop_ids: &["org.kde.konsole"],
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "terminal",
        name: "Terminal",
        kind: EditorKind::Terminal,
        bundle_ids: &["com.apple.Terminal"],
        macos_app: "Terminal",
        desktop_ids: NONE,
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "chrome",
        name: "Google Chrome",
        kind: EditorKind::Browser,
        bundle_ids: &["com.google.Chrome"],
        macos_app: "Google Chrome",
        desktop_ids: &["com.google.Chrome", "google-chrome"],
        windows_names: &["Google Chrome"],
        windows_paths: &["Google\\Chrome\\Application\\chrome.exe"],
        bins: &["google-chrome-stable", "google-chrome"],
        remote: Remote::None,
    },
    App {
        id: "firefox",
        name: "Firefox",
        kind: EditorKind::Browser,
        bundle_ids: &["org.mozilla.firefox"],
        macos_app: "Firefox",
        desktop_ids: &["firefox", "org.mozilla.firefox", "firefox_firefox"],
        windows_names: &["Mozilla Firefox"],
        windows_paths: &["Mozilla Firefox\\firefox.exe"],
        bins: &["firefox"],
        remote: Remote::None,
    },
    App {
        id: "safari",
        name: "Safari",
        kind: EditorKind::Browser,
        bundle_ids: &["com.apple.Safari"],
        macos_app: "Safari",
        desktop_ids: NONE,
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "edge",
        name: "Microsoft Edge",
        kind: EditorKind::Browser,
        bundle_ids: &["com.microsoft.edgemac"],
        macos_app: "Microsoft Edge",
        desktop_ids: &["microsoft-edge", "com.microsoft.Edge"],
        windows_names: &["Microsoft Edge"],
        windows_paths: &["Microsoft\\Edge\\Application\\msedge.exe"],
        bins: &["microsoft-edge-stable", "microsoft-edge"],
        remote: Remote::None,
    },
    App {
        id: "brave",
        name: "Brave",
        kind: EditorKind::Browser,
        bundle_ids: &["com.brave.Browser"],
        macos_app: "Brave Browser",
        desktop_ids: &["brave-browser", "com.brave.Browser", "brave_brave"],
        windows_names: &["Brave"],
        windows_paths: &["BraveSoftware\\Brave-Browser\\Application\\brave.exe"],
        bins: &["brave-browser", "brave"],
        remote: Remote::None,
    },
    App {
        id: "arc",
        name: "Arc",
        kind: EditorKind::Browser,
        bundle_ids: &["company.thebrowser.Browser"],
        macos_app: "Arc",
        desktop_ids: NONE,
        windows_names: NONE,
        windows_paths: NONE,
        bins: NONE,
        remote: Remote::None,
    },
    App {
        id: "chromium",
        name: "Chromium",
        kind: EditorKind::Browser,
        bundle_ids: &[
            "org.chromium.Chromium",
            "io.ungoogled-software.ungoogled-chromium",
        ],
        macos_app: "Chromium",
        desktop_ids: &[
            "chromium",
            "org.chromium.Chromium",
            "chromium-browser",
            "chromium_chromium",
        ],
        windows_names: &["Chromium"],
        windows_paths: &["Chromium\\Application\\chrome.exe"],
        bins: &["chromium", "chromium-browser"],
        remote: Remote::None,
    },
    App {
        id: "zen",
        name: "Zen",
        kind: EditorKind::Browser,
        bundle_ids: &["app.zen-browser.zen"],
        macos_app: "Zen",
        desktop_ids: &["zen", "app.zen_browser.zen", "zen-browser"],
        windows_names: &["Zen Browser"],
        windows_paths: &["Zen Browser\\zen.exe"],
        bins: &["zen-browser", "zen"],
        remote: Remote::None,
    },
    App {
        id: "helium",
        name: "Helium",
        kind: EditorKind::Browser,
        bundle_ids: &["net.imput.helium"],
        macos_app: "Helium",
        desktop_ids: &["helium", "net.imput.helium", "helium-browser"],
        windows_names: &["Helium"],
        windows_paths: &[
            "imput\\Helium\\Application\\chrome.exe",
            "Helium\\Application\\chrome.exe",
            "Helium\\helium.exe",
        ],
        bins: &["helium", "helium-browser"],
        remote: Remote::None,
    },
];

pub fn detect(registry: &Registry) -> Vec<EditorTarget> {
    let files = (
        EditorTarget {
            id: "files".into(),
            name: file_manager_name().into(),
            kind: EditorKind::Files,
            open_with: None,
            icon_data_url: None,
        },
        None,
    );
    with_icons(
        std::iter::once(files)
            .chain(registered(registry, |kind| kind != EditorKind::Browser))
            .collect(),
    )
}

pub fn detect_browsers(registry: &Registry) -> Vec<EditorTarget> {
    with_icons(registered(registry, |kind| kind == EditorKind::Browser))
}
pub fn detect_remote(registry: &Registry) -> Vec<EditorTarget> {
    let home = registry.home.as_deref();
    with_icons(
        registered(registry, |kind| kind == EditorKind::Editor)
            .into_iter()
            .filter(|(target, _)| opens_by_url(target) || !extensions(target, home).is_empty())
            .collect(),
    )
}

pub async fn reaching(
    found: Vec<EditorTarget>,
    home: Option<PathBuf>,
    destination: &SshDestination,
    ssh: &Ssh,
) -> Vec<EditorTarget> {
    let by_url = found.iter().filter(|t| opens_by_url(t)).cloned().collect();
    if !found.iter().any(|t| opens(t, Opens::ByFlag)) || destination.host.contains(':') {
        return by_url;
    }
    let deadline = tokio::time::Instant::now() + RESOLVE_TIMEOUT;
    let Some(trace) = ssh.trace_config(&destination.login()).await else {
        return by_url;
    };
    let destination = destination.clone();
    // WHY: an Include can name a folder on a drive that is slow to list.
    let reading = tokio::task::spawn_blocking(move || {
        let reading = Reading::of(trace, deadline.into_std());
        let reaches = |target: &EditorTarget| {
            let extensions = extensions(target, home.as_deref());
            reading.as_ref().is_some_and(|reading| {
                !extensions.is_empty()
                    && extensions
                        .iter()
                        .all(|extension| reading.reaches(*extension, &destination))
            })
        };
        found
            .into_iter()
            .filter(|target| opens_by_url(target) || reaches(target))
            .collect()
    });
    match tokio::time::timeout_at(deadline, reading).await {
        Ok(Ok(reaching)) => reaching,
        _ => by_url,
    }
}

pub fn opens_by_url(target: &EditorTarget) -> bool {
    opens(target, Opens::ByUrl)
}

#[derive(PartialEq)]
enum Opens {
    ByUrl,
    ByFlag,
}

fn opens(target: &EditorTarget, how: Opens) -> bool {
    app(&target.id).is_some_and(|app| match app.remote {
        Remote::None => false,
        Remote::Url => how == Opens::ByUrl,
        Remote::Flag { .. } => how == Opens::ByFlag,
    })
}

pub fn launch_remote(
    target: &EditorTarget,
    destination: &SshDestination,
    path: &str,
) -> Result<Command, String> {
    let app = app(&target.id).ok_or_else(|| format!("{} can't open an SSH host", target.name))?;
    let open_with = target
        .open_with
        .as_deref()
        .ok_or_else(|| format!("{} has no program to run", target.name))?;
    if path.is_empty() || path.starts_with('-') {
        return Err(format!("{path:?} isn't a path {} can open", target.name));
    }
    let unsupported = || format!("{} can't open {}", target.name, destination.display());
    let args = match app.remote {
        Remote::None => return Err(unsupported()),
        Remote::Url => vec![destination.url(path)],
        Remote::Flag { extensions, .. } => vec![
            "--remote".to_string(),
            format!(
                "ssh-remote+{}",
                extensions
                    .known()
                    .iter()
                    .find_map(|(_, extension)| extension.authority(destination))
                    .ok_or_else(unsupported)?
            ),
            // WHY: without it VS Code opens a last name with a dot in it as a file.
            format!("{}/", path.trim_end_matches('/')),
        ],
    };
    platform::launch_remote(open_with, app, &args)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SshDestination {
    #[serde(rename = "hostName")]
    host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
}

impl SshDestination {
    pub fn parse(destination: &str) -> Option<Self> {
        if destination.starts_with('-') || destination.chars().any(char::is_whitespace) {
            return None;
        }
        let url = destination.strip_prefix("ssh://");
        let rest = url.map_or(destination, |rest| rest.strip_suffix('/').unwrap_or(rest));
        let (user, at) = match (url, rest.split_once('@'), rest.rsplit_once('@')) {
            (Some(_), Some((user, at)), _) => (Some(url_user(user)?), at),
            (None, _, Some((user, at))) => (Some(user.to_string()), at),
            _ => (None, rest),
        };
        let (host, port) = match url {
            // WHY: ssh drops one trailing dot from a URL's host, and only there.
            Some(_) => split_port(at).map(|(h, port)| (h.strip_suffix('.').unwrap_or(h), port))?,
            None => (at, None),
        };
        let user_ok = user
            .as_deref()
            .is_none_or(|u| !u.is_empty() && !u.starts_with('-') && !u.contains(char::is_control));
        let host_ok = !host.is_empty()
            && !host.starts_with('-')
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'));
        (user_ok && host_ok).then(|| Self {
            user,
            host: host.to_string(),
            port,
        })
    }

    fn login(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.clone(),
        }
    }

    fn display(&self) -> String {
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        format!("{}{port}", self.login())
    }

    fn url(&self, path: &str) -> String {
        let user = self
            .user
            .as_deref()
            .map(|u| format!("{}@", percent(u, b"")))
            .unwrap_or_default();
        let host = match self.host.contains(':') {
            true => format!("[{}]", self.host),
            false => self.host.clone(),
        };
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        let slash = if path.starts_with('/') { "" } else { "/" };
        format!("ssh://{user}{host}{port}{slash}{}", percent(path, b"/"))
    }
}

// WHY: ssh drops what follows a `;`, reads `+` as a space and `%xx` as a byte.
fn url_user(user: &str) -> Option<String> {
    let user = user.split_once(';').map_or(user, |(user, _)| user);
    let mut parts = user.split('%');
    let first = parts.next()?.replace('+', " ").into_bytes();
    let bytes = parts.try_fold(first, |mut bytes, part| {
        let hex = part.get(..2).filter(|hex| !hex.starts_with('+'))?;
        bytes.push(u8::from_str_radix(hex, 16).ok()?);
        bytes.extend(part[2..].replace('+', " ").bytes());
        Some(bytes)
    })?;
    String::from_utf8(bytes).ok()
}

fn split_port(at: &str) -> Option<(&str, Option<u16>)> {
    let (host, port) = match at.strip_prefix('[') {
        Some(bracketed) => {
            let (host, after) = bracketed.split_once(']')?;
            (
                host,
                after.strip_prefix(':').or(after.is_empty().then_some(""))?,
            )
        }
        None => at.rsplit_once(':').unwrap_or((at, "")),
    };
    match port {
        "" => Some((host, None)),
        port => Some((host, Some(port.parse().ok().filter(|port| *port != 0)?))),
    }
}

fn percent(text: &str, keep: &[u8]) -> String {
    text.bytes()
        .map(
            |b| match b.is_ascii_alphanumeric() || b"-._~".contains(&b) || keep.contains(&b) {
                true => char::from(b).to_string(),
                false => format!("%{b:02X}"),
            },
        )
        .collect()
}

fn app(id: &str) -> Option<&'static App> {
    APPS.iter().find(|app| app.id == id)
}

impl Extensions {
    fn known(self) -> Vec<(&'static str, Extension)> {
        match self {
            Extensions::BuiltIn(extension) => vec![("", extension)],
            Extensions::In(_, known) => known.to_vec(),
        }
    }
}

// WHY: an extension dir that can't be read says nothing, so any the editor may have counts.
fn extensions(target: &EditorTarget, home: Option<&Path>) -> Vec<Extension> {
    let Some(Remote::Flag { extensions, .. }) = app(&target.id).map(|app| app.remote) else {
        return Vec::new();
    };
    let dir = match extensions {
        Extensions::BuiltIn(_) => None,
        Extensions::In(dir, _) => home.map(|home| {
            target
                .open_with
                .as_deref()
                .and_then(|open_with| platform::own_extensions(open_with, home))
                .unwrap_or_else(|| home.join(dir))
        }),
    };
    let installed: Option<Vec<String>> = dir.and_then(|dir| {
        let entries = std::fs::read_dir(dir).ok()?;
        Some(
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().to_ascii_lowercase())
                .collect(),
        )
    });
    extensions
        .known()
        .into_iter()
        .filter(|(id, _)| {
            installed
                .as_ref()
                .is_none_or(|names| names.iter().any(|name| versioned(name, id)))
        })
        .map(|(_, extension)| extension)
        .collect()
}

fn versioned(name: &str, id: &str) -> bool {
    name.strip_prefix(id)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
}

pub fn launch(open_with: &str, target: &str) -> Result<Command, String> {
    let mut command = platform::launch(open_with, target)?;
    if Path::new(target).is_dir() {
        command.current_dir(target);
    }
    Ok(command)
}

fn registered(
    registry: &Registry,
    keep: impl Fn(EditorKind) -> bool,
) -> Vec<(EditorTarget, Option<PathBuf>)> {
    let index = platform::index(registry);
    APPS.iter()
        .filter(|app| keep(app.kind))
        .filter_map(|app| {
            let found = platform::find(&index, app)?;
            Some((
                EditorTarget {
                    id: app.id.into(),
                    name: app.name.into(),
                    kind: app.kind,
                    open_with: Some(found.open_with),
                    icon_data_url: found.icon,
                },
                found.bundle,
            ))
        })
        .collect()
}

fn with_icons(entries: Vec<(EditorTarget, Option<PathBuf>)>) -> Vec<EditorTarget> {
    #[cfg(target_os = "macos")]
    let entries = {
        let mut entries = entries;
        let icons: Vec<Option<String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = entries
                .iter()
                .map(|(_, app_path)| {
                    let app_path = app_path.clone();
                    scope.spawn(move || app_path.as_deref().and_then(platform::icon_data_url))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().ok().flatten())
                .collect()
        });
        for (entry, icon) in entries.iter_mut().zip(icons) {
            entry.0.icon_data_url = icon;
        }
        entries
    };

    entries.into_iter().map(|(target, _)| target).collect()
}

pub fn browser_name(saved: &str) -> String {
    let trimmed = saved.trim();
    if trimmed.is_empty() {
        return "System default".into();
    }
    let normalized = trimmed.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let tail = normalized
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(trimmed);
    let stem = strip_app_suffix(tail);
    let browsers = || APPS.iter().filter(|app| app.kind == EditorKind::Browser);
    let known = browsers()
        .find(|app| matches_browser_specific(app, trimmed, &lower, stem))
        .or_else(|| browsers().find(|app| matches_browser_general(app, trimmed, stem)));
    known
        .map(|app| app.name)
        .or_else(|| (!stem.is_empty()).then_some(stem))
        .unwrap_or(trimmed)
        .into()
}

pub fn browser_label(saved: &str) -> String {
    let trimmed = saved.trim();
    if trimmed.is_empty() {
        return "System default".into();
    }
    format!("{} (not installed)", browser_name(trimmed))
}

fn strip_app_suffix(name: &str) -> &str {
    [".app", ".exe", ".desktop"]
        .into_iter()
        .find_map(|suffix| {
            name.len()
                .checked_sub(suffix.len())
                .filter(|&at| {
                    name.get(at..)
                        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
                })
                .and_then(|at| name.get(..at))
        })
        .unwrap_or(name)
}

fn matches_browser_specific(app: &App, saved: &str, lower_path: &str, stem: &str) -> bool {
    let eq = |candidate: &str| {
        candidate.eq_ignore_ascii_case(saved) || candidate.eq_ignore_ascii_case(stem)
    };
    app.windows_paths.iter().any(|rel| {
        let rel = rel.replace('\\', "/").to_ascii_lowercase();
        lower_path.ends_with(&rel)
    }) || app.bundle_ids.iter().any(|id| eq(id))
        || app.desktop_ids.iter().any(|id| eq(id))
}

fn matches_browser_general(app: &App, saved: &str, stem: &str) -> bool {
    let eq = |candidate: &str| {
        candidate.eq_ignore_ascii_case(saved) || candidate.eq_ignore_ascii_case(stem)
    };
    eq(app.id)
        || eq(app.name)
        || eq(app.macos_app)
        || app.bins.iter().any(|bin| eq(bin))
        || app.windows_names.iter().any(|name| eq(name))
}

pub fn file_manager_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Finder"
    }
    #[cfg(target_os = "windows")]
    {
        "Explorer"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "Files"
    }
}

pub fn open_in_file_manager_label() -> &'static str {
    match file_manager_name() {
        "Finder" => "Open in Finder",
        "Explorer" => "Open in Explorer",
        _ => "Open in Files",
    }
}

pub fn reveal_in_file_manager_label() -> &'static str {
    match file_manager_name() {
        "Finder" => "Reveal in Finder",
        "Explorer" => "Reveal in Explorer",
        _ => "Reveal in Files",
    }
}
