//! `AttachPrDialog`: find an open PR by number or title and attach it to a workstream.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, AppContext as _, Context, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::WindowExt as _;
use hyprlayer_core::pr::PrSummary;
use hyprlayer_ui::dialog::{sized, title, Size};
use hyprlayer_ui::field::input;
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::error::UiError;
use crate::navigation::Navigation;
use crate::services::Services;

const DEBOUNCE: Duration = Duration::from_millis(250);

/// What the settled input asks the server for.
enum Lookup {
    Empty,
    Number {
        number: u32,
        found: Loaded<Option<PrSummary>>,
    },
    Search {
        query: String,
        found: Loaded<Vec<PrSummary>>,
    },
}

enum Loaded<T> {
    Loading,
    Ready(T),
    /// gh couldn't answer: not installed, not signed in, or no GitHub remote.
    Failed(UiError),
}

impl<T> Loaded<T> {
    fn of(result: Result<T, UiError>) -> Self {
        result.map_or_else(Self::Failed, Self::Ready)
    }
}

/// `useAttachPr`'s mutation: one attach at a time, its error kept until dismissed or retried.
enum Attach {
    Idle,
    Attaching,
    Failed(UiError),
}

pub struct AttachPr {
    services: Services,
    workstream: String,
    input: Entity<InputState>,
    lookup: Lookup,
    attach: Attach,
    _debounce: Option<Task<()>>,
    _subscription: Subscription,
}

/// `#123` or `123`.
fn pr_number(text: &str) -> Option<u32> {
    let text = text.trim();
    let digits = text.strip_prefix('#').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Opens the dialog on `workstream`; any host with `Services` can.
pub fn attach_pr_dialog(services: Services, workstream: &str, window: &mut Window, cx: &mut App) {
    let workstream = workstream.to_string();
    let view = cx.new(|cx| AttachPr::new(services, workstream, window, cx));
    let first = Rc::new(Cell::new(true));
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        if first.replace(false) {
            view.read(cx)
                .input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
        let idle = !view.read(cx).attaching();
        // Tauri's `Dialog`: centred, `rounded-card` on `bg-panel`, its `py-3` header 2px above the title.
        sized(dialog, Size::Md, window)
            .centered()
            .rounded(zpx(5.0))
            .bg(tokens(cx).panel)
            .pt(zpx(10.0))
            .close_button(false)
            .keyboard(idle)
            // Enter is the input's: the dialog's own Confirm would close it under a failed attach.
            .on_ok(|_, _, _| false)
            .overlay_closable(idle)
            .title(header(&view, cx))
            .child(view.clone())
    });
}

