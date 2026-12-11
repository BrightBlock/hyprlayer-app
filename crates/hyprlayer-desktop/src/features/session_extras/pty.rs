//! `PtySessionControls.tsx`: a terminal agent's controls as the status bar cluster's `Controls`,
//! and what its picks and Restart do; claude's session-only changes ride on a relaunch.

use std::sync::Arc;

use gpui::{App, Context, Entity, Focusable as _, WeakEntity, Window};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::codex::CodexModel;
use hyprlayer_models::{
    Harness, PermissionMode, PtyAgent, PtyAgentState, PtyControlOutcome, PtyLaunchSession,
};
use hyprlayer_ui::brand::Brand;
use serde_json::{json, Value};

use super::extras;
use super::sessions;
use crate::catalog::{
    codex_effort_label, codex_efforts, efforts_for, model_display_name, visible_models,
    ModelOption, EFFORTS, ULTRACODE,
};
use crate::features::goals::PERMISSIONS;
use crate::features::terminal::{AgentLaunch, TerminalView};
use crate::navigation::{Navigation, Toast, Tone};
use crate::status_controls::{
    Choice, ContextUse, Controls, Group, Item, Permission, Pick, NO_MODELS,
};

const BYPASS: &str = "bypassPermissions";
/// What the relaunch toggle can reach: the engine's bypass flag, on or off.
const TOGGLE: [&str; 2] = ["default", BYPASS];

/// What a relaunch carries over, since claude's session-only changes die with its process.
#[derive(Clone, Debug, Default)]
struct Keep {
    model: Option<String>,
    permission_mode: Option<String>,
    effort: Option<String>,
}

/// `engineBypassArgs(..).length > 0`.
fn has_bypass(engine: &str) -> bool {
    matches!(engine, "claude-code" | "gemini" | "codex" | "antigravity")
}

/// `engineChecksSessionOnDisk`.
fn checks_disk(engine: &str) -> bool {
    matches!(engine, "claude-code" | "codex" | "antigravity")
}

/// `PTY_HARNESS`.
fn harness(engine: &str) -> Option<Harness> {
    match engine {
        "claude-code" => Some(Harness::Claude),
        "codex" => Some(Harness::Codex),
        _ => None,
    }
}

/// The focused tab's agent: its view when this tab launched it, and the server's row.
#[derive(Clone)]
pub struct Focused {
    view: Option<Entity<TerminalView>>,
    /// The tab's terminal, whoever launched it.
    shown: Option<Entity<TerminalView>>,
    launch: Option<AgentLaunch>,
    agent: Option<PtyAgent>,
    engine: String,
    terminal: Option<String>,
}

impl Focused {
    fn adopted(&self) -> bool {
        self.view.is_none() || self.launch.is_none()
    }

    /// The harness whose catalog its controls read, once it reports a model (`useClaudeProbe(reports)`).
    pub fn reporting(&self) -> Option<Harness> {
        let model = self.status().and_then(|s| s.model.as_ref());
        harness(&self.engine).filter(|_| model.is_some())
    }

    /// The menus' owner: a switch to another agent closes an open one.
    pub fn key(&self) -> String {
        format!("pty:{}", self.terminal.as_deref().unwrap_or(&self.engine))
    }

    /// Back to the terminal after a pick, as the closed menu leaves it.
    pub fn refocus(&self, window: &mut Window, cx: &mut App) {
        if let Some(view) = &self.view {
            view.focus_handle(cx).focus(window, cx);
        }
    }

    /// `keepSettings`: whatever model and effort a hooked agent reported.
    fn keep(&self) -> Keep {
        Keep {
            model: self.status().and_then(|s| s.model.clone()),
            effort: self.status().and_then(|s| s.effort.clone()),
            permission_mode: None,
        }
    }

    fn status(&self) -> Option<&hyprlayer_models::PtyAgentStatus> {
        self.agent.as_ref().filter(|a| a.hooked).map(|a| &a.status)
    }
}

