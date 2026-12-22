//! The `gh` stand-in for PR scenarios, steered by files in `<its dir>/../gh-state`; `fake_gh`
//! documents them. One process per call: under load, a shell's fork retries stall for seconds.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use hyprlayer_e2e::fake_gh::{ORG, OWNER};
use serde_json::Value;

const DEFAULT_RATE: &str = r#"{"limit":5000,"remaining":5000,"resetAt":"2099-01-01T00:00:00Z"}"#;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let exe = std::env::current_exe().expect("the stub's own path");
    let dir = exe
        .parent()
        .and_then(Path::parent)
        .expect("the stub sits in the sandbox's bin")
        .join("gh-state");
    log_call(&dir, &args);
    let (out, err, code) = answer(&dir, &args);
    print!("{out}");
    eprint!("{err}");
    ExitCode::from(code)
}

fn log_call(dir: &Path, args: &[String]) {
    let line = args
        .iter()
        .map(|a| format!("{a} "))
        .collect::<String>()
        .replace('\n', " ")
        + "\n";
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("calls.log"))
        .expect("open calls.log");
    log.write_all(line.as_bytes()).expect("log the call");
}

type Reply = (String, String, u8);

fn ok(out: String) -> Reply {
    (out, String::new(), 0)
}

fn fail(out: &str, err: &str) -> Reply {
    (out.to_string(), err.to_string(), 1)
}

fn answer(dir: &Path, args: &[String]) -> Reply {
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    if arg(0) == "--version" {
        return ok("gh version 2.81.0 (2026-01-01)\n".into());
    }
    if dir.join("FAIL").exists() {
        return fail("", "HTTP 502: Bad Gateway\n");
    }
    if dir.join("SECONDARY").exists() {
        return fail(
            "",
            "gh: You have exceeded a secondary rate limit. Please wait a few minutes before you try again.\n",
        );
    }
    if dir.join("RATE_LIMITED").exists() {
        return fail(
            "{\"data\":null,\"errors\":[{\"type\":\"RATE_LIMITED\",\"message\":\"API rate limit already exceeded for user ID 1.\"}]}\n",
            "gh: API rate limit already exceeded for user ID 1.\n",
        );
    }
    match (arg(0), arg(1)) {
        ("api", repos) if repos.starts_with("user/repos") => {
            if let Some(secs) = read(&dir.join("SLOW_REPOS")).and_then(|s| s.trim().parse().ok()) {
                std::thread::sleep(Duration::from_secs_f64(secs));
            }
            ok(read(&dir.join("user_repos.json")).unwrap_or_else(|| "[]\n".into()))
        }
        ("api", "user") => ok(format!("{{\"login\":\"{OWNER}\"}}\n")),
        ("api", orgs) if orgs.starts_with("user/orgs") => {
            ok(format!("[{{\"login\":\"{ORG}\"}}]\n"))
        }
        ("api", "graphql") => graphql(dir, args),
        ("repo", "create") => create_repo(dir, arg(2), flag(args, "--source").unwrap_or("")),
        ("pr", "merge") => {
            let number = arg(2).rsplit('/').next().unwrap_or("");
            rewrite_prs(dir, number, |node| {
                node.replacen("\"state\":\"OPEN\"", "\"state\":\"MERGED\"", 1)
            });
            ok(String::new())
        }
        ("pr", "edit") if arg(3) == "--base" => {
            let base = arg(4);
            rewrite_prs(dir, arg(2), |node| replace_base(node, base));
            ok(String::new())
        }
        ("pr", "view") => match read(&dir.join(format!("{}.json", key(arg(2))))) {
            Some(node) => ok(node),
            None => fail(
                "",
                &format!(
                    "GraphQL: Could not resolve to a PullRequest with the number of {}.\n",
                    arg(2)
                ),
            ),
        },
        ("pr", "list") => ok(format!(
            "[{}]\n",
            list(dir, flag(args, "--search").unwrap_or(""))
        )),
        _ => fail(
            "",
            &format!("e2e gh stub: unsupported: {}\n", args.join(" ")),
        ),
    }
}

/// A bare repository in the state dir becomes the source's `origin`, so the push that follows lands locally.
fn create_repo(dir: &Path, name: &str, source: &str) -> Reply {
    let remote = dir.join("remotes").join(format!("{name}.git"));
    let git = |args: &[&std::ffi::OsStr]| {
        std::process::Command::new("git")
            .args(args)
            .status()
            .is_ok_and(|s| s.success())
    };
    let made = remote
        .parent()
        .is_some_and(|p| std::fs::create_dir_all(p).is_ok())
        && git(&[
            "init".as_ref(),
            "--quiet".as_ref(),
            "--bare".as_ref(),
            remote.as_os_str(),
        ])
        && git(&[
            "-C".as_ref(),
            source.as_ref(),
            "remote".as_ref(),
            "add".as_ref(),
            "origin".as_ref(),
            remote.as_os_str(),
        ]);
    if made {
        ok(format!("https://github.com/{name}\n"))
    } else {
        fail("", &format!("e2e gh stub: repo create {name} failed\n"))
    }
}

