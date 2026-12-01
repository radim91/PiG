//! Tool-permission policy.
//!
//! Pi has no built-in tool-approval system; approval only happens because PiG's
//! bundled extension hooks `tool_call` and consults this policy (AGENTS.md §
//! Permissions). The extension is the enforcement point — this module is the
//! policy model that PiG edits and hands to it.
//!
//! Granularity: a tool name plus an optional glob matched against one field of
//! the tool's input. Rules are evaluated in list order, first match wins; no
//! match falls through to the project `default`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What to do with a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Allow,
    Deny,
}

/// The fallback when no rule matches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultPolicy {
    /// Raise a dialog. The safe default: PiG never grants a tool call the user
    /// has not seen unless policy says so explicitly.
    #[default]
    Ask,
    /// Allow anything in this project without asking.
    AllowProject,
    /// Refuse anything not explicitly allowed by a rule.
    Deny,
}

impl DefaultPolicy {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ask" => Some(DefaultPolicy::Ask),
            "allow_project" => Some(DefaultPolicy::AllowProject),
            "deny" => Some(DefaultPolicy::Deny),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DefaultPolicy::Ask => "ask",
            DefaultPolicy::AllowProject => "allow_project",
            DefaultPolicy::Deny => "deny",
        }
    }
}

/// How long a decision made in a live dialog lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionLifetime {
    /// This single call only. Never persisted.
    Once,
    /// In-memory for the lifetime of the project's child process.
    Session,
    /// Persisted as a rule in `projects.toml`.
    Project,
}

/// One policy rule.
///
/// - No `pattern`: matches any input for `tool`.
/// - No `tool` and no `pattern`: matches any call at all ("allow everything").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    pub verdict: Verdict,
}

impl Rule {
    pub fn allow_all() -> Self {
        Self {
            tool: None,
            pattern: None,
            verdict: Verdict::Allow,
        }
    }

    pub fn allow(tool: impl Into<String>, pattern: Option<String>) -> Self {
        Self {
            tool: Some(tool.into()),
            pattern,
            verdict: Verdict::Allow,
        }
    }

    pub fn deny(tool: impl Into<String>, pattern: Option<String>) -> Self {
        Self {
            tool: Some(tool.into()),
            pattern,
            verdict: Verdict::Deny,
        }
    }

    fn matches(&self, tool_name: &str, input: &Value) -> bool {
        if let Some(t) = &self.tool {
            if t != tool_name {
                return false;
            }
        }
        match &self.pattern {
            None => true,
            Some(pattern) => match subject_for(tool_name, input) {
                Some(subject) => glob_match(pattern, &subject),
                // A pattern that has nothing to match against cannot match.
                None => false,
            },
        }
    }
}

/// A project's permission policy.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PermissionPolicy {
    /// Absent inherits `config.toml`'s `[defaults] permission_policy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<DefaultPolicy>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
}

/// The outcome of evaluating a policy against one tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
    /// Policy does not resolve this call: raise a dialog.
    Ask,
}

impl PermissionPolicy {
    /// Evaluate `tool_name` + `input`, falling back to `inherited` when this
    /// policy sets no `default`.
    pub fn evaluate(&self, tool_name: &str, input: &Value, inherited: DefaultPolicy) -> Decision {
        for rule in &self.rules {
            if rule.matches(tool_name, input) {
                return match rule.verdict {
                    Verdict::Allow => Decision::Allow,
                    Verdict::Deny => Decision::Deny,
                };
            }
        }
        match self.default.unwrap_or(inherited) {
            DefaultPolicy::Ask => Decision::Ask,
            DefaultPolicy::AllowProject => Decision::Allow,
            DefaultPolicy::Deny => Decision::Deny,
        }
    }

    /// Add a rule from a user's dialog answer. Later rules lose to earlier ones,
    /// so a new decision is prepended to take effect immediately.
    pub fn prepend_rule(&mut self, rule: Rule) {
        self.rules.insert(0, rule);
    }

    pub fn is_empty(&self) -> bool {
        self.default.is_none() && self.rules.is_empty()
    }
}

