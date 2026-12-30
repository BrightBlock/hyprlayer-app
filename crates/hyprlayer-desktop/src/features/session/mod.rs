//! One chat session: the store ported from the webview, the entity that runs its effects, and
//! the transcript and composer that show it.

mod activity;
pub(crate) mod ask;
mod background;
pub(crate) mod cards;
pub(crate) mod complete;
pub mod composer;
pub(crate) mod drafts;
pub(crate) mod drawer;
mod handoff;
mod history;
pub(crate) mod kept;
pub(crate) mod lead_sign_in;
pub(crate) mod live;
pub mod model;
mod place;
pub(crate) mod question;
pub mod rows;
pub(crate) mod saved;
pub mod store;
pub(crate) mod subagents;
mod sync;
pub mod tab;
pub(crate) mod tasks;
pub mod tools;
pub mod transcript;
pub(crate) mod view;
pub(crate) mod written;
