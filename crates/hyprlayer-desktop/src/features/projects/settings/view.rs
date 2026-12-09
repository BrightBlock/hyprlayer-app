//! `ProjectSettingsDialog`'s markup: the seamed header, the section list, and the selected section.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Context, Div, ElementId, Entity, FocusHandle, Focusable as _, FontWeight,
    HighlightStyle, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, StyledText, Window,
};
use gpui_component::WindowExt as _;
use hyprlayer_core::runtime::projects::{BackendHealthCheck, HealthStatus, ProjectInspection};
use hyprlayer_core::ScriptKind;
use hyprlayer_models::Harness;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::input::{Input, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::{script, ProjectSettings};
use crate::error::UiError;
use crate::features::lead::harness::parse_lead_harness;
use crate::features::library::spine;
use crate::features::settings::branch_types::{icon_button, row_button};
use crate::features::settings::ui::{self, Tone};

struct Row {
    kind: ScriptKind,
    name: &'static str,
    trigger: &'static str,
    icon: Key,
    tone: Tone,
    pill: &'static str,
    pill_icon: Option<Key>,
    placeholder: &'static str,
}

const ROWS: [Row; 3] = [
    Row {
        kind: ScriptKind::Setup,
        name: "Setup",
        trigger: "Runs once when a workstream is created.",
        icon: Key::Tool,
        tone: Tone::Dim,
        pill: "On create",
        pill_icon: None,
        placeholder: "# install deps & prepare the worktree\nnpm install",
    },
    Row {
        kind: ScriptKind::Run,
        name: "Run",
        trigger: "Runs each time you press ▶. The previous process is stopped first.",
        icon: Key::Run,
        tone: Tone::Accent,
        pill: "On ▶",
        pill_icon: Some(Key::Run),
        placeholder: "# start the dev server for this agent\nnpm run dev -- --port $HL_PORT",
    },
    Row {
        kind: ScriptKind::Archive,
        name: "Archive",
        trigger: "Runs before a workstream is archived.",
        icon: Key::Archive,
        tone: Tone::Dim,
        pill: "Before archive",
        pill_icon: None,
        placeholder: "# tear down resources before archiving\ndocker compose down",
    },
];

fn row(kind: ScriptKind) -> &'static Row {
    ROWS.iter()
        .find(|r| r.kind == kind)
        .expect("a row per script kind")
}

pub(super) fn placeholder(kind: ScriptKind) -> &'static str {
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
fn section_heading(text: &str, cx: &App) -> Div {
    div()
        .typed(Type::Label)
        .text_color(tokens(cx).ink_dim)
        .child(text.to_uppercase())
}

/// `SettingsSection`, alone in the body.
fn section(id: &str) -> Div {
    tracked(
        id.to_string(),
        div().relative().flex_none().flex().flex_col().px(zpx(16.0)),
    )
}

/// The card copy under a heading: `mb-3 mt-1.5 max-w-xl text-ui leading-prose`.
fn card_copy(text: impl IntoElement, cx: &App) -> Div {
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
    let input = ui::input(state, window, cx).disabled(disabled);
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
    Storage,
    Lead,
    Files,
    Branches,
    Scripts,
    Health,
}

impl Page {
    pub fn id(self) -> &'static str {
        match self {
            Page::Storage => "storage",
            Page::Lead => "lead",
            Page::Files => "files",
            Page::Branches => "branches",
            Page::Scripts => "scripts",
            Page::Health => "health",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Page::Storage => "Storage",
            Page::Lead => "Lead Engineer",
            Page::Files => "Worktree files",
            Page::Branches => "Branch types",
            Page::Scripts => "Scripts",
            Page::Health => "Backend health",
        }
    }
}

pub(super) fn pages(git: bool) -> Vec<Page> {
    let git_only = [Page::Lead, Page::Files, Page::Branches];
    [Page::Storage]
        .into_iter()
        .chain(git_only.into_iter().filter(|_| git))
        .chain([Page::Scripts, Page::Health])
        .collect()
}

const DEFAULT_HARNESS: &str = "default";

fn harness_label(harness: Harness) -> &'static str {
    match harness {
        Harness::Codex => "Codex",
        _ => "Claude Code",
    }
}

