use std::sync::Arc;

use gpui::{
    AnyElement, App, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, WeakEntity, div,
};
use hyprlayer_ui::blank::{self, Blank};
use hyprlayer_ui::button;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::Tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::model::FirstRun;
use super::{Dashboard, Go, Mode, add_project, kbd, on_click, open_onboarding};
use crate::navigation::Navigation;
use crate::navigation::SettingsSection as Section;

impl Dashboard {
    pub(super) fn first_run(&self, f: &FirstRun, t: Tokens, cx: &App) -> AnyElement {
        let nav = &self.nav;
        let open: Go = Arc::new(|n, window, cx| add_project(n, Mode::Disk, None, window, cx));
        let clone: Go = Arc::new(|n, window, cx| add_project(n, Mode::Clone, None, window, cx));
        let servers: Go = Arc::new(|n, _, cx| n.open_settings(Section::Servers, None, cx));
        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(10.0))
            .child(cta(
                "firstrun:open",
                "Open a project",
                Key::FolderOpen,
                true,
                t,
                nav,
                open,
                cx,
            ))
            .child(cta(
                "firstrun:clone",
                "Clone a repository",
                Key::Branch,
                false,
                t,
                nav,
                clone,
                cx,
            ))
            .child(cta(
                "firstrun:connect",
                "Connect a server",
                Key::Server,
                false,
                t,
                nav,
                servers,
                cx,
            ));
        let items: Vec<AnyElement> = [(&f.open_chord, "open"), (&f.settings_chord, "settings")]
            .into_iter()
            .filter_map(|(chord, what)| {
                chord.clone().map(|c| {
                    div()
                        .flex()
                        .items_center()
                        .child(kbd(c, t))
                        .child(format!(" {what}"))
                        .into_any_element()
                })
            })
            .collect();
        let mut hint = div()
            .mt(zpx(26.0))
            .flex()
            .items_center()
            .typed(Type::Ui)
            .text_color(t.ink_dim);
        for (i, item) in items.into_iter().enumerate() {
            if i > 0 {
                hint = hint.child(" · ");
            }
            hint = hint.child(item);
        }
        let finish = f.finish_setup.then(|| {
            let label = super::model::finish_setup_label(&f.setup_steps);
            let el = div()
                .id("firstrun:finish-setup")
                .relative()
                .self_start()
                .mt(zpx(24.0))
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.text_color(t.ink).underline())
                .child(label)
                .child(icon(Key::ArrowRight, Size::Xs));
            let go: Go = Arc::new(|n, _, cx| open_onboarding(n, cx));
            tracked("firstrun:finish-setup", on_click(el, nav, go))
        });
        let copy = div()
            .relative()
            .flex()
            .flex_col()
            .child(tracked(
                "firstrun:version",
                div()
                    .relative()
                    .mb(zpx(22.0))
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink_dim)
                    .child(f.version.clone()),
            ))
            .child(tracked(
                "firstrun:title",
                div()
                    .relative()
                    .mb(zpx(18.0))
                    .typed(Type::Display)
                    .text_color(t.ink)
                    .child(div().child("Nothing"))
                    .child(div().child("running yet.")),
            ))
            .child(tracked(
                "firstrun:lede",
                div()
                    .relative()
                    .mb(zpx(30.0))
                    .max_w(zpx(500.0))
                    .typed(Type::BodyLg)
                    .text_color(t.ink_dim)
                    .child(
                        "Point Hyprlayer at a repository and it opens a worktree, a chat and a \
                         terminal for every piece of work you start.",
                    ),
            ))
            .child(actions)
            .child(tracked("firstrun:hint", hint.relative()))
            .children(finish);
        let page = div().id("firstrun").relative().size_full().child(
            Blank::new(
                "firstrun-page",
                blank::TRAIN,
                tracked("firstrun:copy", copy),
            )
            .width(536.0),
        );
        tracked("firstrun", page).into_any_element()
    }
}

/// `BlankState`'s 38px call to action: the filled primary, or the ghost on `panel/70`.
#[allow(clippy::too_many_arguments)]
fn cta(
    id: &'static str,
    label: &'static str,
    key: Key,
    primary: bool,
    t: Tokens,
    nav: &WeakEntity<Navigation>,
    go: Go,
    cx: &App,
) -> AnyElement {
    if primary {
        let el = button::cta(id, true, cx)
            .child(icon(key, Size::Sm))
            .child(label);
        return tracked(id, on_click(el, nav, go)).into_any_element();
    }
    let el = div()
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(8.0))
        .h(zpx(38.0))
        .px(zpx(15.0))
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel.opacity(0.7))
        .typed(Type::Body)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.ink_2)
        .cursor_pointer()
        .tab_index(0)
        .focus_visible(move |s| s.bg(t.edge.opacity(0.6)))
        .hover(move |s| s.bg(t.edge.opacity(0.6)))
        .child(icon(key, Size::Sm))
        .child(label);
    tracked(id, on_click(el, nav, go)).into_any_element()
}
