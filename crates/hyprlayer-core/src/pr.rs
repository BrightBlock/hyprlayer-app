use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::gitops::GitHubRemote;
use crate::process::Exec;
use crate::store::ObservedPr;

pub use hyprlayer_models::workstream::{MergeMethod, PrState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChecksState {
    None,
    Pending,
    Passing,
    Failing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MergeState {
    Clean,
    Blocked,
    Behind,
    Dirty,
    Unstable,
    HasHooks,
    Draft,
    Unknown,
}

impl MergeState {
    fn parse(raw: &str) -> Self {
        match raw.to_ascii_uppercase().as_str() {
            "CLEAN" => MergeState::Clean,
            "BLOCKED" => MergeState::Blocked,
            "BEHIND" => MergeState::Behind,
            "DIRTY" => MergeState::Dirty,
            "UNSTABLE" => MergeState::Unstable,
            "HAS_HOOKS" => MergeState::HasHooks,
            "DRAFT" => MergeState::Draft,
            _ => MergeState::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    Pending,
}

impl ReviewState {
    fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_uppercase().as_str() {
            "APPROVED" => Some(ReviewState::Approved),
            "CHANGES_REQUESTED" => Some(ReviewState::ChangesRequested),
            "COMMENTED" => Some(ReviewState::Commented),
            "DISMISSED" => Some(ReviewState::Dismissed),
            "PENDING" => Some(ReviewState::Pending),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrReview {
    pub author: String,
    pub state: ReviewState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

impl ReviewDecision {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            s if s.eq_ignore_ascii_case("APPROVED") => Some(ReviewDecision::Approved),
            s if s.eq_ignore_ascii_case("CHANGES_REQUESTED") => {
                Some(ReviewDecision::ChangesRequested)
            }
            s if s.eq_ignore_ascii_case("REVIEW_REQUIRED") => Some(ReviewDecision::ReviewRequired),
            _ => None,
        }
    }
}

fn merge_flag(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Squash => "--squash",
        MergeMethod::Merge => "--merge",
        MergeMethod::Rebase => "--rebase",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckBucket {
    Pass,
    Fail,
    Pending,
    Skipping,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrCheck {
    pub name: String,
    pub bucket: CheckBucket,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrChecks {
    pub state: ChecksState,
    pub total: u32,
    pub passed: u32,
    pub failed: u32,
    pub pending: u32,
    pub skipped: u32,
    pub cancelled: u32,
    pub list: Vec<PrCheck>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrSummary {
    pub number: u32,
    pub title: String,
    pub head_ref_name: String,
    pub url: String,
    pub is_draft: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrStatus {
    pub number: u32,
    pub url: String,
    pub title: String,
    pub state: PrState,
    pub is_draft: bool,
    pub base_ref_name: String,
    pub head_ref_oid: String,
    pub merge_state: MergeState,
    pub checks: PrChecks,
    pub review_decision: Option<ReviewDecision>,
    pub reviews: Vec<PrReview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PrLookup {
    Unknown,
    NoPr,
    NotGitHub,
    Found {
        pr: PrStatus,
    },
    Failed {
        cause: PrLookupFailure,
        last: Option<PrStatus>,
    },
}

impl PrStatus {
    pub(crate) fn observed(&self) -> ObservedPr {
        ObservedPr {
            number: self.number,
            state: self.state,
        }
    }

    pub(crate) fn recorded(number: u32, state: PrState, url: String, head_ref_oid: String) -> Self {
        PrStatus {
            number,
            url,
            title: String::new(),
            state,
            is_draft: false,
            base_ref_name: String::new(),
            head_ref_oid,
            merge_state: MergeState::Unknown,
            checks: summarize(Vec::new()),
            review_decision: None,
            reviews: Vec::new(),
            merged_at: None,
        }
    }
}

impl PrLookup {
    pub fn known(&self) -> Option<&PrStatus> {
        match self {
            PrLookup::Found { pr } => Some(pr),
            PrLookup::Failed { last, .. } => last.as_ref(),
            PrLookup::Unknown | PrLookup::NoPr | PrLookup::NotGitHub => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PrLookupFailure {
    GhMissing,
    SignedOut,
    RateLimited { resumes_at: Option<f64> },
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quota {
    pub limit: u32,
    pub remaining: u32,
    pub reset_at: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrAnswer {
    pub pr: Option<PrStatus>,
    pub quota: Option<Quota>,
}

macro_rules! pr_fragment {
    () => {
        "fragment Pr on PullRequest {
  number url title state reviewDecision headRefName isCrossRepository headRepositoryOwner { login }
  isDraft baseRefName headRefOid mergeStateStatus mergedAt
  latestReviews(first: 50) { nodes { author { login } state } }
  commits(last: 1) { nodes { commit { statusCheckRollup { contexts(first: 100, after: $after) {
    pageInfo { hasNextPage endCursor }
    nodes { __typename
      ... on CheckRun { name status conclusion startedAt detailsUrl
                        checkSuite { app { slug } workflowRun { event workflow { name } } } }
      ... on StatusContext { context state startedAt: createdAt targetUrl } } } } } } }
}
"
    };
}

const BY_NUMBER: &str = concat!(
    pr_fragment!(),
    "query ByNumber($owner: String!, $repo: String!, $number: Int!, $after: String) {
  rateLimit { limit remaining resetAt }
  repository(owner: $owner, name: $repo) { pullRequest(number: $number) { ...Pr } }
}
"
);

const BY_BRANCH: &str = concat!(
    pr_fragment!(),
    "query ByBranch($owner: String!, $repo: String!, $branch: String!, $after: String) {
  rateLimit { limit remaining resetAt }
  repository(owner: $owner, name: $repo) {
    defaultBranchRef { name }
    pullRequests(headRefName: $branch, first: 30, orderBy: { field: CREATED_AT, direction: DESC }) { nodes { ...Pr } }
  }
}
"
);

#[derive(Deserialize)]
struct GqlBody {
    #[serde(default)]
    data: Option<serde_json::Value>,
    #[serde(default)]
    errors: Vec<GqlError>,
}

#[derive(Deserialize)]
struct GqlError {
    message: String,
}

#[derive(Deserialize)]
struct Nodes<T> {
    #[serde(default = "Vec::new")]
    nodes: Vec<T>,
}

impl<T> Default for Nodes<T> {
    fn default() -> Self {
        Nodes { nodes: Vec::new() }
    }
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRate {
    limit: u32,
    remaining: u32,
    reset_at: String,
}

impl From<RawRate> for Quota {
    fn from(r: RawRate) -> Self {
        Quota {
            limit: r.limit,
            remaining: r.remaining,
            reset_at: crate::store::epoch_ms_of_utc(&r.reset_at),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ByNumberData {
    #[serde(default)]
    rate_limit: Option<RawRate>,
    repository: Option<RawRepoByNumber>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRepoByNumber {
    pull_request: Option<RawPr>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ByBranchData {
    #[serde(default)]
    rate_limit: Option<RawRate>,
    repository: RawRepoByBranch,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRepoByBranch {
    #[serde(default)]
    default_branch_ref: Option<Named>,
    pull_requests: Nodes<RawPr>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPr {
    number: u32,
    url: String,
    title: String,
    state: String,
    #[serde(default)]
    review_decision: Option<String>,
    #[serde(default)]
    head_ref_name: String,
    #[serde(default)]
    is_cross_repository: bool,
    #[serde(default)]
    head_repository_owner: Option<RawLogin>,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    base_ref_name: String,
    #[serde(default)]
    head_ref_oid: String,
    #[serde(default)]
    merge_state_status: String,
    #[serde(default)]
    merged_at: Option<String>,
    #[serde(default)]
    latest_reviews: Nodes<RawReview>,
    #[serde(default)]
    commits: Nodes<RawCommitNode>,
}

#[derive(Deserialize)]
struct RawReview {
    #[serde(default)]
    author: Option<RawLogin>,
    #[serde(default)]
    state: String,
}

#[derive(Debug, Clone, Deserialize)]
struct RawLogin {
    login: String,
}

#[derive(Deserialize)]
struct RawCommitNode {
    commit: RawCommit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCommit {
    #[serde(default)]
    status_check_rollup: Option<RawRollup>,
}

#[derive(Deserialize)]
struct RawRollup {
    contexts: RawContexts,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawContexts {
    #[serde(default)]
    page_info: PageInfo,
    #[serde(default)]
    nodes: Vec<RollupEntry>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    #[serde(default)]
    has_next_page: bool,
    #[serde(default)]
    end_cursor: Option<String>,
}

impl RawPr {
    fn contexts(&mut self) -> Option<&mut RawContexts> {
        let commit = &mut self.commits.nodes.first_mut()?.commit;
        commit.status_check_rollup.as_mut().map(|r| &mut r.contexts)
    }

    fn next_page(&mut self) -> Result<Option<String>> {
        self.contexts()
            .map(|contexts| &contexts.page_info)
            .filter(|info| info.has_next_page)
            .map(|info| {
                info.end_cursor
                    .clone()
                    .ok_or_else(|| CoreError::OutputParse {
                        program: "gh".into(),
                        detail: "GitHub has more checks but didn't say where they start".into(),
                    })
            })
            .transpose()
    }

    fn append_page(&mut self, page: Option<RawPr>) -> Result<()> {
        let mut page = page.filter(|page| page.head_ref_oid == self.head_ref_oid);
        let (into, from) = self
            .contexts()
            .zip(page.as_mut().and_then(RawPr::contexts))
            .ok_or_else(|| CoreError::OutputParse {
                program: "gh".into(),
                detail: "the pull request changed while its checks were read".into(),
            })?;
        into.nodes.append(&mut from.nodes);
        into.page_info = std::mem::take(&mut from.page_info);
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RollupEntry {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    context: Option<String>,
    #[serde(default)]
    details_url: Option<String>,
    #[serde(default)]
    target_url: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    check_suite: Option<RawSuite>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSuite {
    #[serde(default)]
    app: Option<RawApp>,
    #[serde(default)]
    workflow_run: Option<RawRun>,
}

#[derive(Deserialize)]
struct RawApp {
    slug: String,
}

#[derive(Deserialize)]
struct RawRun {
    #[serde(default)]
    event: Option<String>,
    #[serde(default)]
    workflow: Option<Named>,
}

#[derive(PartialEq, Eq, Hash)]
enum CheckKey {
    Status(String),
    Run {
        app: String,
        name: String,
        workflow: String,
        event: String,
    },
}

impl RollupEntry {
    fn key(&self) -> CheckKey {
        if let Some(context) = &self.context {
            return CheckKey::Status(context.clone());
        }
        let suite = self.check_suite.as_ref();
        let run = suite.and_then(|s| s.workflow_run.as_ref());
        CheckKey::Run {
            app: suite
                .and_then(|s| s.app.as_ref())
                .map(|a| a.slug.clone())
                .unwrap_or_default(),
            name: self.name.clone().unwrap_or_default(),
            workflow: run
                .and_then(|r| r.workflow.as_ref())
                .map(|w| w.name.clone())
                .unwrap_or_default(),
            event: run.and_then(|r| r.event.clone()).unwrap_or_default(),
        }
    }
}

fn latest_runs(mut rollup: Vec<RollupEntry>) -> Vec<RollupEntry> {
    rollup.sort_by_cached_key(|e| {
        (
            std::cmp::Reverse(e.started_at.clone()),
            bucket(e) != CheckBucket::Fail,
        )
    });
    let mut seen = HashSet::new();
    rollup.retain(|e| seen.insert(e.key()));
    rollup
}

fn bucket(e: &RollupEntry) -> CheckBucket {
    let (raw, unknown) = match (&e.state, &e.status) {
        (Some(state), _) => (state.as_str(), CheckBucket::Pending),
        (None, Some(status)) if status.eq_ignore_ascii_case("COMPLETED") => {
            (e.conclusion.as_deref().unwrap_or(""), CheckBucket::Fail)
        }
        (None, status) => (status.as_deref().unwrap_or(""), CheckBucket::Pending),
    };
    match raw.to_ascii_uppercase().as_str() {
        "SUCCESS" => CheckBucket::Pass,
        "SKIPPED" | "NEUTRAL" | "STALE" => CheckBucket::Skipping,
        "ERROR" | "FAILURE" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE" => {
            CheckBucket::Fail
        }
        "CANCELLED" => CheckBucket::Cancel,
        _ => unknown,
    }
}

fn build_checks(rollup: Vec<RollupEntry>, pr_url: &str) -> Vec<PrCheck> {
    rollup
        .into_iter()
        .map(|e| {
            let bucket = bucket(&e);
            PrCheck {
                name: e.name.or(e.context).unwrap_or_else(|| "check".into()),
                bucket,
                url: check_url(pr_url, e.details_url.as_deref(), e.target_url.as_deref()),
            }
        })
        .collect()
}

fn check_url(pr_url: &str, details_url: Option<&str>, target_url: Option<&str>) -> Option<String> {
    if let Some(details) = details_url {
        return match check_run_id(details) {
            Some(id) => Some(format!("{pr_url}/checks?check_run_id={id}")),
            None => Some(details.to_string()),
        };
    }
    target_url.map(str::to_string)
}

fn check_run_id(details_url: &str) -> Option<u64> {
    let (_, rest) = details_url.rsplit_once("/job/")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn summarize(list: Vec<PrCheck>) -> PrChecks {
    let count = |b| list.iter().filter(|c| c.bucket == b).count() as u32;
    let (passed, failed, pending) = (
        count(CheckBucket::Pass),
        count(CheckBucket::Fail),
        count(CheckBucket::Pending),
    );
    let (skipped, cancelled) = (count(CheckBucket::Skipping), count(CheckBucket::Cancel));
    let state = if list.is_empty() {
        ChecksState::None
    } else if failed > 0 {
        ChecksState::Failing
    } else if pending > 0 {
        ChecksState::Pending
    } else {
        ChecksState::Passing
    };
    PrChecks {
        state,
        total: list.len() as u32,
        passed,
        failed,
        pending,
        skipped,
        cancelled,
        list,
    }
}

fn parse_state(raw: &str) -> PrState {
    match raw {
        s if s.eq_ignore_ascii_case("MERGED") => PrState::Merged,
        s if s.eq_ignore_ascii_case("CLOSED") => PrState::Closed,
        _ => PrState::Open,
    }
}

fn parse_pr(mut raw: RawPr) -> PrStatus {
    let contexts = raw
        .contexts()
        .map(|c| std::mem::take(&mut c.nodes))
        .unwrap_or_default();
    let checks = summarize(build_checks(latest_runs(contexts), &raw.url));
    let review_decision = raw
        .review_decision
        .as_deref()
        .and_then(ReviewDecision::parse);
    let reviews = raw
        .latest_reviews
        .nodes
        .into_iter()
        .filter_map(|r| {
            Some(PrReview {
                state: ReviewState::parse(&r.state)?,
                author: r.author.map_or_else(|| "ghost".into(), |a| a.login),
            })
        })
        .collect();
    PrStatus {
        number: raw.number,
        state: parse_state(&raw.state),
        is_draft: raw.is_draft,
        base_ref_name: raw.base_ref_name,
        head_ref_oid: raw.head_ref_oid,
        merge_state: MergeState::parse(&raw.merge_state_status),
        checks,
        review_decision,
        reviews,
        merged_at: raw
            .merged_at
            .as_deref()
            .and_then(crate::store::epoch_ms_of_utc),
        url: raw.url,
        title: raw.title,
    }
}

fn graphql_parse_error(e: serde_json::Error) -> CoreError {
    CoreError::OutputParse {
        program: "gh api graphql".into(),
        detail: e.to_string(),
    }
}

fn graphql_data<T: DeserializeOwned>(stdout: &str) -> Result<T> {
    let body: GqlBody = serde_json::from_str(stdout).map_err(graphql_parse_error)?;
    if !body.errors.is_empty() {
        let messages: Vec<_> = body.errors.into_iter().map(|e| e.message).collect();
        return Err(CoreError::Exec {
            program: "gh".into(),
            exit: Some(0),
            stderr_tail: messages.join("; "),
        });
    }
    serde_json::from_value(body.data.unwrap_or_default()).map_err(graphql_parse_error)
}

fn pr_by_number(stdout: &str) -> Result<(Option<RawPr>, Option<Quota>)> {
    let data: ByNumberData = graphql_data(stdout)?;
    Ok((
        data.repository.and_then(|r| r.pull_request),
        data.rate_limit.map(Quota::from),
    ))
}

fn pr_for_branch(
    stdout: &str,
    branch: &str,
    fork_owner: Option<&str>,
) -> Result<(Option<RawPr>, Option<Quota>)> {
    let data: ByBranchData = graphql_data(stdout)?;
    Ok((
        pick_for_branch(data.repository, branch, fork_owner),
        data.rate_limit.map(Quota::from),
    ))
}

fn pick_for_branch(repo: RawRepoByBranch, branch: &str, fork_owner: Option<&str>) -> Option<RawPr> {
    let default = repo.default_branch_ref.map(|r| r.name);
    let mut prs = repo.pull_requests.nodes;
    prs.sort_by_key(|p| !p.state.eq_ignore_ascii_case("OPEN"));
    prs.into_iter().find(|p| {
        p.head_ref_name == branch
            && match fork_owner {
                Some(owner) => {
                    p.is_cross_repository
                        && p.head_repository_owner
                            .as_ref()
                            .is_some_and(|o| o.login.eq_ignore_ascii_case(owner))
                }
                None => {
                    !p.is_cross_repository
                        && (p.state.eq_ignore_ascii_case("OPEN")
                            || default.as_deref() != Some(branch))
                }
            }
    })
}

#[derive(Clone, Copy)]
struct Target<'a> {
    host: Option<&'a str>,
    repo: Option<(&'a str, &'a str)>,
}

// The first ask leaves the repo to gh, whose own remote pick also skips hosts it has no login
// for. A retry names its remote's repo, so a query never pairs one host with another's repo.
fn target(remotes: &[GitHubRemote], attempt: usize) -> Target<'_> {
    let remote = remotes.get(attempt);
    Target {
        host: remote.and_then(GitHubRemote::api_host),
        repo: remote
            .filter(|_| attempt > 0)
            .and_then(|r| r.path.split_once('/')),
    }
}

async fn graphql(
    gh: &Path,
    dir: &Path,
    query: &str,
    vars: &[(&str, String)],
    target: Target<'_>,
    overlay: &[(String, String)],
) -> Result<String> {
    let mut exec = Exec::new(gh).cwd(dir).args(["api", "graphql"]);
    exec = match target.repo {
        Some((owner, name)) => exec
            .arg("-f")
            .arg(format!("owner={owner}"))
            .arg("-f")
            .arg(format!("repo={name}")),
        None => exec.args(["-F", "owner={owner}", "-F", "repo={repo}"]),
    };
    exec = exec.arg("-f").arg(format!("query={query}"));
    if let Some(host) = target.host {
        exec = exec.arg("--hostname").arg(host);
    }
    for (flag, var) in vars {
        exec = exec.arg(*flag).arg(var);
    }
    let out = exec
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run_unchecked()
        .await?;
    if out.exit_code == Some(0) {
        return Ok(out.stdout);
    }
    Err(CoreError::Exec {
        program: "gh".into(),
        exit: out.exit_code,
        stderr_tail: out.stderr.trim().to_string(),
    })
}

pub(crate) fn gh_found_no_github_remote(stderr: &str) -> bool {
    let s = stderr.to_lowercase();
    s.contains(
        "none of the git remotes configured for this repository point to a known github host",
    ) || s.contains("no git remotes found")
}

fn another_host_cannot_help(e: &CoreError) -> bool {
    let text = e.to_string();
    crate::runtime::pr_watcher::is_rate_limited(&text) || gh_found_no_github_remote(&text)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    pub host: String,
    pub owner: String,
    pub name: String,
}

impl std::fmt::Display for Repository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}/{}", self.host, self.owner, self.name)
    }
}

impl Repository {
    pub fn of_pr(url: &str) -> Result<Self> {
        let mut parts = url
            .split_once("://")
            .map_or("", |(_, rest)| rest)
            .split('/');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(host), Some(owner), Some(name), Some("pull")) => Ok(Repository {
                host: host.to_ascii_lowercase(),
                owner: owner.to_string(),
                name: name.to_string(),
            }),
            _ => Err(CoreError::OutputParse {
                program: "gh".into(),
                detail: format!("{url} is not a pull request's address"),
            }),
        }
    }

    fn target(&self) -> Target<'_> {
        Target {
            host: Some(&self.host),
            repo: Some((&self.owner, &self.name)),
        }
    }
}

pub(crate) async fn branch_head(
    gh: &Path,
    dir: &Path,
    repo: &Repository,
    branch: &str,
    overlay: &[(String, String)],
) -> Result<Option<String>> {
    #[derive(Deserialize)]
    struct Data {
        repository: RawBranch,
    }
    let vars = [("-f", format!("target=refs/heads/{branch}"))];
    let out = graphql(gh, dir, BRANCH_HEAD, &vars, repo.target(), overlay).await?;
    Ok(graphql_data::<Data>(&out)?.repository.head())
}

const BRANCH_HEAD: &str = "query BranchHead($owner: String!, $repo: String!, $target: String!) {
  repository(owner: $owner, name: $repo) { ref(qualifiedName: $target) { target { oid } } }
}
";

const MERGE_FACTS: &str = concat!(
    pr_fragment!(),
    "query MergeFacts($owner: String!, $repo: String!, $number: Int!, $target: String!, $after: String) {
  rateLimit { limit remaining resetAt }
  viewer { login }
  repository(owner: $owner, name: $repo) { ref(qualifiedName: $target) { target { oid } }
    pullRequest(number: $number) {
    ...Pr author { login } isMergeQueueEnabled mergeCommit { oid tree { oid } } } }
}
"
);

#[derive(Debug, Clone, PartialEq)]
pub struct MergeFacts {
    pub status: PrStatus,
    pub head_ref: String,
    pub fork: bool,
    pub author: Option<String>,
    pub viewer: String,
    pub github_queue: bool,
    pub merged: Option<MergeCommit>,
    pub target_head: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(from = "RawMergeCommit")]
pub struct MergeCommit {
    pub oid: String,
    pub tree: String,
}

#[derive(Deserialize)]
struct RawMergeCommit {
    oid: String,
    tree: RawOid,
}

#[derive(Deserialize)]
struct RawOid {
    oid: String,
}

impl From<RawMergeCommit> for MergeCommit {
    fn from(raw: RawMergeCommit) -> Self {
        MergeCommit {
            oid: raw.oid,
            tree: raw.tree.oid,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeFactsData {
    #[serde(default)]
    rate_limit: Option<RawRate>,
    viewer: RawLogin,
    repository: Option<RawRepoFacts>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRepoFacts {
    #[serde(flatten)]
    target: RawBranch,
    pull_request: Option<RawFacts>,
}

#[derive(Deserialize)]
struct RawBranch {
    r#ref: Option<RawTip>,
}

#[derive(Deserialize)]
struct RawTip {
    target: RawOid,
}

impl RawBranch {
    fn head(self) -> Option<String> {
        self.r#ref.map(|tip| tip.target.oid)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFacts {
    #[serde(flatten)]
    pr: RawPr,
    #[serde(default)]
    author: Option<RawLogin>,
    #[serde(default)]
    is_merge_queue_enabled: bool,
    #[serde(default)]
    merge_commit: Option<MergeCommit>,
}

pub async fn merge_facts(
    gh: &Path,
    dir: &Path,
    repo: &Repository,
    number: u32,
    target: Option<&str>,
    overlay: &[(String, String)],
) -> Result<(Option<MergeFacts>, Option<Quota>)> {
    let target = target.map_or(String::new(), |branch| format!("refs/heads/{branch}"));
    let vars = [
        ("-F", format!("number={number}")),
        ("-f", format!("target={target}")),
    ];
    let out = graphql(gh, dir, MERGE_FACTS, &vars, repo.target(), overlay).await?;
    let data: MergeFactsData = graphql_data(&out)?;
    let quota = data.rate_limit.map(Quota::from);
    let Some((mut raw, target_head)) = data
        .repository
        .and_then(|r| Some((r.pull_request?, r.target.head())))
    else {
        return Ok((None, quota));
    };
    let later = read_all_checks(gh, dir, &mut raw.pr, repo.target(), overlay).await?;
    let facts = MergeFacts {
        target_head,
        head_ref: raw.pr.head_ref_name.clone(),
        fork: raw.pr.is_cross_repository,
        author: raw.author.map(|a| a.login),
        viewer: data.viewer.login,
        github_queue: raw.is_merge_queue_enabled,
        merged: raw.merge_commit,
        status: parse_pr(raw.pr),
    };
    Ok((Some(facts), later.or(quota)))
}

#[derive(Debug, Clone, Deserialize)]
pub struct Push {
    pub after: String,
    #[serde(default)]
    actor: Option<RawLogin>,
}

const PUSHES_READ: usize = 100;

pub async fn pushes(
    gh: &Path,
    dir: &Path,
    repo: &Repository,
    head_ref: &str,
    overlay: &[(String, String)],
) -> Result<Vec<Push>> {
    let out = Exec::new(gh)
        .cwd(dir)
        .args(["api", "--method", "GET", "--hostname", &repo.host])
        .arg(format!("repos/{}/{}/activity", repo.owner, repo.name))
        .arg("-f")
        .arg(format!("ref=refs/heads/{head_ref}"))
        .arg("-F")
        .arg(format!("per_page={PUSHES_READ}"))
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run()
        .await?;
    serde_json::from_str(&out.stdout).map_err(|e| CoreError::OutputParse {
        program: "gh api".into(),
        detail: e.to_string(),
    })
}

pub fn pushed_only_by(login: &str, pushes: &[Push], head: &str, trusted: Option<&str>) -> bool {
    let Some(from) = pushes.iter().position(|p| p.after == head) else {
        return false;
    };
    let since = &pushes[from..];
    let known = since
        .iter()
        .position(|p| Some(p.after.as_str()) == trusted)
        .or((pushes.len() < PUSHES_READ).then_some(since.len()));
    known.is_some_and(|known| {
        since[..known].iter().all(|p| {
            p.actor
                .as_ref()
                .is_some_and(|a| a.login.eq_ignore_ascii_case(login))
        })
    })
}

async fn read_all_checks(
    gh: &Path,
    dir: &Path,
    pr: &mut RawPr,
    asked: Target<'_>,
    overlay: &[(String, String)],
) -> Result<Option<Quota>> {
    let mut quota = None;
    while let Some(after) = pr.next_page()? {
        let vars = [
            ("-F", format!("number={}", pr.number)),
            ("-f", format!("after={after}")),
        ];
        let out = graphql(gh, dir, BY_NUMBER, &vars, asked, overlay).await?;
        let (page, page_quota) = pr_by_number(&out)?;
        pr.append_page(page)?;
        quota = page_quota.or(quota);
    }
    Ok(quota)
}

pub async fn open_pr_of(
    gh: &Path,
    dir: &Path,
    repo: &Repository,
    branch: &str,
    overlay: &[(String, String)],
) -> Result<Option<PrStatus>> {
    let vars = [("-f", format!("branch={branch}"))];
    let out = graphql(gh, dir, BY_BRANCH, &vars, repo.target(), overlay).await?;
    let (pr, _) = pr_for_branch(&out, branch, None)?;
    Ok(pr.map(parse_pr).filter(|pr| pr.state == PrState::Open))
}

pub async fn pr_status(
    gh: &Path,
    worktree: &Path,
    pr_ref: &str,
    overlay: &[(String, String)],
) -> Result<PrAnswer> {
    let by_number =
        pr_ref.parse::<u32>().is_ok() && !crate::gitops::has_local_branch(worktree, pr_ref);
    let (query, vars) = if by_number {
        (BY_NUMBER, [("-F", format!("number={pr_ref}"))])
    } else {
        (BY_BRANCH, [("-f", format!("branch={pr_ref}"))])
    };
    let remotes = crate::gitops::lookup_remotes(worktree);
    let mut attempt = 0;
    let out = loop {
        let asked = target(&remotes, attempt);
        match graphql(gh, worktree, query, &vars, asked, overlay).await {
            Err(e) if attempt + 1 < remotes.len() && !another_host_cannot_help(&e) => {
                attempt += 1;
            }
            out => break out?,
        }
    };
    let asked = target(&remotes, attempt);
    let (first, quota) = if by_number {
        pr_by_number(&out)?
    } else {
        let fork_owner = remotes
            .get(attempt)
            .and_then(|base| crate::gitops::fork_owner(worktree, pr_ref, base));
        pr_for_branch(&out, pr_ref, fork_owner.as_deref())?
    };
    let Some(mut pr) = first else {
        return Ok(PrAnswer { pr: None, quota });
    };
    let later = read_all_checks(gh, worktree, &mut pr, asked, overlay).await?;
    Ok(PrAnswer {
        pr: Some(parse_pr(pr)),
        quota: later.or(quota),
    })
}

/// Just the PR's state, for sweeps that need nothing else; `None` when the number resolves to no PR.
pub async fn pr_state(
    gh: &Path,
    dir: &Path,
    pr_ref: &str,
    overlay: &[(String, String)],
) -> Result<Option<PrState>> {
    #[derive(Deserialize)]
    struct RawState {
        state: String,
    }
    let out = Exec::new(gh)
        .cwd(dir)
        .args(["pr", "view", pr_ref, "--json", "state"])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run_unchecked()
        .await?;
    if out.exit_code == Some(0) {
        let raw: RawState =
            serde_json::from_str(&out.stdout).map_err(|e| CoreError::OutputParse {
                program: "gh pr view".into(),
                detail: e.to_string(),
            })?;
        return Ok(Some(parse_state(&raw.state)));
    }
    let stderr = out.stderr.to_lowercase();
    if stderr.contains("no pull requests found")
        || stderr.contains("could not resolve to a pullrequest")
    {
        return Ok(None);
    }
    Err(CoreError::Exec {
        program: "gh".into(),
        exit: out.exit_code,
        stderr_tail: out.stderr.trim().to_string(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPrSummary {
    number: u32,
    title: String,
    head_ref_name: String,
    url: String,
    #[serde(default)]
    is_draft: bool,
}

impl From<RawPrSummary> for PrSummary {
    fn from(r: RawPrSummary) -> Self {
        PrSummary {
            number: r.number,
            title: r.title,
            head_ref_name: r.head_ref_name,
            url: r.url,
            is_draft: r.is_draft,
        }
    }
}

pub async fn list_open_prs(
    gh: &Path,
    dir: &Path,
    query: &str,
    limit: u32,
    overlay: &[(String, String)],
) -> Result<Vec<PrSummary>> {
    let limit = limit.to_string();
    let mut args = vec![
        "pr",
        "list",
        "--state",
        "open",
        "--limit",
        &limit,
        "--json",
        "number,title,headRefName,url,isDraft",
    ];
    let query = query.trim();
    if !query.is_empty() {
        args.push("--search");
        args.push(query);
    }
    let out = Exec::new(gh)
        .cwd(dir)
        .args(args)
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run()
        .await?;
    parse_pr_list(&out.stdout)
}

fn parse_pr_list(stdout: &str) -> Result<Vec<PrSummary>> {
    let raw: Vec<RawPrSummary> =
        serde_json::from_str(stdout).map_err(|e| CoreError::OutputParse {
            program: "gh pr list".into(),
            detail: e.to_string(),
        })?;
    Ok(raw.into_iter().map(PrSummary::from).collect())
}

pub async fn pr_summary(
    gh: &Path,
    dir: &Path,
    pr_ref: &str,
    overlay: &[(String, String)],
) -> Result<Option<PrSummary>> {
    let out = Exec::new(gh)
        .cwd(dir)
        .args([
            "pr",
            "view",
            pr_ref,
            "--json",
            "number,title,headRefName,url,isDraft",
        ])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run_unchecked()
        .await?;

    if out.exit_code == Some(0) {
        let raw: RawPrSummary =
            serde_json::from_str(&out.stdout).map_err(|e| CoreError::OutputParse {
                program: "gh pr view".into(),
                detail: e.to_string(),
            })?;
        return Ok(Some(raw.into()));
    }
    let stderr = out.stderr.to_lowercase();
    if stderr.contains("no pull requests found") || stderr.contains("could not resolve") {
        return Ok(None);
    }
    Err(CoreError::Exec {
        program: "gh".into(),
        exit: out.exit_code,
        stderr_tail: out.stderr.trim().to_string(),
    })
}

pub async fn merge_pr(
    gh: &Path,
    worktree: &Path,
    pr_ref: &str,
    method: MergeMethod,
    auto: bool,
    overlay: &[(String, String)],
) -> Result<()> {
    let mut args = vec!["pr", "merge", pr_ref, merge_flag(method)];
    if auto {
        args.push("--auto");
    }
    Exec::new(gh)
        .cwd(worktree)
        .args(args)
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(60))
        .run()
        .await?;
    Ok(())
}

pub async fn merge_pinned(
    gh: &Path,
    dir: &Path,
    repo: &Repository,
    number: u32,
    method: MergeMethod,
    head: &str,
    overlay: &[(String, String)],
) -> Result<()> {
    Exec::new(gh)
        .cwd(dir)
        .args(["pr", "merge", &number.to_string(), merge_flag(method)])
        .args(["--match-head-commit", head, "--repo", &repo.to_string()])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(60))
        .run()
        .await?;
    Ok(())
}

pub async fn retarget(
    gh: &Path,
    dir: &Path,
    repo: &Repository,
    number: u32,
    base: &str,
    overlay: &[(String, String)],
) -> Result<()> {
    Exec::new(gh)
        .cwd(dir)
        .args(["pr", "edit", &number.to_string(), "--base", base])
        .args(["--repo", &repo.to_string()])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run()
        .await?;
    Ok(())
}

pub async fn edit_pr_base(
    gh: &Path,
    worktree: &Path,
    pr_ref: &str,
    base: &str,
    overlay: &[(String, String)],
) -> Result<()> {
    let base = base.trim_prefix("origin/");
    Exec::new(gh)
        .cwd(worktree)
        .args(["pr", "edit", pr_ref, "--base", base])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run()
        .await?;
    Ok(())
}

pub async fn github_login(gh: &Path, overlay: &[(String, String)]) -> Option<String> {
    let out = Exec::new(gh)
        .args(["api", "user", "--jq", ".login"])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(20))
        .run_unchecked()
        .await
        .ok()?;
    if out.exit_code != Some(0) {
        return None;
    }
    let login = out.stdout.trim();
    (!login.is_empty()).then(|| login.to_string())
}
