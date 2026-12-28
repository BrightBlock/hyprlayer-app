//! The agent bundle's footer under the Workshop nav (`BundleFooter.tsx`, `bundleUpdate.ts`) and
//! its update dialogs (`AgentBundleDialogs.tsx`). The footer outlives a section switch, so an
//! update in flight keeps its state here.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div,
};
use gpui_component::WindowExt as _;
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::agent_bundle::BundleSource;
use hyprlayer_core::runtime::agents::{BundleReport, BundleStatus};
use hyprlayer_ui::dialog::{Size, sized};
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::Scope;
use super::chrome::Btn;
use super::skills::{call_in, relative_time, short_sha};
use crate::error::UiError;
use crate::navigation::OpenSettingsPage;
use crate::query::{Query, fetch};
use crate::services::Services;

/// `bundleChipState`.
#[derive(Clone, Debug, PartialEq)]
pub enum Chip {
    Unknown {
        label: &'static str,
        detail: &'static str,
    },
    /// The CLI answered, but the Claude Code and Codex agent links aren't all installed.
    NeedsRepair,
    UpToDate {
        label: Option<String>,
        last_checked_ms: Option<f64>,
        /// No desired version: the CLI is too old to name the bundle it wants.
        frozen: bool,
    },
    UpdateAvailable {
        from: Option<String>,
        to: String,
    },
}

impl Chip {
    pub fn of(status: Option<&BundleStatus>, loading: bool, error: bool) -> Self {
        match status.filter(|_| !error) {
            _ if loading => Self::Unknown {
                label: "Checking agents…",
                detail: "Checking for agent updates…",
            },
            None => Self::Unknown {
                label: "Can't check agents",
                detail: "The hyprlayer CLI did not answer. Click to try again.",
            },
            Some(s) if !s.manageable => Self::NeedsRepair,
            Some(status) => Self::ready(status),
        }
    }

    /// A manageable bundle's chip, once the read landed.
    fn ready(status: &BundleStatus) -> Self {
        let last_checked_ms = status.last_checked.map(|s| s * 1000.0);
        let from = status.installed_version.clone().or_else(|| {
            status
                .installed_sha
                .as_deref()
                .map(|s| short_sha(s).to_string())
        });
        let to = status.desired_version.clone().or_else(|| {
            status
                .latest_sha
                .as_deref()
                .map(|s| short_sha(s).to_string())
        });
        match to {
            Some(to) if status.update_available => Self::UpdateAvailable { from, to },
            _ => Self::UpToDate {
                label: from,
                last_checked_ms,
                frozen: status.desired_version.is_none(),
            },
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Unknown { .. } => "unknown",
            Self::NeedsRepair => "needsRepair",
            Self::UpToDate { frozen: true, .. } => "frozen",
            Self::UpToDate { .. } => "upToDate",
            Self::UpdateAvailable { .. } => "updateAvailable",
        }
    }
}

/// How an update ended, shown once as `AgentUpdateReport` or `AgentUpdateFailed`.
#[derive(Clone)]
enum Outcome {
    Report {
        report: BundleReport,
        from: Option<String>,
        to: Option<String>,
    },
    Failure {
        message: String,
        still_on: Option<String>,
    },
}

pub struct BundleFooter {
    pub services: Services,
    /// An update rewrites the bundle's agents and skills, so it invalidates these.
    pub scope: Scope,
    status: Entity<Query<(), BundleStatus>>,
    updating: bool,
    outcome: Option<Outcome>,
    details_open: bool,
}

use crate::format::now_ms;

