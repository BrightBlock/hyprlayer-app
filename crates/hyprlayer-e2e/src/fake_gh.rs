use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Sandbox;

// A GitHub-looking remote that never resolves; Fetch only fetches `origin`.
pub const GITHUB_REMOTE: &str = "https://github.invalid/e2e/demo.git";

/// The signed-in account `api user` answers, and its one organization.
pub const OWNER: &str = "e2e";
pub const ORG: &str = "e2e-org";

/// Stages the `fake_gh` bin (`env!("CARGO_BIN_EXE_fake_gh")`) as the sandbox's gh; returns its
/// state dir. There `<ref>.json` (`set_pr`) answers `api graphql` and `pr view|list|merge|edit`,
/// `user_repos.json` (`set_repos`) answers `api user/repos`, `calls.log` records each call, and
/// `FAIL`, `SECONDARY`, `RATE_LIMITED`, `RATE`, `SLOW_REPOS` (seconds) and `SLOW_ONCE` (a branch,
/// answered 6 s late once) steer it. `api user` answers [`OWNER`], `api user/orgs` [`ORG`], and
/// `repo create <owner>/<name> --source <path>` makes `remotes/<owner>/<name>.git` here, bare, as
/// the source's `origin`.
pub fn stage(sandbox: &Sandbox, exe: &str) -> PathBuf {
    let dir = sandbox.root.join("gh-state");
    std::fs::create_dir_all(&dir).expect("create the gh state dir");
    sandbox.stage_binary("gh", Path::new(exe));
    dir
}

/// The bare repository `repo create <owner>/<name>` makes.
pub fn remote(dir: &Path, owner: &str, name: &str) -> PathBuf {
    dir.join("remotes").join(owner).join(format!("{name}.git"))
}

pub struct FakePr {
    pub number: u32,
    pub state: &'static str,
    pub is_draft: bool,
    pub base: &'static str,
    pub merge_state: &'static str,
    /// GitHub's `reviewDecision`: `""`, `APPROVED`, `CHANGES_REQUESTED` or `REVIEW_REQUIRED`.
    pub review_decision: &'static str,
    pub head_oid: Option<String>,
    pub head_owner: Option<&'static str>,
    pub checks: Vec<Value>,
    /// `E2E #<number>` when unset.
    pub title: Option<&'static str>,
    /// The head branch of a PR keyed by its number, which otherwise has none.
    pub head: Option<&'static str>,
    pub author: &'static str,
    pub github_queue: bool,
    pub merged_at: Option<&'static str>,
}

impl FakePr {
    pub fn new(number: u32, state: &'static str) -> Self {
        FakePr {
            number,
            state,
            is_draft: false,
            base: "main",
            merge_state: "UNKNOWN",
            review_decision: "",
            head_oid: None,
            head_owner: None,
            checks: Vec::new(),
            title: None,
            head: None,
            author: OWNER,
            github_queue: false,
            merged_at: None,
        }
    }
}

pub fn set_pr(dir: &Path, reference: &str, pr: &FakePr) {
    let head_ref_name = pr
        .head
        .unwrap_or(if reference.bytes().all(|b| b.is_ascii_digit()) {
            ""
        } else {
            reference
        });
    let node = json!({
        "number": pr.number,
        "url": format!("https://github.com/e2e/demo/pull/{}", pr.number),
        "title": pr.title.map_or_else(|| format!("E2E #{}", pr.number), str::to_string),
        "state": pr.state,
        "reviewDecision": pr.review_decision,
        "isDraft": pr.is_draft,
        "baseRefName": pr.base,
        "headRefName": head_ref_name,
        "headRefOid": pr.head_oid.as_deref().unwrap_or("@HEAD_OID@"),
        "mergeStateStatus": pr.merge_state,
        "mergedAt": pr.merged_at,
        "isCrossRepository": pr.head_owner.is_some(),
        "headRepositoryOwner": pr.head_owner.map(|login| json!({ "login": login })),
        "author": { "login": pr.author },
        "isMergeQueueEnabled": pr.github_queue,
        "mergeCommit": null,
        "latestReviews": { "nodes": [] },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": {
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": pr.checks,
        } } } }] },
    });
    let key = reference.replace('/', "_");
    // WHY: `~` is legal in a Windows file name and never in a git ref, so no branch's key can end like a fork's.
    let key = match pr.head_owner {
        Some(owner) => format!("{owner}~{key}"),
        None => key,
    };
    let path = dir.join(format!("{key}.json"));
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, node.to_string()).expect("write the gh state");
    std::fs::rename(&tmp, &path).expect("publish the gh state");
}