pub fn focused(nav: &Navigation, cx: &App) -> Option<Focused> {
    let (ws, tabs) = nav.current_tabs()?;
    let tab = tabs.active_tab()?;
    if tab.spec.kind != crate::features::terminal::TERMINAL {
        return None;
    }
    let view = nav
        .built_view(ws, tab.id)
        .and_then(|v| v.downcast::<TerminalView>().ok());
    let launch = view.as_ref().and_then(|v| v.read(cx).agent());
    let attached = tab
        .spec
        .key
        .as_deref()
        .and_then(|k| k.strip_prefix("attach@"))
        .map(str::to_string);
    let terminal = launch
        .as_ref()
        .and_then(|l| l.terminal.clone())
        .or(attached);
    let agent = terminal
        .as_deref()
        .and_then(|t| sessions::pty_agent(ws, t, cx));
    let launch = resuming(launch, agent.as_ref());
    let engine = launch
        .as_ref()
        .map(|l| l.engine.clone())
        .or_else(|| agent.as_ref().map(|a| a.engine_id.clone()))?;
    Some(Focused {
        view: launch.is_some().then(|| view.clone()).flatten(),
        shown: view,
        launch,
        agent,
        engine,
        terminal,
    })
}

/// The view keeps the session its launch reported, but `/clear` and codex's `/new` move the agent
/// to another one, which only the server's row follows.
fn resuming(launch: Option<AgentLaunch>, agent: Option<&PtyAgent>) -> Option<AgentLaunch> {
    launch.map(|l| AgentLaunch {
        session: agent
            .and_then(|a| a.provider_session_id.clone())
            .or(l.session),
        ..l
    })
}

/// `PtySessionControls`' snapshot of the permission pill.
struct Snapshot {
    permission: Option<String>,
    toggles: bool,
    /// `controls.interactive`: the bar can drive it and it isn't asking anything.
    drivable: bool,
    toggle: String,
    controllable: bool,
    claude: bool,
}

fn snapshot(f: &Focused) -> Snapshot {
    let status = f.status();
    let reported = status.and_then(|s| s.permission_mode.clone());
    let controllable = status.is_some_and(|s| s.controllable) && f.terminal.is_some();
    let driven = controllable
        && reported
            .as_deref()
            .is_some_and(|r| PermissionMode::try_parse(r).is_some());
    let toggles = !driven && (status.is_none() || reported.is_some()) && has_bypass(&f.engine);
    let bypass = f.launch.as_ref().is_some_and(|l| l.bypass);
    let toggle = match reported.as_deref() {
        Some(r @ ("default" | BYPASS)) => r.to_string(),
        _ if bypass => BYPASS.to_string(),
        _ => "default".to_string(),
    };
    // A blocked agent is asking its user something, which a keystroke from the bar would answer.
    let drivable = controllable
        && f.agent.as_ref().is_some_and(|a| {
            !matches!(
                a.state,
                PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion
            )
        });
    Snapshot {
        permission: match (driven, toggles) {
            (true, _) => reported,
            (false, true) => Some(toggle.clone()),
            _ => None,
        },
        toggles,
        drivable,
        toggle,
        controllable,
        claude: harness(&f.engine) == Some(Harness::Claude),
    }
}

/// The catalogs a terminal agent's menus list, as the chat cluster reads them.
#[derive(Clone, Copy)]
pub struct Catalogs<'a> {
    pub claude: &'a [ModelOption],
    pub visible: Option<&'a [String]>,
    pub codex: &'a [CodexModel],
    pub selected_codex: &'a [String],
}

impl Catalogs<'_> {
    /// `resolveCodexModelIds`.
    fn codex_ids(&self) -> Vec<String> {
        match self.selected_codex.is_empty() {
            true => self.codex.iter().map(|m| m.id.clone()).collect(),
            false => self.selected_codex.to_vec(),
        }
    }
}

fn tier_item(t: crate::catalog::Tier) -> Item {
    Item {
        key: t.key,
        label: t.label,
        hint: None,
        brand: None,
        disabled: None,
        accent: false,
        danger: false,
    }
}

