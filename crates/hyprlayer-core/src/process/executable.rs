//! Unix's exec fails with ETXTBSY while any process holds the file open for writing, and a child
//! forked by any thread of this process holds a copy of every fd it had, `O_CLOEXEC` or not,
//! until that child execs. A file to run that this process writes can therefore still be open
//! for writing after its own close, and fail its first run. These write it from `cat`, so no
//! fork of this process ever holds that fd.

use std::io;
use std::path::Path;

/// Writes `contents` to `path` as a file to run.
#[cfg(unix)]
pub fn write_executable(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    cat("cat > \"$1\"", &[path], Some(contents.as_ref()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

/// Copies `from` to `to`, permissions included, as a file to run.
#[cfg(unix)]
pub fn copy_executable(from: &Path, to: &Path) -> io::Result<()> {
    cat("cat < \"$1\" > \"$2\"", &[from, to], None)?;
    std::fs::set_permissions(to, std::fs::metadata(from)?.permissions())
}

#[cfg(unix)]
fn cat(script: &str, paths: &[&Path], stdin: Option<&[u8]>) -> io::Result<()> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let mut child = Command::new("/bin/sh")
        .args(["-c", script, "sh"])
        .args(paths)
        .stdin(match stdin {
            Some(_) => Stdio::piped(),
            None => Stdio::null(),
        })
        .spawn()?;
    let sent = child
        .stdin
        .take()
        .zip(stdin)
        .map_or(Ok(()), |(mut pipe, bytes)| pipe.write_all(bytes));
    let status = child.wait()?;
    sent?;
    match status.success() {
        true => Ok(()),
        false => Err(io::Error::other(format!(
            "writing {} exited with {status}",
            paths
                .last()
                .map_or_else(String::new, |p| p.display().to_string())
        ))),
    }
}

#[cfg(not(unix))]
pub fn write_executable(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    std::fs::write(path, contents)
}

#[cfg(not(unix))]
pub fn copy_executable(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::copy(from, to).map(drop)
}