impl ProjectSettings {
    fn on(&self, f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) -> ui::Click {
        let this = self.this.clone();
        ui::click(move |window, cx| {
            let _ = this.update(cx, |this, cx| f(this, window, cx));
        })
    }

    fn note(&self, id: &str, error: &UiError, dismiss: Option<ui::Click>, cx: &App) -> Div {
        ui::error_note(id, error, dismiss, cx)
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
    }

    /// Settings' nav rows: the selected one carries the spine on the accent wash.
    fn render_nav(&self, cx: &App) -> Div {
        let t = tokens(cx);
        let current = self.current_page();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(zpx(2.0))
            .w(zpx(176.0))
            .p(zpx(8.0))
            .border_r_1()
            .border_color(t.edge)
            .children(pages(self.is_git_backed()).into_iter().map(|page| {
                let key: SharedString = format!("psettings-nav:{}", page.id()).into();
                let selected = page == current;
                tracked(
                    key.clone(),
                    div()
                        .id(ElementId::Name(key))
                        .relative()
                        .overflow_hidden()
                        .pl(zpx(16.0))
                        .pr(zpx(12.0))
                        .py(zpx(6.0))
                        .rounded(zpx(4.0))
                        .typed(Type::Body)
                        .cursor_pointer()
                        .when(selected, |el| {
                            el.child(spine(t))
                                .bg(t.accent_soft)
                                .text_color(t.ink)
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(!selected, |el| {
                            el.text_color(t.ink_2)
                                .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
                        })
                        .child(page.label())
                        .on_click({
                            let this = self.this.clone();
                            move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| this.select(page, window, cx));
                            }
                        }),
                )
            }))
    }

