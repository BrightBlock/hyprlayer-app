use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use gpui::{App, Context, Window};
use hyprlayer_core::CoreError;
use hyprlayer_core::agent_protections::{ProtectionPolicy, check_provider_protections};
use hyprlayer_core::agents::{
    AgentFile, AgentOverlay, canonical_claude_model, claude_agent_name, effective_effort,
    effective_permission_mode, overlay_key, overlay_lookup_keys, resolve_overlay,
};
use hyprlayer_models::{AgentProtectionKind, Harness, PermissionMode, Stage, WorktreeMode};
use hyprlayer_ui::input::{InlineToken, InputContent};

use super::super::complete;
use super::super::drafts::DraftToken;
use super::{Composer, ComposerEvent};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedChatAgent {
    pub key: String,
    pub name: String,
    pub harness: Option<Harness>,
    pub claude_model: Option<String>,
    pub harness_models: BTreeMap<String, String>,
    pub effort: Option<String>,
    pub permission_mode: Option<PermissionMode>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentBlock {
    pub message: String,
    pub removable: bool,
    pub can_allow_network: bool,
    pub tint_chip: bool,
}

impl Composer {
    pub(super) fn chat_agent_supported(&self, cx: &App) -> bool {
        self.connection.read(cx).chat_agent_supported()
    }

    pub(super) fn agent_protections_supported(&self, cx: &App) -> bool {
        self.connection.read(cx).agent_protections_supported()
    }

    pub(super) fn server_os<'a>(&self, cx: &'a App) -> &'a str {
        self.connection.read(cx).server_os()
    }

    pub(super) fn network_allowed_for(&self, key: &str, harness: Harness) -> bool {
        self.allow_network_for
            .as_ref()
            .is_some_and(|(k, h)| k == key && *h == harness)
    }

    pub(super) fn allow_network_for_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, key, _)) = self.active_chat_token(cx) {
            let harness = self.harness_for(cx);
            self.allow_network_for = Some((key, harness));
            self.error = None;
            self.focus(window, cx);
            cx.notify();
        }
    }

    pub fn on_picks_changed(
        &mut self,
        picks_harness: Option<Harness>,
        harness_changed: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, allowed_harness)) = &self.allow_network_for {
            let effective = self.harness.or(picks_harness);
            let changed_away = match effective {
                Some(h) => h != *allowed_harness,
                None => harness_changed,
            };
            if changed_away {
                self.allow_network_for = None;
            }
        }
        cx.notify();
    }

    pub(super) fn agent_files<'a>(&self, cx: &'a App) -> Option<&'a [AgentFile]> {
        self.agents.read(cx).last().map(Vec::as_slice)
    }

    pub(super) fn agents_loading(&self, cx: &App) -> bool {
        self.chat_agent_supported(cx) && self.agents.read(cx).last().is_none()
    }

    pub(super) fn agent_key_for(&self, agent: &AgentFile) -> String {
        overlay_key(agent, Some(Path::new(self.project())))
    }

    pub(super) fn agent_origin(agent: &AgentFile) -> &str {
        if agent.source == "plugin" {
            agent
                .plugin
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .unwrap_or("plugin")
        } else if agent.source == "project" {
            "project"
        } else if agent.source == "user" {
            "user"
        } else {
            agent.source.as_str()
        }
    }

    pub(super) fn colliding_agent_names(agents: &[&AgentFile]) -> HashSet<String> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for agent in agents {
            *counts.entry(agent.name.trim().to_lowercase()).or_default() += 1;
        }
        counts
            .into_iter()
            .filter_map(|(name, count)| (count > 1).then_some(name))
            .collect()
    }

    pub(super) fn colliding_token_tips(&self, cx: &App) -> HashMap<String, String> {
        let spans = self.input.read(cx).tokens();
        if spans.is_empty() {
            return HashMap::new();
        }
        let eligible = self.eligible_agents(cx);
        let colliding = Self::colliding_agent_names(&eligible);
        if colliding.is_empty() {
            return HashMap::new();
        }
        let Some(agents) = self.agent_files(cx) else {
            return HashMap::new();
        };
        let mut tips = HashMap::new();
        for span in spans {
            let id = span.token().id();
            if let Some(agent) = self.find_agent(agents, id)
                && colliding.contains(&agent.name.trim().to_lowercase())
            {
                let origin = Self::agent_origin(agent);
                if !origin.is_empty() {
                    tips.insert(
                        id.to_string(),
                        format!("{} · {origin}", span.token().label()),
                    );
                }
            }
        }
        tips
    }

    pub(super) fn find_agent<'a>(
        &self,
        agents: &'a [AgentFile],
        key: &str,
    ) -> Option<&'a AgentFile> {
        let project = Some(Path::new(self.project()));
        agents
            .iter()
            .find(|a| overlay_lookup_keys(a, project).iter().any(|k| k == key))
    }

    pub(super) fn agent_overlay(&self, agent: &AgentFile, cx: &App) -> AgentOverlay {
        let Some(settings) = self.settings.read(cx).last() else {
            return AgentOverlay::default();
        };
        resolve_overlay(
            &settings.agents.overlays,
            agent,
            Some(Path::new(self.project())),
        )
    }

    pub(super) fn draft_tokens(&self, cx: &App) -> Vec<DraftToken> {
        self.input
            .read(cx)
            .tokens()
            .iter()
            .map(|span| DraftToken {
                key: span.token().id().to_string(),
                name: span.token().label().to_string(),
                start: span.range().start,
                end: span.range().end,
            })
            .collect()
    }

    pub(super) fn content_from_draft(text: &str, tokens: &[DraftToken]) -> InputContent {
        let mut content = InputContent::new(text.to_string());
        for token in super::super::drafts::valid_tokens(text, tokens) {
            let inline = InlineToken::new(token.key, token.name.clone()).with_label(token.name);
            if let Ok(next) = content.clone().with_token(token.start..token.end, inline) {
                content = next;
            }
        }
        content
    }

    pub(super) fn active_chat_token(&self, cx: &App) -> Option<(Range<usize>, String, String)> {
        if self.session.is_some() {
            return None;
        }
        let span = self.input.read(cx).tokens().first()?;
        Some((
            span.range(),
            span.token().id().to_string(),
            span.token().label().to_string(),
        ))
    }

    pub fn active_agent(&self, cx: &App) -> Option<ResolvedChatAgent> {
        let (_, key, _) = self.active_chat_token(cx)?;
        let agents = self.agent_files(cx)?;
        let agent = self.find_agent(agents, &key)?;
        let overlay = self.agent_overlay(agent, cx);
        let claude_model = agent
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("inherit"))
            .map(canonical_claude_model);
        Some(ResolvedChatAgent {
            key: self.agent_key_for(agent),
            name: agent.name.clone(),
            harness: overlay.harness,
            claude_model,
            harness_models: overlay.harness_models.clone(),
            effort: effective_effort(agent, &overlay),
            permission_mode: effective_permission_mode(agent, &overlay),
        })
    }

    pub(super) fn is_linked_worktree(&self) -> bool {
        matches!(
            self.workstream.worktree_mode,
            WorktreeMode::Isolated | WorktreeMode::Existing | WorktreeMode::Attached
        ) && self.workstream.worktree_path != self.workstream.project_path
    }

    fn person_picked_permission(&self, cx: &App) -> bool {
        self.launch
            .as_ref()
            .and_then(|f| f(self.stage, cx))
            .is_some_and(|l| l.agent_overrides.permission.is_some())
    }

    pub fn agent_block(&self, cx: &App) -> Option<AgentBlock> {
        let (_, key, label) = self.active_chat_token(cx)?;
        if !self.chat_agent_supported(cx) {
            return Some(AgentBlock {
                message: "This server doesn't support starting a chat as an agent yet.".into(),
                removable: true,
                can_allow_network: false,
                tint_chip: true,
            });
        }
        let agents = self.agent_files(cx)?;
        let Some(agent) = self.find_agent(agents, &key) else {
            return Some(AgentBlock {
                message: format!(
                    "The agent \"{label}\" could not be found, so the chat did not start."
                ),
                removable: true,
                can_allow_network: false,
                tint_chip: true,
            });
        };
        let overlay = self.agent_overlay(agent, cx);
        if let Some(detail) = agent.parse_error.as_deref() {
            return Some(AgentBlock {
                message: format!(
                    "The agent \"{}\" has a broken file, so the chat did not start: {detail}",
                    agent.name
                ),
                removable: false,
                can_allow_network: false,
                tint_chip: true,
            });
        }
        if !agent.managed && overlay.is_draft() {
            return Some(AgentBlock {
                message: format!(
                    "The agent \"{}\" is a draft and cannot start a chat.",
                    agent.name
                ),
                removable: false,
                can_allow_network: false,
                tint_chip: true,
            });
        }
        let harness = self.harness_for(cx);
        let server_os = self.server_os(cx);
        let allow_network = self.network_allowed_for(&key, harness);
        let raw_policy = ProtectionPolicy::from_overlay(&overlay, false);
        if (!raw_policy.is_empty() || allow_network) && !self.agent_protections_supported(cx) {
            return Some(AgentBlock {
                message: "This server doesn't support agent protections yet.".into(),
                removable: true,
                can_allow_network: false,
                tint_chip: true,
            });
        }
        let policy = ProtectionPolicy::from_overlay(&overlay, allow_network);
        if let Err(err) = check_provider_protections(&agent.name, &policy, harness, server_os) {
            let (message, can_allow_network) = match err {
                CoreError::ChatAgentProtectionUnsupported {
                    protection: AgentProtectionKind::Network,
                    detail,
                    ..
                } => {
                    let without_net = ProtectionPolicy::from_overlay(&overlay, true);
                    match check_provider_protections(&agent.name, &without_net, harness, server_os)
                    {
                        Ok(_) => (detail, true),
                        Err(CoreError::ChatAgentProtectionUnsupported {
                            protection: AgentProtectionKind::OutsideWorktree,
                            ..
                        }) => {
                            let provider = if server_os.eq_ignore_ascii_case("windows")
                                && matches!(harness, Harness::Claude | Harness::Codex)
                            {
                                format!("{} on Windows", harness.display_name())
                            } else {
                                harness.display_name().to_string()
                            };
                            (
                                format!(
                                    "{provider} can't keep this agent offline or in the worktree"
                                ),
                                false,
                            )
                        }
                        Err(CoreError::ChatAgentRuleUntranslatable { detail, .. }) => {
                            (detail, false)
                        }
                        Err(other) => (other.to_string(), false),
                    }
                }
                CoreError::ChatAgentProtectionUnsupported { detail, .. }
                | CoreError::ChatAgentRuleUntranslatable { detail, .. } => (detail, false),
                other => (other.to_string(), false),
            };
            return Some(AgentBlock {
                message,
                removable: false,
                can_allow_network,
                tint_chip: false,
            });
        }
        if effective_permission_mode(agent, &overlay) == Some(PermissionMode::BypassPermissions)
            && !self.person_picked_permission(cx)
            && !self.is_linked_worktree()
        {
            return Some(AgentBlock {
                message: format!(
                    "The agent \"{}\" uses bypass permissions, which is only allowed inside a git worktree.",
                    agent.name
                ),
                removable: false,
                can_allow_network: false,
                tint_chip: true,
            });
        }
        None
    }

    pub fn restore_first_message(
        &mut self,
        text: &str,
        agent: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_none()
            && self.panel.is_none()
            && let Some((key, fallback_name)) = agent
            && let Some(agents) = self.agent_files(cx)
            && let Some(found) = self.find_agent(agents, &key)
        {
            let name = if found.name.trim().is_empty() {
                fallback_name
            } else {
                found.name.clone()
            };
            let resolved_key = self.agent_key_for(found);
            let joined = if text.trim().is_empty() {
                format!("{name} ")
            } else {
                format!("{name} {text}")
            };
            let token = InlineToken::new(resolved_key, name.clone()).with_label(name.clone());
            if let Ok(content) = InputContent::new(joined.clone()).with_token(0..name.len(), token)
            {
                let caret = joined.len();
                self.suppress_typed_flag = true;
                self.set_content(content, caret, window, cx);
                self.suppress_typed_flag = false;
                self.keep_draft(cx);
                return;
            }
        }
        self.set_draft(text, window, cx);
        self.keep_draft(cx);
    }

    pub(super) fn effective_message_text(&self, cx: &App) -> String {
        let raw = self.text(cx);
        if let Some((range, _, name)) = self.active_chat_token(cx) {
            return complete::strip_chat_agent_token(&raw, range, &name);
        }
        raw.trim().to_string()
    }

    pub(super) fn non_token_text(&self, cx: &App) -> String {
        let raw = self.text(cx);
        let spans = self.input.read(cx).tokens();
        if spans.is_empty() {
            return raw.trim().to_string();
        }
        let mut ranges: Vec<Range<usize>> = spans
            .iter()
            .map(|s| s.range())
            .filter(|r| {
                r.start < r.end
                    && r.end <= raw.len()
                    && raw.is_char_boundary(r.start)
                    && raw.is_char_boundary(r.end)
            })
            .collect();
        ranges.sort_by_key(|r| r.start);
        let mut out = String::with_capacity(raw.len());
        let mut cursor = 0;
        for range in ranges {
            if range.start < cursor {
                continue;
            }
            out.push_str(&raw[cursor..range.start]);
            cursor = range.end;
        }
        out.push_str(&raw[cursor..]);
        out.trim().to_string()
    }

    pub(super) fn has_sendable_content(&self, cx: &App) -> bool {
        if !self.attachments.is_empty() {
            return true;
        }
        let rest = self.non_token_text(cx);
        !rest.is_empty() && rest != "@"
    }

    pub(super) fn restore_helper_mentions(
        &self,
        text: &str,
        cx: &App,
    ) -> (String, Vec<DraftToken>) {
        if self.session.is_none() || !complete::has_helper_mentions(text) {
            return (text.to_string(), Vec::new());
        }
        let Some(agents) = self.agent_files(cx) else {
            return (text.to_string(), Vec::new());
        };
        let mut out = String::with_capacity(text.len());
        let mut tokens = Vec::new();
        for seg in complete::parse_helper_mentions(text) {
            match seg {
                complete::HelperSegment::Text(chunk) => out.push_str(chunk),
                complete::HelperSegment::Agent { raw, name } => {
                    let found = agents
                        .iter()
                        .find(|a| !a.managed && (claude_agent_name(a) == name || a.name == name));
                    if let Some(agent) = found {
                        let start = out.len();
                        let label = agent.name.clone();
                        out.push_str(&label);
                        let end = out.len();
                        tokens.push(DraftToken {
                            key: self.agent_key_for(agent),
                            name: label,
                            start,
                            end,
                        });
                    } else {
                        out.push_str(raw);
                    }
                }
            }
        }
        (out, tokens)
    }

    pub fn restore_running_draft(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_mentions = complete::has_helper_mentions(text);
        let (restored, tokens) = self.restore_helper_mentions(text, cx);
        let content = Self::content_from_draft(&restored, &tokens);
        self.set_content(content, restored.len(), window, cx);
        self.keep_draft(cx);
        if had_mentions {
            self.agents.update(cx, |q, cx| q.invalidate(cx));
        }
    }

    pub(super) fn reconcile_running_helper_tokens(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_none() {
            return;
        }
        let spans = self.input.read(cx).tokens().to_vec();
        if spans.is_empty() {
            return;
        }
        let Some(agents) = self.agent_files(cx) else {
            return;
        };
        let raw = self.text(cx);
        let mut sorted: Vec<_> = spans
            .into_iter()
            .filter(|s| {
                let r = s.range();
                r.start < r.end
                    && r.end <= raw.len()
                    && raw.is_char_boundary(r.start)
                    && raw.is_char_boundary(r.end)
            })
            .collect();
        sorted.sort_by_key(|s| s.range().start);
        if sorted
            .iter()
            .all(|s| self.find_agent(agents, s.token().id()).is_some())
        {
            return;
        }
        let mut next = String::with_capacity(raw.len() + 16);
        let mut kept: Vec<DraftToken> = Vec::new();
        let mut cursor = 0;
        for span in sorted {
            let range = span.range();
            if range.start < cursor {
                continue;
            }
            next.push_str(&raw[cursor..range.start]);
            let id = span.token().id().to_string();
            let label = span.token().label().to_string();
            if self.find_agent(agents, &id).is_some() {
                let start = next.len();
                next.push_str(&raw[range.start..range.end]);
                let end = next.len();
                kept.push(DraftToken {
                    key: id,
                    name: label,
                    start,
                    end,
                });
            } else {
                next.push_str(&format!("@\"{label} (agent)\""));
            }
            cursor = range.end;
        }
        next.push_str(&raw[cursor..]);
        let content = Self::content_from_draft(&next, &kept);
        self.set_content(content, next.len(), window, cx);
    }

    pub(super) fn serialized_running_text(&self, cx: &App) -> String {
        let raw = self.text(cx);
        let spans = self.input.read(cx).tokens().to_vec();
        if spans.is_empty() {
            return raw.trim().to_string();
        }
        let agents = self.agent_files(cx).unwrap_or(&[]);
        let mentions: Vec<(Range<usize>, String)> = spans
            .into_iter()
            .map(|span| {
                let id = span.token().id().to_string();
                let name = self
                    .find_agent(agents, &id)
                    .map(claude_agent_name)
                    .unwrap_or_else(|| span.token().label().to_string());
                (span.range(), name)
            })
            .collect();
        complete::format_helper_mentions(&raw, &mentions)
    }

    pub(super) fn can_offer_agents(&self, cx: &App) -> bool {
        if !self.chat_agent_supported(cx) {
            return false;
        }
        if self.session.is_none() {
            return self.panel.is_none();
        }
        let Some(row) = self.session_row.as_ref() else {
            return self.harness_for(cx) == Harness::Claude;
        };
        if row.harness != Harness::Claude {
            return false;
        }
        row.agent_helpers.as_ref().is_none_or(|h| h.agent_tool)
    }

    pub(super) fn eligible_agents<'a>(&self, cx: &'a App) -> Vec<&'a AgentFile> {
        if !self.can_offer_agents(cx) {
            return Vec::new();
        }
        let Some(agents) = self.agent_files(cx) else {
            return Vec::new();
        };
        if self.session.is_none() {
            return agents
                .iter()
                .filter(|a| {
                    !a.managed && !a.name.trim().is_empty() && !self.agent_overlay(a, cx).is_draft()
                })
                .collect();
        }
        let Some(row) = self.session_row.as_ref() else {
            return Vec::new();
        };
        let project = Path::new(self.project());
        let server_os = self.server_os(cx);
        let protections_supported = self.agent_protections_supported(cx);
        agents
            .iter()
            .filter(|a| {
                let overlay = self.agent_overlay(a, cx);
                complete::running_helper_allowed(
                    a,
                    &overlay,
                    project,
                    row,
                    server_os,
                    protections_supported,
                )
            })
            .collect()
    }

    pub(super) fn pick_agent_token(
        &mut self,
        replace_range: Range<usize>,
        key: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let token = InlineToken::new(key.clone(), name.clone()).with_label(name.clone());
        if self.session.is_none() {
            let existing = self.input.read(cx).tokens().first().map(|s| s.range());
            if let Some(old_range) = existing {
                let raw = self.text(cx);
                let mut clean_trigger_end = replace_range.end.min(raw.len());
                if clean_trigger_end < raw.len() && raw[clean_trigger_end..].starts_with(' ') {
                    clean_trigger_end += 1;
                }
                let mut next = String::with_capacity(raw.len() + name.len() + 1);
                let new_token_start;
                if old_range.end <= replace_range.start {
                    next.push_str(&raw[..old_range.start]);
                    new_token_start = next.len();
                    next.push_str(&name);
                    let mid = &raw[old_range.end..replace_range.start];
                    next.push_str(mid);
                    next.push_str(&raw[clean_trigger_end..]);
                } else if replace_range.end <= old_range.start {
                    let before_old = &raw[replace_range.end..old_range.start];
                    let after_old = &raw[old_range.end..];
                    next.push_str(&raw[..replace_range.start]);
                    next.push_str(before_old.trim_start_matches(' '));
                    new_token_start = next.len();
                    next.push_str(&name);
                    next.push_str(after_old);
                } else {
                    next.push_str(&raw[..old_range.start.min(replace_range.start)]);
                    new_token_start = next.len();
                    next.push_str(&name);
                    next.push_str(&raw[old_range.end.max(clean_trigger_end)..]);
                }
                let new_token_end = new_token_start + name.len();
                let mut caret = new_token_end;
                if !next[new_token_end..].starts_with(' ') {
                    next.insert(new_token_end, ' ');
                    caret = new_token_end + 1;
                }
                if let Ok(content) = InputContent::new(next.clone())
                    .with_token(new_token_start..new_token_end, token.clone())
                {
                    let caret = caret.min(next.len());
                    self.set_content(content, caret, window, cx);
                    self.focus(window, cx);
                    self.sync_agent_change(cx);
                    return;
                }
            }
        }
        let raw = self.text(cx);
        let range = replace_range.start.min(raw.len())..replace_range.end.min(raw.len());
        let needs_space = !raw[range.end..].starts_with(' ');
        let inserted = self.input.update(cx, |state, cx| {
            let ok = state
                .replace_range_with_token(range.clone(), token, window, cx)
                .is_ok();
            if ok {
                let end = range.start + name.len();
                state.set_selected_range(end..end, cx);
                if needs_space {
                    state.insert(" ", window, cx);
                }
            }
            ok
        });
        if inserted {
            self.focus(window, cx);
            self.changed(cx);
            self.sync_agent_change(cx);
        }
    }

    pub(super) fn remove_token(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw = self.text(cx);
        if range.start > range.end
            || range.end > raw.len()
            || !raw.is_char_boundary(range.start)
            || !raw.is_char_boundary(range.end)
        {
            return;
        }
        let mut start = range.start;
        let mut end = range.end;
        if raw[end..].starts_with(' ') {
            end += 1;
        } else if start > 0 && raw[..start].ends_with(' ') && end == raw.len() {
            start -= 1;
        }
        let mut next = String::with_capacity(raw.len());
        next.push_str(&raw[..start]);
        next.push_str(&raw[end..]);
        let removed_len = end - start;
        let kept_tokens: Vec<DraftToken> = self
            .draft_tokens(cx)
            .into_iter()
            .filter(|t| t.end <= start || t.start >= end)
            .map(|t| {
                if t.start >= end {
                    DraftToken {
                        start: t.start - removed_len,
                        end: t.end - removed_len,
                        ..t
                    }
                } else {
                    t
                }
            })
            .collect();
        self.hovered_token = None;
        let content = Self::content_from_draft(&next, &kept_tokens);
        let caret = start.min(next.len());
        if self.session.is_none() {
            self.mark_default_agent_dismissed(cx);
        }
        self.set_content(content, caret, window, cx);
        self.focus(window, cx);
        self.sync_agent_change(cx);
    }

    pub(super) fn insert_at_trigger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.text(cx);
        let caret = self.input.read(cx).cursor().min(raw.len());
        let needs_space = caret > 0
            && raw[..caret]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace());
        let insert = if needs_space { " @" } else { "@" };
        self.input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.insert(insert, window, cx);
        });
        self.changed(cx);
    }

    pub fn seed_agent(
        &mut self,
        key: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_some() || !self.chat_agent_supported(cx) {
            return;
        }
        self.default_agent_dismissed = true;
        self.default_agent_applied = true;
        let token = InlineToken::new(key, name.clone()).with_label(name.clone());
        let current = self.text(cx);
        let (text, caret) = if current.trim().is_empty() {
            (format!("{name} "), name.len() + 1)
        } else {
            (format!("{name} {current}"), name.len() + 1)
        };
        if let Ok(content) = InputContent::new(text).with_token(0..name.len(), token) {
            self.set_content(content, caret, window, cx);
            self.sync_agent_change(cx);
        }
    }

    pub fn set_default_agent_dismissed(&mut self, dismissed: bool) {
        self.default_agent_dismissed = dismissed;
    }

    pub(super) fn mark_default_agent_dismissed(&mut self, cx: &mut Context<Self>) {
        if !self.default_agent_dismissed {
            self.default_agent_dismissed = true;
            cx.emit(ComposerEvent::DismissDefaultAgent);
        }
    }

    pub(super) fn maybe_apply_default_agent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_some()
            || self.panel.is_some()
            || self.stage != Stage::General
            || self.default_agent_dismissed
            || self.default_agent_applied
            || self.person_typed
            || !self.chat_agent_supported(cx)
        {
            return;
        }
        if !self.text(cx).is_empty() || !self.input.read(cx).tokens().is_empty() {
            self.person_typed = true;
            return;
        }
        if self.chips(cx).iter().any(|c| !c.suggested) {
            return;
        }
        let Some(default_key) = self
            .settings
            .read(cx)
            .last()
            .and_then(|s| s.agents.default_agent.as_deref())
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_string)
        else {
            return;
        };
        let Some(agents) = self.agent_files(cx) else {
            return;
        };
        let Some(agent) = self.find_agent(agents, &default_key) else {
            return;
        };
        let key = self.agent_key_for(agent);
        let name = agent.name.clone();
        if name.trim().is_empty() {
            return;
        }
        self.default_agent_applied = true;
        let text = format!("{name} ");
        let token = InlineToken::new(key, name.clone()).with_label(name.clone());
        if let Ok(content) = InputContent::new(text).with_token(0..name.len(), token) {
            self.suppress_typed_flag = true;
            self.set_content(content, name.len() + 1, window, cx);
            self.suppress_typed_flag = false;
            self.sync_agent_change(cx);
        }
    }

    pub(super) fn sync_renamed_tokens(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agents) = self.agent_files(cx) else {
            return;
        };
        let spans = self.input.read(cx).tokens().to_vec();
        if spans.is_empty() {
            return;
        }
        let raw = self.text(cx);
        let mut changed = false;
        let mut next = String::with_capacity(raw.len());
        let mut next_tokens: Vec<DraftToken> = Vec::with_capacity(spans.len());
        let mut cursor = 0;
        for span in spans {
            let range = span.range();
            if range.start < cursor || range.end > raw.len() {
                continue;
            }
            next.push_str(&raw[cursor..range.start]);
            let id = span.token().id().to_string();
            let old_label = span.token().label().to_string();
            let (new_key, new_label) = match self.find_agent(agents, &id) {
                Some(agent) => (self.agent_key_for(agent), agent.name.clone()),
                None => (id.clone(), old_label.clone()),
            };
            if new_key != id || new_label != old_label {
                changed = true;
            }
            let start = next.len();
            next.push_str(&new_label);
            let end = next.len();
            next_tokens.push(DraftToken {
                key: new_key,
                name: new_label,
                start,
                end,
            });
            cursor = range.end;
        }
        if !changed {
            return;
        }
        next.push_str(&raw[cursor..]);
        let caret = self.input.read(cx).cursor().min(next.len());
        let content = Self::content_from_draft(&next, &next_tokens);
        self.suppress_typed_flag = true;
        self.set_content(content, caret, window, cx);
        self.suppress_typed_flag = false;
    }

    pub(super) fn sync_agent_change(&mut self, cx: &mut Context<Self>) {
        let now = self.active_agent(cx);
        if now != self.last_active_agent {
            let key_changed = now.as_ref().map(|a| a.key.as_str())
                != self.last_active_agent.as_ref().map(|a| a.key.as_str());
            if key_changed {
                self.allow_network_for = None;
            }
            self.last_active_agent = now.clone();
            cx.emit(ComposerEvent::AgentChanged(now));
        }
    }
}
