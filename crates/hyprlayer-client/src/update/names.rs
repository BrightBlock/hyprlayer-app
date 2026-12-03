//! The user-facing names the updater needs, the Rust copy of `packaging/desktop/names.env`.
//! `scripts/desktop/names.test.sh` fails when the two disagree, so change both together.

/// The AUR package that follows stable releases.
pub const AUR_PACKAGE: &str = "hyprlayer-desktop-bin";
/// The AUR package that follows release candidates, and stable once it is newer.
pub const AUR_RC_PACKAGE: &str = "hyprlayer-desktop-rc-bin";
/// Under `%LOCALAPPDATA%`: where the Windows installer leaves `update-result.txt`.
pub const WINDOWS_MARKER_DIR: &str = "HyprlayerDesktop";
