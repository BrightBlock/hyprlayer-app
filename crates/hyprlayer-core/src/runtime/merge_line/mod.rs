mod combine;
pub(crate) mod runner;
mod view;

use std::path::{Path, PathBuf};

use hyprlayer_models::{
    AgentCaller, AgentControlLevel, MergeApproval, MergeJoinPreview, MergeLine, MergeMethod,
    MergePlace, MergePlaces, MergeRefusal, NoticeAbout, RuntimeEvent, Session, UiRequest,
    WorkstreamStatus,
};

use super::HyprlayerRuntime;
use super::agent_control::AgentIdentity;
use super::pr_watcher::{PrBudget, cached_lookup_any_ref, failure_cause};
use super::scripts::StartedBy;
use super::workstreams::WorkstreamPrStatusRequest;
use crate::error::{CoreError, Result};
use crate::merge_line::{
    Awaits, Check, Entry, Line, Note, Status, Stop, refused, status_fingerprint,
};
use crate::pr::{
    self, ChecksState, MergeFacts, PrLookup, PrLookupFailure, PrState, PrStatus, Repository,
};
use crate::process::binaries::BinaryKind;
use crate::repo_settings;
use crate::store::{Workstream, now_ms};

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(result) => result,
        Err(join_err) => Err(CoreError::Io(std::io::Error::other(join_err.to_string()))),
    }
}

const MERGE_ENDS: std::time::Duration = std::time::Duration::from_secs(90);

pub struct MergeLineService<'a> {
    runtime: &'a HyprlayerRuntime,
}

impl HyprlayerRuntime {
    pub fn merge_lines(&self) -> MergeLineService<'_> {
        MergeLineService { runtime: self }
    }
}

