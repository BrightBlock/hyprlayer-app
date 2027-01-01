//! `AgentEditor.tsx`: the header with Save, the tab strip, and the Setup, Prompt, Capabilities
//! and Permissions tabs. A managed agent renders every control inert, as its `fieldset` does.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Div, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Window, div, relative,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use hyprlayer_core::agents::{AgentFile, AgentRuleAction, AgentStatus};
use hyprlayer_core::settings::AgentLibrarySettings;
use hyprlayer_models::{Harness, PermissionMode};
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::model::{
    AGENT_TOOLS, EFFORTS, EditorTab, INHERIT_MODEL, MEMORY_SCOPES, PERMISSION_MODES, PROMPT_VARS,
    Working, available_harnesses, claude_file_model_value, claude_model_matches,
    custom_claude_model, effective_harness, effective_model_label, enable_all_tools, extra_skills,
    extra_tools, harness_caps, harness_label, has_unknown_memory_scope, insert_var,
    is_all_projects, is_complete, is_managed, is_system, is_unsaved, mcp_enabled, mcp_tools,
    new_rule, prompt_stats, protection_issue, read_only_tools, set_mcp, set_skill,
    set_skills_restricted, set_tool, short_description, skill_enabled, skill_summary,
    skill_tokens_k, skills_restricted, tool_enabled, tool_summary_for,
};
use super::parts::{FolderCombo, chip, editor_section, form_row, radio_row};
use super::{AgentLibrary, Field, FieldState, Menu, follow_combo};
use hyprlayer_ui::button::Btn;
use hyprlayer_ui::card::with_code;
use hyprlayer_ui::field::text_area;
use hyprlayer_ui::field::text_input;
use hyprlayer_ui::list_frame::editor_at_least;
use hyprlayer_ui::list_frame::strip_tab;
use hyprlayer_ui::note::callout;
use hyprlayer_ui::segmented::Segment;
use hyprlayer_ui::segmented::pill_row as segmented;
use hyprlayer_ui::switch::toggle;

/// `max-w-6xl`, the editor's centred column.
const COLUMN: f32 = 1152.0;

fn column() -> Div {
    div().mx_auto().w_full().max_w(zpx(COLUMN)).px(zpx(28.0))
}

impl AgentLibrary {
    fn apply(&mut self, field: &Field, value: String, cx: &mut Context<Self>) {
        match field {
            Field::Name => self.patch(cx, |w| w.agent.name = value),
            Field::Description => self.patch(cx, |w| w.agent.description = value),
            Field::Prompt => self.patch(cx, |w| w.agent.prompt = value),
            Field::Rule(id) => {
                let id = id.clone();
                self.patch(cx, move |w| {
                    if let Some(rule) = w.overlay.rules.iter_mut().find(|r| r.id == id) {
                        rule.pattern = value;
                    }
                })
            }
        }
    }

    /// `syncSkillRules` renumbers the rules, so their patterns' inputs rebuild from the draft.
    fn drop_rule_fields(&mut self) {
        self.fields.retain(|f, _| !matches!(f, Field::Rule(_)));
    }

    fn field_id(field: &Field) -> String {
        match field {
            Field::Name => "agent-field:name".into(),
            Field::Description => "agent-field:description".into(),
            Field::Prompt => "agent-field:prompt".into(),
            Field::Rule(id) => format!("agent-rule:{id}:pattern"),
        }
    }

