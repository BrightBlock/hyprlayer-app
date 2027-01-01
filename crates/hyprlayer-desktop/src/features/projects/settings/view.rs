//! `ProjectSettingsDialog`'s markup: the seamed header, the section list, and the selected section.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Div, ElementId, Entity, FocusHandle, Focusable as _, FontWeight,
    HighlightStyle, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, StyledText, Window, div,
};
use gpui_component::WindowExt as _;
use hyprlayer_core::pr::MergeMethod;
use hyprlayer_core::runtime::projects::{BackendHealthCheck, HealthStatus, ProjectInspection};
use hyprlayer_models::Harness;
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::input::{Input, InputState};
use hyprlayer_ui::rows;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::{anchor, tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::{ProjectSettings, ScriptSlot, script};
use crate::error::UiError;
use crate::features::lead::harness::{lead_harnesses, parse_lead_harness};
use crate::features::settings::branch_types::row_button;

struct Row {
    kind: ScriptSlot,
    name: &'static str,
    trigger: &'static str,
    icon: Key,
    tone: Tone,
    pill: &'static str,
    pill_icon: Option<Key>,
    placeholder: &'static str,
    runs_in: &'static str,
}

const ROWS: [Row; 4] = [
    Row {
        kind: ScriptSlot::Setup,
        name: "Setup",
        trigger: "Runs once when a workstream is created.",
        icon: Key::Tool,
        tone: Tone::Dim,
        pill: "On create",
        pill_icon: None,
        placeholder: "# install deps & prepare the worktree\nnpm install",
        runs_in: "Runs in the workstream shell",
    },
    Row {
        kind: ScriptSlot::Run,
        name: "Run",
        trigger: "Runs when you press ▶, and stops when you press it again.",
        icon: Key::Run,
        tone: Tone::Accent,
        pill: "On press",
        pill_icon: Some(Key::Run),
        placeholder: "# start the dev server for this agent\nnpm run dev -- --port $HL_PORT",
        runs_in: "Runs in the workstream shell",
    },
    Row {
        kind: ScriptSlot::Archive,
        name: "Archive",
        trigger: "Runs before a workstream is archived.",
        icon: Key::Archive,
        tone: Tone::Dim,
        pill: "Before archive",
        pill_icon: None,
        placeholder: "# tear down resources before archiving\ndocker compose down",
        runs_in: "Runs in the workstream shell",
    },
    Row {
        kind: ScriptSlot::Check,
        name: "Check",
        trigger: "Runs before a pull request merges.",
        icon: Key::Check,
        tone: Tone::Dim,
        pill: "Before merge",
        pill_icon: None,
        placeholder: "# test the combined tree before merging\ncargo test",
        runs_in: "Runs in the server's combined checkout",
    },
];

fn row(kind: ScriptSlot) -> &'static Row {
    ROWS.iter()
        .find(|r| r.kind == kind)
        .expect("a row per script kind")
}

pub(super) fn placeholder(kind: ScriptSlot) -> &'static str {
    row(kind).placeholder
}

pub(super) fn heading(detail: Option<&ProjectInspection>) -> String {
    detail.map_or_else(
        || "Project settings".into(),
        |d| format!("Project settings: {}", d.project.mapped_name),
    )
}

pub(super) fn storage_label(detail: &ProjectInspection) -> String {
    detail
        .storage
        .as_ref()
        .map_or_else(|| "local folder".into(), |s| s.backend.clone())
}

pub(super) fn status_label(status: HealthStatus) -> &'static str {
    match status {
        HealthStatus::Pass => "pass",
        HealthStatus::Fail => "fail",
    }
}

/// `SectionHeading`.
pub(super) fn section_heading(text: &str, cx: &App) -> Div {
    div()
        .typed(Type::Label)
        .text_color(tokens(cx).ink_dim)
        .child(text.to_uppercase())
}

