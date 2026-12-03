//! The GPUI desktop's own updates: which channel this device follows, what a check of the
//! published manifests offers, and the macOS and Windows installs. A Linux package is never
//! installed from here; its offer is the command to run.

pub mod channel;
mod manifest;
pub mod names;
mod offer;
mod source;

pub use channel::ReleaseChannel;
pub use manifest::{Asset, Manifest};
pub use offer::{offer, Action, Offer};
pub use source::InstallSource;
