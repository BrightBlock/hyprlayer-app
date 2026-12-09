//! Form fields, input editors and submit mutations for `GoalView`.

use gpui::{
    div, AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    Styled as _, Window,
};
use hyprlayer_core::runtime::goals::{GoalPatch, GoalTarget, StartGoalRequest};
use hyprlayer_models::{GoalCheck, Harness, Stage};
use hyprlayer_ui::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use hyprlayer_ui::track;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::GoalView;
use crate::features::goals::checks::home_of;
use crate::features::goals::sheet::{CommandField, GoalForm, RunIn};
use crate::features::goals::{claude_flag, default_effort, GoalRequest, Target};
use crate::tabs::kinds::{self, Change};
use crate::tabs::tree::{TabSpec, SESSION};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Field {
    Condition,
    WorkPrompt,
    Iterations,
    Cost,
    Tokens,
    Minutes,
    PhaseDir(String),
    Command(u32, CommandField),
}

impl Field {
    fn id(&self) -> String {
        match self {
            Self::Condition => "goal-condition".into(),
            Self::WorkPrompt => "goal-work".into(),
            Self::Iterations => "goal-limit:iterations".into(),
            Self::Cost | Self::Tokens => "goal-limit:budget".into(),
            Self::Minutes => "goal-limit:time".into(),
            Self::PhaseDir(id) => format!("goal-phase-dir:{id}"),
            Self::Command(id, f) => {
                let name = match f {
                    CommandField::Label => "label",
                    CommandField::Command => "command",
                    CommandField::Dir => "dir",
                    CommandField::Timeout => "timeout",
                };
                format!("goal-{name}:{id}")
            }
        }
    }

    fn multi_line(&self) -> bool {
        matches!(
            self,
            Self::Condition | Self::WorkPrompt | Self::Command(_, CommandField::Command)
        )
    }

    fn token(&self) -> Type {
        match self {
            Self::Condition | Self::WorkPrompt => Type::Body,
            Self::Command(_, CommandField::Label) => Type::Ui,
            _ => Type::Meta,
        }
    }
}

pub(super) enum Editor {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

impl GoalView {
    pub(super) fn submit(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.blocked(cx).is_some() {
            return;
        }
        let (Some(form), Some(spec), Some(request)) = (&self.form, &self.spec, &self.request)
        else {
            return;
        };
        let unit = self.unit(cx);
        let built = form.spec(spec, unit);
        // Cleared only on failure, so no second click resends before the tab's close lands.
        self.busy = true;
        self.error = None;
        cx.notify();
        match request.clone() {
            GoalRequest::Start(start) => {
                let stage = self.stage(cx);
                let target = match (&start.target, form.run_in) {
                    (Target::Session { id }, RunIn::This) => GoalTarget::Session {
                        session_id: id.clone(),
                    },
                    (target, _) => GoalTarget::NewSession {
                        workstream_id: self.place.workstream.clone(),
                        stage,
                        harness: Some(form.harness),
                        model: match form.harness {
                            Harness::Claude => form.model.as_deref().and_then(claude_flag),
                            _ => form.model.clone(),
                        },
                        effort: default_effort(
                            self.services.app_settings(cx).as_ref(),
                            form.harness,
                        ),
                        permission_mode: form.permission,
                        attached_docs: match target {
                            Target::NewSession { attached, .. } => attached.clone(),
                            Target::Session { .. } => Vec::new(),
                        },
                    },
                };
                let planned = start.plan.clone().filter(|_| {
                    matches!(
                        &target,
                        GoalTarget::NewSession {
                            stage: Stage::Implement,
                            ..
                        }
                    )
                });
                self.services.call(
                    move |c| async move {
                        c.start_goal(StartGoalRequest {
                            target,
                            spec: built,
                        })
                        .await
                    },
                    move |this, result, cx| {
                        match result {
                            Ok(goal) => {
                                // `openGoalSession`: a planned implement run's tab carries its plan.
                                let session = goal.session_id;
                                let tab = match &planned {
                                    Some(plan) => TabSpec::keyed(SESSION, session, "Implement")
                                        .with_doc(plan, "plan"),
                                    None => TabSpec::keyed(SESSION, session, "Goal"),
                                };
                                kinds::request(&this.place, Change::Open(tab), cx);
                                this.close(cx);
                            }
                            Err(e) => {
                                this.busy = false;
                                this.error = Some(e);
                            }
                        }
                        cx.notify();
                    },
                    cx,
                );
            }
            GoalRequest::Edit(id) | GoalRequest::Extend(id) => {
                let extend = matches!(request, GoalRequest::Extend(_));
                let patch = GoalPatch {
                    condition: Some(built.condition),
                    work_prompt: Some(built.work_prompt),
                    checks: Some(built.checks),
                    limits: Some(built.limits),
                };
                self.services.call(
                    move |c| async move {
                        c.update_goal(id.clone(), patch).await?;
                        if extend {
                            c.resume_goal(id).await?;
                        }
                        Ok(())
                    },
                    |this, result, cx| {
                        match result {
                            Ok(()) => this.close(cx),
                            Err(e) => {
                                this.busy = false;
                                this.error = Some(e);
                            }
                        }
                        cx.notify();
                    },
                    cx,
                );
            }
        }
    }

