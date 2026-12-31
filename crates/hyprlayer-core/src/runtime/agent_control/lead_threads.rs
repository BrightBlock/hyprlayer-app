use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use hyprlayer_models::{
    ClientRef, LeadHandover, LeadHandoverUpdate, LeadMessage, LeadMessageDraft, LeadMessageReceipt,
    LeadMessageState, LeadParty, LeadPeer, LeadReview, LeadReviewDecision, LeadReviewReason,
    LeadThread, LeadThreadBrief, NoticeAbout, PermissionMode, RuntimeEvent, UiRequest,
};

use super::leads::LeadMessage as LeadTurn;
use super::{AgentControlService, AgentIdentity, blocking, denied};
use crate::error::{CoreError, Result};
use crate::runtime::lead_dirs;
use crate::runtime::sessions::SendContext;
use crate::store::{
    NewLeadMessage, Session, StoredMessage, StoredThread, Workstream, project_labels,
};

const TEXT_MAX: u64 = 256 * 1024;
const SUMMARY_CHARS: usize = 300;

const ARRIVING: &str = "[from hyprlayer]\n\nYou start now because another project's Lead wrote to you. What it wrote follows on its own.";

pub(super) struct Labels {
    names: BTreeMap<String, String>,
    here: BTreeSet<String>,
}

fn invalid(detail: impl Into<String>) -> CoreError {
    CoreError::LeadThreadInvalid {
        detail: detail.into(),
    }
}

fn no_thread(id: &str) -> CoreError {
    invalid(format!("this project has no thread {id}"))
}

fn one_line(field: &str, text: &str) -> Result<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.chars().count() {
        0 => Err(invalid(format!("give a {field}"))),
        n if n > SUMMARY_CHARS => Err(invalid(format!(
            "keep the {field} under {SUMMARY_CHARS} characters; the rest goes in `text`"
        ))),
        _ => Ok(text),
    }
}

#[cfg(unix)]
fn is_same(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(windows)]
fn is_same(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    let marks = |m: &std::fs::Metadata| (m.creation_time(), m.last_write_time(), m.file_size());
    marks(a) == marks(b)
}

fn scratch_file(scratch: &Path, named: &str) -> Result<String> {
    use std::io::Read as _;
    let refused = |why: &str| invalid(format!("{named} can't be handed over: {why}"));
    let root = dunce::canonicalize(scratch).map_err(|_| refused("you have no scratch folder"))?;
    let real = || dunce::canonicalize(root.join(named)).map_err(|_| refused("it isn't there"));
    let path = real()?;
    if !path.starts_with(&root) {
        return Err(refused("it isn't in your scratch folder"));
    }
    if !std::fs::metadata(&path)?.is_file() {
        return Err(refused("it isn't a regular file"));
    }
    let file = std::fs::File::open(&path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || real()? != path || !is_same(&opened, &std::fs::metadata(&path)?) {
        return Err(refused("it changed while it was read"));
    }
    let mut bytes = Vec::new();
    file.take(TEXT_MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > TEXT_MAX {
        return Err(refused("it is over 256 KB"));
    }
    String::from_utf8(bytes).map_err(|_| refused("it isn't text"))
}

pub(super) fn label<'a>(labels: &'a Labels, path: &str) -> &'a str {
    (labels.names.get(path)).map_or("a removed project", String::as_str)
}

fn brief(thread: &StoredThread, labels: &Labels, with_paths: bool) -> LeadThreadBrief {
    let party = |path: &String| LeadParty {
        name: label(labels, path).to_string(),
        path: (with_paths && labels.here.contains(path)).then(|| path.clone()),
    };
    LeadThreadBrief {
        id: thread.id.clone(),
        subject: thread.subject.clone(),
        parties: [party(&thread.projects[0]), party(&thread.projects[1])],
        allowed: thread.allowed,
        waiting: thread.waiting,
        handover: thread.handover,
        active_handover: thread.active_handover,
        working: thread.working,
        last_seq: thread.last_seq,
        updated_at: thread.updated_at,
    }
}

