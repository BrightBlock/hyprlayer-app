//! Quick settings (`SettingsButton.tsx`, `SettingsPopover.tsx`): the title bar's gear and its
//! popover. The gear, the settings chord and the Settings menu item open it; a dropped link closes
//! it and keeps it shut, since every row needs the server.

mod links;

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Div, ElementId, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div,
};
use gpui_component::FocusTrapElement as _;
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::agents::AgentFile;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::skills::SkillFile;
use hyprlayer_ui::button::click;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::popover::{bar_panel, end_aligned};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{pick, segmented};
use hyprlayer_ui::select::{Choice, Menus, select};
use hyprlayer_ui::switch::track;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _, chord_hint};
use serde_json::{Value, json};

use crate::appearance::{ThemeMode, VoltTone};
use crate::connection::{Connection, Status};
use crate::error::error_note;
use crate::events::Topic;
use crate::features::archive::ArchivePanel;
use crate::features::hosts::domain::{RowState, server_rows};
use crate::features::settings::default_harnesses;
use crate::io::Io;
use crate::keymap::{self, Dismiss, NavSettings, OpenSettings};
use crate::navigation::{Navigation, Overlay};
use crate::query::{Query, fetch};
use crate::settings_store::Settings;
use crate::state::Toggles;

use links::{ALL_SETTINGS, HELP, Link, PLACES};
pub use links::{Destination, register};

const ID: &str = "quick-settings";
const PANEL: &str = "quick-settings:panel";
const HARNESS: &str = "quick-settings:harness";
const APPEARANCE: &str = "quick-settings:appearance";
const VOLT_TONE: &str = "quick-settings:volt-tone";
const GEAR: f32 = 26.0;

struct Workshop {
    agents: Entity<Query<(), Vec<AgentFile>>>,
    skills: Entity<Query<(), Vec<SkillFile>>>,
    _subscriptions: [Subscription; 2],
}

impl Workshop {
    fn new(connection: &Entity<Connection>, io: &Io, cx: &mut Context<QuickSettings>) -> Self {
        let agents = {
            let (connection, io) = (connection.clone(), io.clone());
            cx.new(|cx| {
                let read =
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_agent_files(None).await });
                Query::new((), &[Topic::Bootstrap], read, connection, io, cx)
            })
        };
        let skills = {
            let (connection, io) = (connection.clone(), io.clone());
            cx.new(|cx| {
                let read =
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_skill_files(None).await });
                Query::new((), &[Topic::Bootstrap], read, connection, io, cx)
            })
        };
        let subscriptions = [
            cx.observe(&agents, |this, _, cx| {
                if this.open {
                    cx.notify();
                }
            }),
            cx.observe(&skills, |this, _, cx| {
                if this.open {
                    cx.notify();
                }
            }),
        ];
        Self {
            agents,
            skills,
            _subscriptions: subscriptions,
        }
    }

    /// `visibleAgents` on Yours with global scope: neither a plugin's nor managed.
    fn meta(&self, cx: &App) -> String {
        let agents = self.agents.read(cx).last().map(|list| {
            list.iter()
                .filter(|a| a.source != "plugin" && !a.managed)
                .count()
        });
        let skills = self.skills.read(cx).last().map(Vec::len);
        links::workshop_meta(agents, skills)
    }
}

pub struct QuickSettings {
    nav: WeakEntity<Navigation>,
    connection: Entity<Connection>,
    settings: Entity<Settings>,
    menus: Entity<Menus>,
    io: Io,
    /// Workshop's counts, read from the first open on, as the popover body's hooks are.
    workshop: Option<Workshop>,
    /// `useSettingsPopover`'s flag; shown only while connected.
    open: bool,
    tours_open: bool,
    saved: bool,
    gear: FocusHandle,
    focus: FocusHandle,
    /// Focus when it opened, handed back when it closes.
    restore: Option<FocusHandle>,
    _subscriptions: Vec<Subscription>,
}

