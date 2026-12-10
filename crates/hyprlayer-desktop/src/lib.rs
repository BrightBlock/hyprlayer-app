//! The Hyprlayer GPUI desktop client: `hyprlayer-client` wired into `hyprlayer-ui` views (ADR-0013).

pub mod appearance;
pub mod catalog;
pub mod config;
pub mod connection;
pub mod desktop;
#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub mod drive;
pub mod effects;
pub mod endpoint;
pub mod error;
pub mod events;
pub mod features;
pub mod format;
pub mod idle;
pub mod io;
pub mod keymap;
pub mod list;
pub mod logging;
pub mod navigation;
pub mod notifications;
pub mod notify;
pub mod omarchy;
#[cfg(feature = "perf-probe")]
pub mod perf;
pub mod persist;
pub mod plan_doc;
pub mod query;
pub mod relaunch;
pub mod seams;
pub mod services;
pub mod settings_store;
pub mod shell;
pub mod single_instance;
pub mod state;
pub mod status_controls;
pub mod tabs;
pub mod terminal_theme;
#[cfg(test)]
pub(crate) mod test_support;
pub mod update;
pub mod workshop_state;
