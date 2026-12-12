pub use hyprlayer_models::script::ScriptKind;

pub const ENV_PORT: &str = "HL_PORT";
pub const ENV_WORKTREE: &str = "HL_WORKTREE_PATH";
pub const ENV_BRANCH: &str = "HL_BRANCH";
pub const ENV_PROJECT: &str = "HL_PROJECT_PATH";
pub const ENV_SLUG: &str = "HL_SLUG";

pub fn build_block(commands: &str) -> String {
    #[cfg(not(windows))]
    {
        format!("set -e\n{commands}")
    }
    #[cfg(windows)]
    {
        format!("$ErrorActionPreference = 'Stop'\n{commands}")
    }
}

pub fn free_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

pub fn detect_port(line: &str) -> Option<u16> {
    const HOSTS: [&str; 5] = ["localhost", "127.0.0.1", "0.0.0.0", "[::1]", "[::]"];
    for host in HOSTS {
        let needle = format!("{host}:");
        let mut from = 0;
        while let Some(rel) = line[from..].find(&needle) {
            let start = from + rel + needle.len();
            let digits: String = line[start..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(port) = digits.parse::<u16>() {
                if port != 0 {
                    return Some(port);
                }
            }
            from = start.max(from + 1);
            if from >= line.len() {
                break;
            }
        }
    }
    None
}
