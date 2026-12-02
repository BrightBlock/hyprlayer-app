//! `PtySessionControls.tsx` with the status bar cluster it publishes to: a terminal agent's
//! permission pill (the engine's bypass flag, applied by a relaunch), model, effort and restart.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, Anchor, AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, WeakEntity,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_models::{PtyAgent, PtyAgentState, PtyControlOutcome, PtyLaunchSession};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::popover::{self, popover};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::extras;
use super::sessions;
use super::widgets::Trigger;
use crate::events::Topic;
use crate::features::terminal::{AgentLaunch, TerminalView};
use crate::navigation::{Navigation, Toast, Tone};
use crate::query::{fetch, Query};
use hyprlayer_core::claude::probe::ClaudeProbe;
use hyprlayer_core::codex::probe::CodexProbe;

const BYPASS: &str = "bypassPermissions";
/// What the relaunch toggle can reach: the engine's bypass flag, on or off.
const TOGGLE: [&str; 2] = ["default", BYPASS];

/// `PERMISSION_MODES`: key, label, short, danger.
const MODES: [(&str, &str, &str, bool); 6] = [
    ("default", "Ask each time", "Ask", false),
    ("acceptEdits", "Accept edits", "Edits", false),
    ("plan", "Plan only", "Plan", false),
    ("auto", "Auto", "Auto", false),
    ("dontAsk", "Don't ask", "No ask", false),
    (BYPASS, "Bypass permissions", "Bypass", true),
];

/// `EFFORTS`, less Ultracode: a Tab toggle in claude's /effort, which the driver never presses.
const EFFORTS: [(&str, &str); 5] = [
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra high"),
    ("max", "Max"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Menu {
    Permission,
    Model,
    Effort,
}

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
fn harness(engine: &str) -> Option<&'static str> {
    match engine {
        "claude-code" => Some("claude"),
        "codex" => Some("codex"),
        _ => None,
    }
}

fn mode(key: &str) -> (&'static str, &'static str, &'static str, bool) {
    MODES
        .iter()
        .copied()
        .find(|m| m.0 == key)
        .unwrap_or(MODES[0])
}

/// The focused tab's agent: its view when this tab launched it, and the server's row.
struct Focused {
    view: Option<Entity<TerminalView>>,
    launch: Option<AgentLaunch>,
    agent: Option<PtyAgent>,
    engine: String,
    terminal: Option<String>,
}

impl Focused {
    fn adopted(&self) -> bool {
        self.view.is_none() || self.launch.is_none()
    }
}

fn focused(nav: &Navigation, cx: &App) -> Option<Focused> {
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
    let engine = launch
        .as_ref()
        .map(|l| l.engine.clone())
        .or_else(|| agent.as_ref().map(|a| a.engine_id.clone()))?;
    Some(Focused {
        view: launch.is_some().then_some(view).flatten(),
        launch,
        agent,
        engine,
        terminal,
    })
}

/// `PtySessionControls`' snapshot.
struct Snapshot {
    permission: Option<String>,
    choices: Vec<&'static str>,
    interactive: bool,
    /// `controls.interactive`: the bar can drive it and it isn't asking anything.
    drivable: bool,
    planning: bool,
    toggle: String,
    model: Option<String>,
    effort: Option<String>,
    controllable: bool,
    claude: bool,
}

fn snapshot(f: &Focused) -> Snapshot {
    let hooked = f.agent.as_ref().filter(|a| a.hooked);
    let status = hooked.map(|a| &a.status);
    let reported = status.and_then(|s| s.permission_mode.clone());
    let controllable = status.is_some_and(|s| s.controllable) && f.terminal.is_some();
    let driven = controllable
        && reported
            .as_deref()
            .is_some_and(|r| MODES.iter().any(|m| m.0 == r));
    let toggles = !driven && (status.is_none() || reported.is_some()) && has_bypass(&f.engine);
    let bypass = f.launch.as_ref().is_some_and(|l| l.bypass);
    let toggle = match reported.as_deref() {
        Some(r @ ("default" | BYPASS)) => r.to_string(),
        _ if bypass => BYPASS.to_string(),
        _ => "default".to_string(),
    };
    let reports = harness(&f.engine).is_some() && status.is_some_and(|s| s.model.is_some());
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
        choices: if toggles {
            TOGGLE.to_vec()
        } else {
            MODES.iter().map(|m| m.0).collect()
        },
        interactive: toggles || drivable,
        drivable,
        planning: status.is_some_and(|s| s.planning),
        toggle,
        model: status.and_then(|s| s.model.clone()).filter(|_| reports),
        effort: status.and_then(|s| s.effort.clone()).filter(|_| reports),
        controllable,
        claude: harness(&f.engine) == Some("claude"),
    }
}