impl BundleFooter {
    pub fn new(
        services: Services,
        scope: Scope,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let status = services.query(
            (),
            &[],
            fetch(|c: Arc<RpcClient>, ()| async move { c.agent_bundle_status().await }),
            cx,
        );
        cx.observe(&status, |_, _, cx| cx.notify()).detach();
        Self {
            services,
            scope,
            status,
            updating: false,
            outcome: None,
            details_open: false,
        }
    }

    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.scope = scope;
        cx.notify();
    }

    pub fn chip(&self, cx: &App) -> Chip {
        let q = self.status.read(cx);
        Chip::of(
            q.last(),
            q.last().is_none() && q.error().is_none(),
            q.error().is_some(),
        )
    }

    fn checking(&self, cx: &App) -> bool {
        !self.status.read(cx).settled()
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.status.update(cx, |q, cx| q.invalidate(cx));
    }

    /// `invalidateAgentBundle`.
    fn after_update(&mut self, cx: &mut Context<Self>) {
        self.status.update(cx, |q, cx| q.invalidate(cx));
        self.scope.agents.update(cx, |q, cx| q.invalidate(cx));
        self.scope.skills.update(cx, |q, cx| q.invalidate(cx));
        self.scope.agent_skills.update(cx, |q, cx| q.invalidate(cx));
    }

    /// `startUpdate`: latched while one runs, whichever section is showing.
    pub fn start_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.updating {
            return;
        }
        let (from, to) = match self.chip(cx) {
            Chip::UpdateAvailable { from, to } => (from, Some(to)),
            Chip::UpToDate { label, .. } => (label, None),
            Chip::Unknown { .. } | Chip::NeedsRepair => (None, None),
        };
        self.updating = true;
        self.outcome = None;
        cx.notify();
        call_in(
            &self.services,
            |c| async move { c.update_agent_bundle().await },
            move |this: &mut Self, result: Result<BundleReport, UiError>, window, cx| {
                this.updating = false;
                this.after_update(cx);
                this.outcome = Some(match result {
                    Ok(report) => Outcome::Report { report, from, to },
                    Err(e) => Outcome::Failure {
                        message: e.message,
                        still_on: from,
                    },
                });
                this.details_open = false;
                open_outcome_dialog(cx.entity(), window, cx);
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn close_outcome(&mut self, cx: &mut Context<Self>) {
        self.outcome = None;
        cx.notify();
    }

    pub fn dump(&self, cx: &App) -> Value {
        let chip = self.chip(cx);
        let outcome = self.outcome.as_ref().map(|o| match o {
            Outcome::Report { report, to, .. } => json!({
                "kind": "report",
                "source": report.source,
                "tone": if report.source == BundleSource::ReleaseAsset { "ok" } else { "warn" },
                "text": source_message(report, to.as_deref()),
            }),
            Outcome::Failure { message, still_on } => json!({
                "kind": "failure",
                "message": message,
                "stillOn": still_on,
            }),
        });
        json!({
            "kind": "bundle",
            "chip": chip.kind(),
            "detail": match &chip { Chip::Unknown { detail, .. } => Some(*detail), _ => None },
            "updating": self.updating,
            "checking": self.checking(cx),
            "outcome": outcome,
        })
    }

    /// `RefreshButton` around a dot and its text.
    fn refresh_button(
        &self,
        dot: gpui::Hsla,
        text: String,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let busy = self.checking(cx);
        let title = title.unwrap_or_else(|| "Check for agent updates".to_string());
        tracked(
            "bundle-refresh",
            div()
                .id("bundle-refresh")
                .relative()
                .min_w_0()
                .flex()
                .flex_none()
                .items_center()
                .gap(zpx(6.0))
                .rounded(zpx(3.0))
                .px(zpx(6.0))
                .py(zpx(4.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .when(!busy, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
                })
                .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
                .child(icon(
                    if busy { Key::Loading } else { Key::Sync },
                    IconSize::Sm,
                ))
                .child(div().size(zpx(6.0)).flex_none().rounded_full().bg(dot))
                .child(div().truncate().child(text)),
        )
        .into_any_element()
    }
}

impl BundleFooter {
    /// The agent links aren't all installed: Settings → General repairs them.
    fn repair_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        tracked(
            "bundle-repair",
            div()
                .id("bundle-repair")
                .relative()
                .min_w_0()
                .flex()
                .flex_none()
                .items_center()
                .gap(zpx(6.0))
                .rounded(zpx(3.0))
                .px(zpx(6.0))
                .py(zpx(4.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.text_color(t.ink))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettingsPage), cx))
                .tooltip(|window, cx| {
                    Tooltip::new(
                        "Claude Code and Codex agent links aren't fully installed. Repair them in Settings.",
                    )
                    .build(window, cx)
                })
                .child(icon(Key::Warning, IconSize::Sm))
                .child(div().size(zpx(6.0)).flex_none().rounded_full().bg(t.warn))
                .child(div().truncate().child("Agents need repair")),
        )
        .into_any_element()
    }
}