fn graphql(dir: &Path, args: &[String]) -> Reply {
    let field = |name: &str| {
        args.iter()
            .find_map(|a| a.strip_prefix(&format!("{name}=")))
            .unwrap_or("")
    };
    let (number, branch) = (field("number"), field("branch"));
    if flag(args, "--hostname").is_some_and(|host| !host.is_empty() && host != "github.invalid") {
        return fail(
            "",
            "gh: No such type PullRequest, so it can't be a fragment condition\nField 'rateLimit' doesn't exist on type 'Query'\nField 'repository' doesn't exist on type 'Query'\n",
        );
    }
    let rate = read(&dir.join("RATE"))
        .map(|r| r.trim_end_matches('\n').to_string())
        .unwrap_or_else(|| DEFAULT_RATE.to_string());
    if !number.is_empty() {
        let oid = head_oid(number);
        return match read(&dir.join(format!("{}.json", key(number)))) {
            Some(node) => ok(format!(
                "{{\"data\":{{\"rateLimit\":{rate},\"repository\":{{\"pullRequest\":{}}}}}}}\n",
                with_oid(&node, &oid)
            )),
            None => fail(
                &format!(
                    "{{\"data\":{{\"repository\":{{\"pullRequest\":null}}}},\"errors\":[{{\"type\":\"NOT_FOUND\",\"path\":[\"repository\",\"pullRequest\"],\"message\":\"Could not resolve to a PullRequest with the number of {number}.\"}}]}}\n"
                ),
                &format!("gh: Could not resolve to a PullRequest with the number of {number}.\n"),
            ),
        };
    }
    let key = key(branch);
    let oid = head_oid(branch);
    let suffix = format!("~{key}.json");
    let own = dir.join(format!("{key}.json"));
    let nodes: Vec<String> = std::iter::once(own)
        .chain(state_files(dir).into_iter().filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(&suffix))
        }))
        .filter_map(|p| read(&p))
        .map(|node| with_oid(&node, &oid))
        .collect();
    let slow_once = dir.join("SLOW_ONCE");
    if read(&slow_once).is_some_and(|b| b.trim_end_matches('\n') == branch) {
        let _ = std::fs::remove_file(&slow_once);
        std::thread::sleep(Duration::from_secs(6));
    }
    ok(format!(
        "{{\"data\":{{\"rateLimit\":{rate},\"repository\":{{\"defaultBranchRef\":{{\"name\":\"main\"}},\"pullRequests\":{{\"nodes\":[{}]}}}}}}}}\n",
        nodes.join(",")
    ))
}

/// Open PRs whose title holds `search` (case-insensitive), once per number.
fn list(dir: &Path, search: &str) -> String {
    let wanted = search.to_lowercase();
    let mut seen = std::collections::HashSet::new();
    state_files(dir)
        .into_iter()
        .filter_map(|p| read(&p))
        .filter(|node| node.contains("\"state\":\"OPEN\""))
        .filter_map(|node| {
            let v: Value = serde_json::from_str(&node).ok()?;
            let title = v["title"].as_str().unwrap_or("").to_lowercase();
            (title.contains(&wanted) && seen.insert(v["number"].as_u64()?)).then_some(node)
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn rewrite_prs(dir: &Path, number: &str, edit: impl Fn(&str) -> String) {
    let tag = format!("\"number\":{number},");
    for path in state_files(dir) {
        let Some(node) = read(&path).filter(|n| n.contains(&tag)) else {
            continue;
        };
        let tmp = path.with_extension("json.editing");
        std::fs::write(&tmp, edit(&node)).expect("write the edited PR");
        std::fs::rename(&tmp, &path).expect("publish the edited PR");
    }
}

fn replace_base(node: &str, base: &str) -> String {
    const FIELD: &str = "\"baseRefName\":\"";
    node.find(FIELD)
        .and_then(|start| {
            let value = start + FIELD.len();
            node[value..]
                .find('"')
                .map(|end| format!("{}{base}{}", &node[..value], &node[value + end..]))
        })
        .unwrap_or_else(|| node.to_string())
}

/// `*.json` in the state dir, in the shell glob's order.
fn state_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    files
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}

fn key(reference: &str) -> String {
    reference.replace('/', "_")
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn with_oid(node: &str, oid: &str) -> String {
    node.trim_end_matches('\n').replace("@HEAD_OID@", oid)
}

/// The branch's tip, else HEAD's, of the repository gh runs in; read in-process, not by `git`.
fn head_oid(branch: &str) -> String {
    git2::Repository::discover(".")
        .ok()
        .and_then(|repo| {
            repo.revparse_single(&format!("refs/heads/{branch}"))
                .or_else(|_| repo.revparse_single("HEAD"))
                .ok()
                .map(|object| object.id().to_string())
        })
        .unwrap_or_default()
}
