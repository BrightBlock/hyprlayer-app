//! Ship: `useWorkstreamGitActions`' gate, `ShipCheckDialog` and `shipWorkstream`.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Entity, FontWeight, HighlightStyle, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledText, Window, div,
};
use gpui_component::WindowExt as _;
use gpui_component::dialog::Dialog;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::pr::{PrLookup, PrLookupFailure, PrState};
use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_models::Workstream;
use hyprlayer_models::review::ReviewCommentState as CommentState;
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::button::{Variant, bare, button, sm, with_icon};
use hyprlayer_ui::dialog::{Buttons, Size, sized};
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::keys;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};

use super::ChangesPanel;
use super::commit::{self, Started};
use crate::format::basename;
use crate::format::harness_label;
use crate::keymap;
use crate::query::Query;
use crate::seams::{ReviewGoto as Goto, request_open_review};

/// What Ship offers a git workstream right now.
#[derive(Clone, Debug, PartialEq)]
pub struct Gate {
    /// An open or merged PR: the review header hides Ship.
    pub live_pr: bool,
    /// Shown but disabled, and why.
    pub blocked: Option<String>,
    pub ready: bool,
    pub shipping: bool,
}

/// `useWorkstreamGitActions`: work to ship, a settled PR lookup with no live PR, and an idle
/// implement session, `working` naming it while it runs.
pub fn gate(
    view: &WorkstreamView,
    changed: usize,
    pr: Option<&PrLookup>,
    working: Option<Option<Harness>>,
    shipping: bool,
) -> Gate {
    let state = match pr {
        Some(PrLookup::Found { pr } | PrLookup::Failed { last: Some(pr), .. }) => Some(pr.state),
        Some(_) => None,
        None => view.item.observed_pr.map(|pr| pr.state),
    };
    let live_pr = state.is_some_and(|s| matches!(s, PrState::Open | PrState::Merged));
    let pr_blocked = match pr {
        Some(PrLookup::Failed { cause, .. }) => {
            Some(format!("PR status unknown: {}", failure_text(cause)))
        }
        None | Some(PrLookup::Unknown) => Some("Checking GitHub for this branch's PR".into()),
        Some(_) => None,
    };
    let working = working.map(|h| format!("Ship unlocks when {} finishes", harness_label(h)));
    let has_work = !live_pr && (changed > 0 || view.git.base.ahead > 0);
    let blocked = has_work.then(|| pr_blocked.or(working)).flatten();
    Gate {
        live_pr,
        ready: has_work && blocked.is_none(),
        blocked,
        shipping,
    }
}

impl Gate {
    /// Whether a press opens the check; every Ship button enables on this.
    pub fn open(&self) -> bool {
        self.ready && !self.shipping
    }
}

/// `prFailureText`.
pub(super) fn failure_text(cause: &PrLookupFailure) -> String {
    match cause {
        PrLookupFailure::GhMissing => "gh is not installed".into(),
        PrLookupFailure::SignedOut => "gh is not signed in".into(),
        PrLookupFailure::RateLimited { resumes_at: None } => "GitHub quota low".into(),
        PrLookupFailure::RateLimited {
            resumes_at: Some(ms),
        } => chrono::DateTime::from_timestamp_millis(*ms as i64).map_or_else(
            || "GitHub quota low".into(),
            |at| {
                let local = at.with_timezone(&chrono::Local);
                format!("GitHub quota low, refreshing at {}", local.format("%H:%M"))
            },
        ),
        PrLookupFailure::Other => "gh failed".into(),
    }
}

pub use crate::format::newest_session as newest;

/// Workstreams with a Ship start in flight.
#[derive(Default)]
pub struct Shipping(pub HashSet<String>);

impl gpui::Global for Shipping {}

pub fn shipping(ws: &str, cx: &App) -> bool {
    cx.try_global::<Shipping>()
        .is_some_and(|s| s.0.contains(ws))
}

pub fn set_shipping(ws: &str, on: bool, cx: &mut App) {
    let set = &mut cx.default_global::<Shipping>().0;
    if on {
        set.insert(ws.to_string());
    } else {
        set.remove(ws);
    }
}

/// What `shipWorkstream` does with the workstream's live Ship session.
pub enum Live {
    /// Still working: its tab is focused and nothing starts.
    Busy(String),
    /// Idle: ended, since Ship's describe follow-up is armed only when a session starts.
    Idle(String),
}

