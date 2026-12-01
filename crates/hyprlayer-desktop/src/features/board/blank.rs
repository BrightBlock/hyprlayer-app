//! `NoWorktreeBlank` on `BlankState` and `BlankArt`: the board of a project with no workstream.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, linear_color_stop, linear_gradient, relative, svg, AnyElement, App, Context, Div,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Rgba, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Window,
};
use hyprlayer_models::ProjectSource;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::keymap::{self, COMMANDS};
use crate::navigation::Navigation;

const SESSION_ART: &[u8] = include_bytes!("../../../../../src/assets/art/session.svg");
const MAC: bool = cfg!(target_os = "macos");

/// What the blank state says, by project kind and archive count.
struct Blank {
    folder: bool,
    archived: usize,
}

impl Blank {
    fn title(&self) -> [&'static str; 2] {
        [
            "Start the",
            if self.folder {
                "first session."
            } else {
                "first branch."
            },
        ]
    }

    fn lede(&self) -> &'static str {
        if self.folder {
            "Every session is its own conversation in this folder."
        } else {
            "Every piece of work gets its own worktree, so two agents never fight over the same files."
        }
    }

    fn action(&self) -> &'static str {
        if self.folder {
            "New session"
        } else {
            "New worktree"
        }
    }

    /// `plural(archivedCount, "archived worktree")`, never for a folder.
    fn archived_hint(&self) -> Option<String> {
        (!self.folder && self.archived > 0).then(|| {
            let s = if self.archived == 1 { "" } else { "s" };
            format!("{} archived worktree{s} can be restored", self.archived)
        })
    }
}

/// `color-mix(in srgb, a p%, b)`.
fn mix(a: Hsla, b: Hsla, p: f32) -> Hsla {
    let (a, b) = (Rgba::from(a), Rgba::from(b));
    let m = |x: f32, y: f32| x * p + y * (1.0 - p);
    Rgba {
        r: m(a.r, b.r),
        g: m(a.g, b.g),
        b: m(a.b, b.b),
        a: 1.0,
    }
    .into()
}

/// `BlankArt fade="pane"`: the art tinted toward the surface, under a left-to-right fade.
fn art(t: Tokens) -> Div {
    // GPUI gradients take two stops, so the pane fade's three are three bands.
    let band = |left: f32, width: f32, from: Hsla, to: Hsla| {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(relative(left))
            .w(relative(width))
            .bg(linear_gradient(
                90.0,
                linear_color_stop(from, 0.0),
                linear_color_stop(to, 1.0),
            ))
    };
    let (solid, faded, clear) = (t.surface, t.surface.opacity(0.72), t.surface.opacity(0.0));
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .child(tracked(
            "board-blank-art",
            div()
                .absolute()
                .left_0()
                .bottom_0()
                .w_full()
                .aspect_ratio(1440.0 / 940.0)
                .child(
                    svg()
                        .size_full()
                        .data(SESSION_ART)
                        .text_color(mix(t.ink, t.surface, 0.88)),
                ),
        ))
        .child(band(0.0, 0.12, solid, solid))
        .child(band(0.12, 0.34, solid, faded))
        .child(band(0.46, 0.32, faded, clear))
}

/// `Button` at `BLANK_CTA`'s 38px, semibold, led by an optional glyph.
fn cta(id: &'static str, label: &'static str, lead: Option<Key>) -> Stateful<Div> {
    tracked(
        id,
        div()
            .id(id)
            .relative()
            .h(zpx(38.0))
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(8.0))
            .rounded(zpx(3.0))
            .border_1()
            .cursor_pointer()
            .typed(Type::Body)
            .font_weight(FontWeight::SEMIBOLD)
            .children(lead.map(|k| icon(k, Size::Sm)))
            .child(label),
    )
}

/// `Kbd`'s chip.
fn kbd(chord: String, t: Tokens) -> Div {
    tracked(
        "board-blank-kbd",
        div()
            .relative()
            .flex()
            .items_center()
            .px(zpx(6.0))
            .py(zpx(2.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel.opacity(0.7))
            .typed(Type::Meta)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.ink_dim)
            // `ChordHint`'s 0.14em tracking on macOS; GPUI has no letter spacing, so each glyph keeps its own.
            .map(|el| {
                if MAC {
                    el.children(chord.chars().map(|c| {
                        div()
                            .mr(zpx(Type::Meta.spec().size * 0.14))
                            .child(c.to_string())
                    }))
                } else {
                    el.child(chord)
                }
            }),
    )
}

