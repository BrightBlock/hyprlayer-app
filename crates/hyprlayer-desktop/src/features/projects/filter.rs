use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Div, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::DropdownMenu as _;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{menu_row, sized_menu, tip, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::{Sidebar, row, tree};
use crate::features::dashboard::fleet::Activity;
use crate::state::merge_line::SidebarBadge;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FilterState {
    NeedsYou,
    Error,
    Review,
    Working,
    Merge,
    Background,
}

impl FilterState {
    const BASE: [FilterState; 5] = [
        Self::NeedsYou,
        Self::Error,
        Self::Review,
        Self::Working,
        Self::Background,
    ];

    const WITH_MERGE: [FilterState; 6] = [
        Self::NeedsYou,
        Self::Error,
        Self::Review,
        Self::Working,
        Self::Merge,
        Self::Background,
    ];

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::NeedsYou => "needs-you",
            Self::Error => "error",
            Self::Review => "review",
            Self::Working => "working",
            Self::Merge => "merge",
            Self::Background => "background",
        }
    }

    fn matches(self, badge: SidebarBadge) -> bool {
        matches!(
            (self, badge),
            (Self::NeedsYou, SidebarBadge::NeedsYou)
                | (Self::Error, SidebarBadge::Failed)
                | (Self::Review, SidebarBadge::Finished)
                | (Self::Working, SidebarBadge::Working)
                | (Self::Merge, SidebarBadge::Merge(_))
                | (Self::Background, SidebarBadge::Background)
        )
    }

    fn tone(self, t: Tokens) -> row::Tone {
        match self {
            Self::NeedsYou => row::tone(Activity::NeedsYou, t),
            Self::Error => row::tone(Activity::Error, t),
            Self::Review => row::tone(Activity::Review, t),
            Self::Working => row::tone(Activity::Working, t),
            Self::Merge => row::merge_tone(t),
            Self::Background => row::tone(Activity::Background, t),
        }
    }

    fn chip(self, t: Tokens) -> Div {
        let row::Tone { word, ink, fill } = self.tone(t);
        row::tag(word, ink, fill)
    }
}

pub(super) struct Filter {
    project: String,
    state: FilterState,
}

pub(super) fn nothing(state: FilterState) -> &'static str {
    match state {
        FilterState::NeedsYou => "No workstreams need you.",
        FilterState::Error => "No workstreams have failed.",
        FilterState::Review => "No workstreams have finished.",
        FilterState::Working => "No workstreams are working.",
        FilterState::Merge => "No workstreams are in the merge queue.",
        FilterState::Background => "No workstreams are running in the background.",
    }
}

impl Sidebar {
    pub(super) fn filter_for(&self, project: &str) -> Option<FilterState> {
        self.filter
            .as_ref()
            .filter(|f| f.project == project)
            .map(|f| f.state)
    }

    pub(super) fn leave_filtered_project(&mut self, next: Option<&str>) {
        self.filter = (self.filter.take()).filter(|f| next.is_none_or(|next| f.project == next));
    }

    pub(super) fn matches(&self, w: &WorkstreamView, state: FilterState, cx: &App) -> bool {
        !self.props.archiving.contains(&w.item.id)
            && self
                .badge(&w.item.project_path, &w.item.id, cx)
                .is_some_and(|b| state.matches(b))
    }

    fn toggle_filter(&mut self, project: &str, state: FilterState, cx: &mut Context<Self>) {
        self.filter = (self.filter_for(project) != Some(state)).then(|| Filter {
            project: project.to_string(),
            state,
        });
        cx.notify();
    }

    fn count(&self, project: &str, state: Option<FilterState>, cx: &App) -> usize {
        let lead = self.lead_for(project, cx).and_then(|l| l.workstream_id);
        let all = self.services.workstreams.read(cx).last();
        tree(project, all.map_or(&[], Vec::as_slice), lead.as_deref())
            .into_iter()
            .filter(|(_, w)| state.is_none_or(|state| self.matches(w, state, cx)))
            .count()
    }

    pub(super) fn filter_button(&self, project: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let tone = self.filter_for(project).map(|state| state.tone(t));
        let merge_enabled = self.services.merge_lines.read(cx).enabled(cx);
        let states: &'static [FilterState] = if merge_enabled {
            &FilterState::WITH_MERGE
        } else {
            &FilterState::BASE
        };
        let (sidebar, project) = (cx.weak_entity(), project.to_string());
        let button = Button::new("projects-filter")
            .ghost()
            .size(zpx(28.0))
            .p_0()
            .rounded(gpui::px(6.0))
            .text_color(tone.map_or(t.ink_dim, |tone| tone.ink))
            .tooltip("Filter workstreams")
            .child(icon(Key::Filter, Size::Md))
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, window, _| {
                states.iter().fold(sized_menu(menu, window), |menu, state| {
                    let (state, picked, path) = (*state, sidebar.clone(), project.clone());
                    menu.item(
                        menu_row(
                            format!("menu:filter:{}", state.as_str()),
                            state_row(sidebar.clone(), project.clone(), state),
                        )
                        .on_click(move |_, _, cx| {
                            let _ = picked.update(cx, |s, cx| s.toggle_filter(&path, state, cx));
                        }),
                    )
                })
            });
        tracked(
            "projects-filter",
            div()
                .relative()
                .flex_none()
                .rounded(zpx(6.0))
                .when_some(tone, |el, tone| el.bg(tone.fill))
                .child(button),
        )
        .into_any_element()
    }

    pub(super) fn filter_bar(&self, project: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.filter_for(project)?;
        let total = Some(self.count(project, None, cx)).filter(|total| *total > 0)?;
        let shown = self.count(project, Some(state), cx);
        let t = tokens(cx);
        let path = project.to_string();
        let clear = tracked(
            "projects-filter-clear",
            div()
                .id("projects-filter-clear")
                .relative()
                .flex_none()
                .size(zpx(24.0))
                .rounded(zpx(3.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(t.ink_dim)
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .tooltip(tip("Clear filter"))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_filter(&path, state, cx)))
                .child(icon(Key::Close, Size::Sm)),
        );
        let bar = div()
            .relative()
            .flex_none()
            .h(zpx(32.0))
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .pl(zpx(16.0))
            .pr(zpx(12.0))
            .border_b_1()
            .border_color(t.edge)
            .child(state.chip(t))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(format!("{shown} of {total}")),
            )
            .child(clear);
        Some(tracked("projects-filter-bar", bar).into_any_element())
    }
}

fn state_row(
    sidebar: WeakEntity<Sidebar>,
    project: String,
    state: FilterState,
) -> impl Fn(&App) -> AnyElement + 'static {
    move |cx| {
        let t: Tokens = tokens(cx);
        let (on, count) = sidebar.upgrade().map_or((false, 0), |s| {
            let s = s.read(cx);
            (
                s.filter_for(&project) == Some(state),
                s.count(&project, Some(state), cx),
            )
        });
        div()
            .w_full()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .child(
                div()
                    .flex_none()
                    .size(zpx(14.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(on, |el| el.child(icon(Key::Check, Size::Xs))),
            )
            .child(state.chip(t))
            .child(div().flex_1())
            .child(
                div()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(SharedString::from(count.to_string())),
            )
            .into_any_element()
    }
}