impl QuickSettings {
    pub fn new(
        nav: WeakEntity<Navigation>,
        connection: Entity<Connection>,
        settings: Entity<Settings>,
        io: Io,
        cx: &mut Context<Self>,
    ) -> Self {
        let menus = cx.new(|_| Menus::default());
        let subscriptions = vec![
            cx.observe(&connection, |this, _, cx| this.follow_connection(cx)),
            // Closed, the gear shows nothing from either; an idle window draws no frames.
            cx.observe(&settings, |this, _, cx| {
                if this.open {
                    cx.notify();
                }
            }),
            cx.observe(&menus, |this, _, cx| {
                if this.open {
                    cx.notify();
                }
            }),
        ];
        Self {
            nav,
            connection,
            settings,
            menus,
            io,
            workshop: None,
            open: false,
            tours_open: false,
            saved: false,
            gear: cx.focus_handle().tab_index(0).tab_stop(true),
            focus: cx.focus_handle(),
            restore: None,
            _subscriptions: subscriptions,
        }
    }

    fn connected(&self, cx: &App) -> bool {
        matches!(self.connection.read(cx).status(), Status::Connected { .. })
    }

    pub(crate) fn shown(&self, cx: &App) -> bool {
        self.open && self.connected(cx)
    }

    /// The archive panel while it is open: it hangs off this gear.
    fn archive(&self, cx: &App) -> Option<Entity<ArchivePanel>> {
        let nav = self.nav.upgrade()?;
        match &nav.read(cx).overlay {
            Some(Overlay::Archive(p)) => Some(p.clone()),
            _ => None,
        }
    }

    /// `aria-expanded`: this popover, or the archive it opens.
    fn expanded(&self, cx: &App) -> bool {
        (self.open || self.archive(cx).is_some()) && self.connected(cx)
    }

