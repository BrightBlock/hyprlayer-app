//! `ProviderPickerModal`: search OpenCode's providers, then save one's API key or sign in.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, ElementId, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window,
};
use gpui_component::WindowExt as _;
use hyprlayer_core::opencode::catalog::CatalogProvider;
use hyprlayer_core::opencode::config::OpencodeSignInMethod;
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::super::ui;
use super::super::Ctx;
use super::super::HarnessTab;
use super::sign_in::{self, Settles, SignIn};
use super::{call_in, error_note, is_free_model, link, on, primary, Op};

const FEATURED: usize = 7;
const ID: &str = "settings:harness:opencode:providers";

pub struct ProviderPicker {
    ctx: Ctx,
    providers: Vec<CatalogProvider>,
    configured: Vec<String>,
    methods: Vec<OpencodeSignInMethod>,
    settles: Settles,
    query: Entity<InputState>,
    show_all: bool,
    picked: Option<CatalogProvider>,
    key: Entity<InputState>,
    save: Op,
    sign_in: Option<WeakEntity<SignIn>>,
    _subs: Vec<Subscription>,
}

pub fn open(
    ctx: &Ctx,
    providers: Vec<CatalogProvider>,
    configured: Vec<String>,
    methods: Vec<OpencodeSignInMethod>,
    settles: Settles,
    window: &mut Window,
    cx: &mut App,
) -> WeakEntity<ProviderPicker> {
    let picker = cx.new(|cx| ProviderPicker {
        ctx: ctx.clone(),
        providers,
        configured,
        methods,
        settles,
        query: cx.new(|cx| InputState::new(window, cx).placeholder("Search providers")),
        show_all: false,
        picked: None,
        key: cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste your API key or token")
                .masked(true)
        }),
        save: Op::default(),
        sign_in: None,
        _subs: Vec::new(),
    });
    picker.update(cx, |p, cx| {
        let (query, key) = (p.query.clone(), p.key.clone());
        p._subs = vec![
            cx.subscribe(&query, |_, _, _: &InputEvent, cx| cx.notify()),
            cx.subscribe_in(&key, window, |p, _, e: &InputEvent, window, cx| match e {
                InputEvent::PressEnter { .. } => p.submit(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
        ];
    });
    let weak = picker.downgrade();
    let first = Rc::new(Cell::new(true));
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            let focus = picker.read(cx).query.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }
        sized(dialog, Size::Xl, window)
            .title("Providers")
            .child(picker.clone())
    });
    weak
}

impl ProviderPicker {
    fn listed(&self, cx: &App) -> Vec<CatalogProvider> {
        let q = self.query.read(cx).value().trim().to_lowercase();
        let list = self.providers.iter().filter(|p| {
            q.is_empty() || p.name.to_lowercase().contains(&q) || p.id.to_lowercase().contains(&q)
        });
        if q.is_empty() && !self.show_all {
            list.take(FEATURED).cloned().collect()
        } else {
            list.cloned().collect()
        }
    }

    fn methods_for(&self, provider: &str) -> Vec<OpencodeSignInMethod> {
        self.methods
            .iter()
            .filter(|m| m.provider.eq_ignore_ascii_case(provider))
            .cloned()
            .collect()
    }

    fn pick(&mut self, provider: CatalogProvider, window: &mut Window, cx: &mut Context<Self>) {
        self.picked = Some(provider);
        self.key.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picked = None;
        self.save.error = None;
        self.key.update(cx, |i, cx| i.set_value("", window, cx));
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.key.read(cx).value().trim().to_string();
        let Some(provider) = self.picked.as_ref().map(|p| p.id.clone()) else {
            return;
        };
        if key.is_empty() || !self.save.start() {
            return;
        }
        call_in(
            &self.ctx,
            move |c| async move { c.opencode_set_provider_key(provider, key).await },
            |this: &mut Self, result, window, cx| {
                if this.save.land(result).is_some() {
                    this.settles.auth.update(cx, |q, cx| q.invalidate(cx));
                    window.close_dialog(cx);
                    super::reauth::succeeded(&this.ctx, HarnessTab::Opencode, cx);
                }
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.picked.clone() else {
            return;
        };
        let methods = self.methods_for(&p.id);
        let settles = self.settles.clone();
        self.sign_in = Some(sign_in::open(
            &self.ctx, p.name, methods, settles, 2, window, cx,
        ));
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "query": self.query.read(cx).value().to_string(),
            "showAll": self.show_all,
            "listed": self.listed(cx).iter().map(|p| &p.id).collect::<Vec<_>>(),
            "picked": self.picked.as_ref().map(|p| &p.id),
            "key": { "draft": !self.key.read(cx).value().is_empty() },
            "save": self.save.dump(),
            "signIn": self.sign_in.as_ref().and_then(|s| s.upgrade()).map(|s| s.read(cx).dump(cx)),
        })
    }

