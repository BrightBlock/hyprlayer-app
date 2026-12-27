use super::select::{Leg, SMOKES, UserArgs, module, quoted, to_stderr};
use crate::cleanup::on_exit;
use crate::cmd::Cmd;
use crate::config::{env, set_env};
use anyhow::Result;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: cargo xtask e2e smoke claude|codex|opencode|prompts [name…] [--exact] [--skip name] [--test-threads n] [--nocapture] [-q]";
const SUPPORTED: &str = "test names, --exact, --skip <name> (or --skip=<name>), --test-threads <n> (or --test-threads=<n>), --nocapture, -q";
const OPENCODE_PROMPTS: &str = "opencode_prompts";
const AGY_PROMPTS: &str = "antigravity_prompts";
const SHIMS: &str = "export PATH=$HOME/.local/share/mise/shims:$PATH";

#[derive(Default)]
struct Parsed {
    exact: bool,
    threads: String,
    nocapture: bool,
    names: Vec<String>,
    skips: Vec<String>,
    flags: Vec<String>,
}

fn parse(args: &[String]) -> Result<Parsed, String> {
    let mut p = Parsed {
        flags: vec!["--no-fail-fast".to_string()],
        ..Parsed::default()
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--exact" => p.exact = true,
            "--skip" => p
                .skips
                .push(it.next().ok_or("--skip needs a name")?.clone()),
            "--test-threads" => {
                p.threads = it.next().ok_or("--test-threads needs a count")?.clone()
            }
            "--nocapture" => p.nocapture = true,
            "-q" => p
                .flags
                .extend(["--cargo-quiet", "--status-level", "fail"].map(str::to_string)),
            a => match (a.strip_prefix("--skip="), a.strip_prefix("--test-threads=")) {
                (Some(name), _) => p.skips.push(name.to_string()),
                (_, Some(count)) => p.threads = count.to_string(),
                _ if a.starts_with('-') => return Err(format!("{a} is not supported")),
                _ => p.names.push(a.to_string()),
            },
        }
    }
    if let Some(bad) = p
        .names
        .iter()
        .chain(&p.skips)
        .find(|n| n.is_empty() || !n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    {
        return Err(format!("'{bad}' is not a test name"));
    }
    if !p.threads.is_empty()
        && !(p.threads.starts_with(|c: char| ('1'..='9').contains(&c))
            && p.threads.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(format!("--test-threads takes a count, not '{}'", p.threads));
    }
    Ok(p)
}

fn filter(module_name: &str, p: &Parsed) -> String {
    let matches = |names: &[String]| {
        names
            .iter()
            .map(|n| match p.exact {
                true => format!("test(={module_name}::{n})"),
                false => format!("test(/^{module_name}::.*{n}/)"),
            })
            .collect::<Vec<_>>()
            .join(" | ")
    };
    [
        Some(module(module_name)),
        (!p.names.is_empty()).then(|| format!("({})", matches(&p.names))),
        (!p.skips.is_empty()).then(|| format!("not ({})", matches(&p.skips))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" & ")
}

fn selects(p: &Parsed, test: &str) -> bool {
    let hit = |n: &String| match p.exact {
        true => n == test,
        false => test.contains(n.as_str()),
    };
    (p.names.is_empty() || p.names.iter().any(hit)) && !p.skips.iter().any(hit)
}

fn prompt_logins(p: &mut Parsed) -> Result<Vec<&'static str>, String> {
    if p.names.is_empty() {
        to_stderr(
            "cargo xtask e2e smoke: opencode_prompts runs only when named, and antigravity_prompts can't run: tests have no agy login",
        );
        p.skips
            .extend([OPENCODE_PROMPTS, AGY_PROMPTS].map(str::to_string));
    }
    if selects(p, AGY_PROMPTS) {
        return Err(format!(
            "{AGY_PROMPTS} needs an agy login, and tests have none of their own; leave it out with --skip {AGY_PROMPTS}"
        ));
    }
    Ok([("claude_prompts", "claude"), ("codex_prompts", "codex")]
        .into_iter()
        .filter(|(test, _)| selects(p, test))
        .map(|(_, login)| login)
        .collect())
}

fn real_login(root: &Path, command: &str) -> Cmd {
    Cmd::new("bash").args([
        root.join(".claude/skills/verify-hyprlayer/real-login.sh")
            .into_os_string(),
        command.into(),
    ])
}