    pub(super) fn edit_form(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut GoalForm)) {
        if let Some(form) = &mut self.form {
            f(form);
        }
        cx.notify();
    }

    fn apply(&mut self, field: &Field, value: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        let mut rebuild = false;
        match field {
            Field::Condition => form.condition = value,
            Field::WorkPrompt => form.work_prompt = value,
            Field::Iterations => form.iterations = value,
            Field::Cost => form.cost_usd = value,
            Field::Tokens => form.tokens = value,
            Field::Minutes => form.active_minutes = value,
            Field::PhaseDir(phase) => {
                form.set_phase_dir(phase, &value);
                // The cards' own directory fields now show a stale value; rebuild them immediately.
                let owned: Vec<u32> = form.own_rows(phase).iter().map(|r| r.id).collect();
                self.editors
                    .retain(|f, _| !matches!(f, Field::Command(id, CommandField::Dir) if owned.contains(id)));
                rebuild = true;
            }
            Field::Command(id, f) => {
                let home = form
                    .rows
                    .iter()
                    .find(|r| r.id == *id)
                    .and_then(|r| home_of(&r.check).map(str::to_string));
                form.set_command(*id, *f, &value);
                if let (CommandField::Dir, Some(home)) = (f, home) {
                    self.editors.remove(&Field::PhaseDir(home));
                    rebuild = true;
                }
            }
        }
        if rebuild {
            self.sync_editors(window, cx);
        }
        cx.notify();
    }

    fn value_of(&self, field: &Field) -> String {
        let Some(form) = &self.form else {
            return String::new();
        };
        match field {
            Field::Condition => form.condition.clone(),
            Field::WorkPrompt => form.work_prompt.clone(),
            Field::Iterations => form.iterations.clone(),
            Field::Cost => form.cost_usd.clone(),
            Field::Tokens => form.tokens.clone(),
            Field::Minutes => form.active_minutes.clone(),
            Field::PhaseDir(phase) => form.common_dir(phase).unwrap_or_default(),
            Field::Command(id, f) => {
                let Some(GoalCheck::Command {
                    command,
                    timeout_secs,
                    label,
                    cwd,
                    ..
                }) = form.rows.iter().find(|r| r.id == *id).map(|r| &r.check)
                else {
                    return String::new();
                };
                match f {
                    CommandField::Label => label.clone().unwrap_or_default(),
                    CommandField::Command => command.clone(),
                    CommandField::Dir => cwd.clone().unwrap_or_default(),
                    CommandField::Timeout => timeout_secs.to_string(),
                }
            }
        }
    }

