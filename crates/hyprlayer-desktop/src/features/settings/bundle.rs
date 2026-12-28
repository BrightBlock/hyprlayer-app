//! The Hyprlayer CLI and agent bundle card on About (`HyprlayerCard.tsx`,
//! `AgentBundleSection.tsx`, `bundleVersions.ts`): the CLI, its config, the Claude and Codex agent
//! links and the bundle version.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Div, ElementId, Entity, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::editors::EditorTarget;
use hyprlayer_client::hosts::Target;
use hyprlayer_core::agent_bundle::BundleSource;
use hyprlayer_core::hyprcli::{AiStatus, AiVersionEntry, AiVersions, CliUpdateCheck};
use hyprlayer_core::process::binaries::{BinaryKind, BinaryStatus};
use hyprlayer_core::runtime::agents::{BundleInstall, BundleReport, BundleStatus};
use hyprlayer_core::runtime::projects::ConfigSummary;
use hyprlayer_core::runtime::settings_service::CliUpdateResult;
use hyprlayer_proto::WireError;
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::popover::{end_aligned, panel as popover_panel};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde::Serialize;
use serde_json::{Value, json};

use super::Ctx;
use super::ui::{self, Choice, click, pick};
use crate::effects::{self, Effect};
use crate::error::UiError;
use crate::events::Topic;
use crate::query::{Query, fetch};
use crate::workshop_state::Section as WorkshopSection;

const VERSION_ID: &str = "settings:general:bundle-version";
const STATUS_ERROR: &str = "settings:general:targets:error";
const REPAIR_ERROR: &str = "settings:general:repair:error";
const REPAIR_FAILED: &str = "settings:general:repair:failed";
const CONFIG: &str = "settings:general:config";
/// `useCopyFeedback`'s "Copied".
const COPIED_FOR: Duration = Duration::from_millis(1200);
const VERSION_PICKER_LIMIT: usize = 3;
const SKILLS_CLI_FLOOR: &str = "1.6.0";

/// One CLI run at a time: each replaces the CLI or relinks the same ~/.claude and ~/.codex files.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Op {
    UpdateCli,
    Repair,
    Install,
    UpdateBundle,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Layout {
    Managed,
    Unpaired,
    /// A CLI before the floor copied the files in place and can't relink them.
    Legacy,
}