/// `PtySessionControls`' model and effort: the reported ones, over the harness's catalog.
fn models(
    model: &str,
    effort: Option<&str>,
    harness: Harness,
    cat: Catalogs,
) -> (Choice, Group, Option<(Choice, Vec<Item>)>) {
    let row = |key: String, label: String, hint: Option<String>, brand: Brand| Item {
        hint,
        brand: Some(brand),
        ..tier_item(crate::catalog::Tier { key, label })
    };
    let (choice, group, items, label) = match harness {
        Harness::Codex => {
            let items = cat
                .codex_ids()
                .into_iter()
                .map(|id| row(format!("codex:{id}"), id, None, Brand::OpenAi))
                .collect();
            let supported = (cat.codex.iter())
                .find(|m| m.id == model)
                .map_or(&[][..], |m| m.supported_efforts.as_slice());
            (
                Choice {
                    label: model.to_string(),
                    active: format!("codex:{model}"),
                },
                Group {
                    key: "codex",
                    label: "Codex",
                    brand: Brand::OpenAi,
                    items,
                    more: Vec::new(),
                    empty: NO_MODELS,
                },
                codex_efforts(supported)
                    .into_iter()
                    .map(tier_item)
                    .collect(),
                effort.map(|e| codex_effort_label(e).to_string()),
            )
        }
        _ => {
            let current = cat
                .claude
                .iter()
                .find(|m| m.resolved_model.as_deref() == Some(model));
            let items = visible_models(cat.visible, cat.claude)
                .into_iter()
                .map(|m| row(format!("claude:{}", m.key), m.label, m.hint, Brand::Claude))
                .collect();
            let tiers = match current {
                Some(m) => efforts_for(m),
                None => EFFORTS
                    .iter()
                    .map(|(k, l)| crate::catalog::Tier {
                        key: k.to_string(),
                        label: l.to_string(),
                    })
                    .collect(),
            };
            (
                Choice {
                    label: model_display_name(model).unwrap_or_else(|| model.to_string()),
                    active: format!("claude:{}", current.map_or(model, |m| m.key.as_str())),
                },
                Group {
                    key: "claude",
                    label: "Claude Code",
                    brand: Brand::Claude,
                    items,
                    more: Vec::new(),
                    empty: NO_MODELS,
                },
                // Ultracode is a Tab toggle in claude's /effort, which the driver never presses.
                tiers
                    .into_iter()
                    .filter(|t| t.key != ULTRACODE)
                    .map(tier_item)
                    .collect(),
                effort.and_then(|e| {
                    EFFORTS
                        .iter()
                        .find(|(k, _)| *k == e)
                        .map(|(_, l)| l.to_string())
                }),
            )
        }
    };
    // An unknown key shows as the CLI wrote it, never as a fallback tier.
    let effort = effort.map(|e| {
        (
            Choice {
                label: label.unwrap_or_else(|| e.to_string()),
                active: e.to_string(),
            },
            items,
        )
    });
    (choice, group, effort)
}

/// The snapshot `PtySessionControls` publishes to the cluster.
pub fn controls(f: &Focused, cat: Catalogs) -> Controls {
    let s = snapshot(f);
    let status = f.status();
    let reported = f.reporting().zip(status.and_then(|s| s.model.as_deref()));
    let (model, groups, effort) = match reported {
        Some((h, model)) => {
            let effort = status.and_then(|s| s.effort.as_deref());
            let (choice, group, effort) = models(model, effort, h, cat);
            (Some(choice), vec![group], effort)
        }
        None => (None, Vec::new(), None),
    };
    let planning = status.is_some_and(|s| s.planning);
    Controls {
        harness: harness(&f.engine),
        interactive: s.drivable,
        context: status.and_then(|s| s.context.as_ref()).and_then(|c| {
            (c.window > 0).then_some(ContextUse {
                tokens: c.tokens,
                window: c.window,
                reported: c.percent,
            })
        }),
        permission: match planning {
            true => Some(Permission {
                mode: PermissionMode::Plan,
                planning: true,
            }),
            false => (s.permission.as_deref())
                .and_then(PermissionMode::try_parse)
                .map(|mode| Permission {
                    mode,
                    planning: false,
                }),
        },
        choices: s.toggles.then(|| {
            TOGGLE
                .iter()
                .filter_map(|k| PermissionMode::try_parse(k))
                .collect()
        }),
        model,
        groups,
        effort,
        restart: true,
    }
}

/// A cluster pick on the focused agent; `catalog` is what its model menu listed.
pub fn pick(f: &Focused, pick: Pick, catalog: &[ModelOption], cx: &mut App) {
    let Some(pty) = extras(cx).map(|e| e.pty.clone()) else {
        return;
    };
    let (f, catalog) = (f.clone(), catalog.to_vec());
    // Picked inside the shell's update; the controls read its route and post its toasts.
    cx.defer(move |cx| pty.update(cx, |c, cx| pick_on(c, &f, pick, &catalog, cx)));
}