/// The input field a pattern is matched against, per tool.
///
/// `bash` matches on the command line; file tools match on the path. Anything
/// else falls back to the first string field among the common names, so a rule
/// on an unknown tool still has defined behaviour.
pub fn subject_for(tool_name: &str, input: &Value) -> Option<String> {
    let field = match tool_name {
        "bash" => "command",
        "read" | "write" | "edit" => "path",
        _ => {
            return ["command", "path", "file", "url", "pattern"]
                .iter()
                .find_map(|k| input.get(*k).and_then(Value::as_str))
                .map(str::to_owned)
        }
    };
    input.get(field).and_then(Value::as_str).map(str::to_owned)
}

/// Glob matching for policy patterns.
///
/// Supports `*` (any run of characters, including `/`, so `src/**` and `git *`
/// both behave as users expect), `**` (identical to `*`), and `?`. Matching is
/// anchored at both ends.
pub fn glob_match(pattern: &str, subject: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = subject.chars().collect();

    // Iterative backtracking: linear in the common case, no recursion depth risk.
    let (mut pi, mut si) = (0usize, 0usize);
    let (mut star_p, mut star_s) = (None, 0usize);

    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            // Collapse a run of '*' so '**' behaves like '*'.
            while pi < p.len() && p[pi] == '*' {
                pi += 1;
            }
            star_p = Some(pi);
            star_s = si;
        } else if let Some(sp) = star_p {
            star_s += 1;
            pi = sp;
            si = star_s;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash(cmd: &str) -> Value {
        json!({ "command": cmd })
    }

    #[test]
    fn glob_basics() {
        assert!(glob_match("git *", "git status"));
        assert!(!glob_match("git *", "gitk"));
        assert!(glob_match("src/**", "src/a/b/c.rs"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("rm -rf *", "rm -rf /tmp/x"));
        assert!(!glob_match("rm -rf *", "rm -r /tmp/x"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "ac"));
        assert!(glob_match("exact", "exact"));
        assert!(!glob_match("exact", "exact "));
    }

    #[test]
    fn glob_is_anchored_at_both_ends() {
        assert!(!glob_match("status", "git status"));
        assert!(glob_match("*status", "git status"));
    }

    #[test]
    fn glob_backtracks_correctly() {
        assert!(glob_match("*a*b", "xxaxxb"));
        assert!(!glob_match("*a*b", "xxaxx"));
    }

    #[test]
    fn first_matching_rule_wins() {
        let policy = PermissionPolicy {
            default: Some(DefaultPolicy::Ask),
            rules: vec![
                Rule::allow("bash", Some("git *".into())),
                Rule::deny("bash", Some("git push*".into())),
            ],
        };
        // The allow comes first in list order, so it wins even though a later
        // deny also matches.
        assert_eq!(
            policy.evaluate("bash", &bash("git push origin main"), DefaultPolicy::Ask),
            Decision::Allow
        );
    }

    #[test]
    fn deny_rule_before_allow_blocks() {
        let policy = PermissionPolicy {
            default: Some(DefaultPolicy::Ask),
            rules: vec![
                Rule::deny("bash", Some("rm -rf *".into())),
                Rule::allow("bash", None),
            ],
        };
        assert_eq!(
            policy.evaluate("bash", &bash("rm -rf /"), DefaultPolicy::Ask),
            Decision::Deny
        );
        assert_eq!(
            policy.evaluate("bash", &bash("ls"), DefaultPolicy::Ask),
            Decision::Allow
        );
    }

    #[test]
    fn rule_without_pattern_matches_any_input_for_that_tool() {
        let policy = PermissionPolicy {
            default: Some(DefaultPolicy::Ask),
            rules: vec![Rule::allow("read", None)],
        };
        assert_eq!(
            policy.evaluate("read", &json!({"path":"/etc/passwd"}), DefaultPolicy::Ask),
            Decision::Allow
        );
        assert_eq!(
            policy.evaluate("write", &json!({"path":"/etc/passwd"}), DefaultPolicy::Ask),
            Decision::Ask
        );
    }

    #[test]
    fn catch_all_rule_matches_every_call() {
        let policy = PermissionPolicy {
            default: Some(DefaultPolicy::Deny),
            rules: vec![Rule::allow_all()],
        };
        assert_eq!(
            policy.evaluate("anything", &json!({}), DefaultPolicy::Deny),
            Decision::Allow
        );
    }

    #[test]
    fn default_is_inherited_when_unset() {
        let policy = PermissionPolicy::default();
        assert_eq!(
            policy.evaluate("bash", &bash("ls"), DefaultPolicy::AllowProject),
            Decision::Allow
        );
        assert_eq!(
            policy.evaluate("bash", &bash("ls"), DefaultPolicy::Deny),
            Decision::Deny
        );
        assert_eq!(
            policy.evaluate("bash", &bash("ls"), DefaultPolicy::Ask),
            Decision::Ask
        );
    }

    #[test]
    fn project_default_overrides_inherited() {
        let policy = PermissionPolicy {
            default: Some(DefaultPolicy::Deny),
            rules: vec![],
        };
        assert_eq!(
            policy.evaluate("bash", &bash("ls"), DefaultPolicy::AllowProject),
            Decision::Deny
        );
    }

    #[test]
    fn path_tools_match_on_path_field() {
        let policy = PermissionPolicy {
            default: Some(DefaultPolicy::Ask),
            rules: vec![Rule::allow("edit", Some("src/**".into()))],
        };
        assert_eq!(
            policy.evaluate("edit", &json!({"path":"src/ui/app.rs"}), DefaultPolicy::Ask),
            Decision::Allow
        );
        assert_eq!(
            policy.evaluate("edit", &json!({"path":"Cargo.toml"}), DefaultPolicy::Ask),
            Decision::Ask
        );
    }

    #[test]
    fn pattern_with_no_matchable_field_does_not_match() {
        let policy = PermissionPolicy {
            default: Some(DefaultPolicy::Ask),
            rules: vec![Rule::allow("bash", Some("*".into()))],
        };
        // No `command` field at all: the rule cannot match, so we fall through.
        assert_eq!(
            policy.evaluate("bash", &json!({}), DefaultPolicy::Ask),
            Decision::Ask
        );
    }

    #[test]
    fn unknown_tool_falls_back_to_common_fields() {
        assert_eq!(
            subject_for("some_tool", &json!({"url":"https://x"})).as_deref(),
            Some("https://x")
        );
        assert_eq!(subject_for("some_tool", &json!({"n": 1})), None);
    }

    #[test]
    fn prepend_rule_takes_precedence() {
        let mut policy = PermissionPolicy {
            default: Some(DefaultPolicy::Ask),
            rules: vec![Rule::deny("bash", None)],
        };
        policy.prepend_rule(Rule::allow("bash", Some("ls*".into())));
        assert_eq!(
            policy.evaluate("bash", &bash("ls -la"), DefaultPolicy::Ask),
            Decision::Allow
        );
        assert_eq!(
            policy.evaluate("bash", &bash("rm x"), DefaultPolicy::Ask),
            Decision::Deny
        );
    }

    #[test]
    fn serializes_to_documented_toml_shape() {
        let policy = PermissionPolicy {
            default: Some(DefaultPolicy::Ask),
            rules: vec![
                Rule::allow("bash", Some("git *".into())),
                Rule::deny("bash", Some("rm -rf *".into())),
                Rule::allow_all(),
            ],
        };
        let toml_text = toml::to_string_pretty(&policy).unwrap();
        assert!(toml_text.contains("default = \"ask\""), "{toml_text}");
        assert!(toml_text.contains("[[rules]]"), "{toml_text}");
        let back: PermissionPolicy = toml::from_str(&toml_text).unwrap();
        assert_eq!(back, policy);
    }

    #[test]
    fn default_policy_string_round_trip() {
        for s in ["ask", "allow_project", "deny"] {
            assert_eq!(DefaultPolicy::parse(s).unwrap().as_str(), s);
        }
        assert!(DefaultPolicy::parse("nonsense").is_none());
    }
}
