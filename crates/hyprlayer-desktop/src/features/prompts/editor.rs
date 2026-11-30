//! `PromptLibrary.tsx`'s detail card: name, scope overrides, text with its variable picker,
//! shortcut recorder and composer pin, then the preview and run cards.

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, Context, InteractiveElement as _, IntoElement, Keystroke,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::input::{Input, Textarea};
use gpui_component::WindowExt as _;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::dialog::{sized, Size as DialogSize};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::chord;
use super::library::{Menu, PromptLibrary, Recording, Selected};
use super::model::{is_builtin_modified, slug, BuiltinId, PROMPT_INPUT_TOKEN, PROMPT_VARS};
use super::parts::{
    badge, card, chord_pill, code_chip, error_note, idle, label, mac, menu, menu_item, Tone,
};
use crate::features::plan::widgets::toggle;

impl PromptLibrary {
    /// The shortcut the selection has now: a built-in's command chord or the prompt's own.
    fn current_chord(&self, settings: &AppSettings) -> Option<String> {
        match self.selection(settings) {
            Selected::Builtin(id) => {
                chord::effective(&settings.keybindings.overrides, id.def().command_id, mac())
            }
            Selected::Custom(_) => self
                .selected_prompt(settings)
                .and_then(|p| p.chord)
                .map(|c| chord::normalize(&c)),
        }
    }

    /// `conflictLabels`: commands and other prompts already on `candidate`.
    fn conflicts(&self, settings: &AppSettings, candidate: &str) -> Vec<String> {
        let selection = self.selection(settings);
        let own = match &selection {
            Selected::Builtin(id) => id.def().command_id,
            Selected::Custom(_) => "",
        };
        let mut labels: Vec<String> =
            chord::conflicts(candidate, own, &settings.keybindings.overrides, mac())
                .into_iter()
                .map(|c| c.label.to_string())
                .collect();
        for p in &settings.prompts.custom {
            if selection == Selected::Custom(p.id.clone()) {
                continue;
            }
            if p.chord.as_deref().map(chord::normalize).as_deref() == Some(candidate) {
                labels.push(if p.name.is_empty() {
                    "a prompt".into()
                } else {
                    p.name.clone()
                });
            }
        }
        labels
    }

    /// `useChordRecorder`: keystrokes go to the recorder first, so a bound chord records instead
    /// of firing.
    fn start_recording(&mut self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let intercept = cx.intercept_keystrokes(move |event, _, cx| {
            let Some(this) = this.upgrade() else {
                return;
            };
            let keystroke = event.keystroke.clone();
            this.update(cx, |this, cx| this.record(&keystroke, cx));
            cx.stop_propagation();
        });
        self.recording = Some(Recording {
            candidate: None,
            _intercept: intercept,
        });
        cx.notify();
    }

    fn record(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let Some(recording) = self.recording.as_mut() else {
            return;
        };
        let bare = !keystroke.modifiers.modified();
        match keystroke.key.as_str() {
            "escape" if bare => self.recording = None,
            "enter" if bare && recording.candidate.is_some() => {
                if let Some(candidate) = recording.candidate.clone() {
                    self.commit_chord(candidate, cx);
                }
            }
            _ => {
                if let Some(c) = chord::from_keystroke(keystroke, mac()) {
                    recording.candidate = Some(c);
                }
            }
        }
        cx.notify();
    }

    fn commit_chord(&mut self, candidate: String, cx: &mut Context<Self>) {
        let chord = Some(chord::normalize(&candidate));
        self.set_chord(chord, cx);
        self.recording = None;
    }

