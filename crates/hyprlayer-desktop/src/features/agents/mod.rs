//! The agent library (`src/features/agents/`): the Workshop's Your agents and System agents.

use gpui::{div, px, AnyElement, App, Context, IntoElement, Render, Styled as _, Window};
use hyprlayer_core::agents::AgentFile;
use hyprlayer_ui::track::tracked;
use serde_json::{json, Value};

use crate::features::workshop::chrome::{frame, list_header};
use crate::features::workshop::Scope;
use crate::services::Services;

/// `AgentTab`: the Agents section lists yours, the System section the plugin and managed ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentTab {
    Yours,
    System,
}

impl AgentTab {
    pub fn key(self) -> &'static str {
        match self {
            Self::Yours => "yours",
            Self::System => "system",
        }
    }
}

/// `isSystem`.
pub fn is_system(agent: &AgentFile) -> bool {
    agent.source == "plugin" || agent.managed
}

/// `visibleAgents`: a project scope shows only that project's own agents under Yours.
pub fn visible_agents<'a>(
    agents: &'a [AgentFile],
    tab: AgentTab,
    project_scope: bool,
    search: &str,
) -> Vec<&'a AgentFile> {
    let q = search.trim().to_lowercase();
    agents
        .iter()
        .filter(|a| is_system(a) == (tab == AgentTab::System))
        .filter(|a| !(tab == AgentTab::Yours && project_scope && a.source != "project"))
        .filter(|a| {
            q.is_empty()
                || a.name.to_lowercase().contains(&q)
                || a.description.to_lowercase().contains(&q)
        })
        .collect()
}

pub struct AgentLibrary {
    pub services: Services,
    pub scope: Scope,
    pub tab: AgentTab,
}

impl AgentLibrary {
    pub fn new(
        services: Services,
        scope: Scope,
        tab: AgentTab,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            services,
            scope,
            tab,
        }
    }

    /// The Workshop's scope changed; `scope.agents` is the new scope's read.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.scope = scope;
        cx.notify();
    }

    /// `WorkshopNav`'s `action` slot, above the scope picker.
    pub fn nav_action(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        None
    }

    /// `WorkshopNav`'s `filters` slot, under the section rows.
    pub fn nav_filters(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        None
    }

    pub fn dump(&self, _cx: &App) -> Value {
        json!({ "kind": "agents", "tab": self.tab.key(), "project": self.scope.project })
    }
}

impl Render for AgentLibrary {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = match self.tab {
            AgentTab::Yours => "Your agents",
            AgentTab::System => "System agents",
        };
        tracked(
            format!("agent-library:{}", self.tab.key()),
            frame(list_header(label, None, cx), div().p(px(16.0)), cx).relative(),
        )
    }
}
