//! The guided tour (`features/tour`): first run, what's new, and the card that offers it.

pub mod place;
pub mod selection;
pub mod steps;
pub mod store;

/// The product version the tour compares against, as the webview's `getVersion()`.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