    /// Both popovers need the server, and a failed launch sits under the recovery screen.
    fn follow_connection(&mut self, cx: &mut Context<Self>) {
        if self.connected(cx) {
            return;
        }
        self.open = false;
        self.tours_open = false;
        self.menus.update(cx, |m, _| m.open = None);
        if let Some(nav) = self.nav.upgrade() {
            nav.update(cx, |n, cx| {
                if matches!(n.overlay, Some(Overlay::Archive(_))) {
                    n.set_overlay(None);
                    cx.notify();
                }
            });
        }
        cx.notify();
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            self.toggle(window, cx);
        }
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
        }
    }

    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
        } else {
            self.show(window, cx);
        }
    }

    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connected(cx) {
            return;
        }
        self.open = true;
        self.tours_open = false;
        self.saved = false;
        self.restore = window.focused(cx).filter(|f| f != &self.gear);
        match &self.workshop {
            Some(w) => {
                w.agents.update(cx, |q, cx| q.invalidate(cx));
                w.skills.update(cx, |q, cx| q.invalidate(cx));
            }
            None => self.workshop = Some(Workshop::new(&self.connection, &self.io, cx)),
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        self.tours_open = false;
        self.menus.update(cx, |m, cx| {
            m.open = None;
            cx.notify();
        });
        if self.focus.contains_focused(window, cx) {
            self.give_back_focus(window, cx);
        }
        cx.notify();
    }

    fn give_back_focus(&mut self, window: &mut Window, cx: &mut App) {
        match self.restore.take() {
            Some(f) => f.focus(window, cx),
            // Navigation takes it back on its next render.
            None => window.blur(cx),
        }
    }

    /// Escape closes the harness list first, then the popover.
    fn on_dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            cx.propagate();
            return;
        }
        if self.menus.read(cx).open.is_some() {
            self.menus.update(cx, |m, cx| {
                m.open = None;
                cx.notify();
            });
        } else {
            self.close(window, cx);
        }
    }

    fn save(&mut self, patch: impl Fn(&mut AppSettings) + 'static, cx: &mut Context<Self>) {
        self.saved = true;
        self.settings.update(cx, |s, cx| s.save(patch, cx));
    }

    fn set_toggles(&self, change: impl FnOnce(&mut Toggles), cx: &mut App) {
        if let Some(nav) = self.nav.upgrade() {
            nav.update(cx, |n, cx| n.set_toggles(change, cx));
        }
    }

    fn toggles(&self, cx: &App) -> Toggles {
        self.nav
            .upgrade()
            .map(|nav| nav.read(cx).toggles())
            .unwrap_or_default()
    }

    fn theme(&self, cx: &App) -> ThemeMode {
        self.nav
            .upgrade()
            .map(|nav| nav.read(cx).appearance.theme)
            .unwrap_or_default()
    }

    fn error(&self, cx: &App) -> Option<crate::error::UiError> {
        self.settings.read(cx).error.clone().filter(|_| self.saved)
    }

    /// `effectiveChord` for `nav.settings`, as `ChordHint` shows it.
    fn chord(&self, cx: &App) -> Option<String> {
        let mac = cfg!(target_os = "macos");
        let overrides = self
            .settings
            .read(cx)
            .view()
            .map(|s| s.keybindings.overrides)
            .unwrap_or_default();
        let cmd = keymap::command("nav.settings")?;
        keymap::effective_chord(cmd, &overrides, mac).map(|c| keymap::format_chord(&c, mac))
    }

    fn meta(&self, to: Destination, cx: &App) -> Option<String> {
        match to {
            Destination::Workshop => Some(
                self.workshop
                    .as_ref()
                    .map_or_else(|| links::workshop_meta(None, None), |w| w.meta(cx)),
            ),
            // `useServerCounts`: the Servers page's rows, counting the live link and this session's tests.
            Destination::Servers => {
                let nav = self.nav.upgrade()?;
                let hosts = nav.read(cx).hosts.read(cx);
                let rows = server_rows(&hosts.file, hosts.link(cx).as_ref(), &hosts.checks);
                let down = rows
                    .iter()
                    .filter(|r| r.state == RowState::Unreachable)
                    .count();
                Some(links::servers_meta(rows.len(), down))
            }
            Destination::Archived => {
                let nav = self.nav.upgrade()?;
                let archived = nav.read(cx).archived.read(cx).last()?;
                let bytes = archived.iter().filter_map(|a| a.info.size_bytes).sum();
                Some(links::archived_meta(archived.len(), bytes))
            }
            Destination::Tour => Some(format!("{} tours", crate::features::tour::tour_count())),
            Destination::WhatsNew => {
                let nav = self.nav.upgrade()?;
                let tour = nav.read(cx).tour.as_ref()?.upgrade()?;
                tour.read(cx).whats_new_version()
            }
            Destination::Keyboard | Destination::AllSettings => None,
        }
    }

    pub fn dump(&self, cx: &App) -> Value {
        let toggles = self.toggles(cx);
        let store = self.settings.read(cx);
        let links: Vec<Value> = PLACES
            .iter()
            .chain(&HELP)
            .chain([&ALL_SETTINGS])
            .map(|l| {
                json!({
                    "to": l.to.id(),
                    "enabled": links::opener(l.to, cx).is_some(),
                    "meta": self.meta(l.to, cx),
                })
            })
            .collect();
        json!({
            "open": self.shown(cx),
            "toursOpen": self.tours_open && self.shown(cx),
            "expanded": self.expanded(cx),
            "chord": self.chord(cx),
            "appearance": self.theme(cx).id(),
            "voltTone": self.volt_tone(cx).id(),
            "serverStats": toggles.server_stats,
            "autoUpdate": toggles.server_auto_update,
            "server": store.view().map(|s| json!({
                "defaultHarness": default_harness(&s),
                "notify": s.notifications.enabled,
                "confirmQuit": s.quit.confirm,
            })),
            "pending": store.pending(),
            "menu": self.menus.read(cx).open,
            "error": self.error(cx).map(|e| e.message),
            "links": links,
        })
    }
}

/// `quickSettings`' default, the server's own.
fn default_harness(s: &AppSettings) -> String {
    s.providers
        .default_harness
        .clone()
        .unwrap_or_else(|| "claude".into())
}

/// `ROW`: `flex items-center justify-between gap-3 px-3 py-2 text-ui text-ink-2`.
fn row(cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(zpx(12.0))
        .px(zpx(12.0))
        .py(zpx(8.0))
        .typed(Type::Ui)
        .text_color(tokens(cx).ink_2)
}

