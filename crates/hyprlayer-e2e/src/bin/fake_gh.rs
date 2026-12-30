//! The `gh` stand-in for PR scenarios, steered by files in `<its dir>/../gh-state`; `fake_gh`
//! documents them. One process per call: under load, a shell's fork retries stall for seconds.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use hyprlayer_e2e::fake_gh::{
    DROP_AFTER, ELSEWHERE, FAIL_PAGE, GITHUB, HANG_AFTER, HOLD, LAND_LATE, LATE_MERGE, LOSE_PAGE,
    MERGES, ORG, OWNER, PUSH_FIRST, PUSH_ON_READ, REFUSE,
};
use serde_json::{Value, json};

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
    land_late(&dir);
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
    while arg(1) == "graphql" && dir.join(HOLD).exists() {
        std::thread::sleep(Duration::from_millis(20));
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
        ("api", "--method") => match args.iter().find_map(|a| a.strip_prefix("ref=refs/heads/")) {
            Some(branch) => ok(pushes(dir, branch)),
            None => fail("", "e2e gh stub: unsupported api call\n"),
        },
        ("repo", "create") => create_repo(dir, arg(2), flag(args, "--source").unwrap_or("")),
        ("pr", "merge") if dir.join(GITHUB).exists() => match lands_elsewhere(args) {
            true => {
                append(dir, ELSEWHERE, &args.join(" "));
                ok(String::new())
            }
            false => merge(dir, arg(2), args),
        },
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

const CHECKS_A_PAGE: usize = 100;

fn checks_page(node: &str, after: usize, lost: bool) -> String {
    let mut pr: Value = serde_json::from_str(node).expect("a PR node");
    let Some(rollup) = pr.pointer_mut("/commits/nodes/0/commit/statusCheckRollup") else {
        return node.to_string();
    };
    if lost {
        *rollup = Value::Null;
        return pr.to_string();
    }
    let all = rollup["contexts"]["nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let end = all.len().min(after + CHECKS_A_PAGE);
    rollup["contexts"] = json!({
        "pageInfo": { "hasNextPage": end < all.len(), "endCursor": end.to_string() },
        "nodes": all[after.min(end)..end],
    });
    pr.to_string()
}

fn graphql(dir: &Path, args: &[String]) -> Reply {
    let field = |name: &str| {
        args.iter()
            .find_map(|a| a.strip_prefix(&format!("{name}=")))
            .unwrap_or("")
    };
    let (number, branch) = (field("number"), field("branch"));
    if flag(args, "--hostname")
        .is_some_and(|host| !host.is_empty() && !["github.invalid", "github.com"].contains(&host))
    {
        return fail(
            "",
            "gh: No such type PullRequest, so it can't be a fragment condition\nField 'rateLimit' doesn't exist on type 'Query'\nField 'repository' doesn't exist on type 'Query'\n",
        );
    }
    let target = field("target").strip_prefix("refs/heads/").map(|branch| {
        let head = github(dir).and_then(|repo| tip(&repo, branch));
        push_next(dir, branch);
        json!({ "target": { "oid": head } })
    });
    let target = target
        .filter(|tip| tip["target"]["oid"].is_string())
        .unwrap_or_default();
    if field("query").contains("BranchHead") {
        return ok(json!({ "data": { "repository": { "ref": target } } }).to_string());
    }
    let rate = read(&dir.join("RATE"))
        .map(|r| r.trim_end_matches('\n').to_string())
        .unwrap_or_else(|| DEFAULT_RATE.to_string());
    let after: usize = field("after").parse().unwrap_or(0);
    if after > 0 && dir.join(FAIL_PAGE).exists() {
        return fail("", "HTTP 502: Bad Gateway\n");
    }
    let lost = after > 0 && dir.join(LOSE_PAGE).exists();
    if !number.is_empty() {
        let oid = head_of(dir, number).unwrap_or_else(|| head_oid(number));
        return match read(&dir.join(format!("{}.json", key(number)))) {
            Some(node) => ok(format!(
                "{{\"data\":{{\"rateLimit\":{rate},\"viewer\":{{\"login\":\"{OWNER}\"}},\"repository\":{{\"ref\":{target},\"pullRequest\":{}}}}}}}\n",
                checks_page(&with_oid(&node, &oid), after, lost)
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
    let oid = github(dir)
        .and_then(|repo| tip(&repo, branch))
        .unwrap_or_else(|| head_oid(branch));
    let suffix = format!("~{key}.json");
    let own = dir.join(format!("{key}.json"));
    let nodes: Vec<String> = std::iter::once(own)
        .chain(state_files(dir).into_iter().filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(&suffix))
        }))
        .filter_map(|p| read(&p))
        .map(|node| checks_page(&with_oid(&node, &oid), after, lost))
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

fn github(dir: &Path) -> Option<git2::Repository> {
    git2::Repository::open_bare(read(&dir.join(GITHUB))?).ok()
}

fn pushes(dir: &Path, branch: &str) -> String {
    read(&dir.join(format!("{}.pushes", key(branch)))).unwrap_or_else(|| {
        let after = github(dir).and_then(|repo| tip(&repo, branch));
        json!([{ "after": after, "actor": { "login": OWNER } }]).to_string()
    })
}

fn head_of(dir: &Path, number: &str) -> Option<String> {
    let node: Value = serde_json::from_str(&read(&dir.join(format!("{number}.json")))?).ok()?;
    tip(&github(dir)?, node["headRefName"].as_str()?)
}

fn tip(repo: &git2::Repository, branch: &str) -> Option<String> {
    repo.refname_to_id(&format!("refs/heads/{branch}"))
        .ok()
        .map(|oid| oid.to_string())
}

fn merge(dir: &Path, number: &str, args: &[String]) -> Reply {
    let number = number.rsplit('/').next().unwrap_or(number);
    let Some(mut pr) = read(&dir.join(format!("{number}.json")))
        .and_then(|node| serde_json::from_str::<Value>(&node).ok())
    else {
        return fail("", "GraphQL: Could not resolve to a PullRequest\n");
    };
    let Some(repo) = github(dir) else {
        return fail("", "e2e gh stub: no bare repository\n");
    };
    if pr["state"] == "MERGED" {
        return ok(format!("! Pull request #{number} was already merged\n"));
    }
    if let Some(why) = read(&dir.join(REFUSE)) {
        return fail(
            "",
            &format!("X Pull request #{number} is not mergeable: {why}\n"),
        );
    }
    let late = dir.join(LAND_LATE);
    if let Some(after) = read(&late).and_then(|s| s.trim().parse::<f64>().ok()) {
        let _ = std::fs::remove_file(&late);
        let request = format!("{}\n{}", seconds() + after, args.join("\n"));
        std::fs::write(dir.join(LATE_MERGE), request).expect("hold the merge back");
        std::thread::sleep(Duration::from_secs(120));
        return ok(String::new());
    }
    let (base, head_ref) = (
        pr["baseRefName"].as_str().unwrap_or("").to_string(),
        pr["headRefName"].as_str().unwrap_or("").to_string(),
    );
    let head = tip(&repo, &head_ref).unwrap_or_default();
    if flag(args, "--match-head-commit").is_some_and(|pinned| pinned != head) {
        return fail(
            "",
            "GraphQL: Head branch was modified. Review and try the merge again. (mergePullRequest)\n",
        );
    }
    let first = dir.join(PUSH_FIRST);
    if let Some(oid) = read(&first).and_then(|oid| git2::Oid::from_str(oid.trim()).ok()) {
        let _ = std::fs::remove_file(&first);
        repo.reference(&format!("refs/heads/{base}"), oid, true, "a push")
            .expect("push to the base first");
    }
    let method = ["--squash", "--merge", "--rebase"]
        .into_iter()
        .find(|m| args.iter().any(|a| a == m))
        .unwrap_or("--merge");
    let title = format!("{} (#{number})", pr["title"].as_str().unwrap_or(""));
    let Some((oid, tree)) = land(&repo, &base, &head, method, &title) else {
        return fail(
            "",
            &format!(
                "X Pull request #{number} is not mergeable: the merge commit cannot be cleanly created.\n"
            ),
        );
    };
    pr["state"] = json!("MERGED");
    pr["headRefOid"] = json!(head);
    pr["mergeCommit"] = json!({ "oid": oid, "tree": { "oid": tree } });
    let merged = pr.to_string();
    rewrite_prs(dir, number, |_| merged.clone());
    append(dir, MERGES, &format!("#{number} {method} {base}"));
    let dropped = dir.join(DROP_AFTER);
    if read(&dropped).is_some_and(|n| n.trim() == number) {
        let _ = std::fs::remove_file(&dropped);
        return fail("", "error connecting to api.github.com\n");
    }
    let hang = dir.join(HANG_AFTER);
    if read(&hang).is_some_and(|n| n.trim() == number) {
        let _ = std::fs::remove_file(&hang);
        std::thread::sleep(Duration::from_secs(120));
    }
    ok(String::new())
}

fn push_next(dir: &Path, branch: &str) {
    let queue = dir.join(PUSH_ON_READ);
    let Some(oids) = read(&queue) else { return };
    let (next, rest) = oids.split_once('\n').unwrap_or((&oids, ""));
    std::fs::write(&queue, rest).expect("keep the later pushes");
    if let Some((repo, oid)) = github(dir).zip(git2::Oid::from_str(next).ok()) {
        repo.reference(&format!("refs/heads/{branch}"), oid, true, "a push")
            .expect("push after the read");
    }
}

fn append(dir: &Path, file: &str, line: &str) {
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(file))
        .expect("open a log");
    writeln!(log, "{line}").expect("write a log");
}

// WHY: real gh without `--repo` merges into its first remote's repository, and `upstream` ranks first.
fn lands_elsewhere(args: &[String]) -> bool {
    match flag(args, "--repo") {
        Some(repo) => !repo.ends_with("e2e/demo"),
        None => {
            git2::Repository::discover(".").is_ok_and(|repo| repo.find_remote("upstream").is_ok())
        }
    }
}

fn seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

// WHY: GitHub finishes a request whose gh was killed; here the first call after its time does.
fn land_late(dir: &Path) {
    let path = dir.join(LATE_MERGE);
    let Some((at, args)) = read(&path).and_then(|text| {
        let (at, args) = text.split_once('\n')?;
        Some((at.parse::<f64>().ok()?, args.to_string()))
    }) else {
        return;
    };
    if seconds() < at || std::fs::remove_file(&path).is_err() {
        return;
    }
    let args: Vec<String> = args.lines().map(str::to_string).collect();
    let number = args.get(2).cloned().unwrap_or_default();
    merge(dir, &number, &args);
}

fn land(
    repo: &git2::Repository,
    base: &str,
    head: &str,
    method: &str,
    title: &str,
) -> Option<(String, String)> {
    let name = format!("refs/heads/{base}");
    let ours = repo.find_reference(&name).ok()?.peel_to_commit().ok()?;
    let theirs = repo.find_commit(git2::Oid::from_str(head).ok()?).ok()?;
    let who = git2::Signature::now("GitHub", "noreply@example.invalid").ok()?;
    let commit = |parents: &[&git2::Commit], message: &str, tree: &git2::Tree| {
        repo.commit(None, &who, &who, message, tree, parents).ok()
    };
    let done = if method == "--rebase" {
        let mut walk = repo.revwalk().ok()?;
        walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::REVERSE)
            .ok()?;
        walk.push(theirs.id()).ok()?;
        walk.hide(ours.id()).ok()?;
        walk.try_fold(ours, |onto, oid| {
            let pick = repo.find_commit(oid.ok()?).ok()?;
            let mut index = repo.cherrypick_commit(&pick, &onto, 0, None).ok()?;
            let tree = repo.find_tree(index.write_tree_to(repo).ok()?).ok()?;
            repo.find_commit(commit(&[&onto], pick.message().unwrap_or(""), &tree)?)
                .ok()
        })?
    } else {
        let mut index = repo.merge_commits(&ours, &theirs, None).ok()?;
        let tree = repo.find_tree(index.write_tree_to(repo).ok()?).ok()?;
        let parents: &[&git2::Commit] = if method == "--merge" {
            &[&ours, &theirs]
        } else {
            &[&ours]
        };
        repo.find_commit(commit(parents, title, &tree)?).ok()?
    };
    repo.reference(&name, done.id(), true, "merge").ok()?;
    Some((done.id().to_string(), done.tree_id().to_string()))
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