/// The title and `Dialog`'s `closable` button, which does nothing while attaching.
fn header(view: &Entity<AttachPr>, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    let view = view.clone();
    div()
        .w_full()
        .flex()
        .items_start()
        .justify_between()
        .gap(zpx(8.0))
        // The close button's `-mt-0.5` would be clipped here, so the title moves down instead.
        .child(tracked(
            "attach-pr-title",
            title("Attach PR").relative().mt(zpx(2.0)),
        ))
        .child(tracked(
            "attach-pr-close",
            div()
                .id("attach-pr-close")
                .relative()
                .flex_none()
                .size(zpx(24.0))
                .mr(zpx(-4.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(3.0))
                .cursor_pointer()
                .text_color(t.ink_dim)
                .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                .on_click(move |_, window, cx| {
                    if !view.read(cx).attaching() {
                        window.close_dialog(cx);
                    }
                })
                .child(icon(Key::Close, IconSize::Sm)),
        ))
}

impl AttachPr {
    fn new(
        services: Services,
        workstream: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search PRs or enter a number…"));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.schedule(cx),
                InputEvent::PressEnter { .. } => {
                    if let Some(number) = pr_number(&this.input.read(cx).value()) {
                        this.choose(number, window, cx);
                    }
                }
                _ => {}
            },
        );
        Self {
            services,
            workstream,
            input,
            lookup: Lookup::Empty,
            attach: Attach::Idle,
            _debounce: None,
            _subscription: subscription,
        }
    }

    fn attaching(&self) -> bool {
        matches!(self.attach, Attach::Attaching)
    }

    fn schedule(&mut self, cx: &mut Context<Self>) {
        self._debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.settle(cx));
        }));
    }

    /// The input after a 250 ms pause picks the lookup; the same ask keeps what it has.
    fn settle(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().trim().to_string();
        let lookup = match pr_number(&query) {
            _ if query.is_empty() => Lookup::Empty,
            Some(number) => Lookup::Number {
                number,
                found: Loaded::Loading,
            },
            None => Lookup::Search {
                query,
                found: Loaded::Loading,
            },
        };
        let same = match (&self.lookup, &lookup) {
            (Lookup::Empty, Lookup::Empty) => true,
            (Lookup::Number { number: a, .. }, Lookup::Number { number: b, .. }) => a == b,
            (Lookup::Search { query: a, .. }, Lookup::Search { query: b, .. }) => a == b,
            _ => false,
        };
        if same {
            return;
        }
        self.lookup = lookup;
        self.fetch(cx);
        cx.notify();
    }

    /// An answer for an ask the input has since moved past is dropped.
    fn fetch(&mut self, cx: &mut Context<Self>) {
        let id = self.workstream.clone();
        match &self.lookup {
            Lookup::Empty => {}
            Lookup::Number { number, .. } => {
                let number = *number;
                self.services.call(
                    move |c| async move { c.preview_workstream_pr(id, number).await },
                    move |this, result, cx| {
                        if let Lookup::Number { number: n, found } = &mut this.lookup {
                            if *n == number {
                                *found = Loaded::of(result);
                                cx.notify();
                            }
                        }
                    },
                    cx,
                );
            }
            Lookup::Search { query, .. } => {
                let query = query.clone();
                let asked = query.clone();
                self.services.call(
                    move |c| async move { c.list_workstream_open_prs(id, query).await },
                    move |this, result, cx| {
                        if let Lookup::Search { query, found } = &mut this.lookup {
                            if *query == asked {
                                *found = Loaded::of(result);
                                cx.notify();
                            }
                        }
                    },
                    cx,
                );
            }
        }
    }

    fn choose(&mut self, number: u32, window: &mut Window, cx: &mut Context<Self>) {
        if self.attaching() {
            return;
        }
        self.attach = Attach::Attaching;
        cx.notify();
        let id = self.workstream.clone();
        self.services.call_in(
            move |c| async move { c.attach_workstream_pr(id, number).await },
            |this, result, window, cx| match result {
                Ok(_) => {
                    this.attach = Attach::Idle;
                    this.services
                        .workstreams
                        .update(cx, |q, cx| q.invalidate(cx));
                    window.close_dialog(cx);
                }
                Err(e) => {
                    this.attach = Attach::Failed(e);
                    cx.notify();
                }
            },
            window,
            cx,
        );
    }

    fn pr_row(&self, pr: &PrSummary, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let busy = self.attaching();
        let number = pr.number;
        let id = format!("attach-pr-row:{number}");
        let subtitle = format!(
            "#{number} · {}{}",
            pr.head_ref_name,
            if pr.is_draft { " · draft" } else { "" }
        );
        tracked(
            id.clone(),
            div()
                .id(SharedString::from(id))
                .relative()
                .w_full()
                .flex()
                .items_center()
                .gap(zpx(10.0))
                .px(zpx(8.0))
                .py(zpx(6.0))
                .rounded(zpx(6.0))
                .typed(Type::Body)
                .text_color(t.ink_dim)
                .when(busy, |el| el.opacity(0.5))
                .when(!busy, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.choose(number, window, cx)),
                        )
                })
                .child(tracked_with(
                    || format!("attach-pr-row-icon:{number}"),
                    div()
                        .relative()
                        .self_start()
                        .mt(zpx(2.0))
                        .child(icon(Key::PullRequest, IconSize::Sm)),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(tracked_with(
                            || format!("attach-pr-row-title:{number}"),
                            div()
                                .relative()
                                .truncate()
                                .text_color(t.ink)
                                .child(pr.title.clone()),
                        ))
                        .child(tracked_with(
                            || format!("attach-pr-row-subtitle:{number}"),
                            div()
                                .relative()
                                .truncate()
                                .typed(Type::Ui)
                                .text_color(t.ink_dim)
                                .child(subtitle),
                        )),
                ),
        )
        .into_any_element()
    }

    fn results(&self, cx: &mut Context<Self>) -> AnyElement {
        let failed = matches!(self.attach, Attach::Failed(_));
        match &self.lookup {
            Lookup::Empty => note(
                "attach-pr-hint",
                "Search by title, or enter a PR number.".into(),
                cx,
            ),
            Lookup::Number {
                found: Loaded::Loading,
                ..
            }
            | Lookup::Search {
                found: Loaded::Loading,
                ..
            } => spinner(cx),
            Lookup::Number {
                found: Loaded::Failed(e),
                ..
            }
            | Lookup::Search {
                found: Loaded::Failed(e),
                ..
            } => lookup_failed(e, cx),
            Lookup::Number {
                found: Loaded::Ready(Some(pr)),
                ..
            } => self.pr_row(pr, cx),
            Lookup::Number { .. } if failed => div().into_any_element(),
            Lookup::Number { number, .. } => note(
                "attach-pr-missing",
                format!("No PR #{number} found").into(),
                cx,
            ),
            Lookup::Search {
                found: Loaded::Ready(prs),
                ..
            } if prs.is_empty() => note("attach-pr-none", "No open PRs found".into(), cx),
            Lookup::Search {
                found: Loaded::Ready(prs),
                ..
            } => div()
                .children(prs.iter().map(|pr| self.pr_row(pr, cx)).collect::<Vec<_>>())
                .into_any_element(),
        }
    }

    /// `ErrorNote` with its dismiss button.
    fn error_note(&self, error: &UiError, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        tracked(
            "attach-pr-error",
            div()
                .relative()
                .p(zpx(12.0))
                .rounded(zpx(3.0))
                .border_1()
                .border_color(t.bad.opacity(0.3))
                .bg(t.bad.opacity(0.1))
                .typed(Type::Body)
                .child(
                    div()
                        .pr(zpx(20.0))
                        .text_color(t.bad)
                        .child(error.message.clone()),
                )
                .children(
                    error
                        .remedy
                        .clone()
                        .map(|remedy| div().mt(zpx(4.0)).text_color(t.ink_dim).child(remedy)),
                )
                .child(tracked(
                    "attach-pr-error-dismiss",
                    div()
                        .id("attach-pr-error-dismiss")
                        .absolute()
                        .top(zpx(6.0))
                        .right(zpx(6.0))
                        .size(zpx(24.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(zpx(3.0))
                        .cursor_pointer()
                        .text_color(t.bad.opacity(0.7))
                        .hover(move |s| s.bg(t.bad.opacity(0.15)).text_color(t.bad))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.attach = Attach::Idle;
                            cx.notify();
                        }))
                        .child(icon(Key::Close, IconSize::Xs)),
                )),
        )
        .into_any_element()
    }
}

