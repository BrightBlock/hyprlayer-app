use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, App, Context, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Point, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window, div,
};
use gpui_component::popover::Popover;
use hyprlayer_client::session::transcript::{Attachment, AttachmentKind};
use hyprlayer_core::agents::claude_agent_name;
use hyprlayer_core::settings::CustomPrompt;
use hyprlayer_core::skills::SlashCommand;
use hyprlayer_models::{Harness, Stage, WorktreeMode};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::popover::{self, popover};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::super::complete::{self, Command, Suggestion, SuggestionKind, Trigger, TriggerKind};
use super::super::tools::base_name;
use super::{Composer, ComposerEvent};
use crate::features::agents::model::short_description;
use crate::format::{mode_purpose, stage_label};
use crate::status_controls::default_harness;

const FILE_LIMIT: u32 = 20;

/// `MODE_STAGES`: what an unstarted tab can launch as.
pub(super) const MODES: [Stage; 5] = [
    Stage::General,
    Stage::Research,
    Stage::Plan,
    Stage::Implement,
    Stage::Validate,
];

pub(crate) fn mode_icon(stage: Stage) -> Key {
    match stage {
        Stage::Research => Key::Search,
        Stage::Plan => Key::Tasks,
        Stage::Implement => Key::Code,
        Stage::Validate => Key::Validate,
        _ => Key::Chat,
    }
}

/// `MODE_STYLES[stage].badge`: (background, ink).
pub(crate) fn mode_tone(stage: Stage, t: &Tokens) -> (Hsla, Hsla) {
    let tone = match stage {
        Stage::Research => Some(t.stages.research),
        Stage::Plan => Some(t.stages.plan),
        Stage::Implement => Some(t.stages.implement),
        Stage::Validate => Some(t.stages.validate),
        _ => None,
    };
    tone.map_or((t.edge.opacity(0.6), t.ink_dim), |c| (c.opacity(0.1), c))
}

