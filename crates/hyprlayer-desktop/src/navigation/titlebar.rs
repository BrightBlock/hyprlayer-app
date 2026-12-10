//! The title bar (`Root.tsx`'s header): the sidebar toggle, the breadcrumb and the right cluster.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Context, Div, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Pixels, Stateful, StatefulInteractiveElement as _,
    Styled as _, Window,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::TitleBar;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{chord_hint, Type, Typed as _};

use crate::features::hosts::domain::{server_rows, servers_headline};
use crate::features::settings::Section;
use crate::keymap::{command, effective_chord, format_chord};

use crate::features::lead::phase::DockPhase;
use crate::navigation::{Navigation, Route};
use crate::tabs::tree::SESSION;

/// Tauri's `titlebarInsetLights`: the traffic lights keep their screen inset while the page zooms.
/// gpui::px, so zoomable-px.mjs leaves these screen pixels alone.
pub(crate) fn left_inset(zoom: f32, window: &Window) -> Pixels {
    match (cfg!(target_os = "macos"), window.is_fullscreen()) {
        (true, false) => gpui::px(18.0 * zoom + 74.0),
        // gpui-component pads a full-screen bar by 12 itself.
        (true, true) => gpui::px(0.0),
        _ => gpui::px(12.0 * zoom),
    }
}

