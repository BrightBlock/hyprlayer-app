// WHY: runs the script beside this `<name>.exe` through the sh named in `<name>.shell` (`Sandbox::write_script`).

use std::path::PathBuf;
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let exe = std::env::current_exe().expect("the shim's own path");
    let shell = PathBuf::from(
        std::fs::read_to_string(exe.with_extension("shell"))
            .expect("the shim's .shell file")
            .trim(),
    );
    let script = exe
        .with_extension("")
        .display()
        .to_string()
        .replace('\\', "/");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        shell
            .parent()
            .map(PathBuf::from)
            .into_iter()
            .chain(std::env::split_paths(&path)),
    )
    .expect("join PATH");
    Command::new(&shell)
        .arg(script)
        .args(std::env::args_os().skip(1))
        .env("PATH", path)
        // WHY: MSYS rewrites arguments that look like POSIX paths; the stub's own are not.
        .env("MSYS_NO_PATHCONV", "1")
        .env("MSYS2_ARG_CONV_EXCL", "*")
        .status()
        .map_or(ExitCode::FAILURE, |status| {
            ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8)
        })
}
