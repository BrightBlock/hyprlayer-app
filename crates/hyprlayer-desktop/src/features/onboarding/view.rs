//! `WizardFrame`, `StepShell` and the four steps' bodies.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Div, ElementId, Entity, Font, FontWeight, HighlightStyle, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Rems, Render, Rgba,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, StyledText,
    Transformation, Window, div, font, linear_color_stop, linear_gradient, relative, size, svg,
};
use gpui_component::spinner::Spinner;
use gpui_component::{Sizable as _, TitleBar};
use hyprlayer_core::process::binaries::BinaryState;
use hyprlayer_core::runtime::settings_service::CliInstallMethod;
use hyprlayer_ui::art;
use hyprlayer_ui::brand::mark;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::input::{Input, InputState};
use hyprlayer_ui::scale::{BASE_REM, zpx};
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::{Mode, Onboarding, Phase, Step, hyprlayer};
use crate::error::UiError;
use crate::features::terminal::TerminalView;
use crate::navigation::titlebar::left_inset;

const STEPS: [&str; 4] = ["Your name", "Hyprlayer CLI", "AI agents", "Thoughts"];
const AGENTS_TITLE: &str = "Link your agents";
const AGENTS_LEDE: &str = "Hyprlayer's agents, skills and commands are installed once and shared by Claude Code and Codex.";
const REDETECT_HINT: &str = "Still missing? Restart the app, or use “Locate…” below.";

fn machine() -> &'static str {
    if cfg!(target_os = "macos") {
        "Mac"
    } else {
        "computer"
    }
}

/// One text with the `true` parts in mono: separate elements wouldn't share a baseline.
fn inline(parts: &[(&str, bool)]) -> StyledText {
    let text: String = parts.iter().map(|&(part, _)| part).collect();
    let mono: Vec<_> = parts
        .iter()
        .scan(0, |end, &(part, is_mono)| {
            let start = *end;
            *end += part.len();
            Some((start..*end, is_mono))
        })
        .filter(|(range, is_mono)| *is_mono && !range.is_empty())
        .map(|(range, _)| range)
        .collect();
    // A family override only lands on a run it covers whole, so the highlights split the runs.
    StyledText::new(text)
        .with_highlights(mono.iter().map(|r| (r.clone(), HighlightStyle::default())))
        .with_font_family_overrides(mono.into_iter().map(|r| (r, fonts::MONO.into())))
}

use crate::format::plural;

/// In CSS pixels at zoom 1; callers size with `zpx`, so a width follows zoom as the text does.
fn text_width(text: &str, token: Type, weight: FontWeight, cx: &App) -> f32 {
    let spec = token.spec();
    let system = cx.text_system();
    let id = system.resolve_font(&Font {
        weight,
        ..font(spec.family)
    });
    text.chars()
        .map(|c| f32::from(system.layout_width(id, gpui::px(spec.size), c)))
        .sum()
}

/// The webview's min-content width: its widest run between spaces and after hyphens. GPUI
/// takes a text's whole line as its minimum, so without this the flex row sizes differently.
fn min_content(text: &str, token: Type, weight: FontWeight, cx: &App) -> Rems {
    zpx(text
        .split_inclusive(|c: char| c == '-' || c.is_whitespace())
        .map(|run| text_width(run.trim_end(), token, weight, cx).ceil())
        .fold(0.0, f32::max))
}

/// Text that wraps as the webview's does: GPUI's wrapper counts a line's trailing space
/// against the width, so a negative margin lets the box run one space past its column.
fn hung(text: String, token: Type, weight: FontWeight, cx: &App) -> Div {
    let space = text_width(" ", token, weight, cx);
    div()
        .mr(zpx(-space))
        .min_w(min_content(&text, token, weight, cx))
        .typed(token)
        .font_weight(weight)
        .child(text)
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

/// `BlankArt` with the wizard fade: the art tinted toward the surface, anchored at the bottom.
fn blank_art(step: Step, t: Tokens) -> Div {
    let (path, mirror) = match step {
        Step::Name => (art::FIRST_RUN, false),
        Step::Cli => (art::SESSION, false),
        Step::Agents => (art::LIBRARY, false),
        Step::Thoughts => (art::FIRST_RUN, true),
    };
    let ink = mix(t.ink, t.surface, 0.88);
    let faded = t.surface.opacity(0.8);
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .child(
            svg()
                .absolute()
                .left_0()
                .bottom_0()
                .w_full()
                .aspect_ratio(1440.0 / 940.0)
                .path(path)
                .text_color(ink)
                .when(mirror, |s| {
                    s.with_transformation(Transformation::scale(size(-1.0, 1.0)))
                }),
        )
        // The webview's three-stop fade, as one two-stop gradient per half.
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(relative(0.5))
                .bg(linear_gradient(
                    90.0,
                    linear_color_stop(t.surface, 0.6),
                    linear_color_stop(faded, 1.0),
                )),
        )
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(0.5))
                .w(relative(0.5))
                .bg(linear_gradient(
                    90.0,
                    linear_color_stop(faded, 0.0),
                    linear_color_stop(t.surface.opacity(0.0), 0.52),
                )),
        )
}