/// A title bar control; it takes the press, so a click never starts a window move.
fn control(id: &'static str, t: Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .flex_none()
        .size(zpx(28.0))
        .rounded(zpx(6.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(t.ink_dim)
        .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

/// `isAgentTab`: chat sessions and terminal agents (adopted ones attach), not shells or viewers.
fn is_agent(kind: &str, key: Option<&str>) -> bool {
    kind == SESSION
        || (kind == crate::features::terminal::TERMINAL
            && key.is_some_and(|k| k.starts_with("agent:") || k.starts_with("attach@")))
}

impl Navigation {
    pub fn render_title_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> TitleBar {
        let t = tokens(cx);
        let toggle = tracked(
            "titlebar-sidebar",
            control("titlebar-sidebar", t)
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.route != Route::Settings {
                        this.toggle_project_sidebar(cx);
                    }
                }))
                .child(icon(Key::Sidebar, Size::Md)),
        );
        // Off macOS the cluster leads with the mark (`Root.tsx`'s `HEADER_MARK`).
        let mark = (!cfg!(target_os = "macos")).then(|| {
            div()
                .flex_none()
                .size(zpx(28.0))
                .flex()
                .items_center()
                .justify_center()
                .child(hyprlayer_ui::brand::hyprlayer_mark(
                    zpx(21.0),
                    t.accent,
                    false,
                ))
        });
        let bar = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .children(mark)
                    .child(toggle),
            )
            .child(div().flex_none().w(zpx(12.0)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(zpx(16.0))
                    .pr(zpx(if cfg!(target_os = "macos") { 12.0 } else { 4.0 }))
                    .child(self.render_breadcrumb(cx))
                    .child(self.render_title_actions(cx)),
            );
        TitleBar::new()
            .h(zpx(40.0))
            .pl(left_inset(self.appearance.zoom_factor(), window))
            .bg(t.panel)
            .border_color(t.edge)
            .on_close_window(|_, _, cx| crate::features::system::request_quit(cx))
            .child(bar)
    }

    fn agent_count(&self, workstream: &str) -> usize {
        self.state.tabs.get(workstream).map_or(0, |tabs| {
            tabs.tabs
                .iter()
                .filter(|tab| is_agent(&tab.spec.kind, tab.spec.key.as_deref()))
                .count()
        })
    }

    /// `Root.tsx`'s Library crumb: `‹ project › Library › <box> › <doc>`, each pair chevroned.
    fn render_library_crumbs(
        &mut self,
        crumb: crate::features::library::Breadcrumb,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let chevron = move || {
            div()
                .flex_none()
                .text_color(t.ink_dim)
                .child(icon(Key::ChevronRight, Size::Md))
                .into_any_element()
        };
        let back = crumb.back.map(|(path, label)| {
            tracked(
                "breadcrumb-back",
                div()
                    .id("breadcrumb-back")
                    .relative()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(zpx(2.0))
                    .cursor_pointer()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink_dim)
                    .hover(move |s| s.text_color(t.ink))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |this, _, _, cx| this.go(Route::project(&path), cx)))
                    .child(icon(Key::ChevronLeft, Size::Md))
                    .child(div().max_w(zpx(160.0)).truncate().child(label)),
            )
            .into_any_element()
        });
        let label = tracked(
            "breadcrumb-library",
            div()
                .relative()
                .flex_none()
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink)
                .child("Library"),
        )
        .into_any_element();
        // The box drops the open doc, as `navigate({ search: { doc: undefined } })` does. The
        // page writes the shell's memory back when it does, so this takes `App`, not a listener.
        let page = self.library.page.clone();
        let boxed = tracked(
            "breadcrumb-box",
            div()
                .id("breadcrumb-box")
                .relative()
                .flex_none()
                .cursor_pointer()
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink)
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_, window, cx| {
                    if let Some(page) = &page {
                        page.update(cx, |p, cx| p.select(None, window, cx));
                    }
                })
                .child(crumb.boxed),
        )
        .into_any_element();
        let doc = crumb.doc.map(|title| {
            tracked(
                "breadcrumb-doc",
                div()
                    .relative()
                    .truncate()
                    .text_color(t.ink_dim)
                    .child(title),
            )
            .into_any_element()
        });
        let crumbs = [back, Some(label), Some(boxed), doc].into_iter().flatten();
        div()
            .min_w_0()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .typed(Type::Body)
            .children(
                crumbs
                    .enumerate()
                    .flat_map(|(at, el)| (at > 0).then(chevron).into_iter().chain([el])),
            )
            .into_any_element()
    }

    fn render_breadcrumb(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let library = (self.route == Route::Library)
            .then(|| crate::features::library::breadcrumb(self, cx))
            .flatten();
        if let Some(crumb) = library {
            return self.render_library_crumbs(crumb, cx);
        }
        if self.settings_section(cx) == Some(Section::Servers) {
            return self.render_servers_crumbs(cx);
        }
        let crumbs = div()
            .min_w_0()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .typed(Type::Body);
        let Route::Project { path, item } = self.route.clone() else {
            let section = match self.route {
                Route::Library => "Library",
                Route::Workshop => "Workshop",
                Route::Settings => "Settings",
                _ => "Home",
            };
            return crumbs
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(section),
                )
                .into_any_element();
        };
        let project = self
            .project(&path, cx)
            .map(|p| p.mapped_name)
            .unwrap_or_default();
        let crumb = match &item {
            Some(id) => self
                .workstream(id, cx)
                .map_or_else(|| "Workstreams".to_string(), |w| w.item.title),
            None => "Pipeline".to_string(),
        };
        let agents = item.as_deref().map_or(0, |id| self.agent_count(id));
        crumbs
            .child(tracked(
                "breadcrumb-project",
                div()
                    .id("breadcrumb-project")
                    .relative()
                    .truncate()
                    .cursor_pointer()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |this, _, _, cx| this.go(Route::project(&path), cx)))
                    .child(project),
            ))
            .child(
                div()
                    .flex_none()
                    .text_color(t.ink_dim)
                    .child(icon(Key::ChevronRight, Size::Md)),
            )
            .child(tracked(
                "breadcrumb-title",
                div()
                    .relative()
                    .truncate()
                    .text_color(t.ink_dim)
                    .child(crumb),
            ))
            .when(agents > 0, |el| {
                el.child(tracked(
                    "breadcrumb-agents",
                    div()
                        .relative()
                        .flex_none()
                        .typed(Type::Meta)
                        .text_color(t.ink_4)
                        .child(match agents {
                            1 => "1 agent".to_string(),
                            n => format!("{n} agents"),
                        }),
                ))
            })
            .into_any_element()
    }

    fn settings_section(&self, cx: &App) -> Option<Section> {
        (self.route == Route::Settings)
            .then(|| self.settings_view.as_ref().map(|p| p.read(cx).section))
            .flatten()
    }

    /// `SettingsCrumb`: Servers gets a way back to General.
    fn render_servers_crumbs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let back = div()
            .id("settings-crumb-back")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(2.0))
            .cursor_pointer()
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.ink_dim)
            .hover(move |s| s.text_color(t.ink))
            .tab_index(0)
            .focus_visible(move |s| s.text_color(t.ink).bg(t.panel_2))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(|this, _, _, cx| this.open_settings(Section::General, None, cx)))
            .child(icon(Key::ChevronLeft, Size::Sm))
            .child("Settings");
        div()
            .min_w_0()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .typed(Type::Body)
            .child(tracked("settings-crumb-back", back))
            .child(div().text_color(t.ink_4).child("/"))
            .child(
                div()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child("Servers"),
            )
            .into_any_element()
    }

    /// `SettingsHeaderMeta`: the Settings chord, or on Servers their count.
    fn settings_meta(&self, cx: &App) -> Option<AnyElement> {
        let t = tokens(cx);
        let section = self.settings_section(cx)?;
        if section == Section::Servers {
            let hosts = self.hosts.read(cx);
            let rows = server_rows(&hosts.file, hosts.link(cx).as_ref(), &hosts.checks);
            return Some(
                div()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(servers_headline(&rows))
                    .into_any_element(),
            );
        }
        let overrides = self
            .services
            .settings
            .read(cx)
            .view()?
            .keybindings
            .overrides;
        let mac = cfg!(target_os = "macos");
        command("nav.settings")
            .and_then(|c| effective_chord(c, &overrides, mac))
            .map(|c| {
                chord_hint(&format_chord(&c, mac))
                    .text_color(t.ink_dim)
                    .into_any_element()
            })
    }

    fn render_title_actions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let shown = self.route.item().and_then(|id| self.workstream(id, cx));
        let ahead_behind = shown
            .as_ref()
            .map(|w| (w.git.base.ahead, w.git.base.behind))
            .filter(|(ahead, behind)| ahead + behind > 0)
            .map(|(ahead, behind)| {
                let tone = |n: u32, on| if n > 0 { on } else { t.ink_dim.opacity(0.6) };
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .px(zpx(4.0))
                    .typed(Type::Meta)
                    .tabular()
                    .child(
                        div()
                            .text_color(tone(ahead, t.accent))
                            .child(format!("↑{ahead}")),
                    )
                    .child(
                        div()
                            .text_color(tone(behind, t.warn_ink))
                            .child(format!("↓{behind}")),
                    )
            });
        let lead_toggle = match &self.route {
            // `LeadDockSplit` registers the toggle, so it shows only while the dock is expanded.
            Route::Project { path, item: None }
                if self.lead_for(path, cx).is_some()
                    && self.lead_dock.read(cx).phase() != DockPhase::Closed =>
            {
                Some(tracked(
                    "titlebar-panel",
                    control("titlebar-panel", t)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.lead_panel_hidden = !this.state.lead_panel_hidden;
                            this.save();
                            let dock_props = this.lead_dock_props();
                            this.lead_dock.update(cx, |d, cx| d.sync(dock_props, cx));
                            cx.notify();
                        }))
                        .child(icon(Key::Panels, Size::Md)),
                ))
            }
            _ => None,
        };
        let shown_label = match self.state.changes_hidden {
            true => "Show changes sidebar",
            false => "Hide changes sidebar",
        };
        let changes_toggle =
            matches!(self.route, Route::Project { item: Some(_), .. }).then(|| {
                tracked(
                    "titlebar-changes",
                    control("titlebar-changes", t)
                        .tooltip(move |window, cx| Tooltip::new(shown_label).build(window, cx))
                        .on_click(cx.listener(|this, _, window, cx| {
                            crate::features::changes::toggle(this, window, cx)
                        }))
                        .child(icon(Key::Panels, Size::Md)),
                )
            });
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .children(ahead_behind)
            .children(self.settings_meta(cx))
            .child(self.open_in.clone())
            // "View on GitHub" and `LibrarySyncButton`, ahead of the gear as in `Root.tsx`.
            .children(crate::features::library::title_actions(self, cx))
            .child(self.quick_settings.clone())
            .children(lead_toggle)
            .children(changes_toggle)
            // `toggleDocRail`, after the changes toggle as in `Root.tsx`.
            .children(crate::features::library::rail_toggle(self, cx))
            // `mx-0.5 h-4 w-px shrink-0 bg-edge`, then the account button, last as in Root.tsx.
            .child(
                div()
                    .flex_none()
                    .mx(zpx(2.0))
                    .h(zpx(16.0))
                    .w(zpx(1.0))
                    .bg(t.edge),
            )
            .child(self.account.clone())
            .into_any_element()
    }
}