fn numeric_version(version: Option<&str>) -> Option<Vec<u64>> {
    let v = version?.trim();
    let v = v.trim_prefix(['v', 'V']);
    let core = v
        .split(|c: char| c == '-' || c == '+' || c.is_whitespace())
        .next()
        .filter(|c| !c.is_empty())?;
    core.split('.')
        .map(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
        .collect()
}

fn needs_skills_cli_update(version: Option<&str>) -> bool {
    let (Some(found), Some(floor)) = (
        numeric_version(version),
        numeric_version(Some(SKILLS_CLI_FLOOR)),
    ) else {
        return true;
    };
    (0..found.len().max(floor.len()))
        .map(|i| {
            (
                found.get(i).copied().unwrap_or(0),
                floor.get(i).copied().unwrap_or(0),
            )
        })
        .find(|(a, b)| a != b)
        .is_some_and(|(a, b)| a < b)
}

fn layout(status: Option<&AiStatus>, bundle: Option<&BundleStatus>) -> Option<Layout> {
    let bundle = bundle?;
    if needs_skills_cli_update(status.and_then(|s| s.binary_version.as_deref())) {
        return Some(Layout::Legacy);
    }
    Some(if bundle.manageable {
        Layout::Managed
    } else {
        Layout::Unpaired
    })
}

/// The CLI writes the actionable detail to stdout and only a generic error to stderr.
fn cli_failure_text(stdout: &str, stderr: &str) -> String {
    [stdout.trim(), stderr.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn format_published(iso: Option<&str>) -> Option<String> {
    let at = chrono::DateTime::parse_from_rfc3339(iso?).ok()?;
    Some(
        at.with_timezone(&chrono::Local)
            .format("%b %-d, %Y")
            .to_string(),
    )
}

fn version_label(entry: &AiVersionEntry) -> String {
    let notes: Vec<String> = [
        format_published(entry.published_at.as_deref()),
        entry.current.then(|| "installed".into()),
        entry.pinned.then(|| "pinned".into()),
    ]
    .into_iter()
    .flatten()
    .collect();
    if notes.is_empty() {
        entry.version.clone()
    } else {
        format!("{} · {}", entry.version, notes.join(" · "))
    }
}

fn version_choices(versions: Option<&AiVersions>) -> Vec<Choice> {
    versions
        .map(|v| {
            v.versions
                .iter()
                .take(VERSION_PICKER_LIMIT)
                .map(|e| Choice::new(&e.version, version_label(e)))
                .collect()
        })
        .unwrap_or_default()
}

fn outcome<T: Serialize>(result: &Result<T, UiError>) -> Value {
    match result {
        Ok(value) => json!({ "result": value }),
        Err(e) => json!({ "error": e.message }),
    }
}

fn error_note(e: &UiError, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(zpx(2.0))
        .child(ui::note(e.message.clone(), true, cx))
        .when_some(e.remedy.clone(), |el, r| el.child(ui::copy(r, cx)))
}

fn panel(tone: Option<Hsla>, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .mt(zpx(8.0))
        .p(zpx(12.0))
        .flex()
        .flex_col()
        .gap(zpx(6.0))
        .rounded(zpx(6.0))
        .border_1()
        .map(|el| match tone {
            Some(c) => el.border_color(c.opacity(0.3)).bg(c.opacity(0.08)),
            None => el.border_color(t.edge).bg(t.panel_2),
        })
        .typed(Type::Body)
}

fn exit(code: Option<i32>) -> String {
    code.map(|c| format!(" (exit {c})")).unwrap_or_default()
}

fn copies(n: usize) -> &'static str {
    if n == 1 { "copy" } else { "copies" }
}

/// `CliOutput`: the trimmed output in a bordered box that scrolls past 160; nothing when empty.
fn cli_output(text: String, cx: &App) -> Option<gpui::Stateful<Div>> {
    let t = tokens(cx);
    let text = text.trim().to_string();
    (!text.is_empty()).then(|| {
        div()
            .id("cli-output")
            .mt(zpx(2.0))
            .max_h(zpx(160.0))
            .overflow_y_scroll()
            .p(zpx(10.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .typed(Type::Meta)
            .text_color(t.ink_dim)
            .child(text)
    })
}

fn text(s: impl Into<gpui::SharedString>, color: Hsla) -> Div {
    div().typed(Type::Body).text_color(color).child(s.into())
}

/// `CardRow`; `center` is its `align="center"`.
fn card_row(
    label: &'static str,
    center: bool,
    body: impl IntoElement,
    actions: impl IntoElement,
    span: Vec<AnyElement>,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_col()
        .gap(zpx(8.0))
        .px(zpx(16.0))
        .py(zpx(11.0))
        .border_t_1()
        .border_color(t.edge_2)
        .child(
            div()
                .flex()
                .map(|el| {
                    if center {
                        el.items_center()
                    } else {
                        el.items_start()
                    }
                })
                .gap(zpx(16.0))
                .child(
                    div()
                        .w(zpx(104.0))
                        .flex_none()
                        .when(!center, |el| el.pt(zpx(2.0)))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(body))
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .child(actions),
                ),
        )
        .when(!span.is_empty(), |el| {
            el.child(div().pl(zpx(120.0)).min_w_0().children(span))
        })
}

fn pill(ok: bool, label: String, cx: &App) -> gpui::Stateful<Div> {
    let t = tokens(cx);
    let pill =
        div()
            .id(SharedString::from(format!("bundle-target:{label}")))
            .max_w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .pl(zpx(8.0))
            .pr(zpx(10.0))
            .py(zpx(2.0))
            .rounded_full()
            .border_1()
            .border_color(t.edge)
            .typed(Type::Meta)
            .child(div().flex_none().size(zpx(6.0)).rounded_full().bg(if ok {
                t.ok
            } else {
                t.bad
            }))
            .child(div().min_w_0().truncate().child(label.clone()));
    titled(pill, label)
}

fn query<T, Fut>(
    ctx: &Ctx,
    call: impl Fn(Arc<RpcClient>) -> Fut + Send + Sync + 'static,
    cx: &mut Context<HyprlayerCard>,
) -> Entity<Query<(), T>>
where
    T: Send + 'static,
    Fut: Future<Output = Result<T, WireError>> + Send + 'static,
{
    let query = cx.new(|cx| {
        Query::new(
            (),
            &[Topic::Binaries],
            fetch(move |c, ()| call(c)),
            ctx.connection.clone(),
            ctx.io.clone(),
            cx,
        )
    });
    cx.observe(&query, |this, _, cx| {
        this.follow(cx);
        cx.notify();
    })
    .detach();
    query
}

pub(super) struct HyprlayerCard {
    ctx: Ctx,
    ai_status: Entity<Query<(), AiStatus>>,
    cli_check: Entity<Query<(), CliUpdateCheck>>,
    /// Read once the CLI reports an install.
    bundle: Option<Entity<Query<(), BundleStatus>>>,
    /// Read once the version select first opens.
    versions: Option<Entity<Query<(), AiVersions>>>,
    /// The version picked in the select, until it installs.
    choice: Option<String>,
    running: Option<Op>,
    cli: Option<Result<CliUpdateResult, UiError>>,
    repair: Option<Result<BundleInstall, UiError>>,
    /// The version asked for (`None` clears the pin) and how it went.
    install: Option<(Option<String>, Result<BundleInstall, UiError>)>,
    /// The version the update was offered as, and how it went.
    update: Option<(String, Result<BundleReport, UiError>)>,
    /// "Copied" shows until this timer ends.
    copied: Option<Task<()>>,
    /// Edit config's app menu is open.
    editing: bool,
    /// The app Edit config last opened in, for its tooltip.
    picked: Option<String>,
    failed: Option<String>,
}

impl HyprlayerCard {
    pub(super) fn new(ctx: &Ctx, cx: &mut Context<Self>) -> Self {
        let ai_status = query(ctx, |c| async move { c.get_ai_status().await }, cx);
        let cli_check = query(
            ctx,
            |c| async move { c.hyprlayer_cli_update_check().await },
            cx,
        );
        cx.observe(&ctx.settings, |_, _, cx| cx.notify()).detach();
        // Editor detection lands after the card first draws.
        if let Some(open_in) = ctx.nav.upgrade().map(|nav| nav.read(cx).open_in.clone()) {
            cx.observe(&open_in, |_, _, cx| cx.notify()).detach();
        }
        cx.observe(&ctx.menus, |this, menus, cx| {
            if this.versions.is_none() && menus.read(cx).open.as_deref() == Some(VERSION_ID) {
                let ctx = this.ctx.clone();
                this.versions = Some(query(
                    &ctx,
                    |c| async move { c.agent_bundle_versions().await },
                    cx,
                ));
            }
        })
        .detach();
        let mut this = Self {
            ctx: ctx.clone(),
            ai_status,
            cli_check,
            bundle: None,
            versions: None,
            choice: None,
            running: None,
            cli: None,
            repair: None,
            install: None,
            update: None,
            copied: None,
            editing: false,
            picked: None,
            failed: None,
        };
        this.follow(cx);
        this
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let installed = self.ai_status.read(cx).last().is_some_and(|s| s.installed);
        if installed && self.bundle.is_none() {
            let ctx = self.ctx.clone();
            self.bundle = Some(query(
                &ctx,
                |c| async move { c.agent_bundle_status().await },
                cx,
            ));
        }
    }

    fn invalidate(&mut self, cx: &mut Context<Self>) {
        self.ai_status.update(cx, |q, cx| q.invalidate(cx));
        self.cli_check.update(cx, |q, cx| q.invalidate(cx));
        if let Some(q) = &self.bundle {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
        if let Some(q) = &self.versions {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
    }

    /// Holds the one slot for `op`'s RPC; every run re-reads the CLI and bundle state.
    fn run<T, Fut>(
        &mut self,
        op: Op,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(&mut Self, Result<T, UiError>) + 'static,
        cx: &mut Context<Self>,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        self.running = Some(op);
        crate::services::call_on(
            &self.ctx.connection,
            &self.ctx.io,
            call,
            move |this: &mut Self, result, cx| {
                this.running = None;
                done(this, result);
                this.invalidate(cx);
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn update_cli(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        self.cli = None;
        self.run(
            Op::UpdateCli,
            |c| async move { c.update_hyprlayer_cli().await },
            |this, r| this.cli = Some(r),
            cx,
        );
    }

    fn repair(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        self.repair = None;
        self.run(
            Op::Repair,
            |c| async move { c.repair_agent_bundle().await },
            |this, r| this.repair = Some(r),
            cx,
        );
    }

    fn install(&mut self, version: Option<String>, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        self.install = None;
        self.update = None;
        let asked = version.clone();
        self.run(
            Op::Install,
            move |c| async move { c.install_agent_bundle_version(version).await },
            move |this, r| {
                if matches!(&r, Ok(o) if o.ok) {
                    this.choice = None;
                }
                this.install = Some((asked, r));
            },
            cx,
        );
    }

    fn update_bundle(&mut self, target: String, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        self.install = None;
        self.update = None;
        self.run(
            Op::UpdateBundle,
            |c| async move { c.update_agent_bundle().await },
            move |this, r| this.update = Some((target, r)),
            cx,
        );
    }

    fn pick_version(&mut self, version: &str, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        self.choice = Some(version.to_string());
        self.install = None;
        self.update = None;
        cx.notify();
    }

    fn act(f: impl Fn(&mut Self, &mut Context<Self>) + 'static, cx: &Context<Self>) -> ui::Click {
        let this = cx.weak_entity();
        click(move |_, cx| {
            let _ = this.update(cx, |this, cx| f(this, cx));
        })
    }
}

/// What the bundle row shows, derived once for render and dump.
struct BundleView {
    layout: Option<Layout>,
    value: String,
    pending: bool,
    behind: Option<String>,
    pinned: bool,
    /// The version this CLI ships, when a pin holds another.
    drift: Option<String>,
    sha: Option<String>,
    last_checked: Option<f64>,
    choices: Vec<Choice>,
    listed: usize,
    list_error: bool,
    list_loaded: bool,
}

impl HyprlayerCard {
    fn bundle_view(&self, status: &AiStatus, cx: &App) -> BundleView {
        let bundle = self.bundle.as_ref().and_then(|q| q.read(cx).last());
        let versions = self.versions.as_ref().map(|q| q.read(cx));
        let current = status
            .pinned_version
            .clone()
            .or_else(|| status.assets_version.clone())
            .unwrap_or_default();
        let pending = self.choice.as_ref().is_some_and(|c| *c != current);
        let pinned = status.installed
            && (status.assets_version.is_some() || status.binary_version.is_some())
            && status.pinned_version.is_some();
        let drift = match (&status.pinned_version, &status.binary_version) {
            (Some(p), Some(b)) if pinned && p != b => Some(b.clone()),
            _ => None,
        };
        let listed_choices = version_choices(versions.and_then(|q| q.last()));
        let listed = listed_choices.len();
        let (list_error, list_loaded) = versions.map_or((false, false), |q| {
            (q.error().is_some(), q.last().is_some())
        });
        let choices = if listed_choices.is_empty() {
            let label = match (list_error, list_loaded) {
                (true, _) => "Version list unavailable",
                (false, true) => "No versions available",
                (false, false) => "Loading versions…",
            };
            vec![Choice {
                disabled: true,
                ..Choice::new("", label)
            }]
        } else {
            listed_choices
        };
        BundleView {
            layout: layout(Some(status), bundle),
            value: self.choice.clone().unwrap_or(current),
            pending,
            behind: bundle
                .filter(|b| !pending && b.update_available)
                .and_then(|b| b.desired_version.clone()),
            pinned,
            drift,
            sha: bundle
                .and_then(|b| b.installed_sha.as_deref())
                .map(|s| s.chars().take(7).collect()),
            last_checked: bundle.and_then(|b| b.last_checked),
            choices,
            listed,
            list_error,
            list_loaded,
        }
    }

    fn cli_row(
        &self,
        binary: Option<&BinaryStatus>,
        status: Option<&AiStatus>,
        legacy: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let check = self.cli_check.read(cx).last().cloned().unwrap_or_default();
        let version = check
            .current
            .clone()
            .or_else(|| status.and_then(|s| s.binary_version.clone()))
            .or_else(|| binary.and_then(|b| b.version.clone()));
        // The migration note names the newer version itself.
        let latest = if legacy { None } else { check.latest.clone() };
        let running = self.running == Some(Op::UpdateCli);
        let path = binary
            .and_then(|b| b.path.clone())
            .unwrap_or_else(|| "not found on PATH".into());
        let body = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(zpx(4.0))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(
                        div()
                            .typed(Type::Meta)
                            .text_color(t.ink)
                            .child(version.unwrap_or_else(|| "—".into())),
                    )
                    .when_some(latest, |el, l| {
                        el.child(badge(format!("{l} available"), Tone::Warn, cx))
                    }),
            )
            .child(
                div()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .truncate()
                    .child(path),
            );
        let (key, tint) = match &self.cli {
            _ if running => (Key::Loading, None),
            Some(Ok(r)) if r.ok => (Key::Check, Some(t.ok)),
            Some(_) => (Key::Warning, Some(t.bad)),
            None => (Key::Download, None),
        };
        let update = ui::icon_button(
            "settings:general:cli-update",
            key,
            self.running.is_some(),
            Self::act(Self::update_cli, cx),
            cx,
        )
        .when_some(tint, |el, c| el.text_color(c));
        let span = if running {
            Vec::new()
        } else {
            self.cli_outcome(check.hint.as_deref(), cx)
        };
        card_row("CLI", false, body, update, span, cx)
    }

    fn cli_outcome(&self, hint: Option<&str>, cx: &App) -> Vec<AnyElement> {
        let t = tokens(cx);
        let el = match &self.cli {
            None => return Vec::new(),
            Some(Err(e)) => error_note(e, cx),
            Some(Ok(r)) if r.ok => text("hyprlayer updated.", t.ok),
            Some(Ok(r)) => {
                let run = hint
                    .map(|hint| {
                        format!(
                            " Run {hint} in a terminal — your package manager may need to prompt."
                        )
                    })
                    .unwrap_or_default();
                let head = format!("The update failed{}.{run}", exit(r.exit_code));
                panel(Some(t.bad), cx)
                    .child(text(head, t.bad_ink))
                    .children(cli_output(cli_failure_text(&r.stdout, &r.stderr), cx))
            }
        };
        vec![el.into_any_element()]
    }

    fn targets_row(
        &self,
        status: Option<&AiStatus>,
        error: Option<&UiError>,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let loading = status.is_none() && error.is_none();
        let body: AnyElement = match status {
            _ if loading => {
                text("Ensuring Claude Code and Codex agent links…", t.ink_dim).into_any_element()
            }
            Some(s) if s.installed && !s.platforms.is_empty() => div()
                .flex()
                .flex_wrap()
                .gap(zpx(8.0))
                .children(s.platforms.iter().map(|p| {
                    let label = p.location.clone().unwrap_or_else(|| p.name.clone());
                    pill(p.installed, label, cx)
                }))
                .into_any_element(),
            Some(s) if s.installed => match s.location.clone() {
                Some(location) => pill(true, location, cx).into_any_element(),
                None => {
                    let tool = s.agent_tool.clone().unwrap_or_else(|| "AI agents".into());
                    text(tool, t.ink_dim).into_any_element()
                }
            },
            _ => {
                let why = status.map_or_else(
                    || "Couldn't read the Claude Code and Codex agent links.".to_string(),
                    |s| {
                        format!(
                            "{} Repair reinstalls them.",
                            crate::format::unlinked_agents(s)
                        )
                    },
                );
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(
                        div()
                            .px(zpx(6.0))
                            .py(zpx(2.0))
                            .rounded(zpx(3.0))
                            .bg(t.bad.opacity(0.1))
                            .typed(Type::Meta)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.bad_ink)
                            .child("NEEDS REPAIR"),
                    )
                    .child(
                        div()
                            .w_full()
                            .typed(Type::Ui)
                            .text_color(t.ink_2)
                            .child(why),
                    )
                    .into_any_element()
            }
        };

        let repaired = match &self.repair {
            Some(Ok(r)) if r.ok => Some(r.resolved.clone().unwrap_or_default()),
            _ => None,
        };
        let running = self.running == Some(Op::Repair);
        let (key, tint) = match &self.repair {
            _ if running => (Key::Loading, None),
            Some(Ok(r)) if r.ok => (Key::Check, Some(t.ok)),
            Some(_) => (Key::Warning, Some(t.bad)),
            None => (Key::Tool, None),
        };
        let actions = div()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .when(!loading, |el| {
                el.child(
                    ui::icon_button(
                        "settings:general:repair",
                        key,
                        self.running.is_some(),
                        Self::act(Self::repair, cx),
                        cx,
                    )
                    .when_some(tint, |el, c| el.text_color(c)),
                )
            });

        let relinked = repaired.filter(|r| !r.is_empty()).map(|r| {
            let (replaced, kept) = (r.replaced.len(), r.backed_up.len());
            panel(None, cx)
                .child(text("Relinked Claude and Codex.", t.ok))
                .when(replaced > 0, |el| {
                    el.child(ui::copy(
                        format!(
                            "Removed {replaced} stale {} that already matched the bundle.",
                            copies(replaced)
                        ),
                        cx,
                    ))
                })
                .when(kept > 0, |el| {
                    el.child(ui::copy(
                        format!(
                            "Kept {kept} edited {} — moved aside as .bak-, not deleted.",
                            copies(kept)
                        ),
                        cx,
                    ))
                })
                .into_any_element()
        });
        // `repair.reset`: the error goes and the wrench comes back.
        let dismiss = Self::act(
            |this, cx| {
                this.repair = None;
                cx.notify();
            },
            cx,
        );
        let failed = match &self.repair {
            _ if running => None,
            Some(Err(e)) => Some(
                ui::error_note(REPAIR_ERROR, e, Some(dismiss), cx)
                    .mt(zpx(4.0))
                    .into_any_element(),
            ),
            Some(Ok(r)) if !r.ok => Some(
                tracked(
                    REPAIR_FAILED,
                    panel(Some(t.bad), cx)
                        .relative()
                        .mt(zpx(4.0))
                        .child(
                            text(
                                format!(
                                    "The repair failed{}. The Claude and Codex links were left as they were.",
                                    exit(r.exit_code)
                                ),
                                t.bad,
                            )
                            .pr(zpx(20.0)),
                        )
                        .children(cli_output(cli_failure_text(&r.stdout, &r.stderr), cx))
                        .child(ui::dismiss_error(
                            format!("{REPAIR_FAILED}:dismiss").into(),
                            dismiss,
                            cx,
                        )),
                )
                .into_any_element(),
            ),
            _ => None,
        };
        let span = [
            relinked,
            error.map(|e| ui::error_note(STATUS_ERROR, e, None, cx).into_any_element()),
            failed,
        ]
        .into_iter()
        .flatten()
        .collect();
        card_row("Agent targets", false, body, actions, span, cx)
    }

    fn bundle_row(&self, status: &AiStatus, v: BundleView, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let busy = self.running.is_some();
        let quiet = !matches!(self.running, Some(Op::Install | Op::UpdateBundle));
        let versioned = v.layout == Some(Layout::Managed);
        let this = cx.weak_entity();
        let picker = pick(move |version, _, cx| {
            let _ = this.update(cx, |this, cx| this.pick_version(version, cx));
        });
        let trigger = [Some(v.value.clone()), v.sha.clone()]
            .into_iter()
            .flatten()
            .find(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".into());
        let left = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(8.0))
            .map(|el| match v.layout {
                Some(Layout::Managed) => el
                    .child(
                        ui::select_as(
                            VERSION_ID,
                            &trigger,
                            trigger.clone(),
                            v.choices.clone(),
                            busy,
                            &self.ctx.menus,
                            picker,
                            cx,
                        )
                        // `w-auto px-1.5 py-0.5 text-ui`.
                        .h(zpx(21.0))
                        .px(zpx(6.0))
                        .typed(Type::Ui),
                    )
                    .map(|el| match &v.behind {
                        Some(b) => el.child(badge(format!("{b} available"), Tone::Warn, cx)),
                        None if !v.pending => el.child(badge("Latest", Tone::Ok, cx)),
                        None => el,
                    })
                    .when_some(v.drift.clone(), |el, b| {
                        el.child(
                            div()
                                .typed(Type::Ui)
                                .text_color(t.warn_ink)
                                .child(format!("this CLI ships {b}")),
                        )
                    }),
                Some(Layout::Legacy) => el.child(badge("Legacy layout", Tone::Bad, cx)),
                Some(Layout::Unpaired) => el.child(badge("Unpaired", Tone::Warn, cx)),
                None => el,
            });
        let meta = [
            v.sha.clone(),
            v.last_checked
                .map(|at| format!("checked {}", crate::format::relative_time(at * 1000.))),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let body = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(zpx(8.0))
            .child(left)
            .when(!meta.is_empty(), |el| {
                el.child(div().typed(Type::Meta).text_color(t.ink_dim).child(meta))
            });

        let value = v.value.clone();
        let actions = div()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .when(v.pending, |el| {
                let tooltip = format!("Install {value}");
                el.child(
                    ui::icon_button(
                        "settings:general:bundle-install",
                        Key::Download,
                        busy,
                        Self::act(move |this, cx| this.install(Some(value.clone()), cx), cx),
                        cx,
                    )
                    .tooltip(hyprlayer_ui::track::tip(tooltip)),
                )
            })
            .when_some(v.behind.clone(), |el, b| {
                let target = b.clone();
                el.child(ui::icon_label_button(
                    "settings:general:bundle-update",
                    Some(Key::Download),
                    format!("Update to {b}"),
                    busy,
                    Self::act(move |this, cx| this.update_bundle(target.clone(), cx), cx),
                    cx,
                ))
            })
            .when(versioned && !v.pending && v.pinned, |el| {
                el.child(ui::button(
                    "settings:general:bundle-clear-pin",
                    "Clear pin",
                    busy,
                    Self::act(|this, cx| this.install(None, cx), cx),
                    cx,
                ))
            })
            .child(tracked(
                "settings:general:bundle-manage",
                div()
                    .id("settings:general:bundle-manage")
                    .flex_none()
                    .px(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.accent)
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let _ = this.ctx.nav.update(cx, |nav, cx| {
                            nav.open_workshop(WorkshopSection::default(), None, cx)
                        });
                    }))
                    .child("Manage"),
            ));

        let layout_note = match v.layout {
            Some(Layout::Legacy) => Some(self.legacy_note(status, cx).into_any_element()),
            Some(Layout::Unpaired) => Some(unpaired_note(status, cx).into_any_element()),
            _ => None,
        };
        let dim = |s: &'static str| text(s, t.ink_dim).into_any_element();
        let installing = (!quiet)
            .then(|| dim("Installing the bundle pair and switching the Claude and Codex links…"));
        let list_note = match (versioned && quiet, v.list_error) {
            (false, _) => None,
            (true, true) => Some(
                "Could not reach GitHub for the version list, so there is nothing to choose from right now. The installed version above is still accurate.",
            ),
            (true, false) => (v.list_loaded && v.listed == 0)
                .then_some("No recent release publishes an agent bundle for this tool."),
        }
        .map(dim);
        let install = self
            .install
            .as_ref()
            .filter(|_| quiet)
            .map(|(asked, r)| match r {
                Err(e) => error_note(e, cx).into_any_element(),
                Ok(r) => render_notice(install_notice(r, asked.is_none()), cx),
            });
        let update = self
            .update
            .as_ref()
            .filter(|_| quiet)
            .map(|(target, r)| match r {
                Err(e) => error_note(e, cx).into_any_element(),
                Ok(r) => render_notice(update_notice(r, target), cx),
            });
        let span = [layout_note, installing, list_note, install, update]
            .into_iter()
            .flatten()
            .collect();
        card_row("Agent bundle", true, body, actions, span, cx).pb(zpx(16.0))
    }

    fn legacy_note(&self, status: &AiStatus, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let check = self.cli_check.read(cx).last().cloned().unwrap_or_default();
        let installed = check.current.clone().or(status.binary_version.clone());
        let stale =
            needs_skills_cli_update(installed.as_deref()) && !matches!(self.cli, Some(Ok(_)));
        let attempted = self.running == Some(Op::UpdateCli) || self.cli.is_some();
        let note = (check.latest.is_some() || stale || attempted).then(|| {
            let installed = installed.unwrap_or_else(|| format!("pre-{SKILLS_CLI_FLOOR}"));
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(zpx(8.0))
                .typed(Type::Body)
                .text_color(t.ink_dim)
                .child(format!("hyprlayer {installed}"))
                .map(|el| match check.latest.clone() {
                    Some(latest) => el
                        .child(
                            div()
                                .text_color(t.warn_ink)
                                .child(format!("· {latest} available")),
                        )
                        .child(ui::button(
                            "settings:general:legacy-cli-update",
                            "Update",
                            self.running.is_some(),
                            Self::act(Self::update_cli, cx),
                            cx,
                        )),
                    None if stale => el.child(format!(
                        "· update to {SKILLS_CLI_FLOOR} or newer for current skills"
                    )),
                    None => el,
                })
        });
        panel(Some(t.bad), cx)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(div().text_color(t.bad_ink).child(icon(Key::Warning, Size::Sm)))
                    .child(
                        div()
                            .typed(Type::Ui)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child("Migration required for updates"),
                    ),
            )
            .child(ui::copy(
                format!(
                    "Agent files were copied straight into each target before {SKILLS_CLI_FLOOR}, so Hyprlayer cannot update them in place. A newer CLI moves them into one managed directory and links them back into ~/.claude and ~/.codex, so future updates land everywhere at once."
                ),
                cx,
            ))
            .children(note)
    }
}

fn unpaired_note(status: &AiStatus, cx: &App) -> Div {
    let t = tokens(cx);
    let tool = status
        .agent_tool
        .clone()
        .unwrap_or_else(|| "a single target".into());
    panel(Some(t.warn), cx)
        .child(
            div()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .child(div().text_color(t.warn_ink).child(icon(Key::Warning, Size::Sm)))
                .child(
                    div()
                        .typed(Type::Ui)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .child("Bundle versions need Claude and Codex"),
                ),
        )
        .child(ui::copy(
            format!(
                "One bundle is linked into ~/.claude and ~/.codex together, so switching versions needs both provisioned. This install reports {tool} only. Run hyprlayer ai configure to set up the pair."
            ),
            cx,
        ))
}

struct OutcomeNotice {
    tone: &'static str,
    text: String,
    output: Option<String>,
}

impl OutcomeNotice {
    fn summary(&self) -> Value {
        json!({ "tone": self.tone, "text": self.text })
    }
}

fn render_notice(notice: OutcomeNotice, cx: &App) -> AnyElement {
    let t = tokens(cx);
    if notice.tone == "ok" {
        return text(notice.text, t.ok).mt(zpx(8.0)).into_any_element();
    }
    let (tone, ink) = match notice.tone {
        "bad" => (Some(t.bad), t.bad_ink),
        "warn" => (Some(t.warn), t.warn_ink),
        _ => (None, t.ink_dim),
    };
    panel(tone, cx)
        .child(text(notice.text, ink))
        .children(notice.output.and_then(|o| cli_output(o, cx)))
        .into_any_element()
}

fn install_notice(r: &BundleInstall, unpinned: bool) -> OutcomeNotice {
    match r.source {
        _ if !r.ok => OutcomeNotice {
            tone: "bad",
            text: format!(
                "The reinstall failed{}. The CLI did not confirm a complete Claude and Codex link set; any personal path collision was left untouched.",
                exit(r.exit_code)
            ),
            output: Some(cli_failure_text(&r.stdout, &r.stderr)),
        },
        BundleSource::Fallback if unpinned => OutcomeNotice {
            tone: "neutral",
            text: "The pin was cleared. No release publishes a bundle for this CLI\u{2019}s own version, so it linked Claude and Codex to the repository\u{2019}s current bundle instead.".into(),
            output: Some(r.stdout.clone()),
        },
        BundleSource::Fallback => OutcomeNotice {
            tone: "warn",
            text: "That version has no published bundle pair, so the CLI linked Claude and Codex to the repository fallback instead. What is active no longer matches the version shown.".into(),
            output: Some(r.stdout.clone()),
        },
        BundleSource::Unknown if unpinned => OutcomeNotice {
            tone: "neutral",
            text: "The reinstall finished, but its output did not say which source it used. Its own words:".into(),
            output: Some(r.stdout.clone()),
        },
        BundleSource::Unknown => OutcomeNotice {
            tone: "warn",
            text: "The reinstall finished, but its output did not confirm the published release asset was used, so treat the installed files as unverified.".into(),
            output: Some(r.stdout.clone()),
        },
        BundleSource::ReleaseAsset => OutcomeNotice {
            tone: "ok",
            text: if unpinned {
                "Pin cleared — the bundle now tracks the CLI again.".into()
            } else {
                "Claude and Codex linked to the published bundle.".into()
            },
            output: None,
        },
    }
}

fn update_notice(r: &BundleReport, target: &str) -> OutcomeNotice {
    match r.source {
        BundleSource::ReleaseAsset => OutcomeNotice {
            tone: "ok",
            text: format!(
                "Updated to {target} — Claude and Codex now point to the published bundle."
            ),
            output: None,
        },
        BundleSource::Fallback => OutcomeNotice {
            tone: "warn",
            text: format!("Claude and Codex were linked to a fallback bundle instead of {target}."),
            output: Some(r.stdout.clone()),
        },
        BundleSource::Unknown => OutcomeNotice {
            tone: "warn",
            text: format!(
                "Claude and Codex were relinked, but the CLI did not confirm {target} as the source."
            ),
            output: Some(r.stdout.clone()),
        },
    }
}

fn header(config: Option<&ConfigSummary>, cx: &App) -> Div {
    let t = tokens(cx);
    let ready = match config {
        Some(ConfigSummary::Ready {
            user,
            backend_kind,
            configured,
            ..
        }) => Some((user.clone(), backend_kind.clone(), *configured)),
        _ => None,
    };
    div()
        .flex()
        .items_center()
        .gap(zpx(10.0))
        .px(zpx(16.0))
        .py(zpx(14.0))
        .child(div().size(zpx(8.0)).flex_none().bg(t.ink))
        .child(
            div()
                .typed(Type::Body)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink)
                .child("Hyprlayer CLI and agent bundle"),
        )
        .when_some(ready, |el, (user, backend, configured)| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(zpx(8.0))
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(backend)
                    .when(!configured, |el| {
                        el.child(badge("incomplete", Tone::Warn, cx))
                    })
                    .child("·")
                    .child(div().truncate().child(if user.is_empty() {
                        "—".to_string()
                    } else {
                        user
                    })),
            )
        })
}