/// `Card` with `CARD_CLASS`.
fn card(t: Tokens) -> Div {
    div()
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel.opacity(0.9))
        .px(zpx(20.0))
        .py(zpx(18.0))
        .flex()
        .flex_col()
}

fn check_dot(t: Tokens) -> Div {
    div()
        .size(zpx(18.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(t.ok)
        .text_color(t.accent_ink)
        .child(icon(Key::Check, IconSize::Xs))
}

fn spinner(t: Tokens) -> impl IntoElement {
    Spinner::new().small().color(t.ink_dim)
}

/// `Button`: ghost or primary at the default size.
fn button(
    id: impl Into<ElementId>,
    primary: bool,
    enabled: bool,
    ground: Ground,
    t: Tokens,
) -> Stateful<Div> {
    let el = div()
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(8.0))
        .px(zpx(12.0))
        .py(zpx(6.0))
        .rounded(zpx(3.0))
        .border_1()
        .typed(Type::Body)
        .font_weight(FontWeight::MEDIUM);
    let (border, bg, ink, hover) = if primary {
        (t.accent, t.accent, t.accent_ink, t.accent_hover)
    } else {
        (t.edge, t.fill(ground), t.ink, t.edge.opacity(0.6))
    };
    let el = el.border_color(border).bg(bg).text_color(ink);
    if enabled {
        el.cursor_pointer().hover(move |s| s.bg(hover))
    } else {
        el.opacity(0.5)
    }
}

/// `BLANK_CTA`: the wizard's 38px primary.
fn cta(id: &'static str, enabled: bool, t: Tokens) -> Stateful<Div> {
    button(id, true, enabled, Ground::Surface, t)
        .h(zpx(38.0))
        .px(zpx(16.0))
        .py_0()
        .font_weight(FontWeight::SEMIBOLD)
}

fn field(label: &'static str, t: Tokens) -> Div {
    div().flex().flex_col().child(
        div()
            .mb(zpx(4.0))
            .typed(Type::Ui)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.ink_dim)
            .child(label),
    )
}

fn error_note(error: &UiError, dismiss: Option<Stateful<Div>>, t: Tokens) -> Div {
    let dismissable = dismiss.is_some();
    div()
        .relative()
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.bad.opacity(0.3))
        .bg(t.bad.opacity(0.1))
        .p(zpx(12.0))
        .typed(Type::Body)
        .children(dismiss)
        .child(
            div()
                .text_color(t.bad)
                .when(dismissable, |el| el.pr(zpx(20.0)))
                .child(error.message.clone()),
        )
        .children(
            error
                .remedy
                .clone()
                .map(|r| div().mt(zpx(4.0)).text_color(t.ink_dim).child(r)),
        )
}