fn heard_by(message: &StoredMessage, project: &str) -> bool {
    match (message.from_project == project, &message.from_session) {
        (true, Some(_)) => true,
        (true, None) => false,
        (false, _) => message.state == LeadMessageState::Delivered,
    }
}

fn brief_for(
    project: &str,
    thread: &StoredThread,
    messages: &[StoredMessage],
    labels: &Labels,
) -> Option<LeadThreadBrief> {
    let heard: Vec<&StoredMessage> = (messages.iter())
        .filter(|message| heard_by(message, project))
        .collect();
    let opening = (heard.iter())
        .find(|message| message.title.is_some())
        .or(heard.first())?;
    Some(LeadThreadBrief {
        subject: opening.name().to_string(),
        waiting: (heard.iter())
            .filter(|message| message.waits_for().is_some())
            .count() as u32,
        handover: heard.iter().rev().find_map(|message| message.handover),
        active_handover: heard.iter().any(|message| {
            matches!(
                message.handover,
                Some(
                    hyprlayer_models::LeadHandoverState::Accepted
                        | hyprlayer_models::LeadHandoverState::Blocked
                )
            )
        }),
        updated_at: heard.last()?.created_at,
        last_seq: 0,
        ..brief(thread, labels, false)
    })
}

fn shown(message: StoredMessage, labels: &Labels) -> LeadMessage {
    LeadMessage {
        review: message.waits_for(),
        from: label(labels, &message.from_project).to_string(),
        to: label(labels, &message.to_project).to_string(),
        handover: message.handover.map(|state| LeadHandover {
            state,
            reason: message.handover_reason,
        }),
        approved: message.decided_at.is_some() && message.state != LeadMessageState::Declined,
        id: message.id,
        thread_id: message.thread_id,
        kind: message.kind,
        reply_to: message.reply_to,
        title: message.title,
        summary: message.summary,
        text: message.text,
        risks: message.risks,
        state: message.state,
        event: message.event,
        reason: message.reason,
        created_at: message.created_at,
    }
}

fn receipt_note(review: Option<LeadReviewReason>) -> &'static str {
    match review {
        None => "Sent.",
        Some(LeadReviewReason::Modes) => {
            "It waits for the user, who reviews messages unless both Leads run in bypass mode. You hear if they decline it."
        }
        Some(LeadReviewReason::Marked) => {
            "It waits for the user, because of what you marked. You hear if they decline it."
        }
        Some(LeadReviewReason::SentBack) => {
            "It waits for the user, because it replaces a handover they had to check."
        }
        Some(LeadReviewReason::Unattended) => {
            "It waits for the user: these two Leads have written a lot with no word from them and no work moving. Send nothing more until they decide."
        }
    }
}