fn missing_row(path: &str, cx: &App) -> Div {
    let t = tokens(cx);
    card_row(
        "Config",
        false,
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(zpx(6.0))
            .child(badge("Not set up yet", Tone::Warn, cx))
            .child(text(
                format!("No config found at {path}. Add your first project from the dashboard."),
                t.ink_dim,
            )),
        div(),
        Vec::new(),
        cx,
    )
}

fn titled(el: gpui::Stateful<Div>, title: String) -> gpui::Stateful<Div> {
    let title: SharedString = title.into();
    el.tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
}

impl HyprlayerCard {
    fn config_row(&self, config: &ConfigSummary, window: &Window, cx: &mut Context<Self>) -> Div {
        match config {
            ConfigSummary::Ready { path, .. } => self.ready_row(path, window, cx),
            ConfigSummary::Missing { path } => missing_row(path, cx),
            ConfigSummary::Error {
                code,
                message,
                remedy,
                ..
            } => card_row(
                "Config",
                false,
                ui::error_note(
                    &format!("{CONFIG}:error"),
                    &UiError {
                        code: code.clone(),
                        message: message.clone(),
                        remedy: remedy.clone(),
                    },
                    None,
                    cx,
                ),
                div(),
                Vec::new(),
                cx,
            ),
        }
    }

