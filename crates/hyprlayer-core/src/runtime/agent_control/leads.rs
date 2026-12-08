use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use hyprlayer_models::{AgentCaller, ClientRef, Harness, LeadView, RuntimeEvent, WorktreeMode};
use tokio::sync::OwnedMutexGuard;

use super::{blocking, AgentControlService};
use crate::error::{CoreError, Result};
use crate::gitops;
use crate::pipeline::Stage;
use crate::runtime::lead_dirs;
use crate::runtime::sessions::{
    held, lead_summary, LaunchSessionParams, SendContext, SessionLineage, StartStageSessionRequest,
};
use crate::runtime::workstreams::{CreateWorkstreamRequest, ListWorkstreamsRequest};
use crate::settings::LeadSettings;
use crate::store::{LeadHandoff, Session, Workstream};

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
        let sitting = lead_links
            .iter()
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
        let previous = newest_lead(&self.runtime.sessions().list(&main.id).await?).cloned();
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
            let rows = sessions.list(&main.id).await?;
            let sitting = newest_lead(&rows).filter(|_| settings.enabled && main.is_inplace());
            let replaced = sitting.is_some_and(|lead| lead.id != session_id);
            let switching = sitting.is_some_and(|lead| {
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
                let previous = sitting.cloned();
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
                let took = result?;
                // A client resumes a session to send into it; a replaced Lead is not left running.
                if replaced && sessions.is_live(session_id).await {
                    if let Err(error) = sessions.kill(session_id).await {
                        tracing::warn!(session = %session_id, %error, "failed to stop a replaced Lead");
                    }
                }
                return Ok(Some(took));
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
        if let Some(session) = previous.clone().filter(|s| s.harness == harness) {
            let id = session.id.clone();
            {
                let op = sessions.op_lock(&id).await;
                let _resuming = op.lock().await;
                if !sessions.is_live(&id).await {
                    sessions
                        .launch(LaunchSessionParams {
                            permission_mode: Some(
                                session
                                    .requested_permission_mode
                                    .map_or(mode, |chosen| super::spawn::lower(chosen, mode)),
                            ),
                            session,
                            project_path: main.project_path,
                            model: None,
                            effort: None,
                            resume: true,
                            boundary_on_relaunch: true,
                            max_budget_usd: None,
                            extra_allowed_tools: Vec::new(),
                            extra_disallowed_tools: Vec::new(),
                            report_only: false,
                        })
                        .await?;
                }
            }
            self.note_human_turn(&id);
            sessions
                .send(&id, text, docs, prompt, nonce, context)
                .await?;
            return Ok(id);
        }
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
                SessionLineage::lead(),
            )
            .await?;
        let id = started.session.id.clone();
        // Before the launch, so a codex sandbox opens the worktrees it takes over.
        let handoff = match &previous {
            Some(previous) => Some(
                self.hand_over_lead(&project_path, &previous.id, &id)
                    .await?,
            ),
            None => None,
        };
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
            // So the next message switches again, from the Lead that still works. The row is
            // archived straight in the store: its failed start may not have settled yet.
            (Err(_), Some(handoff)) => {
                let db = self.runtime.db.clone();
                let failed = id.clone();
                let data = self.runtime.paths.app_data_dir.clone();
                blocking(move || {
                    db.set_session_archived(&failed, true)?;
                    lead_dirs::remove(&data, &failed);
                    Ok(())
                })
                .await?;
                self.take_back_lead(&project_path, handoff).await?;
            }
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

    /// Keeps reports from reviving `from` and gives `to` the agents it spawned, live or stopped,
    /// and its worktrees. `from` keeps running until `to` has launched. The caller holds the
    /// project's Lead lock, which delivery of reports waits on.
    async fn hand_over_lead(&self, project: &str, from: &str, to: &str) -> Result<LeadHandoff> {
        let db = self.runtime.db.clone();
        let stopped = from.to_string();
        blocking(move || db.set_session_person_stopped(&stopped, true)).await?;
        let db = self.runtime.db.clone();
        let (old, new) = (from.to_string(), to.to_string());
        let handoff = blocking(move || db.hand_over_lead(&old, &new)).await?;
        // `from` is not relaunched to take what it was told, so `to` holds it from here.
        held::reassign_notices(self.runtime, from, to).await;
        self.relink(project, from, to);
        Ok(handoff)
    }

    async fn take_back_lead(&self, project: &str, handoff: LeadHandoff) -> Result<()> {
        let db = self.runtime.db.clone();
        let (seq, from) = (handoff.seq, handoff.from.clone());
        blocking(move || {
            db.revert_lead_handoff(seq)?;
            db.set_session_person_stopped(&from, false)
        })
        .await?;
        held::reassign_notices(self.runtime, &handoff.to, &handoff.from).await;
        self.deliver_held_notices(&handoff.from).await;
        self.relink(project, &handoff.to, &handoff.from);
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

fn newest_lead(sessions: &[Session]) -> Option<&Session> {
    sessions
        .iter()
        .filter(|s| s.lead && s.archived_at.is_none())
        .max_by(|a, b| a.started_at.total_cmp(&b.started_at))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Db, NewSession, NewWorkstream};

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
            newest_lead(&sessions).map(|lead| lead.id.clone())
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
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let codex = bin.join("codex");
        std::fs::write(
            &codex,
            "#!/bin/sh\n[ \"$1\" = --version ] && echo 'codex-cli 0.174.0' && exit 0\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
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
}
