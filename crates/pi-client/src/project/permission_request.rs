//! The permission-dialog wire contract.
//!
//! The RPC protocol has no structured permission message: an extension can only
//! raise a generic `select` / `confirm` whose `title` and `message` are free
//! text (`docs/pi-rpc/rpc-extension-ui.md`). So PiG's bundled extension encodes
//! the tool name and arguments into the dialog text, and PiG parses them back
//! out to render a native dialog with real context instead of a raw string.
//!
//! Both sides of that encoding live here so they cannot drift: the extension
//! emits exactly what [`PermissionRequest::encode`] describes, and the GTK side
//! calls [`PermissionRequest::parse`].
//!
//! The encoding is a JSON object on a single line, prefixed by a marker. The
//! marker lets PiG distinguish *its own* permission dialogs from any other
//! extension's `select` call, which must still be rendered as a plain dialog
//! rather than mis-parsed as a permission request.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Marks a dialog raised by PiG's bundled permission extension.
pub const PERMISSION_MARKER: &str = "pig-permission:";

/// Dialog option strings. These are the literal choices offered to the user and
/// returned verbatim in `extension_ui_response.value`.
pub mod choice {
    pub const ALLOW_ONCE: &str = "Allow once";
    pub const ALLOW_SESSION: &str = "Allow for session";
    pub const ALLOW_PROJECT: &str = "Allow for project";
    pub const DENY: &str = "Deny";

    /// The options PiG's extension offers, in display order.
    pub const ALL: &[&str] = &[ALLOW_ONCE, ALLOW_SESSION, ALLOW_PROJECT, DENY];
}

/// A tool call awaiting the user's decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    pub tool_name: String,
    /// The tool's arguments, verbatim.
    #[serde(default)]
    pub input: Value,
    /// The value a pattern rule would match against (command line, path, …),
    /// precomputed by the extension so the dialog can offer a sensible
    /// "always allow this kind of call" option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

impl PermissionRequest {
    pub fn new(tool_name: impl Into<String>, input: Value) -> Self {
        let tool_name = tool_name.into();
        let subject = super::policy::subject_for(&tool_name, &input);
        Self {
            tool_name,
            input,
            subject,
        }
    }

    /// Encode for the dialog `title`. Single line, marker-prefixed.
    pub fn encode(&self) -> String {
        format!(
            "{PERMISSION_MARKER}{}",
            serde_json::to_string(self).unwrap_or_default()
        )
    }

    /// Parse a dialog title back into a request.
    ///
    /// Returns `None` for any dialog that is not one of ours, so other
    /// extensions' dialogs fall through to generic rendering.
    pub fn parse(title: &str) -> Option<Self> {
        let payload = title.trim().strip_prefix(PERMISSION_MARKER)?;
        serde_json::from_str(payload).ok()
    }

    /// A one-line human summary, for the dialog heading.
    pub fn summary(&self) -> String {
        match &self.subject {
            Some(s) if !s.is_empty() => format!("{} · {}", self.tool_name, truncate(s, 80)),
            _ => self.tool_name.clone(),
        }
    }

    /// Pretty-printed arguments for the dialog body.
    pub fn pretty_input(&self) -> String {
        serde_json::to_string_pretty(&self.input).unwrap_or_else(|_| self.input.to_string())
    }
}

/// What the user chose in a permission dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionDecision {
    pub allow: bool,
    pub lifetime: super::policy::DecisionLifetime,
}

impl PermissionDecision {
    /// Interpret an `extension_ui_response` value.
    ///
    /// A cancelled dialog (`None`) denies: refusing to answer must never be
    /// read as consent.
    pub fn from_choice(value: Option<&str>) -> Self {
        use super::policy::DecisionLifetime;
        match value {
            Some(choice::ALLOW_ONCE) => Self {
                allow: true,
                lifetime: DecisionLifetime::Once,
            },
            Some(choice::ALLOW_SESSION) => Self {
                allow: true,
                lifetime: DecisionLifetime::Session,
            },
            Some(choice::ALLOW_PROJECT) => Self {
                allow: true,
                lifetime: DecisionLifetime::Project,
            },
            // Deny, an unrecognized string, or a dismissed dialog.
            _ => Self {
                allow: false,
                lifetime: DecisionLifetime::Once,
            },
        }
    }

    /// Whether this decision should be written to `projects.toml`.
    pub fn persists(&self) -> bool {
        matches!(self.lifetime, super::policy::DecisionLifetime::Project)
    }

    /// The rule this decision adds, if any.
    ///
    /// A persisted allow becomes a rule scoped to the same subject the user saw,
    /// so "allow for project" does not silently widen to every call of that
    /// tool.
    pub fn to_rule(&self, request: &PermissionRequest) -> Option<super::policy::Rule> {
        use super::policy::{DecisionLifetime, Rule};
        if !matches!(self.lifetime, DecisionLifetime::Project) {
            return None;
        }
        let pattern = request.subject.as_deref().map(super::policy::glob_escape);
        Some(if self.allow {
            Rule::allow(request.tool_name.clone(), pattern)
        } else {
            Rule::deny(request.tool_name.clone(), pattern)
        })
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}…")
}

