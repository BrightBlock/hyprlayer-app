//! The wizard's render: `RepoSourcePicker`, `CreateProjectFields`, the thoughts step and
//! `CreateProgressPanel`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Div, ElementId, Entity, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledText, TextRun, WeakEntity, Window, div,
};
use gpui_component::dialog::Cancel;
use gpui_component::input::InputState;
use gpui_component::tooltip::Tooltip;
use hyprlayer_core::models::{CreateStep, StepStatus};
use hyprlayer_core::repos::{
    GithubOwner, GithubOwnerKind, GitignoreTemplate, github_repo_name, is_reserved_repo_name,
};
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::brand::{Brand, mark};
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::error::UiError;
use crate::features::projects::path;
use hyprlayer_ui::button::Click;
use hyprlayer_ui::select::Choice;

use super::{
    AUTO_FOLDER, AddProject, CreateSpec, DEFAULT_PROFILE, Folder, Form, GITHUB_STEPS, LOCAL_STEPS,
    Mode, NEW_FOLDER, NEW_PROFILE, Owners, Phase, Source, TEMPLATES, key_of, on,
    sanitize_project_name, text, trim_separators,
};

/// A run of text with spans in other faces or colors, wrapping as one paragraph.
fn rich(parts: &[(&str, Type, Hsla)]) -> StyledText {
    let text: String = parts.iter().map(|(s, ..)| *s).collect();
    let runs = parts
        .iter()
        .filter(|(s, ..)| !s.is_empty())
        .map(|(s, face, color)| TextRun {
            len: s.len(),
            font: gpui::font(face.spec().family),
            color: *color,
            background_color: None,
            underline: None,
            strikethrough: None,
        })
        .collect();
    StyledText::new(text).with_runs(runs)
}

/// `text-ui leading-prose`: 1.65, floored to whole pixels as WebKit lays the line box out.
fn prose() -> gpui::Rems {
    zpx((Type::Ui.spec().size * 1.65).floor())
}

/// `Spinner`: the glyph turns once a second.
fn spinner(size: IconSize, cx: &App) -> Div {
    div()
        .flex_none()
        .child(hyprlayer_ui::icon::spinner(size, tokens(cx).ink_dim))
}