/// `Toggle` with a `ROW`: the whole row is its label.
fn toggle_row(
    id: &'static str,
    label: &'static str,
    on: bool,
    flip: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    tracked(
        id,
        row(cx)
            .id(id)
            .relative()
            .cursor_pointer()
            .tab_index(0)
            .child(div().flex_1().child(label))
            .child(track(on, cx))
            .on_click(move |_, window, cx| flip(window, cx)),
    )
}

fn divider(cx: &App) -> Div {
    div()
        .mx(zpx(4.0))
        .my(zpx(4.0))
        .h(zpx(1.0))
        .bg(tokens(cx).edge_2)
}

/// `lbl`: GPUI has no text transform, so the label is written in capitals.
fn label(text: &'static str, cx: &App) -> Div {
    div()
        .typed(Type::Label)
        .text_color(tokens(cx).ink_dim)
        .child(text)
}

impl QuickSettings {
    fn heading(&self, cx: &App) -> Div {
        let t = tokens(cx);
        let heading = div()
            .relative()
            .flex()
            .items_center()
            .justify_between()
            .px(zpx(12.0))
            .pt(zpx(4.0))
            .pb(zpx(6.0))
            .child(label("SETTINGS", cx))
            .when_some(self.chord(cx), |el, chord| {
                el.child(chord_hint(&chord).text_color(t.ink_dim))
            });
        tracked("quick-settings:heading", heading)
    }

    fn volt_tone(&self, cx: &App) -> VoltTone {
        self.nav
            .upgrade()
            .map_or(VoltTone::Auto, |nav| nav.read(cx).appearance.volt_tone)
    }

    fn volt_tone_row(&self, cx: &App) -> Div {
        let nav = self.nav.clone();
        let tone = self.volt_tone(cx);
        let options: Vec<(&str, &str)> =
            VoltTone::ALL.iter().map(|t| (t.id(), t.label())).collect();
        let set = pick(move |v, _, cx| {
            if let Some(tone) = VoltTone::ALL.into_iter().find(|t| t.id() == v)
                && let Some(nav) = nav.upgrade()
            {
                nav.update(cx, |n, cx| n.set_appearance(|a| a.set_volt_tone(tone), cx));
            }
        });
        let control = segmented(VOLT_TONE, &options, tone.id(), set, Ground::Panel, cx);
        tracked(
            "quick-settings:volt-tone-row",
            row(cx)
                .relative()
                .child(div().child("Appearance"))
                .child(control),
        )
    }

    fn appearance_row(&self, cx: &App) -> Div {
        let t = tokens(cx);
        let nav = self.nav.clone();
        let theme = self.theme(cx);
        let show_omarchy = self
            .nav
            .upgrade()
            .is_some_and(|n| n.read(cx).omarchy.is_some())
            || theme == ThemeMode::Omarchy;
        let choices = ThemeMode::ALL
            .into_iter()
            .filter(|m| show_omarchy || *m != ThemeMode::Omarchy)
            .map(|m| Choice::new(m.id(), m.label()))
            .collect();
        let set = pick(move |v, _, cx| {
            if let Some(mode) = ThemeMode::ALL.into_iter().find(|m| m.id() == v)
                && let Some(nav) = nav.upgrade()
            {
                nav.update(cx, |n, cx| n.set_appearance(|a| a.set_theme(mode), cx));
            }
        });
        let dropdown = select(APPEARANCE, theme.id(), choices, false, &self.menus, set, cx)
            .h(zpx(24.0))
            .px(zpx(8.0))
            .gap(zpx(6.0))
            .bg(t.panel)
            .typed(Type::Ui);
        tracked(
            "quick-settings:appearance-row",
            row(cx)
                .relative()
                .child(div().child("Theme"))
                .child(dropdown),
        )
    }