    fn render_lead(&self, cx: &App) -> Div {
        let t = tokens(cx);
        let global = self.global_harness(cx);
        let own = self.own_harness(cx);
        let default_label = format!("Default ({})", harness_label(global));
        let options = [
            (DEFAULT_HARNESS, default_label.as_str()),
            (Harness::Claude.as_str(), harness_label(Harness::Claude)),
            (Harness::Codex.as_str(), harness_label(Harness::Codex)),
        ];
        let value = own.map_or(DEFAULT_HARNESS, Harness::as_str);
        let saving = self.lead.save.pending();
        let harness = ui::segmented(
            "psettings-lead:harness",
            &options,
            value,
            ui::pick({
                let this = self.this.clone();
                move |v, window, cx| {
                    let next = parse_lead_harness(v);
                    if next.is_none() && v != DEFAULT_HARNESS {
                        return;
                    }
                    let _ = this.update(cx, |this, cx| this.set_harness(next, window, cx));
                }
            }),
            cx,
        );
        let remote = self.lead_view(cx).map(|l| l.remote_control);
        let switch = ui::switch(
            "psettings-lead:remote",
            remote.unwrap_or(false),
            remote.is_none() || saving,
            self.on(move |this, window, cx| {
                this.set_remote_control(!remote.unwrap_or(false), window, cx)
            }),
            cx,
        );
        let rules = self.path.clone() + "/.claude/agents/lead-engineer.md";
        let open = ui::button(
            "psettings-lead:open-rules",
            "Open file",
            false,
            ui::click(move |_, cx| cx.open_with_system(std::path::Path::new(&rules))),
            cx,
        );
        let follows_file = self.follows_rules_file(cx);
        let follows = ui::switch(
            "psettings-lead:rules-file",
            follows_file.unwrap_or(false),
            follows_file.is_none(),
            self.on(move |this, _, cx| {
                this.set_follows_rules_file(!follows_file.unwrap_or(false), cx)
            }),
            cx,
        );
        let code = |text: &'static str| {
            div()
                .font_family(fonts::MONO)
                .text_color(t.ink_dim)
                .child(text)
        };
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
            .child(ui::rows(
                [
                    ui::row(
                        "Harness",
                        Some("Switching keeps the conversation."),
                        harness,
                        cx,
                    )
                    .into_any_element(),
                    ui::row(
                        "Remote Control",
                        Some("Reach this Lead from the Claude app."),
                        switch,
                        cx,
                    )
                    .into_any_element(),
                    ui::row_with(
                        "Also follow this project's rules file",
                        Some(
                            div()
                                .flex()
                                .child(ui::copy("Adds ", cx))
                                .child(
                                    ui::copy("", cx).child(code(".claude/agents/lead-engineer.md")),
                                )
                                .child(ui::copy(" to the global rules.", cx))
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

    fn render_storage(&self, detail: &ProjectInspection, cx: &App) -> Div {
        let t = tokens(cx);
        let git = detail.project.source.is_git();
        let tone = if detail.storage.is_some() {
            Tone::Accent
        } else {
            Tone::Dim
        };
        let profile = detail
            .project
            .profile
            .as_ref()
            .filter(|_| detail.storage.is_some());
        section("psettings-storage")
            .child(section_heading("Storage", cx))
            .child(
                div()
                    .mt(zpx(8.0))
                    .typed(Type::Body)
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .items_center()
                            .gap(zpx(8.0))
                            .child(ui::badge(storage_label(detail), tone, cx))
                            .children(profile.map(|p| {
                                div()
                                    .flex_none()
                                    .text_color(t.ink_dim)
                                    .child(format!("profile {p}"))
                            }))
                            .children(detail.thoughts_root.as_ref().map(|root| {
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .typed(Type::Meta)
                                    .text_color(t.ink_dim)
                                    .child(root.clone())
                            })),
                    )
                    .when(detail.thoughts_root.is_none() && !git, |el| {
                        el.child(tracked(
                            "psettings-folder-note",
                            div().mt(zpx(4.0)).text_color(t.ink_dim).child(
                                "Not a git repository, so no branches, worktrees or thoughts. Agents run in the folder itself.",
                            ),
                        ))
                    }),
            )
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
                .child(tracked(
                    format!("psettings-pattern:{n}"),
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
                        .child(icon_button(
                            "psettings-pattern-add",
                            Key::Add,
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

    fn render_script(&self, i: usize, kind: ScriptKind, cx: &App) -> Option<Div> {
        let t = tokens(cx);
        let row = row(kind);
        let state = self
            .scripts
            .editors
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, s)| s)?;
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
                                .items_baseline()
                                .child(
                                    div()
                                        .typed(Type::Body)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.ink)
                                        .child(row.name),
                                )
                                .child(
                                    div()
                                        .ml(zpx(8.0))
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
                        .child("Runs in the workstream shell")
                        .child(
                            div()
                                .ml_auto()
                                .flex()
                                .font_family(fonts::MONO)
                                .child("working dir: ")
                                .child(div().text_color(t.ink_dim).child("./")),
                        ),
                ),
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
        let lead = "Commands that run automatically in ";
        let strong = "every workstream";
        let copy = StyledText::new(format!("{lead}{strong}.")).with_highlights([(
            lead.len()..lead.len() + strong.len(),
            HighlightStyle {
                color: Some(t.ink),
                ..Default::default()
            },
        )]);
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
                .child(ui::badge(status_label(check.status), tone, cx))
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
        let button = ui::icon_label_button(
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
                    .child(ui::rows(checks, cx))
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
                .child(
                    div()
                        .p(zpx(32.0))
                        .child(ui::error_note("psettings-error", error, None, cx)),
                )
                .into_any_element(),
            super::Load::Ready(_) => div().into_any_element(),
        }
    }

    fn render_page(
        &self,
        page: Page,
        detail: &ProjectInspection,
        window: &Window,
        cx: &App,
    ) -> Option<Div> {
        match page {
            Page::Storage => Some(self.render_storage(detail, cx)),
            Page::Lead => Some(self.render_lead(cx)),
            Page::Files => self.render_files(window, cx),
            Page::Branches => self.render_types(cx),
            Page::Scripts => Some(self.render_scripts(cx)),
            Page::Health => Some(self.render_health(cx)),
        }
    }

    /// The section list beside the body, which shows only the selected section.
    pub(super) fn render_split(&self, window: &Window, cx: &App) -> Option<Div> {
        let detail = self.detail.ready()?;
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
                        .children(self.render_page(self.current_page(), detail, window, cx)),
                ),
        )
    }
}

impl ProjectSettings {
    fn owns(&self, focus: &FocusHandle, cx: &App) -> bool {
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