fn source_message(report: &BundleReport, to: Option<&str>) -> String {
    let destination = to.unwrap_or("the requested bundle");
    match report.source {
        BundleSource::ReleaseAsset => format!("Claude Code and Codex now point to {destination}."),
        BundleSource::Fallback => {
            "Claude Code and Codex were linked to the repository fallback bundle.".into()
        }
        BundleSource::Unknown => {
            "Claude Code and Codex were relinked, but the CLI did not identify the bundle source."
                .into()
        }
    }
}

/// `CliOutput`.
fn cli_output(text: &str, cx: &App) -> Option<AnyElement> {
    let t = tokens(cx);
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| {
        div()
            .id("bundle-cli-output")
            .mt(zpx(8.0))
            .max_h(zpx(160.0))
            .overflow_y_scroll()
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .p(zpx(10.0))
            .typed(Type::Meta)
            .text_color(t.ink_dim)
            .children(trimmed.lines().map(|l| div().child(l.to_string())))
            .into_any_element()
    })
}

fn report_body(
    report: &BundleReport,
    from: Option<&str>,
    to: Option<&str>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let caution = report.source != BundleSource::ReleaseAsset;
    let line = to.map(|to| match from {
        Some(from) => format!("{from} → {to}"),
        None => to.to_string(),
    });
    div()
        .flex()
        .flex_col()
        .gap(zpx(14.0))
        .children(line.map(|l| div().typed(Type::Meta).text_color(t.ink_dim).child(l)))
        .child(
            div()
                .rounded(zpx(6.0))
                .border_1()
                .px(zpx(10.0))
                .py(zpx(8.0))
                .typed(Type::Body)
                .map(|el| {
                    if caution {
                        el.border_color(t.warn.opacity(0.3))
                            .bg(t.warn.opacity(0.1))
                            .text_color(t.warn_ink)
                    } else {
                        el.border_color(t.ok.opacity(0.3))
                            .bg(t.ok.opacity(0.1))
                            .text_color(t.ok)
                    }
                })
                .child(source_message(report, to)),
        )
        .children(caution.then(|| cli_output(&report.stdout, cx)).flatten())
        .into_any_element()
}

fn failure_body(
    footer: &Entity<BundleFooter>,
    message: &str,
    still_on: Option<&str>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let open = footer.read(cx).details_open;
    let toggle = {
        let footer = footer.downgrade();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = footer.update(cx, |f, cx| {
                f.details_open = !f.details_open;
                cx.notify();
            });
        }
    };
    let lead = div()
        .flex()
        .flex_wrap()
        .typed(Type::Body)
        .text_color(t.ink_dim)
        .child("Your agents are most likely unchanged")
        .when_some(still_on, |el, v| {
            el.child(", still on ").child(
                div()
                    .font_family(hyprlayer_ui::fonts::MONO)
                    .child(v.to_string()),
            )
        })
        .child(
            ". This is usually a network problem or an older CLI that cannot provision the bundle pair.",
        );
    div()
        .flex()
        .flex_col()
        .gap(zpx(14.0))
        .child(lead)
        .child(
            div()
                .child(tracked(
                    "bundle-failure-details",
                    div()
                        .id("bundle-failure-details")
                        .relative()
                        .flex()
                        .items_center()
                        .gap(zpx(4.0))
                        .cursor_pointer()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(toggle)
                        .child(icon(
                            if open {
                                Key::ChevronDown
                            } else {
                                Key::ChevronRight
                            },
                            IconSize::Xs,
                        ))
                        .child("Technical details"),
                ))
                .children(open.then(|| cli_output(message, cx)).flatten()),
        )
        .into_any_element()
}

