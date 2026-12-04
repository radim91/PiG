//! Git integration.
//!
//! Driven through the `git` binary rather than a library. `git2`/`gix` would
//! be a large dependency for what is a handful of commands, and — more to the
//! point — the user's credentials, SSH agent, signing keys, hooks and
//! `includeIf` configuration are all things the real `git` already honours
//! and a library would have to be taught one at a time.
//!
//! The parsing is kept GTK-free and testable against recorded output.

pub mod run;
pub mod status;