fn pick_on(
    c: &mut PtyControls,
    f: &Focused,
    pick: Pick,
    catalog: &[ModelOption],
    cx: &mut Context<PtyControls>,
) {
    match pick {
        Pick::Permission(mode) => c.pick_permission(f, mode.as_str(), cx),
        Pick::Effort(key) => c.pick_effort(f, key, cx),
        Pick::Model(namespaced) => {
            let key = namespaced
                .split_once(':')
                .map_or(namespaced.as_str(), |(_, k)| k);
            // claude's picker matches the model's name, so send the id it resolves to.
            let option = catalog
                .iter()
                .find(|m| m.key == key)
                .filter(|_| snapshot(f).claude);
            let picked = option
                .and_then(|m| m.resolved_model.clone().or_else(|| m.flag.clone()))
                .unwrap_or_else(|| key.to_string());
            // Read before the switch: claude moves effort to the new model's own when it switches.
            let effort = f.status().and_then(|s| s.effort.clone()).filter(|e| {
                option
                    .and_then(|m| m.efforts.as_ref())
                    .is_none_or(|efforts| efforts.contains(e))
            });
            c.pick_model(f, picked, effort, cx)
        }
    }
}

pub fn restart(f: &Focused, cx: &mut App) {
    if let Some(pty) = extras(cx).map(|e| e.pty.clone()) {
        let f = f.clone();
        cx.defer(move |cx| pty.update(cx, |c, cx| c.restart(&f, cx)));
    }
}

pub struct PtyControls {
    nav: WeakEntity<Navigation>,
}

impl PtyControls {
    pub fn new(nav: WeakEntity<Navigation>) -> Self {
        Self { nav }
    }

    fn toast(&self, message: &str, cx: &mut Context<Self>) {
        if let Some(nav) = self.nav.upgrade() {
            nav.update(cx, |n, cx| {
                n.show_toast(Toast::new(message.to_string(), Tone::Bad), cx)
            });
        }
    }

    /// `relaunch`: resumes the conversation when its session is still on disk.
    fn relaunch(&mut self, f: &Focused, bypass: bool, keep: Keep, cx: &mut Context<Self>) {
        let (Some(view), Some(launch)) = (f.view.clone(), f.launch.clone()) else {
            return;
        };
        let Some(client) = extras(cx).and_then(|e| e.connection.read(cx).client()) else {
            return;
        };
        let Some(ws) = self
            .nav
            .upgrade()
            .and_then(|n| n.read(cx).route.item().map(str::to_string))
        else {
            return;
        };
        let io = extras(cx).map(|e| e.io.clone());
        let Some(io) = io else { return };
        let (engine, session) = (launch.engine.clone(), launch.session.clone());
        // `resolveResume`: with no answer from disk, resume when the agent had started.
        let started = f
            .agent
            .as_ref()
            .is_some_and(|a| a.state != PtyAgentState::Starting);
        // A codex with no id starts on a fresh mint; `resume --last` could pick up another tab's session.
        let mints = session.is_none() && hyprlayer_core::terminal::engines::mints_via_exec(&engine);
        let resume = io.spawn(async move {
            match session.filter(|_| checks_disk(&engine)) {
                _ if mints => false,
                Some(sid) => client
                    .agent_session_exists(ws, engine, sid)
                    .await
                    .unwrap_or(started),
                None => started,
            }
        });
        cx.spawn(async move |_, cx| {
            let resume = resume.await.unwrap_or(started);
            view.update(cx, |v, cx| {
                v.relaunch(
                    PtyLaunchSession {
                        session_id: launch.session,
                        resume,
                        bypass,
                        model: keep.model,
                        permission_mode: keep.permission_mode,
                        effort: keep.effort,
                        first_prompt: None,
                    },
                    cx,
                )
            });
        })
        .detach();
    }