/// A mode option: its name over its step in the spec flow. A started chat's menu only shows
/// its mode, so the other rows are greyed and take no click.
fn mode_row(
    mode: Stage,
    current: bool,
    focused: bool,
    locked: bool,
    weak: &WeakEntity<Composer>,
    t: &Tokens,
) -> gpui::AnyElement {
    let t = *t;
    let id = format!("composer:mode:{}", mode.as_str());
    let enabled = !locked || current;
    let row = div()
        .id(SharedString::from(id.clone()))
        .relative()
        .rounded(zpx(3.))
        .flex()
        .items_start()
        .gap(zpx(8.))
        .px(zpx(10.))
        .py(zpx(6.))
        .text_color(if current { t.ink } else { t.ink_dim })
        .when(!enabled, |el| el.opacity(0.45))
        .when(enabled && !locked, |el| {
            el.cursor_pointer().hover(move |s| s.bg(t.panel_2))
        })
        .when(focused && enabled, |el| el.bg(t.panel_2))
        .child(
            div()
                .pt(zpx(2.))
                .text_color(mode_tone(mode, &t).1)
                .child(icon(mode_icon(mode), Size::Sm)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .child(stage_label(mode))
                .child(
                    div()
                        .typed(Type::UiSm)
                        .text_color(t.ink_dim)
                        .child(mode_purpose(mode)),
                ),
        )
        .when(current, |el| {
            el.child(
                div()
                    .pt(zpx(2.))
                    .text_color(t.ink)
                    .child(icon(Key::Check, Size::Sm)),
            )
        });
    let weak = weak.clone();
    tracked(id, row)
        .when(!locked, |el| {
            el.on_click(move |_, window, cx| {
                let _ = weak.update(cx, |this, cx| this.pick_mode(mode, window, cx));
            })
        })
        .into_any_element()
}

const LOCKED_NOTE: &str = "A chat keeps its mode once it starts. Start a new chat to switch.";

/// `OptionMenuList`: the current option is ink with a check, not a highlight.
fn menu_rows(
    which: Popup,
    state: MenuState,
    weak: &WeakEntity<Composer>,
    cx: &App,
) -> Vec<gpui::AnyElement> {
    let MenuState {
        stage,
        cursor,
        locked,
        library,
        offer_agents,
    } = state;
    let t = tokens(cx);
    let row =
        |id: String, key: Key, label: &'static str, tone: Hsla, current: bool, focused: bool| {
            tracked(
                id.clone(),
                div()
                    .id(SharedString::from(id))
                    .relative()
                    .h(zpx(30.))
                    .rounded(zpx(3.))
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .px(zpx(10.))
                    .cursor_pointer()
                    .text_color(if current { t.ink } else { t.ink_dim })
                    // `MenuItem`: hover and focus tint the row and keep its ink.
                    .hover(move |s| s.bg(t.panel_2))
                    .when(focused, |el| el.bg(t.panel_2))
                    .child(div().text_color(tone).child(icon(key, Size::Sm)))
                    .child(label)
                    .when(current, |el| {
                        el.child(
                            div()
                                .ml_auto()
                                .text_color(t.ink)
                                .child(icon(Key::Check, Size::Sm)),
                        )
                    }),
            )
        };
    match which {
        Popup::None | Popup::Background => Vec::new(),
        Popup::Mode => {
            let note = locked.then(|| {
                tracked(
                    "composer:mode:locked",
                    div()
                        .id("composer:mode:locked")
                        .mt(zpx(4.))
                        .pt(zpx(6.))
                        .px(zpx(10.))
                        .pb(zpx(4.))
                        .border_t_1()
                        .border_color(t.edge)
                        .typed(Type::UiSm)
                        .text_color(t.ink_dim)
                        .child(LOCKED_NOTE),
                )
                .into_any_element()
            });
            MODES
                .iter()
                .map(|&mode| mode_row(mode, mode == stage, cursor == Some(mode), locked, weak, &t))
                .chain(note)
                .collect()
        }
        Popup::Attach => {
            let add_agent = offer_agents.then(|| {
                let weak = weak.clone();
                tracked(
                    "composer:attach:agent".to_string(),
                    div()
                        .id("composer:attach:agent")
                        .relative()
                        .h(zpx(30.))
                        .rounded(zpx(3.))
                        .flex()
                        .items_center()
                        .gap(zpx(8.))
                        .px(zpx(10.))
                        .cursor_pointer()
                        .text_color(t.ink_dim)
                        .hover(move |s| s.bg(t.panel_2))
                        .child(
                            div()
                                .text_color(t.ink_dim)
                                .child(icon(Key::Agents, Size::Sm)),
                        )
                        .child("Add agent…")
                        .child(
                            div()
                                .ml_auto()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child("@"),
                        ),
                )
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.open = Popup::None;
                        this.insert_at_trigger(window, cx);
                        cx.notify();
                    });
                })
                .into_any_element()
            });
            // `onBrowseDocs` is null for a folder project.
            let browse = library.then(|| {
                let weak = weak.clone();
                row(
                    "composer:attach:library".into(),
                    Key::Library,
                    "Attach from library",
                    t.ink_dim,
                    false,
                    false,
                )
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.open = Popup::None;
                        cx.emit(ComposerEvent::Library);
                        cx.notify();
                    });
                })
                .into_any_element()
            });
            let files = [
                (false, Key::Doc, "Add files…"),
                (true, Key::Image, "Add screenshots…"),
            ]
            .into_iter()
            .map(|(images, key, label)| {
                let weak = weak.clone();
                let which = if images { "screenshots" } else { "files" };
                row(
                    format!("composer:attach:{which}"),
                    key,
                    label,
                    t.ink_dim,
                    false,
                    false,
                )
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.pick_files(images, cx));
                })
                .into_any_element()
            });
            add_agent.into_iter().chain(browse).chain(files).collect()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Popup {
    None,
    Mode,
    Attach,
    Background,
}

#[derive(Clone, Copy)]
struct MenuState {
    stage: Stage,
    cursor: Option<Stage>,
    locked: bool,
    library: bool,
    offer_agents: bool,
}