/// `SettingsSection`, alone in the body.
pub(super) fn section(id: &str) -> Div {
    tracked(
        id.to_string(),
        div().relative().flex_none().flex().flex_col().px(zpx(16.0)),
    )
}

/// The card copy under a heading: `mb-3 mt-1.5 max-w-xl text-ui leading-prose`.
pub(super) fn card_copy(text: impl IntoElement, cx: &App) -> Div {
    div()
        .mt(zpx(6.0))
        .mb(zpx(12.0))
        .max_w(zpx(576.0))
        .typed(Type::Ui)
        .line_height(gpui::relative(1.65))
        .text_color(tokens(cx).ink_dim)
        .child(text)
}

fn spinner(size: Size, cx: &App) -> Div {
    div()
        .flex_none()
        .text_color(tokens(cx).ink_dim)
        .child(icon(Key::Loading, size))
}

/// `TextInput` at its default `py-1.5`.
fn text_input(state: &Entity<InputState>, disabled: bool, window: &Window, cx: &App) -> Input {
    let body = Type::Body.spec();
    let input = hyprlayer_ui::field::input(state, window, cx).disabled(disabled);
    <Input as gpui::Styled>::h(input, zpx(body.size * body.line_height + 14.0))
}

/// `Badge` with a leading glyph.
fn pill(label: &str, glyph: Option<Key>, tone: Tone, cx: &App) -> Div {
    let t = tokens(cx);
    let (bg, ink) = match tone {
        Tone::Accent => (t.panel_2, t.ink),
        _ => (t.edge.opacity(0.6), t.ink_dim),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(4.0))
        .px(zpx(6.0))
        .py(zpx(2.0))
        .rounded(zpx(3.0))
        .when(tone == Tone::Accent, |el| {
            el.border_1().border_color(t.edge)
        })
        .bg(bg)
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .children(glyph.map(|k| icon(k, Size::Xs)))
        .child(label.to_string())
}

/// One entry of the section list, and the one section the body shows when it is selected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Page {
    #[default]
    Scripts,
    Merge,
    Lead,
    Files,
    Branches,
    Icon,
    Health,
}

impl Page {
    pub fn id(self) -> &'static str {
        match self {
            Page::Lead => "lead",
            Page::Merge => "merge",
            Page::Files => "files",
            Page::Branches => "branches",
            Page::Icon => "icon",
            Page::Scripts => "scripts",
            Page::Health => "health",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Page::Lead => "Lead Engineer",
            Page::Merge => "Merge",
            Page::Files => "Worktree files",
            Page::Branches => "Branch types",
            Page::Icon => "Icon",
            Page::Scripts => "Scripts",
            Page::Health => "Backend health",
        }
    }
}

pub(super) fn pages(git: bool, icons: bool, merge_line: bool) -> Vec<Page> {
    let git_only = [Page::Lead, Page::Files, Page::Branches];
    [Page::Scripts]
        .into_iter()
        .chain([Page::Merge].into_iter().filter(|_| git && merge_line))
        .chain(git_only.into_iter().filter(|_| git))
        .chain([Page::Icon].into_iter().filter(|_| icons))
        .chain([Page::Health])
        .collect()
}

/// One wrapping line of `Type::Ui` copy whose flagged parts are set in the mono face.
fn inline_code<const N: usize>(parts: [(&str, bool); N], color: gpui::Hsla) -> StyledText {
    let text: String = parts.iter().map(|(s, _)| *s).collect();
    let runs = parts
        .iter()
        .map(|(s, mono)| gpui::TextRun {
            len: s.len(),
            font: gpui::font(if *mono {
                fonts::mono().family
            } else {
                Type::Ui.spec().family
            }),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        })
        .collect();
    StyledText::new(text).with_runs(runs)
}

const DEFAULT_HARNESS: &str = "default";

use crate::format::harness_name as harness_label;