    /// `ServerBackedRows`: nothing until settings load, since a save needs their base.
    fn server_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(s) = self.settings.read(cx).view() else {
            return Vec::new();
        };
        let t = tokens(cx);
        let this = cx.entity().downgrade();
        let save = move |patch: Box<dyn Fn(&mut AppSettings)>, cx: &mut App| {
            let _ = this.update(cx, |q, cx| q.save(move |a| patch(a), cx));
        };
        let harness = default_harness(&s);
        let features = self
            .connection
            .read(cx)
            .client()
            .map(|c| c.server_features())
            .unwrap_or_default();
        let choices = default_harnesses(&features)
            .map(|(key, label)| Choice::new(key, label))
            .collect();
        let picked = {
            let (save, current) = (save.clone(), harness.clone());
            pick(move |v, _, cx| {
                if v != current {
                    let v = v.to_string();
                    save(
                        Box::new(move |a| a.providers.default_harness = Some(v.clone())),
                        cx,
                    );
                }
            })
        };
        // `HarnessPicker variant="dropdown"`: `h-6 gap-1.5 bg-panel px-2 text-ui`.
        let dropdown = select(HARNESS, &harness, choices, false, &self.menus, picked, cx)
            .h(zpx(24.0))
            .px(zpx(8.0))
            .gap(zpx(6.0))
            .bg(t.panel)
            .typed(Type::Ui);
        let (notify, confirm) = (s.notifications.enabled, s.quit.confirm);
        let flip_notify = {
            let save = save.clone();
            move |_: &mut Window, cx: &mut App| {
                save(Box::new(move |a| a.notifications.enabled = !notify), cx)
            }
        };
        let flip_confirm = move |_: &mut Window, cx: &mut App| {
            save(Box::new(move |a| a.quit.confirm = !confirm), cx)
        };
        let error = self.error(cx).map(|e| {
            let this = cx.entity().downgrade();
            // `save.reset()`: only this popover's view of the failure; Settings pages show the store's.
            let dismiss = click(move |_, cx| {
                let _ = this.update(cx, |q, cx| {
                    q.saved = false;
                    cx.notify();
                });
            });
            div()
                .px(zpx(8.0))
                .pb(zpx(4.0))
                .child(error_note("quick-settings:error", &e, Some(dismiss), cx))
                .into_any_element()
        });
        [
            tracked(
                "quick-settings:harness-row",
                row(cx)
                    .relative()
                    .child(div().child("Default harness"))
                    .child(dropdown),
            )
            .into_any_element(),
            toggle_row(
                "quick-settings:notify",
                "Notify when a session needs me",
                notify,
                flip_notify,
                cx,
            )
            .into_any_element(),
            toggle_row(
                "quick-settings:confirm-quit",
                "Confirm before quitting",
                confirm,
                flip_confirm,
                cx,
            )
            .into_any_element(),
        ]
        .into_iter()
        .chain(error)
        .collect()
    }

    /// `BAR_POPOVER_ROW`; All settings is the strong one at the bottom.
    fn link(&self, link: &Link, strong: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id: SharedString = format!("quick-settings:link:{}", link.to.id()).into();
        let go = links::opener(link.to, cx);
        let meta = self.meta(link.to, cx);
        let hover = if strong {
            t.panel_2
        } else {
            t.edge.opacity(0.5)
        };
        let el = div()
            .id(ElementId::Name(id.clone()))
            .relative()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .px(zpx(12.0))
            .py(zpx(8.0))
            .rounded(zpx(3.0))
            .typed(Type::Ui)
            .text_color(t.ink_2)
            .when(strong, |el| {
                el.mt(zpx(2.0))
                    .bg(t.panel_2)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
            })
            .when_some(link.icon, |el, key| {
                el.child(div().text_color(t.ink_dim).child(icon(key, Size::Sm)))
            })
            .child(div().flex_1().child(link.label))
            .when_some(meta, |el, meta| {
                el.child(div().typed(Type::Meta).text_color(t.ink_dim).child(meta))
            })
            .when(link.chevron, |el| {
                el.child(
                    div()
                        .text_color(t.ink_dim)
                        .child(icon(Key::ChevronRight, Size::Sm)),
                )
            });
        let el = match go {
            Some(_) if link.to == Destination::Tour => el
                .cursor_pointer()
                .tab_index(0)
                .hover(move |s| s.bg(hover))
                .focus_visible(move |s| s.bg(hover))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.tours_open = true;
                    cx.notify();
                })),
            Some(go) => el
                .cursor_pointer()
                .tab_index(0)
                .hover(move |s| s.bg(hover))
                .focus_visible(move |s| s.bg(hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close(window, cx);
                    let (nav, go) = (this.nav.clone(), go.clone());
                    // After this update, so the destination may read the popover.
                    window.defer(cx, move |window, cx| {
                        if let Some(nav) = nav.upgrade() {
                            nav.update(cx, |n, cx| go(n, window, cx));
                        }
                    });
                })),
            None => el.opacity(0.5),
        };
        tracked(id, el).into_any_element()
    }

    fn tour_picker_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let summaries = self
            .nav
            .upgrade()
            .and_then(|nav| nav.read(cx).tour.as_ref()?.upgrade())
            .map(|tour| tour.read(cx).summaries())
            .unwrap_or_default();
        summaries
            .into_iter()
            .map(|row| {
                let (id, glyph) = match row.path {
                    crate::features::tour::steps::TourPath::FirstRun => {
                        ("quick-settings:tour:lead-engineer", Key::Lead)
                    }
                    crate::features::tour::steps::TourPath::MergeQueue
                    | crate::features::tour::steps::TourPath::WhatsNew => {
                        ("quick-settings:tour:merge-queue", Key::PullRequest)
                    }
                };
                let paused = row.paused_at.is_some();
                let hover = t.edge.opacity(0.5);
                let path = row.path;
                let base = div()
                    .id(id)
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(10.0))
                    .h(zpx(36.0))
                    .pl(zpx(12.0))
                    .pr(zpx(if paused { 6.0 } else { 12.0 }))
                    .rounded(zpx(3.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_2)
                    .when(paused, |el| el.bg(t.panel_2))
                    .cursor_pointer()
                    .tab_index(0)
                    .hover(move |s| s.bg(hover))
                    .focus_visible(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.close(window, cx);
                        let nav = this.nav.clone();
                        window.defer(cx, move |_, cx| {
                            if let Some(tour) = nav
                                .upgrade()
                                .and_then(|n| n.read(cx).tour.as_ref()?.upgrade())
                            {
                                tour.update(cx, |t, cx| t.open_tour(path, cx));
                            }
                        });
                    }))
                    .child(div().text_color(t.ink_dim).child(icon(glyph, Size::Sm)))
                    .child(div().flex_1().text_color(t.ink).child(row.title));
                let row_el = match row.paused_at {
                    Some(at) => base
                        .child(
                            div()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(format!("{at} of {}", row.total)),
                        )
                        .child(
                            div()
                                .h(zpx(24.0))
                                .px(zpx(8.0))
                                .flex()
                                .items_center()
                                .rounded(zpx(3.0))
                                .bg(t.accent)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.accent_ink)
                                .child("Resume"),
                        ),
                    None => base
                        .child(
                            div()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(format!("{} steps", row.total)),
                        )
                        .when(row.done, |el| {
                            el.child(div().text_color(t.ok).child(icon(Key::Check, Size::Sm)))
                        }),
                };
                tracked(id, row_el).into_any_element()
            })
            .collect()
    }

    fn render_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        if self.tours_open {
            let rows = self.tour_picker_rows(cx);
            return tracked(
                PANEL,
                bar_panel(cx)
                    .id(PANEL)
                    .relative()
                    .block_mouse_except_scroll()
                    .child(
                        div()
                            .px(zpx(12.0))
                            .pt(zpx(6.0))
                            .pb(zpx(4.0))
                            .child(label("TOURS", cx)),
                    )
                    .children(rows),
            )
            .focus_trap("quick-settings:trap", &self.focus);
        }
        let toggles = self.toggles(cx);
        let server_rows = self.server_rows(cx);
        let places: Vec<AnyElement> = PLACES.iter().map(|l| self.link(l, false, cx)).collect();
        let help: Vec<AnyElement> = HELP.iter().map(|l| self.link(l, false, cx)).collect();
        let all = self.link(&ALL_SETTINGS, true, cx);
        let stats = {
            let this = cx.entity().downgrade();
            move |_: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |q, cx| {
                    q.set_toggles(|t| t.server_stats = !t.server_stats, cx)
                });
            }
        };
        let auto_update = {
            let this = cx.entity().downgrade();
            move |_: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |q, cx| {
                    q.set_toggles(|t| t.server_auto_update = !t.server_auto_update, cx)
                });
            }
        };
        tracked(
            PANEL,
            bar_panel(cx)
                .id(PANEL)
                .relative()
                .block_mouse_except_scroll()
                .child(self.heading(cx))
                .child(self.appearance_row(cx))
                .when(self.theme(cx) == ThemeMode::Volt, |el| {
                    el.child(self.volt_tone_row(cx))
                })
                .child(toggle_row(
                    "quick-settings:server-stats",
                    "Show server stats in status bar",
                    toggles.server_stats,
                    stats,
                    cx,
                ))
                .children(server_rows)
                .child(toggle_row(
                    "quick-settings:auto-update",
                    "Update server when idle",
                    toggles.server_auto_update,
                    auto_update,
                    cx,
                ))
                .child(divider(cx))
                .children(places)
                .child(divider(cx))
                .child(tracked(
                    "quick-settings:help",
                    div()
                        .relative()
                        .px(zpx(12.0))
                        .pt(zpx(6.0))
                        .pb(zpx(4.0))
                        .child(label("HELP", cx)),
                ))
                .children(help)
                .child(all),
        )
        .focus_trap("quick-settings:trap", &self.focus)
    }
}

