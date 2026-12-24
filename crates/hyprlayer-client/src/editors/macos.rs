use std::path::{Path, PathBuf};
use std::process::Command;

use objc2_app_kit::NSWorkspace;
use objc2_foundation::NSString;

use super::{App, Found, Registry, Remote};

pub fn system(home: Option<PathBuf>) -> Registry {
    let roots = [
        "/Applications",
        "/Applications/Utilities",
        "/System/Applications",
        "/System/Applications/Utilities",
    ];
    Registry {
        launch_services: true,
        app_dirs: roots
            .into_iter()
            .map(PathBuf::from)
            .chain(home.map(|h| h.join("Applications")))
            .collect(),
        ..Registry::default()
    }
}

pub struct Index<'a>(&'a Registry);

pub fn index(registry: &Registry) -> Index<'_> {
    Index(registry)
}

pub fn find(index: &Index, app: &App) -> Option<Found> {
    let registry = index.0;
    let bundle = registry
        .launch_services
        .then(|| app.bundle_ids.iter().find_map(|id| launch_services(id)))
        .flatten()
        .or_else(|| scan(app, &registry.app_dirs))?;
    Some(Found {
        open_with: bundle.to_string_lossy().into_owned(),
        bundle: Some(bundle),
        icon: None,
    })
}

pub fn launch(open_with: &str, target: &str) -> Result<Command, String> {
    let mut open = Command::new("/usr/bin/open");
    open.arg("-a").arg(open_with).arg(target);
    Ok(open)
}

fn launch_services(bundle_id: &str) -> Option<PathBuf> {
    objc2::rc::autoreleasepool(|_| {
        let url = NSWorkspace::sharedWorkspace()
            .URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle_id))?;
        Some(PathBuf::from(url.path()?.to_string()))
    })
    .filter(|path| !path.components().any(|c| c.as_os_str() == ".Trash"))
}

fn scan(app: &App, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(format!("{}.app", app.macos_app)))
        .find(|bundle| bundle_id(bundle).is_some_and(|id| app.bundle_ids.contains(&id.as_str())))
}

fn bundle_id(bundle: &Path) -> Option<String> {
    let plist = bundle.join("Contents/Info.plist");
    if !plist.is_file() {
        return None;
    }
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleIdentifier", "raw", "-o", "-"])
        .arg(&plist)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn icon_data_url(app_path: &Path) -> Option<String> {
    use base64::Engine;

    let icns = resolve_icns(app_path)?;

    let stem = app_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("app");
    let out = std::env::temp_dir().join(format!("hyprlayer-icon-{stem}.png"));
    let status = std::process::Command::new("sips")
        .args(["-s", "format", "png", "-Z", "128"])
        .arg(&icns)
        .arg("--out")
        .arg(&out)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }

    let bytes = std::fs::read(&out).ok()?;
    let _ = std::fs::remove_file(&out);
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

fn resolve_icns(app_path: &Path) -> Option<PathBuf> {
    let resources = app_path.join("Contents/Resources");

    if let Ok(output) = std::process::Command::new("defaults")
        .arg("read")
        .arg(app_path.join("Contents/Info"))
        .arg("CFBundleIconFile")
        .output()
        && output.status.success()
    {
        let mut name = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !name.is_empty() {
            if !name.to_ascii_lowercase().ends_with(".icns") {
                name.push_str(".icns");
            }
            let declared = resources.join(&name);
            if declared.is_file() {
                return Some(declared);
            }
        }
    }

    let app_stem = app_path.file_stem().and_then(|s| s.to_str());
    let mut largest: Option<(u64, PathBuf)> = None;
    for entry in std::fs::read_dir(&resources).ok()?.flatten() {
        let path = entry.path();
        let is_icns = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("icns"));
        if !is_icns {
            continue;
        }
        if let (Some(stem), Some(app_stem)) = (path.file_stem().and_then(|s| s.to_str()), app_stem)
            && stem.eq_ignore_ascii_case(app_stem)
        {
            return Some(path);
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if largest.as_ref().is_none_or(|(b, _)| size > *b) {
            largest = Some((size, path));
        }
    }
    largest.map(|(_, path)| path)
}

pub fn own_extensions(_open_with: &str, _home: &Path) -> Option<PathBuf> {
    None
}

pub fn launch_remote(open_with: &str, app: &App, args: &[String]) -> Result<Command, String> {
    let program = match app.remote {
        Remote::Url => Path::new(open_with).join("Contents/MacOS/cli"),
        // WHY: a fork's bundle may name its CLI after itself or keep VS Code's `code`.
        Remote::Flag { clis, .. } => {
            let bin = Path::new(open_with).join("Contents/Resources/app/bin");
            clis.iter()
                .map(|cli| bin.join(cli))
                .find(|cli| cli.is_file())
                .unwrap_or_else(|| bin.join(clis[0]))
        }
        Remote::None => return Err(format!("{} can't open an SSH host", app.name)),
    };
    let mut command = Command::new(program);
    command.args(args);
    Ok(command)
}