type Probe<T> = Entity<Query<(), T>>;

/// The open menu's rows as its keys see them: their ids, and the checked one.
#[derive(Default)]
struct Stops {
    ids: Vec<String>,
    checked: Option<String>,
}

pub struct PtyControls {
    nav: WeakEntity<Navigation>,
    open: Option<Menu>,
    /// The row the keys moved to; `None` sits on the checked row, unhighlighted.
    cursor: Option<String>,
    stops: Stops,
    focus: FocusHandle,
    claude: Option<Probe<ClaudeProbe>>,
    codex: Option<Probe<CodexProbe>>,
}

impl PtyControls {
    pub fn new(nav: WeakEntity<Navigation>, cx: &mut Context<Self>) -> Self {
        Self {
            nav,
            open: None,
            cursor: None,
            stops: Stops::default(),
            focus: cx.focus_handle(),
            claude: None,
            codex: None,
        }
    }

    /// `MenuPanel`'s cursor over the open menu's rows.
    fn at(&self) -> Option<&String> {
        let Stops { ids, checked } = &self.stops;
        let at = popover::roving_start(
            ids,
            |id| Some(id) == self.cursor.as_ref(),
            |id| Some(id) == checked.as_ref(),
        )?;
        ids.get(at)
    }

    /// Moves the cursor, or names the row Enter and Space pick.
    fn key(&mut self, key: &str, cx: &mut Context<Self>) -> Option<Option<String>> {
        let at = self.at()?.clone();
        if matches!(key, "enter" | "space") {
            return Some(Some(at));
        }
        let from = self.stops.ids.iter().position(|id| *id == at)?;
        let to = popover::roving_step(from, self.stops.ids.len(), key)?;
        self.cursor = self.stops.ids.get(to).cloned();
        cx.notify();
        Some(None)
    }

    /// Read once a hooked agent reports a model, as `useClaudeProbe(reports)` is.
    fn probe(&mut self, engine: &str, cx: &mut Context<Self>) {
        let Some((connection, io)) = extras(cx).map(|e| (e.connection.clone(), e.io.clone()))
        else {
            return;
        };
        match harness(engine) {
            Some("claude") if self.claude.is_none() => {
                self.claude = Some(cx.new(|cx| {
                    Query::new(
                        (),
                        &[Topic::Binaries],
                        fetch(|c: Arc<RpcClient>, ()| async move { c.claude_probe().await }),
                        connection,
                        io,
                        cx,
                    )
                }));
            }
            Some("codex") if self.codex.is_none() => {
                self.codex = Some(cx.new(|cx| {
                    Query::new(
                        (),
                        &[Topic::Binaries],
                        fetch(|c: Arc<RpcClient>, ()| async move { c.codex_probe().await }),
                        connection,
                        io,
                        cx,
                    )
                }));
            }
            _ => {}
        }
    }