/// The landed update's dialog, built from the footer's `outcome` each frame.
fn open_outcome_dialog(footer: Entity<BundleFooter>, window: &mut Window, cx: &mut App) {
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        let Some(outcome) = footer.read(cx).outcome.clone() else {
            return sized(dialog, Size::Lg, window).close_button(false);
        };
        let closed = {
            let footer = footer.downgrade();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = footer.update(cx, |f, cx| f.close_outcome(cx));
            }
        };
        let close = {
            let footer = footer.downgrade();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                let _ = footer.update(cx, |f, cx| f.close_outcome(cx));
            }
        };
        match outcome {
            Outcome::Report { report, from, to } => sized(dialog, Size::Lg, window)
                .close_button(false)
                .title(hyprlayer_ui::dialog::title("Agents updated"))
                .on_close(closed)
                .child(tracked(
                    "bundle-report",
                    div().relative().child(report_body(
                        &report,
                        from.as_deref(),
                        to.as_deref(),
                        cx,
                    )),
                ))
                .footer(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .child(Btn::new("bundle-report-done", "Done").render(close, cx)),
                ),
            Outcome::Failure { message, still_on } => {
                let settings = {
                    let footer = footer.downgrade();
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        window.close_dialog(cx);
                        let _ = footer.update(cx, |f, cx| f.close_outcome(cx));
                        window.dispatch_action(Box::new(OpenSettingsPage), cx);
                    }
                };
                let retry = {
                    let footer = footer.downgrade();
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        window.close_dialog(cx);
                        let _ = footer.update(cx, |f, cx| {
                            f.close_outcome(cx);
                            f.start_update(window, cx);
                        });
                    }
                };
                sized(dialog, Size::Lg, window)
                    .close_button(false)
                    .title(hyprlayer_ui::dialog::title("Agent update failed"))
                    .on_close(closed)
                    .child(tracked(
                        "bundle-failure",
                        div().relative().child(failure_body(
                            &footer,
                            &message,
                            still_on.as_deref(),
                            cx,
                        )),
                    ))
                    .footer(
                        div()
                            .w_full()
                            .flex()
                            .justify_end()
                            .gap(zpx(8.0))
                            .child(
                                Btn::new("bundle-failure-settings", "Open AI settings")
                                    .render(settings, cx),
                            )
                            .child(
                                Btn::new("bundle-failure-retry", "Try again")
                                    .primary()
                                    .render(retry, cx),
                            ),
                    )
            }
        }
    });
}

impl Render for BundleFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let body: AnyElement = if self.updating {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(zpx(8.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("Updating agents…")
                .child(
                    div()
                        .size(zpx(32.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(0.5)
                        .child(icon(Key::Loading, IconSize::Sm)),
                )
                .into_any_element()
        } else {
            match self.chip(cx) {
                Chip::UpdateAvailable { from, to } => {
                    let line = match &from {
                        Some(from) => format!("{from} → {to}"),
                        None => to.clone(),
                    };
                    let title: SharedString = format!("Update agents to {to}").into();
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(
                            div()
                                .rounded(zpx(3.0))
                                .px(zpx(6.0))
                                .py(zpx(2.0))
                                .bg(t.warn.opacity(0.15))
                                .typed(Type::Ui)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.warn_ink)
                                .child("New agents available"),
                        )
                        .child(div().typed(Type::Meta).text_color(t.ink_dim).child(line))
                        .child(tracked(
                            "bundle-update",
                            div()
                                .id("bundle-update")
                                .relative()
                                .size(zpx(32.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(zpx(3.0))
                                .cursor_pointer()
                                .text_color(t.accent)
                                .hover(move |s| s.bg(t.panel_2))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(title.clone()).build(window, cx)
                                })
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.start_update(window, cx)
                                    }),
                                )
                                .child(icon(Key::Download, IconSize::Md)),
                        ))
                        .into_any_element()
                }
                Chip::Unknown { label, detail } => self.refresh_button(
                    t.ink_dim.opacity(0.5),
                    label.into(),
                    Some(detail.to_string()),
                    cx,
                ),
                Chip::NeedsRepair => self.repair_button(cx),
                Chip::UpToDate {
                    label,
                    last_checked_ms,
                    frozen,
                } => {
                    let checked = last_checked_ms
                        .map(|ms| format!("checked {}", relative_time(ms, now_ms())));
                    let detail = [label.clone(), checked]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" · ");
                    if frozen {
                        let title = if detail.is_empty() {
                            "Update the hyprlayer CLI for current skills".to_string()
                        } else {
                            format!("Update the hyprlayer CLI for current skills · {detail}")
                        };
                        self.refresh_button(t.warn, "CLI out of date".into(), Some(title), cx)
                    } else {
                        let text = match &label {
                            Some(label) => format!("Up to date · {label}"),
                            None => "Up to date".into(),
                        };
                        let title = (!detail.is_empty())
                            .then(|| format!("Agent bundle {detail} · click to check for updates"));
                        self.refresh_button(t.ok, text, title, cx)
                    }
                }
            }
        };
        tracked(
            "bundle-footer",
            div().relative().min_w_0().flex().child(body),
        )
    }
}