impl Render for QuickSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let shown = self.shown(cx);
        // A drop closed it with focus inside.
        if !shown && self.focus.contains_focused(window, cx) {
            let restore = self.restore.take();
            window.defer(cx, move |window, cx| match restore {
                Some(f) => f.focus(window, cx),
                None => window.blur(cx),
            });
        }
        let expanded = self.expanded(cx);
        let mac = cfg!(target_os = "macos");
        let chord = self.settings.read(cx).view().and_then(|s| {
            keymap::command("nav.settings")
                .and_then(|c| keymap::effective_chord(c, &s.keybindings.overrides, mac))
                .map(|c| keymap::format_chord(&c, mac))
        });
        let gear = tracked(
            ID,
            div()
                .id(ID)
                .relative()
                .size(zpx(GEAR))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(zpx(3.0))
                .track_focus(&self.gear)
                .map(|el| {
                    if expanded {
                        el.bg(t.accent_soft).text_color(t.ink)
                    } else {
                        el.text_color(t.ink_dim)
                            .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                            .focus_visible(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    }
                })
                .child(icon(Key::Settings, Size::Md))
                .when(!expanded, |el| {
                    el.tooltip(move |window, cx| {
                        let chord = chord.clone();
                        Tooltip::element(move |_, cx| {
                            let dim = tokens(cx).ink_dim;
                            tracked(
                                "quick-settings:tooltip",
                                div()
                                    .relative()
                                    .flex()
                                    .items_center()
                                    .gap(zpx(8.0))
                                    .child("Settings")
                                    .children(
                                        chord.as_deref().map(|c| chord_hint(c).text_color(dim)),
                                    ),
                            )
                        })
                        .build(window, cx)
                    })
                })
                // The title bar would turn a press that moves into a window drag.
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
        );
        let panel = shown.then(|| {
            let this = cx.entity().downgrade();
            let dismiss = move |window: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |q, cx| q.close(window, cx));
            };
            let panel = self.render_panel(cx);
            end_aligned(ID, Some(zpx(GEAR)), zpx(10.0), panel, dismiss, window, cx)
        });
        let archive = self.archive(cx).map(|archive| {
            let nav = self.nav.clone();
            let dismiss = move |window: &mut Window, cx: &mut App| {
                let _ = nav.update(cx, |n, cx| n.close_overlay(window, cx));
            };
            end_aligned(
                "archive",
                Some(zpx(GEAR)),
                zpx(10.0),
                archive,
                dismiss,
                window,
                cx,
            )
        });
        // Its own `Desktop` scope: focus inside sits outside Navigation's, where ⌘, and Escape bind.
        div()
            .relative()
            .key_context("Desktop")
            .on_action(cx.listener(|this, _: &NavSettings, window, cx| this.toggle(window, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open(window, cx)))
            .on_action(cx.listener(Self::on_dismiss))
            .child(gear)
            .children(panel)
            .children(archive)
    }
}