/// A fresh Ship session, after ending an idle one.
pub async fn start(
    client: Arc<RpcClient>,
    workstream: String,
    idle: Option<String>,
) -> Result<Started, WireError> {
    if let Some(session) = idle {
        client.kill_session(session).await?;
    }
    commit::launch(client, workstream, Stage::Ship).await
}

/// `addressPrFeedback`'s two hand-offs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feedback {
    Ci,
    Comments,
}

impl Feedback {
    pub fn instruction(self, number: u32) -> String {
        match self {
            Self::Ci => format!(
                "CI checks are failing on PR #{number}. Investigate the failures \
                 (`gh pr checks`, `gh run view --log-failed`), fix them, then commit and \
                 push to this branch."
            ),
            Self::Comments => format!(
                "Address the review feedback on PR #{number}. Read it with \
                 `gh pr view --comments`, make the requested changes, then commit and push \
                 to this branch."
            ),
        }
    }
}

/// `addressPrFeedback`'s fallback: a Revise session started on the instruction.
pub async fn revise(
    client: Arc<RpcClient>,
    workstream: String,
    text: String,
) -> Result<String, WireError> {
    let settings = client.get_bootstrap().await?.settings;
    let (session, _, _, events) = client
        .start_stage_session_stream(
            workstream,
            Stage::Revise,
            text,
            vec![],
            commit::launch_opts(&settings, client.server_features().antigravity_harness),
        )
        .await?;
    let launched = client.launch_and_converse(session.id.clone()).await;
    drop(events);
    launched.map(|_| session.id)
}

struct Row {
    label: String,
    ok: bool,
    value: String,
    action: Option<(&'static str, Goto)>,
}

/// `readiness`: files viewed, unsent or unreviewed comments, and the agent's open notes.
fn readiness(review: &ReviewView, agent: &str) -> Vec<Row> {
    let files = &review.files.files;
    let viewed: HashSet<&str> = review.viewed.iter().map(String::as_str).collect();
    let unviewed: Vec<_> = files
        .iter()
        .filter(|f| !viewed.contains(f.path.as_str()))
        .collect();
    let unsent = review
        .comments
        .iter()
        .filter(|c| matches!(c.state, CommentState::Pending | CommentState::Saved))
        .count();
    let latest = review.rounds.last();
    let awaiting_fixes = review.status == hyprlayer_models::review::ReviewStatus::ChangesRequested
        || latest.is_some_and(|r| {
            r.verdict == hyprlayer_models::review::ReviewVerdict::RequestChanges && !r.delivered
        });
    let open: Vec<_> = review.notes.iter().filter(|n| !n.resolved).collect();
    let goto = |file: Option<String>, line: Option<u32>| Goto {
        file,
        line,
        submit: false,
    };
    vec![
        Row {
            label: "Files viewed".into(),
            ok: unviewed.is_empty(),
            value: if unviewed.is_empty() {
                format!("All {} viewed", files.len())
            } else {
                format!(
                    "{} of {} · {} not viewed yet",
                    files.len() - unviewed.len(),
                    files.len(),
                    unviewed.len()
                )
            },
            action: unviewed
                .first()
                .map(|f| ("Review next", goto(Some(f.path.clone()), None))),
        },
        Row {
            label: "Your comments".into(),
            ok: unsent == 0 && !awaiting_fixes,
            value: match (unsent, awaiting_fixes) {
                (0, false) => "None".into(),
                (0, true) => format!("Sent to {agent}. Fixes aren't reviewed yet."),
                (n, _) => format!("{n} unsent. They reach {agent} only if you request changes."),
            },
            action: (unsent > 0).then(|| {
                (
                    "Submit first",
                    Goto {
                        submit: true,
                        ..goto(None, None)
                    },
                )
            }),
        },
        Row {
            label: format!("{agent}'s notes"),
            ok: open.is_empty(),
            value: match open.first() {
                Some(first) => format!(
                    "{} unresolved: {} in {}",
                    open.len(),
                    first.body.lines().next().unwrap_or_default(),
                    basename(&first.path)
                ),
                None if review.notes.is_empty() => "None".into(),
                None => "All resolved".into(),
            },
            action: open
                .first()
                .map(|n| ("Open", goto(Some(n.path.clone()), n.current_line))),
        },
    ]
}

/// Ship with its chord, disabled until the gate is ready; it opens the Ship check. Hidden until the
/// shown workstream's changes panel has read the gate.
pub fn ship_button(
    id: &'static str,
    workstream: &str,
    variant: Variant,
    cx: &App,
) -> Option<AnyElement> {
    let (panel, gate) = super::ship_for(workstream, cx)?;
    let off = !gate.open();
    let lead = if gate.shipping {
        let ink = match variant {
            Variant::Primary => hyprlayer_ui::slanted::faded_ink(&tokens(cx)),
            _ => tokens(cx).ink_dim,
        };
        tracked_with(
            || format!("{id}:spinner"),
            div()
                .relative()
                .flex()
                .child(hyprlayer_ui::icon::spinner(IconSize::Sm, ink)),
        )
        .into_any_element()
    } else {
        icon(Key::Ship, IconSize::Sm).into_any_element()
    };
    Some(
        tracked(
            id,
            sm(bare(id, variant, Ground::Panel, cx))
                .child(lead)
                .child("Ship")
                .children(
                    keymap::shown_chord("ws.ship", cx)
                        .map(|chord| hyprlayer_ui::type_scale::chord_hint(&chord).opacity(0.7)),
                )
                .when(off, |b| match variant {
                    Variant::Primary => b.inert(true, cx),
                    _ => b.opacity(0.5),
                })
                .when(!off, |b| {
                    b.on_click(move |_, window, cx| {
                        panel.update(cx, |p, cx| p.ship_check(window, cx))
                    })
                }),
        )
        .into_any_element(),
    )
}

const CANCEL: usize = 3;
const SHIP: usize = 4;

/// `ShipCheckDialog`, read from the panel on every frame.
pub fn open_check(
    panel: Entity<ChangesPanel>,
    checking: Rc<Cell<bool>>,
    window: &mut Window,
    cx: &mut App,
) {
    let buttons = Buttons::new(SHIP + 1, cx);
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        check_dialog(dialog, &panel, &buttons, &checking, window, cx)
    });
}