fn smoke_home() -> Result<PathBuf> {
    let tmp = env("TMPDIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir = tmp.join(format!("hl-smoke-home-{}-{nanos}", std::process::id()));
    crate::files::private_dir(&dir)?;
    [".claude", ".codex", ".config"]
        .iter()
        .try_for_each(|d| std::fs::create_dir_all(dir.join(d)))?;
    std::fs::write(
        dir.join(".claude/.claude.json"),
        "{\"hasCompletedOnboarding\":true,\"theme\":\"dark\"}\n",
    )?;
    Ok(dir)
}

pub fn run(root: &Path, args: &[String]) -> Result<i32> {
    let Some((mode, module_name)) = args
        .first()
        .and_then(|m| SMOKES.iter().find(|(name, _)| name == m))
        .copied()
    else {
        to_stderr(USAGE);
        return Ok(2);
    };
    let given = &args[1..];
    let mut p = match parse(given) {
        Ok(p) => p,
        Err(why) => {
            to_stderr(format!(
                "cargo xtask e2e smoke: {why}; it takes {SUPPORTED}"
            ));
            return Ok(2);
        }
    };
    let prompts = mode == "prompts";
    let logins = match prompts.then(|| prompt_logins(&mut p)).transpose() {
        Ok(logins) => logins.unwrap_or_default(),
        Err(why) => {
            to_stderr(format!("cargo xtask e2e smoke: {why}"));
            return Ok(2);
        }
    };
    if prompts {
        if p.threads.is_empty() {
            p.threads = "1".to_string();
        }
        p.nocapture = true;
    }
    let flags: Vec<String> = p
        .flags
        .iter()
        .cloned()
        .chain(
            (!p.threads.is_empty())
                .then(|| ["--test-threads".to_string(), p.threads.clone()])
                .into_iter()
                .flatten(),
        )
        .chain(p.nocapture.then(|| "--no-capture".to_string()))
        .collect();
    let leg = Leg {
        gpui: false,
        ignored: Some("only"),
        filter: filter(module_name, &p),
    };
    let command = leg.command(&UserArgs {
        filters: Vec::new(),
        args: flags,
    });
    if !cfg!(target_os = "macos") || env("SMOKE_HOST").as_deref() == Some("local") {
        if !logins.is_empty() {
            let code = real_login(root, "ready").args(logins).code()?;
            if code != 0 {
                return Ok(code);
            }
        }
        crate::zig::setup(root)?;
        let home = prompts.then(smoke_home).transpose()?;
        let removal = home.clone().map(|dir| {
            on_exit(format!("{} is removed", dir.display()), move || {
                let _ = std::fs::remove_dir_all(&dir);
            })
        });
        if let Some(dir) = &home {
            let kept = PathBuf::from(real_login(root, "dir").read()?.trim());
            set_env("HYPRLAYER_SMOKE_HOME", dir);
            set_env(
                "HYPRLAYER_SMOKE_CLAUDE_TOKEN_FILE",
                kept.join("claude-token"),
            );
            set_env("HYPRLAYER_SMOKE_CODEX_HOME", kept.join("codex"));
        }
        let code = crate::prune::step(
            &Cmd::new(&command[0])
                .args(&command[1..])
                .dir(root)
                .forward_signals(),
        );
        crate::prune::after(root);
        let checked = match &home {
            Some(dir) => real_login(root, "check").arg(dir).code()?,
            None => 0,
        };
        if let Some(removal) = removal.filter(|_| checked != 0) {
            removal.cancel();
        }
        return code.map(|code| if code == 0 { checked } else { code });
    }
    let remote = match prompts {
        true => format!(
            "{SHIMS} && SMOKE_HOST=local cargo xtask e2e smoke prompts{}",
            match given.is_empty() {
                true => String::new(),
                false => format!(" {}", quoted(given)),
            }
        ),
        false => {
            let codex = env("HYPRLAYER_CODEX_MODEL").unwrap_or_else(|| "gpt-5.6-luna".to_string());
            let exports: String = [
                ("HYPRLAYER_CODEX_MODEL", Some(codex)),
                (
                    "HYPRLAYER_OPENCODE_FREE_MODEL",
                    env("HYPRLAYER_OPENCODE_FREE_MODEL"),
                ),
            ]
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| format!(" {k}={}", quoted(&[v]))))
            .collect();
            format!(
                "{SHIMS}{exports} && {{ cargo xtask prune-target --run -- {}; s=$?; cargo xtask prune-target; exit $s; }}",
                quoted(&command)
            )
        }
    };
    super::remote::run(root, &remote)
}