fn terminal_box(view: &Entity<TerminalView>, height: f32, t: Tokens) -> Div {
    div()
        .relative()
        .h(zpx(height))
        .overflow_hidden()
        .rounded(zpx(8.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.surface)
        .child(view.clone())
}

struct Shell {
    title: &'static str,
    lede: Option<AnyElement>,
    body: AnyElement,
    back: bool,
    /// `Some(enabled)` shows Next.
    next: Option<bool>,
    footer: Option<AnyElement>,
}

impl Onboarding {
    /// `WizardFrame`'s header is the window's title bar, traffic lights inset as the shell's are.
    fn render_frame(&self, window: &Window, cx: &mut Context<Self>) -> TitleBar {
        let t = tokens(cx);
        let progress = STEPS.iter().enumerate().map(|(i, label)| {
            let n = i as u8 + 1;
            let at = self.step as u8;
            div()
                .flex()
                .items_center()
                .gap(zpx(4.0))
                .when(n < at, |el| {
                    el.text_color(t.ink_dim)
                        .child(icon(Key::Check, IconSize::Xs))
                })
                .when(n == at, |el| {
                    el.font_weight(FontWeight::SEMIBOLD).text_color(t.ink)
                })
                .when(n > at, |el| el.text_color(t.ink_4))
                .child(*label)
        });
        let zoom = f32::from(window.rem_size()) / BASE_REM;
        let bar = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(zpx(22.0))
                    .typed(Type::UiSm)
                    .children(progress),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(svg().size(zpx(20.0)).path(art::MARK).text_color(t.accent))
                    .child(
                        div()
                            .typed(Type::Ui)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child("Hyprlayer"),
                    )
                    .child(div().typed(Type::Ui).text_color(t.ink_4).child("· setup")),
            )
            .child(div().flex_1())
            .child(tracked(
                "setup-exit",
                div()
                    .id("setup-exit")
                    .relative()
                    .h_full()
                    .px(zpx(12.0))
                    .flex()
                    .items_center()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    // Its own press, so a click never starts a window move.
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(|this, _, _, cx| this.exit(cx)))
                    .child("Exit setup"),
            ));
        TitleBar::new()
            .h(zpx(40.0))
            .pl(left_inset(zoom, window))
            .bg(t.panel)
            .border_color(t.edge)
            .on_close_window(|_, _, cx| cx.quit())
            .child(bar)
    }

    /// `Step`: the serif title, the lede, the body and Back / ↵ / Next.
    fn render_shell(&self, shell: Shell, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let hint = shell.next == Some(true);
        let next = match (shell.footer, shell.next) {
            (Some(footer), _) => Some(footer),
            (None, Some(enabled)) => Some(
                tracked(
                    "setup-next",
                    cta("setup-next", enabled, t)
                        .when(enabled, |el| {
                            el.on_click(cx.listener(|this, _, window, cx| this.next(window, cx)))
                        })
                        .child("Next")
                        .child(icon(Key::ArrowRight, IconSize::Sm)),
                )
                .into_any_element(),
            ),
            (None, None) => None,
        };
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .mb(zpx(16.0))
                    .typed(Type::Display)
                    .text_color(t.ink)
                    .child(shell.title),
            )
            .children(shell.lede.map(|lede| {
                div()
                    .mb(zpx(24.0))
                    .max_w(zpx(520.0))
                    .typed(Type::BodyLg)
                    .text_color(t.ink_dim)
                    .child(lede)
            }))
            .child(shell.body)
            .child(
                div()
                    .mt(zpx(26.0))
                    .flex()
                    .items_center()
                    .gap(zpx(10.0))
                    .when(shell.back, |el| {
                        el.child(tracked(
                            "setup-back",
                            div()
                                .id("setup-back")
                                .relative()
                                .h(zpx(38.0))
                                .px(zpx(10.0))
                                .flex()
                                .items_center()
                                .gap(zpx(8.0))
                                .typed(Type::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink_dim)
                                .cursor_pointer()
                                .hover(move |s| s.text_color(t.ink))
                                .on_click(cx.listener(|this, _, window, cx| this.back(window, cx)))
                                .child(icon(Key::ArrowLeft, IconSize::Sm))
                                .child("Back"),
                        ))
                    })
                    .child(div().flex_1())
                    .when(hint, |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(zpx(6.0))
                                .typed(Type::UiSm)
                                .text_color(t.ink_4)
                                .child(
                                    div()
                                        .rounded(zpx(3.0))
                                        .border_1()
                                        .border_color(t.edge)
                                        .bg(t.panel.opacity(0.7))
                                        .px(zpx(6.0))
                                        .py(zpx(2.0))
                                        .typed(Type::Meta)
                                        .text_color(t.ink_dim)
                                        .child("↵"),
                                )
                                .child(div().min_w_0().child("to continue")),
                        )
                    })
                    .children(next),
            )
    }

    fn name_step(&self, window: &Window, cx: &mut Context<Self>) -> Shell {
        let t = tokens(cx);
        let enabled = self.can_continue(cx);
        let name = hyprlayer_ui::field::input(&self.name, window, cx);
        Shell {
            title: "Your name",
            lede: None,
            body: card(t)
                .child(field("Name", t).child(div().w(zpx(320.0)).child(name)))
                .into_any_element(),
            back: false,
            next: Some(enabled),
            footer: None,
        }
    }

    fn cli_step(&self, cx: &mut Context<Self>) -> Shell {
        let t = tokens(cx);
        let lede = inline(&[
            ("The app drives every agent through the ", false),
            ("hyprlayer", true),
            (" command.", false),
        ])
        .into_any_element();
        let loaded = self.bootstrap.read(cx).last().is_some();
        let hl = self.binaries(cx).and_then(hyprlayer).cloned();
        let ok = hl.as_ref().is_some_and(|b| b.state == BinaryState::Ok);
        let body = match (loaded, hl.filter(|_| ok)) {
            (false, _) => card(t)
                .items_center()
                .justify_center()
                .py(zpx(48.0))
                .child(spinner(t))
                .into_any_element(),
            (true, Some(hl)) => card(t)
                .gap(zpx(12.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(12.0))
                        .child(check_dot(t))
                        .child(
                            div()
                                .min_w_0()
                                .typed(Type::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child("Hyprlayer CLI is installed"),
                        ),
                )
                .child({
                    let found = match &hl.version {
                        Some(v) => format!("Found v{v}"),
                        None => "Found the CLI".into(),
                    };
                    let path = hl.path.as_deref().unwrap_or_default();
                    let at = if path.is_empty() { "" } else { " at " };
                    div()
                        .typed(Type::Body)
                        .text_color(t.ink_dim)
                        .child(inline(&[
                            (&found, false),
                            (at, false),
                            (path, true),
                            (".", false),
                        ]))
                })
                .into_any_element(),
            (true, None) => self.install_picker(cx).into_any_element(),
        };
        Shell {
            title: "Install the CLI",
            lede: Some(lede),
            body,
            back: true,
            next: loaded.then_some(ok),
            footer: None,
        }
    }

    fn install_picker(&self, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let cli = &self.cli;
        let all: Vec<CliInstallMethod> = match &cli.methods {
            Some(Ok(m)) => m.clone(),
            _ => Vec::new(),
        };
        let available: Vec<CliInstallMethod> =
            all.iter().filter(|m| m.available).cloned().collect();
        let fetching = !self.bootstrap.read(cx).settled();
        let missing_after = (cli.installed || cli.terminal_exited) && !fetching && !cli.redetecting;
        let warn = missing_after.then(|| {
            card(t)
                .gap(zpx(8.0))
                .border_color(t.warn.opacity(0.4))
                .child(div().typed(Type::Body).text_color(t.ink).child(inline(&[
                    ("The installer finished, but ", false),
                    ("hyprlayer", true),
                    (" isn't detected yet.", false),
                ])))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(tracked(
                            "setup-redetect",
                            button("setup-redetect", false, !cli.redetecting, Ground::Panel, t)
                                .on_click(cx.listener(|this, _, _, cx| this.redetect(cx)))
                                .when(cli.redetecting, |el| el.child(spinner(t)))
                                .child("Re-detect"),
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .typed(Type::Ui)
                                .text_color(t.ink_dim)
                                .child(REDETECT_HINT),
                        ),
                )
        });
        let installer = match (&cli.terminal, &cli.methods, cli.installing) {
            (Some((method, view)), _, _) => {
            div()
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(div().typed(Type::Body).text_color(t.ink_dim).child(format!(
                    "Installing with {}. Enter your password if it asks for one.",
                    method.label
                )))
                .child(terminal_box(view, 256.0, t))
                .when(cli.terminal_exited, |el| {
                    el.child(
                        div().flex().child(tracked(
                            "setup-terminal-back",
                            button("setup-terminal-back", false, true, Ground::Panel, t)
                                .on_click(cx.listener(|this, _, _, cx| this.close_install(cx)))
                                .child("Back"),
                        )),
                    )
                })
        }
            (None, None, _) => {
            div()
                .flex()
                .items_center()
                .justify_center()
                .py(zpx(24.0))
                .child(spinner(t))
        }
            (None, Some(_), Some(id)) => {
            let label = all
                .iter()
                .find(|m| m.id == id)
                .map(|m| format!(" with {}", m.label))
                .unwrap_or_default();
            div()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .py(zpx(8.0))
                .typed(Type::Body)
                .text_color(t.ink_dim)
                .child(spinner(t))
                .child(div().min_w_0().child(format!("Installing{label}…")))
        }
            (None, Some(_), None) if !available.is_empty() => {
            let labels = available
                .iter()
                .map(|m| m.label.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let buttons = available.iter().map(|m| {
                let key = format!("setup-install:{}", method_key(m));
                let method = m.clone();
                tracked(
                    key.clone(),
                    button(SharedString::from(key), true, true, Ground::Panel, t)
                        .h(zpx(34.0))
                        .py_0()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.install(method.clone(), window, cx)
                        }))
                        .child(format!("Install with {}", m.label)),
                )
            });
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(zpx(12.0))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .typed(Type::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child("Install with a package manager"),
                        )
                        .child(
                            div()
                                .mt(zpx(2.0))
                                .typed(Type::UiSm)
                                .text_color(t.ink_dim)
                                .child(format!("{labels} found on this {}.", machine())),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap(zpx(8.0))
                        .children(buttons),
                )
        }
            (None, Some(_), None) => {
            div()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(
                    div()
                        .typed(Type::Body)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .child("Install with a package manager"),
                )
                .child(div().typed(Type::Body).text_color(t.ink_dim).child(
                    "No supported package manager was found on your system. Install one of the options below, or point Hyprlayer at an existing install.",
                ))
        }
        };
        let rows = all.iter().map(|m| {
            let key = format!("setup-copy:{}", method_key(m));
            let method = m.clone();
            let copied = cli.copied == Some(m.id);
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(zpx(12.0))
                .rounded(zpx(6.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .p(zpx(8.0))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(zpx(8.0))
                                .child(
                                    div()
                                        .typed(Type::Ui)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.ink)
                                        .child(m.label.clone()),
                                )
                                .when(!m.available, |el| {
                                    el.child(
                                        div()
                                            .rounded(zpx(3.0))
                                            .px(zpx(6.0))
                                            .py(zpx(2.0))
                                            .bg(t.warn.opacity(0.15))
                                            .typed(Type::Ui)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.warn_ink)
                                            .child("not installed"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .mt(zpx(2.0))
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .truncate()
                                .child(m.command.clone()),
                        ),
                )
                .child(tracked(
                    key.clone(),
                    button(SharedString::from(key), false, true, Ground::Panel, t)
                        .typed(Type::Ui)
                        .on_click(cx.listener(move |this, _, _, cx| this.copy(&method, cx)))
                        .child(icon(Key::Copy, IconSize::Sm))
                        .child(if copied { "Copied" } else { "Copy" }),
                ))
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .children(warn)
            .child(
                card(t)
                    .gap(zpx(12.0))
                    .child(installer)
                    .children(cli.install_error.clone().map(|e| {
                        div()
                            .typed(Type::Ui)
                            .text_color(t.bad_ink)
                            .child(format!("Couldn't install: {e}"))
                    })),
            )
            .child(
                card(t)
                    .gap(zpx(12.0))
                    .child(
                        div()
                            .typed(Type::Body)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child("Or set it up yourself"),
                    )
                    .when(!all.is_empty(), |el| {
                        el.child(div().flex().flex_col().gap(zpx(8.0)).children(rows))
                    })
                    .child(div().typed(Type::Ui).text_color(t.ink_dim).child(
                        "Run one in a terminal, then come back to this window: Hyprlayer finds the CLI on its own.",
                    ))
                    .child(
                        div().pt(zpx(4.0)).flex().child(tracked(
                            "setup-locate",
                            button("setup-locate", false, !cli.locating, Ground::Panel, t)
                                .on_click(cx.listener(|this, _, window, cx| this.locate(window, cx)))
                                .child(if cli.locating {
                                    spinner(t).into_any_element()
                                } else {
                                    icon(Key::Folder, IconSize::Sm).into_any_element()
                                })
                                .child("Locate existing install…"),
                        )),
                    )
                    .children(cli.locate_error.clone().map(|e| {
                        div()
                            .typed(Type::Ui)
                            .text_color(t.bad_ink)
                            .child(format!("Couldn't save the path: {e}"))
                    })),
            )
    }

    fn agents_step(&self, cx: &mut Context<Self>) -> Shell {
        let t = tokens(cx);
        let lede = Some(AGENTS_LEDE.into_any_element());
        let centered = |label: &'static str| {
            card(t)
                .flex_row()
                .items_center()
                .justify_center()
                .gap(zpx(8.0))
                .py(zpx(48.0))
                .typed(Type::Body)
                .text_color(t.ink_dim)
                .child(spinner(t))
                .child(div().min_w_0().child(label))
                .into_any_element()
        };
        let repair = |primary: bool, label: &'static str, cx: &mut Context<Self>| {
            tracked(
                "setup-repair",
                button("setup-repair", primary, true, Ground::Panel, t)
                    .on_click(cx.listener(|this, _, window, cx| this.repair(window, cx)))
                    .when(!primary, |el| el.child(icon(Key::Tool, IconSize::Sm)))
                    .child(label),
            )
        };
        let body = match (&self.agents.status, &self.agents.phase) {
            (_, Phase::Checking) => centered("Checking status…"),
            (None, _) => centered("Setting up Claude Code and Codex agents…"),
            (Some(_), Phase::Running(view)) => div()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(card(t).child(
                    div().typed(Type::Body).text_color(t.ink_dim).child(
                        "Repairing the shared Claude Code and Codex agent installation.",
                    ),
                ))
                .child(terminal_box(view, 320.0, t))
                .into_any_element(),
            (Some(Ok(s)), _) if s.installed => {
                let rows = s.platforms.iter().map(|p| {
                    let counts = self
                        .agents
                        .counts
                        .as_ref()
                        .and_then(|c| c.iter().find(|c| c.platform_id == p.id));
                    let brand = crate::format::harness_brand(&p.id);
                    let path = p
                        .location
                        .as_ref()
                        .map(|l| format!("{}/agents", l.trim_end_matches('/')));
                    let counts = counts.map(|c| {
                        format!(
                            "{} · {}",
                            plural(c.agents, "agent"),
                            plural(c.skills, "skill")
                        )
                    });
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(12.0))
                        .border_t_1()
                        .border_color(t.edge_2)
                        .py(zpx(10.0))
                        .child(div().text_color(t.ink).child(mark(brand, IconSize::Sm)))
                        .child(
                            hung(p.name.clone(), Type::Body, FontWeight::SEMIBOLD, cx)
                                .w(zpx(104.0))
                                .text_color(t.ink),
                        )
                        .children(path.map(|path| {
                            div()
                                .flex_1()
                                .min_w(min_content(&path, Type::Meta, FontWeight::NORMAL, cx))
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(path)
                        }))
                        .children(counts.map(|counts| {
                            hung(counts, Type::Meta, FontWeight::NORMAL, cx).text_color(t.ink_dim)
                        }))
                        .child(if p.installed {
                            div().text_color(t.ok).child(icon(Key::Check, IconSize::Sm))
                        } else {
                            div().text_color(t.warn_ink).child(icon(Key::Warning, IconSize::Sm))
                        })
                });
                let fallback = s.platforms.is_empty().then(|| {
                    div()
                        .border_t_1()
                        .border_color(t.edge_2)
                        .py(zpx(10.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(format!(
                            "{} reported ready. Update the Hyprlayer CLI to see separate Claude Code and Codex link status.",
                            s.agent_tool.as_deref().unwrap_or("Agent files")
                        ))
                });
                card(t)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(12.0))
                            .pb(zpx(14.0))
                            .child(check_dot(t))
                            .child(
                                div()
                                    .min_w_0()
                                    .typed(Type::Body)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child("Claude Code and Codex agents are ready"),
                            ),
                    )
                    .children(rows)
                    .children(fallback)
                    .child(
                        div()
                            .border_t_1()
                            .border_color(t.edge_2)
                            .pt(zpx(14.0))
                            .flex()
                            .child(repair(false, "Repair installation", cx)),
                    )
                    .into_any_element()
            }
            (Some(Ok(s)), _) => card(t)
                .gap(zpx(12.0))
                .child(
                    tracked(
                        "setup-agents-unlinked",
                        div()
                            .relative()
                            .typed(Type::Body)
                            .text_color(t.ink_dim)
                            .child(format!(
                                "{} Repair setup reinstalls the links.",
                                crate::format::unlinked_agents(s)
                            )),
                    ),
                )
                .child(div().flex().child(repair(true, "Repair setup", cx)))
                .into_any_element(),
            (Some(Err(e)), _) => card(t)
                .gap(zpx(12.0))
                .child(div().typed(Type::Body).text_color(t.ink_dim).child(
                    "Hyprlayer couldn't read the agent links. Repair the shared installation to link Hyprlayer's agents into both Claude Code and Codex.",
                ))
                .child(error_note(e, None, t))
                .child(div().flex().child(repair(true, "Repair setup", cx)))
                .into_any_element(),
        };
        Shell {
            title: AGENTS_TITLE,
            lede,
            body,
            back: true,
            // No Next until the first status read lands.
            next: self.agents.status.is_some().then(|| self.agents_ok()),
            footer: None,
        }
    }

    fn path_field(
        &self,
        input: &Entity<InputState>,
        id: &'static str,
        title: &'static str,
        ground: Ground,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let busy = self.thoughts.busy;
        let target = input.clone();
        div()
            .flex()
            .gap(zpx(8.0))
            .child(
                div().flex_1().child(
                    Input::new(input)
                        .text_size(Type::Meta.size())
                        .font_family(Type::Meta.spec().family),
                ),
            )
            .child(tracked(
                id,
                button(id, false, !busy, ground, t)
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            this.browse(target.clone(), title, window, cx)
                        }))
                    })
                    .child("Browse"),
            ))
    }

    fn thoughts_step(&self, cx: &mut Context<Self>) -> Shell {
        let t = tokens(cx);
        let th = &self.thoughts;
        let configured = self.configured(cx);
        let found =
            matches!(&th.probe, Some(Ok(p)) if p.is_git_repo) && th.mode == Some(Mode::Disk);
        let check_line = |text: StyledText| {
            div()
                .flex()
                .items_start()
                .typed(Type::Ui)
                .text_color(t.ink)
                .child(
                    div()
                        .mt(zpx(1.0))
                        .mr(zpx(4.0))
                        .child(icon(Key::Check, IconSize::Sm)),
                )
                .child(div().flex_1().min_w_0().child(text))
        };
        let note = match (configured, found) {
            (true, _) => Some(check_line(inline(&[(
                "Your thoughts repository is already set up. Keep it, or select a different one below and Hyprlayer will switch to it.",
                false,
            )]))),
            (false, true) => {
                let location = self.default_location();
                Some(check_line(inline(&[
                    ("Using the existing thoughts repo at ", false),
                    (&location, true),
                    (".", false),
                ])))
            }
            (false, false) => None,
        };
        let picker = match th.mode {
            None => div()
                .flex()
                .justify_center()
                .py(zpx(24.0))
                .child(spinner(t))
                .into_any_element(),
            Some(mode) => {
                let cards = [
                    (
                        Mode::Create,
                        "create",
                        "Create new",
                        Key::CirclePlus,
                        "Start an empty git repo for your notes".to_string(),
                    ),
                    (
                        Mode::Clone,
                        "clone",
                        "Clone from GitHub",
                        Key::Github,
                        "Pull an existing thoughts repo".to_string(),
                    ),
                    (
                        Mode::Disk,
                        "disk",
                        "Open existing folder",
                        Key::Folder,
                        format!("Use a repo already on this {}", machine()),
                    ),
                ]
                .into_iter()
                .map(|(m, name, label, glyph, description)| {
                    let key = format!("setup-mode:{name}");
                    let selected = m == mode;
                    tracked(
                        key.clone(),
                        div()
                            .id(SharedString::from(key))
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(zpx(6.0))
                            .rounded(zpx(5.0))
                            .p(zpx(12.0))
                            .when(selected, |el| {
                                el.border_2().border_color(t.ink).bg(t.panel).p(zpx(11.0))
                            })
                            .when(!selected, |el| {
                                el.border_1()
                                    .border_color(t.edge)
                                    .bg(t.panel.opacity(0.9))
                                    .hover(move |s| s.bg(t.panel))
                            })
                            .when(th.busy, |el| el.opacity(0.5))
                            .when(!th.busy, |el| {
                                el.cursor_pointer().on_click(cx.listener(
                                    move |this, _, window, cx| this.set_mode(m, window, cx),
                                ))
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(zpx(8.0))
                                    .typed(Type::Body)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child(icon(glyph, IconSize::Sm))
                                    .child(div().min_w_0().child(label)),
                            )
                            .child(
                                div()
                                    .typed(Type::UiSm)
                                    .text_color(t.ink_dim)
                                    .child(description),
                            ),
                    )
                })
                .collect::<Vec<_>>();
                let fields = match mode {
                    Mode::Create => card(t)
                        .child(field("Location", t).child(self.path_field(
                            &th.create,
                            "setup-browse",
                            "Choose where to create the repo",
                            Ground::Panel,
                            cx,
                        )))
                        .into_any_element(),
                    Mode::Clone => div()
                        .flex()
                        .flex_col()
                        .gap(zpx(12.0))
                        .child(field("Repository URL", t).child(Input::new(&th.url)))
                        .child(field("Location", t).child(self.path_field(
                            &th.location,
                            "setup-browse",
                            "Choose where to clone",
                            Ground::Surface,
                            cx,
                        )))
                        .into_any_element(),
                    Mode::Disk => field("Local repository", t)
                        .child(self.path_field(
                            &th.disk,
                            "setup-browse",
                            "Select a git repository",
                            Ground::Surface,
                            cx,
                        ))
                        .into_any_element(),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(12.0))
                    .child(div().flex().gap(zpx(8.0)).children(cards))
                    .child(fields)
                    .into_any_element()
            }
        };
        let error = th.error.as_ref().map(|e| {
            let dismiss = tracked(
                "setup-error-dismiss",
                div()
                    .id("setup-error-dismiss")
                    .absolute()
                    .right(zpx(6.0))
                    .top(zpx(6.0))
                    .size(zpx(24.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(3.0))
                    .text_color(t.bad.opacity(0.7))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.bad.opacity(0.15)).text_color(t.bad))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.thoughts.error = None;
                        cx.notify();
                    }))
                    .child(icon(Key::Close, IconSize::Xs)),
            );
            error_note(e, Some(dismiss), t)
        });
        let can_submit = self.source(cx).is_some() && !th.busy;
        let footer = div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(tracked(
                "setup-skip",
                button("setup-skip", false, !th.busy, Ground::Surface, t)
                    .h(zpx(38.0))
                    .px(zpx(15.0))
                    .py_0()
                    .font_weight(FontWeight::SEMIBOLD)
                    .bg(t.panel.opacity(0.7))
                    .text_color(t.ink_2)
                    .when(!th.busy, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.exit(cx)))
                    })
                    .child(if configured {
                        "Keep current setup"
                    } else {
                        "Skip for now"
                    }),
            ))
            .child(tracked(
                "setup-submit",
                cta("setup-submit", can_submit, t)
                    .when(can_submit, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.set_up(cx)))
                    })
                    .when(th.busy, |el| el.child(spinner(t)))
                    .child(if th.busy { "Setting up…" } else { "Set up" }),
            ))
            .into_any_element();
        Shell {
            title: "Thoughts repository",
            lede: Some(
                "Hyprlayer stores your project notes, plans, and research in a git repository."
                    .into_any_element(),
            ),
            body: div()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .children(note)
                .child(picker)
                .children(error)
                .into_any_element(),
            back: true,
            next: None,
            footer: Some(footer),
        }
    }
}