impl AgentControlService<'_> {
    pub(super) async fn seated(&self, project_path: &str) -> Result<Option<(Workstream, Session)>> {
        let reachable = self.reachable(project_path).await?;
        Ok(reachable.and_then(|(main, lead)| Some((main, lead?))))
    }

    // WHY: a cleared Lead's project still takes messages: the next one starts a new Lead.
    pub(super) async fn reachable(
        &self,
        project_path: &str,
    ) -> Result<Option<(Workstream, Option<Session>)>> {
        let enabled = (self.runtime.settings.get().await)
            .agent_control
            .lead()
            .enabled;
        let main =
            (self.active_workstreams(project_path).await?.into_iter()).find(|w| w.lead && enabled);
        let Some(main) = main else {
            return Ok(None);
        };
        if let Some(lead) = self.sitting_lead(&main.id).await? {
            return Ok(Some((main, Some(lead))));
        }
        let (db, id) = (self.runtime.db.clone(), main.id.clone());
        let waits = blocking(move || db.lead_seat_waits(&id)).await?;
        Ok(waits.then_some((main, None)))
    }

    pub(super) async fn deliver_to_lead(
        &self,
        project_path: &str,
        id: &str,
        author: ClientRef,
    ) -> Result<String> {
        let _one_lead = self.lock_lead(project_path).await;
        let settings = self.runtime.settings.get().await.agent_control.lead();
        let (main, lead) = self
            .reachable(project_path)
            .await?
            .ok_or_else(|| denied("that project has no Lead"))?;
        let context = SendContext {
            author: Some(author),
            ..SendContext::default()
        };
        let sessions = self.runtime.sessions();
        let harness = settings.harness(project_path);
        let lead = match lead {
            Some(lead) if lead.harness == harness => {
                let id = lead.id.clone();
                let op = sessions.op_lock(&id).await;
                let _resuming = op.lock().await;
                self.resume_exited_lead(lead, main.project_path, settings.permission_mode())
                    .await?;
                id
            }
            lead => {
                let arriving = LeadTurn {
                    text: ARRIVING,
                    context: context.clone(),
                    ..LeadTurn::default()
                };
                self.deliver_lead(main, lead, settings, arriving).await?
            }
        };
        let letter = SendContext {
            letter: true,
            ..context
        };
        sessions
            .send(&lead, "", &[], None, Some(id), letter)
            .await?;
        Ok(lead)
    }

    pub(super) fn note_turn_by(&self, author: Option<&ClientRef>, session_id: &str) {
        if !author.is_some_and(ClientRef::is_agent) {
            self.note_human_turn(session_id);
        }
    }

    pub async fn check_sitting_lead(&self, identity: &AgentIdentity) -> Result<()> {
        let seat = match identity.lead {
            true => self.lead_seat(&identity.caller).await?,
            false => None,
        };
        match seat {
            Some(seat) => seat.check(),
            None => Err(denied("only a project's Lead may do this")),
        }
    }

    pub(crate) async fn check_bypass_lead(&self, identity: &AgentIdentity) -> Result<()> {
        self.check_sitting_lead(identity).await?;
        let bypass = Some(PermissionMode::BypassPermissions);
        if self.mode_of(identity).await != bypass
            || self.lead_mode(&identity.project_path).await? != bypass
        {
            return Err(denied("a Lead does this only in bypass mode"));
        }
        Ok(())
    }

    pub(super) async fn lead_labels(&self) -> Result<Labels> {
        let db = self.runtime.db.clone();
        let projects = blocking(move || db.lead_projects()).await?;
        let named: Vec<(String, String)> = (projects.iter())
            .map(|(path, name, _)| (path.clone(), name.clone()))
            .collect();
        Ok(Labels {
            names: project_labels(&named),
            here: (projects.into_iter())
                .filter_map(|(path, _, here)| here.then_some(path))
                .collect(),
        })
    }

    pub async fn list_peer_leads(&self, identity: &AgentIdentity) -> Result<Vec<LeadPeer>> {
        let mine = identity.project_path.clone();
        let labels = self.lead_labels().await?;
        let db = self.runtime.db.clone();
        let project = mine.clone();
        let threads: Vec<(StoredThread, Vec<StoredMessage>)> = blocking(move || {
            (db.lead_threads(&project)?.into_iter())
                .map(|thread| Ok((db.lead_thread_messages(&thread.id)?, thread)))
                .map(|read: Result<_>| read.map(|(messages, thread)| (thread, messages)))
                .collect()
        })
        .await?;
        let settings = self.runtime.settings.get().await.agent_control.lead();
        let mut peers = Vec::new();
        for path in labels.here.iter().filter(|path| **path != mine) {
            let Some((_, lead)) = self.reachable(path).await? else {
                continue;
            };
            let running = match &lead {
                Some(lead) => self.runtime.sessions().is_live(&lead.id).await,
                None => false,
            };
            peers.push(LeadPeer {
                project: label(&labels, path).to_string(),
                harness: settings.harness(path),
                running,
                threads: threads
                    .iter()
                    .filter(|(thread, _)| thread.other(&mine) == Some(path.as_str()))
                    .filter_map(|(thread, messages)| brief_for(&mine, thread, messages, &labels))
                    .collect(),
            });
        }
        Ok(peers)
    }

    pub async fn read_lead_thread(
        &self,
        identity: &AgentIdentity,
        thread_id: &str,
    ) -> Result<LeadThread> {
        let mine = &identity.project_path;
        let thread = self.my_thread(mine, thread_id).await?;
        let labels = self.lead_labels().await?;
        let messages = self.thread_messages(thread_id).await?;
        Ok(LeadThread {
            brief: brief_for(mine, &thread, &messages, &labels)
                .ok_or_else(|| no_thread(thread_id))?,
            messages: (messages.into_iter())
                .filter(|message| heard_by(message, mine))
                .map(|message| shown(message, &labels))
                .collect(),
        })
    }

    pub async fn lead_thread(&self, thread_id: &str) -> Result<LeadThread> {
        let labels = self.lead_labels().await?;
        let (db, id) = (self.runtime.db.clone(), thread_id.to_string());
        let thread = blocking(move || db.lead_thread(&id))
            .await?
            .ok_or_else(|| invalid("that thread is gone"))?;
        let messages = self.thread_messages(thread_id).await?;
        Ok(LeadThread {
            brief: brief(&thread, &labels, true),
            messages: messages.into_iter().map(|m| shown(m, &labels)).collect(),
        })
    }

    async fn thread_messages(&self, thread_id: &str) -> Result<Vec<StoredMessage>> {
        let (db, id) = (self.runtime.db.clone(), thread_id.to_string());
        blocking(move || db.lead_thread_messages(&id)).await
    }

    pub async fn lead_threads(&self, project: &str) -> Result<Vec<LeadThreadBrief>> {
        let labels = self.lead_labels().await?;
        let (db, project) = (self.runtime.db.clone(), project.to_string());
        let threads = blocking(move || db.visible_lead_threads(&project)).await?;
        Ok(threads.iter().map(|t| brief(t, &labels, true)).collect())
    }

    pub async fn clear_lead_thread(&self, thread_id: &str, up_to_seq: i64) -> Result<()> {
        let (db, id) = (self.runtime.db.clone(), thread_id.to_string());
        let thread = blocking(move || db.clear_lead_thread(&id, up_to_seq)).await?;
        self.announce_thread(&thread.id, thread.projects.to_vec());
        Ok(())
    }

    pub async fn lead_reviews(&self) -> Result<Vec<LeadReview>> {
        let labels = self.lead_labels().await?;
        let db = self.runtime.db.clone();
        blocking(move || {
            db.lead_reviews()?
                .into_iter()
                .filter_map(|message| {
                    let reason = message.waits_for()?;
                    match db.lead_thread(&message.thread_id) {
                        Ok(thread) => Some(Ok(LeadReview {
                            thread: brief(&thread?, &labels, true),
                            message: shown(message, &labels),
                            reason,
                        })),
                        Err(e) => Some(Err(e)),
                    }
                })
                .collect()
        })
        .await
    }

    async fn my_thread(&self, project: &str, thread_id: &str) -> Result<StoredThread> {
        let (db, id) = (self.runtime.db.clone(), thread_id.to_string());
        blocking(move || db.lead_thread(&id))
            .await?
            .filter(|thread| thread.other(project).is_some())
            .ok_or_else(|| no_thread(thread_id))
    }

    async fn addressee(&self, mine: &str, draft: &LeadMessageDraft) -> Result<String> {
        if let Some(id) = &draft.thread_id {
            let thread = self.my_thread(mine, id).await?;
            let other = thread.other(mine).unwrap_or_default().to_string();
            return match &draft.project {
                Some(named) if *named != label(&self.lead_labels().await?, &other) => {
                    Err(invalid(format!("thread {id} isn't with {named}")))
                }
                _ => Ok(other),
            };
        }
        let named = draft
            .project
            .as_deref()
            .ok_or_else(|| invalid("name the `project`, or the `thread_id` to answer in"))?;
        let labels = self.lead_labels().await?;
        (labels.names.iter())
            .find(|(path, label)| label.as_str() == named && path.as_str() != mine)
            .map(|(path, _)| path.clone())
            .ok_or_else(|| invalid(format!("there is no other project {named}; see list_leads")))
    }

    pub async fn send_lead_message(
        &self,
        identity: &AgentIdentity,
        draft: LeadMessageDraft,
    ) -> Result<LeadMessageReceipt> {
        let mine = identity.project_path.clone();
        let to = self.addressee(&mine, &draft).await?;
        let theirs = self.reachable(&to).await?;
        if theirs.is_none() {
            return Err(denied("that project has no Lead to message"));
        }
        let summary = one_line("summary", &draft.summary)?;
        let title = draft
            .title
            .as_deref()
            .map(|title| one_line("title", title))
            .transpose()?;
        let text = match (draft.text, draft.file) {
            (Some(_), Some(_)) => return Err(invalid("give `text` or `file`, not both")),
            (Some(text), None) if text.len() as u64 > TEXT_MAX => {
                return Err(invalid("that text is over 256 KB"));
            }
            (Some(text), None) => text,
            (None, None) => summary.clone(),
            (None, Some(file)) => {
                let scratch =
                    lead_dirs::scratch(&self.runtime.paths.app_data_dir, identity.caller.id());
                blocking(move || scratch_file(&scratch, &file)).await?
            }
        };
        if let Some(reply_to) = draft.reply_to.clone() {
            let answered = self.lead_message(&reply_to).await?;
            let there = (answered.as_ref().zip(draft.thread_id.as_ref()))
                .is_some_and(|(message, thread)| message.thread_id == *thread);
            if !there {
                return Err(invalid("`reply_to` names a message in that thread"));
            }
        }
        let changing = self.runtime.lead_clearance.write().await;
        let both_bypass = self.both_bypass(&mine, &to).await?;
        let new = NewLeadMessage {
            thread_id: draft.thread_id,
            from_project: mine,
            to_project: to,
            from_session: identity.caller.id().to_string(),
            reply_to: draft.reply_to,
            replaces: draft.replaces,
            title,
            summary,
            text,
            risks: draft.risks,
        };
        let db = self.runtime.db.clone();
        let sent = blocking(move || db.send_lead_message(new, both_bypass)).await?;
        drop(changing);
        self.lead_message_moved(&sent).await;
        Ok(LeadMessageReceipt {
            note: receipt_note(sent.waits_for()).into(),
            review: sent.waits_for(),
            state: sent.state,
            id: sent.id,
            thread_id: sent.thread_id,
        })
    }

    pub async fn update_lead_handover(
        &self,
        identity: &AgentIdentity,
        id: &str,
        update: LeadHandoverUpdate,
        reason: Option<&str>,
    ) -> Result<LeadMessage> {
        let reason = reason
            .map(|reason| one_line("reason", reason))
            .transpose()?;
        let (db, project, id, by) = (
            self.runtime.db.clone(),
            identity.project_path.clone(),
            id.to_string(),
            identity.caller.id().to_string(),
        );
        let (handover, moved) = blocking(move || {
            db.update_lead_handover(&project, &id, update, reason.as_deref(), &by)
        })
        .await?;
        if moved {
            self.lead_message_moved(&handover).await;
            self.announce_queue(&handover.to_project);
        }
        Ok(shown(handover, &self.lead_labels().await?))
    }

    pub async fn decide_lead_review(
        &self,
        id: &str,
        decision: LeadReviewDecision,
        by: Option<String>,
        note: Option<&str>,
    ) -> Result<LeadMessage> {
        let note = note.map(|note| one_line("note", note)).transpose()?;
        let (db, id) = (self.runtime.db.clone(), id.to_string());
        let decided =
            blocking(move || db.decide_lead_review(&id, decision, by.as_deref(), note.as_deref()))
                .await?;
        self.lead_message_moved(&decided).await;
        Ok(shown(decided, &self.lead_labels().await?))
    }

    pub async fn allow_lead_thread(&self, id: &str, allowed: bool) -> Result<LeadThreadBrief> {
        let (db, id) = (self.runtime.db.clone(), id.to_string());
        let thread = {
            let _changing = self.runtime.lead_clearance.write().await;
            blocking(move || db.allow_lead_thread(&id, allowed)).await?
        };
        self.announce_thread(&thread.id, thread.projects.to_vec());
        Ok(brief(&thread, &self.lead_labels().await?, true))
    }

    pub(super) async fn both_bypass(&self, a: &str, b: &str) -> Result<bool> {
        for project in [a, b] {
            if self.lead_mode(project).await? != Some(PermissionMode::BypassPermissions) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) async fn lead_mode(&self, project: &str) -> Result<Option<PermissionMode>> {
        let Some((_, lead)) = self.reachable(project).await? else {
            return Ok(None);
        };
        let settings = self.runtime.settings.get().await.agent_control.lead();
        let fresh = settings.permission_mode();
        let Some(lead) = lead.filter(|lead| lead.harness == settings.harness(project)) else {
            return Ok(Some(fresh));
        };
        let lower = |mode| super::spawn::lower(mode, fresh);
        let registry = &self.runtime.session_registry;
        let live = registry.permission_mode(&lead.id).await;
        // WHY: a restart can bring a Lead back in the mode it once asked for, above the setting.
        let chosen = registry.chosen_lead_mode(&lead.id).await;
        Ok(Some(match live {
            Some(mode) if chosen == live => mode,
            Some(mode) => lower(mode),
            None => lead.requested_permission_mode.map_or(fresh, lower),
        }))
    }

    pub(super) fn announce_thread(&self, thread_id: &str, project_paths: Vec<String>) {
        let _ = self.runtime.events.send(RuntimeEvent::LeadThreadsChanged {
            thread_id: thread_id.to_string(),
            project_paths,
        });
    }

    pub(crate) fn lead_project_removed(&self, threads: Vec<(String, String)>) {
        for (thread, project) in threads {
            self.announce_queue(&project);
            self.post_lead_messages(&project);
            self.announce_thread(&thread, vec![project]);
        }
    }

    pub(super) async fn lead_message_moved(&self, message: &StoredMessage) {
        self.announce_thread(
            &message.thread_id,
            vec![message.from_project.clone(), message.to_project.clone()],
        );
        if message.waits_for().is_some() {
            self.ask_user_to_review(message).await;
        }
        for project in [&message.to_project, &message.from_project] {
            self.post_lead_messages(project);
        }
    }

    pub(super) async fn handover_moved(&self, id: Option<&str>) {
        let Some(id) = id.map(str::to_string) else {
            return;
        };
        let db = self.runtime.db.clone();
        if let Ok(Some(handover)) = blocking(move || db.lead_message(&id)).await {
            self.lead_message_moved(&handover).await;
        }
    }

    async fn ask_user_to_review(&self, message: &StoredMessage) {
        let (Ok(labels), Ok(Some((main, _)))) = (
            self.lead_labels().await,
            self.reachable(&message.from_project).await,
        ) else {
            return;
        };
        let (from, to) = (
            label(&labels, &message.from_project),
            label(&labels, &message.to_project),
        );
        let title = match message.waits_for() {
            Some(LeadReviewReason::SentBack) if message.state != LeadMessageState::Waiting => {
                format!("{to} sent work back to {from}")
            }
            _ => format!("{from}: message to {to}"),
        };
        let _ = self.runtime.events.send(RuntimeEvent::UiRequested {
            request: UiRequest::Notify {
                workstream_id: main.id,
                title,
                body: message.summary.clone(),
                session_id: None,
                terminal_id: None,
                from_lead: false,
                about: Some(NoticeAbout::Review {
                    message_id: message.id.clone(),
                }),
                asking: None,
            },
        });
    }

    pub(super) fn note_lead_attended(&self, target_id: &str) {
        let (db, id) = (self.runtime.db.clone(), target_id.to_string());
        tokio::task::spawn_blocking(move || {
            if let Err(e) = db.note_lead_attended(&id) {
                tracing::warn!("session {id}: a person's turn was not counted: {e}");
            }
        });
    }
}
