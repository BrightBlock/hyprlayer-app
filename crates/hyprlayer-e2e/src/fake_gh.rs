use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::Sandbox;

// A GitHub-looking remote that never resolves; Fetch only fetches `origin`.
pub const GITHUB_REMOTE: &str = "https://github.invalid/e2e/demo.git";

/// Stages the `fake_gh` bin (`env!("CARGO_BIN_EXE_fake_gh")`) as the sandbox's gh; returns its
/// state dir. There `<ref>.json` (`set_pr`) answers `api graphql` and `pr view|list|merge|edit`,
/// `calls.log` records each call, and `FAIL`, `SECONDARY`, `RATE_LIMITED`, `RATE` and
/// `SLOW_ONCE` (a branch, answered 6 s late once) steer it.
pub fn stage(sandbox: &Sandbox, exe: &str) -> PathBuf {
    let dir = sandbox.root.join("gh-state");
    std::fs::create_dir_all(&dir).expect("create the gh state dir");
    sandbox.stage_binary("gh", Path::new(exe));
    dir
}

pub struct FakePr {
    pub number: u32,
    pub state: &'static str,
    pub is_draft: bool,
    pub base: &'static str,
    pub merge_state: &'static str,
    pub head_oid: Option<String>,
    pub head_owner: Option<&'static str>,
    pub checks: Vec<Value>,
}

impl FakePr {
    pub fn new(number: u32, state: &'static str) -> Self {
        FakePr {
            number,
            state,
            is_draft: false,
            base: "main",
            merge_state: "UNKNOWN",
            head_oid: None,
            head_owner: None,
            checks: Vec::new(),
        }
    }
}

pub fn set_pr(dir: &Path, reference: &str, pr: &FakePr) {
    let head_ref_name = if reference.bytes().all(|b| b.is_ascii_digit()) {
        ""
    } else {
        reference
    };
    let node = json!({
        "number": pr.number,
        "url": format!("https://github.com/e2e/demo/pull/{}", pr.number),
        "title": format!("E2E #{}", pr.number),
        "state": pr.state,
        "reviewDecision": "",
        "isDraft": pr.is_draft,
        "baseRefName": pr.base,
        "headRefName": head_ref_name,
        "headRefOid": pr.head_oid.as_deref().unwrap_or("@HEAD_OID@"),
        "mergeStateStatus": pr.merge_state,
        "isCrossRepository": pr.head_owner.is_some(),
        "headRepositoryOwner": pr.head_owner.map(|login| json!({ "login": login })),
        "latestReviews": { "nodes": [] },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": {
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": pr.checks,
        } } } }] },
    });
    let key = reference.replace('/', "_");
    let key = match pr.head_owner {
        Some(owner) => format!("{owner}:{key}"),
        None => key,
    };
    let path = dir.join(format!("{key}.json"));
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, node.to_string()).expect("write the gh state");
    std::fs::rename(&tmp, &path).expect("publish the gh state");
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