impl ProjectSettings {
    pub(super) fn on(
        &self,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> hyprlayer_ui::button::Click {
        let this = self.this.clone();
        hyprlayer_ui::button::click(move |window, cx| {
            let _ = this.update(cx, |this, cx| f(this, window, cx));
        })
    }

    pub(super) fn note(
        &self,
        id: &str,
        error: &UiError,
        dismiss: Option<hyprlayer_ui::button::Click>,
        cx: &App,
    ) -> Div {
        crate::error::error_note(id, error, dismiss, cx)
    }

    fn render_header(&self, cx: &App) -> Div {
        let t = tokens(cx);
        let detail = self.detail.ready();
        div()
            .flex_none()
            .flex()
            .items_start()
            .justify_between()
            .gap(zpx(8.0))
            .px(zpx(16.0))
            .py(zpx(12.0))
            .border_b_1()
            .border_color(t.edge)
            .child(tracked(
                "psettings-title",
                div()
                    .min_w_0()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(heading(detail))
                    .children(detail.map(|d| {
                        div()
                            .mt(zpx(2.0))
                            .typed(Type::Meta)
                            .font_weight(FontWeight::NORMAL)
                            .text_color(t.ink_dim)
                            .child(d.project.path.clone())
                    })),
            ))
            .child(row_button(
                "psettings-close".into(),
                Key::Close,
                Size::Sm,
                false,
                false,
                self.on(|this, window, cx| {
                    this.flush(cx);
                    window.close_dialog(cx);
                }),
                cx,
            ))
    }

    /// Settings' nav rows: the selected one carries the spine on the accent wash.
    fn render_nav(&self, cx: &App) -> Div {
        let t = tokens(cx);
        let current = self.current_page(cx);
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(zpx(2.0))
            .w(zpx(176.0))
            .p(zpx(8.0))
            .border_r_1()
            .border_color(t.edge)
            .children(self.pages(cx).into_iter().map(|page| {
                let key: SharedString = format!("psettings-nav:{}", page.id()).into();
                let selected = page == current;
                let row_el = tracked(
                    key.clone(),
                    div()
                        .id(ElementId::Name(key.clone()))
                        .relative()
                        .overflow_hidden()
                        .pl(zpx(16.0))
                        .pr(zpx(12.0))
                        .py(zpx(6.0))
                        .rounded(zpx(4.0))
                        .typed(Type::Body)
                        .when(!self.read_only, |el| el.cursor_pointer())
                        .when(selected, |el| {
                            rows::chosen(el, &t).font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(!selected, |el| {
                            el.text_color(t.ink_2).when(!self.read_only, |el| {
                                el.hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
                            })
                        })
                        .child(page.label())
                        .when(!self.read_only, |el| {
                            let this = self.this.clone();
                            el.on_click(move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| this.select(page, window, cx));
                            })
                        }),
                );
                if page == Page::Merge {
                    anchor(key, row_el, cx)
                } else {
                    row_el
                }
            }))
    }

    fn render_lead(&self, cx: &App) -> Div {
        let t = tokens(cx);
        let agy_lead = self.antigravity_lead_supported(cx);
        let own = self.own_harness(cx);
        let unsupported_saved = !agy_lead && own == Some(Harness::Antigravity);
        let harness_copy = if unsupported_saved {
            "This project is set to Antigravity, which this Hyprlayer server doesn't support."
        } else {
            "Switching keeps the conversation."
        };
        let options: Vec<(&str, &str)> = std::iter::once((DEFAULT_HARNESS, "Default"))
            .chain(
                lead_harnesses(agy_lead)
                    .iter()
                    .map(|h| (h.as_str(), harness_label(*h))),
            )
            .collect();
        let value = own.map_or(DEFAULT_HARNESS, Harness::as_str);
        let saving = self.lead.save.pending();
        let harness = hyprlayer_ui::segmented::segmented(
            "psettings-lead:harness",
            &options,
            value,
            hyprlayer_ui::segmented::pick({
                let this = self.this.clone();
                move |v, window, cx| {
                    let next = parse_lead_harness(v, agy_lead);
                    if next.is_none() && v != DEFAULT_HARNESS {
                        return;
                    }
                    let _ = this.update(cx, |this, cx| this.set_harness(next, window, cx));
                }
            }),
            Ground::Panel,
            cx,
        );
        let lead = self.lead_view(cx);
        let remote = lead.map(|l| l.remote_control);
        // Remote Control is Claude Code's; another harness has none to turn on.
        let lead_harness = lead.map(|l| l.harness);
        let remote_copy = match lead_harness {
            Some(Harness::Antigravity) => {
                "Antigravity can't share a chat that runs inside Hyprlayer yet.".into()
            }
            Some(h) if h != Harness::Claude => format!(
                "Needs the Claude Code harness. This Lead runs on {}.",
                harness_label(h)
            ),
            _ => "Reach this Lead from the Claude app.".into(),
        };
        let unsupported = lead_harness.is_some_and(|h| h != Harness::Claude);
        let switch = hyprlayer_ui::switch::switch(
            "psettings-lead:remote",
            remote.unwrap_or(false) && !unsupported,
            remote.is_none() || saving || unsupported,
            self.on(move |this, window, cx| {
                this.set_remote_control(!remote.unwrap_or(false), window, cx)
            }),
            cx,
        );
        let this = self.this.clone();
        let open = hyprlayer_ui::button::ghost_button(
            "psettings-lead:open-rules",
            "Open file",
            false,
            hyprlayer_ui::button::click(move |_, cx| {
                if let Some(this) = this.upgrade() {
                    this.update(cx, |this, cx| this.open_rules_file(cx));
                }
            }),
            cx,
        );
        let follows_file = self.follows_rules_file(cx);
        let follows = hyprlayer_ui::switch::switch(
            "psettings-lead:rules-file",
            follows_file.unwrap_or(false),
            follows_file.is_none(),
            self.on(move |this, _, cx| {
                this.set_follows_rules_file(!follows_file.unwrap_or(false), cx)
            }),
            cx,
        );
        section("psettings-lead")
            .child(section_heading("Lead Engineer", cx))
            .child(card_copy("Default follows Settings › Lead Engineer.", cx))
            .children(self.lead.save.error().map(|e| {
                self.note(
                    "psettings-lead-error",
                    e,
                    Some(self.on(|this, _, cx| {
                        this.lead.save = super::Save::Idle;
                        cx.notify();
                    })),
                    cx,
                )
            }))
            .child(hyprlayer_ui::card::rows(
                [
                    hyprlayer_ui::card::row("Harness", Some(harness_copy), harness, cx)
                        .into_any_element(),
                    hyprlayer_ui::card::row(
                        "Remote Control",
                        Some(remote_copy.as_str()),
                        switch,
                        cx,
                    )
                    .into_any_element(),
                    hyprlayer_ui::card::row_with(
                        "Also follow this project's rules file",
                        Some(
                            hyprlayer_ui::card::copy("", cx)
                                .child(inline_code(
                                    [
                                        ("Adds ", false),
                                        (super::RULES_FILE, true),
                                        (" to the global rules.", false),
                                    ],
                                    t.ink_dim,
                                ))
                                .into_any_element(),
                        ),
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(12.0))
                            .child(open)
                            .child(follows),
                        cx,
                    )
                    .into_any_element(),
                ],
                cx,
            ))
    }

