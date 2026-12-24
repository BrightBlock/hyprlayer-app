use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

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
}

impl Registry {
    pub fn system() -> Self {
        let path = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        Self {
            path,
            ..platform::system(std::env::home_dir())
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
