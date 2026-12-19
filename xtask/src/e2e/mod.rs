mod remote;
pub mod select;
mod server;
mod smoke;

use crate::cmd::Cmd;
use anyhow::Result;
use select::{
    MAP, Map, Selection, UserArgs, base, gpui_mods, legs, quoted, say, select, to_stderr, to_stdout,
};
use std::path::Path;

const USAGE: &str = "\
usage: cargo xtask e2e <command>
  affected|full [nextest args…]
      affected runs the scenarios this branch's own changes reach (crates/hyprlayer-e2e/affected.toml), full runs
      them all. On macOS, full runs everything but the gpui half on the Linux test host, at once with the gpui
      half here; E2E_HOST=local runs it all here.
  containers [nextest args…]   the --run-ignored container tier, on the Linux test host (its Docker)
  list                         prints the choice, and each command it runs
  check                        every line of affected.toml names a tracked file and real tests (cargo xtask lint)
  server                       resolves (or builds) the shared server and prints its path
  smoke claude|codex|opencode|prompts [name…] [--exact] [--skip name] [--test-threads n] [--nocapture] [-q]
      the real-CLI driver smokes and the PTY prompt smoke: real CLIs and real model calls. On macOS they run on
      the Linux test host (SMOKE_HOST=local runs them here).";

pub fn run(root: &Path, args: &[String]) -> Result<i32> {
    let (command, rest) = args
        .split_first()
        .map_or(("", &[][..]), |(c, r)| (c.as_str(), r));
    match command {
        "affected" => {
            crate::zig::setup(root)?;
            let base = base(root)?;
            let selection = select(root, &base)?;
            if selection.is_empty() {
                say("no scenario covers this branch's changes");
                return Ok(0);
            }
            say(format!("running: {}", selection.names().join(" ")));
            Ok(run_legs(root, &base, &selection, &gpui_mods(root), rest, false)?.0)
        }
        "full" => {
            crate::zig::setup(root)?;
            let base = base(root)?;
            match cfg!(target_os = "macos")
                && crate::config::env("E2E_HOST").as_deref() != Some("local")
            {
                true => remote::full(root, &base, rest),
                false => {
                    Ok(run_legs(root, &base, &Selection::Full, &gpui_mods(root), rest, false)?.0)
                }
            }
        }
        "list" => {
            let base = base(root)?;
            let selection = select(root, &base)?;
            if selection.is_empty() {
                say("no scenario covers this branch's changes");
                return Ok(0);
            }
            to_stdout(selection.names().join("\n"));
            let user = UserArgs::split(rest)?;
            legs(&selection, &gpui_mods(root))
                .iter()
                .for_each(|leg| to_stderr(quoted(&leg.command(&user))));
            Ok(0)
        }
        "containers" => remote::containers(root, rest),
        "check" => {
            let map = Map::load(root)?;
            say(format!("{MAP}: {} paths, all tracked", map.lines.len()));
            Ok(0)
        }
        "server" => {
            crate::zig::setup(root)?;
            let base = base(root)?;
            match server::shared(root, &base) {
                Ok(bin) => {
                    bin.iter().for_each(|b| to_stdout(b.display().to_string()));
                    Ok(0)
                }
                Err(e) => match e
                    .downcast_ref::<server::NoServer>()
                    .and_then(|n| n.build_code)
                {
                    Some(code) => Ok(code),
                    None => Err(e),
                },
            }
        }
        "smoke" => smoke::run(root, rest),
        "help" | "--help" | "-h" => {
            to_stdout(USAGE);
            Ok(0)
        }
        _ => {
            to_stderr(USAGE);
            Ok(2)
        }
    }
}

fn run_legs(
    root: &Path,
    base: &str,
    selection: &Selection,
    gpui: &[String],
    args: &[String],
    remote_too: bool,
) -> Result<(i32, bool)> {
    let user = UserArgs::split(args)?;
    match server::shared(root, base) {
        Ok(Some(bin)) => crate::config::set_env("HYPRLAYER_E2E_SERVER_BIN", bin),
        Ok(None) => {}
        Err(e) if remote_too => say(format!("{e:#}")),
        Err(e) => return Err(e),
    }
    let (status, matched) = legs(selection, gpui).iter().try_fold(
        (0, false),
        |(status, matched), leg| -> Result<(i32, bool)> {
            let command = leg.command(&user);
            say(quoted(&command));
            let rc = crate::prune::step(
                &Cmd::new(&command[0])
                    .args(&command[1..])
                    .dir(root)
                    .forward_signals(),
            )
            .unwrap_or_else(|e| {
                say(format!("{e:#}"));
                127
            });
            Ok(match rc == 4 && !user.filters.is_empty() {
                true => {
                    say(format!("the -E filter matches no test in {}", leg.binary()));
                    (status, matched)
                }
                false => (if rc == 0 { status } else { rc }, true),
            })
        },
    )?;
    crate::prune::after(root);
    match matched {
        true => Ok((status, true)),
        false => {
            say(format!(
                "the -E filter matches no test{}",
                if remote_too { " here" } else { "" }
            ));
            Ok((4, false))
        }
    }
}