    fn set_chord(&mut self, chord: Option<String>, cx: &mut Context<Self>) {
        let Some(settings) = self.settings(cx) else {
            return;
        };
        match self.selection(&settings) {
            Selected::Builtin(id) => {
                let command = id.def().command_id;
                self.save(
                    move |s| {
                        s.keybindings
                            .overrides
                            .insert(command.into(), chord.clone());
                    },
                    cx,
                );
            }
            Selected::Custom(id) => self.update_custom(id, move |p| p.chord = chord.clone(), cx),
        }
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.settings(cx) else {
            return;
        };
        let Some(prompt) = self.selected_prompt(&settings) else {
            return;
        };
        let title = format!("Delete “{}”?", prompt.name);
        let this = cx.entity();
        let id = prompt.id.clone();
        let go = Rc::new(move |window: &mut Window, cx: &mut App| {
            let id = id.clone();
            this.update(cx, |this, cx| {
                this.save(move |s| s.prompts.custom.retain(|p| p.id != id), cx);
                this.select(Selected::Builtin(BuiltinId::Commit), window, cx);
            });
        });
        window.open_dialog(cx, move |dialog, _, cx| {
            let go = go.clone();
            sized(dialog, DialogSize::Md).title(title.clone()).footer(
                div()
                    .w_full()
                    .flex()
                    .justify_end()
                    .gap(px(8.0))
                    .child(tracked(
                        "prompt-delete-cancel",
                        button("prompt-delete-cancel", "Cancel", Variant::Subtle, cx)
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    ))
                    .child(tracked(
                        "prompt-delete-confirm",
                        button("prompt-delete-confirm", "Delete", Variant::Danger, cx).on_click(
                            move |_, w, cx| {
                                w.close_dialog(cx);
                                go(w, cx);
                            },
                        ),
                    )),
            )
        });
    }

    fn reset_builtin(&mut self, id: BuiltinId, window: &mut Window, cx: &mut Context<Self>) {
        self.save(
            move |s| {
                s.prompts.builtin_bodies.remove(id.key());
            },
            cx,
        );
        self.body
            .update(cx, |s, cx| s.set_value(id.stock(), window, cx));
    }

    fn insert_variable(
        &mut self,
        token: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.body.update(cx, |s, cx| {
            s.replace(token, window, cx);
            s.focus(window, cx);
        });
        self.menu = None;
        self.schedule(cx);
    }

    fn add_override(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.drafted(cx) else {
            return;
        };
        let Some(prompt) = self.selected_prompt(&settings) else {
            return;
        };
        let (at, body) = (path.clone(), prompt.body.clone());
        self.update_custom(
            prompt.id,
            move |p| {
                p.overrides.insert(at.clone(), body.clone());
            },
            cx,
        );
        self.set_scope(Some(path), window, cx);
    }

