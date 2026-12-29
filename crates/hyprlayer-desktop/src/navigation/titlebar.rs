use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Div, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Pixels, Stateful, StatefulInteractiveElement as _, Styled as _, Window,
    canvas, div,
};
use gpui_component::TitleBar;
use gpui_component::tooltip::Tooltip;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::features::hosts::domain::{server_rows, servers_headline};
use crate::features::settings::Section;

use crate::features::lead::phase::DockPhase;
use crate::navigation::{Navigation, Route};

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

#[derive(Clone, Default)]
pub(super) struct TitleRoom {
    actions_left: Rc<Cell<Pixels>>,
    taken: Rc<Cell<Pixels>>,
}

impl Navigation {
    pub fn render_title_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> TitleBar {
        let t = tokens(cx);
        let bar = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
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
            .bg(t.surface)
            .border_b_0()
            .on_close_window(|_, _, cx| crate::features::system::request_quit(cx))
            .child(bar)
            .children(self.render_project_title(cx))
    }

    fn render_project_title(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let path = self.route.project_path()?;
        let (name, picture) = self.sidebar.read(cx).title_project(path, 20.0, t, cx)?;
        let room = self.title_room.clone();
        let measure = canvas(
            move |bar, _, cx| {
                let taken = (bar.right() - room.actions_left.get()).max(gpui::px(0.0));
                if room.taken.replace(taken) != taken {
                    cx.refresh_windows();
                }
            },
            |_, _, _, _| {},
        );
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .child(measure.absolute().inset_0())
                .child(div().flex_1())
                .child(tracked(
                    "titlebar-project",
                    div()
                        .relative()
                        .min_w_0()
                        .mx(zpx(8.0))
                        .max_w(zpx(400.0))
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(picture)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .typed(Type::Ui)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child(name),
                        ),
                ))
                .child(div().flex_1().min_w(self.title_room.taken.get()))
                .into_any_element(),
        )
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
        if self.in_practice(cx) {
            return div().into_any_element();
        }
        let library = (self.route == Route::Library)
            .then(|| crate::features::library::breadcrumb(self, cx))
            .flatten();
        if let Some(crumb) = library {
            return self.render_library_crumbs(crumb, cx);
        }
        if self.settings_section(cx) == Some(Section::Servers) {
            return self.render_servers_crumbs(cx);
        }
        div().into_any_element()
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
            .focus_visible(move |s| s.text_color(t.ink).bg(t.surface_2))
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

    /// `SettingsHeaderMeta` on Servers: their count. The Settings chord is in the gear's tooltip.
    fn settings_meta(&self, cx: &App) -> Option<AnyElement> {
        let t = tokens(cx);
        let hosts =
            (self.settings_section(cx) == Some(Section::Servers)).then(|| self.hosts.read(cx))?;
        let rows = server_rows(&hosts.file, hosts.link(cx).as_ref(), &hosts.checks);
        Some(
            div()
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .child(servers_headline(&rows))
                .into_any_element(),
        )
    }

    fn render_title_actions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.in_practice(cx) {
            let left = self.title_room.actions_left.clone();
            let measure = canvas(
                move |actions, _, _| left.set(actions.left()),
                |_, _, _, _| {},
            );
            return div()
                .relative()
                .flex_none()
                .child(measure.absolute().inset_0())
                .into_any_element();
        }
        let t = tokens(cx);
        let shown = self.route.item().and_then(|id| self.workstream(id, cx));
        let ahead_behind = shown
            .as_ref()
            .map(|w| (w.git.base.ahead, w.git.base.behind))
            .filter(|(ahead, behind)| ahead + behind > 0)
            .map(|(ahead, behind)| {
                let tone = |n: u32, on| if n > 0 { on } else { t.ink_dim.opacity(0.6) };
                div()
                    .relative()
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
                            this.set_lead_panel_hidden(!this.state.lead_panel_hidden, cx);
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
        let left = self.title_room.actions_left.clone();
        let measure = canvas(
            move |actions, _, _| left.set(actions.left()),
            |_, _, _, _| {},
        );
        div()
            .relative()
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .child(measure.absolute().inset_0())
            .children(ahead_behind.map(|counts| tracked("titlebar-ahead-behind", counts)))
            .children(self.settings_meta(cx))
            .child(self.lead_reviews.clone())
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