    fn render_files(&self, window: &Window, cx: &App) -> Option<Div> {
        let files = self.files.as_ref()?;
        let t = tokens(cx);
        let pending = files.save.pending();
        let list = files.list.ready().cloned().unwrap_or_default();
        let empty_draft = files.input.read(cx).value().trim().is_empty();
        let rows = list.iter().enumerate().map(|(n, p)| {
            let pattern = p.clone();
            div()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .child(tracked_with(
                    || format!("psettings-pattern:{n}"),
                    div()
                        .flex_1()
                        .min_w_0()
                        .typed(Type::Meta)
                        .text_color(t.ink)
                        .child(p.clone()),
                ))
                .child(row_button(
                    format!("psettings-pattern-remove:{n}"),
                    Key::Close,
                    Size::Xs,
                    pending,
                    true,
                    self.on(move |this, window, cx| this.remove_pattern(&pattern, window, cx)),
                    cx,
                ))
        });
        Some(
            section("psettings-files")
                .child(section_heading("Files copied into new worktrees", cx))
                .child(card_copy("Glob patterns supported.", cx))
                .when(matches!(files.list, super::Load::Loading), |el| {
                    el.child(spinner(Size::Md, cx))
                })
                .children(
                    files
                        .list
                        .error()
                        .map(|e| self.note("psettings-files-error", e, None, cx)),
                )
                .children(files.save.error().map(|e| {
                    self.note(
                        "psettings-files-save-error",
                        e,
                        Some(self.on(|this, _, cx| {
                            if let Some(files) = this.files.as_mut() {
                                files.save = super::Save::Idle;
                            }
                            cx.notify();
                        })),
                        cx,
                    )
                }))
                .when(!list.is_empty(), |el| {
                    el.child(
                        div()
                            .id("psettings-patterns")
                            .mb(zpx(12.0))
                            .max_h(zpx(160.0))
                            .overflow_y_scroll()
                            .track_scroll(&files.scroll)
                            .pr(zpx(4.0))
                            .flex()
                            .flex_col()
                            .gap(zpx(4.0))
                            .children(rows),
                    )
                })
                .child(
                    div()
                        .flex()
                        .gap(zpx(8.0))
                        .child(tracked(
                            "psettings-pattern-input",
                            div().relative().flex_1().min_w_0().child(text_input(
                                &files.input,
                                pending,
                                window,
                                cx,
                            )),
                        ))
                        .child(hyprlayer_ui::button::square_icon_button(
                            "psettings-pattern-add",
                            Key::Add,
                            32.0,
                            Size::Md,
                            empty_draft || pending,
                            self.on(|this, window, cx| this.add_pattern(window, cx)),
                            cx,
                        )),
                ),
        )
    }

