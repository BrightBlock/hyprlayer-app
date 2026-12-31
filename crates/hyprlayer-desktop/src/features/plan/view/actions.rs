//! Plan mutations, approval, build launches and tab/doc actions for `PlanView`.

use gpui::{App, Context, Window};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::docs::frontmatter::{FmPatch, FmValue};
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_models::{GoalSource, GoalSpec, Stage};
use hyprlayer_proto::WireError;
use hyprlayer_server::streams::{StreamRequest, StreamResponse, StreamStartOpts};

use super::{PlanView, Source};
use crate::error::UiError;
use crate::features::goals::{GoalRequest, StartRequest, Target};
use crate::features::terminal::{ActionAgent, launch_in_cli, runs_in_cli};
use crate::plan_doc::{self as doc, stem};
use crate::tabs::kinds::{self, Change};
use crate::tabs::tree::{DOC, SESSION, TabSpec};

fn status_patch() -> FmPatch {
    FmPatch {
        set: vec![("status".into(), FmValue::Str("active".into()))],
        remove: Vec::new(),
    }
}

/// The agent may be editing the same file, so a stale mtime gets one retry on a fresh read.
async fn retry_conflict<T, F, Fut>(mut attempt: F) -> Result<T, WireError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, WireError>>,
{
    match attempt().await {
        Err(e) if e.code == "doc_conflict" => attempt().await,
        other => other,
    }
}

/// `activatePlan`: a draft becomes active once something builds from it.
async fn activate(c: &RpcClient, path: &str) -> Result<(), WireError> {
    retry_conflict(move || async move {
        let doc = c.get_doc(path.to_string()).await?;
        if doc::is_draft(doc::parse(&doc.content, path).status.as_deref()) {
            c.patch_doc_frontmatter(path.to_string(), status_patch(), doc.mtime_ms)
                .await?;
        }
        Ok(())
    })
    .await
}

/// `checkOffTasks` for one manual check; an unchanged doc is not saved.
async fn check_off(c: &RpcClient, path: &str, key: &str, title: &str) -> Result<(), WireError> {
    retry_conflict(move || async move {
        let doc = c.get_doc(path.to_string()).await?;
        match doc::toggle(&doc.content, key, title, true) {
            Some(next) if next != doc.content => {
                c.save_doc(path.to_string(), next, doc.mtime_ms).await?;
                Ok(())
            }
            _ => Ok(()),
        }
    })
    .await
}

impl PlanView {
    pub(super) fn open_tab(&self, spec: TabSpec, cx: &mut App) {
        kinds::request(&self.place, Change::Open(spec), cx);
    }

    /// `headerAction`: a thoughts doc opens in the Library with its project to go back to, any
    /// other file in a doc tab.
    pub(super) fn open_doc(&self, window: &mut Window, cx: &mut App) {
        let indexed = self.indexed(cx);
        let id = (self.source.doc())
            .and_then(|doc| doc.read(cx).last())
            .map(|d| d.meta.id.clone());
        match id.filter(|_| indexed) {
            Some(id) => {
                let from = self.services.workstreams.read(cx).last().and_then(|l| {
                    l.iter()
                        .find(|w| w.item.id == self.place.workstream)
                        .map(|w| w.item.project_path.clone())
                });
                if let Some(nav) = cx
                    .global::<crate::navigation::ShellServices>()
                    .nav
                    .upgrade()
                {
                    nav.update(cx, |n, cx| n.show_doc(id, from, window, cx));
                }
            }
            None => {
                let spec = TabSpec::keyed(DOC, self.path.clone(), stem(&self.path));
                self.open_tab(spec, cx);
            }
        }
    }

    /// `openPlanStageTab`: the implement tab carries the plan it was approved from.
    pub(super) fn open_session(&self, session: String, cx: &mut App) {
        let spec = TabSpec::keyed(SESSION, session, "Implement").with_doc(&self.path, "plan");
        self.open_tab(spec, cx);
    }

    pub(super) fn reread(&self, cx: &mut Context<Self>) {
        if let Some(doc) = self.source.doc().cloned() {
            doc.update(cx, |q, cx| q.invalidate(cx));
        }
    }

    /// `requestTranscriptJump`: the inline plan's card in the chat beside the aside.
    pub(super) fn show_in_chat(&self, cx: &mut App) {
        let Source::Inline { transcript, .. } = &self.source else {
            return;
        };
        let Some((transcript, plan)) = transcript.upgrade().zip(self.inline_plan(cx)) else {
            return;
        };
        transcript.update(cx, |t, cx| t.scroll_to_tool(&plan.tool_use_id, cx));
    }

    /// `approvePlan` for a thoughts doc: starts the implement session with the plan attached,
    /// and only once it launched marks a draft active.
    pub(super) fn approve(&mut self, cx: &mut Context<Self>) {
        if self.building() || self.latched(cx) || self.services.app_settings(cx).is_none() {
            return;
        }
        self.approving = true;
        self.error = None;
        cx.notify();
        match runs_in_cli(Stage::Implement, cx) {
            true => self.approve_in_cli(cx),
            false => self.build(cx),
        }
    }