    fn remove_override(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(settings), Some(path)) = (self.settings(cx), self.scope.clone()) else {
            return;
        };
        let Some(prompt) = self.selected_prompt(&settings) else {
            return;
        };
        self.update_custom(
            prompt.id,
            move |p| {
                p.overrides.remove(&path);
            },
            cx,
        );
        self.set_scope(None, window, cx);
    }

    fn toggle_menu(&mut self, which: Menu, cx: &mut Context<Self>) {
        self.menu = if self.menu == Some(which) {
            None
        } else {
            Some(which)
        };
        cx.notify();
    }

    pub(super) fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        cx.notify();
    }

    pub(super) fn editor_dump(&self, settings: &AppSettings, cx: &App) -> Value {
        let selection = self.selection(settings);
        let prompt = self.selected_prompt(settings);
        json!({
            "name": self.name.read(cx).value(),
            "body": self.body.read(cx).value(),
            "chord": self.current_chord(settings),
            "pinned": prompt.as_ref().map(|p| p.pinned),
            "modified": match selection {
                Selected::Builtin(id) => is_builtin_modified(settings, id),
                Selected::Custom(_) => false,
            },
            "overrides": prompt.as_ref().map(|p| {
                let mut paths: Vec<&String> = p.overrides.keys().collect();
                paths.sort();
                paths
            }),
            "menu": self.menu.map(|m| format!("{m:?}")),
            "recording": self.recording.as_ref().map(|r| json!({
                "candidate": r.candidate,
                "conflicts": r.candidate.as_deref().map(|c| self.conflicts(settings, c)),
                "reserved": r.candidate.as_deref().is_some_and(|c| chord::is_reserved(c, mac())),
            })),
        })
    }

    pub(super) fn render_detail(
        &mut self,
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let error = self.services.settings.read(cx).error.clone().map(|e| {
            let store = self.services.settings.clone();
            error_note(
                "prompt-save-error",
                &e,
                move |_, _, cx| {
                    store.update(cx, |s, cx| {
                        s.error = None;
                        cx.notify();
                    })
                },
                cx,
            )
        });
        let notice = self.notice.clone().map(|n| self.render_notice(n, cx));
        let editor = self.render_editor(settings, window, cx);
        let preview = self.render_preview(settings, window, cx);
        let info = self.render_run_info(settings, cx);
        div()
            .w_full()
            .max_w(px(1024.0))
            .mx_auto()
            .p(px(32.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .children(error)
            .children(notice)
            .child(editor)
            .child(preview)
            .child(info)
            .into_any_element()
    }

    fn render_notice(&self, n: super::library::Notice, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let (edge, bg, ink) = if n.bad {
            (t.bad.opacity(0.3), t.bad.opacity(0.1), t.bad)
        } else {
            (t.edge, t.panel_2, t.ink)
        };
        tracked(
            "prompt-notice",
            div()
                .relative()
                .flex()
                .items_start()
                .gap(px(8.0))
                .rounded(px(3.0))
                .border_1()
                .border_color(edge)
                .bg(bg)
                .p(px(12.0))
                .typed(Type::Body)
                .child(div().flex_1().min_w_0().text_color(ink).child(n.message))
                .child(tracked(
                    "prompt-notice-dismiss",
                    div()
                        .id("prompt-notice-dismiss")
                        .relative()
                        .cursor_pointer()
                        .text_color(t.ink_dim)
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.notice = None;
                            cx.notify();
                        }))
                        .child(icon(Key::Close, Size::Xs)),
                )),
        )
        .into_any_element()
    }

    fn render_editor(
        &mut self,
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let selection = self.selection(settings);
        let builtin = match &selection {
            Selected::Builtin(id) => Some(*id),
            Selected::Custom(_) => None,
        };
        let prompt = self.selected_prompt(settings);
        let modified = builtin.is_some_and(|id| is_builtin_modified(settings, id));
        let name = match builtin {
            Some(id) => id.def().name.to_string(),
            None => self.name.read(cx).value().to_string(),
        };
        let glyph = match builtin {
            Some(BuiltinId::Commit) => Key::Commit,
            Some(BuiltinId::Ship) => Key::PullRequest,
            None => Key::Prompt,
        };
        let slugged = slug(&name);
        let header = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .flex_none()
                    .text_color(t.accent)
                    .child(icon(glyph, Size::Md)),
            )
            .map(|el| match builtin {
                Some(_) => el
                    .child(
                        div()
                            .typed(Type::Body)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child(name.clone()),
                    )
                    .child(badge("Built-in", Tone::Dim, cx)),
                None => el.child(tracked(
                    "prompt-editor:name",
                    div()
                        .relative()
                        .w(px(240.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(Input::new(&self.name)),
                )),
            })
            .when(prompt.is_some() && !slugged.is_empty(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .px(px(6.0))
                        .py(px(2.0))
                        .typed(Type::UiSm)
                        .font_family(hyprlayer_ui::fonts::MONO)
                        .text_color(t.ink_dim)
                        .child(format!("/{slugged}")),
                )
            })
            .when(modified, |el| el.child(badge("Modified", Tone::Warn, cx)))
            .child(
                div()
                    .ml_auto()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(tracked(
                        "prompt-editor:export",
                        idle(
                            button("prompt-editor:export", "Export", Variant::Subtle, cx)
                                .child(icon(Key::Export, Size::Sm)),
                            !self.exporting,
                        )
                        .when(!self.exporting, |el| {
                            el.on_click(
                                cx.listener(|this, _, window, cx| this.export_selected(window, cx)),
                            )
                        }),
                    ))
                    .children(builtin.filter(|_| modified).map(|id| {
                        tracked(
                            "prompt-editor:reset",
                            button(
                                "prompt-editor:reset",
                                "Reset to default",
                                Variant::Subtle,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| this.reset_builtin(id, window, cx),
                            )),
                        )
                    }))
                    .children(prompt.as_ref().map(|_| {
                        tracked(
                            "prompt-editor:delete",
                            button("prompt-editor:delete", "Delete", Variant::Danger, cx).on_click(
                                cx.listener(|this, _, window, cx| this.confirm_delete(window, cx)),
                            ),
                        )
                    })),
            );
        let scope = self.render_scope(prompt.as_ref(), window, cx);
        let text = self.render_text(prompt.as_ref(), window, cx);
        let lower = self.render_shortcut_and_pin(settings, builtin, prompt.as_ref(), cx);
        tracked(
            "prompt-editor",
            card(cx)
                .relative()
                .flex()
                .flex_col()
                .child(header)
                .child(scope)
                .child(text)
                .child(lower),
        )
        .into_any_element()
    }

    fn render_scope(
        &mut self,
        prompt: Option<&hyprlayer_core::settings::CustomPrompt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let section = div()
            .mt(px(16.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(label("Scope", cx));
        let Some(prompt) = prompt else {
            return section
                .child(
                    div()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child("Built-in prompts are global and can't be scoped."),
                )
                .into_any_element();
        };
        let chip = move |id: String, text: String, on: bool| {
            div()
                .id(SharedString::from(id))
                .relative()
                .rounded(px(6.0))
                .border_1()
                .px(px(10.0))
                .py(px(4.0))
                .typed(Type::Ui)
                .font_weight(gpui::FontWeight::MEDIUM)
                .cursor_pointer()
                .map(|el| {
                    if on {
                        el.border_color(t.accent.opacity(0.4))
                            .bg(t.accent.opacity(0.15))
                            .text_color(t.accent)
                    } else {
                        el.border_color(t.edge)
                            .bg(t.panel_2)
                            .text_color(t.ink_dim)
                            .hover(move |s| s.text_color(t.ink))
                    }
                })
                .child(text)
        };
        let mut chips = vec![tracked(
            "prompt-scope:global",
            chip(
                "prompt-scope:global".into(),
                "Global".into(),
                self.scope.is_none(),
            )
            .on_click(cx.listener(|this, _, window, cx| this.set_scope(None, window, cx))),
        )
        .into_any_element()];
        let mut paths: Vec<String> = prompt.overrides.keys().cloned().collect();
        paths.sort();
        for path in paths {
            let on = self.scope.as_deref() == Some(path.as_str());
            let name = self.project_name(&path, cx);
            let id = format!("prompt-scope:{path}");
            let at = path.clone();
            chips.push(
                tracked(
                    id.clone(),
                    chip(id, name, on).on_click(cx.listener(move |this, _, window, cx| {
                        this.set_scope(Some(at.clone()), window, cx)
                    })),
                )
                .into_any_element(),
            );
        }
        let available: Vec<(String, String)> = self
            .projects(cx)
            .into_iter()
            .filter(|p| !prompt.overrides.contains_key(&p.path))
            .map(|p| (p.path, p.mapped_name))
            .collect();
        let picker = (self.menu == Some(Menu::Overrides)).then(|| {
            let mut items = vec![div()
                .px(px(8.0))
                .py(px(4.0))
                .child(label("Add override for…", cx))
                .into_any_element()];
            for (path, name) in &available {
                let id = format!("prompt-override:{path}");
                let at = path.clone();
                items.push(
                    tracked(
                        id.clone(),
                        menu_item(id, cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.add_override(at.clone(), window, cx)
                            }))
                            .child(name.clone()),
                    )
                    .into_any_element(),
                );
            }
            if available.is_empty() {
                items.push(
                    div()
                        .px(px(8.0))
                        .py(px(6.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child("Every project already has an override.")
                        .into_any_element(),
                );
            }
            let this = cx.weak_entity();
            menu(
                "prompt-override-menu",
                176.0,
                items,
                move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.close_menu(cx));
                },
                window,
                cx,
            )
        });
        let add = div()
            .relative()
            .flex()
            .flex_col()
            .child(tracked(
                "prompt-scope:add",
                div()
                    .id("prompt-scope:add")
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_dashed()
                    .border_color(t.edge)
                    .px(px(8.0))
                    .py(px(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.border_color(t.accent.opacity(0.5)).text_color(t.ink))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_menu(Menu::Overrides, cx)))
                    .child(icon(Key::Add, Size::Xs))
                    .child("Project override…"),
            ))
            .children(picker);
        let caption = match &self.scope {
            Some(path) => format!(
                "Editing the override used only in {}. The global prompt stays untouched.",
                self.project_name(path, cx)
            ),
            None => "Used by every project unless a project override exists.".into(),
        };
        section
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .children(chips)
                    .child(add),
            )
            .child(div().typed(Type::Ui).text_color(t.ink_dim).child(caption))
            .into_any_element()
    }

    fn render_text(
        &mut self,
        prompt: Option<&hyprlayer_core::settings::CustomPrompt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let scoped = self
            .scope
            .clone()
            .filter(|path| prompt.is_some_and(|p| p.overrides.contains_key(path)));
        let overrides = scoped.map(|path| {
            let name = self.project_name(&path, cx);
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .rounded(px(4.0))
                        .bg(t.brand.opacity(0.15))
                        .px(px(6.0))
                        .py(px(2.0))
                        .typed(Type::Tag)
                        .text_color(t.brand)
                        .child(format!("Overrides global in {name}").to_uppercase()),
                )
                .child(tracked(
                    "prompt-editor:remove-override",
                    div()
                        .id("prompt-editor:remove-override")
                        .relative()
                        .typed(Type::UiSm)
                        .text_color(t.ink_dim)
                        .underline()
                        .cursor_pointer()
                        .hover(move |s| s.text_color(t.bad))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.remove_override(window, cx)),
                        )
                        .child("Remove override"),
                ))
        });
        let vars = (self.menu == Some(Menu::Vars)).then(|| {
            let mut items: Vec<AnyElement> = PROMPT_VARS
                .iter()
                .map(|v| {
                    let id = format!("prompt-var:{}", v.token);
                    let token = v.token;
                    tracked(
                        id.clone(),
                        menu_item(id, cx)
                            .gap(px(10.0))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.insert_variable(token, window, cx)
                            }))
                            .child(code_chip(v.token, t.brand))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(t.ink_dim)
                                    .child(v.desc),
                            ),
                    )
                    .into_any_element()
                })
                .collect();
            items.push(div().my(px(4.0)).h(px(1.0)).bg(t.edge).into_any_element());
            items.push(
                tracked(
                    "prompt-var:input",
                    menu_item("prompt-var:input", cx)
                        .gap(px(10.0))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.insert_variable(PROMPT_INPUT_TOKEN, window, cx)
                        }))
                        .child(code_chip(PROMPT_INPUT_TOKEN, t.accent))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(t.ink_dim)
                                .child("Ask me for a value when it runs"),
                        ),
                )
                .into_any_element(),
            );
            items.push(
                div()
                    .px(px(10.0))
                    .pt(px(2.0))
                    .pb(px(4.0))
                    .typed(Type::UiSm)
                    .text_color(t.ink_dim.opacity(0.8))
                    .child(
                        "Name the field with {{input:which module}}. Repeat a token to fill it once and use it twice.",
                    )
                    .into_any_element(),
            );
            let this = cx.weak_entity();
            menu(
                "prompt-var-menu",
                176.0,
                items,
                move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.close_menu(cx));
                },
                window,
                cx,
            )
        });
        div()
            .mt(px(16.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(label("Prompt text", cx))
                    .children(overrides),
            )
            .child(tracked(
                "prompt-editor:body",
                div()
                    .relative()
                    .w_full()
                    .min_h(px(160.0))
                    .typed(Type::Meta)
                    .child(Textarea::new(&self.body)),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .child(tracked(
                                "prompt-editor:vars",
                                div()
                                    .id("prompt-editor:vars")
                                    .relative()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(t.edge)
                                    .bg(t.panel_2)
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .typed(Type::Ui)
                                    .text_color(t.brand)
                                    .cursor_pointer()
                                    .hover(move |s| s.border_color(t.brand.opacity(0.6)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_menu(Menu::Vars, cx)
                                    }))
                                    .child(icon(Key::Braces, Size::Xs))
                                    .child("Insert variable"),
                            ))
                            .children(vars),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child("Variables resolve from the worktree;")
                            .child(
                                div()
                                    .font_family(hyprlayer_ui::fonts::MONO)
                                    .child(PROMPT_INPUT_TOKEN),
                            )
                            .child("asks you when the prompt runs."),
                    ),
            )
            .into_any_element()
    }

    fn render_shortcut_and_pin(
        &mut self,
        settings: &AppSettings,
        builtin: Option<BuiltinId>,
        prompt: Option<&hyprlayer_core::settings::CustomPrompt>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let current = self.current_chord(settings);
        let shortcut = match self.recording.as_ref().map(|r| r.candidate.clone()) {
            Some(candidate) => {
                let conflicts = candidate
                    .as_deref()
                    .map(|c| self.conflicts(settings, c))
                    .unwrap_or_default();
                let reserved = candidate
                    .as_deref()
                    .is_some_and(|c| chord::is_reserved(c, mac()));
                let ready = candidate.is_some();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(tracked(
                                "prompt-chord:candidate",
                                div().relative().child(match candidate.as_deref() {
                                    Some(c) => chord_pill(Some(c), cx),
                                    None => div()
                                        .typed(Type::Ui)
                                        .text_color(t.ink_dim)
                                        .child("Press a shortcut…"),
                                }),
                            ))
                            .child(tracked(
                                "prompt-chord:save",
                                idle(
                                    button("prompt-chord:save", "Save", Variant::Primary, cx),
                                    ready,
                                )
                                .when_some(
                                    candidate.clone(),
                                    |el, c| {
                                        el.on_click(cx.listener(move |this, _, _, cx| {
                                            this.commit_chord(c.clone(), cx)
                                        }))
                                    },
                                ),
                            ))
                            .child(tracked(
                                "prompt-chord:cancel",
                                button("prompt-chord:cancel", "Cancel", Variant::Subtle, cx)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.recording = None;
                                        cx.notify();
                                    })),
                            )),
                    )
                    .when(!conflicts.is_empty(), |el| {
                        el.child(
                            div()
                                .typed(Type::Ui)
                                .text_color(t.warn_ink)
                                .child(format!("Already used by {}", conflicts.join(", "))),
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
            }
            None => {
                let set = current.is_some();
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(tracked(
                        "prompt-chord:current",
                        div().relative().child(chord_pill(current.as_deref(), cx)),
                    ))
                    .child(tracked(
                        "prompt-chord:edit",
                        button("prompt-chord:edit", "Edit", Variant::Subtle, cx)
                            .on_click(cx.listener(|this, _, _, cx| this.start_recording(cx))),
                    ))
                    .child(tracked(
                        "prompt-chord:clear",
                        idle(
                            button("prompt-chord:clear", "Clear", Variant::Subtle, cx),
                            set,
                        )
                        .when(set, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| this.set_chord(None, cx)))
                        }),
                    ))
            }
        };
        let pin = match (builtin, prompt) {
            (Some(_), _) | (None, None) => div()
                .typed(Type::Body)
                .text_color(t.ink)
                .child("Available in every project"),
            (None, Some(p)) => {
                let (id, pinned) = (p.id.clone(), p.pinned);
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        toggle("prompt-editor:pin", pinned, true, cx).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.update_custom(id.clone(), move |p| p.pinned = !pinned, cx)
                            },
                        )),
                    )
                    .child(div().typed(Type::Body).text_color(t.ink).child(if pinned {
                        "Shown in the composer bar"
                    } else {
                        "Hidden from the composer bar"
                    }))
            }
        };
        div()
            .mt(px(16.0))
            .pt(px(16.0))
            .border_t_1()
            .border_color(t.edge.opacity(0.5))
            .flex()
            .gap(px(20.0))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(label("Keyboard shortcut", cx))
                    .child(shortcut)
                    .child(
                        div()
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child("Works anywhere in the app; runs in the focused workstream."),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(label(
                        if builtin.is_some() {
                            "Availability"
                        } else {
                            "Pin to composer"
                        },
                        cx,
                    ))
                    .child(pin),
            )
            .into_any_element()
    }
}
