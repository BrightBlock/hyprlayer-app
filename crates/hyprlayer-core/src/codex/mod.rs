pub mod driver;
pub mod hooks;
pub mod inject;
pub mod launch;
pub mod lead;
pub mod limits;
pub(crate) mod one_shot;
pub mod probe;
pub mod protocol;
pub(crate) mod rollout;
pub mod slash;
pub mod support;
pub mod terminal;
pub(crate) mod tool_images;

pub(crate) const FILE_SIGN_IN: &str = "cli_auth_credentials_store='file'";

pub use driver::{
    AgentSandbox, CodexDriver, LeadSandbox, SpawnConfig, config_sets_developer_instructions,
};
pub use hyprlayer_models::session::PriorTurns;
pub use probe::{CodexAuthStatus, CodexModel, CodexProbe};
pub use protocol::{CodexPosture, CollabMode};

pub(crate) fn startup_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
        std::sync::LazyLock::new(Default::default);
    &LOCK
}