#[derive(Default)]
pub(super) struct Menu {
    pub(super) active: usize,
    pub(super) active_id: Option<String>,
    pub(super) scroll: ScrollHandle,
    /// The trigger key last rendered while open, so changing tokens resets active and scroll.
    pub(super) last_trigger: Option<String>,
    /// The trigger Esc closed the menu on; it stays closed until an edit changes or removes the token.
    pub(super) dismissed: Option<String>,
    /// Search results for `files_for`'s query.
    files: Vec<String>,
    files_for: Option<String>,
    loading: bool,
}

impl Composer {
    /// The `@` search the open menu shows was read on the link that dropped.
    pub(super) fn reconnected(&mut self, cx: &mut Context<Self>) {
        self.menu.files_for = None;
        self.agents.update(cx, |q, cx| q.invalidate(cx));
        self.search_files(cx);
    }

    pub(super) fn project(&self) -> &str {
        &self.workstream.project_path
    }

    pub(super) fn slash_commands<'a>(&self, cx: &'a App) -> &'a [SlashCommand] {
        self.slash.read(cx).last().map_or(&[], Vec::as_slice)
    }

    pub(super) fn custom_prompts<'a>(&self, cx: &'a App) -> &'a [CustomPrompt] {
        (self.settings.read(cx).last()).map_or(&[], |s| s.prompts.custom.as_slice())
    }

    pub(super) fn offered<'a>(&self, cx: &'a App) -> Vec<(String, &'a CustomPrompt)> {
        let taken = complete::taken(self.slash_commands(cx), self.harness_for(cx));
        complete::offered(self.custom_prompts(cx), self.project(), &taken)
    }

    /// The session's harness; before the start, the one the tab's picks launch.
    pub(super) fn harness_for(&self, cx: &App) -> Harness {
        self.entry(cx)
            .and_then(|e| e.harness)
            .or(self.harness)
            .or_else(|| {
                let launch = self.launch.as_ref()?;
                launch(self.stage, cx).map(|l| l.normal.harness)
            })
            .or_else(|| self.active_agent(cx).and_then(|a| a.harness))
            .unwrap_or_else(|| {
                let features = self
                    .connection
                    .read(cx)
                    .client()
                    .map(|client| client.server_features())
                    .unwrap_or_default();
                let chosen = default_harness(self.settings.read(cx).last());
                Harness::parse(features.or_claude(chosen.as_str()))
            })
    }

    fn commands(&self, cx: &App) -> Vec<Command> {
        let harness = Some(self.harness_for(cx));
        let mut commands = complete::commands(
            &self.offered(cx),
            self.project(),
            self.slash_commands(cx),
            harness,
        );
        // WHY: a goal with no session yet starts an ordinary agent, and the Lead panel starts none.
        commands.retain(|c| c.name != "goal" || self.panel.is_none() || self.session.is_some());
        commands
    }

    pub(super) fn trigger(&self, cx: &App) -> Option<Trigger> {
        if self.question.is_some() {
            return None;
        }
        let state = self.input.read(cx);
        let caret = state.cursor();
        let trigger = complete::detect_trigger(&state.value(), caret)?;
        let inside_token = state
            .tokens()
            .iter()
            .any(|s| s.range().start < caret && trigger.start < s.range().end);
        (!inside_token).then_some(trigger)
    }

    fn suggestions(&self, trigger: &Trigger, cx: &App) -> Vec<Suggestion> {
        match trigger.kind {
            TriggerKind::Command => {
                let entry = self.entry(cx);
                let sigil = complete::skill_sigil(
                    Some(self.harness_for(cx)),
                    entry.and_then(|e| e.view.model.as_deref()),
                );
                let all = self.commands(cx);
                complete::filter_commands(&all, &trigger.query)
                    .into_iter()
                    .map(|c| Suggestion {
                        value: c.name.clone(),
                        label: c.name.clone(),
                        detail: c.description.clone(),
                        badge: c.prompt.then_some("prompt"),
                        sigil: if c.skill { sigil } else { "/" }.into(),
                        kind: SuggestionKind::Command,
                    })
                    .collect()
            }
            TriggerKind::File => {
                let mut rows = Vec::new();
                if self.can_offer_agents(cx) {
                    let eligible = self.eligible_agents(cx);
                    let colliding = Self::colliding_agent_names(&eligible);
                    for agent in complete::filter_agents(&eligible, &trigger.query) {
                        let key = self.agent_key_for(agent);
                        let overlay = self.agent_overlay(agent, cx);
                        let harness = overlay.harness.unwrap_or(Harness::Claude);
                        let desc = short_description(&agent.description);
                        let origin = colliding
                            .contains(&agent.name.trim().to_lowercase())
                            .then(|| Self::agent_origin(agent))
                            .filter(|o| !o.is_empty());
                        let detail = match origin {
                            Some(origin) if desc.is_empty() => origin.to_string(),
                            Some(origin) => format!("{origin} · {desc}"),
                            None => desc,
                        };
                        rows.push(Suggestion {
                            value: key.clone(),
                            label: agent.name.clone(),
                            detail,
                            badge: None,
                            sigil: "@".into(),
                            kind: SuggestionKind::Agent {
                                key,
                                name: agent.name.clone(),
                                claude_name: claude_agent_name(agent),
                                harness,
                            },
                        });
                    }
                }
                rows.extend(self.menu.files.iter().map(|path| Suggestion {
                    value: path.clone(),
                    label: base_name(path).to_string(),
                    detail: crate::format::dirname(path).to_string(),
                    badge: None,
                    sigil: "@".into(),
                    kind: SuggestionKind::File,
                }));
                rows
            }
        }
    }

    pub(super) fn files_loading(&self) -> bool {
        self.menu.loading
    }

    pub(super) fn menu(&self, cx: &App) -> Option<(Trigger, Vec<Suggestion>)> {
        let trigger = self.trigger(cx)?;
        if self.menu.dismissed.as_deref() == Some(trigger.key().as_str()) {
            return None;
        }
        let rows = self.suggestions(&trigger, cx);
        let empty_agents_menu = trigger.kind == TriggerKind::File
            && trigger.query.is_empty()
            && self.can_offer_agents(cx);
        let searching = trigger.kind == TriggerKind::File
            && (self.menu.loading || (self.can_offer_agents(cx) && self.agents_loading(cx)));
        (!rows.is_empty() || searching || empty_agents_menu).then_some((trigger, rows))
    }

    pub(super) fn resolved_active(&self, rows: &[Suggestion]) -> usize {
        if rows.is_empty() {
            return 0;
        }
        if let Some(id) = self.menu.active_id.as_deref()
            && let Some(idx) = rows.iter().position(|r| r.identity() == id)
        {
            return idx;
        }
        self.menu.active.min(rows.len().saturating_sub(1))
    }

    pub(super) fn search_files(&mut self, cx: &mut Context<Self>) {
        const FILE_SEARCH_DEBOUNCE: Duration = Duration::from_millis(150);
        let query = match self.trigger(cx) {
            Some(Trigger {
                kind: TriggerKind::File,
                query,
                ..
            }) => query,
            _ => {
                self._file_search = None;
                self.menu.files.clear();
                self.menu.files_for = None;
                self.menu.loading = false;
                return;
            }
        };
        if self.menu.files_for.as_deref() == Some(query.as_str()) {
            return;
        }
        if self.menu.files_for.is_none() && self.can_offer_agents(cx) {
            self.agents.update(cx, |q, cx| {
                if q.settled() {
                    q.invalidate(cx);
                }
            });
        }
        self.menu.files_for = Some(query.clone());
        self.menu.loading = true;
        if self.menu.active_id.is_none() {
            self.reset_menu_scroll();
        }
        self._file_search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FILE_SEARCH_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this._file_search = None;
                if this.menu.files_for.as_deref() != Some(query.as_str()) {
                    return;
                }
                let id = this.workstream.id.clone();
                let asked = query.clone();
                this.rpc(
                    cx,
                    move |c| {
                        Box::pin(
                            async move { c.worktree_search_files(id, query, FILE_LIMIT).await },
                        )
                    },
                    move |this, result, cx| {
                        if this.menu.files_for.as_deref() != Some(asked.as_str()) {
                            return;
                        }
                        this.menu.loading = false;
                        match result {
                            Ok(files) => this.menu.files = files,
                            // Unread, so the next keystroke or reconnect asks again.
                            Err(_) => this.menu.files_for = None,
                        }
                        cx.notify();
                    },
                );
            });
        }));
    }

    pub(super) fn step_menu(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some((_, rows)) = self.menu(cx) else {
            return;
        };
        let n = rows.len();
        if n == 0 {
            return;
        }
        let current = self.resolved_active(&rows);
        let next = (current as isize + delta).rem_euclid(n as isize) as usize;
        self.menu.active = next;
        self.menu.active_id = rows.get(next).map(Suggestion::identity);
        // Keep the top and bottom 4px list padding visible at the ends; scroll minimally elsewhere.
        if next == 0 {
            self.menu.scroll.set_offset(Point::default());
        } else if next + 1 == n {
            self.menu.scroll.scroll_to_bottom();
        } else {
            self.menu.scroll.scroll_to_item(next);
        }
        cx.notify();
    }

    pub(super) fn reset_menu_scroll(&mut self) {
        self.menu.active = 0;
        self.menu.active_id = None;
        self.menu.scroll.set_offset(Point::default());
    }

    pub(super) fn apply(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((trigger, rows)) = self.menu(cx) else {
            return;
        };
        let Some(pick) = rows.get(index) else {
            return;
        };
        self.apply_pick(trigger, pick, window, cx);
    }

    pub(super) fn apply_identity(
        &mut self,
        identity: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((trigger, rows)) = self.menu(cx) else {
            return;
        };
        let Some(pick) = rows.iter().find(|r| r.identity() == identity) else {
            return;
        };
        self.apply_pick(trigger, pick, window, cx);
    }

    fn apply_pick(
        &mut self,
        trigger: Trigger,
        pick: &Suggestion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (text, caret) = (
            self.text(cx),
            self.input.read(cx).cursor().min(self.text(cx).len()),
        );
        self.menu.dismissed = None;
        self.reset_menu_scroll();
        match &pick.kind {
            SuggestionKind::Agent { key, name, .. } => {
                self.pick_agent_token(trigger.start..caret, key.clone(), name.clone(), window, cx);
                return;
            }
            SuggestionKind::File => {
                let mut end = caret;
                if text[..trigger.start].ends_with(' ') && text[end..].starts_with(' ') {
                    end += 1;
                }
                let next = format!("{}{}", &text[..trigger.start], &text[end..]);
                let removed = end - trigger.start;
                let kept_tokens: Vec<_> = self
                    .draft_tokens(cx)
                    .into_iter()
                    .filter(|t| t.end <= trigger.start || t.start >= end)
                    .map(|t| {
                        if t.start >= end {
                            super::super::drafts::DraftToken {
                                start: t.start - removed,
                                end: t.end - removed,
                                ..t
                            }
                        } else {
                            t
                        }
                    })
                    .collect();
                let root = self.workstream.worktree_path.trim_end_matches('/');
                self.attachments.push(Attachment {
                    path: format!("{root}/{}", pick.value),
                    name: base_name(&pick.value).to_string(),
                    kind: AttachmentKind::File,
                });
                let content = Self::content_from_draft(&next, &kept_tokens);
                self.set_content(content, trigger.start.min(next.len()), window, cx);
                return;
            }
            SuggestionKind::Command => {}
        }
        let insert = format!("{}{} ", pick.sigil, pick.value);
        let next = format!("{}{insert}{}", &text[..trigger.start], &text[caret..]);
        let delta = insert.len() as isize - (caret - trigger.start) as isize;
        let kept_tokens: Vec<_> = self
            .draft_tokens(cx)
            .into_iter()
            .filter(|t| t.end <= trigger.start || t.start >= caret)
            .map(|t| {
                if t.start >= caret {
                    super::super::drafts::DraftToken {
                        start: (t.start as isize + delta) as usize,
                        end: (t.end as isize + delta) as usize,
                        ..t
                    }
                } else {
                    t
                }
            })
            .collect();
        let content = Self::content_from_draft(&next, &kept_tokens);
        self.set_content(content, trigger.start + insert.len(), window, cx);
    }

    /// `MenuPanel`'s cursor over `MODES`.
    pub(super) fn mode_at(&self) -> usize {
        let checked = |m: &Stage| *m == self.stage;
        popover::roving_start(&MODES, |m| Some(*m) == self.mode_cursor, checked).unwrap_or_default()
    }

    fn mode_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let at = self.mode_at();
        if matches!(key, "enter" | "space") {
            let pick = match self.session {
                Some(_) => self.stage,
                None => MODES[at],
            };
            self.pick_mode(pick, window, cx);
            return true;
        }
        let Some(to) = popover::roving_step(at, MODES.len(), key) else {
            return false;
        };
        self.mode_cursor = Some(MODES[to]);
        cx.notify();
        true
    }

    pub(super) fn pick_mode(&mut self, stage: Stage, window: &mut Window, cx: &mut Context<Self>) {
        self.open = Popup::None;
        if self.session.is_none() {
            self.stage = stage;
            cx.emit(ComposerEvent::Mode(stage));
        }
        self.focus(window, cx);
        cx.notify();
    }

    /// `AgentModePicker` and `AttachMenu`: a `Popover` (ADR-0006), open while `self.open` is `which`.
    pub(super) fn menu_popover(
        &self,
        which: Popup,
        tile: popover::Trigger,
        anchor: Anchor,
        cx: &mut Context<Self>,
    ) -> Popover {
        let weak = cx.weak_entity();
        let state = MenuState {
            stage: self.stage,
            cursor: self.mode_cursor,
            locked: self.session.is_some(),
            library: self.workstream.worktree_mode != WorktreeMode::Folder,
            offer_agents: self.can_offer_agents(cx),
        };
        let close = weak.clone();
        let keys = weak.clone();
        // `MenuPanel`: the mode menu takes focus, so its keys walk it; Escape hands focus back.
        let focus = (which == Popup::Mode).then(|| self.mode_focus.clone());
        popover(SharedString::from(format!("composer:menu:{which:?}")))
            .anchor(anchor)
            .open(self.open == which)
            .when_some(focus.clone(), |p, focus| p.track_focus(&focus))
            .on_open_change(move |open, _, cx| {
                let _ = close.update(cx, |this, cx| {
                    this.open = if *open { which } else { Popup::None };
                    this.mode_cursor = None;
                    cx.notify();
                });
            })
            .p(zpx(4.))
            .rounded(zpx(5.))
            // The mode rows carry a line on what each mode is for.
            .min_w(zpx(match which {
                Popup::Mode => 288.,
                _ => 176.,
            }))
            .trigger(tile)
            .content(move |_, _, cx| {
                div()
                    .flex()
                    .flex_col()
                    // AttachMenu's rows are MenuItem's `text-body`; the mode menu's options are `text-ui`.
                    .typed(match which {
                        Popup::Attach => Type::Body,
                        _ => Type::Ui,
                    })
                    .when_some(focus.clone(), |el, focus| {
                        let keys = keys.clone();
                        el.track_focus(&focus)
                            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                                let m = e.keystroke.modifiers;
                                if m.control || m.platform || m.alt {
                                    return;
                                }
                                let key = e.keystroke.key.as_str();
                                let handled = (keys
                                    .update(cx, |this, cx| this.mode_key(key, window, cx)))
                                .unwrap_or(false);
                                if handled {
                                    cx.stop_propagation();
                                }
                            })
                    })
                    .children(menu_rows(which, state, &weak, cx))
            })
    }
}