fn note(id: &'static str, text: SharedString, cx: &App) -> AnyElement {
    tracked(
        id,
        div()
            .relative()
            .py(zpx(24.0))
            .flex()
            .justify_center()
            .typed(Type::Body)
            .text_color(tokens(cx).ink_dim)
            .child(text),
    )
    .into_any_element()
}

/// Why gh couldn't look: its message, then what to do about it.
fn lookup_failed(e: &UiError, cx: &App) -> AnyElement {
    let t = tokens(cx);
    tracked(
        "attach-pr-lookup-error",
        div()
            .relative()
            .py(zpx(16.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(zpx(4.0))
            .text_center()
            .typed(Type::Body)
            .child(div().text_color(t.ink).child(e.message.clone()))
            .children(
                e.remedy
                    .clone()
                    .map(|r| div().typed(Type::Ui).text_color(t.ink_dim).child(r)),
            ),
    )
    .into_any_element()
}

fn spinner(cx: &App) -> AnyElement {
    tracked(
        "attach-pr-loading",
        div()
            .relative()
            .py(zpx(24.0))
            .flex()
            .justify_center()
            .child(hyprlayer_ui::icon::spinner(
                IconSize::Md,
                tokens(cx).ink_dim,
            )),
    )
    .into_any_element()
}

impl Render for AttachPr {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let error = match &self.attach {
            Attach::Failed(e) => Some(self.error_note(&e.clone(), cx)),
            _ => None,
        };
        // gpui-component leaves 8px under the title; Tauri's header and body padding leave 28.
        let body = div()
            .relative()
            .mt(zpx(20.0))
            .w_full()
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .child(tracked(
                "attach-pr-input",
                div()
                    .relative()
                    .w_full()
                    .child(input(&self.input, window, cx).disabled(self.attaching())),
            ))
            .children(error)
            .child(
                div()
                    .id("attach-pr-results")
                    .max_h(zpx(288.0))
                    .overflow_y_scroll()
                    .child(self.results(cx)),
            );
        tracked("attach-pr-body", body)
    }
}

impl Navigation {
    pub fn attach_pr_dialog(&self, id: &str, window: &mut Window, cx: &mut App) {
        attach_pr_dialog(self.services(), id, window, cx);
    }

    /// `useDetachPr`.
    pub fn detach_pr(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let id = id.to_string();
        self.rpc(
            move |c| async move { c.detach_workstream_pr(id).await },
            |this, result, _, cx| match result {
                Ok(()) => this.workstreams.update(cx, |q, cx| q.invalidate(cx)),
                Err(e) => this.fail(&e, cx),
            },
            window,
            cx,
        );
    }
}