fn check_dialog(
    dialog: Dialog,
    panel: &Entity<ChangesPanel>,
    buttons: &Buttons,
    checking: &Cell<bool>,
    window: &mut Window,
    cx: &mut App,
) -> Dialog {
    let t = tokens(cx);
    let p = panel.read(cx);
    let Some((workstream, view)) = p.view(cx).map(|v| (v.item.clone(), v)) else {
        return sized(dialog, Size::Md, window);
    };
    let gate = p.ship_gate(cx);
    let agent = p.implement_label(cx);
    let review = p.review.as_ref().map(|q| q.read(cx));
    let rows = review.and_then(|q| q.last()).map(|r| readiness(r, agent));
    let all_ok = rows.as_ref().is_none_or(|rows| rows.iter().all(|r| r.ok));
    let base = review
        .and_then(|q| q.last())
        .map(|r| r.files.base.clone())
        .unwrap_or(view.item.base_branch.clone());
    let harness = p.ship_harness(cx);
    let working = p.implement_working(cx);
    let shipping = gate.as_ref().is_some_and(|g| g.shipping);
    let actions: Vec<Option<Goto>> = rows
        .iter()
        .flatten()
        .map(|r| r.action.as_ref().map(|(_, goto)| goto.clone()))
        .collect();
    let error = review.and_then(|q| q.error()).map(|e| e.message.clone());
    let read = review.is_some_and(Query::settled);
    let clear = rows.is_some() && error.is_none() && all_ok && !working && !shipping;
    let first = if clear { SHIP } else { CANCEL };
    buttons.begin(read.then_some(first), window, cx);
    let revoked = read && checking.replace(clear) && !clear;
    if revoked && buttons.chosen(window) == Some(SHIP) {
        buttons.focus(CANCEL, window, cx);
    }
    let body = match (rows, error) {
        (Some(rows), _) => div()
            .border_t_1()
            .border_color(t.edge.opacity(0.6))
            .children(
                rows.into_iter()
                    .enumerate()
                    .map(|(i, row)| check_row(i, row, &workstream, buttons, cx).into_any_element()),
            )
            .into_any_element(),
        (None, Some(e)) => div()
            .border_t_1()
            .border_color(t.edge.opacity(0.6))
            .p(zpx(16.))
            .typed(Type::Body)
            .text_color(t.bad_ink)
            .child(e)
            .into_any_element(),
        (None, None) => div()
            .border_t_1()
            .border_color(t.edge.opacity(0.6))
            .p(zpx(16.))
            .flex()
            .justify_center()
            .text_color(t.ink_dim)
            .child(icon(Key::Loading, IconSize::Sm))
            .into_any_element(),
    };
    let (intro, base_at) = super::spanned(
        &format!(
            "Runs Ship with {harness}: commits, pushes the branch, and opens a pull request against "
        ),
        &base,
        ".",
    );
    let bold = HighlightStyle {
        font_weight: Some(FontWeight::SEMIBOLD),
        color: Some(t.ink),
        ..Default::default()
    };
    let close = |_: &ClickEvent, window: &mut Window, cx: &mut App| window.close_dialog(cx);
    let ship = {
        let panel = panel.clone();
        move |window: &mut Window, cx: &mut App| {
            window.close_dialog(cx);
            panel.update(cx, |p, cx| p.ship_now(cx));
        }
    };
    let enter = {
        let (ship, buttons, workstream) = (ship.clone(), buttons.clone(), workstream.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            match buttons.chosen(window) {
                _ if !keys::once(cx) => {}
                Some(SHIP) if read && !working && !shipping => ship(window, cx),
                Some(CANCEL) => window.close_dialog(cx),
                Some(ix) => {
                    if let Some(goto) = actions.get(ix).cloned().flatten() {
                        window.close_dialog(cx);
                        request_open_review(&workstream, goto, cx);
                    }
                }
                None => {}
            }
            false
        }
    };
    sized(dialog, Size::Md, window)
        .on_ok(enter)
        .p_0()
        .title(
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(zpx(8.))
                .pt(zpx(14.))
                .pl(zpx(16.))
                .pr(zpx(40.))
                .typed(Type::Title)
                .child(icon(Key::Ship, IconSize::Sm))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(format!("Ship {}?", workstream.branch)),
                ),
        )
        .child(tracked(
            "ship-check",
            buttons
                .arrows(div())
                .relative()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px(zpx(16.))
                        .pb(zpx(14.))
                        .typed(Type::Ui)
                        .line_height(Type::Ui.leading(PROSE))
                        .text_color(t.ink_2)
                        .child(StyledText::new(intro).with_highlights([(base_at, bold)])),
                )
                .child(body)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(8.))
                        .border_t_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .px(zpx(16.))
                        .py(zpx(12.))
                        .child(div().flex_1())
                        .child(tracked(
                            "ship-check-cancel",
                            buttons
                                .bind_button(
                                    CANCEL,
                                    button(
                                        "ship-check-cancel",
                                        if all_ok { "Cancel" } else { "Keep reviewing" },
                                        Variant::Subtle,
                                        Ground::Panel,
                                        cx,
                                    ),
                                    Variant::Subtle,
                                    cx,
                                )
                                .on_click(close),
                        ))
                        .child(tracked(
                            "ship-check-ship",
                            buttons
                                .bind_button(
                                    SHIP,
                                    with_icon(
                                        "ship-check-ship",
                                        Key::Ship,
                                        if all_ok { "Ship" } else { "Ship anyway" },
                                        Variant::Primary,
                                        Ground::Panel,
                                        cx,
                                    ),
                                    Variant::Primary,
                                    cx,
                                )
                                .when(working || shipping, |b| b.inert(true, cx))
                                .when(!working && !shipping, |b| {
                                    b.on_click(move |e, window, cx| {
                                        if read || !matches!(e, ClickEvent::Keyboard(_)) {
                                            ship(window, cx)
                                        }
                                    })
                                }),
                        )),
                ),
        ))
}

