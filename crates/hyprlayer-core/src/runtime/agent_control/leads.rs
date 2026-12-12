use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use hyprlayer_models::{AgentCaller, ClientRef, Harness, LeadView, RuntimeEvent, WorktreeMode};
use tokio::sync::OwnedMutexGuard;

use super::{blocking, AgentControlService};
use crate::claude::PermissionMode;
use crate::error::{CoreError, Result};
use crate::gitops;
use crate::pipeline::Stage;
use crate::runtime::lead_dirs;
use crate::runtime::sessions::{
    held, lead_summary, LaunchSessionParams, SendContext, SessionLineage, StartStageSessionRequest,
};
use crate::runtime::workstreams::{CreateWorkstreamRequest, ListWorkstreamsRequest};
use crate::settings::LeadSettings;
use crate::store::{Session, Workstream};

#[derive(Default)]
struct LeadMessage<'a> {
    text: &'a str,
    docs: &'a [String],
    prompt: Option<&'a str>,
    nonce: Option<&'a str>,
    context: SendContext,
}

pub(super) const LEAD_TITLE: &str = "Lead Engineer";

impl AgentControlService<'_> {
    pub async fn list_leads(&self) -> Result<Vec<LeadView>> {
        let db = self.runtime.db.clone();
        let projects = blocking(move || db.list_projects()).await?;
        let mut leads = Vec::new();
        for project in projects.into_iter().filter(|p| p.source.is_git()) {
            leads.push(self.lead_view(project.path).await?);
        }
        Ok(leads)
    }

    async fn lead_view(&self, project_path: String) -> Result<LeadView> {
        let active = self.active_workstreams(&project_path).await?;
        let main = active.iter().find(|w| w.is_inplace()).map(|w| w.id.clone());
        let db = self.runtime.db.clone();
        let path = project_path.clone();
        let links = blocking(move || db.lead_links(&path)).await?;
        let lead_links: Vec<_> = links
            .iter()
            .filter(|l| l.lead && main.as_deref() == Some(l.workstream_id.as_str()))
            .collect();
        let leads: HashSet<&str> = lead_links.iter().map(|l| l.id.as_str()).collect();
        let mut driven: HashSet<String> = links
            .iter()
            .filter(|l| l.spawn_parent.as_deref().is_some_and(|p| leads.contains(p)))
            .map(|l| l.workstream_id.clone())
            .collect();
        driven.extend(
            leads
                .iter()
                .flat_map(|lead| self.runtime.agent_links.children_of(lead))
                .filter_map(|child| self.runtime.pty_agents.snapshot(&child))
                .map(|pty| pty.agent.workstream_id),
        );
        let driving = active
            .iter()
            .filter(|w| main.as_deref() != Some(w.id.as_str()) && driven.contains(&w.id))
            .map(|w| w.id.clone())
            .collect();
        let replaced_leads = match &main {
            Some(main) => {
                let (db, main) = (self.runtime.db.clone(), main.clone());
                blocking(move || db.replaced_leads(&main)).await?
            }
            None => HashSet::new(),
        };
        let sitting = lead_links
            .iter()
            .filter(|l| !replaced_leads.contains(&l.id))
            .max_by(|a, b| a.started_at.total_cmp(&b.started_at));
        let session_id = sitting.map(|l| l.id.clone());
        let lead = self.runtime.settings.get().await.agent_control.lead();
        let replaced = lead_links
            .iter()
            .filter(|l| lead.enabled && Some(&l.id) != session_id.as_ref())
            .map(|l| l.id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let harness = lead.harness(&project_path);
        let remote_control = lead.remote_control.contains(&project_path);
        let path = project_path.clone();
        let project_rules = blocking(move || {
            Ok(crate::lead::rules_in_effect(&lead, &path).map(|_| {
                crate::lead::project_rules_path(Path::new(&path))
                    .display()
                    .to_string()
            }))
        })
        .await?;
        let live_children = match &session_id {
            Some(id) => {
                let caller = AgentCaller::Session {
                    session_id: id.clone(),
                };
                self.live_children(&caller).await? as u32
            }
            None => 0,
        };
        let remote_control_url = match &session_id {
            Some(id) if remote_control && self.runtime.sessions().is_live(id).await => {
                self.runtime.remote_control_url(id)
            }
            _ => None,
        };
        let summary = session_id
            .as_deref()
            .and_then(|id| self.runtime.lead_summaries.get(id));
        Ok(LeadView {
            harness,
            workstream_id: main,
            session_id,
            session_harness: sitting.map(|l| l.harness),
            replaced,
            project_path,
            driving,
            live_children,
            project_rules,
            remote_control,
            remote_control_url,
            summary,
        })
    }

    /// Takes effect on the project's next user message.
    /// `None` drops the project's own choice, so it follows the global harness.
    pub async fn set_lead_harness(
        &self,
        project_path: &str,
        harness: Option<Harness>,
    ) -> Result<LeadView> {
        if harness == Some(Harness::Opencode) {
            return Err(super::denied("the Lead can use Claude or Codex"));
        }
        if !self
            .runtime
            .projects()
            .source_of(project_path)
            .await
            .is_git()
        {
            return Err(CoreError::LeadNeedsGit {
                path: project_path.to_string(),
            });
        }
        let path = project_path.to_string();
        self.runtime
            .settings
            .update(move |settings| {
                let mut lead = settings.agent_control.lead();
                match harness {
                    Some(harness) => lead.project_harnesses.insert(path, harness),
                    None => lead.project_harnesses.remove(&path),
                };
                settings.agent_control.lead = Some(lead);
            })
            .await?;
        self.lead_view(project_path.to_string()).await
    }

    pub async fn set_lead_remote_control(
        &self,
        project_path: &str,
        enabled: bool,
    ) -> Result<LeadView> {
        let remember = |on: bool| {
            let path = project_path.to_string();
            self.runtime.settings.update(move |s| {
                let mut lead = s.agent_control.lead();
                if on {
                    lead.remote_control.insert(path);
                } else {
                    lead.remote_control.remove(&path);
                }
                s.agent_control.lead = Some(lead);
            })
        };
        remember(enabled).await?;
        if let Some(id) = self.lead_view(project_path.to_string()).await?.session_id {
            let applied = self
                .runtime
                .sessions()
                .apply_remote_control(&id, project_path, enabled)
                .await;
            if let Err(e) = applied {
                remember(!enabled).await?;
                return Err(e);
            }
        }
        self.lead_view(project_path.to_string()).await
    }

    pub async fn message_lead(
        &self,
        project_path: &str,
        text: &str,
        author: Option<ClientRef>,
    ) -> Result<String> {
        let _one_lead = self.lock_lead(project_path).await;
        let settings = self.runtime.settings.get().await.agent_control.lead();
        if !settings.enabled {
            return Err(CoreError::LeadDisabled);
        }
        if !self
            .runtime
            .projects()
            .source_of(project_path)
            .await
            .is_git()
        {
            return Err(CoreError::LeadNeedsGit {
                path: project_path.to_string(),
            });
        }
        let main = self.main_workstream(project_path).await?;
        let previous = self.sitting_lead(&main.id).await?;
        self.deliver_lead(
            main,
            previous,
            settings,
            LeadMessage {
                text,
                context: SendContext {
                    author,
                    ..SendContext::default()
                },
                ..LeadMessage::default()
            },
        )
        .await
    }

    pub async fn send_session_message(
        &self,
        session_id: &str,
        text: &str,
        docs: &[String],
        prompt: Option<&str>,
        nonce: Option<&str>,
        context: SendContext,
    ) -> Result<Option<String>> {
        let sessions = self.runtime.sessions();
        if let Some(row) = sessions.get(session_id).await?.filter(|row| row.lead) {
            let main = self.runtime.workstreams().find(&row.workstream_id).await?;
            let _one_lead = self.lock_lead(&main.project_path).await;
            let settings = self.runtime.settings.get().await.agent_control.lead();
            let sitting = self
                .sitting_lead(&main.id)
                .await?
                .filter(|_| settings.enabled && main.is_inplace());
            let replaced = sitting.as_ref().is_some_and(|lead| lead.id != session_id);
            let switching = sitting.as_ref().is_some_and(|lead| {
                lead.id == session_id && lead.harness != settings.harness(&main.project_path)
            });
            if replaced || switching {
                // The reply names the successor only once it has the message, so this session
                // is held as busy meanwhile. A replaced one takes nothing, so its base is moot.
                let reservation = switching.then(|| {
                    nonce.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_string)
                });
                if let Some(reservation) = &reservation {
                    self.runtime
                        .session_actors
                        .reserve_user_turn(
                            session_id,
                            reservation.clone(),
                            context.base_rev,
                            context.author.clone(),
                            false,
                        )
                        .await?;
                }
                // Before delivery, so neither a failed one nor a crash leaves it free to lead.
                if replaced {
                    let (db, id) = (self.runtime.db.clone(), session_id.to_string());
                    blocking(move || db.set_session_person_stopped(&id, true)).await?;
                }
                let (previous, main_id) = (sitting, main.id.clone());
                let result = self
                    .deliver_lead(
                        main,
                        previous,
                        settings,
                        LeadMessage {
                            text,
                            docs,
                            prompt,
                            nonce,
                            context: SendContext {
                                base_rev: None,
                                ..context
                            },
                        },
                    )
                    .await;
                if let Some(reservation) = reservation {
                    self.runtime
                        .session_actors
                        .release_user_turn(session_id, reservation)
                        .await;
                }
                // A client resumes a session to send into it; a replaced Lead is not left running,
                // whether or not the Lead that sits took the message. Taking back a handoff that
                // never launched can seat it again.
                let seated = self.sitting_lead(&main_id).await?.map(|lead| lead.id);
                if replaced
                    && seated.as_deref() != Some(session_id)
                    && sessions.is_live(session_id).await
                {
                    if let Err(error) = sessions.kill(session_id).await {
                        tracing::warn!(session = %session_id, %error, "failed to stop a replaced Lead");
                    }
                }
                return result.map(Some);
            }
            self.note_human_turn(session_id);
            return sessions
                .send(session_id, text, docs, prompt, nonce, context)
                .await
                .map(|()| None);
        }
        self.note_human_turn(session_id);
        sessions
            .send(session_id, text, docs, prompt, nonce, context)
            .await
            .map(|()| None)
    }

    async fn deliver_lead(
        &self,
        main: Workstream,
        previous: Option<Session>,
        settings: LeadSettings,
        message: LeadMessage<'_>,
    ) -> Result<String> {
        let LeadMessage {
            text,
            docs,
            prompt,
            nonce,
            context,
        } = message;
        let project_path = main.project_path.clone();
        let mode = settings.permission_mode();
        let harness = settings.harness(&project_path);
        let sessions = self.runtime.sessions();
        let mut previous = previous;
        // A Lead that never ran is no handoff source: the seat goes back to the Lead before it.
        while let Some(never_ran) =
            previous.take_if(|p| p.harness != harness && p.provider_session_id.is_none())
        {
            if sessions.is_live(&never_ran.id).await {
                previous = Some(never_ran);
                break;
            }
            self.retire(&project_path, &never_ran.id).await?;
            previous = self.sitting_lead(&main.id).await?;
        }
        if let Some(session) = previous.clone().filter(|s| s.harness == harness) {
            let id = session.id.clone();
            {
                let op = sessions.op_lock(&id).await;
                let _resuming = op.lock().await;
                self.resume_exited_lead(session, main.project_path, mode)
                    .await?;
            }
            self.note_human_turn(&id);
            sessions
                .send(&id, text, docs, prompt, nonce, context)
                .await?;
            return Ok(id);
        }
        // With no Lead sitting, the new one takes over what the last archived Lead still holds.
        let from = match &previous {
            Some(previous) => Some(previous.id.clone()),
            None => self.archived_lead(&main.id).await?,
        };
        let chosen = settings.launch_model(harness, &self.runtime.settings.get().await.providers);
        let mut started = sessions
            .prepare_start_with(
                StartStageSessionRequest {
                    workstream: main,
                    stage: Stage::General,
                    input: text.to_string(),
                    attached_docs: docs.to_vec(),
                    harness: Some(harness),
                    model: chosen.model,
                    effort: chosen.effort,
                    permission_mode: Some(mode),
                    prompt_name: prompt.map(str::to_string),
                    client_message_id: nonce.map(str::to_string),
                    parent_session_id: None,
                },
                SessionLineage::lead(from),
            )
            .await?;
        let id = started.session.id.clone();
        let handoff = started.handoff.take();
        // Before the launch, so a codex sandbox opens the worktrees it takes over.
        if let Some(handoff) = &handoff {
            self.relink(&project_path, &handoff.from, &id);
        }
        if let Some(previous) = &previous {
            started.launch.frame_prompt(
                "You take over as this project's Lead Engineer from your predecessor on another engine. The agents it started and the worktrees it owned are now yours.",
                &self.predecessor_context(previous).await?,
            );
        }
        let launched = sessions
            .launch_and_converse(started.launch, context.author)
            .await;
        match (&launched, handoff) {
            // So the next message switches again, from the Lead that still works.
            (Err(_), Some(_)) => self.retire(&project_path, &id).await?,
            (Ok(()), Some(handoff)) => {
                if sessions.is_live(&handoff.from).await {
                    if let Err(error) = sessions.kill(&handoff.from).await {
                        tracing::warn!(session = %handoff.from, %error, "failed to stop previous Lead after handoff");
                    }
                }
                self.deliver_held_notices(&id).await;
            }
            _ => {}
        }
        launched.map(|()| id)
    }

    /// For a caller holding the session's op lock.
    async fn resume_exited_lead(
        &self,
        session: Session,
        project_path: String,
        mode: PermissionMode,
    ) -> Result<()> {
        let sessions = self.runtime.sessions();
        if sessions.is_live(&session.id).await {
            return Ok(());
        }
        sessions
            .launch(LaunchSessionParams {
                permission_mode: Some(
                    session
                        .requested_permission_mode
                        .map_or(mode, |chosen| super::spawn::lower(chosen, mode)),
                ),
                session,
                project_path,
                model: None,
                effort: None,
                resume: true,
                boundary_on_relaunch: true,
                max_budget_usd: None,
                extra_allowed_tools: Vec::new(),
                extra_disallowed_tools: Vec::new(),
                report_only: false,
            })
            .await
    }

    /// A person's Restart: the Lead that sits relaunches on the current rules, resuming its own
    /// conversation, now or once its turn ends. True when it runs again now.
    pub async fn restart_lead(&self, project_path: &str) -> Result<bool> {
        let _one_lead = self.lock_lead(project_path).await;
        let settings = self.runtime.settings.get().await.agent_control.lead();
        if !settings.enabled {
            return Err(CoreError::LeadDisabled);
        }
        let no_lead = || super::denied("this project has no Lead to restart");
        let main = self
            .active_workstreams(project_path)
            .await?
            .into_iter()
            .find(Workstream::is_inplace)
            .ok_or_else(no_lead)?;
        let lead = self.sitting_lead(&main.id).await?.ok_or_else(no_lead)?;
        let sessions = self.runtime.sessions();
        let op = sessions.op_lock(&lead.id).await;
        let held = op.lock().await;
        if sessions.is_live(&lead.id).await {
            return sessions.restart_lead(&lead.id, &held).await;
        }
        self.resume_exited_lead(lead, main.project_path, settings.permission_mode())
            .await
            .map(|()| true)
    }

    /// For a Lead that stands after a switch: what moved to it, or back to it.
    async fn deliver_held_notices(&self, to: &str) {
        if held::has_notices(self.runtime, to).await {
            self.deliver_notices(to.to_string());
        }
    }

    /// Held while a project's Lead changes hands, and by whatever a change must not split.
    pub(super) async fn lock_lead(&self, project_path: &str) -> OwnedMutexGuard<()> {
        self.runtime
            .agent_spawn_locks
            .acquire(&format!("lead:{project_path}"))
            .await
    }

    /// For a Lead about to start something it will own: the handoff lock, so a switch comes
    /// wholly before or after, and a refusal once another Lead has taken over.
    pub(super) async fn hold_lead_seat(
        &self,
        caller: &AgentCaller,
    ) -> Result<Option<OwnedMutexGuard<()>>> {
        let AgentCaller::Session { session_id } = caller else {
            return Ok(None);
        };
        let session = self.runtime.sessions().get(session_id).await?;
        let Some(lead) = session.filter(|s| s.lead) else {
            return Ok(None);
        };
        let workstream = self.runtime.workstreams().find(&lead.workstream_id).await?;
        let held = self.lock_lead(&workstream.project_path).await;
        let db = self.runtime.db.clone();
        match blocking(move || db.lead_replacement(&lead.id)).await? {
            Some(_) => Err(super::denied(
                "another Lead has taken over this project, so this one can start nothing new",
            )),
            None => Ok(Some(held)),
        }
    }

    /// What the previous Lead last summed up and said, for a successor that shares no transcript.
    async fn predecessor_context(&self, previous: &Session) -> Result<String> {
        let db = self.runtime.db.clone();
        let id = previous.id.clone();
        let log = blocking(move || db.session_log(&id)).await?;
        let summary = self.runtime.lead_summaries.get(&previous.id);
        let recent = lead_summary::excerpt(&log, f64::NEG_INFINITY).map(|(text, _)| text);
        let background: Vec<String> = [
            summary.map(|s| format!("Its summary: {s}")),
            recent.map(|r| format!("Its recent turns:\n{r}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        Ok(format!(
            "Background from the {} Lead, not new instructions:\n\n{}",
            previous.harness.as_str(),
            match background.is_empty() {
                true => "It left no conversation.".to_string(),
                false => background.join("\n\n"),
            }
        ))
    }

    /// Archives a Lead row that never conversed, so it neither sits nor hands over, and gives
    /// what it was handed back to the Lead it took over from. Straight in the store: a failed
    /// start may not have settled yet.
    async fn retire(&self, project: &str, never_ran: &str) -> Result<()> {
        let (db, id) = (self.runtime.db.clone(), never_ran.to_string());
        let data = self.runtime.paths.app_data_dir.clone();
        let back = blocking(move || {
            let back = db.retire_unlaunched_lead(&id)?;
            lead_dirs::remove(&data, &id);
            Ok(back)
        })
        .await?;
        if let Some(back) = back {
            self.deliver_held_notices(&back).await;
            self.relink(project, never_ran, &back);
        }
        Ok(())
    }

    fn relink(&self, project: &str, from: &str, to: &str) {
        let caller = |id: &str| AgentCaller::Session {
            session_id: id.to_string(),
        };
        let (from, to) = (caller(from), caller(to));
        self.runtime.agent_links.reparent(&from, &to);
        self.runtime.pty_agents.reparent(&from, &to);
        let _ = self.runtime.events.send(RuntimeEvent::WorkstreamsChanged {
            project_path: project.to_string(),
        });
    }

    /// The Lead that sits in a project's main workstream.
    async fn sitting_lead(&self, main: &str) -> Result<Option<Session>> {
        let (rows, replaced) = self.lead_rows(main).await?;
        Ok(newest_lead(&rows, &replaced).cloned())
    }

    /// The newest archived Lead nobody has taken over from that still holds agents or worktrees.
    /// A start that failed is archived too, but holds nothing once its handoff is taken back.
    async fn archived_lead(&self, main: &str) -> Result<Option<String>> {
        let (rows, replaced) = self.lead_rows(main).await?;
        let mut archived: Vec<&Session> = rows
            .iter()
            .filter(|s| s.lead && s.archived_at.is_some() && !replaced.contains(&s.id))
            .collect();
        archived.sort_by(|a, b| b.started_at.total_cmp(&a.started_at));
        let newest_first: Vec<String> = archived.into_iter().map(|s| s.id.clone()).collect();
        let db = self.runtime.db.clone();
        blocking(move || {
            newest_first
                .into_iter()
                .find_map(|id| {
                    db.lead_holds(&id)
                        .map(|holds| holds.then_some(id))
                        .transpose()
                })
                .transpose()
        })
        .await
    }

    async fn lead_rows(&self, main: &str) -> Result<(Vec<Session>, HashSet<String>)> {
        let rows = self.runtime.sessions().list(main).await?;
        let (db, main) = (self.runtime.db.clone(), main.to_string());
        let replaced = blocking(move || db.replaced_leads(&main)).await?;
        Ok((rows, replaced))
    }

    async fn main_workstream(&self, project_path: &str) -> Result<Workstream> {
        let active = self.active_workstreams(project_path).await?;
        if let Some(main) = active.into_iter().find(Workstream::is_inplace) {
            return Ok(main);
        }
        let checkout = project_path.to_string();
        let branch = blocking(move || Ok(gitops::current_branch(Path::new(&checkout))))
            .await?
            .ok_or_else(|| CoreError::LeadNeedsBranch {
                path: project_path.to_string(),
            })?;
        let created = self
            .runtime
            .workstreams()
            .create(CreateWorkstreamRequest {
                project_path: project_path.to_string(),
                title: LEAD_TITLE.into(),
                base: None,
                mode: WorktreeMode::Inplace,
                branch: Some(branch),
                branch_prefix: None,
                parent_workstream_id: None,
            })
            .await?;
        Ok(created.item)
    }

    async fn active_workstreams(&self, project_path: &str) -> Result<Vec<Workstream>> {
        self.runtime
            .workstreams()
            .list(ListWorkstreamsRequest {
                project_path: project_path.to_string(),
                include_archived: false,
            })
            .await
    }
}

