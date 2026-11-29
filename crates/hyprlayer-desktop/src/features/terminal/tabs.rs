use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::view::{Kind, TerminalView};
use crate::connection::Connection;
use crate::io::Io;

struct Tab {
    id: u64,
    view: Entity<TerminalView>,
}

/// The terminal tabs: shells, agent PTYs and script runs, one shown at a time.
pub struct Terminals {
    connection: Entity<Connection>,
    io: Io,
    tabs: Vec<Tab>,
    active: Option<u64>,
    next: u64,
}

impl Terminals {
    pub fn new(connection: Entity<Connection>, io: Io) -> Self {
        Self {
            connection,
            io,
            tabs: Vec::new(),
            active: None,
            next: 1,
        }
    }

    pub fn open(
        &mut self,
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        let (connection, io) = (self.connection.clone(), self.io.clone());
        let view = cx.new(|cx| TerminalView::new(kind, connection, io, window, cx));
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        let id = self.next;
        self.next += 1;
        self.tabs.push(Tab {
            id,
            view: view.clone(),
        });
        self.active = Some(id);
        window.focus(&view.focus_handle(cx), cx);
        cx.notify();
        view
    }

    pub fn active(&self) -> Option<Entity<TerminalView>> {
        let id = self.active?;
        self.tabs
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.view.clone())
    }

    pub fn activate(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.tabs.iter().any(|t| t.id == id) {
            self.active = Some(id);
            cx.notify();
        }
    }

    /// A shell is this tab's own and ends with it; an agent or script keeps running for others.
    pub fn close(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let tab = self.tabs.remove(i);
        tab.view.update(cx, |view, cx| view.close(cx));
        if self.active == Some(id) {
            self.active = self.tabs.last().map(|t| t.id);
        }
        cx.notify();
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "active": self.active,
            "tabs": self.tabs.iter().map(|t| {
                let mut tab = t.view.read(cx).dump();
                tab["tab"] = json!(t.id);
                tab
            }).collect::<Vec<_>>(),
        })
    }
}

impl Render for Terminals {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let tabs = self.tabs.iter().map(|tab| {
            let (id, active) = (tab.id, self.active == Some(tab.id));
            let label = tab.view.read(cx).kind().label();
            let key = format!("terminal-tab:{id}");
            let close = format!("terminal-tab-close:{id}");
            tracked(
                key.clone(),
                div()
                    .id(SharedString::from(key))
                    .relative()
                    .h(px(28.0))
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.panel_2))
                    .when(active, |s| s.bg(t.panel_2))
                    .typed(Type::Ui)
                    .text_color(if active { t.ink } else { t.ink_dim })
                    .on_click(cx.listener(move |this, _, _, cx| this.activate(id, cx)))
                    .child(label)
                    .child(tracked(
                        close.clone(),
                        div()
                            .id(SharedString::from(close))
                            .relative()
                            .px(px(4.0))
                            .text_color(t.ink_dim)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close(id, cx);
                            }))
                            .rounded(px(4.0))
                            .hover(move |s| s.bg(t.edge.opacity(0.6)))
                            .child(icon(Key::Close, Size::Xs)),
                    )),
            )
        });
        let body = match self.active() {
            Some(view) => view.into_any_element(),
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("No terminal open")
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(36.0))
                    .px(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .border_b_1()
                    .border_color(t.edge)
                    .children(tabs),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}