fn method_key(m: &CliInstallMethod) -> String {
    format!("{:?}", m.id).to_lowercase()
}

impl gpui::Focusable for Onboarding {
    fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
        self.focus.clone()
    }
}

impl Render for Onboarding {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_pending(window, cx);
        let t = tokens(cx);
        let shell = match self.step {
            Step::Name => self.name_step(window, cx),
            Step::Cli => self.cli_step(cx),
            Step::Agents => self.agents_step(cx),
            Step::Thoughts => self.thoughts_step(cx),
        };
        let content = self.render_shell(shell, cx);
        tracked(
            "setup",
            div()
                .id("setup")
                .key_context("Setup")
                .track_focus(&self.focus)
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .bg(t.surface)
                .child(self.render_frame(window, cx))
                .child(
                    div()
                        .id("setup-body")
                        .relative()
                        .flex_1()
                        .min_h_0()
                        // Main-axis auto margins: taffy's cross-axis ones go negative on overflow and clip the top.
                        .flex()
                        .flex_col()
                        .overflow_y_scroll()
                        .bg(t.surface)
                        .child(blank_art(self.step, t))
                        .child(
                            div()
                                .relative()
                                .flex_none()
                                .my_auto()
                                .w(zpx(760.0))
                                .max_w_full()
                                .px(zpx(96.0))
                                .py(zpx(40.0))
                                .child(content),
                        ),
                ),
        )
    }
}
