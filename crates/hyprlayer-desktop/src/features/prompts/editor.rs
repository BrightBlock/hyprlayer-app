//! `PromptLibrary.tsx`'s detail card: name, scope overrides, text with its variable picker,
//! shortcut recorder and composer pin, then the preview and run cards.

use std::collections::BTreeSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Div, InteractiveElement as _, IntoElement, Keystroke,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    relative,
};
use gpui_component::WindowExt as _;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::dialog::{Size as DialogSize, sized};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};
use serde_json::{Value, json};

use super::chord;
use super::library::{Menu, PromptLibrary, Recording, Selected};
use super::model::{BuiltinId, PROMPT_INPUT_TOKEN, PROMPT_VARS, is_builtin_modified, slug};
use super::parts::{chord_pill, code_chip, label, mac};
use crate::error::error_note_raw as error_note;
use hyprlayer_ui::button::Btn;
use hyprlayer_ui::card::panel as card;
use hyprlayer_ui::card::with_code;
use hyprlayer_ui::field::text_area;
use hyprlayer_ui::field::text_input;
use hyprlayer_ui::popover::menu;
use hyprlayer_ui::popover::menu_above;
use hyprlayer_ui::popover::menu_item;
use hyprlayer_ui::switch::toggle;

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
        let prompts = settings
            .prompts
            .custom
            .iter()
            .filter(|p| !matches!(&selection, Selected::Custom(id) if *id == p.id))
            .filter(|p| p.chord.as_deref().map(chord::normalize).as_deref() == Some(candidate))
            .map(|p| {
                if p.name.is_empty() {
                    "a prompt".into()
                } else {
                    p.name.clone()
                }
            });
        chord::conflicts(candidate, own, &settings.keybindings.overrides, mac())
            .into_iter()
            .map(|c| c.label.to_string())
            .chain(prompts)
            .collect()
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
        match (keystroke.key.as_str(), recording.candidate.clone()) {
            ("escape", _) if bare => self.recording = None,
            ("enter", Some(candidate)) if bare => self.commit_chord(candidate, cx),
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
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let go = go.clone();
            sized(dialog, DialogSize::Md, window)
                .close_button(false)
                .title(hyprlayer_ui::dialog::title(title.clone()))
                .footer(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .gap(zpx(8.0))
                        .child(
                            Btn::new("prompt-delete-cancel", "Cancel")
                                .render(|_, w, cx| w.close_dialog(cx), cx),
                        )
                        .child(Btn::new("prompt-delete-confirm", "Delete").danger().render(
                            move |_, w, cx| {
                                w.close_dialog(cx);
                                go(w, cx);
                            },
                            cx,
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

    pub(super) fn toggle_menu(&mut self, which: Menu, cx: &mut Context<Self>) {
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

    /// Escape closes the open dropdown; false when none was open.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.menu.is_some();
        self.close_menu(cx);
        open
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
            "overrides": prompt.as_ref().map(|p| p.overrides.keys().collect::<BTreeSet<_>>()),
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
                Some(Box::new(move |_, _, cx| {
                    store.update(cx, |s, cx| {
                        s.error = None;
                        cx.notify();
                    })
                })),
                cx,
            )
        });
        let editor = self.render_editor(settings, window, cx);
        let preview = self.render_preview(settings, window, cx);
        let info = self.render_run_info(settings, cx);
        div()
            .w_full()
            .max_w(zpx(1024.0))
            .mx_auto()
            .p(zpx(32.0))
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .children(error)
            .child(editor)
            .child(preview)
            .child(info)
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
            .gap(zpx(10.0))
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
                        .w(zpx(240.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(text_input(&self.name, cx).font_weight(gpui::FontWeight::MEDIUM)),
                )),
            })
            .when(prompt.is_some() && !slugged.is_empty(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .rounded(zpx(4.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .px(zpx(6.0))
                        .py(zpx(2.0))
                        .typed(Type::UiSm)
                        .font_family(hyprlayer_ui::fonts::mono().family)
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
                    .gap(zpx(8.0))
                    .child(
                        Btn::new("prompt-editor:export", "Export")
                            .icon(Key::Export)
                            .disabled(self.exporting)
                            .render(
                                cx.listener(|this, _, window, cx| this.export_selected(window, cx)),
                                cx,
                            ),
                    )
                    .children(builtin.filter(|_| modified).map(|id| {
                        Btn::new("prompt-editor:reset", "Reset to default").render(
                            cx.listener(move |this, _, window, cx| {
                                this.reset_builtin(id, window, cx)
                            }),
                            cx,
                        )
                    }))
                    .children(prompt.as_ref().map(|_| {
                        Btn::new("prompt-editor:delete", "Delete").danger().render(
                            cx.listener(|this, _, window, cx| this.confirm_delete(window, cx)),
                            cx,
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
            .mt(zpx(16.0))
            .flex()
            .flex_col()
            .gap(zpx(6.0))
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
                .rounded(zpx(6.0))
                .border_1()
                .px(zpx(10.0))
                .py(zpx(4.0))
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
        let global = tracked(
            "prompt-scope:global",
            chip(
                "prompt-scope:global".into(),
                "Global".into(),
                self.scope.is_none(),
            )
            .on_click(cx.listener(|this, _, window, cx| this.set_scope(None, window, cx))),
        )
        .into_any_element();
        let scoped = prompt.overrides.keys().collect::<BTreeSet<_>>();
        let chips: Vec<AnyElement> = std::iter::once(global)
            .chain(scoped.into_iter().map(|path| {
                let on = self.scope.as_deref() == Some(path.as_str());
                let name = self.project_name(path, cx);
                let id = format!("prompt-scope:{path}");
                let at = path.clone();
                tracked(
                    id.clone(),
                    chip(id, name, on).on_click(cx.listener(move |this, _, window, cx| {
                        this.set_scope(Some(at.clone()), window, cx)
                    })),
                )
                .into_any_element()
            }))
            .collect();
        let available: Vec<(String, String)> = self
            .projects(cx)
            .into_iter()
            .filter(|p| !prompt.overrides.contains_key(&p.path))
            .map(|p| (p.path, p.mapped_name))
            .collect();
        let picker = (self.menu == Some(Menu::Overrides)).then(|| {
            let header = div()
                .px(zpx(8.0))
                .py(zpx(4.0))
                .child(label("Add override for…", cx))
                .into_any_element();
            let rows = available.iter().map(|(path, name)| {
                let id = format!("prompt-override:{path}");
                let at = path.clone();
                menu_item(id, name.clone(), false, false, None, cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add_override(at.clone(), window, cx)
                    }))
                    .into_any_element()
            });
            let none = available.is_empty().then(|| {
                div()
                    .px(zpx(8.0))
                    .py(zpx(6.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("Every project already has an override.")
                    .into_any_element()
            });
            let items = std::iter::once(header).chain(rows).chain(none).collect();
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
                    .gap(zpx(4.0))
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_dashed()
                    .border_color(t.edge)
                    .px(zpx(8.0))
                    .py(zpx(4.0))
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
                    .gap(zpx(6.0))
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
                .gap(zpx(8.0))
                .child(
                    div()
                        .rounded(zpx(4.0))
                        .bg(t.brand.opacity(0.15))
                        .px(zpx(6.0))
                        .py(zpx(2.0))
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
            let vars = PROMPT_VARS.iter().map(|v| {
                let id = format!("prompt-var:{}", v.token);
                let token = v.token;
                let row = var_row(code_chip(v.token, t.brand), v.desc, cx);
                menu_item(id, row, false, false, None, cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.insert_variable(token, window, cx)
                    }))
                    .into_any_element()
            });
            let input = var_row(
                code_chip(PROMPT_INPUT_TOKEN, t.accent),
                "Ask me for a value when it runs",
                cx,
            );
            let items = vars
                .chain([
                    div().my(zpx(4.0)).h(zpx(1.0)).bg(t.edge).into_any_element(),
                    menu_item("prompt-var:input", input, false, false, None, cx)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.insert_variable(PROMPT_INPUT_TOKEN, window, cx)
                        }))
                        .into_any_element(),
                    div()
                        .px(zpx(10.0))
                        .pt(zpx(2.0))
                        .pb(zpx(4.0))
                        .typed(Type::UiSm)
                        .line_height(Type::UiSm.leading(PROSE))
                        .child(with_code(
                            "Name the field with ",
                            "{{input:which module}}",
                            ". Repeat a token to fill it once and use it twice.",
                            t.ink_dim.opacity(0.8),
                        ))
                        .into_any_element(),
                ])
                .collect();
            let this = cx.weak_entity();
            menu_above(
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
            .mt(zpx(16.0))
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(label("Prompt text", cx))
                    .children(overrides),
            )
            .child(tracked(
                "prompt-editor:body",
                div().relative().w_full().min_h(zpx(160.0)).child(
                    text_area(&self.body, Type::Meta, cx)
                        .line_height(relative(1.65))
                        .px(zpx(2.0))
                        .py(zpx(2.0))
                        .rounded(zpx(6.0)),
                ),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(10.0))
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .children(vars)
                            .child(tracked(
                                "prompt-editor:vars",
                                div()
                                    .id("prompt-editor:vars")
                                    .relative()
                                    .flex()
                                    .items_center()
                                    .gap(zpx(6.0))
                                    .rounded(zpx(6.0))
                                    .border_1()
                                    .border_color(t.edge)
                                    .bg(t.panel_2)
                                    .px(zpx(8.0))
                                    .py(zpx(4.0))
                                    .typed(Type::Ui)
                                    .text_color(t.brand)
                                    .cursor_pointer()
                                    .hover(move |s| s.border_color(t.brand.opacity(0.6)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_menu(Menu::Vars, cx)
                                    }))
                                    .child(icon(Key::Braces, Size::Xs))
                                    .child("Insert variable"),
                            )),
                    )
                    // GPUI text has no min-content width, so only the hint shrinks; it wraps in what is left.
                    .child(div().flex_1().min_w_0().typed(Type::Ui).child(with_code(
                        "Variables resolve from the worktree; ",
                        PROMPT_INPUT_TOKEN,
                        " asks you when the prompt runs.",
                        t.ink_dim,
                    ))),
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
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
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
                            .child({
                                let c = candidate.clone();
                                Btn::new("prompt-chord:save", "Save")
                                    .primary()
                                    .square()
                                    .disabled(c.is_none())
                                    .render(
                                        cx.listener(move |this, _, _, cx| {
                                            if let Some(c) = c.clone() {
                                                this.commit_chord(c, cx)
                                            }
                                        }),
                                        cx,
                                    )
                            })
                            .child(Btn::new("prompt-chord:cancel", "Cancel").render(
                                cx.listener(|this, _, _, cx| {
                                    this.recording = None;
                                    cx.notify();
                                }),
                                cx,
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
                    .gap(zpx(8.0))
                    .child(tracked(
                        "prompt-chord:current",
                        div().relative().child(chord_pill(current.as_deref(), cx)),
                    ))
                    .child(
                        Btn::new("prompt-chord:edit", "Edit")
                            .render(cx.listener(|this, _, _, cx| this.start_recording(cx)), cx),
                    )
                    .child(
                        Btn::new("prompt-chord:clear", "Clear")
                            .disabled(!set)
                            .render(cx.listener(|this, _, _, cx| this.set_chord(None, cx)), cx),
                    )
            }
        };
        let pin =
            match (builtin, prompt) {
                (Some(_), _) | (None, None) => div()
                    .typed(Type::Body)
                    .text_color(t.ink)
                    .child("Available in every project"),
                (None, Some(p)) => {
                    let (id, pinned) = (p.id.clone(), p.pinned);
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .child(
                            toggle("prompt-editor:pin", pinned, true, cx).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.update_custom(id.clone(), move |p| p.pinned = !pinned, cx)
                                },
                            )),
                        )
                        .child(div().min_w_0().typed(Type::Body).text_color(t.ink).child(
                            if pinned {
                                "Shown in the composer bar"
                            } else {
                                "Hidden from the composer bar"
                            },
                        ))
                }
            };
        div()
            .mt(zpx(16.0))
            .pt(zpx(16.0))
            .border_t_1()
            .border_color(t.edge.opacity(0.5))
            .flex()
            .gap(zpx(20.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(label("Keyboard shortcut", cx))
                    .child(shortcut)
                    .child(
                        div()
                            .typed(Type::Ui)
                            .line_height(Type::Ui.leading(PROSE))
                            .text_color(t.ink_dim)
                            .child("Works anywhere in the app; runs in the focused workstream."),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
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

/// A variable's token chip and what it fills in, as one menu row.
fn var_row(chip: Div, desc: &'static str, cx: &App) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(zpx(10.0))
        .child(chip)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .typed(Type::Ui)
                .text_color(tokens(cx).ink_dim)
                .child(desc),
        )
}