impl Navigation {
    fn blank(&self, project: &str, cx: &App) -> Blank {
        let archived = self.archived.read(cx).last().map_or(0, |a| {
            a.iter().filter(|a| a.item.project_path == project).count()
        });
        Blank {
            // `!isGitProject`: an unknown project reads as a folder.
            folder: self
                .project(project, cx)
                .is_none_or(|p| p.source == ProjectSource::Folder),
            archived,
        }
    }

    /// `useChord("ws.new")`: the effective chord, or none when unbound.
    fn new_chord(&self, cx: &App) -> Option<String> {
        let overrides = self
            .services
            .settings
            .read(cx)
            .view()
            .map(|s| s.keybindings.overrides)
            .unwrap_or_default();
        COMMANDS
            .iter()
            .find(|c| c.id == "ws.new")
            .and_then(|c| keymap::effective_chord(c, &overrides, MAC))
            .map(|c| keymap::format_chord(&c, MAC))
    }

    pub(super) fn render_blank(
        &mut self,
        project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let blank = self.blank(project, cx);
        let chord = self.new_chord(cx);
        let hint = (chord.is_some() || blank.archived_hint().is_some()).then(|| {
            let what = if blank.folder {
                "new session"
            } else {
                "new worktree"
            };
            let tail = match (&chord, blank.archived_hint()) {
                (Some(_), Some(a)) => format!(" {what} · {a}"),
                (Some(_), None) => format!(" {what}"),
                (None, Some(a)) => a,
                (None, None) => String::new(),
            };
            tracked(
                "board-blank-hint",
                div()
                    .relative()
                    .mt(zpx(26.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .children(chord.clone().map(|c| kbd(c, t)))
                    .child(SharedString::from(tail)),
            )
        });
        let lead = (!blank.folder).then_some(Key::Branch);
        let new = cta("board-blank-new", blank.action(), lead)
            .px(zpx(16.0))
            .border_color(t.accent)
            .bg(t.accent)
            .text_color(t.accent_ink)
            .hover(move |s| s.bg(t.accent_hover))
            .on_click(cx.listener(|this, _, window, cx| this.new_workstream(window, cx)));
        let restore = (blank.archived > 0).then(|| {
            cta("board-blank-restore", "Restore an archived one", None)
                .px(zpx(15.0))
                .border_color(t.edge)
                .bg(t.panel.opacity(0.7))
                .text_color(t.ink_2)
                .hover(move |s| s.bg(t.edge.opacity(0.6)))
                .on_click(cx.listener(|this, _, window, cx| this.open_archive(window, cx)))
        });
        let [first, second] = blank.title();
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(t.surface)
            .child(tracked(
                "board-blank",
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .child(art(t))
                    .child(
                        div()
                            .relative()
                            .mx_auto()
                            .max_w(zpx(680.0))
                            .px(zpx(40.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .text_center()
                            .child(tracked(
                                "board-blank-title",
                                div()
                                    .relative()
                                    .w_full()
                                    .mb(zpx(18.0))
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .typed(Type::Display)
                                    .text_color(t.ink)
                                    .child(first)
                                    .child(second),
                            ))
                            .child(tracked(
                                "board-blank-lede",
                                div()
                                    .relative()
                                    .mb(zpx(30.0))
                                    .max_w(zpx(520.0))
                                    .typed(Type::BodyLg)
                                    .text_color(t.ink_dim)
                                    .child(blank.lede()),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(zpx(10.0))
                                    .child(new)
                                    .children(restore),
                            )
                            .children(hint),
                    ),
            ))
            .children(self.render_lead_dock(project, window, cx))
            .into_any_element()
    }

    pub(super) fn blank_dump(&self, project: &str, cx: &App) -> Value {
        let blank = self.blank(project, cx);
        json!({
            "title": blank.title().join(" "),
            "action": blank.action(),
            "archived": blank.archived_hint(),
        })
    }
}
