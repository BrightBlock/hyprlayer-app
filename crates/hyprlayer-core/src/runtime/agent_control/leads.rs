use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use hyprlayer_models::{
    AgentCaller, ClientRef, Harness, LeadLaunch, LeadSend, LeadView, RuntimeEvent, WorktreeMode,
};
use tokio::sync::OwnedMutexGuard;

use super::{AgentControlService, blocking};
use crate::agent::{self, LeadRemoteControl};
use crate::claude::PermissionMode;
use crate::error::{CoreError, Result};
use crate::gitops;
use crate::pipeline::Stage;
use crate::runtime::lead_dirs;
use crate::runtime::sessions::{
    LaunchSessionParams, SendContext, SessionLineage, StartStageSessionRequest, held, lead_summary,
};
use crate::runtime::workstreams::{CreateWorkstreamRequest, ListWorkstreamsRequest};
use crate::settings::{LeadModelSettings, LeadSettings};
use crate::store::{Db, Session, Workstream};

#[derive(Default)]
pub(super) struct LeadMessage<'a> {
    pub(super) text: &'a str,
    pub(super) docs: &'a [String],
    pub(super) prompt: Option<&'a str>,
    pub(super) nonce: Option<&'a str>,
    pub(super) context: SendContext,
    pub(super) written_in: Option<Session>,
    pub(super) picked: Option<LeadLaunch>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ClaimedSeats(Arc<Mutex<HashSet<String>>>);

impl ClaimedSeats {
    pub(super) fn contains(&self, lead: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(lead)
    }
}

// WHY: nothing moves for a send that is turned down, so the seat is claimed before and taken at acceptance.
#[derive(Debug, Clone)]
pub struct SeatClaim(Arc<Claim>);

#[derive(Debug)]
struct Claim {
    project: String,
    lead: String,
    changed: AtomicBool,
    claimed: ClaimedSeats,
}