/// One `gh api user/repos` row.
pub struct FakeRepo {
    pub full_name: &'static str,
    pub description: Option<&'static str>,
    pub private: bool,
    pub pushed_at: Option<String>,
}

/// What `gh api user/repos` answers from now on, in GitHub's shape.
pub fn set_repos(dir: &Path, repos: &[FakeRepo]) {
    let rows: Vec<Value> = repos
        .iter()
        .map(|r| {
            json!({
                "full_name": r.full_name,
                "description": r.description,
                "html_url": format!("https://github.com/{}", r.full_name),
                "pushed_at": r.pushed_at,
                "private": r.private,
            })
        })
        .collect();
    let path = dir.join("user_repos.json");
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, Value::Array(rows).to_string()).expect("write the repos");
    std::fs::rename(&tmp, &path).expect("publish the repos");
}

/// How many times something listed the user's repos.
pub fn repo_calls(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("api user/repos"))
        .count()
}

pub fn calls(dir: &Path, reference: &str) -> usize {
    let wanted = [format!("branch={reference}"), format!("number={reference}")];
    std::fs::read_to_string(dir.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("api graphql "))
        .filter(|line| line.split(' ').any(|arg| wanted.iter().any(|w| w == arg)))
        .count()
}

pub const GITHUB: &str = "GITHUB";
pub const FAIL_PAGE: &str = "FAIL_PAGE";
pub const LOSE_PAGE: &str = "LOSE_PAGE";
pub const PUSH_FIRST: &str = "PUSH_FIRST";
pub const HANG_AFTER: &str = "HANG_AFTER";
pub const DROP_AFTER: &str = "DROP_AFTER";
pub const HOLD: &str = "HOLD";
pub const REFUSE: &str = "REFUSE";
pub const LAND_LATE: &str = "LAND_LATE";
pub const LATE_MERGE: &str = "late_merge";
pub const ELSEWHERE: &str = "merged_elsewhere.log";
pub const PUSH_ON_READ: &str = "PUSH_ON_READ";
pub const UPSTREAM_REMOTE: &str = "https://ghe.invalid/other/demo.git";
pub const MERGES: &str = "merges.log";

pub fn github(sandbox: &mut Sandbox, dir: &Path, repo: &Path) -> PathBuf {
    let bare = dir.join("github.git");
    let (source, target) = (repo.display().to_string(), bare.display().to_string());
    sandbox.git(dir, &["clone", "--quiet", "--bare", &source, &target]);
    // WHY: git reads these and libgit2 doesn't, so the server sees a GitHub remote and git reaches the local one.
    sandbox.set_env("GIT_CONFIG_COUNT", "1");
    sandbox.set_env("GIT_CONFIG_KEY_0", format!("url.{target}.insteadOf"));
    sandbox.set_env("GIT_CONFIG_VALUE_0", GITHUB_REMOTE);
    sandbox.git(repo, &["remote", "add", "origin", GITHUB_REMOTE]);
    sandbox.git(repo, &["fetch", "--quiet", "origin"]);
    std::fs::write(dir.join(GITHUB), &target).expect("name the bare repository");
    bare
}

pub fn upstream(sandbox: &mut Sandbox, dir: &Path, repo: &Path) -> PathBuf {
    let bare = dir.join("upstream.git");
    let (source, target) = (repo.display().to_string(), bare.display().to_string());
    sandbox.git(dir, &["clone", "--quiet", "--bare", &source, &target]);
    sandbox.set_env("GIT_CONFIG_COUNT", "2");
    sandbox.set_env("GIT_CONFIG_KEY_1", format!("url.{target}.insteadOf"));
    sandbox.set_env("GIT_CONFIG_VALUE_1", UPSTREAM_REMOTE);
    sandbox.git(repo, &["remote", "add", "upstream", UPSTREAM_REMOTE]);
    bare
}

pub fn open_pr(dir: &Path, branch: &'static str, pr: FakePr) {
    let pr = FakePr {
        head: Some(branch),
        ..pr
    };
    set_pr(dir, branch, &pr);
    set_pr(dir, &pr.number.to_string(), &pr);
}

pub fn merges(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join(MERGES))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

pub fn set_pushes(dir: &Path, branch: &str, pushes: &[(&str, &str)]) {
    let rows: Vec<Value> = pushes
        .iter()
        .map(|(actor, after)| json!({ "after": after, "actor": { "login": actor } }))
        .collect();
    let path = dir.join(format!("{}.pushes", branch.replace('/', "_")));
    std::fs::write(path, Value::Array(rows).to_string()).expect("write the pushes");
}