    /// Ensures an editor exists for `field` (outside `render`), wired to write edits back into the form.
    fn ensure_editor(
        &mut self,
        field: Field,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editors.contains_key(&field) {
            return;
        }
        let value = self.value_of(&field);
        let placeholder = placeholder.to_string();
        let key = field.clone();
        let editor = if field.multi_line() {
            let state = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 8)
                    .placeholder(placeholder)
                    .default_value(value)
            });
            let sub = cx.subscribe_in(
                &state,
                window,
                move |this, state, e: &InputEvent, window, cx| {
                    if matches!(e, InputEvent::Change) {
                        let value = state.read(cx).value().to_string();
                        this.apply(&key, value, window, cx);
                    }
                },
            );
            (Editor::Area(state), sub)
        } else {
            let state = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            });
            let sub = cx.subscribe_in(
                &state,
                window,
                move |this, state, e: &InputEvent, window, cx| {
                    if matches!(e, InputEvent::Change) {
                        let value = state.read(cx).value().to_string();
                        this.apply(&key, value, window, cx);
                    }
                },
            );
            (Editor::Line(state), sub)
        };
        self.editors.insert(field, editor);
        #[cfg(test)]
        {
            self.editor_creations += 1;
        }
    }

    /// Creates input editors for all active form, phase and command fields outside `render()`.
    pub(super) fn sync_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_none() {
            return;
        }
        for field in [
            Field::Condition,
            Field::WorkPrompt,
            Field::Iterations,
            Field::Cost,
            Field::Tokens,
            Field::Minutes,
        ] {
            self.ensure_editor(field, "", window, cx);
        }
        let phase_dirs: Vec<(String, &'static str)> = self
            .phases()
            .into_iter()
            .filter_map(|phase| {
                let form = self.form.as_ref()?;
                let own = form.own_rows(&phase.id);
                let has_commands = own
                    .iter()
                    .any(|r| matches!(r.check, GoalCheck::Command { .. }));
                has_commands.then(|| {
                    let placeholder = if form.common_dir(&phase.id).is_none() {
                        "Each check sets its own"
                    } else {
                        "Worktree root"
                    };
                    (phase.id, placeholder)
                })
            })
            .collect();
        for (pid, placeholder) in phase_dirs {
            self.ensure_editor(Field::PhaseDir(pid), placeholder, window, cx);
        }
        let commands: Vec<(u32, String)> = self
            .form
            .as_ref()
            .into_iter()
            .flat_map(|f| f.rows.iter())
            .filter_map(|r| match &r.check {
                GoalCheck::Command { command, .. } => Some((r.id, command.clone())),
                _ => None,
            })
            .collect();
        for (id, command_text) in commands {
            let label_placeholder = if command_text.trim().is_empty() {
                "Named after its command"
            } else {
                command_text.trim()
            };
            self.ensure_editor(
                Field::Command(id, CommandField::Label),
                label_placeholder,
                window,
                cx,
            );
            self.ensure_editor(Field::Command(id, CommandField::Command), "", window, cx);
            self.ensure_editor(
                Field::Command(id, CommandField::Dir),
                "Worktree root",
                window,
                cx,
            );
            self.ensure_editor(Field::Command(id, CommandField::Timeout), "", window, cx);
        }
    }

    /// Renders a pre-created field editor (pure read, zero entity creation during `render`).
    pub(super) fn field(&self, field: Field) -> AnyElement {
        let Some((editor, _)) = self.editors.get(&field) else {
            return div().into_any_element();
        };
        let token = field.token();
        let el = match editor {
            Editor::Line(state) => Input::new(state).typed(token).into_any_element(),
            Editor::Area(state) => Textarea::new(state).typed(token).into_any_element(),
        };
        track::tracked(field.id(), div().relative().w_full().child(el)).into_any_element()
    }

    pub(super) fn focus(&self, field: &Field, window: &mut Window, cx: &mut App) {
        match self.editors.get(field).map(|(e, _)| e) {
            Some(Editor::Line(s)) => s.update(cx, |s, cx| s.focus(window, cx)),
            Some(Editor::Area(s)) => s.update(cx, |s, cx| s.focus(window, cx)),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{px, size, TestAppContext};
    use hyprlayer_client::client::RpcClient;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::runtime::projects::{BootstrapResult, ConfigSummary};
    use hyprlayer_core::settings::AppSettings;
    use hyprlayer_models::{GoalLimits, GoalSource, GoalSpec};
    use hyprlayer_ui::theme;

    use super::*;
    use crate::connection::Connection;
    use crate::features::goals::StartRequest;
    use crate::io::Io;
    use crate::query::{fetch, Query};
    use crate::services::Services;
    use crate::settings_store::Settings;
    use crate::tabs::kinds::TabPlace;

    #[gpui::test]
    fn goal_editors_are_created_on_settle_not_render(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("hl-goal-editors-test-{}", std::process::id()));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);

        let services = cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let bootstrap = cx.new(|cx| {
                let mut q = Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                );
                q.seed(
                    BootstrapResult {
                        config: ConfigSummary::Ready {
                            path: "/tmp/config.json".into(),
                            user: "tester".into(),
                            backend_kind: "git".into(),
                            configured: true,
                        },
                        projects: Vec::new(),
                        binaries: Vec::new(),
                        settings: AppSettings::default(),
                        default_repos_root: "/tmp".into(),
                    },
                    cx,
                );
                q
            });
            let workstreams = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_all_workstreams().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let sessions = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_active_sessions().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let ptys = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_pty_agents(None).await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let settings = cx.new(|cx| {
                let mut s = Settings::new(bootstrap.clone(), connection.clone(), io.clone(), cx);
                s.seed(AppSettings::default(), cx);
                s
            });
            Services::new(
                connection,
                io,
                bootstrap,
                workstreams,
                sessions,
                ptys,
                settings,
            )
        });

        let spec = GoalSpec {
            source: GoalSource::Plan,
            source_ref: None,
            source_phase: None,
            condition: "Tests pass".into(),
            work_prompt: "Fix it".into(),
            checks: vec![GoalCheck::Command {
                command: "cargo test".into(),
                label: Some("Tests".into()),
                cwd: None,
                phases: Vec::new(),
                timeout_secs: 120,
            }],
            limits: GoalLimits {
                max_iterations: 5,
                max_cost_usd: Some(3.0),
                max_tokens: None,
                max_active_secs: 600,
            },
        };
        let req = GoalRequest::Start(Box::new(StartRequest {
            text: None,
            source: GoalSource::Plan,
            plan: None,
            phases: Vec::new(),
            manual: None,
            spec: Some(spec),
            target: Target::NewSession {
                stage: Stage::Implement,
                attached: Vec::new(),
            },
            findings: Vec::new(),
            with_validation: false,
        }));
        let place = TabPlace {
            workstream: "ws-1".into(),
            project: "/tmp/proj".into(),
            tab: 1,
            spec: req.tab(),
        };
        let (view, vcx) =
            cx.add_window_view(|window, cx| GoalView::new(services.clone(), place, window, cx));

        let initial_creations = view.read_with(vcx, |v, _| v.editor_creations);
        assert!(
            initial_creations >= 10,
            "expected all 6 goal fields + 4 command fields pre-created in settle(), got {initial_creations}"
        );

        let viewport = size(px(900.), px(700.));
        vcx.simulate_resize(viewport);
        for _ in 0..5 {
            vcx.refresh().unwrap();
        }
        assert_eq!(
            view.read_with(vcx, |v, _| v.editor_creations),
            initial_creations,
            "rendering GoalView must not create any editors"
        );
    }

    #[gpui::test]
    fn editing_phase_dir_and_command_dir_rebuilds_linked_editors(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("hl-goal-dir-edit-{}", std::process::id()));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        let services = cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let bootstrap = cx.new(|cx| {
                let mut q = Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                );
                q.seed(
                    BootstrapResult {
                        config: ConfigSummary::Ready {
                            path: "/tmp/config.json".into(),
                            user: "tester".into(),
                            backend_kind: "git".into(),
                            configured: true,
                        },
                        projects: Vec::new(),
                        binaries: Vec::new(),
                        settings: AppSettings::default(),
                        default_repos_root: "/tmp".into(),
                    },
                    cx,
                );
                q
            });
            let workstreams = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_all_workstreams().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let sessions = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_active_sessions().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let ptys = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_pty_agents(None).await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let settings = cx.new(|cx| {
                let mut s = Settings::new(bootstrap.clone(), connection.clone(), io.clone(), cx);
                s.seed(AppSettings::default(), cx);
                s
            });
            Services::new(
                connection,
                io,
                bootstrap,
                workstreams,
                sessions,
                ptys,
                settings,
            )
        });

        let spec = GoalSpec {
            source: GoalSource::Plan,
            source_ref: Some("thoughts/plan.md".into()),
            source_phase: None,
            condition: "Phase 1 passes".into(),
            work_prompt: "Build it".into(),
            checks: vec![GoalCheck::Command {
                command: "cargo test".into(),
                label: Some("Tests".into()),
                cwd: None,
                phases: vec!["phase-1".into()],
                timeout_secs: 120,
            }],
            limits: GoalLimits {
                max_iterations: 5,
                max_cost_usd: Some(3.0),
                max_tokens: None,
                max_active_secs: 600,
            },
        };
        let req = GoalRequest::Start(Box::new(StartRequest {
            text: None,
            source: GoalSource::Plan,
            plan: Some("thoughts/plan.md".into()),
            phases: vec!["phase-1".into()],
            manual: None,
            spec: Some(spec),
            target: Target::NewSession {
                stage: Stage::Implement,
                attached: Vec::new(),
            },
            findings: Vec::new(),
            with_validation: false,
        }));
        let place = TabPlace {
            workstream: "ws-1".into(),
            project: "/tmp/proj".into(),
            tab: 1,
            spec: req.tab(),
        };
        let (view, vcx) =
            cx.add_window_view(|window, cx| GoalView::new(services.clone(), place, window, cx));

        let cmd_id = view
            .read_with(vcx, |v, _| v.form.as_ref().map(|f| f.rows[0].id))
            .expect("command row id");
        let phase_field = Field::PhaseDir("phase-1".into());
        let cmd_dir_field = Field::Command(cmd_id, CommandField::Dir);

        // Real entry point: type into PhaseDir's InputState -> triggers InputEvent::Change -> apply().
        let phase_input = view.read_with(vcx, |v, _| match v.editors.get(&phase_field) {
            Some((Editor::Line(s), _)) => s.clone(),
            _ => panic!("expected PhaseDir line editor"),
        });
        vcx.update(|window, cx| {
            phase_input.update(cx, |s, cx| s.insert("crates/app", window, cx));
        });
        vcx.run_until_parked();

        let cmd_dir_val = view.read_with(vcx, |v, cx| match v.editors.get(&cmd_dir_field) {
            Some((Editor::Line(s), _)) => Some(s.read(cx).value().to_string()),
            _ => None,
        });
        assert_eq!(
            cmd_dir_val.as_deref(),
            Some("crates/app"),
            "B3: editing PhaseDir must immediately rebuild the command Dir editor with the new value"
        );

        // Reverse direction: type into Command Dir's InputState -> PhaseDir editor must remain and update.
        let cmd_dir_input = view.read_with(vcx, |v, _| match v.editors.get(&cmd_dir_field) {
            Some((Editor::Line(s), _)) => s.clone(),
            _ => panic!("expected Command Dir line editor"),
        });
        vcx.update(|window, cx| {
            cmd_dir_input.update(cx, |s, cx| s.insert("prefix/", window, cx));
        });
        vcx.run_until_parked();

        let phase_dir_val = view.read_with(vcx, |v, cx| match v.editors.get(&phase_field) {
            Some((Editor::Line(s), _)) => Some(s.read(cx).value().to_string()),
            _ => None,
        });
        assert_eq!(
            phase_dir_val.as_deref(),
            Some("prefix/crates/app"),
            "B3: editing Command Dir must immediately rebuild the PhaseDir editor with the new value"
        );
    }
}
