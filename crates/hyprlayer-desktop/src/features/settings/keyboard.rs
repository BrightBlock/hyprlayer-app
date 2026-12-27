//! Keyboard (`KeyboardSettings.tsx`): each command's chord, recorded, reset or unbound into
//! `keybindings.overrides`; `keymap::rebind` applies them.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Context, FocusHandle, InteractiveElement as _, IntoElement, Keystroke, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div,
};
use hyprlayer_ui::button::{Variant, button};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::ui::{self, click};
use super::{Ctx, Section, Tab};
use crate::keymap::{self, COMMANDS, Category, Command, Overrides, When};
use crate::navigation::Route;

const CATEGORIES: [(Category, &str); 8] = [
    (Category::Navigation, "Navigation"),
    (Category::View, "View"),
    (Category::Workspace, "Workspace"),
    (Category::Terminal, "Terminal"),
    (Category::Session, "Session"),
    (Category::Library, "Library"),
    (Category::Review, "Code Review"),
    (Category::Help, "Help"),
];

const MAC: bool = cfg!(target_os = "macos");

fn hint(when: When) -> Option<&'static str> {
    match when {
        When::Always => Some("Everywhere"),
        When::Project => Some("In a project"),
        When::Workstream => Some("In a workstream"),
        When::Session => Some("In a session"),
        When::Review => None,
    }
}

pub struct Keyboard {
    ctx: Ctx,
    this: WeakEntity<Self>,
    /// Held while recording, so no text field takes the keys.
    focus: FocusHandle,
    recording: Option<&'static str>,
    candidate: Option<String>,
    /// Sees every key before the keymap does, so a bound chord records instead of firing.
    intercept: Option<Subscription>,
}