    fn render_types(&self, cx: &App) -> Option<Div> {
        let types = self.types.as_ref()?;
        Some(
            section("psettings-branch-types")
                .when(matches!(types.read, super::Load::Loading), |el| {
                    el.child(spinner(Size::Md, cx))
                })
                .children(
                    types
                        .read
                        .error()
                        .map(|e| self.note("psettings-types-error", e, None, cx)),
                )
                .children(types.save.error().map(|e| {
                    self.note(
                        "psettings-types-save-error",
                        e,
                        Some(self.on(|this, _, cx| this.dismiss_types_error(cx))),
                        cx,
                    )
                }))
                .child(types.editor.clone()),
        )
    }

    fn render_script(&self, i: usize, kind: ScriptSlot, cx: &App) -> Option<Div> {
        let t = tokens(cx);
        let row = row(kind);
        let state = self
            .scripts
            .editors
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, s)| s)?;
        let block = div()
            .relative()
            .flex()
            .flex_col()
            .child(
                div()
                    .mb(zpx(8.0))
                    .flex()
                    .items_center()
                    .gap(zpx(12.0))
                    .child(
                        div()
                            .flex_none()
                            .size(zpx(26.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(zpx(8.0))
                            .border_1()
                            .border_color(t.edge)
                            .bg(t.panel_2)
                            .text_color(t.accent)
                            .child(icon(row.icon, Size::Sm)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_wrap()
                            .gap_x(zpx(8.0))
                            .items_baseline()
                            .child(
                                div()
                                    .flex_none()
                                    .typed(Type::Body)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child(row.name),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .typed(Type::Ui)
                                    .text_color(t.ink_dim.opacity(0.7))
                                    .child(row.trigger),
                            ),
                    )
                    .child(div().ml_auto().flex_none().child(pill(
                        row.pill,
                        row.pill_icon,
                        row.tone,
                        cx,
                    ))),
            )
            .child(script::editor(
                format!("psettings-script:{}", kind.as_str()),
                state,
                self.read_only,
                cx,
            ))
            .child(
                div()
                    .mt(zpx(8.0))
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim.opacity(0.7))
                    .child(icon(Key::Terminal, Size::Xs))
                    .child(row.runs_in)
                    .when(kind != ScriptSlot::Check, |el| {
                        el.child(
                            div()
                                .ml_auto()
                                .flex()
                                .font_family(fonts::mono().family)
                                .child("working dir: ")
                                .child(div().text_color(t.ink_dim).child("./")),
                        )
                    }),
            );
        let block = if kind == ScriptSlot::Check {
            anchor(
                "psettings-check-section",
                tracked(
                    "psettings-check-section",
                    block.mx(zpx(-6.0)).px(zpx(6.0)).py(zpx(4.0)),
                ),
                cx,
            )
        } else {
            block
        };
        Some(
            div()
                .flex()
                .flex_col()
                .when(i > 0, |el| {
                    el.mt(zpx(16.0))
                        .pt(zpx(16.0))
                        .border_t_1()
                        .border_color(t.edge)
                })
                .child(block),
        )
    }

    fn render_merge_method(&self, cx: &App) -> Option<Div> {
        let card = self.merge_method.as_ref()?;
        let current = card.read.ready().copied().unwrap_or(MergeMethod::Squash);
        let value = match current {
            MergeMethod::Squash => "squash",
            MergeMethod::Merge => "merge",
            MergeMethod::Rebase => "rebase",
        };
        let options = [
            ("squash", "Squash"),
            ("merge", "Merge commit"),
            ("rebase", "Rebase"),
        ];
        let control = hyprlayer_ui::segmented::segmented(
            "psettings-merge:method",
            &options,
            value,
            hyprlayer_ui::segmented::pick({
                let this = self.this.clone();
                move |v, window, cx| {
                    let next = match v {
                        "squash" => MergeMethod::Squash,
                        "merge" => MergeMethod::Merge,
                        "rebase" => MergeMethod::Rebase,
                        _ => return,
                    };
                    let _ = this.update(cx, |this, cx| this.save_merge_method(next, window, cx));
                }
            }),
            Ground::Panel,
            cx,
        );
        Some(
            section("psettings-merge")
                .child(section_heading("Merge", cx))
                .child(card_copy(
                    "How pull requests merge when they reach the front of the queue.",
                    cx,
                ))
                .when(matches!(card.read, super::Load::Loading), |el| {
                    el.child(spinner(Size::Md, cx))
                })
                .children(
                    card.read
                        .error()
                        .map(|e| self.note("psettings-merge-error", e, None, cx)),
                )
                .children(card.save.error().map(|e| {
                    self.note(
                        "psettings-merge-save-error",
                        e,
                        Some(self.on(|this, _, cx| {
                            if let Some(card) = this.merge_method.as_mut() {
                                card.save = super::Save::Idle;
                            }
                            cx.notify();
                        })),
                        cx,
                    )
                }))
                .child(hyprlayer_ui::card::rows(
                    [
                        hyprlayer_ui::card::row("Default merge method", None, control, cx)
                            .into_any_element(),
                    ],
                    cx,
                )),
        )
    }

    fn render_scripts(&self, cx: &App) -> Div {
        let t = tokens(cx);
        let s = &self.scripts;
        let status = s.status().map(|status| {
            let saving = status == "saving";
            tracked(
                "psettings-scripts-status",
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .map(|el| {
                        if saving {
                            el.child(spinner(Size::Xs, cx)).child("Saving…")
                        } else {
                            el.child(div().text_color(t.ok).child(icon(Key::Check, Size::Xs)))
                                .child("Saved")
                        }
                    }),
            )
        });
        let has_check = s.editors.iter().any(|(k, _)| *k == ScriptSlot::Check);
        let copy = if has_check {
            let lead = "Commands that run automatically for ";
            let strong = "this project and its workstreams";
            StyledText::new(format!("{lead}{strong}.")).with_highlights([(
                lead.len()..lead.len() + strong.len(),
                HighlightStyle {
                    color: Some(t.ink),
                    ..Default::default()
                },
            )])
        } else {
            let lead = "Commands that run automatically in ";
            let strong = "every workstream";
            StyledText::new(format!("{lead}{strong}.")).with_highlights([(
                lead.len()..lead.len() + strong.len(),
                HighlightStyle {
                    color: Some(t.ink),
                    ..Default::default()
                },
            )])
        };
        section("psettings-scripts")
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(zpx(12.0))
                    .child(section_heading("Scripts", cx))
                    .children(status),
            )
            .child(card_copy(copy, cx))
            .when(matches!(s.saved, super::Load::Loading), |el| {
                el.child(spinner(Size::Md, cx))
            })
            .children(
                s.saved
                    .error()
                    .map(|e| self.note("psettings-scripts-error", e, None, cx)),
            )
            .children(s.save.error().map(|e| {
                self.note(
                    "psettings-scripts-save-error",
                    e,
                    Some(self.on(|this, _, cx| this.retry_scripts(cx))),
                    cx,
                )
            }))
            .children(
                ROWS.iter()
                    .enumerate()
                    .filter_map(|(i, r)| self.render_script(i, r.kind, cx)),
            )
    }

    fn render_check(&self, check: &BackendHealthCheck, cx: &App) -> Stateful<Div> {
        let t = tokens(cx);
        let tone = match check.status {
            HealthStatus::Pass => Tone::Ok,
            HealthStatus::Fail => Tone::Bad,
        };
        let id: SharedString = format!("psettings-health:{}", check.id).into();
        tracked(
            id.clone(),
            div()
                .id(ElementId::Name(id))
                .relative()
                .flex()
                .items_start()
                .gap(zpx(12.0))
                .py(zpx(6.0))
                .child(badge(status_label(check.status), tone, cx))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .typed(Type::Body)
                                .text_color(t.ink)
                                .child(check.label.clone()),
                        )
                        .children(check.detail.as_ref().map(|d| {
                            div()
                                .truncate()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(d.clone())
                        }))
                        .children(
                            check
                                .remedy
                                .as_ref()
                                .filter(|_| check.status != HealthStatus::Pass)
                                .map(|r| {
                                    div()
                                        .mt(zpx(2.0))
                                        .typed(Type::Ui)
                                        .text_color(t.warn_ink)
                                        .child(r.clone())
                                }),
                        ),
                ),
        )
    }

    fn render_health(&self, cx: &App) -> Div {
        let h = &self.health;
        let checking = h.checking;
        let button = hyprlayer_ui::button::icon_label_button(
            "psettings-run-checks",
            checking.then_some(Key::Loading),
            "Run checks",
            checking,
            self.on(|this, window, cx| this.check(window, cx)),
            cx,
        );
        let checks: Vec<AnyElement> = h
            .read
            .ready()
            .map(|r| {
                r.checks
                    .iter()
                    .map(|c| self.render_check(c, cx).into_any_element())
                    .collect()
            })
            .unwrap_or_default();
        section("psettings-health")
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(zpx(12.0))
                    .child(section_heading("Backend health", cx))
                    .child(button),
            )
            .child(
                div()
                    .mt(zpx(8.0))
                    .pr(zpx(4.0))
                    .when(matches!(h.read, super::Load::Loading), |el| {
                        el.child(spinner(Size::Md, cx))
                    })
                    .child(hyprlayer_ui::card::rows(checks, cx))
                    .children(
                        h.read
                            .error()
                            .map(|e| self.note("psettings-health-error", e, None, cx)),
                    ),
            )
    }

    fn render_body(&self, cx: &App) -> AnyElement {
        match &self.detail {
            super::Load::Loading => tracked(
                "psettings-loading",
                div()
                    .flex()
                    .justify_center()
                    .p(zpx(48.0))
                    .child(spinner(Size::Md, cx)),
            )
            .into_any_element(),
            super::Load::Failed(error) => div()
                .px(zpx(16.0))
                .child(div().p(zpx(32.0)).child(crate::error::error_note(
                    "psettings-error",
                    error,
                    None,
                    cx,
                )))
                .into_any_element(),
            super::Load::Ready(_) => div().into_any_element(),
        }
    }

    fn render_page(&self, page: Page, window: &Window, cx: &App) -> Option<Div> {
        match page {
            Page::Lead => Some(self.render_lead(cx)),
            Page::Merge => self.render_merge_method(cx),
            Page::Files => self.render_files(window, cx),
            Page::Branches => self.render_types(cx),
            Page::Icon => Some(self.render_icon(cx)),
            Page::Scripts => Some(self.render_scripts(cx)),
            Page::Health => Some(self.render_health(cx)),
        }
    }

    /// The section list beside the body, which shows only the selected section.
    pub(super) fn render_split(&self, window: &Window, cx: &App) -> Option<Div> {
        self.detail.ready()?;
        Some(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(self.render_nav(cx))
                .child(
                    div()
                        .id("psettings-body")
                        .min_w_0()
                        .min_h_0()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .overflow_y_scroll()
                        .track_scroll(&self.body)
                        .py(zpx(16.0))
                        .children(self.render_page(self.current_page(cx), window, cx)),
                ),
        )
    }
}