impl MergeLineService<'_> {
    pub async fn list(&self, project_path: &str) -> Result<Vec<MergeLine>> {
        let (db, path) = (self.runtime.db.clone(), project_path.to_string());
        blocking(move || {
            let workstreams = db.list_workstreams(&path, true)?;
            Ok(db
                .merge_lines(&path)?
                .iter()
                .map(|line| view::line(line, &workstreams))
                .collect())
        })
        .await
    }

    pub async fn method(&self, project_path: &str) -> Result<MergeMethod> {
        let repo = PathBuf::from(project_path);
        blocking(move || Ok(repo_settings::read(&repo)?.merge.method())).await
    }

    pub async fn set_method(&self, project_path: &str, method: MergeMethod) -> Result<()> {
        let repo = PathBuf::from(project_path);
        blocking(move || repo_settings::set_merge_method(&repo, method)).await
    }

    pub async fn preview(&self, workstream_id: &str) -> Result<MergeJoinPreview> {
        let item = self.runtime.workstreams().find(workstream_id).await?;
        let default = self.method(&item.project_path).await?;
        let (db, path) = (self.runtime.db.clone(), item.project_path.clone());
        let (lines, workstreams) =
            blocking(move || Ok((db.merge_lines(&path)?, db.list_workstreams(&path, false)?)))
                .await?;
        if let Some((line, entry)) = lines
            .iter()
            .find_map(|line| line.entry(workstream_id).map(|entry| (line, entry)))
        {
            return Ok(MergeJoinPreview {
                target: line.target.clone(),
                method: entry.method,
                places: line.places(entry),
                refusal: None,
            });
        }
        let refusal = |refusal, target| MergeJoinPreview {
            target,
            method: default,
            places: MergePlaces::default(),
            refusal: Some(refusal),
        };
        let lookup = self
            .runtime
            .workstreams()
            .pr_status(WorkstreamPrStatusRequest {
                id: item.id.clone(),
            })
            .await?;
        let Some(pr) = lookup.known() else {
            return Ok(refusal(MergeRefusal::NoPr, String::new()));
        };
        let base = pr.base_ref_name.clone();
        if pr.state != PrState::Open {
            return Ok(refusal(MergeRefusal::NotOpen, base));
        }
        if pr.is_draft {
            return Ok(refusal(MergeRefusal::Draft, base));
        }
        let repo = Repository::of_pr(&pr.url)?;
        let entry = Entry {
            workstream_id: item.id.clone(),
            pr: pr.number,
            url: pr.url.clone(),
            title: item.title.clone(),
            head_ref: Some(item.branch.clone()),
            base_ref: base.clone(),
            method: default,
            status: Status::Waiting,
            trusted: None,
            was_on: None,
            went_out: None,
            note: Note::default(),
            refusals: 0,
            checks_pending: false,
            awaits: Awaits::default(),
            prior: None,
        };
        let stacked = lines.iter().find(|line| line.below(&entry).is_some());
        let open_below = workstreams.iter().any(|w| {
            w.id != item.id
                && w.branch == base
                && w.observed_pr.is_some_and(|o| o.state == PrState::Open)
        });
        if stacked.is_none() && open_below {
            return Ok(refusal(MergeRefusal::BaseNotInLine, base));
        }
        let line = stacked
            .or_else(|| lines.iter().find(|line| line.target == base))
            .cloned()
            .unwrap_or_else(|| Line::new(&item.project_path, repo.clone(), &base));
        if !line.takes(&repo) {
            return Ok(refusal(MergeRefusal::OtherRepository, base));
        }
        Ok(MergeJoinPreview {
            places: line.places(&entry),
            target: line.target,
            method: default,
            refusal: None,
        })
    }

    pub async fn join(
        &self,
        workstream_id: &str,
        place: MergePlace,
        method: Option<MergeMethod>,
        by: StartedBy,
    ) -> Result<MergeLine> {
        let item = self.runtime.workstreams().find(workstream_id).await?;
        if item.status == WorkstreamStatus::Archived {
            return Err(CoreError::WorkstreamArchived { title: item.title });
        }
        let method = match method {
            Some(method) => method,
            None => self.method(&item.project_path).await?,
        };
        let status = self.pr_of(&item).await?;
        let (number, repo) = (status.number, Repository::of_pr(&status.url)?);
        let facts = self.facts(&item.project_path, &repo, number, None).await?;
        let target = self.target_of(&item, &repo, &facts).await?;
        if by == StartedBy::Lead
            && !self
                .is_the_users_own(&item.project_path, &repo, &facts, None)
                .await
        {
            return Err(refused(
                MergeRefusal::UserOnly,
                format!(
                    "#{number} has work by someone else, so only the user puts it in the queue."
                ),
            ));
        }
        let head = facts.status.head_ref_oid.clone();
        let fp = status_fingerprint(&facts.status);
        let entry = Entry {
            workstream_id: item.id.clone(),
            pr: number,
            url: facts.status.url.clone(),
            title: facts.status.title.clone(),
            head_ref: (!facts.fork).then(|| facts.head_ref.clone()),
            base_ref: facts.status.base_ref_name.clone(),
            method,
            status: Status::Waiting,
            trusted: Some(head.clone()),
            was_on: None,
            went_out: None,
            note: Note::default(),
            refusals: 0,
            checks_pending: facts.status.checks.state == ChecksState::Pending,
            awaits: Awaits::default(),
            prior: None,
        };
        let (path, ws) = (item.project_path.clone(), item.id.clone());
        self.edit(&item.project_path, move |lines| {
            let target = lines
                .iter()
                .find(|line| line.below(&entry).is_some())
                .map_or(target, |line| line.target.clone());
            for line in lines.iter_mut().filter(|line| line.target != target) {
                line.leave(&ws, now_ms());
            }
            let line = match lines.iter().position(|line| line.target == target) {
                Some(at) => &mut lines[at],
                None => {
                    lines.push(Line::new(&path, repo.clone(), &target));
                    lines.last_mut().expect("the line just added")
                }
            };
            if !line.takes(&repo) {
                return Err(refused(
                    MergeRefusal::OtherRepository,
                    format!(
                        "This queue merges in {}, and #{number} is in {repo}.",
                        line.repo
                    ),
                ));
            }
            line.repo = repo;
            line.put(entry, &place)?;
            line.clear_stale_prior(&ws, &head, &fp);
            Ok(target)
        })
        .await
    }

    pub async fn move_entry(&self, workstream_id: &str, place: MergePlace) -> Result<MergeLine> {
        let item = self.runtime.workstreams().find(workstream_id).await?;
        let ws = item.id.clone();
        self.edit(&item.project_path, move |lines| {
            let line = lines
                .iter_mut()
                .find(|line| line.entry(&ws).is_some())
                .ok_or_else(|| refused(MergeRefusal::NotInLine, "It isn't in the queue."))?;
            let entry = line.entry(&ws).expect("the entry just found").clone();
            line.put(entry, &place)?;
            Ok(line.target.clone())
        })
        .await
    }

    pub async fn take_out(&self, workstream_id: &str) -> Result<MergeLine> {
        let item = self.runtime.workstreams().find(workstream_id).await?;
        let ws = item.id.clone();
        self.edit(&item.project_path, move |lines| {
            let line = lines
                .iter_mut()
                .find(|line| line.holds(&ws))
                .ok_or_else(|| refused(MergeRefusal::NotInLine, "It isn't in the queue."))?;
            line.take_out(&ws)?;
            Ok(line.target.clone())
        })
        .await
    }

    pub async fn approve(
        &self,
        project_path: &str,
        target: &str,
        approval: MergeApproval,
    ) -> Result<MergeLine> {
        let target = target.to_string();
        self.edit(project_path, move |lines| {
            lines
                .iter_mut()
                .find(|line| line.target == target)
                .ok_or_else(|| refused(MergeRefusal::NotInLine, "Nothing is in the queue."))?
                .approve(&approval)?;
            Ok(target)
        })
        .await
    }

    pub async fn resume(
        &self,
        project_path: &str,
        target: &str,
        approval: Option<MergeApproval>,
    ) -> Result<MergeLine> {
        let (holding, check) = self.hold_check(project_path).await?;
        let named = target.to_string();
        let approves = move |lines: &mut Vec<Line>| {
            let Some(line) = lines.iter_mut().find(|line| line.target == named) else {
                return Ok(Ok(None));
            };
            line.use_check(&check, false, now_ms());
            Ok(line.approves(approval.as_ref()))
        };
        let command = self.change(project_path, approves).await??;
        let named = target.to_string();
        let start = move |lines: &mut Vec<Line>| {
            Ok(lines
                .iter_mut()
                .find(|line| line.target == named)
                .and_then(|line| line.stop.take()))
        };
        let stop = self.change_approving(project_path, command, start).await?;
        drop(holding);
        resumed(target, stop, "the user");
        self.kicked(project_path, target.to_string()).await
    }

    pub async fn resume_for_lead(
        &self,
        project_path: &str,
        target: &str,
        lead: &AgentIdentity,
    ) -> Result<MergeLine> {
        let (holding, check) = self.hold_check(project_path).await?;
        self.runtime.agent_control().check_bypass_lead(lead).await?;
        let named = target.to_string();
        let start = move |lines: &mut Vec<Line>| {
            let line = lines
                .iter_mut()
                .find(|line| line.target == named)
                .ok_or_else(|| {
                    refused(
                        MergeRefusal::NotInLine,
                        format!("This project has no merge queue for {named}."),
                    )
                })?;
            Ok(line.lead_resumes(&check, now_ms()))
        };
        let stop = self.change(project_path, start).await??;
        drop(holding);
        resumed(target, stop, "the project's Lead");
        self.kicked(project_path, target.to_string()).await
    }

    // WHY: held across a read of the check and what is saved because of it, so no save gets between.
    pub(crate) async fn hold_check(
        &self,
        project_path: &str,
    ) -> Result<(tokio::sync::MutexGuard<'_, ()>, Check)> {
        let holding = self.runtime.merge_runners.check.lock().await;
        let (db, path) = (self.runtime.db.clone(), project_path.to_string());
        let check = blocking(move || {
            let file = repo_settings::read(Path::new(&path))?.scripts.check;
            Ok(Check::new(db.approved_check(&path)?, file))
        })
        .await?;
        Ok((holding, check))
    }

    pub(crate) async fn check(&self, project_path: &str) -> Result<Check> {
        Ok(self.hold_check(project_path).await?.1)
    }

    pub(crate) async fn save_check(
        &self,
        project_path: &str,
        check: Option<String>,
        write: impl Future<Output = Result<()>>,
    ) -> Result<()> {
        let saving = self.runtime.merge_runners.check.lock().await;
        write.await?;
        let Some(check) = check else {
            return Ok(());
        };
        let (db, path) = (self.runtime.db.clone(), project_path.to_string());
        let lines = blocking(move || {
            db.approve_check(&path, &check)?;
            db.merge_lines(&path)
        })
        .await?;
        drop(saving);
        lines
            .iter()
            .filter(|line| line.has_work())
            .for_each(|line| self.kick(&line.project_path, &line.target));
        Ok(())
    }

    fn kick(&self, project: &str, target: &str) {
        self.runtime
            .merge_runners
            .kick(self.runtime, project, target);
    }

    pub(crate) async fn kick_all(&self) {
        let db = self.runtime.db.clone();
        let lines = blocking(move || {
            let projects = db.merge_line_projects()?;
            let lines: Result<Vec<Vec<Line>>> =
                projects.iter().map(|path| db.merge_lines(path)).collect();
            Ok(lines?.concat())
        })
        .await;
        match lines {
            Ok(lines) => lines
                .iter()
                .filter(|line| line.has_work())
                .for_each(|line| self.kick(&line.project_path, &line.target)),
            Err(e) => tracing::warn!("merge lines were not read: {e}"),
        }
    }

    pub(crate) async fn kick_for(&self, workstream_id: &str) {
        let Some((_, PrLookup::Found { pr })) =
            cached_lookup_any_ref(&self.runtime.watchers.pr_cache, workstream_id)
        else {
            return;
        };
        let Ok(item) = self.runtime.workstreams().find(workstream_id).await else {
            return;
        };
        let (db, path) = (self.runtime.db.clone(), item.project_path.clone());
        let lines = blocking(move || db.merge_lines(&path))
            .await
            .unwrap_or_default();
        if lines
            .iter()
            .any(|line| line.entry(workstream_id).is_some_and(|e| e.prior.is_some()))
        {
            let ws = workstream_id.to_string();
            let head = pr.head_ref_oid.clone();
            let fp = status_fingerprint(&pr);
            let _ = self
                .change(&item.project_path, move |lines| {
                    for line in lines.iter_mut() {
                        line.clear_stale_prior(&ws, &head, &fp);
                    }
                    Ok(())
                })
                .await;
        }
        for line in lines {
            if line.has_work() && line.should_wake_for(workstream_id, &pr) {
                self.kick(&line.project_path, &line.target);
            }
        }
    }

    pub(crate) async fn project_leaves(&self, project_path: &str) {
        let read = || {
            let (db, path) = (self.runtime.db.clone(), project_path.to_string());
            async {
                blocking(move || db.merge_lines(&path))
                    .await
                    .unwrap_or_default()
            }
        };
        let deadline = tokio::time::Instant::now() + MERGE_ENDS;
        while read().await.iter().any(|line| line.ask.is_some())
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        let tasks = self.runtime.merge_runners.take(project_path);
        let by = std::time::Instant::now() + std::time::Duration::from_secs(10);
        super::shutdown::stop_tasks(tasks, by).await;
        if let Ok(git) = runner::git(self.runtime, project_path).await {
            for line in read().await {
                let dir = runner::checkout(self.runtime, project_path, &line.target);
                git.forget(&dir, &line.target).await;
            }
        }
    }

    pub(crate) async fn tell_agent(&self, project_path: &str, target: &str, entry: &Entry) -> bool {
        let settings = self.runtime.settings.get().await;
        if settings.agent_control.level == AgentControlLevel::Off {
            return false;
        }
        let Some(text) = note(entry, target) else {
            return false;
        };
        let sessions = self
            .runtime
            .sessions()
            .list(&entry.workstream_id)
            .await
            .unwrap_or_default();
        let session = sessions
            .into_iter()
            .filter(|s| !s.lead && s.archived_at.is_none() && s.provider_session_id.is_some())
            .max_by(|a, b| {
                let at = |s: &Session| s.last_active_at.unwrap_or(s.started_at);
                at(a).total_cmp(&at(b))
            })
            .map(|s| AgentCaller::Session { session_id: s.id });
        let terminal = || {
            let agents = self.runtime.pty_agents.list(Some(&entry.workstream_id));
            agents
                .into_iter()
                .rfind(|agent| agent.hooked)
                .map(|agent| AgentCaller::Terminal {
                    terminal_id: agent.terminal_id,
                })
        };
        let Some(agent) = session.or_else(terminal) else {
            return false;
        };
        let project = project_path.to_string();
        self.runtime
            .agent_control()
            .notify_spawner_guarded(agent, project, text, None, None);
        true
    }

    pub(crate) async fn pr_changed(&self, item: &Workstream, now: Option<u32>) {
        let ws = item.id.clone();
        let left = self
            .change(&item.project_path, move |lines| {
                lines
                    .iter_mut()
                    .filter(|line| {
                        (now.is_none() || line.pr_of(&ws) != now)
                            && (line.entry(&ws).is_some()
                                || !line.out.iter().any(|e| {
                                    e.workstream_id == ws
                                        && matches!(
                                            e.status,
                                            crate::merge_line::Status::Merged { .. }
                                        )
                                }))
                    })
                    .for_each(|line| line.leave(&ws, now_ms()));
                Ok(())
            })
            .await;
        match left {
            Ok(()) => self.kick_all().await,
            Err(e) => tracing::warn!("{} could not leave its merge line: {e}", item.id),
        }
    }

    async fn edit(
        &self,
        project_path: &str,
        edit: impl FnOnce(&mut Vec<Line>) -> Result<String> + Send + 'static,
    ) -> Result<MergeLine> {
        let target = self.change(project_path, edit).await?;
        self.kicked(project_path, target).await
    }

    async fn kicked(&self, project_path: &str, target: String) -> Result<MergeLine> {
        self.kick(project_path, &target);
        let line = self
            .list(project_path)
            .await?
            .into_iter()
            .find(|line| line.target == target);
        Ok(line.unwrap_or_else(|| view::empty(project_path.to_string(), target)))
    }

    pub(crate) async fn change<T: Send + 'static>(
        &self,
        project_path: &str,
        edit: impl FnOnce(&mut Vec<Line>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.change_approving(project_path, None, edit).await
    }

    async fn change_approving<T: Send + 'static>(
        &self,
        project_path: &str,
        check: Option<String>,
        edit: impl FnOnce(&mut Vec<Line>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        if self.runtime.coordinator.is_stopped() {
            return Err(CoreError::RuntimeStopped);
        }
        let (db, path) = (self.runtime.db.clone(), project_path.to_string());
        let (out, changed, asks) =
            blocking(move || db.edit_merge_lines(&path, check.as_deref(), edit)).await?;
        for target in changed {
            let _ = self.runtime.events.send(RuntimeEvent::MergeLineChanged {
                project_path: project_path.to_string(),
                target,
            });
        }
        for ask in asks {
            let _ = self.runtime.events.send(RuntimeEvent::UiRequested {
                request: UiRequest::Notify {
                    workstream_id: ask.workstream_id,
                    title: ask.title.into(),
                    body: ask.body,
                    session_id: None,
                    terminal_id: None,
                    from_lead: false,
                    about: Some(NoticeAbout::MergeQueue {
                        project_path: project_path.to_string(),
                    }),
                    asking: None,
                },
            });
        }
        Ok(out)
    }

    async fn pr_of(&self, item: &Workstream) -> Result<PrStatus> {
        let lookup = self
            .runtime
            .workstreams()
            .pr_status(WorkstreamPrStatusRequest {
                id: item.id.clone(),
            })
            .await?;
        match lookup {
            PrLookup::Failed { cause, last: None } => Err(lookup_failed(&cause)),
            lookup => lookup.known().cloned().ok_or_else(|| {
                refused(
                    MergeRefusal::NoPr,
                    format!("{} has no pull request.", item.title),
                )
            }),
        }
    }

    pub(crate) async fn facts(
        &self,
        project_path: &str,
        repo: &Repository,
        number: u32,
        target: Option<&str>,
    ) -> Result<MergeFacts> {
        let gh = self.runtime.binaries.require(BinaryKind::Gh).await?;
        let budget: &PrBudget = &self.runtime.watchers.pr_budget;
        if let Some(resumes) = budget.held(now_ms(), false) {
            return Err(lookup_failed(&PrLookupFailure::RateLimited {
                resumes_at: Some(resumes),
            }));
        }
        let overlay = self.runtime.child_env().await;
        let (facts, quota) =
            pr::merge_facts(&gh, Path::new(project_path), repo, number, target, &overlay)
                .await
                .inspect_err(|e| {
                    failure_cause(e, budget);
                })?;
        if let Some(quota) = quota {
            budget.record(quota);
        }
        facts.ok_or(CoreError::PrNotFound {
            pr_number: number,
            detail: format!("#{number} was not found."),
        })
    }

    async fn target_of(
        &self,
        item: &Workstream,
        repo: &Repository,
        facts: &MergeFacts,
    ) -> Result<String> {
        let status = &facts.status;
        if status.state != PrState::Open {
            return Err(refused(
                MergeRefusal::NotOpen,
                format!("#{} isn't open for merging.", status.number),
            ));
        }
        if status.is_draft {
            return Err(refused(
                MergeRefusal::Draft,
                format!("#{} is a draft.", status.number),
            ));
        }
        let base = status.base_ref_name.clone();
        let (db, path) = (self.runtime.db.clone(), item.project_path.clone());
        let lines = blocking(move || db.merge_lines(&path)).await?;
        if let Some(line) = lines.iter().find(|line| {
            line.entries
                .iter()
                .any(|e| e.head_ref.as_deref() == Some(&base))
        }) {
            return Ok(line.target.clone());
        }
        let gh = self.runtime.binaries.require(BinaryKind::Gh).await?;
        let overlay = self.runtime.child_env().await;
        let dir = Path::new(&item.project_path);
        let below = pr::open_pr_of(&gh, dir, repo, &base, &overlay).await?;
        if let Some(below) = below {
            return Err(refused(
                MergeRefusal::BaseNotInLine,
                format!(
                    "#{} sits on #{}, which isn't in the queue.",
                    status.number, below.number
                ),
            ));
        }
        if facts.github_queue {
            return Err(refused(
                MergeRefusal::GithubQueue,
                format!("{base} merges through GitHub's merge queue."),
            ));
        }
        Ok(base)
    }

    pub(crate) async fn is_the_users_own(
        &self,
        project_path: &str,
        repo: &Repository,
        facts: &MergeFacts,
        trusted: Option<&str>,
    ) -> bool {
        let head = &facts.status.head_ref_oid;
        if trusted == Some(head) {
            return true;
        }
        let own = facts
            .author
            .as_ref()
            .is_some_and(|author| author.eq_ignore_ascii_case(&facts.viewer));
        if facts.fork || (trusted.is_none() && !own) {
            return false;
        }
        let Ok(gh) = self.runtime.binaries.require(BinaryKind::Gh).await else {
            return false;
        };
        let overlay = self.runtime.child_env().await;
        let dir = Path::new(project_path);
        match pr::pushes(&gh, dir, repo, &facts.head_ref, &overlay).await {
            Ok(pushes) => pr::pushed_only_by(&facts.viewer, &pushes, head, trusted),
            Err(e) => {
                tracing::info!("who pushed {} is unknown: {e}", facts.head_ref);
                false
            }
        }
    }
}