    /// The field's input, made on first sight from the draft's value; typing writes it back.
    fn field(
        &mut self,
        field: Field,
        value: &str,
        placeholder: &str,
        ro: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (state, _) = self.fields.entry(field.clone()).or_insert_with(|| {
            let (value, placeholder, key) =
                (value.to_string(), placeholder.to_string(), field.clone());
            match field {
                Field::Description | Field::Prompt => {
                    let rows = if field == Field::Prompt {
                        (15, 40)
                    } else {
                        (3, 10)
                    };
                    let state = cx.new(|cx| {
                        TextareaState::new(window, cx)
                            .auto_grow(rows.0, rows.1)
                            .placeholder(placeholder)
                            .default_value(value)
                    });
                    let sub = cx.subscribe(&state, move |this, state, e: &InputEvent, cx| {
                        if matches!(e, InputEvent::Change) {
                            let value = state.read(cx).value().to_string();
                            this.apply(&key, value, cx);
                        }
                    });
                    (FieldState::Area(state), sub)
                }
                Field::Name | Field::Rule(_) => {
                    let state = cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(placeholder)
                            .default_value(value)
                    });
                    let sub = cx.subscribe(&state, move |this, state, e: &InputEvent, cx| {
                        if matches!(e, InputEvent::Change) {
                            let value = state.read(cx).value().to_string();
                            this.apply(&key, value, cx);
                        }
                    });
                    (FieldState::Line(state), sub)
                }
            }
        });
        // A disabled fieldset fades its `TextInput`s; its textareas keep their look.
        let el = match state {
            FieldState::Line(s) => div()
                .when(ro, |el| el.opacity(0.5))
                .child(text_input(s, cx).readonly(ro))
                .into_any_element(),
            FieldState::Area(s) if field == Field::Prompt => text_area(s, Type::Meta, cx)
                .readonly(ro)
                .line_height(relative(1.65))
                .px(zpx(4.0))
                .py(zpx(6.0))
                .rounded(zpx(8.0))
                .into_any_element(),
            FieldState::Area(s) => text_area(s, Type::Body, cx)
                .readonly(ro)
                .rounded(zpx(6.0))
                .into_any_element(),
        };
        tracked(Self::field_id(&field), div().relative().w_full().child(el)).into_any_element()
    }

    /// A switch that does nothing while the agent is read-only or the switch is off-limits.
    fn switch(
        &self,
        id: impl Into<SharedString>,
        on: bool,
        enabled: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        toggle(id, on, enabled, cx).when(enabled, |el| {
            el.on_click(cx.listener(move |this, _, _, cx| f(this, cx)))
        })
    }

    fn pick(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        on: bool,
        ro: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Working) + Clone + 'static,
    ) -> Segment {
        Segment {
            id: id.into(),
            label: label.into(),
            on,
            disabled: ro,
            on_click: Some(Box::new(
                cx.listener(move |this, _, _, cx| this.patch(cx, f.clone())),
            )),
        }
    }

    pub(super) fn render_editor(
        &mut self,
        now: Working,
        base: Working,
        library: &AgentLibrarySettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let agent = &now.agent;
        let managed = is_managed(agent);
        let broken = agent.parse_error.is_some();
        let ro = managed || broken;
        let system = is_system(agent);
        let is_new = is_unsaved(agent);
        let is_default = self.is_default(agent, library);
        let dirty = self.is_dirty(&now, &base, library);
        let draft_status = now.overlay.status == Some(AgentStatus::Draft);
        let blocked_status = self.helper_settings_supported(cx)
            && protection_issue(
                agent,
                &now.overlay,
                self.server_os(cx),
                self.protections_supported(cx),
            )
            .is_some();
        let catalog = self.catalog(cx);
        let where_ = if is_all_projects(agent) {
            "all projects".to_string()
        } else {
            self.project_name().unwrap_or_else(|| "this project".into())
        };
        let badges: Vec<_> = [
            (is_default, "Default", Tone::Accent),
            (broken, "Error", Tone::Bad),
            (system, "System", Tone::Dim),
            (managed, "Read-only", Tone::Dim),
            (draft_status, "Draft", Tone::Warn),
            (blocked_status, "Blocked", Tone::Warn),
        ]
        .into_iter()
        .filter(|(on, ..)| *on)
        .map(|(_, label, tone)| badge(label, tone, cx))
        .collect();
        let can_save = dirty && is_complete(agent) && !self.saving && !ro;
        let more = (!ro).then(|| {
            tracked(
                "agent-more",
                div()
                    .id("agent-more")
                    .relative()
                    .size(zpx(28.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(6.0))
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(cx.listener(|this, e: &gpui::ClickEvent, window, cx| {
                        let (at, rem) = (e.position(), window.rem_size());
                        this.menu = Some(Menu::Editor {
                            at: gpui::point(
                                at.x - zpx(150.0).to_pixels(rem),
                                at.y + zpx(14.0).to_pixels(rem),
                            ),
                        });
                        cx.notify();
                    }))
                    .child(icon(Key::More, IconSize::Md)),
            )
        });
        let cancel = (dirty || is_new).then(|| {
            Btn::new("agent-cancel", "Cancel")
                .render(cx.listener(|this, _, _, cx| this.back(cx)), cx)
        });
        let save = (!ro).then(|| {
            Btn::new("agent-save", "Save")
                .accent()
                .busy(self.saving)
                .disabled(!can_save)
                .render(cx.listener(|this, _, _, cx| this.save(cx)), cx)
        });
        let header = column()
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(12.0))
            .pb(zpx(20.0))
            .pt(zpx(24.0))
            .child(
                div()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .child(tracked(
                                "agent-editor-name",
                                div()
                                    .relative()
                                    .min_w_0()
                                    .truncate()
                                    .typed(Type::H3)
                                    .text_color(t.ink)
                                    .child(if agent.name.is_empty() {
                                        "Untitled agent".to_string()
                                    } else {
                                        agent.name.clone()
                                    }),
                            ))
                            .children(badges),
                    )
                    .child(
                        div()
                            .mt(zpx(2.0))
                            .flex()
                            .min_w_0()
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(div().truncate().child(if agent.parse_error.is_some() {
                                where_.to_string()
                            } else {
                                format!(
                                    "{} · {where_}",
                                    effective_model_label(agent, &now.overlay, &catalog)
                                )
                            }))
                            .when(dirty, |el| el.child(div().flex_none().child(" · Unsaved"))),
                    ),
            )
            .child(div().flex_1())
            .children(more)
            .children(cancel)
            .children(save);
        let tabs = EditorTab::ALL.map(|tab| {
            strip_tab(
                format!("agent-editor-tab:{}", tab.key()),
                tab.label(),
                tab == self.editor_tab,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.set_editor_tab(tab, cx)))
        });
        let strip = div().flex_none().border_b_1().border_color(t.edge).child(
            column()
                .h(zpx(36.0))
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .children(tabs),
        );
        let body = match self.editor_tab {
            EditorTab::Setup => self.setup_tab(&now, &base, library, ro, window, cx),
            EditorTab::Prompt => self.prompt_tab(&now, ro, window, cx),
            EditorTab::Capabilities => self.capabilities_tab(&now, &base, ro, cx),
            EditorTab::Permissions => self.permissions_tab(&now, ro, window, cx),
        };
        tracked(
            "agent-editor",
            div()
                .relative()
                .size_full()
                .min_w_0()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(header)
                .child(strip)
                .child(
                    div()
                        .id("agent-editor-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .pb(zpx(32.0))
                        .pt(zpx(20.0))
                        .child(
                            column()
                                .min_h_full()
                                .flex()
                                .flex_col()
                                .gap(zpx(20.0))
                                .children(body),
                        ),
                ),
        )
        .into_any_element()
    }

    fn setup_tab(
        &mut self,
        now: &Working,
        base: &Working,
        library: &AgentLibrarySettings,
        ro: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let agent = &now.agent;
        let system = is_system(agent);
        let notice = if let Some(err) = &agent.parse_error {
            let text = if agent.path.is_empty() {
                format!(
                    "{err} Fix the file on disk before editing it here; the file has been left untouched."
                )
            } else {
                format!(
                    "{err} Fix {} on disk before editing it here; the file has been left untouched.",
                    agent.path
                )
            };
            Some(callout(Tone::Bad, Key::Warning, text, cx).into_any_element())
        } else if agent.managed {
            Some(callout(
                Tone::Warn,
                Key::Permissions,
                "Hyprlayer manages this linked agent as part of the Claude and Codex bundle. It is read-only here so edits cannot change the shared bundle store. Duplicate it from the agent menu to create a personal copy.",
                cx,
            ).into_any_element())
        } else if system {
            Some(
                callout(
                    Tone::Warn,
                    Key::Permissions,
                    div()
                        .flex()
                        .flex_wrap()
                        .child("This agent ships with the ")
                        .child(
                            div()
                                .font_family(hyprlayer_ui::fonts::mono().family)
                                .child(agent.plugin.clone().unwrap_or_default()),
                        )
                        .child(" plugin. Edits are saved as a copy in your own library and take precedence over the shipped file. ")
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child("Reset to default"),
                        )
                        .child(" removes the copy at any time."),
                    cx,
                )
                .into_any_element(),
            )
        } else {
            None
        };

        let name = self.field(
            Field::Name,
            &agent.name,
            "e.g. Plan Reviewer",
            ro,
            window,
            cx,
        );
        let description = self.field(
            Field::Description,
            &agent.description,
            "When should this agent be used?",
            ro,
            window,
            cx,
        );
        let name_hint = (agent.name == base.agent.name)
            .then(|| agent.field_warnings.get("name"))
            .flatten()
            .map(|msg| field_warning("name", msg, cx));
        let desc_hint = if let Some(msg) = (agent.description == base.agent.description)
            .then(|| agent.field_warnings.get("description"))
            .flatten()
        {
            Some(field_warning("description", msg, cx))
        } else {
            Some("Required. Claude reads this to decide when to use the agent.".into_any_element())
        };
        let identity = editor_section(notice.is_none(), Some("Identity"), None, None, cx)
            .child(form_row("Name", name, name_hint, cx))
            .child(form_row("Description", description, desc_hint, cx))
            .into_any_element();

        let catalog = self.catalog(cx);
        let active_harness = effective_harness(&now.overlay);
        let caps = harness_caps(active_harness);
        let models: Vec<AnyElement> = match active_harness {
            Harness::Claude => {
                let inherit = agent
                    .model
                    .as_deref()
                    .is_none_or(|m| m.is_empty() || m == INHERIT_MODEL);
                let inherit_row = radio_row(
                    "agent-model:inherit",
                    inherit,
                    ro,
                    div().text_color(t.ink).child("Inherit from session"),
                    None,
                    None,
                    cx,
                )
                .when(!ro, |el| {
                    el.on_click(
                        cx.listener(|this, _, _, cx| this.patch(cx, |w| w.agent.model = None)),
                    )
                })
                .into_any_element();
                let model_rows = catalog.iter().map(|m| {
                    let key = m.key.clone();
                    let file_value = claude_file_model_value(m);
                    let disabled = ro || m.disabled;
                    let hint = if m.disabled {
                        Some(
                            m.description
                                .clone()
                                .unwrap_or_else(|| "unavailable".into()),
                        )
                    } else {
                        m.hint.clone()
                    };
                    radio_row(
                        format!("agent-model:{key}"),
                        claude_model_matches(agent.model.as_deref(), m),
                        disabled,
                        div().text_color(t.ink).child(m.label.clone()),
                        hint,
                        None,
                        cx,
                    )
                    .when(!disabled, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            let value = file_value.clone();
                            this.patch(cx, move |w| w.agent.model = Some(value))
                        }))
                    })
                    .into_any_element()
                });
                let custom = custom_claude_model(agent.model.as_deref(), &catalog).map(|id| {
                    let value = id.clone();
                    radio_row(
                        format!("agent-model:custom:{id}"),
                        true,
                        ro,
                        div().truncate().text_color(t.ink).child(id),
                        Some("From file".into()),
                        None,
                        cx,
                    )
                    .when(!ro, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            let value = value.clone();
                            this.patch(cx, move |w| w.agent.model = Some(value))
                        }))
                    })
                    .into_any_element()
                });
                std::iter::once(inherit_row)
                    .chain(model_rows)
                    .chain(custom)
                    .collect()
            }
            other => {
                let selected = now.overlay.harness_model(other).map(str::to_string);
                let mut choices = self.harness_model_choices(other, cx);
                if let Some(current) = &selected
                    && !choices.iter().any(|c| c == current)
                {
                    choices.push(current.clone());
                }
                let inherit_row = radio_row(
                    "agent-model:inherit",
                    selected.is_none(),
                    ro,
                    div().text_color(t.ink).child("Inherit from session"),
                    None,
                    None,
                    cx,
                )
                .when(!ro, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.patch(cx, move |w| w.overlay.set_harness_model(other, None))
                    }))
                })
                .into_any_element();
                let rows = choices.into_iter().map(|id| {
                    let checked = selected.as_deref() == Some(id.as_str());
                    let value = id.clone();
                    radio_row(
                        format!("agent-model:{id}"),
                        checked,
                        ro,
                        div().text_color(t.ink).child(id),
                        None,
                        None,
                        cx,
                    )
                    .when(!ro, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            let value = value.clone();
                            this.patch(cx, move |w| w.overlay.set_harness_model(other, Some(value)))
                        }))
                    })
                    .into_any_element()
                });
                std::iter::once(inherit_row).chain(rows).collect()
            }
        };
        let efforts: Vec<Segment> = std::iter::once(self.pick(
            "agent-effort:none",
            "Not set",
            agent.effort.is_none(),
            ro,
            cx,
            |w| w.agent.effort = None,
        ))
        .chain(EFFORTS.map(|(key, label)| {
            self.pick(
                format!("agent-effort:{key}"),
                label,
                agent.effort.as_deref() == Some(key),
                ro,
                cx,
                move |w| w.agent.effort = Some(key.into()),
            )
        }))
        .collect();
        let mut harness_list = available_harnesses(self.antigravity_supported(cx));
        if let Some(saved) = now.overlay.harness
            && !harness_list.contains(&saved)
        {
            harness_list.push(saved);
        }
        let harnesses: Vec<Segment> = std::iter::once(self.pick(
            "agent-harness:none",
            "Not set",
            now.overlay.harness.is_none(),
            ro,
            cx,
            |w| w.overlay.harness = None,
        ))
        .chain(harness_list.into_iter().map(|h| {
            self.pick(
                format!("agent-harness:{}", h.as_str()),
                harness_label(h),
                now.overlay.harness == Some(h),
                ro,
                cx,
                move |w| w.overlay.harness = Some(h),
            )
        }))
        .collect();
        let memory = agent.memory.clone();
        let memory_disabled = ro || caps.memory.is_some();
        let off = self.pick(
            "agent-memory:off",
            "Off",
            memory.is_none(),
            memory_disabled,
            cx,
            |w| w.agent.memory = None,
        );
        let picked = MEMORY_SCOPES.iter().map(|s| {
            let key = s.key;
            self.pick(
                format!("agent-memory:{key}"),
                s.label,
                memory.as_deref() == Some(key),
                memory_disabled,
                cx,
                move |w| w.agent.memory = Some(key.into()),
            )
        });
        let scopes: Vec<Segment> = std::iter::once(off).chain(picked).collect();
        let memory_hint = if let Some(reason) = caps.memory {
            reason.into_any_element()
        } else if let Some(msg) = memory
            .is_none()
            .then(|| agent.field_warnings.get("memory"))
            .flatten()
        {
            field_warning("memory", msg, cx)
        } else if has_unknown_memory_scope(memory.as_deref()) {
            div()
                .text_color(t.warn_ink)
                .child(format!(
                    "This file sets memory: {}, a scope this editor doesn't know. It is left untouched unless you pick one above.",
                    memory.clone().unwrap_or_default()
                ))
                .into_any_element()
        } else {
            MEMORY_SCOPES
                .iter()
                .find(|s| Some(s.key) == memory.as_deref())
                .map_or("Starts fresh every invocation", |s| s.hint)
                .into_any_element()
        };
        let model_hint = if let Some(msg) = (active_harness == Harness::Claude
            && agent.model.is_none())
        .then(|| agent.field_warnings.get("model"))
        .flatten()
        {
            Some(field_warning("model", msg, cx))
        } else {
            Some("Fixed when a session spawns.".into_any_element())
        };
        let effort_hint = agent
            .effort
            .is_none()
            .then(|| agent.field_warnings.get("effort"))
            .flatten()
            .map(|msg| field_warning("effort", msg, cx));
        let runtime = editor_section(false, Some("Runtime"), None, None, cx)
            .child(form_row(
                "Harness",
                div()
                    .flex()
                    .child(segmented(harnesses, false, Ground::Panel, cx)),
                None,
                cx,
            ))
            .child(form_row(
                "Model",
                div()
                    .grid()
                    .grid_cols(2)
                    .gap_x(zpx(16.0))
                    .gap_y(zpx(2.0))
                    .children(models),
                model_hint,
                cx,
            ))
            .child(form_row(
                "Reasoning effort",
                div()
                    .flex()
                    .child(segmented(efforts, false, Ground::Panel, cx)),
                effort_hint,
                cx,
            ))
            .child(form_row(
                "Persistent memory",
                div()
                    .flex()
                    .child(segmented(scopes, false, Ground::Panel, cx)),
                Some(memory_hint),
                cx,
            ))
            .into_any_element();

        let project = self.project_name();
        let all_projects = is_all_projects(agent);
        let scope_hint = match &project {
            Some(name) => div()
                .flex()
                .flex_wrap()
                .child("Off moves the file into ")
                .child(
                    div()
                        .font_family(hyprlayer_ui::fonts::mono().family)
                        .child(name.clone()),
                )
                .child(", scoping it to that repo.")
                .into_any_element(),
            None => "Open a project to scope an agent to one repo.".into_any_element(),
        };
        let all_switch = self.switch(
            "agent-all-projects",
            all_projects,
            !ro && project.is_some(),
            cx,
            move |this, cx| {
                this.patch(cx, move |w| {
                    w.agent.source = if all_projects { "project" } else { "user" }.into()
                })
            },
        );
        let default_switch =
            self.switch("agent-default", self.is_default(agent, library), !ro, cx, {
                let on = self.is_default(agent, library);
                move |this, cx| {
                    this.default_intent = Some(!on);
                    cx.notify();
                }
            });
        let folder_value = if system {
            now.overlay.folder.clone().unwrap_or_default()
        } else {
            agent
                .category
                .clone()
                .or_else(|| now.overlay.folder.clone())
                .unwrap_or_default()
        };
        let all = self.agents(cx).to_vec();
        let folders = self.listing(&all, cx).folders;
        let combo = self
            .folder_combo
            .get_or_insert_with(|| {
                let combo = cx.new(|cx| {
                    FolderCombo::new(
                        "agent-field:folder",
                        &folder_value,
                        folders.clone(),
                        zpx(220.0),
                        hyprlayer_ui::popover::Layer::Page,
                        window,
                        cx,
                    )
                });
                let sub = follow_combo(&combo, cx);
                (combo, sub)
            })
            .0
            .clone();
        combo.update(cx, |c, _| {
            c.set_folders(folders);
            c.set_disabled(ro);
        });
        let placement = editor_section(false, Some("Where it appears"), None, None, cx)
            .child(form_row("All projects", all_switch, Some(scope_hint), cx))
            .child(form_row(
                "Default agent",
                default_switch,
                Some(
                    "The composer opens on this agent unless a stage picks another."
                        .into_any_element(),
                ),
                cx,
            ))
            .child(form_row(
                "Folder",
                div().w(zpx(220.0)).child(combo),
                Some(
                    if system {
                        "Groups this agent in the list only. The shipped file is untouched."
                    } else {
                        "Groups this agent in the list, and travels with the file wherever it goes."
                    }
                    .into_any_element(),
                ),
                cx,
            ))
            .into_any_element();
        notice
            .into_iter()
            .chain([identity, runtime, placement])
            .collect()
    }

    fn prompt_tab(
        &mut self,
        now: &Working,
        ro: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let prompt = self.field(Field::Prompt, &now.agent.prompt, "", ro, window, cx);
        let vars: Vec<AnyElement> = PROMPT_VARS
            .iter()
            .map(|(token, _)| {
                let token = *token;
                tracked_with(
                    || format!("agent-var:{token}"),
                    chip(token, t.panel_2, t.ink_dim, cx)
                        .id(SharedString::from(format!("agent-var:{token}")))
                        .relative()
                        .when(!ro, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.border_color(t.ink_dim).text_color(t.ink))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.patch(cx, |w| {
                                        w.agent.prompt = insert_var(&w.agent.prompt, token)
                                    });
                                    this.fields.remove(&Field::Prompt);
                                }))
                        }),
                )
                .into_any_element()
            })
            .collect();
        let context_files = self
            .reads
            .context
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_default();
        let context = if context_files.is_empty() {
            div()
                .flex()
                .flex_wrap()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("No CLAUDE.md, ")
                .child(
                    div()
                        .font_family(hyprlayer_ui::fonts::mono().family)
                        .child(".claude/rules"),
                )
                .child(" or ADRs found in this project.")
                .into_any_element()
        } else {
            let rows: Vec<AnyElement> = context_files
                .iter()
                .map(|c| {
                    let on = now.overlay.context.contains(&c.path);
                    let path = c.path.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .rounded(zpx(8.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .px(zpx(12.0))
                        .py(zpx(8.0))
                        .child(
                            div()
                                .text_color(t.ink_dim)
                                .child(icon(Key::File, IconSize::Sm)),
                        )
                        .child(
                            div()
                                .typed(Type::Meta)
                                .text_color(t.ink)
                                .child(c.path.clone()),
                        )
                        .child(
                            div()
                                .typed(Type::UiSm)
                                .text_color(t.ink_dim)
                                .child(c.note.clone()),
                        )
                        .child(div().flex_1())
                        .child(self.switch(
                            format!("agent-context:{}", c.path),
                            on,
                            !ro,
                            cx,
                            move |this, cx| {
                                let path = path.clone();
                                this.patch(cx, move |w| {
                                    if on {
                                        w.overlay.context.retain(|p| *p != path);
                                    } else {
                                        w.overlay.context.push(path);
                                    }
                                })
                            },
                        ))
                        .into_any_element()
                })
                .collect();
            div()
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .children(rows)
                .into_any_element()
        };
        vec![
            editor_section(
                true,
                Some("System prompt"),
                Some(
                    "Prepended to every session this agent starts, after the harness's own system prompt."
                        .into_any_element(),
                ),
                Some(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(prompt_stats(&now.agent.prompt))
                        .into_any_element(),
                ),
                cx,
            )
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(prompt)
            .child(
                div()
                    .mt(zpx(12.0))
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(div().typed(Type::UiSm).text_color(t.ink_dim).child("Insert variable"))
                    .children(vars),
            )
            .into_any_element(),
            editor_section(
                false,
                Some("Appended context"),
                Some("Docs and rules stitched onto the prompt at launch, in this order.".into_any_element()),
                None,
                cx,
            )
            .child(context)
            .into_any_element(),
        ]
    }

    fn capabilities_tab(
        &mut self,
        now: &Working,
        base: &Working,
        ro: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let agent = now.agent.clone();
        let active_harness = effective_harness(&now.overlay);
        let caps = harness_caps(active_harness);
        let tools_disabled = ro || caps.tools.is_some();
        let mcp_disabled = ro || caps.mcp.is_some();
        let skills_disabled = ro || caps.skills_preload.is_some();
        let skills_restrict_disabled = ro || caps.skills_restrict.is_some();
        let delegates_disabled = ro || caps.delegates.is_some();
        let rule_line = t.edge.opacity(0.45);
        let tools: Vec<AnyElement> = AGENT_TOOLS
            .iter()
            .map(|(key, desc)| {
                let on = tool_enabled(&agent, key);
                let key = *key;
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(12.0))
                    .border_b_1()
                    .border_color(rule_line)
                    .py(zpx(10.0))
                    .child(
                        div()
                            .flex_none()
                            .text_color(if on {
                                t.accent
                            } else {
                                t.ink_dim.opacity(0.55)
                            })
                            .child(icon(Key::Tool, IconSize::Sm)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().typed(Type::Meta).text_color(t.ink).child(key))
                            .child(
                                div()
                                    .truncate()
                                    .typed(Type::UiSm)
                                    .text_color(t.ink_dim)
                                    .child(*desc),
                            ),
                    )
                    .child(self.switch(
                        format!("agent-tool:{key}"),
                        on,
                        !tools_disabled,
                        cx,
                        move |this, cx| {
                            this.patch(cx, move |w| {
                                let (tools, explicit) = set_tool(&w.agent, key, !on);
                                w.agent.tools = tools;
                                w.agent.tools_explicit = explicit;
                            })
                        },
                    ))
                    .into_any_element()
            })
            .collect();
        let extras = extra_tools(&agent.tools);
        let tool_actions = div()
            .flex()
            .gap(zpx(6.0))
            .child(
                Btn::new("agent-tools:all", "Enable all")
                    .small()
                    .disabled(tools_disabled)
                    .render(
                        cx.listener(|this, _, _, cx| {
                            this.patch(cx, |w| {
                                let (tools, explicit) = enable_all_tools();
                                w.agent.tools = tools;
                                w.agent.tools_explicit = explicit;
                            })
                        }),
                        cx,
                    ),
            )
            .child(
                Btn::new("agent-tools:read-only", "Read-only preset")
                    .small()
                    .disabled(tools_disabled)
                    .render(
                        cx.listener(|this, _, _, cx| {
                            this.patch(cx, |w| {
                                let (tools, explicit) = read_only_tools(&w.agent);
                                w.agent.tools = tools;
                                w.agent.tools_explicit = explicit;
                            })
                        }),
                        cx,
                    ),
            )
            .into_any_element();
        let also = |names: Vec<String>, cx: &mut Context<Self>| {
            (!names.is_empty()).then(|| {
                div()
                    .mt(zpx(12.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(
                        div()
                            .typed(Type::UiSm)
                            .text_color(t.ink_dim)
                            .child("Also in the file"),
                    )
                    .children(names.into_iter().map(|n| chip(n, t.panel_2, t.ink_dim, cx)))
            })
        };
        let tools_desc = caps
            .tools
            .map_or_else(|| tool_summary_for(&agent, active_harness), str::to_string);
        let tools_warning = (agent.tools == base.agent.tools
            && agent.tools_explicit == base.agent.tools_explicit)
            .then(|| agent.field_warnings.get("tools"))
            .flatten()
            .map(|msg| div().mt(zpx(8.0)).child(field_warning("tools", msg, cx)));
        let tools_section = editor_section(
            true,
            Some("Built-in tools"),
            Some(tools_desc.into_any_element()),
            Some(tool_actions),
            cx,
        )
        .child(div().grid().grid_cols(2).gap_x(zpx(20.0)).children(tools))
        .children(also(extras, cx))
        .children(tools_warning)
        .into_any_element();

        let servers = self.reads.mcp.read(cx).last().cloned().unwrap_or_default();
        let mcp = if servers.is_empty() {
            div()
                .flex()
                .flex_wrap()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("No MCP servers in ")
                .child(
                    div()
                        .font_family(hyprlayer_ui::fonts::mono().family)
                        .child("~/.claude.json"),
                )
                .child(" or this project's ")
                .child(
                    div()
                        .font_family(hyprlayer_ui::fonts::mono().family)
                        .child(".mcp.json"),
                )
                .child(".")
                .into_any_element()
        } else {
            let cards: Vec<AnyElement> = servers
                .iter()
                .map(|s| {
                    let on = mcp_enabled(&agent, &s.name);
                    let chips = mcp_tools(&agent, &s.name);
                    let name = s.name.clone();
                    div()
                        .rounded(zpx(8.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .p(zpx(12.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(zpx(10.0))
                                .child(div().size(zpx(7.0)).rounded_full().bg(if on {
                                    t.ok
                                } else {
                                    t.ink_dim.opacity(0.55)
                                }))
                                .child(
                                    div()
                                        .typed(Type::Meta)
                                        .text_color(t.ink)
                                        .child(s.name.clone()),
                                )
                                .child(
                                    div()
                                        .typed(Type::UiSm)
                                        .text_color(t.ink_dim)
                                        .child(format!("{} · {}", s.transport, s.scope)),
                                )
                                .child(div().flex_1())
                                .child(self.switch(
                                    format!("agent-mcp:{}", s.name),
                                    on,
                                    !mcp_disabled,
                                    cx,
                                    move |this, cx| {
                                        let name = name.clone();
                                        this.patch(cx, move |w| {
                                            let (tools, explicit) = set_mcp(&w.agent, &name, !on);
                                            w.agent.tools = tools;
                                            w.agent.tools_explicit = explicit;
                                        })
                                    },
                                )),
                        )
                        .when(!chips.is_empty(), |el| {
                            el.child(
                                div()
                                    .mt(zpx(10.0))
                                    .flex()
                                    .flex_wrap()
                                    .gap(zpx(6.0))
                                    .children(
                                        chips
                                            .into_iter()
                                            .map(|c| chip(c, t.panel, t.ink, cx).px(zpx(6.0))),
                                    ),
                            )
                        })
                        .into_any_element()
                })
                .collect();
            div()
                .flex()
                .flex_col()
                .gap(zpx(10.0))
                .children(cards)
                .into_any_element()
        };
        let mcp_section = editor_section(
            false,
            Some("MCP servers"),
            caps.mcp.map(|r| r.into_any_element()),
            None,
            cx,
        )
        .child(mcp)
        .into_any_element();

        let skills = self
            .scope
            .agent_skills
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_default();
        let restricted = skills_restricted(&now.overlay);
        let skill_list = if skills.is_empty() {
            div()
                .flex()
                .flex_wrap()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("No skills found in ")
                .child(
                    div()
                        .font_family(hyprlayer_ui::fonts::mono().family)
                        .child(".claude/skills"),
                )
                .child(" or ")
                .child(
                    div()
                        .font_family(hyprlayer_ui::fonts::mono().family)
                        .child("~/.claude/skills"),
                )
                .child(".")
                .into_any_element()
        } else {
            let last = skills.len() - 1;
            let rows: Vec<AnyElement> = skills
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let on = skill_enabled(&agent, &s.name);
                    let name = s.name.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(12.0))
                        .py(zpx(10.0))
                        .when(i != last, |el| el.border_b_1().border_color(rule_line))
                        .child(div().size(zpx(6.0)).flex_none().rounded_full().bg(if on {
                            t.accent
                        } else {
                            t.ink_dim.opacity(0.55)
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(zpx(6.0))
                                        .child(
                                            div()
                                                .truncate()
                                                .typed(Type::Ui)
                                                .text_color(t.ink)
                                                .child(s.name.clone()),
                                        )
                                        .when(s.user_only, |el| {
                                            el.child(badge("user-only", Tone::Dim, cx))
                                        }),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .typed(Type::UiSm)
                                        .text_color(t.ink_dim)
                                        .child(short_description(&s.description)),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_right()
                                .typed(Type::UiSm)
                                .text_color(t.ink_dim)
                                .child(div().child(s.source.clone()))
                                .child(
                                    div()
                                        .font_family(hyprlayer_ui::fonts::mono().family)
                                        .child(format!("~{}k tokens", skill_tokens_k(s.chars))),
                                ),
                        )
                        .child(self.switch(
                            format!("agent-skill:{}", s.name),
                            on,
                            !skills_disabled,
                            cx,
                            move |this, cx| {
                                let name = name.clone();
                                this.patch(cx, move |w| {
                                    let (skills, tools, explicit) = set_skill(&w.agent, &name, !on);
                                    w.agent.skills = skills;
                                    w.agent.tools = tools;
                                    w.agent.tools_explicit = explicit;
                                })
                            },
                        ))
                        .into_any_element()
                })
                .collect();
            div().flex().flex_col().children(rows).into_any_element()
        };
        let extra_skill_names = extra_skills(&agent.skills, &skills);
        let skills_desc = match caps.skills_preload {
            Some(reason) => reason.to_string(),
            None => format!(
                "Preloaded into this agent when it runs · {}",
                skill_summary(&agent, &skills)
            ),
        };
        let skills_warning = (agent.skills == base.agent.skills)
            .then(|| agent.field_warnings.get("skills"))
            .flatten()
            .map(|msg| div().mt(zpx(8.0)).child(field_warning("skills", msg, cx)));
        let skills_section = editor_section(
            false,
            Some("Skills"),
            Some(skills_desc.into_any_element()),
            None,
            cx,
        )
        .child(skill_list)
        .children(also(extra_skill_names, cx))
        .children(skills_warning)
        .child(
            div()
                .mt(zpx(12.0))
                .border_t_1()
                .border_color(t.edge.opacity(0.6))
                .pt(zpx(12.0))
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("Only allow these skills")
                .child(self.switch(
                    "agent-skills:only",
                    restricted,
                    !skills_restrict_disabled,
                    cx,
                    move |this, cx| {
                        this.drop_rule_fields();
                        this.patch(cx, move |w| {
                            set_skills_restricted(&mut w.overlay, !restricted);
                        })
                    },
                ))
                .children(
                    caps.skills_restrict
                        .map(|reason| div().typed(Type::Meta).text_color(t.ink_dim).child(reason)),
                ),
        )
        .into_any_element();

        let peers: Vec<AgentFile> = self
            .agents(cx)
            .iter()
            .filter(|a| a.path != agent.path)
            .cloned()
            .collect();
        let delegates = if peers.is_empty() {
            div()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("No other agents to delegate to yet.")
                .into_any_element()
        } else {
            let last = peers.len() - 1;
            let rows: Vec<AnyElement> = peers
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let on = now.overlay.delegates.contains(&p.path);
                    let path = p.path.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(12.0))
                        .py(zpx(10.0))
                        .when(i != last, |el| el.border_b_1().border_color(rule_line))
                        .child(div().size(zpx(6.0)).flex_none().rounded_full().bg(if on {
                            t.accent
                        } else {
                            t.ink_dim.opacity(0.55)
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .typed(Type::Ui)
                                        .text_color(t.ink)
                                        .child(p.name.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .typed(Type::UiSm)
                                        .text_color(t.ink_dim)
                                        .child(short_description(&p.description)),
                                ),
                        )
                        .child(self.switch(
                            format!("agent-delegate:{}", p.path),
                            on,
                            !delegates_disabled,
                            cx,
                            move |this, cx| {
                                let path = path.clone();
                                this.patch(cx, move |w| {
                                    if on {
                                        w.overlay.delegates.retain(|d| *d != path);
                                    } else {
                                        w.overlay.delegates.push(path);
                                    }
                                })
                            },
                        ))
                        .into_any_element()
                })
                .collect();
            div().flex().flex_col().children(rows).into_any_element()
        };
        let delegates_desc = match caps.delegates {
            Some(reason) => reason.into_any_element(),
            None => div()
                .flex()
                .child("Agents this one may spawn with the ")
                .child(
                    div()
                        .font_family(hyprlayer_ui::fonts::mono().family)
                        .child("Task"),
                )
                .child(" tool.")
                .into_any_element(),
        };
        let delegates_section = editor_section(
            false,
            Some("Can delegate to"),
            Some(delegates_desc),
            None,
            cx,
        )
        .child(delegates)
        .into_any_element();

        vec![
            div()
                .flex()
                .flex_col()
                .gap(zpx(24.0))
                .children([
                    tools_section,
                    mcp_section,
                    skills_section,
                    delegates_section,
                ])
                .into_any_element(),
        ]
    }

    fn permissions_tab(
        &mut self,
        now: &Working,
        ro: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let agent = &now.agent;
        let overlay = &now.overlay;
        let active_harness = effective_harness(overlay);
        let caps = harness_caps(active_harness);
        let blocked_notice = self
            .helper_settings_supported(cx)
            .then(|| {
                protection_issue(
                    agent,
                    overlay,
                    self.server_os(cx),
                    self.protections_supported(cx),
                )
            })
            .flatten()
            .map(|detail| {
                tracked(
                    "agent-helper-blocked",
                    callout(Tone::Warn, Key::Warning, detail, cx),
                )
                .into_any_element()
            });
        let not_set_row = radio_row(
            "agent-permission:none",
            agent.permission_mode.is_none(),
            ro,
            div().text_color(t.ink).child("Not set"),
            None,
            Some("Follows the session's permission mode."),
            cx,
        )
        .when(!ro, |el| {
            el.on_click(
                cx.listener(|this, _, _, cx| this.patch(cx, |w| w.agent.permission_mode = None)),
            )
        })
        .into_any_element();
        let mode_rows = PERMISSION_MODES.iter().map(|(mode, label, description)| {
            let mode = *mode;
            let reason = match mode {
                PermissionMode::Auto => caps.auto_mode,
                PermissionMode::BypassPermissions if agent.source != "user" => {
                    Some("Global agents only")
                }
                _ => None,
            };
            let disabled = ro || reason.is_some();
            radio_row(
                format!("agent-permission:{}", mode.as_str()),
                agent.permission_mode == Some(mode),
                disabled,
                div()
                    .text_color(if mode == PermissionMode::BypassPermissions {
                        t.bad
                    } else {
                        t.ink
                    })
                    .child(*label),
                reason.map(str::to_string),
                Some(description),
                cx,
            )
            .when(!disabled, |el| {
                el.on_click(cx.listener(move |this, _, _, cx| {
                    this.patch(cx, move |w| w.agent.permission_mode = Some(mode))
                }))
            })
            .into_any_element()
        });
        let modes: Vec<AnyElement> = std::iter::once(not_set_row).chain(mode_rows).collect();
        let bypass = (agent.permission_mode == Some(PermissionMode::BypassPermissions)
            && agent.source == "user")
            .then(|| {
                div().mt(zpx(12.0)).child(callout(
                    Tone::Bad,
                    Key::Warning,
                    "This agent will run every command without asking. Hyprlayer will only launch it inside a worktree, never on your main checkout.",
                    cx,
                ))
            });
        let perm_warning = agent
            .permission_mode
            .is_none()
            .then(|| agent.field_warnings.get("permissionMode"))
            .flatten()
            .map(|msg| {
                div()
                    .mt(zpx(8.0))
                    .child(field_warning("permissionMode", msg, cx))
            });
        let mode_section = editor_section(
            blocked_notice.is_none(),
            Some("Permission mode"),
            Some("Rules below take precedence.".into_any_element()),
            None,
            cx,
        )
        .child(
            div()
                .grid()
                .gap_y(zpx(2.0))
                .map(|el| {
                    if editor_at_least(560.0, cx) {
                        el.grid_cols(2).gap_x(zpx(10.0))
                    } else {
                        el.grid_cols(1)
                    }
                })
                .children(modes),
        )
        .children(perm_warning)
        .children(bypass)
        .into_any_element();

        let rules = overlay.rules.clone();
        let rows: Vec<AnyElement> = rules
            .iter()
            .map(|r| {
                let actions = AgentRuleAction::ALL.map(|action| {
                    let tone = match action {
                        AgentRuleAction::Allow => t.ok,
                        AgentRuleAction::Ask => t.warn,
                        AgentRuleAction::Deny => t.bad,
                    };
                    let on = r.action == action;
                    let id = r.id.clone();
                    let key = format!("agent-rule:{}:{}", r.id, action.as_str());
                    tracked(
                        key.clone(),
                        div()
                            .id(SharedString::from(key))
                            .relative()
                            .rounded(zpx(4.0))
                            .px(zpx(6.0))
                            .py(zpx(2.0))
                            .typed(Type::Label)
                            .map(|el| {
                                if on {
                                    el.bg(tone.opacity(0.18)).text_color(tone)
                                } else {
                                    el.text_color(t.ink_dim.opacity(0.75))
                                }
                            })
                            .when(!ro, |el| {
                                el.cursor_pointer()
                                    .tab_index(0)
                                    .focus_visible(move |s| s.bg(t.accent_soft))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = id.clone();
                                        this.patch(cx, move |w| {
                                            if let Some(r) =
                                                w.overlay.rules.iter_mut().find(|r| r.id == id)
                                            {
                                                r.action = action;
                                            }
                                        })
                                    }))
                            })
                            .child(action.as_str()),
                    )
                });
                let pattern = self.field(Field::Rule(r.id.clone()), &r.pattern, "", ro, window, cx);
                let id = r.id.clone();
                let remove = format!("agent-rule:{}:remove", r.id);
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(10.0))
                    .rounded(zpx(8.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel_2)
                    .px(zpx(8.0))
                    .py(zpx(6.0))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .gap(zpx(2.0))
                            .rounded(zpx(6.0))
                            .bg(t.panel)
                            .p(zpx(2.0))
                            .children(actions),
                    )
                    .child(div().flex_1().min_w_0().child(pattern))
                    .child(tracked(
                        remove.clone(),
                        div()
                            .id(SharedString::from(remove))
                            .relative()
                            .size(zpx(24.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(zpx(6.0))
                            .text_color(t.ink_dim)
                            .when(!ro, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.bad_ink))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = id.clone();
                                        this.fields.remove(&Field::Rule(id.clone()));
                                        this.patch(cx, move |w| {
                                            w.overlay.rules.retain(|r| r.id != id)
                                        })
                                    }))
                            })
                            .child(icon(Key::Close, IconSize::Xs)),
                    ))
                    .into_any_element()
            })
            .collect();
        let add = Btn::new("agent-rule-add", "Add rule")
            .disabled(ro)
            .render(
                cx.listener(|this, _, _, cx| {
                    this.patch(cx, |w| {
                        let rule = new_rule(&w.overlay.rules);
                        w.overlay.rules.push(rule)
                    })
                }),
                cx,
            )
            .into_any_element();
        let rules_hint = if active_harness == Harness::Codex {
            "Command prefixes only on Codex.".into_any_element()
        } else {
            with_code(
                "Evaluated deny, then ask, then allow. Patterns use the harness's ",
                "Tool(arg:*)",
                " syntax.",
                t.ink_dim,
            )
            .into_any_element()
        };
        let rules_section = editor_section(false, Some("Rules"), Some(rules_hint), Some(add), cx)
            .child(if rows.is_empty() {
                div()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("No rules yet. Every tool call follows the mode above.")
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .children(rows)
                    .into_any_element()
            })
            .into_any_element();

        let network = overlay.network.unwrap_or(true);
        let outside = overlay.outside_worktree.unwrap_or(true);
        let win_hint = self
            .server_os(cx)
            .eq_ignore_ascii_case("windows")
            .then_some("Not on Windows");
        let reach_section = editor_section(false, Some("Reach"), None, None, cx)
            .child(form_row(
                "Network access",
                self.switch(
                    "agent-network",
                    network,
                    !ro && caps.network.is_none(),
                    cx,
                    move |this, cx| {
                        this.patch(cx, move |w| {
                            w.overlay.network = if network { Some(false) } else { None };
                        })
                    },
                ),
                caps.network.or(win_hint).map(IntoElement::into_any_element),
                cx,
            ))
            .child(form_row(
                "Outside the worktree",
                self.switch(
                    "agent-outside",
                    outside,
                    !ro && caps.outside_worktree.is_none(),
                    cx,
                    move |this, cx| {
                        this.patch(cx, move |w| {
                            w.overlay.outside_worktree = if outside { Some(false) } else { None };
                        })
                    },
                ),
                caps.outside_worktree
                    .or(win_hint)
                    .map(IntoElement::into_any_element),
                cx,
            ))
            .into_any_element();

        blocked_notice
            .into_iter()
            .chain([mode_section, rules_section, reach_section])
            .collect()
    }
}

fn field_warning(key: &str, message: &str, cx: &gpui::App) -> AnyElement {
    let t = tokens(cx);
    tracked(
        format!("agent-warning:{key}"),
        div()
            .relative()
            .typed(Type::UiSm)
            .text_color(t.warn_ink)
            .child(message.to_string()),
    )
    .into_any_element()
}