fn check_row(
    i: usize,
    row: Row,
    workstream: &Workstream,
    buttons: &Buttons,
    cx: &App,
) -> impl IntoElement + use<> {
    let t = tokens(cx);
    div()
        .flex()
        .items_center()
        .gap(zpx(10.))
        .px(zpx(16.))
        .py(zpx(10.))
        .when(i > 0, |d| d.border_t_1().border_color(t.edge.opacity(0.6)))
        .typed(Type::Ui)
        .child(
            div()
                .flex_none()
                .text_color(if row.ok { t.ok } else { t.warn_ink })
                .child(icon(
                    if row.ok { Key::Check } else { Key::Warning },
                    IconSize::Sm,
                )),
        )
        .child(
            div()
                .w(zpx(132.))
                .flex_none()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink)
                .child(row.label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(t.ink_dim)
                .child(row.value),
        )
        .children(row.action.map(|(label, goto)| {
            let id = SharedString::from(format!("ship-check-action-{i}"));
            let workstream = workstream.clone();
            tracked(
                id.clone(),
                buttons
                    .bind(i, div().id(id), Variant::Ghost, cx)
                    .relative()
                    .flex_none()
                    .px(zpx(4.))
                    .rounded(zpx(3.))
                    .cursor_pointer()
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink_2)
                    .underline()
                    .text_decoration_color(t.edge)
                    .hover(|s| s.text_color(t.ink))
                    .child(label)
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        request_open_review(&workstream, goto.clone(), cx);
                    }),
            )
        }))
}