fn resumed(target: &str, stop: Option<Stop>, by: &str) {
    if let Some(stop) = stop {
        tracing::info!(
            "merge line {target}: {by} started it again after {}",
            stop.reason.as_str()
        );
    }
}

fn lookup_failed(cause: &PrLookupFailure) -> CoreError {
    match cause {
        PrLookupFailure::GhMissing => CoreError::BinaryMissing { name: "gh".into() },
        PrLookupFailure::SignedOut => CoreError::Exec {
            program: "gh".into(),
            exit: None,
            stderr_tail: "gh is signed out of GitHub: run `gh auth login`".into(),
        },
        PrLookupFailure::RateLimited { .. } => CoreError::Exec {
            program: "gh".into(),
            exit: None,
            stderr_tail: "GitHub API rate limit reached".into(),
        },
        PrLookupFailure::Other => CoreError::Exec {
            program: "gh".into(),
            exit: None,
            stderr_tail: "GitHub could not be reached".into(),
        },
    }
}

fn note(entry: &Entry, target: &str) -> Option<String> {
    let pr = entry.pr;
    let then = "Push the fix to this branch. The pull request goes back in the queue by itself once its new commit is ready; don't merge it yourself.";
    let said = match &entry.status {
        Status::Failed { check, tail, .. } => format!(
            "Pull request #{pr} went out of the merge queue for {target}: the check `{check}` passes without it and fails with it. The end of its output:\n\n{tail}\n\nThe check ran on {target} with the pull requests ahead of this one merged in, so merge {target} into this branch before you look for the cause. {then}"
        ),
        Status::Conflict { files, .. } if let Some(below) = &entry.was_on => {
            let below = match below.title.is_empty() {
                true => format!("pull request #{}", below.pr),
                false => format!("pull request #{} \"{}\"", below.pr, below.title),
            };
            format!(
                "Pull request #{pr} can't merge into {target} yet. It was stacked on {below}, which already landed on {target}, and this branch still carries those original commits. Merge {target} into this branch. For lines that came from {below}, keep this branch's side; keep every other change {target} has, and check the result before pushing. Files: {}. It keeps its place in the queue and is checked again once you push.",
                files.join(", ")
            )
        }
        Status::Conflict { with, files, .. } => {
            let with = with.as_ref().map_or_else(
                || target.to_string(),
                |p| {
                    format!(
                        "#{} \"{}\", which is ahead of it in the queue",
                        p.pr, p.title
                    )
                },
            );
            format!(
                "Pull request #{pr} went out of the merge queue for {target}: it conflicts with {with}. Files: {}. Once that is on {target}, merge {target} into this branch and resolve the conflicts. {then}",
                files.join(", ")
            )
        }
        _ => return None,
    };
    Some(format!("[from hyprlayer]\n\n{said}"))
}
