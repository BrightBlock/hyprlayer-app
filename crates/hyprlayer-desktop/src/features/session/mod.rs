//! One chat session: the store ported from the webview, the entity that runs its effects, and
//! the transcript and composer that show it.

pub mod activity;
pub mod background;
pub mod complete;
pub mod composer;
pub mod drafts;
pub mod drawer;
pub mod handoff;
pub mod history;
pub mod kept;
pub mod live;
pub mod model;
mod place;
pub mod question;
pub mod ready;
pub mod rows;
mod saved;
pub mod store;
pub mod subagents;
pub mod sync;
pub mod tab;
pub mod tasks;
pub mod tools;
pub mod transcript;
pub mod view;
pub mod written;
