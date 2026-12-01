use std::path::Path;

use serde_json::{json, Value};

// A GitHub-looking remote that never resolves; Fetch only fetches `origin`.
pub const GITHUB_REMOTE: &str = "https://github.invalid/e2e/demo.git";

pub fn script(state_dir: &Path) -> String {
    format!(
        r##"#!/bin/sh
dir="{dir}"
{{ printf '%s ' "$@" | tr '\n' ' '; echo; }} >> "$dir/calls.log"
[ "$1" = "--version" ] && {{ echo "gh version 2.81.0 (2026-01-01)"; exit 0; }}
[ -f "$dir/FAIL" ] && {{ echo "HTTP 502: Bad Gateway" >&2; exit 1; }}
if [ -f "$dir/SECONDARY" ]; then
  echo "gh: You have exceeded a secondary rate limit. Please wait a few minutes before you try again." >&2
  exit 1
fi
if [ -f "$dir/RATE_LIMITED" ]; then
  echo '{{"data":null,"errors":[{{"type":"RATE_LIMITED","message":"API rate limit already exceeded for user ID 1."}}]}}'
  echo "gh: API rate limit already exceeded for user ID 1." >&2
  exit 1
fi
if [ "$1" = "api" ]; then
  case "$2" in user/repos*)
    [ -f "$dir/SLOW_REPOS" ] && sleep "$(cat "$dir/SLOW_REPOS")"
    if [ -f "$dir/user_repos.json" ]; then cat "$dir/user_repos.json"; else echo '[]'; fi
    exit 0 ;;
  esac
fi
node_for() {{
  key=$(printf '%s' "$1" | tr '/' '_')
  [ -f "$dir/$key.json" ] || return 1
  oid=$(git rev-parse -q --verify "refs/heads/$1" 2>/dev/null || git rev-parse -q --verify HEAD 2>/dev/null)
  sed "s/@HEAD_OID@/$oid/g" "$dir/$key.json"
}}
if [ "$1" = "api" ] && [ "$2" = "graphql" ]; then
  number=""; branch=""; host=""; prev=""
  for arg in "$@"; do
    case "$arg" in
      number=*) number="${{arg#number=}}" ;;
      branch=*) branch="${{arg#branch=}}" ;;
    esac
    [ "$prev" = "--hostname" ] && host="$arg"
    prev="$arg"
  done
  if [ -n "$host" ] && [ "$host" != "github.invalid" ]; then
    printf "gh: No such type PullRequest, so it can't be a fragment condition\nField 'rateLimit' doesn't exist on type 'Query'\nField 'repository' doesn't exist on type 'Query'\n" >&2
    exit 1
  fi
  rate='{{"limit":5000,"remaining":5000,"resetAt":"2099-01-01T00:00:00Z"}}'
  [ -f "$dir/RATE" ] && rate=$(cat "$dir/RATE")
  if [ -n "$number" ]; then
    if node=$(node_for "$number"); then
      printf '{{"data":{{"rateLimit":%s,"repository":{{"pullRequest":%s}}}}}}\n' "$rate" "$node"
      exit 0
    fi
    printf '{{"data":{{"repository":{{"pullRequest":null}}}},"errors":[{{"type":"NOT_FOUND","path":["repository","pullRequest"],"message":"Could not resolve to a PullRequest with the number of %s."}}]}}\n' "$number"
    echo "gh: Could not resolve to a PullRequest with the number of $number." >&2
    exit 1
  fi
  key=$(printf '%s' "$branch" | tr '/' '_')
  oid=$(git rev-parse -q --verify "refs/heads/$branch" 2>/dev/null || git rev-parse -q --verify HEAD 2>/dev/null)
  nodes=""
  for f in "$dir/$key.json" "$dir"/*:"$key.json"; do
    [ -f "$f" ] && nodes="$nodes${{nodes:+,}}$(sed "s/@HEAD_OID@/$oid/g" "$f")"
  done
  if [ -f "$dir/SLOW_ONCE" ] && [ "$(cat "$dir/SLOW_ONCE")" = "$branch" ]; then
    rm -f "$dir/SLOW_ONCE"
    sleep 6
  fi
  printf '{{"data":{{"rateLimit":%s,"repository":{{"defaultBranchRef":{{"name":"main"}},"pullRequests":{{"nodes":[%s]}}}}}}}}\n' "$rate" "$nodes"
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "merge" ]; then
  number="${{3##*/}}"
  for f in "$dir"/*.json; do
    grep -q "\"number\":$number," "$f" || continue
    sed 's/"state":"OPEN"/"state":"MERGED"/' "$f" > "$f.merging" && mv "$f.merging" "$f"
  done
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "edit" ] && [ "$4" = "--base" ]; then
  for f in "$dir"/*.json; do
    grep -q "\"number\":$3," "$f" || continue
    sed "s/\"baseRefName\":\"[^\"]*\"/\"baseRefName\":\"$5\"/" "$f" > "$f.editing" && mv "$f.editing" "$f"
  done
  exit 0
fi
[ "$1" = "api" ] && [ "$2" = "user" ] && {{ echo '{{"login":"{user}"}}'; exit 0; }}
case "$1 $2" in
  "api user/orgs"*) echo '[{{"login":"{org}"}}]'; exit 0 ;;
  "api user/repos"*) echo '[]'; exit 0 ;;
esac
# `repo create <owner>/<name> --private|--public --source <path> --remote origin`: the remote is a
# bare repository in this dir, so the push that follows lands locally.
if [ "$1" = "repo" ] && [ "$2" = "create" ]; then
  remote="$dir/remotes/$3.git"
  mkdir -p "$(dirname "$remote")" && git init --quiet --bare "$remote" || exit 1
  git -C "$6" remote add origin "$remote" || exit 1
  echo "https://github.com/$3"
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "list" ]; then
  search=""; prev=""
  for arg in "$@"; do
    [ "$prev" = "--search" ] && search="$arg"
    prev="$arg"
  done
  seen=" "; out=""
  for f in "$dir"/*.json; do
    [ -f "$f" ] && grep -q '"state":"OPEN"' "$f" || continue
    number=$(sed -n 's/.*"number":\([0-9]*\),.*/\1/p' "$f")
    case "$seen" in *" $number "*) continue ;; esac
    title=$(sed -n 's/.*"title":"\([^"]*\)".*/\1/p' "$f")
    [ -z "$search" ] || printf '%s' "$title" | grep -qiF -- "$search" || continue
    seen="$seen$number "
    out="$out${{out:+,}}$(cat "$f")"
  done
  printf '[%s]\n' "$out"
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  key=$(printf '%s' "$3" | tr '/' '_')
  [ -f "$dir/$key.json" ] && {{ cat "$dir/$key.json"; exit 0; }}
  echo "GraphQL: Could not resolve to a PullRequest with the number of $3." >&2
  exit 1
fi
echo "e2e gh stub: unsupported: $*" >&2
exit 1
"##,
        dir = state_dir.display(),
        user = OWNER,
        org = ORG,
    )
}

/// The signed-in account `api user` answers, and its one organization.
pub const OWNER: &str = "e2e";
pub const ORG: &str = "e2e-org";

/// The bare repository `repo create <owner>/<name>` made.
pub fn remote(dir: &Path, owner: &str, name: &str) -> std::path::PathBuf {
    dir.join("remotes").join(owner).join(format!("{name}.git"))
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
    /// `E2E #<number>` when unset.
    pub title: Option<&'static str>,
    /// The head branch of a PR keyed by its number, which otherwise has none.
    pub head: Option<&'static str>,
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
            title: None,
            head: None,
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