impl ProjectSettings {
    fn owns(&self, focus: &FocusHandle, cx: &App) -> bool {
        if self.read_only {
            return false;
        }
        let fields = self
            .files
            .iter()
            .map(|f| f.input.read(cx).focus_handle(cx))
            .chain(
                self.scripts
                    .editors
                    .iter()
                    .map(|(_, s)| s.read(cx).focus_handle(cx)),
            );
        fields.into_iter().any(|f| f == *focus)
            || self
                .types
                .as_ref()
                .is_some_and(|t| t.editor.read(cx).owns(focus, cx))
    }
}

impl Render for ProjectSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.read_only && !self.scripts.editors.is_empty() {
            let current_view = (window.viewport_size(), window.rem_size());
            if self.last_view != Some(current_view) {
                self.last_view = Some(current_view);
                self.scroll_check_passes = 2;
            }
            if self.scroll_check_passes > 0 {
                self.scroll_check_passes -= 1;
                self.body.scroll_to_bottom();
                let this = cx.entity().downgrade();
                window.defer(cx, move |_, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.body.scroll_to_bottom();
                        cx.notify();
                    });
                });
            }
        }
        // A field that goes away leaves focus on its dropped handle, so Escape would reach nothing.
        // Once closing, focus is back where it was before the dialog, and stays there.
        if window.has_active_dialog(cx)
            && !window
                .focused(cx)
                .is_some_and(|f| f == self.focus || self.owns(&f, cx))
        {
            self.focus.focus(window, cx);
        }
        tracked(
            "psettings",
            div()
                .track_focus(&self.focus)
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .typed(Type::Body)
                .child(self.render_header(cx))
                .child(match self.render_split(window, cx) {
                    Some(split) => split.into_any_element(),
                    None => div()
                        .id("psettings-body")
                        .min_h_0()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .overflow_y_scroll()
                        .py(zpx(16.0))
                        .child(self.render_body(cx))
                        .into_any_element(),
                }),
        )
    }
}