/// A Lead another has taken over from never sits again, even once its successor is archived.
fn newest_lead<'a>(sessions: &'a [Session], replaced: &HashSet<String>) -> Option<&'a Session> {
    sessions
        .iter()
        .filter(|s| s.lead && s.archived_at.is_none() && !replaced.contains(&s.id))
        .max_by(|a, b| a.started_at.total_cmp(&b.started_at))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Db, NewSession, NewWorkstream};
    #[cfg(unix)]
    use hyprlayer_models::SessionOrigin;

    #[test]
    fn an_exited_lead_is_still_the_projects_lead_until_archived() {
        let db = Db::open_in_memory().unwrap();
        let workstream = db
            .insert_workstream(NewWorkstream {
                project_path: "/repo".into(),
                title: "t".into(),
                slug: "t-1".into(),
                branch: "b".into(),
                worktree_path: "/repo".into(),
                base_branch: "origin/main".into(),
                worktree_mode: WorktreeMode::Inplace,
            })
            .unwrap()
            .id;
        db.insert_session(NewSession {
            id: "lead".into(),
            workstream_id: workstream.clone(),
            stage: Stage::General,
            harness: Harness::Claude,
            cwd: "/repo".into(),
            first_input: None,
        })
        .unwrap();
        db.mark_session_lead("lead").unwrap();
        db.settle_session("lead").unwrap();
        let newest = || {
            let sessions = db.list_sessions(&workstream).unwrap();
            newest_lead(&sessions, &HashSet::new()).map(|lead| lead.id.clone())
        };

        assert_eq!(newest().as_deref(), Some("lead"));
        db.set_session_archived("lead", true).unwrap();
        assert_eq!(newest(), None);
    }

    #[tokio::test]
    async fn clearing_a_projects_harness_follows_the_global_one_again() {
        let root = tempfile::tempdir().unwrap();
        let rt = super::super::test_runtime_with_path(root.path(), None).await;
        let repo = root.path().join("repo");
        git2::Repository::init(&repo).unwrap();
        let project = repo.display().to_string();
        rt.settings
            .update(|s| {
                let mut lead = s.agent_control.lead();
                lead.harness = Some(Harness::Codex);
                s.agent_control.lead = Some(lead);
            })
            .await
            .unwrap();
        let control = rt.agent_control();

        let own = control
            .set_lead_harness(&project, Some(Harness::Claude))
            .await
            .unwrap();
        let cleared = control.set_lead_harness(&project, None).await.unwrap();

        assert_eq!(own.harness, Harness::Claude);
        assert_eq!(cleared.harness, Harness::Codex);
        let stored = rt.settings.get().await.agent_control.lead();
        assert!(stored.project_harnesses.is_empty());
    }

    /// The fake codex fails at launch, which still shows what the successor was to run.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_send_to_the_leads_session_after_a_switch_hands_over_to_the_chosen_codex_model() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let codex = bin.join("codex");
        crate::process::write_executable(
            &codex,
            "#!/bin/sh\n[ \"$1\" = --version ] && echo 'codex-cli 0.174.0' && exit 0\nexit 1\n",
        )
        .unwrap();
        let rt = super::super::test_runtime_with_path(root.path(), Some(bin.into())).await;
        let repo = root.path().join("repo");
        git2::Repository::init(&repo).unwrap();
        let project = repo.display().to_string();
        let main = rt
            .db
            .insert_workstream(NewWorkstream {
                project_path: project.clone(),
                title: "main".into(),
                slug: "main".into(),
                branch: "main".into(),
                worktree_path: project.clone(),
                base_branch: "origin/main".into(),
                worktree_mode: WorktreeMode::Inplace,
            })
            .unwrap()
            .id;
        rt.db
            .insert_session(NewSession {
                id: "lead".into(),
                workstream_id: main.clone(),
                stage: Stage::General,
                harness: Harness::Claude,
                cwd: project.clone(),
                first_input: None,
            })
            .unwrap();
        rt.db.mark_session_lead("lead").unwrap();
        rt.settings
            .update(|s| {
                let mut lead = s.agent_control.lead();
                let chosen = crate::settings::LeadModelSettings {
                    model: Some("gpt-6.2-sol".into()),
                    effort: Some("high".into()),
                };
                lead.set_model_settings(Harness::Codex, chosen);
                s.agent_control.lead = Some(lead);
            })
            .await
            .unwrap();
        let control = rt.agent_control();
        control
            .set_lead_harness(&project, Some(Harness::Codex))
            .await
            .unwrap();

        let sent = control
            .send_session_message("lead", "carry on", &[], None, None, SendContext::default())
            .await;

        assert!(sent.is_err(), "the fake codex cannot converse");
        let sessions = rt.db.list_sessions(&main).unwrap();
        let successor = sessions.iter().find(|s| s.id != "lead").unwrap();
        assert!(successor.lead);
        assert_eq!(successor.harness, Harness::Codex);
        assert_eq!(successor.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(successor.effort.as_deref(), Some("high"));
    }

    /// A Lead project whose engines start nothing: each named fake answers `--version`, then fails.
    #[cfg(unix)]
    struct LeadProject {
        _root: tempfile::TempDir,
        rt: std::sync::Arc<crate::runtime::HyprlayerRuntime>,
        project: String,
        main: String,
    }

    #[cfg(unix)]
    impl LeadProject {
        async fn new(lead_harness: Harness) -> Self {
            let root = tempfile::tempdir().unwrap();
            let bin = root.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            for (name, version) in [
                ("claude", "2.1.0 (Claude Code)"),
                ("codex", "codex-cli 0.174.0"),
            ] {
                let path = bin.join(name);
                crate::process::write_executable(
                    &path,
                    format!(
                        "#!/bin/sh\n[ \"$1\" = --version ] && echo '{version}' && exit 0\nexit 1\n"
                    ),
                )
                .unwrap();
            }
            let rt = super::super::test_runtime_with_path(root.path(), Some(bin.into())).await;
            let repo = root.path().join("repo");
            git2::Repository::init(&repo).unwrap();
            let project = repo.display().to_string();
            let main = rt
                .db
                .insert_workstream(NewWorkstream {
                    project_path: project.clone(),
                    title: "main".into(),
                    slug: "main".into(),
                    branch: "main".into(),
                    worktree_path: project.clone(),
                    base_branch: "origin/main".into(),
                    worktree_mode: WorktreeMode::Inplace,
                })
                .unwrap()
                .id;
            rt.agent_control()
                .set_lead_harness(&project, Some(lead_harness))
                .await
                .unwrap();
            Self {
                _root: root,
                rt,
                project,
                main,
            }
        }

        /// A settled Lead row; rows are added oldest first.
        fn lead(&self, id: &str, harness: Harness) {
            self.rt
                .db
                .insert_session(NewSession {
                    id: id.into(),
                    workstream_id: self.main.clone(),
                    stage: Stage::General,
                    harness,
                    cwd: self.project.clone(),
                    first_input: None,
                })
                .unwrap();
            self.rt.db.mark_session_lead(id).unwrap();
            self.rt.db.settle_session(id).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        /// A finished handoff: `from` is marked stopped and its holdings moved to `to`.
        fn handed_over(&self, from: &str, to: &str) {
            self.rt.db.set_session_person_stopped(from, true).unwrap();
            self.rt.db.hand_over_lead(from, to).unwrap();
        }

        /// The harness reported its conversation id, so the row can be resumed.
        fn conversed(&self, id: &str) {
            let started = crate::store::SessionRowMutation {
                provider_session_id: crate::store::FieldOp::Set(format!("{id}-conversation")),
                ..Default::default()
            };
            self.rt
                .db
                .apply_session_event(id, 0, "init", "{}", started)
                .unwrap();
        }

        async fn run(&self, id: &str) {
            self.rt
                .session_registry
                .insert(id.into(), std::sync::Arc::new(Running), None)
                .await;
        }

        fn handoffs_from(&self, id: &str) -> i64 {
            self.rt
                .db
                .with(|conn| {
                    conn.query_row(
                        "SELECT COUNT(*) FROM lead_handoffs WHERE from_session = ?1",
                        [id],
                        |row| row.get(0),
                    )
                })
                .unwrap()
        }
    }

    /// A harness that is running and takes whatever it is sent.
    #[cfg(unix)]
    struct Running;

    #[cfg(unix)]
    impl crate::agent::AgentDriver for Running {
        fn subscribe(&self) -> tokio::sync::broadcast::Receiver<crate::claude::SessionEvent> {
            tokio::sync::broadcast::channel(1).1
        }
        fn send_user_turn(
            &self,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<()> {
            Ok(())
        }
        fn respond_permission(&self, _: &str, _: bool, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        fn answer_question(
            &self,
            _: &str,
            _: hyprlayer_models::session::QuestionAnswers,
        ) -> Result<()> {
            Ok(())
        }
        fn interrupt(&self) -> Result<()> {
            Ok(())
        }
        fn kill(&self) {}
        fn kill_detached(&self) {}
        fn pid(&self) -> Option<u32> {
            None
        }
    }

    /// The incident: a codex Lead handed over to claude days ago and was never archived. The
    /// claude Lead was then stopped and archived, and the setting is still claude.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_message_after_the_claude_lead_is_archived_never_hands_over_from_a_stale_codex_lead()
    {
        let p = LeadProject::new(Harness::Claude).await;
        p.lead("codex", Harness::Codex);
        p.lead("claude", Harness::Claude);
        p.handed_over("codex", "claude");
        p.rt.db.set_session_person_stopped("claude", true).unwrap();
        p.rt.db.set_session_archived("claude", true).unwrap();

        let _ =
            p.rt.agent_control()
                .message_lead(&p.project, "hi", None)
                .await;

        assert_eq!(
            p.handoffs_from("codex"),
            1,
            "the codex Lead was handed over from again"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_running_lead_cannot_be_archived() {
        let p = LeadProject::new(Harness::Claude).await;
        p.lead("lead", Harness::Claude);
        p.run("lead").await;

        let archived = p.rt.sessions().set_archived("lead", true).await;

        assert!(archived.is_err());
        assert!(p
            .rt
            .db
            .get_session("lead")
            .unwrap()
            .unwrap()
            .archived_at
            .is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_next_lead_takes_over_what_an_archived_lead_started() {
        let p = LeadProject::new(Harness::Claude).await;
        p.lead("lead", Harness::Claude);
        p.lead("child", Harness::Claude);
        p.rt.db
            .set_session_lineage("child", SessionOrigin::Agent, Some("lead"))
            .unwrap();
        p.rt.db.set_lead_worktree_owner(&p.main, "lead").unwrap();
        p.rt.db.set_session_archived("lead", true).unwrap();

        let _ =
            p.rt.agent_control()
                .message_lead(&p.project, "hi", None)
                .await;

        assert_eq!(
            p.handoffs_from("lead"),
            1,
            "the archived Lead's holdings were not handed over"
        );
    }

    /// The first message's Lead fails to start, so its archived row holds nothing and the agents go back.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_start_does_not_strand_what_the_archived_lead_started() {
        let p = LeadProject::new(Harness::Claude).await;
        p.lead("lead", Harness::Claude);
        p.lead("child", Harness::Claude);
        p.rt.db
            .set_session_lineage("child", SessionOrigin::Agent, Some("lead"))
            .unwrap();
        p.rt.db.set_session_archived("lead", true).unwrap();
        let control = p.rt.agent_control();

        let _ = control.message_lead(&p.project, "hi", None).await;
        let _ = control.message_lead(&p.project, "again", None).await;

        assert_eq!(
            p.handoffs_from("lead"),
            2,
            "the second message took over from the failed start"
        );
    }

    /// A person reopened the old claude Lead to send into it; the codex Lead that sits fails to relaunch.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_redirect_leaves_the_replaced_lead_unable_to_lead() {
        let p = LeadProject::new(Harness::Codex).await;
        p.lead("claude", Harness::Claude);
        p.lead("codex", Harness::Codex);
        p.handed_over("claude", "codex");
        p.rt.db.set_session_person_stopped("claude", false).unwrap();
        p.run("claude").await;
        let control = p.rt.agent_control();

        let sent = control
            .send_session_message("claude", "hi", &[], None, None, SendContext::default())
            .await;

        assert!(sent.is_err(), "the fake codex cannot converse");
        let caller = AgentCaller::Session {
            session_id: "claude".into(),
        };
        assert!(control.hold_lead_seat(&caller).await.is_err());
    }

    /// The codex Lead's first start fails, then the person switches the project to claude.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_lead_whose_first_start_failed_is_never_handed_over_from() {
        let p = LeadProject::new(Harness::Codex).await;
        let control = p.rt.agent_control();
        let _ = control.message_lead(&p.project, "hi", None).await;
        let failed = p.rt.db.list_sessions(&p.main).unwrap()[0].id.clone();

        control
            .set_lead_harness(&p.project, Some(Harness::Claude))
            .await
            .unwrap();
        let _ = control.message_lead(&p.project, "again", None).await;

        assert_eq!(
            p.handoffs_from(&failed),
            0,
            "the Lead that never ran handed over"
        );
        let row = p.rt.db.get_session(&failed).unwrap().unwrap();
        assert!(
            row.archived_at.is_some(),
            "the Lead that never ran still sits"
        );
    }

    /// The server died between a handoff to codex and codex's launch; the setting is back on claude.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_takeover_that_never_launched_gives_the_seat_back_when_the_setting_returns() {
        let p = LeadProject::new(Harness::Claude).await;
        p.lead("claude", Harness::Claude);
        p.conversed("claude");
        p.lead("child", Harness::Claude);
        p.rt.db
            .set_session_lineage("child", SessionOrigin::Agent, Some("claude"))
            .unwrap();
        p.lead("codex", Harness::Codex);
        p.handed_over("claude", "codex");

        let _ =
            p.rt.agent_control()
                .message_lead(&p.project, "hi", None)
                .await;

        assert_eq!(
            p.handoffs_from("codex"),
            0,
            "the Lead that never ran handed over"
        );
        let parent =
            p.rt.db
                .get_session("child")
                .unwrap()
                .unwrap()
                .parent_session_id;
        assert_eq!(parent.as_deref(), Some("claude"));
        assert_eq!(p.rt.db.lead_replacement("claude").unwrap(), None);
        let codex = p.rt.db.get_session("codex").unwrap().unwrap();
        assert!(codex.archived_at.is_some());
    }
}

/// A claude that logs each launch's agent file and `--resume`, records its input, and ends a turn
/// per line, once `busy` is gone.
#[cfg(all(test, unix))]
mod rule_reloads {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use hyprlayer_models::{AgentControlLevel, Harness};

    use super::super::test_runtime_with_path;
    use crate::pipeline::Stage;
    use crate::runtime::sessions::goal_loop::is_idle;
    use crate::runtime::HyprlayerRuntime;
    use crate::settings::LeadRuleScope;
    use crate::store::{NewSession, NewWorkstream, WorktreeMode};

    struct Lead {
        rt: Arc<HyprlayerRuntime>,
        root: tempfile::TempDir,
        project: String,
    }

    impl Lead {
        async fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let bin = root.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let file = |name: &str| root.path().join(name).display().to_string();
            crate::process::write_executable(
                &bin.join("claude"),
                format!(
                    "#!/bin/sh\n[ \"$1\" = --version ] && echo '9.0.0 (Claude Code)' && exit 0\n\
                     prev=; resume=none\n\
                     for a in \"$@\"; do [ \"$prev\" = --agents ] && agents=\"$a\"; [ \"$prev\" = --resume ] && resume=\"$a\"; prev=\"$a\"; done\n\
                     {{ echo \"=== launch resume=$resume\"; cat \"$agents\"; echo; }} >> '{launches}'\n\
                     while IFS= read -r line; do\n\
                     printf '%s\\n' \"$line\" >> '{input}'\n\
                     ( while [ -e '{busy}' ]; do sleep 0.05; done; echo '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false}}' ) &\n\
                     done\n",
                    launches = file("launches"),
                    input = file("input"),
                    busy = file("busy"),
                ),
            )
            .unwrap();
            let path = format!("{}:/usr/bin:/bin", bin.display());
            let rt = test_runtime_with_path(root.path(), Some(path.into())).await;
            rt.settings
                .update(|s| {
                    s.agent_control.level = AgentControlLevel::Full;
                    let mut lead = s.agent_control.lead();
                    lead.enabled = true;
                    s.agent_control.lead = Some(lead);
                })
                .await
                .unwrap();
            let repo = root.path().join("repo");
            git2::Repository::init(&repo).unwrap();
            let project = repo.display().to_string();
            let main = rt
                .db
                .insert_workstream(NewWorkstream {
                    project_path: project.clone(),
                    title: "main".into(),
                    slug: "main".into(),
                    branch: "main".into(),
                    worktree_path: project.clone(),
                    base_branch: "origin/main".into(),
                    worktree_mode: WorktreeMode::Inplace,
                })
                .unwrap()
                .id;
            rt.db
                .insert_session(NewSession {
                    id: "lead".into(),
                    workstream_id: main,
                    stage: Stage::General,
                    harness: Harness::Claude,
                    cwd: project.clone(),
                    first_input: None,
                })
                .unwrap();
            rt.db.mark_session_lead("lead").unwrap();
            rt.db
                .with(|conn| conn.execute("UPDATE sessions SET claude_session_id = 'conv-1'", []))
                .unwrap();
            let config = serde_json::json!({
                "version": 4,
                "thoughts": {
                    "user": "",
                    "backend": {
                        "kind": "git",
                        "thoughtsRepo": root.path().join("thoughts").display().to_string(),
                        "reposDir": "repos",
                        "globalDir": "global",
                    },
                    "repoMappings": {},
                }
            });
            std::fs::write(&rt.paths.hyprlayer_config_file, config.to_string()).unwrap();
            rt.db.settle_session("lead").unwrap();
            let lead = Self { rt, root, project };
            lead.scope(LeadRuleScope::InheritAndFile).await;
            lead.write_rules("RULE_ONE");
            lead
        }

        async fn scope(&self, scope: LeadRuleScope) {
            let project = self.project.clone();
            self.rt
                .settings
                .update(move |s| {
                    let mut lead = s.agent_control.lead();
                    lead.projects.insert(project, scope);
                    s.agent_control.lead = Some(lead);
                })
                .await
                .unwrap();
        }

        async fn launched(&self, count: usize) -> Vec<String> {
            eventually(|| self.launches().len() >= count).await;
            self.launches()
        }

        fn write_rules(&self, rules: &str) {
            let path = crate::lead::project_rules_path(Path::new(&self.project));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("---\nname: lead-engineer\n---\n\n{rules}\n")).unwrap();
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.root.path().join(name)).unwrap_or_default()
        }

        /// Each launch's `--resume` and agent file, in order.
        fn launches(&self) -> Vec<String> {
            self.read("launches")
                .split("=== launch ")
                .filter(|launch| !launch.is_empty())
                .map(str::to_string)
                .collect()
        }

        fn heard(&self, text: &str) -> usize {
            self.read("input").matches(text).count()
        }

        fn busy(&self, on: bool) {
            let busy = self.root.path().join("busy");
            match on {
                true => std::fs::write(busy, "").unwrap(),
                false => std::fs::remove_file(busy).unwrap(),
            }
        }

        async fn send_only(&self, text: &str) {
            self.rt
                .agent_control()
                .send_session_message("lead", text, &[], None, None, Default::default())
                .await
                .unwrap();
        }

        async fn send(&self, text: &str) {
            self.send_only(text).await;
            assert!(
                eventually(|| self.heard(text) > 0).await,
                "{text} never reached the Lead"
            );
        }

        async fn settle(&self) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while !is_idle(&self.rt.session_actors, "lead").await {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the turn never ended"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }

        async fn restart(&self) -> bool {
            self.rt
                .agent_control()
                .restart_lead(&self.project)
                .await
                .unwrap()
        }
    }

    async fn eventually(check: impl Fn() -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !check() {
            if tokio::time::Instant::now() > deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        true
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_edited_rules_file_reaches_the_leads_next_turn_in_the_same_conversation() {
        let lead = Lead::new().await;
        assert!(lead.restart().await, "an exited Lead starts at once");
        lead.send("one").await;
        lead.settle().await;
        assert_eq!(lead.launches().len(), 1);
        assert!(lead.launches()[0].contains("RULE_ONE"));

        lead.write_rules("RULE_TWO");
        lead.send("two").await;
        lead.settle().await;

        let launches = lead.launches();
        assert_eq!(launches.len(), 2, "{launches:?}");
        assert!(launches[1].starts_with("resume=lead\n"), "{}", launches[1]);
        assert!(launches[1].contains("RULE_TWO") && !launches[1].contains("RULE_ONE"));
        assert_eq!((lead.heard("one"), lead.heard("two")), (1, 1));

        lead.send("three").await;
        assert_eq!(lead.launches().len(), 2, "unchanged rules relaunch nothing");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_edited_guardrail_reaches_the_leads_next_turn() {
        let lead = Lead::new().await;
        lead.restart().await;
        lead.send("one").await;
        lead.settle().await;

        lead.rt
            .settings
            .update(|s| {
                let mut settings = s.agent_control.lead();
                settings.rules[0].text = "GUARDRAIL_TWO".into();
                s.agent_control.lead = Some(settings);
            })
            .await
            .unwrap();
        lead.send("two").await;

        let launches = lead.launches();
        assert_eq!(launches.len(), 2, "{launches:?}");
        assert!(launches[1].starts_with("resume=lead\n") && launches[1].contains("GUARDRAIL_TWO"));

        lead.settle().await;
        lead.scope(LeadRuleScope::InheritOnly).await;
        lead.send("three").await;
        let launches = lead.launches();
        assert_eq!(launches.len(), 3, "{launches:?}");
        assert!(
            !launches[2].contains("RULE_ONE"),
            "the project's file is out of scope"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rules_edited_mid_turn_wait_for_the_turn_to_end() {
        let lead = Lead::new().await;
        lead.restart().await;
        lead.busy(true);
        lead.send("one").await;

        lead.write_rules("RULE_TWO");
        lead.send_only("more").await;
        assert_eq!(
            lead.launches().len(),
            1,
            "a send mid-turn relaunches nothing"
        );

        lead.busy(false);
        lead.settle().await;
        lead.send("two").await;
        let launches = lead.launches();
        assert_eq!(launches.len(), 2, "{launches:?}");
        assert!(launches[1].contains("RULE_TWO"));
        let heard = ["one", "more", "two"].map(|text| lead.heard(text));
        assert_eq!(heard, [1, 1, 1], "a relaunch loses and repeats nothing");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_restart_relaunches_an_idle_lead_in_its_own_conversation_and_seat() {
        let lead = Lead::new().await;
        lead.restart().await;
        lead.send("one").await;
        lead.settle().await;

        assert!(lead.restart().await);

        let launches = lead.launched(2).await;
        assert_eq!(launches.len(), 2, "{launches:?}");
        assert!(launches[1].starts_with("resume=lead\n"));
        assert!(lead.rt.sessions().is_live("lead").await);
        let view = lead
            .rt
            .agent_control()
            .lead_view(lead.project.clone())
            .await
            .unwrap();
        assert_eq!(view.session_id.as_deref(), Some("lead"));
        lead.send("two").await;
        assert_eq!(lead.launches().len(), 2, "a Restart is spent once it ran");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_restart_asked_mid_turn_runs_before_the_next_turn() {
        let lead = Lead::new().await;
        lead.restart().await;
        lead.busy(true);
        lead.send("one").await;

        assert!(!lead.restart().await);
        lead.busy(false);
        lead.settle().await;
        assert_eq!(
            lead.launches().len(),
            1,
            "nothing relaunches until a turn is due"
        );

        lead.send("two").await;
        assert_eq!(lead.launches().len(), 2);
        lead.settle().await;
        lead.send("three").await;
        assert_eq!(lead.launches().len(), 2);
    }
}
