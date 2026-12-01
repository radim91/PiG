//! Projects: the registry, permission policy, and per-project child lifecycle.

pub mod connection;
pub mod policy;
pub mod registry;

pub use connection::{ConnectionState, DeadReason, ErrorEvent, Severity};
pub use policy::{glob_match, Decision, DefaultPolicy, PermissionPolicy, Rule, Verdict};
pub use registry::{Project, ProjectRegistry, RegistryError};