    /// `setPermissionMode`: claude's shift+tab ring holds Bypass only when it launched with the flag.
    fn pick_permission(&mut self, f: &Focused, key: &str, cx: &mut Context<Self>) {
        let s = snapshot(f);
        let bypass = f.launch.as_ref().is_some_and(|l| l.bypass);
        if let (Some(terminal), true, false) = (
            f.terminal.clone(),
            s.controllable,
            s.claude && key == BYPASS && !bypass,
        ) {
            let mode = key.to_string();
            self.call(
                move |c| async move { c.pty_agent_set_permission_mode(terminal, mode).await },
                "Permission mode",
                cx,
            );
            return;
        }
        if !TOGGLE.contains(&key) || key == s.toggle {
            return;
        }
        // A relaunch kills the terminal, which an adopted agent shares with its parent and every desktop.
        if f.adopted() {
            self.toast(
                "Permission mode not changed. Restart the agent to change its permission mode.",
                cx,
            );
            return;
        }
        let keep = f.keep();
        self.relaunch(f, key == BYPASS, keep, cx);
    }

    /// `pickModel`: an unconfirmed switch relaunches with `--resume` and `--model`.
    fn pick_model(
        &mut self,
        f: &Focused,
        model: String,
        effort: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(terminal) = f.terminal.clone() else {
            return;
        };
        let keep = Keep {
            model: Some(model.clone()),
            permission_mode: f.status().and_then(|s| s.permission_mode.clone()),
            effort,
        };
        let (view, launch, adopted) = (f.view.clone(), f.launch.clone(), f.adopted());
        let bypass = launch.as_ref().is_some_and(|l| l.bypass);
        let Some(client) = extras(cx).and_then(|e| e.connection.read(cx).client()) else {
            return;
        };
        let Some(io) = extras(cx).map(|e| e.io.clone()) else {
            return;
        };
        let outcome = io.spawn(async move { client.pty_agent_set_model(terminal, model).await });
        cx.spawn(async move |this, cx| {
            let outcome = outcome.await;
            let _ = this.update(cx, |this, cx| match outcome {
                Ok(Ok(PtyControlOutcome::Relaunch)) if adopted => this.toast(
                    "Model not changed. Restart the agent to change its model.",
                    cx,
                ),
                Ok(Ok(PtyControlOutcome::Relaunch)) => {
                    if let (Some(view), Some(launch)) = (view, launch) {
                        view.update(cx, |v, cx| {
                            v.relaunch(
                                PtyLaunchSession {
                                    session_id: launch.session,
                                    resume: true,
                                    bypass,
                                    model: keep.model,
                                    permission_mode: keep.permission_mode,
                                    effort: keep.effort,
                                    first_prompt: None,
                                },
                                cx,
                            )
                        });
                    }
                }
                Ok(Ok(PtyControlOutcome::Applied)) => {}
                Ok(Err(e)) => this.toast(&not_changed("Model", Some(&e.message)), cx),
                Err(_) => this.toast(&not_changed("Model", None), cx),
            });
        })
        .detach();
    }

    fn pick_effort(&mut self, f: &Focused, effort: String, cx: &mut Context<Self>) {
        if let Some(terminal) = f.terminal.clone() {
            self.call(
                move |c| async move { c.pty_agent_set_effort(terminal, effort).await },
                "Effort",
                cx,
            );
        }
    }

    fn restart(&mut self, f: &Focused, cx: &mut Context<Self>) {
        // A tab left on an ended process while the server runs the agent again only follows it.
        let live = (f.agent.as_ref()).is_some_and(|a| a.state != PtyAgentState::Exited);
        if live && (f.shown.as_ref()).is_some_and(|v| v.update(cx, |v, cx| v.come_back(cx))) {
            return;
        }
        if f.adopted() {
            self.restart_in_place(f, cx);
            return;
        }
        let keep = Keep {
            permission_mode: f.status().and_then(|s| s.permission_mode.clone()),
            ..f.keep()
        };
        let bypass = f.launch.as_ref().is_some_and(|l| l.bypass);
        self.relaunch(f, bypass, keep, cx);
    }

    /// A relaunch here would take the agent from its spawner, so the server restarts it in place.
    fn restart_in_place(&mut self, f: &Focused, cx: &mut Context<Self>) {
        let Some(terminal) = f.terminal.clone() else {
            return;
        };
        let (Some(client), Some(io)) = (
            extras(cx).and_then(|e| e.connection.read(cx).client()),
            extras(cx).map(|e| e.io.clone()),
        ) else {
            return;
        };
        if !client.server_features().pty_restart {
            self.toast(
                "This server can't restart an agent another session launched",
                cx,
            );
            return;
        }
        let shown = f
            .shown
            .as_ref()
            .map(|view| (view.downgrade(), view.read(cx).stream_generation()));
        let done = io.spawn(async move {
            // server-compat: gated on pty_restart
            client.restart_pty_agent(terminal).await
        });
        cx.spawn(async move |this, cx| match done.await {
            Ok(Ok(())) => {
                if let Some((view, generation)) = shown {
                    let _ = view.update(cx, |v, cx| v.follow_restart(generation, cx));
                }
            }
            Ok(Err(e)) => {
                let _ = this.update(cx, |this, cx| {
                    this.toast(&format!("Agent not restarted: {}", e.message), cx)
                });
            }
            Err(_) => {}
        })
        .detach();
    }

