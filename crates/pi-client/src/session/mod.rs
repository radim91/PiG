//! Reading Pi's session store.
//!
//! Pi owns session storage; PiG is a reader and a commander, never a writer
//! (AGENTS.md § Sessions and § Conventions). Nothing in this module opens a
//! session file for writing.

pub mod discovery;
pub mod entry;
pub mod find;
pub mod stats;

pub use discovery::{
    session_dir_name, sessions_dir_for_project, validate_session_name, NameError, SessionFile,
    SessionIndex, MAX_SESSION_NAME_CHARS,
};
pub use entry::{Entry, EntryKind, SessionHeader, SessionTree, TreeNode};
