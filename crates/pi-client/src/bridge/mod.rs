//! Read-only LAN bridge: watch a session from a phone.
//!
//! Deliberately read-only. A bridge that can send prompts is a bridge that
//! can run `bash` as the user, so the two are separate decisions and only
//! the first is implemented.

pub mod addr;
pub mod auth;
pub mod clients;
pub mod feed;
pub mod server;
pub mod state;
