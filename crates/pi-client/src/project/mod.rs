//! Projects: the registry, permission policy, and per-project child lifecycle.

pub mod accent;
pub mod connection;
pub mod mcp;
pub mod permission_request;
pub mod policy;
pub mod providers;
pub mod registry;
pub mod trust;
pub mod version;

pub use accent::Accent;
pub use connection::{ConnectionState, DeadReason, ErrorEvent, Severity};
pub use mcp::{McpConfig, McpServer, ServerConfig, ServerState};
pub use permission_request::{choice, PermissionDecision, PermissionRequest, PERMISSION_MARKER};
pub use policy::{
    glob_escape, glob_match, needs_approval, Decision, DecisionLifetime, DefaultPolicy,
    PermissionPolicy, PolicyDocument, Rule, ToolAnnotations, Verdict, READ_ONLY_TOOLS,
};
pub use providers::{ModelEntry, NewProvider, Provider, ProviderError};
pub use registry::{Project, ProjectRegistry, RegistryError};
pub use trust::{ProtectedResources, TrustDecision, TrustStore};
pub use version::{Support as PiSupport, Version as PiVersion};
