use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum FullDiskAccess {
    Granted,
    Denied,
    Unknown,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn classify(path: &Path) -> FullDiskAccess {
    match std::fs::File::open(path) {
        Ok(_) => FullDiskAccess::Granted,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => FullDiskAccess::Denied,
        Err(_) => FullDiskAccess::Unknown,
    }
}

pub fn full_disk_access(home: Option<&Path>) -> FullDiskAccess {
    #[cfg(target_os = "macos")]
    {
        let Some(home) = home else {
            return FullDiskAccess::Unknown;
        };
        classify(&home.join("Library/Application Support/com.apple.TCC/TCC.db"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = home;
        FullDiskAccess::Unknown
    }
}