impl Keyboard {
    pub fn new(ctx: &Ctx, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&ctx.settings, |_, _, cx| cx.notify()).detach();
        Self {
            ctx: ctx.clone(),
            this: cx.weak_entity(),
            focus: cx.focus_handle(),
            recording: None,
            candidate: None,
            intercept: None,
        }
    }

    fn overrides(&self, cx: &App) -> Overrides {
        self.ctx
            .settings
            .read(cx)
            .view()
            .map(|a| a.keybindings.overrides)
            .unwrap_or_default()
    }

    /// The page is on screen; a cached page left recording must not keep the keyboard.
    fn shown(&self, cx: &App) -> bool {
        self.ctx
            .nav
            .upgrade()
            .is_some_and(|n| n.read(cx).route == Route::Settings && n.read(cx).overlay.is_none())
            && self
                .ctx
                .page
                .upgrade()
                .is_some_and(|p| p.read(cx).section == Section::Keyboard)
    }

    fn record(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = Some(id);
        self.candidate = None;
        self.focus.focus(window, cx);
        let this = self.this.clone();
        self.intercept = Some(cx.intercept_keystrokes(move |event, _, cx| {
            let Some(entity) = this.upgrade() else {
                return;
            };
            if !entity.read(cx).shown(cx) {
                entity.update(cx, |this, cx| this.stop(cx));
                return;
            }
            cx.stop_propagation();
            entity.update(cx, |this, cx| this.key(&event.keystroke, cx));
        }));
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.recording = None;
        self.candidate = None;
        self.intercept = None;
        cx.notify();
    }

    fn key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let bare = !keystroke.modifiers.modified();
        match keystroke.key.as_str() {
            "escape" => self.stop(cx),
            "enter" if bare && self.savable() => self.commit(cx),
            _ => {
                if let Some(chord) = keymap::chord_from(keystroke, MAC) {
                    self.candidate = Some(chord);
                    cx.notify();
                }
            }
        }
    }

    fn savable(&self) -> bool {
        self.recording
            .and_then(keymap::command)
            .zip(self.candidate.as_deref())
            .is_some_and(|(cmd, chord)| keymap::accepts(cmd, chord))
    }

    fn save(&self, patch: impl Fn(&mut Overrides) + 'static, cx: &mut App) {
        self.ctx.settings.update(cx, |s, cx| {
            s.save(move |a| patch(&mut a.keybindings.overrides), cx)
        });
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        let (Some(id), Some(chord)) = (self.recording, self.candidate.clone()) else {
            return;
        };
        if !self.savable() {
            return;
        }
        let chord = keymap::normalize_chord(&chord);
        if self.overrides(cx).get(id) != Some(&Some(chord.clone())) {
            self.save(
                move |o| _ = o.insert(id.to_string(), Some(chord.clone())),
                cx,
            );
        }
        self.stop(cx);
    }

    fn act(&self, f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) -> ui::Click {
        let this = self.this.clone();
        click(move |window, cx| {
            let _ = this.update(cx, |this, cx| f(this, window, cx));
        })
    }

    fn pill(chord: Option<&str>, cx: &App) -> impl IntoElement {
        let t = tokens(cx);
        match chord {
            Some(chord) => div()
                .px(zpx(10.0))
                .py(zpx(4.0))
                .rounded(zpx(6.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .typed(Type::Body)
                .text_color(t.ink)
                .child(keymap::format_chord(chord, MAC)),
            None => div()
                .typed(Type::Ui)
                .italic()
                .text_color(t.ink_dim)
                .child("Unbound"),
        }
    }

    fn render_row(
        &self,
        cmd: &'static Command,
        overrides: &Overrides,
        cx: &App,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let id = cmd.id;
        let key = |what: &str| format!("settings:keyboard:{id}:{what}");
        let controls = if self.recording == Some(id) {
            let candidate = self.candidate.clone();
            let savable = self.savable();
            let conflicts = candidate
                .as_deref()
                .map(|c| keymap::conflicts(c, id, overrides, MAC))
                .unwrap_or_default();
            let reserved = candidate
                .as_deref()
                .is_some_and(|c| keymap::is_reserved(c, MAC));
            let this = self.this.clone();
            div()
                .flex()
                .flex_col()
                .items_end()
                .gap(zpx(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(match &candidate {
                            Some(c) => Self::pill(Some(c), cx).into_any_element(),
                            None => div()
                                .typed(Type::Ui)
                                .text_color(t.ink_dim)
                                .child("Press a shortcut…")
                                .into_any_element(),
                        })
                        .child(tracked(
                            key("save"),
                            button(key("save"), "Save", Variant::Primary, Ground::Panel, cx)
                                .h(zpx(32.0))
                                .typed(Type::Body)
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .when(!savable, |b| b.opacity(0.5).cursor_default())
                                .when(savable, |b| {
                                    b.on_click(move |_, _, cx| {
                                        let _ = this.update(cx, |this, cx| this.commit(cx));
                                    })
                                }),
                        ))
                        .child(ui::button(
                            key("cancel"),
                            "Cancel",
                            false,
                            self.act(|this, _, cx| this.stop(cx)),
                            cx,
                        )),
                )
                .when(candidate.is_some() && !savable, |el| {
                    el.child(
                        div()
                            .typed(Type::Ui)
                            .text_color(t.warn_ink)
                            .child("Needs a modifier, since it also works while typing"),
                    )
                })
                .when(!conflicts.is_empty(), |el| {
                    let names: Vec<&str> = conflicts.iter().map(|c| c.label).collect();
                    el.child(
                        div()
                            .typed(Type::Ui)
                            .text_color(t.warn_ink)
                            .child(format!("Already used by {}", names.join(", "))),
                    )
                })
                .when(reserved, |el| {
                    el.child(
                        div()
                            .typed(Type::Ui)
                            .text_color(t.warn_ink)
                            .child("This is a system shortcut, so the OS may intercept it."),
                    )
                })
        } else {
            let effective = keymap::effective_chord(cmd, overrides, MAC);
            let overridden = overrides.contains_key(id);
            div()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .children(
                    keymap::effective_alternates(cmd, overrides, MAC)
                        .into_iter()
                        .map(|alt| {
                            div()
                                .flex()
                                .items_center()
                                .gap(zpx(8.0))
                                .typed(Type::Ui)
                                .text_color(t.ink_dim)
                                .child(Self::pill(Some(&alt), cx))
                                .child("or")
                        }),
                )
                .child(Self::pill(effective.as_deref(), cx))
                .child(ui::button(
                    key("edit"),
                    "Edit",
                    false,
                    self.act(move |this, window, cx| this.record(id, window, cx)),
                    cx,
                ))
                .child(ui::button(
                    key("reset"),
                    "Reset",
                    !overridden,
                    self.act(move |this, _, cx| {
                        if this.overrides(cx).contains_key(id) {
                            this.save(move |o| _ = o.remove(id), cx);
                        }
                    }),
                    cx,
                ))
                .child(ui::button(
                    key("unbind"),
                    "Unbind",
                    effective.is_none(),
                    self.act(move |this, _, cx| {
                        if this.overrides(cx).get(id) != Some(&None) {
                            this.save(move |o| _ = o.insert(id.to_string(), None), cx);
                        }
                    }),
                    cx,
                ))
        };
        div()
            .flex()
            .items_start()
            .justify_between()
            .gap(zpx(16.0))
            .py(zpx(12.0))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(zpx(2.0))
                    .child(div().typed(Type::Body).text_color(t.ink).child(cmd.label))
                    .children(hint(cmd.when).map(|hint| ui::copy(hint, cx))),
            )
            .child(div().flex_none().child(controls))
    }
}

/// The keystrokes the live keymap binds `cmd` to, so a dump shows an override took effect.
fn bound(cmd: &Command, cx: &App) -> Vec<String> {
    let action = (cmd.action)();
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    keymap
        .bindings_for_action(action.as_ref())
        .map(|b| {
            b.keystrokes()
                .iter()
                .map(|k| {
                    let k = k.inner();
                    let m = &k.modifiers;
                    [
                        (m.control, "ctrl"),
                        (m.alt, "alt"),
                        (m.shift, "shift"),
                        (m.platform, "cmd"),
                        (m.function, "fn"),
                    ]
                    .into_iter()
                    .filter(|(on, _)| *on)
                    .map(|(_, name)| name)
                    .chain([k.key.as_str()])
                    .collect::<Vec<_>>()
                    .join("-")
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

impl Render for Keyboard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.ctx.settings.read(cx);
        let Some(a) = store.view() else {
            return div();
        };
        let error = store.error.as_ref().map(|e| e.message.clone());
        let overrides = a.keybindings.overrides;
        div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .children(error.map(|e| ui::note(e, true, cx)))
            .children(CATEGORIES.iter().map(|(category, title)| {
                ui::card(cx)
                    .child(ui::card_title(*title, cx).mb(zpx(12.0)))
                    .child(ui::rows(
                        COMMANDS
                            .iter()
                            .filter(|c| c.category == *category)
                            .map(|c| self.render_row(c, &overrides, cx).into_any_element()),
                        cx,
                    ))
            }))
    }
}

impl Tab for Keyboard {
    fn dump(&self, cx: &App) -> Value {
        let store = self.ctx.settings.read(cx);
        let Some(a) = store.view() else {
            return Value::Null;
        };
        let overrides = &a.keybindings.overrides;
        let conflicts = self
            .recording
            .zip(self.candidate.as_deref())
            .map(|(id, c)| {
                keymap::conflicts(c, id, overrides, MAC)
                    .iter()
                    .map(|c| c.id)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        json!({
            "overrides": overrides,
            "effective": COMMANDS.iter().map(|c| (c.id.to_string(), json!(keymap::effective_chord(c, overrides, MAC)))).collect::<serde_json::Map<_, _>>(),
            "bound": COMMANDS.iter().filter(|c| overrides.contains_key(c.id)).map(|c| (c.id.to_string(), json!(bound(c, cx)))).collect::<serde_json::Map<_, _>>(),
            "recording": self.recording,
            "candidate": self.candidate,
            "refused": self.candidate.is_some() && !self.savable(),
            "conflicts": conflicts,
            "reserved": self.candidate.as_deref().is_some_and(|c| keymap::is_reserved(c, MAC)),
            "saving": store.pending() > 0,
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}
