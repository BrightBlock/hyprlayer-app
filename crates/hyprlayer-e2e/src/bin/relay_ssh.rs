use std::io::Write as _;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-G") {
        std::process::exit(resolve(&args));
    }
    let script = args.last().map(|a| decode(a)).unwrap_or_default();
    if script.contains("uname -sm") {
        let _ = writeln!(std::io::stdout(), "Linux x86_64\n@installed");
        return;
    }
    if !script.trim_end().ends_with(" relay") {
        std::process::exit(1);
    }
    let socket = std::env::current_exe()
        .ok()
        .and_then(|exe| std::fs::read_to_string(exe.with_file_name("relay-socket")).ok())
        .map(|s| PathBuf::from(s.trim()))
        .expect("relay-socket beside the binary");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    rt.block_on(async move {
        let stream = hyprlayer_server::socket::connect(&socket)
            .await
            .expect("reach the sandbox's server");
        let (mut from, mut to) = tokio::io::split(stream);
        let (mut stdin, mut stdout) = (tokio::io::stdin(), tokio::io::stdout());
        let up = tokio::io::copy(&mut stdin, &mut to);
        let down = tokio::io::copy(&mut from, &mut stdout);
        tokio::select! {
            _ = up => {}
            _ = down => {}
        }
    });
}

fn resolve(args: &[String]) -> i32 {
    let beside = |name: &str| {
        std::env::current_exe()
            .expect("this binary's path")
            .with_file_name(name)
    };
    let config = beside("ssh_config");
    if args.iter().any(|a| a == "-v") {
        let start = std::time::Instant::now();
        while beside("hold").exists() && start.elapsed().as_secs() < 4 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    let loses_log =
        std::fs::read_to_string(&config).is_ok_and(|text| text.starts_with("# loses the log"));
    let kept = match args.iter().position(|a| a == "-E") {
        Some(at) if loses_log => [&args[..at], &args[at + 2..]].concat(),
        _ => args.to_vec(),
    };
    let mut ssh = std::process::Command::new("ssh");
    ssh.arg("-F").arg(&config).args(kept);
    if loses_log {
        ssh.stderr(std::process::Stdio::null());
    }
    ssh.status()
        .ok()
        .and_then(|status| status.code())
        .unwrap_or(255)
}

fn decode(command: &str) -> String {
    let format = command
        .split_once("printf \"")
        .and_then(|(_, rest)| rest.split_once("\")"))
        .map_or(command, |(format, _)| format);
    let bytes = format.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let octal = (bytes[i] == b'\\')
            .then(|| bytes.get(i + 1..i + 4))
            .flatten()
            .and_then(|d| std::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        match octal {
            Some(byte) => {
                out.push(byte);
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
