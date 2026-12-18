//! Prompts (`src/features/prompts/`): the Workshop's library, the `prompts.palette` overlay, and
//! running a prompt from it or from its own shortcut.

mod chord;
mod editor;
mod library;
pub mod model;
mod palette;
mod parts;
mod preview;
pub(crate) mod run;
mod share;

use hyprlayer_core::settings::{AppSettings, CustomPrompt};
use hyprlayer_server::rpc::WorkstreamView;

use crate::tabs::kinds::TabPlace;

pub use library::PromptLibrary;
pub use model::{BUILTIN_PROMPTS, BuiltinId};
pub use palette::{PaletteEvent, PromptPalette};
pub use share::{answer_next_pick, injected_pick};

pub fn custom_prompts(settings: &AppSettings) -> &[CustomPrompt] {
    &settings.prompts.custom
}

/// Where the palette opened: what a run reads and where it sends.
#[derive(Clone, Debug, Default)]
pub struct PromptContext {
    /// The shown workstream; with none, prompts can't run.
    pub workstream: Option<WorkstreamView>,
    /// The focused pane's active tab when the palette opened.
    pub tab: Option<TabPlace>,
}
