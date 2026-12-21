use super::select::{self, CONTAINERS, E2E, Leg, Selection, UserArgs, legs, quoted, say};
use crate::cmd::dry_run;
use crate::gate::TestHost;
use crate::platforms::{self, Platform, split_skips};
use anyhow::Result;
use std::path::Path;

const END: &str = "cargo xtask prune-target 9>&- || true\n[ $m = 1 ] || { echo \"e2e: the -E filter matches no test on the test host\" >&2; s=4; }\nexit $s";
const BEGIN: &str = r#"f="${XDG_CACHE_HOME:-$HOME/.cache}/hyprlayer-release-gate.lock"; mkdir -p "${f%/*}"
exec 9>>"$f"
flock -n 9 || { echo "e2e: another release gate or full E2E run holds $f: $(cat "$f")" >&2; exit 75; }
echo "pid $$, since $(date -u +%Y-%m-%dT%H:%M:%SZ), in $PWD (cargo xtask e2e)" > "$f"
find target/e2e -mindepth 2 -maxdepth 2 -name report.json -delete 2>/dev/null
s=0 m=0"#;

fn step(leg: &Leg, user: &UserArgs) -> String {
    let empty = match user.filters.is_empty() {
        true => "false",
        false => "[ $r = 4 ]",
    };
    format!(
        "if cargo xtask prune-target --run -- {} 9>&-; then m=1; else r=$?; {empty} || {{ s=1; m=1; }}; fi",
        quoted(&leg.command(user))
    )
}

fn script(legs: &[Leg], user: &UserArgs) -> String {
    std::iter::once(BEGIN.to_string())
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

pub fn full(root: &Path, args: &[String]) -> Result<i32> {
    let (skips, rest) = split_skips(args)?;
    let user = UserArgs::split(&rest)?;
    let filtered = !user.filters.is_empty();
    let windows_legs: Vec<Vec<String>> = legs(&Selection::Full, &[])
        .iter()
        .map(|l| windows_words(&l.command(&user)))
        .collect();
    let legs = vec![
        platforms::Leg {
            platform: Platform::Linux,
            check: Box::new(platforms::check_linux),
            run: Box::new(|log| linux(root, &user, log)),
        },
        platforms::Leg {
            platform: Platform::Windows,
            check: Box::new(platforms::check_windows),
            run: Box::new(|log| {
                crate::config::load_hosts();
                crate::windows::e2e(
                    root,
                    &windows_legs,
                    filtered,
                    log,
                    &Platform::Windows.reports(root),
                )
            }),
        },
        platforms::Leg {
            platform: Platform::Macos,
            check: Box::new(platforms::check_here),
            run: Box::new(|log| {
                if dry_run() {
                    let user = UserArgs::split(&rest)?;
                    select::legs(&Selection::Full, &select::gpui_mods(root))
                        .iter()
                        .for_each(|l| say(format!("macos runs: {}", quoted(&l.command(&user)))));
                }
                platforms::local_e2e_full(root, &rest, log)
            }),
        },
    ];
    let done = platforms::run(root, "e2e", &skips, filtered, legs)?;
    platforms::summary(root, &done);
    Ok(platforms::code(&done))
}

pub fn windows_words(command: &[String]) -> Vec<String> {
    command
        .iter()
        .skip(1)
        .take(2)
        .cloned()
        .chain(["--no-fail-fast".to_string()])
        .chain(command.iter().skip(3).cloned())
        .collect()
}

fn linux(root: &Path, user: &UserArgs, log: &std::fs::File) -> Result<i32> {
    let mut all = legs(&Selection::Full, &[]);
    all.push(Leg {
        gpui: false,
        ignored: Some("only"),
        filter: CONTAINERS.to_string(),
    });
    say(format!(
        "linux runs: {}",
        all.iter()
            .map(|l| quoted(&l.command(user)) + ";")
            .collect::<Vec<_>>()
            .join(" ")
    ));
    crate::config::load_hosts();
    TestHost::from_env()?.probe()?;
    let code = on_test_host(root, &script(&all, user), Some(log))?;
    platforms::fetch_linux_reports(root, log)?;
    if crate::config::env("HYPRLAYER_E2E_BLESS").is_some() {
        let host = TestHost::from_env()?.with_tree(root);
        let fetched = host.fetch(
            &format!("{E2E}/golden/"),
            &format!("{}/", root.join(E2E).join("golden").display()),
            &[],
        )?;
        if fetched != 0 {
            return Ok(fetched);
        }
    }
    Ok(code)
}