    /// `ConfigRow`: the path copies on click; Reveal and Edit act on this machine, so a remote
    /// server's config disables them.
    fn ready_row(&self, path: &str, window: &Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let reveal_label = hyprlayer_client::editors::reveal_in_file_manager_label();
        let remote = match self.ctx.connection.read(cx).target() {
            target @ Target::Remote(_) => Some(format!("The config is on {}", target.name())),
            _ => None,
        };
        let path_id: SharedString = format!("{CONFIG}:path").into();
        let copy = {
            let path = path.to_string();
            cx.listener(move |this, _, _, cx| this.copy(path.clone(), cx))
        };
        let body = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(zpx(8.0))
            .child(titled(
                tracked(
                    path_id.clone(),
                    div()
                        .id(ElementId::Name(path_id))
                        .relative()
                        .ml(zpx(-6.0))
                        .min_w_0()
                        .truncate()
                        .px(zpx(6.0))
                        .py(zpx(2.0))
                        .rounded(zpx(4.0))
                        .typed(Type::Meta)
                        .text_color(t.ink)
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.panel_2))
                        .on_click(copy)
                        .child(path.to_string()),
                ),
                "Click to copy".into(),
            ))
            .when(self.copied.is_some(), |el| {
                el.child(tracked_with(
                    || format!("{CONFIG}:copied"),
                    div()
                        .relative()
                        .flex_none()
                        .typed(Type::UiSm)
                        .text_color(t.ok)
                        .child("Copied"),
                ))
            });
        let reveal = {
            let path = PathBuf::from(path);
            Self::act(
                move |this, cx| this.attempt(Effect::Reveal { path: path.clone() }, cx),
                cx,
            )
        };
        let edit_title = remote.clone().unwrap_or_else(|| match &self.picked {
            Some(app) => format!("Edit config in {app}"),
            None => "Edit config".into(),
        });
        let edit = ui::icon_button(
            format!("{CONFIG}:edit"),
            Key::Edit,
            remote.is_some(),
            Self::act(
                |this, cx| {
                    this.editing = !this.editing;
                    cx.notify();
                },
                cx,
            ),
            cx,
        )
        .when(self.editing, |el| el.bg(t.panel_2).text_color(t.ink));
        let menu = (self.editing && remote.is_none()).then(|| {
            let this = cx.weak_entity();
            let dismiss = move |_: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| {
                    this.editing = false;
                    cx.notify();
                });
            };
            end_aligned(
                &format!("{CONFIG}:editors"),
                None,
                zpx(4.0),
                self.editor_menu(path, cx),
                dismiss,
                window,
                cx,
            )
        });
        let actions = div()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .child(titled(
                ui::icon_button(
                    format!("{CONFIG}:reveal"),
                    Key::FolderOpen,
                    remote.is_some(),
                    reveal,
                    cx,
                ),
                remote.clone().unwrap_or_else(|| reveal_label.into()),
            ))
            .child(
                div()
                    .relative()
                    .flex()
                    .child(titled(edit, edit_title))
                    .children(menu),
            );
        card_row("Config", true, body, actions, Vec::new(), cx)
    }

    /// `EditorPicker`'s menu: Default app, then each detected app beside what it opens with.
    fn editor_menu(&self, path: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let targets: Vec<EditorTarget> = self
            .ctx
            .nav
            .upgrade()
            .map(|nav| nav.read(cx).open_in.read(cx).openers())
            .unwrap_or_default();
        let row = |key: String, name: String, app: Option<String>, cx: &mut Context<Self>| {
            let id: SharedString = format!("{CONFIG}:editors:{key}").into();
            let (path, picked) = (PathBuf::from(path), app.as_ref().map(|_| name.clone()));
            let open = cx.listener(move |this, _, _, cx| {
                this.picked = picked.clone();
                this.editing = false;
                this.attempt(
                    Effect::OpenPath {
                        path: path.clone(),
                        app: app.clone(),
                    },
                    cx,
                );
            });
            tracked(
                id.clone(),
                div()
                    .id(ElementId::Name(id))
                    .relative()
                    .w_full()
                    .px(zpx(10.0))
                    .py(zpx(6.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(zpx(10.0))
                    .rounded(zpx(3.0))
                    .typed(Type::Body)
                    .text_color(t.ink)
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.panel_2))
                    .on_click(open)
                    .child(name),
            )
        };
        let rows: Vec<AnyElement> = std::iter::once(
            row("default".into(), "Default app".into(), None, cx).into_any_element(),
        )
        .chain(targets.into_iter().filter_map(|target| {
            let with = target.open_with?;
            let launcher = Path::new(&with)
                .file_stem()
                .map_or_else(|| with.clone(), |s| s.to_string_lossy().into_owned());
            Some(
                row(target.id, target.name, Some(with), cx)
                    .child(
                        div()
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(launcher),
                    )
                    .into_any_element(),
            )
        }))
        .collect();
        tracked_with(
            || format!("{CONFIG}:editors"),
            popover_panel(cx)
                .id(ElementId::Name(format!("{CONFIG}:editors").into()))
                .relative()
                .block_mouse_except_scroll()
                .min_w(zpx(192.0))
                .children(rows),
        )
    }

    /// `useCopyFeedback`: "Copied" only once the write lands.
    fn copy(&mut self, path: String, cx: &mut Context<Self>) {
        if path.is_empty() {
            return;
        }
        self.attempt(Effect::Copy { text: path }, cx);
        if self.failed.is_none() {
            self.copied = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COPIED_FOR).await;
                let _ = this.update(cx, |this, cx| {
                    this.copied = None;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    fn attempt(&mut self, effect: Effect, cx: &mut Context<Self>) {
        self.failed = effects::try_run(effect, cx)
            .err()
            .inspect(|e| log::warn!("{e}"));
        cx.notify();
    }
}

impl Render for HyprlayerCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (config, binary) = {
            let settings = self.ctx.settings.read(cx);
            let bootstrap = settings.bootstrap.read(cx).last();
            (
                bootstrap.map(|b| b.config.clone()),
                bootstrap.and_then(|b| {
                    b.binaries
                        .iter()
                        .find(|b| b.kind == BinaryKind::Hyprlayer)
                        .cloned()
                }),
            )
        };
        let (status, error) = {
            let q = self.ai_status.read(cx);
            (q.last().cloned(), q.error().cloned())
        };
        let view = status
            .as_ref()
            .filter(|s| s.installed)
            .map(|s| self.bundle_view(s, cx));
        let legacy = view
            .as_ref()
            .is_some_and(|v| v.layout == Some(Layout::Legacy));
        let cli = self.cli_row(binary.as_ref(), status.as_ref(), legacy, cx);
        let targets = self.targets_row(status.as_ref(), error.as_ref(), cx);
        let bundle = status
            .as_ref()
            .zip(view)
            .map(|(s, v)| self.bundle_row(s, v, cx));
        ui::card(cx)
            .p(zpx(0.0))
            .gap(zpx(0.0))
            .child(header(config.as_ref(), cx))
            .child(cli)
            .when_some(
                config.map(|c| self.config_row(&c, window, cx)),
                |el, row| el.child(row),
            )
            .child(targets)
            .children(bundle)
    }
}

