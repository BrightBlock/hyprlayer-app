mod antigravity;
mod claude;
mod codex;
mod one_shot;
mod opencode;

pub(crate) use one_shot::{generate_title, one_shot};

use std::path::{Path, PathBuf};

use crate::agent::{self, ControlLink, Conversation, Harness, Started};
use crate::agent_protections::{ConfinedPaths, resolve_confined_paths};
use crate::capability::LaunchPolicy;
use crate::chat_agent::ChatAgentSnapshot;
use crate::claude::memory;
use crate::error::Result;
use crate::runtime::HyprlayerRuntime;
use crate::store::{Rewinds, Session, Workstream};

use super::service::{LaunchSessionParams, SessionService, blocking};

pub(super) struct Launcher<'a> {
    pub(super) sessions: &'a SessionService<'a>,
    pub(super) params: &'a LaunchSessionParams,
    pub(super) workstream: &'a Workstream,
    pub(super) chat_agent: Option<&'a ChatAgentSnapshot>,
    pub(super) lead_prompt: Option<&'a str>,
    pub(super) link: Option<ControlLink>,
    pub(super) conversation: Conversation,
}

impl<'a> Launcher<'a> {
    pub(super) fn runtime(&self) -> &'a HyprlayerRuntime {
        self.sessions.runtime
    }

    pub(super) fn session(&self) -> &'a Session {
        &self.params.session
    }

    pub(super) fn project_path(&self) -> &'a str {
        &self.params.project_path
    }

    pub(super) fn identity_env(&self) -> &[(String, String)] {
        self.link
            .as_ref()
            .map_or(&[], |link| link.identity_env.as_slice())
    }

    pub(super) fn plugin_dir(&self) -> Option<&Path> {
        self.link
            .as_ref()
            .and_then(|link| link.plugin_dir.as_deref())
    }

    pub(super) fn missing_resume_id(&self) -> bool {
        matches!(self.conversation, Conversation::GoOn { id: None, .. })
    }

    pub(super) fn confined_paths(
        &self,
        agent: Option<&ChatAgentSnapshot>,
        thoughts_dirs: &[PathBuf],
        harness: Harness,
    ) -> Result<Option<ConfinedPaths>> {
        let Some(snap) = agent.filter(|snap| snap.protection_policy().confined) else {
            return Ok(None);
        };
        let runtime = self.runtime();
        resolve_confined_paths(
            Path::new(&self.session().cwd),
            Path::new(self.project_path()),
            thoughts_dirs,
            &runtime.environment.home_dir,
            |key| {
                runtime
                    .environment
                    .var(key)
                    .map(|v| v.to_string_lossy().into_owned())
            },
            &snap.name,
            harness,
        )
        .map(Some)
    }
}

pub(super) async fn start(
    sessions: &SessionService<'_>,
    params: &LaunchSessionParams,
    workstream: &Workstream,
    policy: LaunchPolicy,
    identity_env: Vec<(String, String)>,
    lead_prompt: Option<&str>,
    chat_agent: Option<&ChatAgentSnapshot>,
) -> Result<Started> {
    let rewinds = match params.resume {
        true => {
            let (db, sid) = (sessions.runtime.db.clone(), params.session.id.clone());
            blocking(move || db.session_rewinds(&sid)).await?
        }
        false => Rewinds::default(),
    };
    let conversation = Conversation::read(
        params.resume,
        params.session.provider_session_id.clone(),
        rewinds,
    );
    let link = sessions
        .runtime
        .agent_control_endpoint
        .as_ref()
        .filter(|_| !identity_env.is_empty())
        .map(|endpoint| ControlLink {
            ctl: endpoint.ctl.clone(),
            plugin_dir: endpoint.plugin_dir.clone(),
            identity_env,
        });
    let launch = Launcher {
        sessions,
        params,
        workstream,
        chat_agent,
        lead_prompt,
        link,
        conversation,
    };
    match policy {
        LaunchPolicy::Opencode(policy) => opencode::start(launch, policy).await,
        LaunchPolicy::Codex(policy) => codex::start(launch, policy).await,
        LaunchPolicy::Claude(policy) => claude::start(launch, policy).await,
        LaunchPolicy::Antigravity(policy) => antigravity::start(launch, policy).await,
    }
}

pub(super) async fn check_model(
    runtime: &HyprlayerRuntime,
    harness: Harness,
    model_id: &str,
) -> Result<()> {
    match harness {
        Harness::Opencode => opencode::check_model(runtime, model_id).await,
        Harness::Claude | Harness::Codex | Harness::Antigravity => Ok(()),
    }
}

pub(super) fn combine_prompt_sections(
    first: Option<String>,
    second: Option<String>,
) -> Option<String> {
    match (first, second) {
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub(super) async fn lead_instructions(
    runtime: &HyprlayerRuntime,
    harness: Harness,
    prompt: &str,
    project_path: &str,
) -> String {
    let notes = agent::lead_support(harness)
        .prompt_notes
        .unwrap_or_default();
    let memory = lead_memory_index(runtime, project_path)
        .await
        .map_or_else(String::new, |index| {
            format!("\n## Project memory\n\nThe index of what is saved:\n\n{index}\n")
        });
    format!("{prompt}\n{notes}{memory}")
}

async fn lead_memory_index(runtime: &HyprlayerRuntime, project_path: &str) -> Option<String> {
    let paths = &runtime.paths;
    let managed = paths.claude_managed_settings_files.clone();
    let config = paths.claude_config_dir.clone();
    let home = runtime.environment.home_dir.clone();
    let project = PathBuf::from(project_path);
    blocking(move || {
        let (dir, _) = memory::resolve(&managed, &config, &home, &project, None);
        Ok(memory::read_index(&dir))
    })
    .await
    .ok()
    .flatten()
}
