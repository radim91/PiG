//! `pi-client` — a GTK-free library for driving real `pi` processes.
//!
//! PiG never reimplements the agent: this crate speaks Pi's RPC-mode protocol,
//! reads Pi's session store, and manages one child process per project. It has
//! no `glib`/GTK dependency, so protocol and session logic are testable
//! headlessly (fixture JSONL in, parsed events/state out) without a display
//! server.
//!
//! Module map (mirrors AGENTS.md § Crate layout):
//!
//! - [`rpc`] — framing, command/response correlation, event types, transport
//! - [`session`] — session file discovery, JSONL parsing, chat metadata
//! - [`project`] — registry, `projects.toml`, permission policy, child lifecycle
//! - [`config`] — XDG paths, `config.toml`, `state.toml`

pub mod bridge;
pub mod chain;
pub mod config;
pub mod git;
pub mod project;
pub mod rpc;
pub mod session;

pub use config::{Config, Paths, State};
pub use project::{Project, ProjectRegistry};
pub use rpc::{Command, Event, Inbound, Response, Transport, TransportError};
pub use session::{SessionIndex, SessionTree};
