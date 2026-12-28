use std::io;
use std::path::Path;

pub use hyprlayer_core::worktree::thoughts_links::is_junction;

pub fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    let (target, link) = (target.as_ref(), link.as_ref());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    // WHY: Windows makes a dir link and a file link apart, and can't follow a `/` in a relative target.
    #[cfg(windows)]
    {
        let target: std::path::PathBuf = target.components().collect();
        match link
            .parent()
            .unwrap_or(Path::new(""))
            .join(&target)
            .is_dir()
        {
            true => std::os::windows::fs::symlink_dir(&target, link),
            false => std::os::windows::fs::symlink_file(&target, link),
        }
    }
}

pub fn remove_symlink(link: impl AsRef<Path>) -> io::Result<()> {
    let link = link.as_ref();
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if std::fs::symlink_metadata(link)?
            .file_type()
            .is_symlink_dir()
        {
            return std::fs::remove_dir(link);
        }
    }
    std::fs::remove_file(link)
}

#[cfg(unix)]
pub fn folder_link(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    symlink(target, link)
}

// WHY: git on Windows sees a junction as a plain folder, and any account may make one.
#[cfg(windows)]
pub fn folder_link(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    let native = |path: &Path| path.components().collect::<std::path::PathBuf>();
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([native(link.as_ref()), native(target.as_ref())])
        .output()?;
    match made.status.success() {
        true => Ok(()),
        false => Err(io::Error::other(format!("mklink failed: {made:?}"))),
    }
}

// windows: only Windows asks for a privilege to make a symlink, so elsewhere there is none to give up
#[cfg(unix)]
pub fn refuse_symlinks() {}

// WHY: an administrator may always make symlinks. Without the privilege Windows refuses them, to this
// process and all it starts, as it does for most people.
#[cfg(windows)]
pub fn refuse_symlinks() {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_REMOVED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let name: Vec<u16> = "SeCreateSymbolicLinkPrivilege\0".encode_utf16().collect();
    // SAFETY: every pointer is to a local that outlives its call, and the token is closed once.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        let access = TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY;
        assert_ne!(OpenProcessToken(GetCurrentProcess(), access, &mut token), 0);
        let mut privilege = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: std::mem::zeroed(),
                Attributes: SE_PRIVILEGE_REMOVED,
            }],
        };
        let luid = &mut privilege.Privileges[0].Luid;
        assert_ne!(
            LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), luid),
            0
        );
        AdjustTokenPrivileges(
            token,
            0,
            &privilege,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        CloseHandle(token);
    }
    let probe = tempfile::tempdir().expect("make a folder");
    let refused = std::os::windows::fs::symlink_dir(probe.path(), probe.path().join("link"));
    assert_eq!(
        refused.err().and_then(|e| e.raw_os_error()),
        Some(1314),
        "Windows still allows symlinks here, so Developer Mode is on",
    );
}