    fn render_list(&self, cx: &mut Context<Self>) -> gpui::Div {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let query = self.query.read(cx).value().trim().to_string();
        let listed = self.listed(cx);
        let rows = listed.iter().cloned().map(|p| {
            let id: SharedString = format!("{ID}:pick:{}", p.id).into();
            let configured = self.configured.contains(&p.id);
            let this = this.clone();
            let name = p.name.clone();
            tracked(
                id.clone(),
                div()
                    .id(ElementId::Name(id))
                    .relative()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(zpx(12.0))
                    .py(zpx(10.0))
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_color(t.edge)
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.4)))
                    .child(div().typed(Type::Body).text_color(t.ink).child(name))
                    .child(if configured {
                        div().typed(Type::Ui).text_color(t.ok).child("configured")
                    } else {
                        div()
                            .text_color(t.ink_dim)
                            .child(icon(Key::ChevronRight, IconSize::Xs))
                    })
                    .on_click(move |_, window, cx| {
                        let p = p.clone();
                        let _ = this.update(cx, |picker, cx| picker.pick(p, window, cx));
                    }),
            )
        });
        let more = query.is_empty() && !self.show_all && self.providers.len() > FEATURED;
        div()
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .child(tracked(
                format!("{ID}:search"),
                div().relative().child(
                    Input::new(&self.query).prefix(
                        div()
                            .text_color(t.ink_dim)
                            .child(icon(Key::Search, IconSize::Sm)),
                    ),
                ),
            ))
            .child(
                div()
                    .id("providers-list")
                    .max_h(zpx(352.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .children(rows)
                    .when(listed.is_empty(), |el| {
                        el.child(
                            div()
                                .py(zpx(24.0))
                                .flex()
                                .justify_center()
                                .typed(Type::Body)
                                .text_color(t.ink_dim)
                                .child(format!("No providers match “{query}”.")),
                        )
                    }),
            )
            .when(more, |el| {
                el.child(div().flex().justify_center().child(link(
                    format!("{ID}:all"),
                    format!("View all providers ({})", self.providers.len()),
                    None,
                    false,
                    on(&this, |p, _, cx| {
                        p.show_all = true;
                        cx.notify();
                    }),
                    cx,
                )))
            })
    }

    fn render_key_entry(
        &self,
        p: &CatalogProvider,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let count = p.models.len();
        let has_free = p.models.iter().any(|m| is_free_model(&m.id));
        let methods = self.methods_for(&p.id);
        let blank = self.key.read(cx).value().trim().is_empty();
        let env = p.env.first().map(|e| format!(" ({e})")).unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap(zpx(8.0))
            .child(link(
                format!("{ID}:back"),
                "All providers",
                None,
                false,
                on(&this, |p, window, cx| p.back(window, cx)),
                cx,
            ))
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(p.name.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(ui::copy(
                        format!(
                            "{count} model{} available",
                            if count == 1 { "" } else { "s" }
                        ),
                        cx,
                    ))
                    .when_some(p.doc.clone(), |el, url| {
                        el.child(link(
                            format!("{ID}:docs"),
                            "Docs",
                            Some(Key::External),
                            false,
                            ui::click(move |_, cx| {
                                crate::effects::run(
                                    crate::effects::Effect::OpenUrl {
                                        url: url.clone(),
                                        browser: None,
                                    },
                                    cx,
                                )
                            }),
                            cx,
                        ))
                    }),
            )
            .when(has_free, |el| {
                el.child(ui::copy(
                    format!(
                        "{}'s free models need no key, so pick them straight from Add models. A key is only required for its paid models.",
                        p.name
                    ),
                    cx,
                ))
            })
            .when(!methods.is_empty(), |el| {
                el.child(ui::row(
                    format!("Sign in with your {} account instead of a key.", p.name),
                    None,
                    ui::button(
                        format!("{ID}:sign-in"),
                        "Sign in",
                        false,
                        on(&this, |p, window, cx| p.sign_in(window, cx)),
                        cx,
                    ),
                    cx,
                ))
            })
            .child(ui::copy(format!("API key{env}"), cx))
            .child(tracked(
                format!("{ID}:key"),
                div().relative().child(ui::input(&self.key, window, cx)),
            ))
            .child(ui::copy(
                "Saved to OpenCode's auth.json (0600), and handed to Hyprlayer's OpenCode server.",
                cx,
            ))
            .children(error_note(self.save.error.as_ref(), cx))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(zpx(8.0))
                    .child(ui::button(
                        format!("{ID}:cancel"),
                        "Cancel",
                        false,
                        on(&this, |p, window, cx| p.back(window, cx)),
                        cx,
                    ))
                    .child(primary(
                        format!("{ID}:save"),
                        if self.save.busy { "Saving…" } else { "Save key" },
                        blank || self.save.busy,
                        on(&this, |p, window, cx| p.submit(window, cx)),
                        cx,
                    )),
            )
    }
}

impl Render for ProviderPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.picked.clone() {
            Some(p) => self.render_key_entry(&p, window, cx),
            None => self.render_list(cx),
        }
    }
}
