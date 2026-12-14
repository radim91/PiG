//! GTK4/libadwaita widgets.
//!
//! Policy decisions live in [`crate::app_state`] as plain Rust; this module
//! only renders them.

pub mod about_dialog;
pub mod archive_dialog;
pub mod bridge_dialog;
pub mod bridge_panel;
pub mod chain_dialog;
pub mod chat_view;
pub mod find_dialog;
pub mod fork_dialog;
pub mod mcp_dialog;
pub mod permission_dialog;
pub mod project_rules_dialog;
pub mod provider_dialog;
pub mod rename_dialog;
pub mod settings_dialog;
pub mod stats_dialog;
pub mod trust_dialog;
pub mod window;

pub use window::MainWindow;