impl SeatClaim {
    fn changed(&self) -> bool {
        self.0.changed.load(Ordering::Acquire)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.claimed
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.lead);
    }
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
        let main = active.iter().find(|w| w.lead).map(|w| w.id.clone());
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
            .filter(|l| lead.enabled && sitting.is_none_or(|sits| l.started_at < sits.started_at))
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
        if harness.is_some_and(|h| !h.supports_lead()) {
            return Err(super::denied(&format!(
                "the Lead can use {}",
                Harness::lead_list_label()
            )));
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
            .settings()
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
        let harness = self
            .runtime
            .settings
            .get()
            .await
            .agent_control
            .lead()
            .harness(project_path);
        if enabled
            && agent::lead_support(harness).remote_control == LeadRemoteControl::ShownUnavailable
        {
            return Err(CoreError::OutputParse {
                program: harness.as_str().into(),
                detail: agent::remote_control_unavailable_detail(harness),
            });
        }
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
        let message = LeadMessage {
            text,
            context: SendContext {
                author,
                ..SendContext::default()
            },
            ..LeadMessage::default()
        };
        self.send_lead(project_path, message).await
    }

    pub async fn send_to_lead(
        &self,
        project_path: &str,
        send: LeadSend,
        author: Option<ClientRef>,
    ) -> Result<String> {
        let message = LeadMessage {
            text: &send.text,
            docs: &send.docs,
            prompt: send.prompt_name.as_deref(),
            nonce: send.client_message_id.as_deref(),
            context: SendContext {
                author,
                ..SendContext::default()
            },
            picked: send.launch,
            ..LeadMessage::default()
        };
        self.send_lead(project_path, message).await
    }

    async fn send_lead(&self, project_path: &str, message: LeadMessage<'_>) -> Result<String> {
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
        self.deliver_lead(main, previous, settings, message).await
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
            let row = sessions.get(session_id).await?.unwrap_or(row);
            let settings = self.runtime.settings.get().await.agent_control.lead();
            let leads = settings.enabled && main.lead;
            let sitting = self.sitting_lead(&main.id).await?.filter(|_| leads);
            let sits = sitting.as_ref().is_some_and(|lead| lead.id == session_id);
            // WHY: an older Lead sits only when it was itself reopened, so the later chat wins.
            let takes_over = match &sitting {
                Some(lead) => row.archived_at.is_none() && lead.started_at < row.started_at,
                None => leads,
            } && sessions.is_live(session_id).await;
            let leading = sits || takes_over;
            let replaced = sitting.is_some() && !leading;
            let switching = leading
                && row.archived_at.is_none()
                && row.harness != settings.harness(&main.project_path);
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
                            context.answers(),
                            context.author.clone(),
                            false,
                        )
                        .await?;
                }
                // Before delivery, so neither a failed one nor a crash leaves it free to lead.
                if replaced {
                    let (db, id) = (self.runtime.db.clone(), session_id.to_string());
                    blocking(move || db.retire_lead(&id)).await?;
                }
                let (previous, written_in) = match sits || replaced {
                    true => (sitting, None),
                    false => (sitting, Some(row)),
                };
                let main_id = main.id.clone();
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
                            written_in,
                            picked: None,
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
                if !sits
                    && seated.as_deref() != Some(session_id)
                    && sessions.is_live(session_id).await
                    && let Err(error) = sessions.kill(session_id).await
                {
                    tracing::warn!(session = %session_id, %error, "failed to stop a Lead that does not sit");
                }
                return result.map(Some);
            }
            self.note_human_turn(session_id);
            let seat = leading.then(|| self.claim_seat(&main.project_path, session_id));
            let context = SendContext {
                seat: seat.clone(),
                ..context
            };
            let sent = sessions
                .send(session_id, text, docs, prompt, nonce, context)
                .await;
            if seat.is_some_and(|seat| seat.changed()) {
                self.deliver_held_notices(session_id).await;
                // WHY: it was running before it sat, so its launch retried no other Lead's message.
                if !self.runtime.lead_post.posting(&main.project_path) {
                    self.post_lead_messages(&main.project_path);
                }
            }
            return sent.map(|()| None);
        }
        self.note_human_turn(session_id);
        sessions
            .send(session_id, text, docs, prompt, nonce, context)
            .await
            .map(|()| None)
    }

    pub(super) async fn deliver_lead(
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
            written_in,
            picked,
        } = message;
        let project_path = main.project_path.clone();
        let mode = settings.permission_mode();
        let picked_mode = picked.as_ref().and_then(|p| p.permission_mode);
        let harness = settings.harness(&project_path);
        let sessions = self.runtime.sessions();
        let mut previous = previous;
        // A Lead that never ran is no handoff source: the seat goes back to the Lead before it.
        while let Some(never_ran) = previous.take_if(|p| {
            written_in.is_none() && p.harness != harness && p.provider_session_id.is_none()
        }) {
            if sessions.is_live(&never_ran.id).await {
                previous = Some(never_ran);
                break;
            }
            self.retire(&project_path, &never_ran.id).await?;
            previous = self.sitting_lead(&main.id).await?;
        }
        if let Some(session) = previous
            .clone()
            .filter(|s| written_in.is_none() && s.harness == harness)
        {
            let id = session.id.clone();
            let seat = self.claim_seat(&project_path, &id);
            {
                let op = sessions.op_lock(&id).await;
                let _resuming = op.lock().await;
                let ceiling = picked_mode.map_or(mode, |picked| super::spawn::lower(picked, mode));
                self.resume_exited_lead(session, main.project_path, ceiling)
                    .await?;
            }
            self.note_turn_by(context.author.as_ref(), &id);
            let context = SendContext {
                seat: Some(seat.clone()),
                at_most: picked_mode,
                ..context
            };
            let sent = sessions.send(&id, text, docs, prompt, nonce, context).await;
            if seat.changed() {
                self.deliver_held_notices(&id).await;
            }
            return sent.map(|()| id);
        }
        if picked.as_ref().is_some_and(|p| p.harness != harness) {
            return Err(CoreError::LeadOtherEngine { harness });
        }
        sessions.check_new_lead_sign_in(harness).await?;
        // WHY: the last archived or cleared Lead can still hold agents and worktrees.
        let from = match &previous {
            Some(previous) => Some(previous.id.clone()),
            None => self.lead_that_left(&main.id).await?,
        };
        let background = match written_in.as_ref().or(previous.as_ref()) {
            Some(chat) => Some(self.predecessor_context(chat).await?),
            None => None,
        };
        let chosen = match picked {
            Some(picked) => LeadModelSettings {
                model: picked.model,
                effort: picked.effort,
            },
            None => settings.launch_model(harness, &self.runtime.settings.get().await.providers),
        };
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
                    permission_mode: Some(picked_mode.unwrap_or(mode)),
                    prompt_name: prompt.map(str::to_string),
                    client_message_id: nonce.map(str::to_string),
                    parent_session_id: None,
                    agent_key: None,
                    allow_network: false,
                },
                SessionLineage::lead(from.clone()),
            )
            .await?;
        let id = started.session.id.clone();
        let handoff = started.handoff.take();
        if let Some(mode) = picked_mode {
            let _changing = self.runtime.lead_clearance.write().await;
            let registry = &self.runtime.session_registry;
            registry.choose_lead_mode(&id, mode).await;
        }
        let _seat = self.claim_seat(&project_path, &id);
        // Before the launch, so a codex sandbox opens the worktrees it takes over.
        if let Some(handoff) = &handoff {
            self.relink(&project_path, std::slice::from_ref(&handoff.from), &id);
        }
        if let Some(background) = &background {
            started.launch.frame_prompt(
                "You take over as this project's Lead Engineer from your predecessor on another engine. The agents it started and the worktrees it owned are now yours.",
                background,
            );
        }
        let launched = sessions
            .launch_and_converse(started.launch, context.author)
            .await;
        match (&launched, handoff) {
            // So the next message switches again, from the Lead that still works.
            (Err(_), Some(_)) => self.retire(&project_path, &id).await?,
            (Ok(()), handoff) => {
                let changed = self.take_seat(&project_path, &id).await.unwrap_or_else(|error| {
                    tracing::warn!(session = %id, %error, "failed to gather what earlier Leads held");
                    false
                });
                self.stop_other_leads(&project_path, &id).await;
                if background.is_none() && from.is_some() {
                    super::notices::tell_open_asks(self.runtime, &id).await;
                }
                if handoff.is_some() || changed {
                    self.deliver_held_notices(&id).await;
                }
            }
            (Err(_), None) => {}
        }
        launched.map(|()| id)
    }

    fn claim_seat(&self, project: &str, lead: &str) -> SeatClaim {
        let claimed = self.runtime.claimed_seats.clone();
        claimed
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(lead.to_string());
        SeatClaim(Arc::new(Claim {
            project: project.to_string(),
            lead: lead.to_string(),
            changed: AtomicBool::new(false),
            claimed,
        }))
    }

    pub(crate) async fn take_claimed_seat(&self, SeatClaim(claim): &SeatClaim) -> Result<()> {
        let changed = self.take_seat(&claim.project, &claim.lead).await?;
        claim.changed.store(changed, Ordering::Release);
        self.stop_other_leads(&claim.project, &claim.lead).await;
        Ok(())
    }

    pub(crate) async fn restore_lead(&self, lead: &Session) -> Result<()> {
        let main = (self.runtime.workstreams().find(&lead.workstream_id)).await?;
        let changed = self
            .change_seat(&main.project_path, &lead.id, Db::restore_lead)
            .await?;
        if changed && self.runtime.sessions().is_live(&lead.id).await {
            self.deliver_held_notices(&lead.id).await;
        }
        Ok(())
    }

    async fn take_seat(&self, project: &str, lead: &str) -> Result<bool> {
        self.change_seat(project, lead, Db::seat_lead).await
    }

    async fn change_seat(
        &self,
        project: &str,
        lead: &str,
        change: fn(&Db, &str) -> Result<Option<Vec<String>>>,
    ) -> Result<bool> {
        let (db, id) = (self.runtime.db.clone(), lead.to_string());
        let changing = self.runtime.lead_clearance.write().await;
        let from = blocking(move || change(&db, &id)).await?;
        drop(changing);
        if let Some(from) = &from {
            self.relink(project, from, lead);
        }
        Ok(from.is_some())
    }

    async fn stop_other_leads(&self, project: &str, lead: &str) {
        let sessions = self.runtime.sessions();
        let (db, path) = (self.runtime.db.clone(), project.to_string());
        let leads = blocking(move || db.project_lead_ids(&path))
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%project, %error, "failed to look for Leads that no longer sit");
                HashSet::new()
            });
        for other in leads.iter().filter(|id| *id != lead) {
            if sessions.is_live(other).await
                && let Err(error) = sessions.kill(other).await
            {
                tracing::warn!(session = %other, %error, "failed to stop a Lead that no longer sits");
            }
        }
    }

    /// For a caller holding the session's op lock.
    pub(super) async fn resume_exited_lead(
        &self,
        session: Session,
        project_path: String,
        mode: PermissionMode,
    ) -> Result<()> {
        let sessions = self.runtime.sessions();
        if sessions.is_live(&session.id).await {
            return Ok(());
        }
        let (_wait, mut stop) = sessions.begin_resume(&session.id).await;
        sessions
            .wait_for_stopping_exit(&session.id, &mut stop)
            .await?;
        sessions
            .launch_checked(
                LaunchSessionParams {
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
                },
                Some(stop.seq()),
            )
            .await
            .map(drop)
    }

    pub async fn clear_lead(&self, session_id: &str) -> Result<()> {
        let sessions = self.runtime.sessions();
        let lead = (sessions.get(session_id).await?)
            .filter(|row| row.lead)
            .ok_or_else(|| CoreError::SessionNotFound {
                session_id: session_id.to_string(),
            })?;
        let main = self.runtime.workstreams().find(&lead.workstream_id).await?;
        let _one_lead = self.lock_lead(&main.project_path).await;
        let op = sessions.op_lock(session_id).await;
        let _relaunching = op.lock().await;
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        let changing = self.runtime.lead_clearance.write().await;
        blocking(move || db.clear_lead(&id)).await?;
        drop(changing);
        let _ = self.runtime.events.send(RuntimeEvent::WorkstreamsChanged {
            project_path: main.project_path,
        });
        // WHY: a message its harness still takes while it exits would seat it again.
        if let Err(error) = sessions.kill_and_see_out(session_id).await {
            tracing::warn!(session = %session_id, %error, "failed to stop a cleared Lead");
        }
        Ok(())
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
            .find(|w| w.lead)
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
        let held = self.hold_lead_of(caller).await?;
        if let Some(seat) = self.lead_seat(caller).await? {
            seat.check()?;
        }
        Ok(held)
    }

    pub(crate) async fn hold_lead_of(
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
        Ok(Some(self.lock_lead(&workstream.project_path).await))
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
        let changing = self.runtime.lead_clearance.write().await;
        let back = blocking(move || {
            let back = db.retire_unlaunched_lead(&id)?;
            lead_dirs::remove(&data, &id);
            Ok(back)
        })
        .await?;
        drop(changing);
        if let Some(back) = back {
            self.deliver_held_notices(&back).await;
            self.relink(project, &[never_ran.to_string()], &back);
        }
        Ok(())
    }

    fn relink(&self, project: &str, from: &[String], to: &str) {
        let caller = |id: &str| AgentCaller::Session {
            session_id: id.to_string(),
        };
        let to = caller(to);
        for from in from {
            let from = caller(from);
            self.runtime.agent_links.reparent(&from, &to);
            self.runtime.pty_agents.reparent(&from, &to);
        }
        let _ = self.runtime.events.send(RuntimeEvent::WorkstreamsChanged {
            project_path: project.to_string(),
        });
    }

    /// Every Lead row of the caller's project when the caller is the Lead that sits there, so
    /// what an earlier Lead spawned is the seat's; empty for any other caller.
    pub(super) async fn seat_leads(&self, caller: &AgentCaller) -> Result<HashSet<String>> {
        match self.lead_seat(caller).await? {
            Some(seat) if seat.sits() => {
                let db = self.runtime.db.clone();
                blocking(move || db.project_lead_ids(&seat.project)).await
            }
            _ => Ok(HashSet::new()),
        }
    }

    /// Who hears what was meant for `caller`, a Lead row that no longer leads: the Lead that took
    /// over from it, or else the Lead that sits in its project. `None` for a Lead that sits, one
    /// still running (a person resumed it, so it hears for itself) and any other caller.
    pub(crate) async fn lead_heir(&self, caller: &AgentCaller) -> Result<Option<AgentCaller>> {
        let Some(seat) = self.lead_seat(caller).await? else {
            return Ok(None);
        };
        let (db, id) = (self.runtime.db.clone(), seat.lead.clone());
        let heir = match blocking(move || db.lead_replacement(&id)).await? {
            Some(successor) => Some(successor),
            None if seat.sitting.as_deref() == Some(&seat.lead) => None,
            None if self.runtime.sessions().is_live(&seat.lead).await => None,
            None => seat.sitting,
        };
        Ok(heir.map(|session_id| AgentCaller::Session { session_id }))
    }

    /// A Lead row's project and the Lead that sits there; `None` for a caller that is no Lead row.
    pub(super) async fn lead_seat(&self, caller: &AgentCaller) -> Result<Option<LeadSeat>> {
        let AgentCaller::Session { session_id } = caller else {
            return Ok(None);
        };
        let Some(lead) = self
            .runtime
            .sessions()
            .get(session_id)
            .await?
            .filter(|s| s.lead)
        else {
            return Ok(None);
        };
        let project = self
            .runtime
            .workstreams()
            .find(&lead.workstream_id)
            .await?
            .project_path;
        let main = self
            .active_workstreams(&project)
            .await?
            .into_iter()
            .find(|w| w.lead);
        let sitting = match main {
            Some(main) => self.sitting_lead(&main.id).await?.map(|s| s.id),
            None => None,
        };
        Ok(Some(LeadSeat {
            lead: lead.id,
            project,
            sitting,
        }))
    }

    pub(super) async fn sitting_lead(&self, main: &str) -> Result<Option<Session>> {
        let (db, main) = (self.runtime.db.clone(), main.to_string());
        blocking(move || match db.sitting_lead_id(&main)? {
            Some(id) => db.get_session(&id),
            None => Ok(None),
        })
        .await
    }

    // WHY: a start that failed is archived too, but holds nothing once its handoff is taken back.
    async fn lead_that_left(&self, main: &str) -> Result<Option<String>> {
        let (db, main) = (self.runtime.db.clone(), main.to_string());
        blocking(move || {
            db.leads_that_left(&main)?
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

    /// The Lead's own in-place workstream, made for it when it has none: never a user's.
    async fn main_workstream(&self, project_path: &str) -> Result<Workstream> {
        let active = self.active_workstreams(project_path).await?;
        if let Some(main) = active.into_iter().find(|w| w.lead) {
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
                lead: true,
            })
            .await?;
        Ok(created.item)
    }

    pub(super) async fn active_workstreams(&self, project_path: &str) -> Result<Vec<Workstream>> {
        self.runtime
            .workstreams()
            .list(ListWorkstreamsRequest {
                project_path: project_path.to_string(),
                include_archived: false,
            })
            .await
    }
}

pub(super) struct LeadSeat {
    pub(super) lead: String,
    project: String,
    pub(super) sitting: Option<String>,
}

impl LeadSeat {
    pub(super) fn sits(&self) -> bool {
        self.sitting.as_deref() == Some(&self.lead)
    }

    pub(super) fn check(&self) -> Result<()> {
        match &self.sitting {
            _ if self.sits() => Ok(()),
            Some(_) => Err(super::denied(
                "another Lead leads this project now, so this one can change nothing; leave the \
                 work to that Lead",
            )),
            None => Err(super::denied(
                "this Lead does not lead the project now; it leads again once the user sends a \
                 message in its chat",
            )),
        }
    }
}
