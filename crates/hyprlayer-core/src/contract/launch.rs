use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_models::agent::PermissionMode;
use hyprlayer_models::session::SessionEvent;
use tokio::sync::broadcast;

use super::driver::{AgentDriver, OwedCut};
use super::turns::Rewinds;

pub enum Conversation {
    New,
    StartOver(Rewinds),
    GoOn {
        id: Option<String>,
        rewinds: Rewinds,
    },
}

impl Conversation {
    pub fn read(resume: bool, provider_id: Option<String>, rewinds: Rewinds) -> Self {
        if !resume {
            return Self::New;
        }
        // WHY: with no message left there is nothing to go on from, and a new conversation holds none.
        if !rewinds.owed.is_empty() && rewinds.kept.messages == 0 {
            return Self::StartOver(rewinds);
        }
        Self::GoOn {
            id: provider_id,
            rewinds,
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Self::GoOn { id, .. } => id.as_deref(),
            Self::New | Self::StartOver(_) => None,
        }
    }

    pub fn owed_cut(&self) -> Option<OwedCut> {
        let rewinds = match self {
            Self::New => return None,
            Self::StartOver(rewinds) | Self::GoOn { rewinds, .. } => rewinds,
        };
        (!rewinds.owed.is_empty()).then(|| OwedCut {
            held: rewinds.owed.clone(),
            kept: rewinds.kept.messages,
        })
    }
}

pub struct ControlLink {
    pub ctl: PathBuf,
    pub plugin_dir: Option<PathBuf>,
    pub identity_env: Vec<(String, String)>,
}

pub type EventWatch = Box<dyn Fn(&SessionEvent) + Send + Sync>;

pub struct Started {
    pub driver: Arc<dyn AgentDriver>,
    pub events: broadcast::Receiver<SessionEvent>,
    pub mode: Option<PermissionMode>,
    pub watch: Option<EventWatch>,
}

pub const SANDBOX_CARGO_ENV: [(&str, &str); 2] =
    [("RUSTC_WRAPPER", ""), ("RUSTC_WORKSPACE_WRAPPER", "")];

pub fn combine_prompt_sections(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

#[derive(Debug, Clone, Default)]
pub struct OneShot {
    pub text: String,
    pub cost_usd: Option<f64>,
}

pub async fn drain_title(
    rx: &mut broadcast::Receiver<SessionEvent>,
    timeout: Duration,
) -> Option<String> {
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut streamed = String::new();
    let mut finalized = String::new();
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            ev = rx.recv() => match ev {
                Ok(SessionEvent::PartialText { text: t, .. }) => streamed.push_str(&t),
                Ok(SessionEvent::AssistantText { text: t, .. }) => {
                    if t.starts_with('⚠') {
                        return None;
                    }
                    finalized.push_str(&t);
                }
                Ok(SessionEvent::TurnDone { .. })
                    if !finalized.trim().is_empty() || !streamed.trim().is_empty() =>
                {
                    break
                }
                Ok(SessionEvent::Exited { .. }) => break,
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }
    let raw = if !finalized.trim().is_empty() {
        finalized
    } else {
        streamed
    };
    let title = raw.trim().to_string();
    (!title.is_empty()).then_some(title)
}
