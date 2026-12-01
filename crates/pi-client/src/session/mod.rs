//! Reading Pi's session store.
//!
//! Pi owns session storage; PiG is a reader and a commander, never a writer
//! (AGENTS.md § Sessions and § Conventions). Nothing in this module opens a
//! session file for writing.

pub mod discovery;
pub mod entry;

pub use discovery::{session_dir_name, sessions_dir_for_project, SessionFile, SessionIndex};
pub use entry::{Entry, EntryKind, SessionHeader, SessionTree, TreeNode};
