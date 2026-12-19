use super::select::{
    CONTAINERS, E2E, Leg, Selection, UserArgs, gpui_mods, legs, quoted, say, to_stderr,
};
use crate::gate::TestHost;
use anyhow::Result;
use regex::Regex;
use std::path::Path;

const END: &str = "cargo xtask prune-target || true\n[ $m = 1 ] || { echo \"e2e: the -E filter matches no test on the test host\" >&2; s=4; }\nexit $s";
const LOG: &str = "target/e2e-remote.log";

fn step(leg: &Leg, user: &UserArgs) -> String {
    let empty = match user.filters.is_empty() {
        true => "false",
        false => "[ $r = 4 ]",
    };
    format!(
        "if cargo xtask prune-target --run -- {}; then m=1; else r=$?; {empty} || {{ s=1; m=1; }}; fi",
        quoted(&leg.command(user))
    )
}

fn script(legs: &[Leg], user: &UserArgs) -> String {
    std::iter::once("s=0 m=0".to_string())
        .chain(legs.iter().map(|l| step(l, user)))
        .chain([END.to_string()])
        .collect::<Vec<_>>()
        .join("\n")
}

fn on_test_host(root: &Path, command: &str, log: Option<&std::fs::File>) -> Result<i32> {
    crate::config::load_hosts();
    let (host, tree) = TestHost::from_env()?.sync(root)?;
    let cmd = host.script_in(&tree, command).forward_signals();
    match log {
        Some(log) => cmd.stdin(Vec::new()).code_logged(log),
        None => cmd.code(),
    }
}

pub fn run(root: &Path, command: &str) -> Result<i32> {
    on_test_host(root, command, None)
}

pub fn containers(root: &Path, args: &[String]) -> Result<i32> {
    let user = UserArgs::split(args)?;
    let leg = Leg {
        gpui: false,
        ignored: Some("only"),
        filter: CONTAINERS.to_string(),
    };
    run(root, &script(&[leg], &user))
}

fn same_json(a: &Path, b: &Path) -> bool {
    let read = |p: &Path| {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
    };
    matches!((read(a), read(b)), (Some(x), Some(y)) if x == y)
}

pub fn full(root: &Path, base: &str, args: &[String]) -> Result<i32> {
    let all = legs(&Selection::Full, &[]);
    say(format!(
        "remote: {}",
        all.iter()
            .map(|l| l.nextest().join(" ") + ";")
            .collect::<String>()
    ));
    let user = UserArgs::split(args)?;
    let command = script(&all, &user);
    std::fs::create_dir_all(root.join("target"))?;
    let log = std::fs::File::create(root.join(LOG))?;
    let remote = {
        let root = root.to_path_buf();
        std::thread::spawn(move || {
            on_test_host(&root, &command, Some(&log)).unwrap_or_else(|e| {
                use std::io::Write;
                let _ = writeln!(&log, "{e:#}");
                1
            })
        })
    };
    say(format!("remote log: {LOG}"));
    let gpui = gpui_mods(root);
    let local = super::run_legs(
        root,
        base,
        &Selection::Scenarios(gpui.clone()),
        &gpui,
        args,
        true,
    );
    let remote = remote.join().unwrap_or(1);
    let (status, matched) = local?;
    let (status, remote) = match (status, matched, remote) {
        (4, false, 4) => {
            say("the -E filter matches no test here or on the test host");
            (4, 0)
        }
        (4, false, r) => (0, r),
        (s, _, 4) if !user.filters.is_empty() => (s, 0),
        other => (other.0, other.2),
    };
    let fetched = root.join("target/e2e/remote");
    std::fs::create_dir_all(&fetched)?;
    let host = TestHost::from_env().map(|h| h.with_tree(root));
    if let Ok(host) = &host {
        let _ = host.fetch(
            "target/e2e/",
            &format!("{}/", fetched.display()),
            &[
                "--exclude",
                "cli-assets/",
                "--exclude",
                "linux*/",
                "--exclude",
                "remote/",
            ],
        );
    }
    if crate::config::env("HYPRLAYER_E2E_BLESS").is_some() {
        let code = host?.fetch(
            &format!("{E2E}/golden/"),
            &format!("{}/", root.join(E2E).join("golden").display()),
            &[],
        )?;
        if code != 0 {
            return Ok(code);
        }
    }
    let mut reports: Vec<_> = std::fs::read_dir(&fetched)?
        .filter_map(|e| e.ok().map(|e| e.path().join("report.json")))
        .filter(|r| r.is_file())
        .collect();
    reports.sort();
    let differs = reports
        .iter()
        .filter(|r| {
            let name = r
                .parent()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let golden = root.join(E2E).join("golden").join(format!("{name}.json"));
            let differs = golden.is_file() && !same_json(r, &golden);
            if differs {
                say(format!(
                    "remote: {} differs from {}",
                    r.display(),
                    golden.display()
                ));
            }
            differs
        })
        .count();
    let summary = Regex::new(r"^ *(Summary|FAIL|SIGSEGV|TIMEOUT)")?;
    let text = std::fs::read_to_string(root.join(LOG)).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(40)..]
        .iter()
        .filter(|l| summary.is_match(l))
        .for_each(to_stderr);
    match remote != 0 || differs > 0 {
        true => {
            say(format!("The remote run failed; see {LOG}"));
            Ok(1)
        }
        false => Ok(status),
    }
}
