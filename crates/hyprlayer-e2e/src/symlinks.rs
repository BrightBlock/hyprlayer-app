use std::io;
use std::path::Path;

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
