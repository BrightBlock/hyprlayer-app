//! Desktop client logic with no UI: connection, supervisor, provisioning, hosts, ssh sign-in and
//! the GPUI desktop's own updates.

pub mod account;
pub mod attachments;
pub mod autostart;
pub mod client;
pub mod client_identity;
pub mod developer_mode;
pub mod diagnostics;
pub mod editors;
pub mod error;
pub mod geometry;
pub mod hosts;
pub mod kept_server;
pub mod omarchy_bar;
pub mod paths;
pub mod provision;
pub mod server_version;
pub mod session;
pub mod setup;
pub mod ssh;
pub mod supervisor;
pub mod swap_record;
pub mod terminal;
pub mod update;
pub mod watch;