    /// `approvePlan` with Settings' CLI default: the plan goes active, then an agent tab builds it.
    pub(super) fn approve_in_cli(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        self.services.call(
            move |c| async move { activate(&c, &path).await },
            |this, result, cx| match result {
                Ok(()) => this.build_in_cli(cx),
                Err(e) => {
                    this.approving = false;
                    this.error = Some(e);
                    cx.notify();
                }
            },
            cx,
        );
    }

    pub(super) fn build_in_cli(&mut self, cx: &mut Context<Self>) {
        let action = ActionAgent::new(Stage::Implement, "Implement").docs(vec![self.path.clone()]);
        let Some(launched) = launch_in_cli(&self.place.workstream, action, cx) else {
            return self.build(cx);
        };
        cx.spawn(async move |this, cx| {
            let started = launched.wait().await;
            let _ = this.update(cx, |this, cx| {
                this.approving = false;
                if started {
                    this.latch(cx);
                }
                this.reread(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// `approvePlanAndBuild`'s native start: an implement session on the plan, which then goes active.
    pub(super) fn build(&mut self, cx: &mut Context<Self>) {
        let launch = self.launch(cx);
        let (ws, path) = (self.place.workstream.clone(), self.path.clone());
        self.services.call(
            move |c| async move {
                let request = StreamRequest::StartStageSession {
                    workstream_id: ws,
                    stage: Stage::Implement,
                    input: String::new(),
                    attached_docs: vec![path.clone()],
                    opts: StreamStartOpts {
                        harness: Some(launch.harness),
                        model: launch.model,
                        effort: launch.effort,
                        permission_mode: launch.permission,
                        ..StreamStartOpts::default()
                    },
                    echo_user_messages: false,
                    with_meta: false,
                    all_partials: false,
                };
                let (response, stream_id, events) = c.open_session_stream(request).await?;
                let StreamResponse::StartStageSession { session, .. } = response else {
                    let _ = c.cancel_stream(stream_id).await;
                    return Err(WireError::protocol(
                        "start_stage_session was answered with another command's response",
                    ));
                };
                // The session lives on in the server; this client never reads its stream.
                let launched = c.launch_and_converse(session.id.clone()).await;
                let _ = c.cancel_stream(stream_id).await;
                drop(events);
                launched?;
                let activated = activate(&c, &path).await.err();
                Ok((session.id, activated))
            },
            |this, result, cx| {
                this.approving = false;
                match result {
                    Ok((session, activated)) => {
                        this.latch(cx);
                        this.error = activated.map(UiError::from);
                        this.open_session(session, cx);
                        this.reread(cx);
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
            cx,
        );
    }

    /// `approvePlanUntilMet`: the derived goal starts its own implement session.
    pub(super) fn approve_until(&mut self, spec: GoalSpec, cx: &mut Context<Self>) {
        if self.building() || self.latched(cx) {
            return;
        }
        self.starting = true;
        self.error = None;
        cx.notify();
        let launch = self.launch(cx);
        let (ws, path) = (self.place.workstream.clone(), self.path.clone());
        self.services.call(
            move |c| async move {
                let target = GoalTarget::NewSession {
                    workstream_id: ws,
                    stage: Stage::Implement,
                    harness: Some(launch.harness),
                    model: launch.model,
                    effort: launch.effort,
                    permission_mode: launch.permission,
                    attached_docs: vec![path.clone()],
                };
                let goal = c.start_goal(StartGoalRequest { target, spec }).await?;
                let activated = activate(&c, &path).await.err();
                Ok((goal.session_id, activated))
            },
            |this, result, cx| {
                this.starting = false;
                match result {
                    Ok((session, activated)) => {
                        this.latch(cx);
                        this.error = activated.map(UiError::from);
                        this.open_session(session, cx);
                        this.reread(cx);
                        this.goals.update(cx, |q, cx| q.invalidate(cx));
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
            cx,
        );
    }

    pub(super) fn check_off(&mut self, key: String, title: String, cx: &mut Context<Self>) {
        if !self.indexed(cx) || !self.checking.insert(key.clone()) {
            return;
        }
        self.error = None;
        cx.notify();
        let path = self.path.clone();
        let done_key = key.clone();
        self.services.call(
            move |c| async move { check_off(&c, &path, &key, &title).await },
            move |this, result, cx| {
                this.checking.remove(&done_key);
                match result {
                    Ok(()) => this.reread(cx),
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
            cx,
        );
    }

    pub(super) fn open_start_tab(&self, start: StartRequest, cx: &mut App) {
        self.open_tab(GoalRequest::Start(Box::new(start)).tab(), cx);
    }

    pub(super) fn sheet_request(
        &self,
        phases: Vec<String>,
        manual: Vec<String>,
        spec: Option<GoalSpec>,
    ) -> StartRequest {
        let source = match (&spec, phases.len()) {
            (Some(spec), _) => spec.source,
            (None, 0) => GoalSource::Plan,
            (None, _) => GoalSource::PlanPhase,
        };
        StartRequest {
            text: None,
            source,
            plan: Some(self.path.clone()),
            phases,
            manual: Some(manual),
            spec,
            target: Target::NewSession {
                stage: Stage::Implement,
                attached: vec![self.path.clone()],
            },
            findings: Vec::new(),
            with_validation: false,
            from_tab: None,
        }
    }
}