    fn call<Fut>(
        &self,
        run: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        what: &'static str,
        cx: &mut Context<Self>,
    ) where
        Fut: std::future::Future<Output = Result<(), hyprlayer_proto::WireError>> + Send + 'static,
    {
        let (Some(client), Some(io)) = (
            extras(cx).and_then(|e| e.connection.read(cx).client()),
            extras(cx).map(|e| e.io.clone()),
        ) else {
            return;
        };
        let done = io.spawn(async move { run(client).await });
        cx.spawn(async move |this, cx| {
            let reason = match done.await {
                Ok(Ok(())) => return,
                Ok(Err(e)) => Some(e.message),
                Err(_) => None,
            };
            let _ = this.update(cx, |this, cx| {
                this.toast(&not_changed(what, reason.as_deref()), cx)
            });
        })
        .detach();
    }
}

/// The toast for a change the server refused, with its reason when it gave one.
fn not_changed(what: &str, reason: Option<&str>) -> String {
    match reason {
        Some(reason) => format!("{what} not changed: {reason}"),
        None => format!("{what} not changed"),
    }
}

pub fn dump(nav: &Navigation, cx: &App) -> Value {
    let Some(f) = focused(nav, cx) else {
        return Value::Null;
    };
    let s = snapshot(&f);
    let status = f.status();
    let reports = f.reporting().is_some();
    let efforts = (nav.pty_controls(&f, cx).effort)
        .map(|(_, items)| items.into_iter().map(|i| i.key).collect::<Vec<_>>());
    json!({
        "engine": f.engine,
        "terminal": f.terminal,
        "permission": s.permission,
        "choices": match s.toggles {
            true => TOGGLE.to_vec(),
            false => PERMISSIONS.iter().map(|m| m.as_str()).collect(),
        },
        "bypass": f.launch.as_ref().map(|l| l.bypass),
        "model": status.and_then(|s| s.model.clone()).filter(|_| reports),
        "effort": status.and_then(|s| s.effort.clone()).filter(|_| reports),
        "efforts": efforts,
        "adopted": f.adopted(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn launch(session: &str) -> AgentLaunch {
        AgentLaunch {
            engine: "claude".into(),
            terminal: Some("t".into()),
            session: Some(session.into()),
            bypass: false,
        }
    }

    fn row(session: Option<&str>) -> PtyAgent {
        serde_json::from_value(json!({
            "terminalId": "t",
            "workstreamId": "w",
            "engineId": "claude",
            "state": "exited",
            "providerSessionId": session,
        }))
        .expect("a listed agent")
    }

    fn session(launch: Option<AgentLaunch>) -> Option<String> {
        launch.and_then(|l| l.session)
    }

    /// The server's reason reaches the toast: a bare "Model not changed" read as no error at all.
    #[test]
    fn a_refused_change_toasts_the_servers_reason() {
        assert_eq!(
            not_changed("Model", Some("Opus 4.1 isn't in claude's /model list")),
            "Model not changed: Opus 4.1 isn't in claude's /model list"
        );
        assert_eq!(not_changed("Effort", None), "Effort not changed");
    }

    #[test]
    fn restart_resumes_the_conversation_the_agent_moved_to() {
        let moved = resuming(Some(launch("opened")), Some(&row(Some("after-clear"))));
        assert_eq!(session(moved).as_deref(), Some("after-clear"));
    }

    #[test]
    fn restart_keeps_the_launch_conversation_until_the_server_reports_one() {
        let unreported = resuming(Some(launch("opened")), Some(&row(None)));
        assert_eq!(session(unreported).as_deref(), Some("opened"));
        let unlisted = resuming(Some(launch("opened")), None);
        assert_eq!(session(unlisted).as_deref(), Some("opened"));
    }
}