    /// The model menu: the probe's catalog, and the reported model when it isn't in it.
    fn models(
        &self,
        engine: &str,
        current: &str,
        cx: &App,
    ) -> (String, Vec<(String, String, bool)>) {
        let catalog: Vec<(String, String)> = match harness(engine) {
            Some("claude") => self
                .claude
                .as_ref()
                .and_then(|q| q.read(cx).last())
                .map(|p| {
                    p.models
                        .iter()
                        .filter(|m| !m.disabled)
                        .map(|m| {
                            let key = m
                                .resolved_model
                                .clone()
                                .or_else(|| m.flag.clone())
                                .unwrap_or_else(|| m.display_name.clone());
                            (key, m.display_name.clone())
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Some("codex") => self
                .codex
                .as_ref()
                .and_then(|q| q.read(cx).last())
                .map(|p| {
                    p.models
                        .iter()
                        .map(|m| (m.id.clone(), m.id.clone()))
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let label = catalog
            .iter()
            .find(|(k, _)| k == current)
            .map_or_else(|| current.to_string(), |(_, l)| l.clone());
        let mut items: Vec<(String, String, bool)> =
            catalog.into_iter().map(|(k, l)| (k, l, false)).collect();
        if !items.iter().any(|(k, _, _)| k == current) {
            items.insert(0, (current.to_string(), current.to_string(), false));
        }
        (label, items)
    }

    fn set_open(&mut self, menu: Menu, open: bool, cx: &mut Context<Self>) {
        self.cursor = None;
        self.open = match (open, self.open) {
            (true, _) => Some(menu),
            (false, Some(m)) if m == menu => None,
            (false, other) => other,
        };
        cx.notify();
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
                "Permission mode not changed",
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
        let keep = Keep {
            model: s.model,
            effort: s.effort,
            permission_mode: None,
        };
        self.relaunch(f, key == BYPASS, keep, cx);
    }

    /// `pickModel`: an unconfirmed switch relaunches with `--resume` and `--model`.
    fn pick_model(&mut self, f: &Focused, model: String, cx: &mut Context<Self>) {
        let Some(terminal) = f.terminal.clone() else {
            return;
        };
        let s = snapshot(f);
        let keep = Keep {
            model: Some(model.clone()),
            permission_mode: f
                .agent
                .as_ref()
                .and_then(|a| a.status.permission_mode.clone()),
            effort: s.effort,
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
                _ => this.toast("Model not changed", cx),
            });
        })
        .detach();
    }

    fn pick_effort(&mut self, f: &Focused, effort: String, cx: &mut Context<Self>) {
        if let Some(terminal) = f.terminal.clone() {
            self.call(
                move |c| async move { c.pty_agent_set_effort(terminal, effort).await },
                "Effort not changed",
                cx,
            );
        }
    }

    fn restart(&mut self, f: &Focused, cx: &mut Context<Self>) {
        if f.adopted() {
            self.toast(
                "Restart not available for an agent another session launched",
                cx,
            );
            return;
        }
        let s = snapshot(f);
        let keep = Keep {
            model: s.model,
            effort: s.effort,
            permission_mode: f
                .agent
                .as_ref()
                .and_then(|a| a.status.permission_mode.clone()),
        };
        let bypass = f.launch.as_ref().is_some_and(|l| l.bypass);
        self.relaunch(f, bypass, keep, cx);
    }

    fn call<Fut>(
        &self,
        run: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        failed: &'static str,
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
            if !matches!(done.await, Ok(Ok(()))) {
                let _ = this.update(cx, |this, cx| this.toast(failed, cx));
            }
        })
        .detach();
    }
}

/// `BAR_BUTTON`.
fn bar_button(
    id: impl Into<SharedString>,
    hover: impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement,
) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(id)
            .relative()
            .h(zpx(24.))
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(6.))
            .rounded(zpx(3.))
            .px(zpx(6.))
            .cursor_pointer()
            .hover(hover),
    )
}

fn divider(t: Tokens) -> impl IntoElement {
    div().h(zpx(16.)).w(gpui::px(1.)).flex_none().bg(t.edge)
}