#[cfg(test)]
mod tests {
    use super::super::policy::{DecisionLifetime, Verdict};
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_through_the_dialog_title() {
        let req = PermissionRequest::new("bash", json!({"command": "rm -rf /tmp/x"}));
        let encoded = req.encode();
        assert!(encoded.starts_with(PERMISSION_MARKER));
        assert!(!encoded.contains('\n'), "title must stay single-line");

        let parsed = PermissionRequest::parse(&encoded).expect("round trip");
        assert_eq!(parsed, req);
        assert_eq!(parsed.subject.as_deref(), Some("rm -rf /tmp/x"));
    }

    #[test]
    fn other_extensions_dialogs_are_not_mistaken_for_permissions() {
        assert!(PermissionRequest::parse("Allow dangerous command?").is_none());
        assert!(PermissionRequest::parse("").is_none());
        // Marker present but payload is not a request.
        assert!(PermissionRequest::parse(&format!("{PERMISSION_MARKER}not json")).is_none());
    }

    #[test]
    fn payload_survives_awkward_content() {
        // Newlines, quotes and unicode separators inside arguments must not
        // break the single-line encoding.
        let req = PermissionRequest::new("bash", json!({"command": "echo \"a\nb\" \u{2028} 'c'"}));
        let encoded = req.encode();
        assert!(!encoded.contains('\n'));
        assert_eq!(PermissionRequest::parse(&encoded).unwrap(), req);
    }

    #[test]
    fn summary_includes_the_subject() {
        let req = PermissionRequest::new("bash", json!({"command": "git status"}));
        assert_eq!(req.summary(), "bash · git status");

        let bare = PermissionRequest::new("some_tool", json!({}));
        assert_eq!(bare.summary(), "some_tool");
    }

    #[test]
    fn long_subjects_are_truncated_in_the_summary() {
        let req = PermissionRequest::new("bash", json!({ "command": "x".repeat(200) }));
        let summary = req.summary();
        assert!(summary.ends_with('…'));
        assert!(summary.chars().count() < 100);
    }

    #[test]
    fn choices_map_to_lifetimes() {
        let once = PermissionDecision::from_choice(Some(choice::ALLOW_ONCE));
        assert!(once.allow);
        assert_eq!(once.lifetime, DecisionLifetime::Once);
        assert!(!once.persists());

        let session = PermissionDecision::from_choice(Some(choice::ALLOW_SESSION));
        assert!(session.allow);
        assert_eq!(session.lifetime, DecisionLifetime::Session);
        assert!(!session.persists());

        let project = PermissionDecision::from_choice(Some(choice::ALLOW_PROJECT));
        assert!(project.allow);
        assert!(project.persists());

        let deny = PermissionDecision::from_choice(Some(choice::DENY));
        assert!(!deny.allow);
    }

    /// Refusing to answer must never be read as consent.
    #[test]
    fn dismissed_dialog_denies() {
        let cancelled = PermissionDecision::from_choice(None);
        assert!(!cancelled.allow);
        assert!(!cancelled.persists());

        let garbage = PermissionDecision::from_choice(Some("something else"));
        assert!(!garbage.allow);
    }

    #[test]
    fn project_decision_becomes_a_subject_scoped_rule() {
        let req = PermissionRequest::new("bash", json!({"command": "git status"}));
        let rule = PermissionDecision::from_choice(Some(choice::ALLOW_PROJECT))
            .to_rule(&req)
            .expect("project decisions produce a rule");
        assert_eq!(rule.tool.as_deref(), Some("bash"));
        // No metacharacters to escape, so the pattern is the literal command.
        assert_eq!(rule.pattern.as_deref(), Some("git status"));
        assert_eq!(rule.verdict, Verdict::Allow);
    }

    #[test]
    fn transient_decisions_produce_no_rule() {
        let req = PermissionRequest::new("bash", json!({"command": "ls"}));
        for c in [choice::ALLOW_ONCE, choice::ALLOW_SESSION] {
            assert!(
                PermissionDecision::from_choice(Some(c))
                    .to_rule(&req)
                    .is_none(),
                "{c} must not be persisted"
            );
        }
    }

    /// "Allow for project" on a command containing `*` must not widen into a
    /// wildcard that permits unrelated calls.
    #[test]
    fn stored_patterns_escape_glob_metacharacters() {
        use super::super::policy::{DefaultPolicy, PermissionPolicy};

        let req = PermissionRequest::new("bash", json!({"command": "rm -rf *"}));
        let rule = PermissionDecision::from_choice(Some(choice::ALLOW_PROJECT))
            .to_rule(&req)
            .unwrap();

        let policy = PermissionPolicy {
            default: Some(DefaultPolicy::Ask),
            rules: vec![rule],
        };

        // The exact command the user approved is allowed…
        assert_eq!(
            policy.evaluate("bash", &json!({"command": "rm -rf *"}), DefaultPolicy::Ask),
            super::super::policy::Decision::Allow
        );
        // …but it must not have become a wildcard for every rm -rf.
        assert_eq!(
            policy.evaluate(
                "bash",
                &json!({"command": "rm -rf /home/user"}),
                DefaultPolicy::Ask
            ),
            super::super::policy::Decision::Ask
        );
    }

    #[test]
    fn deny_for_project_is_also_persisted() {
        let req = PermissionRequest::new("write", json!({"path": "/etc/passwd"}));
        let decision = PermissionDecision {
            allow: false,
            lifetime: DecisionLifetime::Project,
        };
        let rule = decision.to_rule(&req).unwrap();
        assert_eq!(rule.verdict, Verdict::Deny);
        assert_eq!(rule.pattern.as_deref(), Some("/etc/passwd"));
    }
}