impl HyprlayerCard {
    pub(super) fn dump(&self, cx: &App) -> Value {
        let status = self.ai_status.read(cx);
        let view = status
            .last()
            .filter(|s| s.installed)
            .map(|s| self.bundle_view(s, cx));
        let settings = self.ctx.settings.read(cx);
        json!({
            "config": settings.bootstrap.read(cx).last().map(|b| &b.config),
            "aiStatus": status.last(),
            "aiStatusError": status.error().map(|e| &e.message),
            "cliCheck": self.cli_check.read(cx).last(),
            "cliCheckError": self.cli_check.read(cx).error().map(|e| &e.message),
            "bundleStatus": self.bundle.as_ref().and_then(|q| q.read(cx).last()),
            "bundleStatusError": self.bundle.as_ref().and_then(|q| q.read(cx).error()).map(|e| &e.message),
            "versionsRequested": self.versions.is_some(),
            "versionsError": self.versions.as_ref().and_then(|q| q.read(cx).error()).map(|e| &e.message),
            "running": self.running,
            "configRow": {
                "copied": self.copied.is_some(),
                "editing": self.editing,
                "picked": self.picked,
                "failed": self.failed,
            },
            "cli": self.cli.as_ref().map(outcome),
            "repair": self.repair.as_ref().map(outcome),
            "install": self.install.as_ref().map(|(version, r)| json!({
                "version": version,
                "outcome": outcome(r),
                "notice": r.as_ref().ok().map(|r| install_notice(r, version.is_none()).summary()),
            })),
            "update": self.update.as_ref().map(|(target, r)| json!({
                "target": target,
                "outcome": outcome(r),
                "notice": r.as_ref().ok().map(|r| update_notice(r, target).summary()),
            })),
            "bundle": view.map(|v| json!({
                "layout": v.layout,
                "choice": self.choice,
                "value": v.value,
                "pending": v.pending,
                "behind": v.behind,
                "pinned": v.pinned,
                "drift": v.drift,
                "sha": v.sha,
                "lastChecked": v.last_checked,
                "versions": v.choices.iter().map(|c| json!({ "value": c.value, "label": c.label, "disabled": c.disabled })).collect::<Vec<_>>(),
            })),
        })
    }
}
