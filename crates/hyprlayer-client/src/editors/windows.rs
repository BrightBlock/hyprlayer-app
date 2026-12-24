use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows_registry::{CURRENT_USER, Key, LOCAL_MACHINE};

use super::{App, EditorKind, Found, Registry};

const APP_PATHS: &str = r"Microsoft\Windows\CurrentVersion\App Paths";
const UNINSTALL: &str = r"Microsoft\Windows\CurrentVersion\Uninstall";

pub fn system(_home: Option<PathBuf>) -> Registry {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let program_files = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]
        .into_iter()
        .filter_map(|var| std::env::var_os(var).map(PathBuf::from));
    Registry {
        software_keys: [
            r"HKCU\Software",
            r"HKLM\Software",
            r"HKLM\Software\WOW6432Node",
        ]
        .map(String::from)
        .to_vec(),
        install_roots: local
            .iter()
            .flat_map(|l| [l.join("Programs"), l.clone()])
            .chain(program_files)
            .collect(),
        ..Registry::default()
    }
}

struct Installed {
    name: String,
    location: Option<String>,
    icon: Option<String>,
}

pub struct Index<'a> {
    registry: &'a Registry,
    software: Vec<Key>,
    installed: Vec<Installed>,
}

pub fn index(registry: &Registry) -> Index<'_> {
    let software: Vec<Key> = registry
        .software_keys
        .iter()
        .filter_map(|path| open(registry, path))
        .collect();
    let installed = software
        .iter()
        .filter_map(|software| software.open(UNINSTALL).ok())
        .flat_map(|uninstall| {
            let names: Vec<String> = uninstall.keys().map(|k| k.collect()).unwrap_or_default();
            names
                .into_iter()
                .filter_map(|name| uninstall.open(name).ok())
                .filter_map(|key| {
                    Some(Installed {
                        name: key.get_string("DisplayName").ok()?,
                        location: key.get_string("InstallLocation").ok(),
                        icon: key.get_string("DisplayIcon").ok(),
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect();
    Index {
        registry,
        software,
        installed,
    }
}

pub fn find(index: &Index, app: &App) -> Option<Found> {
    if matches!(app.kind, EditorKind::Terminal) {
        return None;
    }
    let registry = index.registry;
    app_paths(index, app)
        .or_else(|| uninstalled(index, app))
        .or_else(|| known_path(registry, app))
        .or_else(|| on_path(registry, app))
        .map(|exe| Found {
            open_with: exe.to_string_lossy().into_owned(),
            bundle: None,
            icon: None,
        })
}

pub fn own_extensions(_open_with: &str, _home: &Path) -> Option<PathBuf> {
    None
}

pub fn launch_remote(open_with: &str, _app: &App, args: &[String]) -> Result<Command, String> {
    let mut command = Command::new(open_with);
    command.args(args);
    Ok(command)
}

pub fn launch(open_with: &str, target: &str) -> Result<Command, String> {
    let mut command = Command::new(open_with);
    command.arg(target);
    Ok(command)
}

fn open(registry: &Registry, path: &str) -> Option<Key> {
    let (hive, rest) = path.split_once('\\')?;
    match hive {
        "HKCU" => CURRENT_USER.open(rest).ok(),
        "HKLM" => LOCAL_MACHINE.open(rest).ok(),
        "HIVE" => app_hive(registry.hive.as_deref()?)?.open(rest).ok(),
        _ => None,
    }
}

fn app_hive(file: &Path) -> Option<Key> {
    use windows_sys::Win32::System::Registry::{KEY_READ, RegLoadAppKeyW};
    let wide: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let mut key = std::ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated and outlives the call, and on success `key` is an open
    // handle that the returned `Key` owns and closes.
    let status = unsafe { RegLoadAppKeyW(wide.as_ptr(), &mut key, KEY_READ, 0, 0) };
    // SAFETY: as above.
    (status == 0).then(|| unsafe { Key::from_raw(key) })
}

fn exe_name(rel: &str) -> &str {
    rel.rsplit('\\').next().unwrap_or(rel)
}

// WHY: an App Paths key is named for its exe alone, and a fork registers `chrome.exe` too, so the
// path must end in the app's own install folder.
fn app_paths(index: &Index, app: &App) -> Option<PathBuf> {
    index.software.iter().find_map(|software| {
        app.windows_paths.iter().find_map(|rel| {
            let key = software
                .open(format!(r"{APP_PATHS}\{}", exe_name(rel)))
                .ok()?;
            let exe = clean(&key.get_string("").ok()?);
            (ends_with(&exe, rel) && exe.is_file()).then_some(exe)
        })
    })
}

fn uninstalled(index: &Index, app: &App) -> Option<PathBuf> {
    index
        .installed
        .iter()
        .filter(|i| app.windows_names.contains(&display_name(&i.name)))
        .find_map(|installed| {
            app.windows_paths
                .iter()
                .map(|rel| exe_name(rel))
                .find_map(|exe| {
                    let from_icon = installed
                        .icon
                        .as_deref()
                        .map(clean)
                        .filter(|icon| icon.is_absolute() && file_name_is(icon, exe));
                    let from_location = installed
                        .location
                        .as_deref()
                        .map(clean)
                        .filter(|location| location.is_absolute())
                        .map(|location| location.join(exe));
                    from_icon
                        .into_iter()
                        .chain(from_location)
                        .find(|p| p.is_file())
                })
        })
}

fn known_path(registry: &Registry, app: &App) -> Option<PathBuf> {
    app.windows_paths.iter().find_map(|rel| {
        registry
            .install_roots
            .iter()
            .map(|root| root.join(rel))
            .find(|exe| exe.is_file())
    })
}

fn on_path(registry: &Registry, app: &App) -> Option<PathBuf> {
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    app.bins.iter().find_map(|bin| {
        registry
            .path
            .iter()
            .find_map(|dir| {
                exts.split(';')
                    .filter(|ext| !ext.is_empty())
                    .map(|ext| dir.join(format!("{bin}{ext}")))
                    .find(|p| p.is_file())
            })
            .map(|hit| behind_script(app, &hit).unwrap_or(hit))
    })
}

// WHY: a script needs a console host and refuses a newline in an argument, so prefer the exe above it.
fn behind_script(app: &App, hit: &Path) -> Option<PathBuf> {
    let script = hit
        .extension()
        .is_some_and(|ext| ["cmd", "bat"].iter().any(|s| ext.eq_ignore_ascii_case(s)));
    hit.ancestors()
        .skip(2)
        .take(if script { 3 } else { 0 })
        .find_map(|dir| {
            app.windows_paths
                .iter()
                .map(|rel| dir.join(exe_name(rel)))
                .find(|exe| exe.is_file())
        })
}

// WHY: `Microsoft Visual Studio Code (User)` and `Mozilla Firefox (x64 en-US)` name their app first.
fn display_name(name: &str) -> &str {
    let name = name.trim();
    name.strip_suffix(')')
        .and_then(|n| n.rsplit_once(" ("))
        .map_or(name, |(app, _)| app)
}

fn clean(raw: &str) -> PathBuf {
    let raw = raw.trim();
    let unindexed = raw
        .rsplit_once(',')
        .filter(|(_, index)| index.trim().parse::<i32>().is_ok())
        .map_or(raw, |(path, _)| path);
    PathBuf::from(expand_vars(unindexed.trim().trim_matches('"')))
}

fn expand_vars(raw: &str) -> String {
    let parts: Vec<&str> = raw.split('%').collect();
    parts
        .iter()
        .enumerate()
        .map(|(i, part)| match (i % 2, std::env::var(part)) {
            (1, Ok(value)) if i + 1 < parts.len() => value,
            (1, _) if i + 1 < parts.len() => format!("%{part}%"),
            (1, _) => format!("%{part}"),
            _ => part.to_string(),
        })
        .collect()
}

fn ends_with(path: &Path, rel: &str) -> bool {
    let path = path
        .to_string_lossy()
        .to_ascii_lowercase()
        .replace('/', "\\");
    path.ends_with(&format!("\\{}", rel.to_ascii_lowercase()))
}

fn file_name_is(path: &Path, exe: &str) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(exe))
}
