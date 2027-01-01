//! Shared Workshop scope, section/tab enums, requests, and toast state used across the
//! workshop, agents, prompts, and settings features.

pub mod toast;

use std::sync::Arc;
use std::time::Duration;

use gpui::{App, Context, Entity};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::agents::AgentFile;
use hyprlayer_core::skill_sources::SkillLockStatus;
use hyprlayer_core::skills::{AgentSkill, SkillFile};
use hyprlayer_ui::icon::Key;

use crate::query::{Query, fetch};
use crate::services::Services;

pub use toast::{Toast, ToastView};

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

/// `workshopSearch.ts`'s sections, in its order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Agents,
    System,
    Skills,
    Prompts,
}

impl Section {
    pub const ALL: [Section; 4] = [Self::Agents, Self::System, Self::Skills, Self::Prompts];

    pub fn key(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::System => "system",
            Self::Skills => "skills",
            Self::Prompts => "prompts",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Agents => "Your agents",
            Self::System => "System agents",
            Self::Skills => "Skills",
            Self::Prompts => "Prompts",
        }
    }

    pub fn icon(self) -> Key {
        match self {
            Self::Agents => Key::Layers,
            Self::System => Key::Plugin,
            Self::Skills => Key::Skill,
            Self::Prompts => Key::Prompt,
        }
    }
}

pub type AgentFiles = Entity<Query<Option<String>, Vec<AgentFile>>>;
pub type SkillFiles = Entity<Query<Option<String>, Vec<SkillFile>>>;
pub type Locks = Entity<Query<Option<String>, Vec<SkillLockStatus>>>;
pub type AgentSkills = Entity<Query<Option<String>, Vec<AgentSkill>>>;

/// One scope's file lists, shared by the rail's counts and the sections that list them.
#[derive(Clone)]
pub struct Scope {
    /// `None` is Global · all projects.
    pub project: Option<String>,
    pub agents: AgentFiles,
    pub skills: SkillFiles,
    /// The agent editor's skill picker, which a skill write makes stale as it does `skills`.
    pub agent_skills: AgentSkills,
    pub locks: Locks,
    /// The page's toast; it outlives a scope change.
    pub toast: Entity<Toast>,
}

impl Scope {
    pub fn read<V: 'static>(
        services: &Services,
        project: Option<String>,
        toast: Entity<Toast>,
        cx: &mut Context<V>,
    ) -> Self {
        let agents = services.query(
            project.clone(),
            &[],
            fetch(
                |c: Arc<RpcClient>, p: Option<String>| async move { c.list_agent_files(p).await },
            ),
            cx,
        );
        let skills = services.query(
            project.clone(),
            &[],
            fetch(
                |c: Arc<RpcClient>, p: Option<String>| async move { c.list_skill_files(p).await },
            ),
            cx,
        );
        let agent_skills = services.query(
            project.clone(),
            &[],
            fetch(|c: Arc<RpcClient>, p: Option<String>| async move { c.agent_skills(p).await }),
            cx,
        );
        let locks = services.query(
            project.clone(),
            &[],
            fetch(
                |c: Arc<RpcClient>, p: Option<String>| async move { c.list_skill_locks(p).await },
            ),
            cx,
        );
        locks.update(cx, |q, cx| q.reread_on_focus(|_| Duration::ZERO, cx));
        Self {
            project,
            agents,
            skills,
            agent_skills,
            locks,
            toast,
        }
    }

    pub fn set_visible(&self, visible: bool, cx: &mut App) {
        self.locks.update(cx, |q, cx| q.set_active(visible, cx));
    }

    /// The webview's remount re-reads; a read already under way is current enough.
    pub fn reread(&self, cx: &mut App) {
        fn again<K: Clone + Send + 'static, T: Send + 'static>(
            query: &Entity<Query<K, T>>,
            cx: &mut App,
        ) {
            query.update(cx, |q, cx| {
                if q.settled() {
                    q.invalidate(cx);
                }
            });
        }
        again(&self.agents, cx);
        again(&self.skills, cx);
        again(&self.agent_skills, cx);
        again(&self.locks, cx);
    }
}

/// What a section's view asks of the page: `WorkshopPage.tsx`'s `onSection` and `onOpenAgent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkshopRequest {
    Section(Section),
    /// The agent at `path`, selected in Your agents or System agents.
    OpenAgent {
        path: String,
        tab: AgentTab,
    },
    StartChat {
        key: String,
        name: String,
        project: Option<String>,
    },
}