/// `OptionMenuList`: the current option is ink with a check, not a highlight.
fn menu_rows(
    prefix: &'static str,
    items: Vec<(String, String, bool)>,
    active: Option<&str>,
    cursor: Option<&str>,
    pick: impl Fn(String, &mut App) + Clone + 'static,
    t: Tokens,
) -> Vec<AnyElement> {
    items
        .into_iter()
        .map(|(key, label, danger)| {
            let current = active == Some(key.as_str());
            let focused = cursor == Some(key.as_str());
            let id = format!("{prefix}:{key}");
            let pick = pick.clone();
            tracked(
                id.clone(),
                div()
                    .id(SharedString::from(id))
                    .relative()
                    .h(zpx(30.))
                    .rounded(zpx(3.))
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .px(zpx(10.))
                    .cursor_pointer()
                    .text_color(if current { t.ink } else { t.ink_dim })
                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .when(focused, |el| el.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .on_click(move |_, _, cx| pick(key.clone(), cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(danger, |el| el.text_color(t.bad_ink))
                            .child(label),
                    )
                    .when(current, |el| {
                        el.child(div().text_color(t.ink).child(icon(Key::Check, Size::Sm)))
                    }),
            )
            .into_any_element()
        })
        .collect()
}

/// One menu's rows: (key, label, danger), the checked key, and what picking one does.
struct Rows<P> {
    prefix: &'static str,
    items: Vec<(String, String, bool)>,
    active: Option<String>,
    pick: P,
}

/// `MenuPanel` in a `Popover`: it takes focus, so its keys walk the rows; Escape hands focus back.
fn menu<P: Fn(String, &mut App) + Clone + 'static>(
    which: Menu,
    open: Option<Menu>,
    trigger: gpui::Stateful<gpui::Div>,
    rows: Rows<P>,
    controls: &Entity<PtyControls>,
    cx: &mut App,
) -> AnyElement {
    let shown = open == Some(which);
    if shown {
        let ids = (rows.items.iter())
            .map(|(k, ..)| format!("{}:{k}", rows.prefix))
            .collect();
        let checked = (rows.active.as_ref()).map(|k| format!("{}:{k}", rows.prefix));
        controls.update(cx, |c, _| c.stops = Stops { ids, checked });
    }
    let (toggle, keys, read) = (
        controls.downgrade(),
        controls.downgrade(),
        controls.downgrade(),
    );
    let focus = controls.read(cx).focus.clone();
    let Rows {
        prefix,
        items,
        active,
        pick,
    } = rows;
    let on_key = pick.clone();
    popover(SharedString::from(format!("pty-menu:{which:?}")))
        .anchor(Anchor::BottomRight)
        .open(shown)
        .track_focus(&focus)
        .on_open_change(move |open, _, cx| {
            let _ = toggle.update(cx, |c, cx| c.set_open(which, *open, cx));
        })
        .p(zpx(4.))
        .rounded(zpx(5.))
        .min_w(zpx(176.))
        .trigger(Trigger(trigger, shown))
        .content(move |_, _, cx| {
            let cursor = (read.upgrade()).and_then(|c| c.read(cx).cursor.clone());
            let cursor = cursor
                .as_deref()
                .and_then(|c| c.strip_prefix(&format!("{prefix}:")));
            let on_key = on_key.clone();
            let keys = keys.clone();
            div()
                .flex()
                .flex_col()
                .typed(Type::Ui)
                .track_focus(&focus)
                .on_key_down(move |e: &KeyDownEvent, _, cx| {
                    let m = e.keystroke.modifiers;
                    if m.control || m.platform || m.alt {
                        return;
                    }
                    let key = e.keystroke.key.as_str();
                    let Some(handled) = keys.update(cx, |c, cx| c.key(key, cx)).ok().flatten()
                    else {
                        return;
                    };
                    cx.stop_propagation();
                    if let Some(id) = handled {
                        let picked = id.strip_prefix(&format!("{prefix}:")).map(str::to_string);
                        picked.into_iter().for_each(|k| on_key(k, cx));
                    }
                })
                .children(menu_rows(
                    prefix,
                    items.clone(),
                    active.as_deref(),
                    cursor,
                    pick.clone(),
                    tokens(cx),
                ))
        })
        .into_any_element()
}

/// The cluster for the focused terminal agent tab, ahead of the scripts button.
pub fn controls(nav: &Navigation, cx: &mut App) -> Option<AnyElement> {
    let f = focused(nav, cx)?;
    let controls = extras(cx)?.pty.clone();
    let open = controls.read(cx).open;
    let s = snapshot(&f);
    let t = tokens(cx);
    let f = std::rc::Rc::new(f);
    let picker = |f: &std::rc::Rc<Focused>| {
        let (f, c) = (f.clone(), controls.downgrade());
        move |action: fn(&mut PtyControls, &Focused, String, &mut Context<PtyControls>)| {
            let (f, c) = (f.clone(), c.clone());
            move |key: String, cx: &mut App| {
                let _ = c.update(cx, |this, cx| {
                    this.open = None;
                    action(this, &f, key, cx);
                    cx.notify();
                });
            }
        }
    };
    let pill = s.permission.clone().map(|key| {
        let (_, _, short, danger) = mode(if s.planning { "plan" } else { &key });
        let trigger = bar_button("pty-permission", move |st| st.bg(t.edge))
            .bg(t.accent_soft)
            .px(zpx(8.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.ink)
            .child(
                div()
                    .size(zpx(6.))
                    .flex_none()
                    .rounded_full()
                    .bg(if danger { t.bad } else { t.ink }),
            )
            .child(short);
        match s.interactive && !s.planning {
            false => trigger.opacity(0.5).into_any_element(),
            true => {
                let items: Vec<(String, String, bool)> = s
                    .choices
                    .iter()
                    .map(|k| {
                        let (key, label, _, danger) = mode(k);
                        (key.to_string(), label.to_string(), danger)
                    })
                    .collect();
                let pick = picker(&f)(|this, f, key, cx| this.pick_permission(f, &key, cx));
                let rows = Rows {
                    prefix: "pty-permission",
                    items,
                    active: Some(key.clone()),
                    pick,
                };
                menu(Menu::Permission, open, trigger, rows, &controls, cx)
            }
        }
    });
    if s.model.is_some() {
        controls.update(cx, |c, cx| c.probe(&f.engine, cx));
    }
    let model = s.model.clone().map(|current| {
        let (label, items) = controls.read(cx).models(&f.engine, &current, cx);
        let trigger = bar_button("pty-model", move |st| st.bg(t.panel_2))
            .min_w_0()
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.ink)
            .child(div().truncate().child(label.clone()))
            .child(
                div()
                    .text_color(t.ink_4)
                    .child(icon(Key::ChevronDown, Size::Xs)),
            );
        if !s.drivable {
            return trigger.opacity(0.5).into_any_element();
        }
        let pick = picker(&f)(|this, f, key, cx| this.pick_model(f, key, cx));
        let rows = Rows {
            prefix: "pty-model",
            items,
            active: Some(current),
            pick,
        };
        menu(Menu::Model, open, trigger, rows, &controls, cx)
    });
    let effort = s.effort.clone().map(|key| {
        let label = EFFORTS
            .iter()
            .find(|e| e.0 == key)
            .map_or(key.clone(), |e| e.1.to_string());
        let trigger = bar_button("pty-effort", move |st| st.bg(t.panel_2))
            .pl(zpx(4.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.ink)
            .child(icon(Key::Usage, Size::Xs).text_color(t.ink_dim))
            .child(div().whitespace_nowrap().child(label))
            .child(
                div()
                    .text_color(t.ink_4)
                    .child(icon(Key::ChevronDown, Size::Xs)),
            );
        let items: Vec<(String, String, bool)> = EFFORTS
            .iter()
            .map(|(k, l)| (k.to_string(), l.to_string(), false))
            .collect();
        if !s.drivable {
            return trigger.opacity(0.5).into_any_element();
        }
        let pick = picker(&f)(|this, f, key, cx| this.pick_effort(f, key, cx));
        let rows = Rows {
            prefix: "pty-effort",
            items,
            active: Some(key),
            pick,
        };
        menu(Menu::Effort, open, trigger, rows, &controls, cx)
    });
    let restart = {
        let (f, c) = (f.clone(), controls.downgrade());
        bar_button("pty-restart", move |st| st.bg(t.panel_2).text_color(t.ink))
            .w(zpx(26.))
            .px_0()
            .justify_center()
            .text_color(t.ink_dim)
            .on_click(move |_, _, cx| {
                let _ = c.update(cx, |this, cx| this.restart(&f, cx));
            })
            .child(icon(Key::Retry, Size::Sm))
    };
    Some(
        tracked(
            "pty-controls",
            div()
                .relative()
                .min_w_0()
                .flex()
                .items_center()
                .gap(zpx(12.))
                .children(pill)
                .when(model.is_some(), |el| {
                    el.child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .children(model)
                            .children(effort),
                    )
                })
                .child(divider(t))
                .child(restart),
        )
        .into_any_element(),
    )
}

pub fn dump(nav: &Navigation, cx: &App) -> Value {
    let Some(f) = focused(nav, cx) else {
        return Value::Null;
    };
    let s = snapshot(&f);
    let controls = extras(cx).map(|e| e.pty.read(cx));
    let cursor = controls
        .filter(|c| c.open.is_some())
        .and_then(PtyControls::at);
    let mut dump = json!({
        "engine": f.engine,
        "terminal": f.terminal,
        "permission": s.permission,
        "choices": s.choices,
        "bypass": f.launch.as_ref().map(|l| l.bypass),
        "model": s.model,
        "effort": s.effort,
        "adopted": f.adopted(),
    });
    // Only an open menu says where its keys sit, so every other dump reads as before.
    if let (Some(cursor), Some(fields)) = (cursor, dump.as_object_mut()) {
        fields.insert("cursor".into(), cursor.clone().into());
    }
    dump
}