/// `RepoAvatar`'s initial tile; fetching the GitHub avatar would put HTTP in the shell (ADR-0008).
fn avatar(name: &str, size: f32, cx: &App) -> Div {
    let t = tokens(cx);
    let initial = name
        .trim()
        .chars()
        .next()
        .map_or_else(|| "?".to_string(), |c| c.to_uppercase().to_string());
    div()
        .size(zpx(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(zpx(4.0))
        .bg(t.edge)
        .text_size(zpx((size * 0.5).round()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.ink_dim)
        .child(initial)
}

fn connector(cx: &App) -> Div {
    div()
        .my(zpx(4.0))
        .ml(zpx(12.0))
        .h(zpx(12.0))
        .w(zpx(1.0))
        .bg(tokens(cx).edge)
}

fn summary_row(lead: impl IntoElement, label: impl IntoElement, badge: Option<Div>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(zpx(10.0))
        .child(lead)
        .child(div().min_w_0().flex_1().truncate().child(label))
        .children(badge)
}

fn step_labels(step: CreateStep) -> [&'static str; 3] {
    match step {
        CreateStep::Folder => [
            "Create the project folder",
            "Creating the project folder",
            "Created the project folder",
        ],
        CreateStep::Repository => [
            "Initialize the repository",
            "Initializing the repository",
            "Initialized the repository",
        ],
        CreateStep::Commit => [
            "Make the first commit",
            "Making the first commit",
            "Made the first commit",
        ],
        CreateStep::GithubRepo => [
            "Create the GitHub repository",
            "Creating the GitHub repository",
            "Created the GitHub repository",
        ],
        CreateStep::Push => ["Push to origin", "Pushing to origin", "Pushed to origin"],
        CreateStep::Thoughts => [
            "Link the thoughts folder",
            "Linking the thoughts folder",
            "Linked the thoughts folder",
        ],
    }
}

/// `StepRow`; `divide-y` draws its rule inside the row's `h-9`, under all but the last.
fn step_row(
    step: CreateStep,
    state: Option<&(CreateStep, StepStatus, Option<String>)>,
    last: bool,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let status = state.map(|(_, s, _)| *s);
    let [idle, running, done] = step_labels(step);
    let label = match status {
        Some(StepStatus::Done) => done,
        Some(StepStatus::Running) => running,
        _ => idle,
    };
    let glyph = match status {
        Some(StepStatus::Done) => div().text_color(t.ok).child(icon(Key::Check, IconSize::Sm)),
        Some(StepStatus::Running) => spinner(IconSize::Sm, cx),
        Some(StepStatus::Failed) => div()
            .text_color(t.bad_ink)
            .child(icon(Key::Close, IconSize::Xs)),
        _ => div().size(zpx(5.0)).rounded_full().bg(t.edge),
    };
    let shown = match status {
        Some(StepStatus::Failed) => Some("failed".to_string()),
        Some(StepStatus::Skipped) => Some("skipped".to_string()),
        _ => state.and_then(|(.., d)| d.clone()),
    };
    let faded = matches!(status, None | Some(StepStatus::Skipped));
    let id = format!("add-step:{}", key_of(step));
    tracked(
        id,
        div()
            .relative()
            .h(zpx(36.0))
            .px(zpx(12.0))
            .when(!last, |el| {
                el.border_b_1().border_color(t.edge.opacity(0.6))
            })
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(
                div()
                    .size(zpx(16.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(glyph),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .typed(Type::Body)
                    .text_color(
                        if matches!(status, Some(StepStatus::Running | StepStatus::Failed)) {
                            t.ink
                        } else {
                            t.ink_dim
                        },
                    )
                    .when(faded, |el| el.opacity(0.6))
                    .child(label),
            )
            .children(shown.map(|shown| {
                let failed = status == Some(StepStatus::Failed);
                let skipped = status == Some(StepStatus::Skipped);
                div()
                    .flex_none()
                    .max_w(zpx(190.0))
                    .truncate()
                    .typed(Type::Ui)
                    .when(!skipped, |el| el.font_family(Type::Meta.spec().family))
                    .text_color(if failed { t.bad } else { t.ink_dim })
                    .when(skipped, |el| el.opacity(0.6))
                    .child(shown)
            })),
    )
    .into_any_element()
}

/// A text field under its tracked id.
fn input(
    id: &'static str,
    state: &Entity<InputState>,
    meta: bool,
    disabled: bool,
    window: &Window,
    cx: &App,
) -> Div {
    tracked(
        id,
        div().relative().w_full().child(
            if meta {
                hyprlayer_ui::field::meta_input(state, window, cx)
            } else {
                hyprlayer_ui::field::input(state, window, cx)
            }
            .disabled(disabled),
        ),
    )
}

/// `ScaffoldChip`.
fn scaffold_chip(
    id: &'static str,
    label: &'static str,
    checked: bool,
    disabled: bool,
    on: Click,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    tracked(
        id,
        div()
            .id(id)
            .relative()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .px(zpx(10.0))
            .py(zpx(4.0))
            .rounded(zpx(6.0))
            .border_1()
            .typed(Type::Meta)
            .font_weight(FontWeight::MEDIUM)
            .map(|el| {
                if checked {
                    el.border_color(t.accent.opacity(0.3))
                        .bg(t.accent.opacity(0.1))
                        .text_color(t.ink)
                        .child(
                            div()
                                .text_color(t.accent)
                                .child(icon(Key::Check, IconSize::Xs)),
                        )
                } else {
                    el.border_color(t.edge)
                        .text_color(t.ink_dim)
                        .child(
                            div()
                                .size(zpx(12.0))
                                .rounded(zpx(3.0))
                                .border_1()
                                .border_color(t.edge),
                        )
                        .when(!disabled, |el| el.hover(move |s| s.bg(t.edge.opacity(0.4))))
                }
            })
            .child(label)
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

/// `VisibilityChip`.
fn visibility_chip(
    id: &'static str,
    key: Key,
    label: &'static str,
    selected: bool,
    disabled: bool,
    on: Click,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    tracked(
        id,
        div()
            .id(id)
            .relative()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .px(zpx(8.0))
            .py(zpx(4.0))
            .rounded(zpx(4.0))
            .border_1()
            .typed(Type::Ui)
            .font_weight(FontWeight::MEDIUM)
            .map(|el| {
                if selected {
                    el.border_color(t.edge).bg(t.panel_2).text_color(t.ink)
                } else {
                    el.border_color(gpui::transparent_black())
                        .text_color(t.ink_dim)
                        .when(!disabled, |el| el.hover(move |s| s.text_color(t.ink)))
                }
            })
            .child(icon(key, IconSize::Xs))
            .child(label)
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

/// The owner options, headed by group where it changes, as `DropdownSelect`'s `group` is.
fn owner_choices(owners: &[GithubOwner]) -> Vec<Choice> {
    owners
        .iter()
        .enumerate()
        .map(|(n, o)| {
            let group = match o.kind {
                GithubOwnerKind::User => "Your account",
                GithubOwnerKind::Organization => "Organizations",
            };
            let starts = n == 0 || owners[n - 1].kind != o.kind;
            let choice = Choice::new(o.login.clone(), o.login.clone());
            if starts { choice.group(group) } else { choice }
        })
        .collect()
}

impl AddProject {
    fn path_field(
        &self,
        id: &'static str,
        input: &Entity<InputState>,
        title: &'static str,
        disabled: bool,
        window: &Window,
        cx: &App,
    ) -> Div {
        path::field(id, input, title, disabled, &self.nav, window, cx)
    }

    fn render_tabs(&self, pending: bool, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let this = cx.weak_entity();
        div()
            .flex()
            .gap(zpx(4.0))
            .p(zpx(4.0))
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .children(Mode::ALL.into_iter().map(|mode| {
                let id: SharedString = format!("add-mode-{}", mode.key()).into();
                let selected = mode == self.mode;
                let pick = on(&this, move |w, window, cx| w.set_mode(mode, window, cx));
                tracked(
                    id.clone(),
                    div()
                        .id(ElementId::Name(id))
                        .relative()
                        .flex_1()
                        .flex()
                        .justify_center()
                        .px(zpx(12.0))
                        .py(zpx(8.0))
                        .rounded(zpx(6.0))
                        .border_1()
                        .typed(Type::Body)
                        .font_weight(FontWeight::MEDIUM)
                        .map(|el| {
                            if selected {
                                el.border_color(t.edge).bg(t.panel_2).text_color(t.ink)
                            } else {
                                el.border_color(gpui::transparent_black())
                                    .text_color(t.ink_dim)
                                    .when(!pending, |el| el.hover(move |s| s.text_color(t.ink)))
                            }
                        })
                        .child(mode.label())
                        .when(!pending, |el| {
                            el.cursor_pointer()
                                .on_click(move |_, window, cx| pick(window, cx))
                        }),
                )
            }))
    }

    fn render_recents(&self, url: &str, cx: &mut Context<Self>) -> Option<Div> {
        let t = tokens(cx);
        let q = self.recents.as_ref()?.read(cx);
        if q.last().is_none() && !q.settled() {
            return Some(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .px(zpx(4.0))
                    .py(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(tracked(
                        "add-recents-loading:spinner",
                        spinner(IconSize::Xs, cx).relative(),
                    ))
                    .child("Loading your repos…"),
            );
        }
        let repos = q.last().cloned().unwrap_or_default();
        let fetching = !q.settled();
        let this = cx.weak_entity();
        let refresh = {
            let this = this.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |w, cx| {
                    if let Some(r) = &w.recents {
                        r.update(cx, |q, cx| q.invalidate(cx));
                    }
                });
            }
        };
        let header = div()
            .mb(zpx(4.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(8.0))
            .child(
                div()
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink_dim)
                    .child("Recent repos"),
            )
            .child(tracked(
                "add-recents-refresh",
                div()
                    .id("add-recents-refresh")
                    .relative()
                    .size(zpx(24.0))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(3.0))
                    .text_color(t.ink_dim)
                    .tooltip(|window, cx| Tooltip::new("Refresh recent repos").build(window, cx))
                    .map(|el| {
                        if fetching {
                            el.child(spinner(IconSize::Sm, cx))
                        } else {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                                .on_click(refresh)
                                .child(icon(Key::Retry, IconSize::Sm))
                        }
                    }),
            ));
        let body: AnyElement = if repos.is_empty() {
            div()
                .px(zpx(12.0))
                .py(zpx(8.0))
                .rounded(zpx(6.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(rich(&[
                    ("None found. Sign in with ", Type::Ui, t.ink_dim),
                    ("gh auth login", Type::Meta, t.ink_dim),
                    (", then refresh.", Type::Ui, t.ink_dim),
                ]))
                .into_any_element()
        } else {
            let rows = repos.into_iter().map(|repo| {
                let id: SharedString = format!("add-recent:{}", repo.name_with_owner).into();
                let selected = url.trim() == repo.url;
                let pick = {
                    let (this, url) = (this.clone(), repo.url.clone());
                    on(&this, move |w, window, cx| {
                        let url = url.clone();
                        w.inputs
                            .url
                            .update(cx, |i, cx| i.set_value(url, window, cx));
                        cx.notify();
                    })
                };
                tracked(
                    id.clone(),
                    div()
                        .id(ElementId::Name(id))
                        .relative()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(zpx(12.0))
                        .px(zpx(12.0))
                        .py(zpx(8.0))
                        .cursor_pointer()
                        .map(|el| {
                            if selected {
                                el.bg(t.panel_2)
                            } else {
                                el.hover(move |s| s.bg(t.panel_2.opacity(0.6)))
                            }
                        })
                        .on_click(move |_, window, cx| pick(window, cx))
                        .child(avatar(&repo.name_with_owner, 24.0, cx))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .truncate()
                                        .typed(Type::Body)
                                        .text_color(t.ink)
                                        .child(repo.name_with_owner.clone()),
                                )
                                .children(repo.description.clone().map(|d| {
                                    div()
                                        .truncate()
                                        .typed(Type::Ui)
                                        .text_color(t.ink_dim)
                                        .child(d)
                                })),
                        ),
                )
                .into_any_element()
            });
            div()
                .id("add-recents")
                .max_h(zpx(176.0))
                .overflow_y_scroll()
                .rounded(zpx(6.0))
                .border_1()
                .border_color(t.edge)
                .child(hyprlayer_ui::card::divided(rows, t.edge.opacity(0.6)))
                .into_any_element()
        };
        Some(div().child(header).child(body))
    }

    fn render_source(&self, form: &Form, window: &Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let pending = form.pending;
        let body: Vec<AnyElement> = match &form.source {
            Source::Clone { url, .. } => {
                let url = url.clone();
                vec![
                    hyprlayer_ui::card::labeled(
                        "Repository URL",
                        input("add-url", &self.inputs.url, false, pending, window, cx),
                        cx,
                    )
                    .into_any_element(),
                ]
                .into_iter()
                .chain(
                    self.render_recents(&url, cx)
                        .map(IntoElement::into_any_element),
                )
                .chain([hyprlayer_ui::card::labeled(
                    "Location",
                    self.path_field(
                        "add-location",
                        &self.inputs.location,
                        "Choose where to clone",
                        pending,
                        window,
                        cx,
                    ),
                    cx,
                )
                .into_any_element()])
                .collect()
            }
            Source::Disk { .. } => {
                let note = form.disk_note().map(|(note, bad)| {
                    div()
                        .mt(zpx(4.0))
                        .typed(Type::Ui)
                        .text_color(if bad { t.bad } else { t.ink_dim })
                        .child(note)
                });
                vec![
                    hyprlayer_ui::card::labeled(
                        if form.as_folder() {
                            "Folder"
                        } else {
                            "Repository or folder"
                        },
                        div()
                            .flex()
                            .flex_col()
                            .child(self.path_field(
                                "add-path",
                                &self.inputs.path,
                                "Select a repository or folder",
                                pending,
                                window,
                                cx,
                            ))
                            .children(note),
                        cx,
                    )
                    .into_any_element(),
                ]
            }
            Source::Create(spec) => self.render_create(form, spec, window, cx),
        };
        div()
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .child(self.render_tabs(pending, cx))
            .children(body)
    }

    fn render_create(
        &self,
        form: &Form,
        spec: &CreateSpec,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let disabled = form.pending;
        let choices = &spec.choices;
        let name = sanitize_project_name(&spec.name);
        let remote = github_repo_name(&spec.name);
        let owners = form.owners.list();
        let signed_in = !owners.is_empty();
        let loading = matches!(form.owners, Owners::Loading);
        let owner = form.effective_owner();
        let location = trim_separators(spec.location.trim());
        let preview = div()
            .mt(zpx(4.0))
            .typed(Type::Meta)
            .text_color(t.ink_dim)
            .child(rich(&[
                (
                    if location.is_empty() { "~" } else { location },
                    Type::Meta,
                    t.ink_dim,
                ),
                ("/", Type::Meta, t.ink_dim),
                (
                    if name.is_empty() {
                        "<name>"
                    } else {
                        name.as_str()
                    },
                    Type::Meta,
                    t.ink,
                ),
            ]));
        let template = choices.gitignore.map(|g| {
            let choices = TEMPLATES
                .iter()
                .map(|(g, label)| Choice::new(key_of(g), *label))
                .collect();
            hyprlayer_ui::select::select(
                "add-gitignore-template",
                &key_of(g),
                choices,
                disabled,
                &self.menus,
                {
                    let this = this.clone();
                    hyprlayer_ui::segmented::pick(move |v, _, cx| {
                        let picked = TEMPLATES
                            .iter()
                            .find(|(g, _)| key_of(g) == v)
                            .map(|(g, _)| *g);
                        let _ = this.update(cx, |w, cx| w.choose(|c| c.gitignore = picked, cx));
                    })
                },
                cx,
            )
            .h(zpx(26.0))
            .px(zpx(10.0))
            .typed(Type::Ui)
        });
        let start_with = div()
            .child(
                div()
                    .mb(zpx(4.0))
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink_dim)
                    .child("Start with"),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(zpx(6.0))
                    .child(scaffold_chip(
                        "add-readme",
                        "README.md",
                        choices.readme,
                        disabled,
                        on(&this, |w, _, cx| w.choose(|c| c.readme = !c.readme, cx)),
                        cx,
                    ))
                    .child(scaffold_chip(
                        "add-gitignore",
                        ".gitignore",
                        choices.gitignore.is_some(),
                        disabled,
                        on(&this, |w, _, cx| {
                            w.choose(
                                |c| {
                                    c.gitignore = match c.gitignore {
                                        Some(_) => None,
                                        None => Some(GitignoreTemplate::Node),
                                    }
                                },
                                cx,
                            )
                        }),
                        cx,
                    ))
                    .children(template),
            )
            .when(!choices.readme && choices.gitignore.is_none(), |el| {
                let branch = spec.branch.trim();
                el.child(
                    div()
                        .mt(zpx(6.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(rich(&[
                            (
                                "An empty first commit is made either way, so ",
                                Type::Ui,
                                t.ink_dim,
                            ),
                            (
                                if branch.is_empty() { "main" } else { branch },
                                Type::Meta,
                                t.ink,
                            ),
                            (" exists and can be pushed.", Type::Ui, t.ink_dim),
                        ])),
                )
            });
        let toggle: AnyElement = if loading {
            spinner(IconSize::Sm, cx).into_any_element()
        } else {
            hyprlayer_ui::switch::switch(
                "add-github",
                choices.github && signed_in,
                disabled || !signed_in,
                on(&this, |w, _, cx| w.choose(|c| c.github = !c.github, cx)),
                cx,
            )
            .into_any_element()
        };
        let signed_out = (!signed_in && !loading).then(|| {
            let copy = if matches!(form.owners, Owners::Unreachable) {
                rich(&[(
                    "GitHub could not be reached, so this project will be created locally only. Check your connection and reopen this dialog to publish it.",
                    Type::Ui,
                    t.ink_dim,
                )])
            } else {
                rich(&[
                    ("Sign in with ", Type::Ui, t.ink_dim),
                    ("gh auth login", Type::Meta, t.ink),
                    (" to push this repo to GitHub. The project is still created locally.", Type::Ui, t.ink_dim),
                ])
            };
            div()
                .mt(zpx(8.0))
                .typed(Type::Ui)
                .line_height(prose())
                .text_color(t.ink_dim)
                .child(copy)
        });
        let github_fields = (signed_in && choices.github).then(|| {
            let owner_select = hyprlayer_ui::select::select(
                "add-owner",
                owner.as_deref().unwrap_or_default(),
                owner_choices(owners),
                disabled,
                &self.menus,
                {
                    let this = this.clone();
                    hyprlayer_ui::segmented::pick(move |v, _, cx| {
                        let v = v.to_string();
                        let _ = this.update(cx, |w, cx| w.choose(|c| c.owner = Some(v), cx));
                    })
                },
                cx,
            )
            .w_full();
            let visibility = div()
                .flex_none()
                .child(
                    div()
                        .mb(zpx(4.0))
                        .typed(Type::Ui)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.ink_dim)
                        .child("Visibility"),
                )
                .child(
                    div()
                        .flex()
                        .gap(zpx(2.0))
                        .p(zpx(2.0))
                        .rounded(zpx(6.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .child(visibility_chip(
                            "add-private",
                            Key::Lock,
                            "Private",
                            choices.private,
                            disabled,
                            on(&this, |w, _, cx| w.choose(|c| c.private = true, cx)),
                            cx,
                        ))
                        .child(visibility_chip(
                            "add-public",
                            Key::Globe,
                            "Public",
                            !choices.private,
                            disabled,
                            on(&this, |w, _, cx| w.choose(|c| c.private = false, cx)),
                            cx,
                        )),
                );
            let naming: Vec<AnyElement> = if is_reserved_repo_name(&remote) {
                vec![div()
                    .mt(zpx(10.0))
                    .typed(Type::Ui)
                    .text_color(t.warn_ink)
                    .child(rich(&[
                        ("GitHub can't name a repository after ", Type::Ui, t.warn_ink),
                        (spec.name.trim(), Type::Meta, t.warn_ink),
                        (". Use letters, digits, dots, dashes or underscores.", Type::Ui, t.warn_ink),
                    ]))
                    .into_any_element()]
            } else {
                let slug = format!(
                    "{}/{}",
                    owner.as_deref().unwrap_or("owner"),
                    if remote.is_empty() { "<name>" } else { remote.as_str() }
                );
                let url = div()
                    .mt(zpx(10.0))
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(rich(&[("github.com/", Type::Meta, t.ink_dim), (slug.as_str(), Type::Meta, t.ink)]));
                let renamed = (remote != name && !name.is_empty()).then(|| {
                    div().mt(zpx(4.0)).typed(Type::Ui).text_color(t.ink_dim).child(rich(&[
                        ("GitHub only allows letters, digits, dots, dashes and underscores, so the repository is named ", Type::Ui, t.ink_dim),
                        (remote.as_str(), Type::Meta, t.ink),
                        (".", Type::Ui, t.ink_dim),
                    ]))
                });
                [url.into_any_element()]
                    .into_iter()
                    .chain(renamed.map(IntoElement::into_any_element))
                    .collect()
            };
            div()
                .child(
                    div()
                        .mt(zpx(12.0))
                        .flex()
                        .items_end()
                        .gap(zpx(8.0))
                        .child(div().min_w_0().flex_1().child(hyprlayer_ui::card::labeled("Owner", owner_select, cx)))
                        .child(visibility),
                )
                .children(naming)
        });
        let github = div()
            .px(zpx(14.0))
            .py(zpx(12.0))
            .rounded(zpx(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2.opacity(0.4))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(10.0))
                    .child(
                        div()
                            .text_color(t.ink_dim)
                            .child(icon(Key::CloudUpload, IconSize::Md)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .typed(Type::Body)
                            .text_color(if signed_in { t.ink } else { t.ink_dim })
                            .child("Create on GitHub"),
                    )
                    .child(toggle),
            )
            .children(signed_out)
            .children(github_fields);
        vec![
            hyprlayer_ui::card::labeled(
                "Project name",
                div()
                    .flex()
                    .flex_col()
                    .child(input(
                        "add-name",
                        &self.inputs.name,
                        false,
                        disabled,
                        window,
                        cx,
                    ))
                    .child(preview),
                cx,
            )
            .into_any_element(),
            hyprlayer_ui::card::labeled(
                "Location",
                self.path_field(
                    "add-create-location",
                    &self.inputs.create_location,
                    "Choose where to create the project",
                    disabled,
                    window,
                    cx,
                ),
                cx,
            )
            .into_any_element(),
            hyprlayer_ui::card::labeled(
                "Initial branch",
                input(
                    "add-branch",
                    &self.inputs.branch,
                    true,
                    disabled,
                    window,
                    cx,
                ),
                cx,
            )
            .into_any_element(),
            start_with.into_any_element(),
            github.into_any_element(),
        ]
    }

    fn render_repository(
        &self,
        form: &Form,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let pending = form.pending;
        let setup = form.needs_init().then(|| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(zpx(16.0))
                .child(
                    div()
                        .min_w_0()
                        .typed(Type::Body)
                        .text_color(t.ink)
                        .child("Set up a git repository"),
                )
                .child(hyprlayer_ui::switch::switch(
                    "add-setup-git",
                    self.set_up_git,
                    pending,
                    on(&this, |w, _, cx| {
                        w.set_up_git = !w.set_up_git;
                        cx.notify();
                    }),
                    cx,
                ))
                .into_any_element()
        });
        let branch = (form.needs_init() && !form.as_folder()).then(|| {
            hyprlayer_ui::card::labeled(
                "Initial branch",
                input(
                    "add-init-branch",
                    &self.inputs.init_branch,
                    true,
                    pending,
                    window,
                    cx,
                ),
                cx,
            )
            .into_any_element()
        });
        let user = (form.config_missing && !form.as_folder()).then(|| {
            hyprlayer_ui::card::labeled(
                "Your name",
                div()
                    .flex()
                    .flex_col()
                    .child(input(
                        "add-user",
                        &self.inputs.user,
                        false,
                        pending,
                        window,
                        cx,
                    ))
                    .child(
                        div()
                            .mt(zpx(4.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(
                                "Attributes your thought documents (one-time, first-run setup).",
                            ),
                    ),
                cx,
            )
            .into_any_element()
        });
        [self.render_source(form, window, cx).into_any_element()]
            .into_iter()
            .chain(setup)
            .chain(branch)
            .chain(user)
            .collect()
    }

    fn render_thoughts(&self, form: &Form, window: &Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let pending = form.pending;
        let label = form.display_label();
        let github = form.github_target();
        let preview = form.preview_path();
        let summary = div()
            .px(zpx(14.0))
            .py(zpx(12.0))
            .rounded(zpx(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2.opacity(0.4))
            .child(summary_row(
                avatar(&label, 24.0, cx),
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(label.clone()),
                form.spec().map(|_| badge("new", Tone::Dim, cx)),
            ))
            .when_some(github, |el, g| {
                el.child(connector(cx)).child(summary_row(
                    div()
                        .size(zpx(24.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(t.ink_dim)
                        .child(icon(Key::CloudUpload, IconSize::Md)),
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink)
                        .child(format!("{}/{}", g.owner, g.name)),
                    Some(badge(
                        if g.private { "private" } else { "public" },
                        Tone::Dim,
                        cx,
                    )),
                ))
            })
            .when_some(preview, |el, p| {
                el.child(connector(cx)).child(summary_row(
                    div()
                        .text_color(t.accent)
                        .child(mark(Brand::Hyprlayer, IconSize::Lg)),
                    div()
                        .typed(Type::Body)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(p),
                    form.folder_is_new().then(|| badge("new", Tone::Dim, cx)),
                ))
            });
        let heading = div()
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child("Thoughts"),
            )
            .child(
                div()
                    .mt(zpx(2.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("Choose where research, plans & notes for this repo are kept."),
            );
        let q = self.profiles.read(cx);
        let fields: Vec<AnyElement> = if q.last().is_none() && q.error().is_none() {
            vec![
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .py(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(spinner(IconSize::Xs, cx))
                    .child("Loading profiles…")
                    .into_any_element(),
            ]
        } else if let Some(e) = q.error() {
            vec![crate::error::error_note("add-profiles-error", e, None, cx).into_any_element()]
        } else {
            self.render_profile_fields(form, &this, pending, window, cx)
        };
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .child(summary)
            .child(heading)
            .children(fields)
    }

    fn render_profile_fields(
        &self,
        form: &Form,
        this: &WeakEntity<Self>,
        pending: bool,
        window: &Window,
        cx: &App,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let selected = form.selected_profile();
        let profile_value = match (&self.new_profile, selected) {
            (Some(_), _) => NEW_PROFILE.to_string(),
            (None, Some(p)) => p.name.clone().unwrap_or_else(|| DEFAULT_PROFILE.into()),
            (None, None) => DEFAULT_PROFILE.into(),
        };
        let profile_choices: Vec<Choice> = form
            .profiles
            .iter()
            .map(|p| {
                Choice::new(
                    p.name.clone().unwrap_or_else(|| DEFAULT_PROFILE.into()),
                    p.name.clone().unwrap_or_else(|| "default".into()),
                )
            })
            .chain((!form.config_missing).then(|| Choice::new(NEW_PROFILE, "New profile…")))
            .collect();
        let profile = hyprlayer_ui::card::labeled(
            "Profile",
            hyprlayer_ui::select::select(
                "add-profile",
                &profile_value,
                profile_choices,
                pending,
                &self.menus,
                {
                    let this = this.clone();
                    hyprlayer_ui::segmented::pick(move |v, window, cx| {
                        let _ = this.update(cx, |w, cx| w.pick_profile(v, window, cx));
                    })
                },
                cx,
            )
            .w_full(),
            cx,
        );
        let repo = form.repo_name();
        let folder_value = match form.folder_choice() {
            Folder::Auto => AUTO_FOLDER.to_string(),
            Folder::New => NEW_FOLDER.to_string(),
            Folder::Existing(f) => f,
        };
        let folder_choices: Vec<Choice> = [Choice::new(AUTO_FOLDER, form.auto_label())]
            .into_iter()
            .chain(
                form.folders()
                    .iter()
                    .filter(|f| **f != repo && !f.starts_with("__"))
                    .map(|f| Choice::new(f.clone(), f.clone())),
            )
            .chain([Choice::new(NEW_FOLDER, "New folder…")])
            .collect();
        let folders_error = selected.and_then(|p| p.folders_error.clone()).map(|e| {
            div()
                .mt(zpx(4.0))
                .typed(Type::Ui)
                .text_color(t.warn_ink)
                .child(format!("Couldn't read existing folders: {e}"))
        });
        let folder = hyprlayer_ui::card::labeled(
            "Folder",
            div()
                .flex()
                .flex_col()
                .child(
                    hyprlayer_ui::select::select(
                        "add-folder",
                        &folder_value,
                        folder_choices,
                        pending || self.new_profile.is_some(),
                        &self.menus,
                        {
                            let this = this.clone();
                            hyprlayer_ui::segmented::pick(move |v, window, cx| {
                                let _ = this.update(cx, |w, cx| w.pick_folder(v, window, cx));
                            })
                        },
                        cx,
                    )
                    .w_full(),
                )
                .children(folders_error),
            cx,
        );
        let new_profile = self.new_profile.as_ref().map(|op| {
            let name = text(&self.inputs.profile_name, cx);
            let named = !name.trim().is_empty();
            div()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .p(zpx(12.0))
                .rounded(zpx(6.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2.opacity(0.5))
                .child(hyprlayer_ui::card::labeled(
                    "Profile name",
                    input(
                        "add-profile-name",
                        &self.inputs.profile_name,
                        false,
                        op.busy,
                        window,
                        cx,
                    ),
                    cx,
                ))
                .child(hyprlayer_ui::card::labeled(
                    "Thoughts repository path",
                    self.path_field(
                        "add-profile-repo",
                        &self.inputs.profile_repo,
                        "Choose the thoughts repository",
                        op.busy,
                        window,
                        cx,
                    ),
                    cx,
                ))
                .child(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim.opacity(0.8))
                        .child("repos dir: repos · global dir: global"),
                )
                .children(op.error.as_ref().map(|e| {
                    let dismiss = on(this, |w, _, cx| {
                        if let Some(op) = w.new_profile.as_mut() {
                            op.error = None;
                        }
                        cx.notify();
                    });
                    crate::error::error_note("add-profile-error", e, Some(dismiss), cx)
                }))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(zpx(8.0))
                        .child(compact(hyprlayer_ui::button::ghost_button(
                            "add-profile-cancel",
                            "Cancel",
                            op.busy,
                            on(this, |w, _, cx| {
                                w.new_profile = None;
                                cx.notify();
                            }),
                            cx,
                        )))
                        .child(compact(hyprlayer_ui::button::primary_button(
                            "add-profile-create",
                            "Create profile",
                            !named,
                            op.busy,
                            on(this, |w, window, cx| w.create_profile(window, cx)),
                            cx,
                        ))),
                )
        });
        let new_folder =
            (form.folder_choice() == Folder::New && self.new_profile.is_none()).then(|| {
                hyprlayer_ui::card::labeled(
                    "New folder name",
                    input(
                        "add-new-folder",
                        &self.inputs.new_folder,
                        false,
                        pending,
                        window,
                        cx,
                    ),
                    cx,
                )
            });
        [profile, folder]
            .into_iter()
            .chain(new_profile)
            .chain(new_folder)
            .map(IntoElement::into_any_element)
            .collect()
    }

    fn render_progress(&self, form: &Form, window: &Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let (progress, stalled) = match &self.phase {
            Phase::Creating { progress, .. } => (progress, None),
            Phase::Stalled {
                progress,
                outcome,
                retry,
                ..
            } => (progress, Some((outcome, retry))),
            _ => return div(),
        };
        let with_github = form.github_target().is_some() || stalled.is_some();
        let steps: Vec<CreateStep> = LOCAL_STEPS
            .into_iter()
            .chain(with_github.then_some(GITHUB_STEPS).into_iter().flatten())
            .collect();
        let list = div()
            .rounded(zpx(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2.opacity(0.4))
            .children(steps.iter().enumerate().map(|(n, step)| {
                let state = progress.iter().find(|(s, ..)| s == step);
                step_row(*step, state, n + 1 == steps.len(), cx)
            }));
        let copy = |text: &'static str| {
            div()
                .typed(Type::Ui)
                .line_height(prose())
                .text_color(t.ink_dim)
                .child(text)
        };
        let footer = div().flex().justify_end().gap(zpx(8.0)).pt(zpx(4.0));
        let rest: Vec<AnyElement> = match stalled {
            Some((outcome, retry)) => {
                let owners = self.owner_state(cx);
                let publishing = retry.publishing;
                let github_error = outcome.github_error.clone().map(UiError::from);
                let enabled = !publishing && self.retry_target(cx).is_some();
                let fields = div()
                    .flex()
                    .items_end()
                    .gap(zpx(8.0))
                    .child(
                        div().min_w_0().flex_1().child(hyprlayer_ui::card::labeled(
                            "Owner",
                            hyprlayer_ui::select::select(
                                "add-retry-owner",
                                retry.owner.as_deref().unwrap_or_default(),
                                owner_choices(owners.list()),
                                publishing,
                                &self.menus,
                                {
                                    let this = this.clone();
                                    hyprlayer_ui::segmented::pick(move |v, _, cx| {
                                        let v = v.to_string();
                                        let _ = this.update(cx, |w, cx| {
                                            if let Phase::Stalled { retry, .. } = &mut w.phase {
                                                retry.owner = Some(v);
                                            }
                                            cx.notify();
                                        });
                                    })
                                },
                                cx,
                            )
                            .w_full(),
                            cx,
                        )),
                    )
                    .child(div().min_w_0().flex_1().child(hyprlayer_ui::card::labeled(
                        "Repository name",
                        input(
                            "add-retry-name",
                            &self.inputs.retry_name,
                            true,
                            publishing,
                            window,
                            cx,
                        ),
                        cx,
                    )));
                github_error
                    .map(|e| crate::error::error_note("add-github-error", &e, None, cx).into_any_element())
                    .into_iter()
                    .chain(retry.error.as_ref().map(|e| {
                        let dismiss = on(&this, |w, _, cx| {
                            if let Phase::Stalled { retry, .. } = &mut w.phase {
                                retry.error = None;
                            }
                            cx.notify();
                        });
                        crate::error::error_note("add-retry-error", e, Some(dismiss), cx).into_any_element()
                    }))
                    .chain([
                        copy("The project is added and usable — only the GitHub step is outstanding.")
                            .into_any_element(),
                        fields.into_any_element(),
                        footer
                            .child(hyprlayer_ui::button::ghost_button(
                                "add-open-project",
                                "Open project",
                                publishing,
                                on(&this, |w, window, cx| w.open_stalled(window, cx)),
                                cx,
                            ))
                            .child(hyprlayer_ui::button::primary_button(
                                "add-retry",
                                "Try GitHub again",
                                !enabled,
                                publishing,
                                on(&this, |w, window, cx| w.retry(window, cx)),
                                cx,
                            ))
                            .into_any_element(),
                    ])
                    .collect()
            }
            None => {
                let can_cancel = self.can_cancel_wait(cx);
                let busy_label = self
                    .waiting_for
                    .as_deref()
                    .unwrap_or_else(|| form.labels().1);
                let footer = if can_cancel {
                    footer.child(hyprlayer_ui::button::ghost_button(
                        "add-cancel",
                        "Cancel",
                        self.cancelling,
                        on(&this, |w, _, cx| w.cancel_waiting(cx)),
                        cx,
                    ))
                } else {
                    footer
                };
                let note = if can_cancel {
                    "Cancelling now removes the new folder and leaves nothing behind."
                } else {
                    "Everything up to this point is already on disk. Closing now leaves the repository where it is."
                };
                vec![
                    copy(note).into_any_element(),
                    footer
                        .child(hyprlayer_ui::button::primary_button(
                            "add-busy",
                            busy_label,
                            true,
                            true,
                            hyprlayer_ui::button::click(|_, _| {}),
                            cx,
                        ))
                        .into_any_element(),
                ]
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .child(list)
            .children(rest)
    }

    fn render_footer(&self, form: &Form, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let pending = form.pending;
        let can_cancel = self.can_cancel_wait(cx);
        let (id, label, enabled) = self.primary(form, cx);
        let (left_id, left_label, left_disabled, left): (&'static str, &'static str, bool, Click) =
            match self.phase {
                Phase::Repository => (
                    "add-cancel",
                    "Cancel",
                    pending,
                    on(&this, |w, window, cx| w.close(window, cx)),
                ),
                _ if can_cancel => (
                    "add-cancel",
                    "Cancel",
                    self.cancelling,
                    on(&this, |w, _, cx| w.cancel_waiting(cx)),
                ),
                _ => (
                    "add-back",
                    "Back",
                    pending,
                    on(&this, |w, window, cx| w.back(window, cx)),
                ),
            };
        let busy = pending && (id == "add-submit");
        let commit = if id == "add-next" {
            on(&this, |w, window, cx| w.next(window, cx))
        } else {
            on(&this, |w, window, cx| w.send(window, cx))
        };
        div()
            .flex()
            .justify_end()
            .gap(zpx(8.0))
            .pt(zpx(4.0))
            .child(hyprlayer_ui::button::ghost_button(
                left_id,
                left_label,
                left_disabled,
                left,
                cx,
            ))
            .child(hyprlayer_ui::button::primary_button(
                id, &label, !enabled, busy, commit, cx,
            ))
    }
}

/// `className="px-2 py-1 text-ui"` on a `Button`.
fn compact<E: gpui::Styled>(button: E) -> E {
    button
        .h(zpx(26.0))
        .px(zpx(8.0))
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
}

impl Render for AddProject {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = self.form(cx);
        let this = cx.weak_entity();
        let busy_panel = matches!(self.phase, Phase::Creating { .. } | Phase::Stalled { .. });
        let body: Vec<AnyElement> = match self.phase {
            Phase::Repository => self.render_repository(&form, window, cx),
            Phase::Thoughts => vec![self.render_thoughts(&form, window, cx).into_any_element()],
            Phase::Creating { .. } | Phase::Stalled { .. } => {
                vec![self.render_progress(&form, window, cx).into_any_element()]
            }
        };
        let error = self.submit.error.as_ref().filter(|_| !busy_panel).map(|e| {
            let dismiss = on(&this, |w, _, cx| {
                w.submit.error = None;
                cx.notify();
            });
            let setup_step = match e.code.as_str() {
                "thoughts_need_developer_mode" => {
                    Some(hyprlayer_client::setup::SetupStep::Thoughts)
                }
                "binary_too_old" => Some(hyprlayer_client::setup::SetupStep::Clis),
                _ => None,
            };
            div()
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(crate::error::error_note("add-error", e, Some(dismiss), cx))
                .children(setup_step.map(|step| {
                    div().flex().child(tracked(
                        "add-error-open-setup",
                        hyprlayer_ui::button::button(
                            "add-error-open-setup",
                            "Open setup",
                            hyprlayer_ui::button::Variant::Subtle,
                            hyprlayer_ui::theme::Ground::Panel,
                            cx,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.dismiss(window, cx);
                                let _ = this.nav.update(cx, |_, cx| {
                                    cx.emit(crate::navigation::NavEvent::OpenSetup(
                                        hyprlayer_client::setup::SetupStart::At(step),
                                    ));
                                });
                            },
                        )),
                    ))
                }))
        });
        tracked(
            "add-project",
            div()
                .id("add-project")
                .relative()
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, _, cx| {
                    if e.keystroke.key == "escape"
                        && !e.keystroke.modifiers.modified()
                        && this.menus.read(cx).open.is_none()
                        && this.can_cancel_wait(cx)
                    {
                        this.cancel_waiting(cx);
                        cx.stop_propagation();
                    }
                }))
                // `DropdownSelect`: Escape closes only the open list.
                .on_action(cx.listener(|this, _: &Cancel, _, cx| {
                    if this.menus.read(cx).open.is_some() {
                        this.menus.update(cx, |m, cx| {
                            m.open = None;
                            cx.notify();
                        });
                    } else if this.can_cancel_wait(cx) {
                        this.cancel_waiting(cx);
                    } else {
                        cx.propagate();
                    }
                }))
                .w_full()
                .pt(zpx(20.0))
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .children(body)
                .children(error)
                .when(!busy_panel, |el| el.child(self.render_footer(&form, cx))),
        )
    }
}
