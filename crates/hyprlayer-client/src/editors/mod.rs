use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::ssh::Ssh;

mod legacy;
mod remote_ssh;

pub use legacy::resolve_saved;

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
        extensions: Option<(&'static str, &'static [&'static str])>,
    },
}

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
            extensions: Some((
                ".cursor/extensions",
                &["anysphere.remote-ssh", "ms-vscode-remote.remote-ssh"],
            )),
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
            extensions: Some((".vscode/extensions", &["ms-vscode-remote.remote-ssh"])),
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
            extensions: None,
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
            .filter(|(target, _)| app(&target.id).is_some_and(|app| app.remote.installed(home)))
            .collect(),
    )
}

pub async fn reaching(
    found: Vec<EditorTarget>,
    destination: &SshDestination,
    ssh: &Ssh,
) -> Vec<EditorTarget> {
    let by_flag = found.iter().any(|target| opens(target, Opens::ByFlag))
        && destination.opens_by_flag(ssh).await;
    found
        .into_iter()
        .filter(|target| opens(target, Opens::ByUrl) || (by_flag && opens(target, Opens::ByFlag)))
        .collect()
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
        Remote::Flag { .. } => vec![
            "--remote".to_string(),
            format!(
                "ssh-remote+{}",
                destination.authority().ok_or_else(unsupported)?
            ),
            // WHY: without it VS Code opens a last name with a dot in it as a file.
            format!("{}/", path.trim_end_matches('/')),
        ],
    };
    platform::launch_remote(open_with, app, &args)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshDestination {
    user: Option<String>,
    host: String,
    port: Option<u16>,
}

impl SshDestination {
    pub fn parse(destination: &str) -> Option<Self> {
        if destination.starts_with('-') || destination.chars().any(char::is_whitespace) {
            return None;
        }
        let url = destination
            .get(..6)
            .filter(|scheme| scheme.eq_ignore_ascii_case("ssh://"))
            .map(|_| &destination[6..]);
        let rest = url.map_or(destination, |rest| rest.strip_suffix('/').unwrap_or(rest));
        let (user, at) = match rest.rsplit_once('@') {
            Some((user, at)) => (Some(user), at),
            None => (None, rest),
        };
        let (host, port) = match url {
            Some(_) => split_port(at)?,
            None => (at, None),
        };
        let user_ok = user.is_none_or(|u| {
            !u.is_empty() && !u.starts_with('-') && !u.contains(['/', '@', '?', '#'])
        });
        let host_ok = !host.is_empty()
            && !host.starts_with('-')
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'));
        (user_ok && host_ok).then(|| Self {
            user: user.map(str::to_string),
            host: host.to_string(),
            port,
        })
    }

    fn display(&self) -> String {
        let user = self
            .user
            .as_ref()
            .map(|u| format!("{u}@"))
            .unwrap_or_default();
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        format!("{user}{}{port}", self.host)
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

    // WHY: Remote-SSH parses `[user@]host[:port]` after splitting on `+` and refuses some
    // punctuation in a user; an IPv6 host is untested there.
    fn authority(&self) -> Option<String> {
        let user_ok = self
            .user
            .iter()
            .flat_map(|user| user.chars())
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        (user_ok && !self.host.contains(':')).then(|| self.display())
    }

    async fn opens_by_flag(&self, ssh: &Ssh) -> bool {
        match self.authority() {
            Some(authority) => remote_ssh::agrees(self, &authority, ssh).await,
            None => false,
        }
    }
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
        port => Some((host, Some(port.parse().ok()?))),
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

impl Remote {
    // WHY: an extension dir that can't be read says nothing, so only one that lacks the
    // extension leaves the editor out.
    fn installed(self, home: Option<&Path>) -> bool {
        match self {
            Remote::None => false,
            Remote::Url
            | Remote::Flag {
                extensions: None, ..
            } => true,
            Remote::Flag {
                extensions: Some((dir, ids)),
                ..
            } => home
                .and_then(|home| std::fs::read_dir(home.join(dir)).ok())
                .is_none_or(|mut entries| {
                    entries.any(|entry| {
                        entry.is_ok_and(|entry| {
                            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                            ids.iter().any(|id| versioned(&name, id))
                        })
                    })
                }),
        }
    }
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

fn file_manager_name() -> &'static str {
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
