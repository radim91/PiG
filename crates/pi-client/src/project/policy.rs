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

    /// Short label for the composer's permission control.
    pub fn label(self) -> &'static str {
        match self {
            DefaultPolicy::Ask => "Ask",
            DefaultPolicy::AllowProject => "Auto",
            DefaultPolicy::Deny => "Deny",
        }
    }

    /// What the mode does, for a tooltip or a menu subtitle.
    pub fn description(self) -> &'static str {
        match self {
            DefaultPolicy::Ask => "Ask before each tool call",
            DefaultPolicy::AllowProject => "Run tool calls without asking",
            DefaultPolicy::Deny => "Refuse tool calls not allowed by a rule",
        }
    }

    /// Every mode, in the order the control offers them.
    pub const ALL: [DefaultPolicy; 3] = [
        DefaultPolicy::Ask,
        DefaultPolicy::AllowProject,
        DefaultPolicy::Deny,
    ];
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

/// The policy document PiG writes for the bundled extension to read.
///
/// The extension is the enforcement point and must be able to decide without
/// depending on PiG's GTK process being responsive, so the effective policy is
/// written to a file whose path is handed to the child at spawn time (see
/// `PIG_POLICY_FILE`). PiG's UI is a policy editor and dialog renderer; this
/// file is the contract between them.
///
/// JSON rather than TOML: the extension is TypeScript and can parse JSON with
/// no dependency, whereas TOML would need one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyDocument {
    /// Schema version, so a newer PiG can change the contract safely.
    pub version: u32,
    /// Effective default after `config.toml` / `projects.toml` inheritance is
    /// resolved, so the extension never has to know about inheritance.
    pub default: DefaultPolicy,
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// Tools PiG considers read-only. Sent explicitly rather than hardcoded in
    /// the extension so both sides always agree.
    #[serde(default)]
    pub read_only_tools: Vec<String>,
}

/// Schema version of the policy document written for the extension.
pub const POLICY_DOCUMENT_VERSION: u32 = 1;

impl PolicyDocument {
    /// Build the document for a resolved policy.
    pub fn new(policy: &PermissionPolicy, inherited: DefaultPolicy) -> Self {
        Self {
            version: POLICY_DOCUMENT_VERSION,
            default: policy.default.unwrap_or(inherited),
            rules: policy.rules.clone(),
            read_only_tools: READ_ONLY_TOOLS.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// Write atomically, so the extension never reads a half-written file.
    pub fn write(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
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

/// Tools PiG treats as read-only, and therefore safe to run without asking.
///
/// Why this list exists: AGENTS.md's permission design leans on MCP tool
/// annotations (`readOnlyHint` / `destructiveHint` / `openWorldHint`) to decide
/// what needs approval. Measured against pi 1.6.1, **no built-in tool declares
/// any annotations** — `pi.getAllTools()` reports `annotations: null` for every
/// one of `read`, `bash`, `edit`, `write`, `grep`, `find`, `ls`, `codemode`, …
///
/// Per the documented MCP defaults, a missing hint means "not read-only, may be
/// destructive", so the annotation-only heuristic classifies *every* built-in
/// as needing approval — including `read` and `ls`. That would make PiG
/// unusable, prompting several times per turn for plainly safe calls.
///
/// So built-ins are classified here by name, and annotations are consulted only
/// for tools that actually declare them (MCP servers do, per their server's
/// declaration). A tool that is neither in this list nor annotated is treated
/// as needing approval — unknown means ask, never assume safe.
pub const READ_ONLY_TOOLS: &[&str] = &["read", "grep", "find", "ls", "list_peers"];

/// MCP-style annotations a tool may declare. All fields are optional because a
/// tool may declare none (every pi built-in does exactly that).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

/// Whether a call needs user approval before running, ignoring stored policy.
///
/// Order matters: an explicit `readOnlyHint` from a tool that declares its
/// annotations wins, because that tool knows itself better than our name list.
/// Otherwise a known-safe built-in is allowed, and anything else is confirmed.
///
/// The annotation branch is not dead code despite built-ins declaring nothing:
/// **MCP tools do carry real annotations** (measured — see
/// `docs/mcp-feasibility.md`, where `mcp__everything__echo` reports
/// `readOnlyHint: true`). MCP is precisely the case where PiG cannot know a
/// tool by name, so the hints are the only signal available there.
pub fn needs_approval(tool_name: &str, annotations: Option<&ToolAnnotations>) -> bool {
    if let Some(a) = annotations {
        if a.read_only_hint == Some(true) {
            return false;
        }
        if a.destructive_hint == Some(true) {
            return true;
        }
    }

    if READ_ONLY_TOOLS.contains(&tool_name) {
        return false;
    }

    // Unknown and unannotated: ask. Never assume a tool is safe.
    true
}

/// The input field a pattern is matched against, per tool.
///
/// `bash` matches on the command line; file tools match on the path. Anything
/// else falls back to the first string field among the common names, so a rule
/// on an unknown tool still has defined behaviour.
pub fn subject_for(tool_name: &str, input: &Value) -> Option<String> {
    let field = match tool_name {
        // Kept in sync with `subjectFor` in `extension/pig-permissions.ts`:
        // a rule PiG stores must match identically on the enforcing side.
        "bash" | "powershell" => "command",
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

/// Escape glob metacharacters so a literal string matches only itself.
///
/// Used when a user's "allow for project" decision is stored as a rule: the
/// command they approved must not widen into a wildcard. `\` escapes the next
/// character in [`glob_match`].
pub fn glob_escape(literal: &str) -> String {
    let mut out = String::with_capacity(literal.len());
    for c in literal.chars() {
        if matches!(c, '*' | '?' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Glob matching for policy patterns.
///
/// Supports `*` (any run of characters, including `/`, so `src/**` and `git *`
/// both behave as users expect), `**` (identical to `*`), `?`, and `\` to
/// escape any of them. Matching is anchored at both ends.
pub fn glob_match(pattern: &str, subject: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = subject.chars().collect();

    // Iterative backtracking: linear in the common case, no recursion depth risk.
    let (mut pi, mut si) = (0usize, 0usize);
    let (mut star_p, mut star_s) = (None, 0usize);

    while si < s.len() {
        // `\x` matches a literal x, so an escaped metacharacter never wildcards.
        if pi + 1 < p.len() && p[pi] == '\\' && p[pi + 1] == s[si] {
            pi += 2;
            si += 1;
        } else if pi < p.len() && p[pi] != '\\' && (p[pi] == '?' || p[pi] == s[si]) {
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

    #[test]
    fn every_mode_round_trips_through_its_wire_name() {
        // The composer writes `as_str` into the policy document and the
        // extension parses it back; a mismatch would silently fall back to
        // `ask` and make the Auto mode look broken.
        for mode in DefaultPolicy::ALL {
            assert_eq!(DefaultPolicy::parse(mode.as_str()), Some(mode));
        }
    }

    #[test]
    fn every_mode_is_labelled() {
        for mode in DefaultPolicy::ALL {
            assert!(!mode.label().is_empty());
            assert!(!mode.description().is_empty());
        }
        // The one people will look for by name.
        assert_eq!(DefaultPolicy::AllowProject.label(), "Auto");
    }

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
    fn escaped_metacharacters_match_literally() {
        // A stored "allow for project" decision must match only what the user
        // actually approved.
        let pattern = glob_escape("rm -rf *");
        assert!(glob_match(&pattern, "rm -rf *"));
        assert!(!glob_match(&pattern, "rm -rf /home/user"));

        let q = glob_escape("what?");
        assert!(glob_match(&q, "what?"));
        assert!(!glob_match(&q, "whats"));

        let backslash = glob_escape(r"C:\tmp");
        assert!(glob_match(&backslash, r"C:\tmp"));
    }

    #[test]
    fn escaping_leaves_ordinary_text_untouched() {
        assert_eq!(glob_escape("git status"), "git status");
        assert!(glob_match(&glob_escape("git status"), "git status"));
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
    fn shell_tools_match_on_the_command_field() {
        // Both shells must behave the same, or a stored powershell rule would
        // never match on the enforcing side.
        for tool in ["bash", "powershell"] {
            assert_eq!(
                subject_for(tool, &json!({"command": "echo hi"})).as_deref(),
                Some("echo hi"),
                "{tool}"
            );
        }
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

    /// Regression guard for the measured reality that pi's built-ins declare no
    /// annotations: a name-blind heuristic would prompt for `read` and `ls`.
    #[test]
    fn unannotated_read_only_builtins_do_not_need_approval() {
        for tool in ["read", "grep", "find", "ls"] {
            assert!(
                !needs_approval(tool, None),
                "{tool} must not require approval"
            );
        }
    }

    #[test]
    fn unannotated_mutating_builtins_need_approval() {
        for tool in ["bash", "edit", "write", "codemode", "powershell"] {
            assert!(needs_approval(tool, None), "{tool} must require approval");
        }
    }

    #[test]
    fn unknown_unannotated_tool_needs_approval() {
        // Unknown means ask: never assume a tool PiG has not heard of is safe.
        assert!(needs_approval("some_mcp_tool", None));
    }

    #[test]
    fn explicit_read_only_hint_overrides_the_name_list() {
        let read_only = ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        };
        // An MCP tool that declares itself read-only is trusted over the name.
        assert!(!needs_approval("some_mcp_tool", Some(&read_only)));
        assert!(!needs_approval("bash", Some(&read_only)));
    }

    #[test]
    fn destructive_hint_forces_approval() {
        let destructive = ToolAnnotations {
            destructive_hint: Some(true),
            ..Default::default()
        };
        // Even a normally safe name must be confirmed if it says it destroys.
        assert!(needs_approval("read", Some(&destructive)));
    }

    #[test]
    fn annotations_decode_from_camel_case_wire_form() {
        let a: ToolAnnotations = serde_json::from_value(json!({
            "readOnlyHint": true,
            "destructiveHint": false,
            "openWorldHint": true
        }))
        .unwrap();
        assert_eq!(a.read_only_hint, Some(true));
        assert_eq!(a.destructive_hint, Some(false));
        assert_eq!(a.open_world_hint, Some(true));
        assert_eq!(a.idempotent_hint, None);
    }

    #[test]
    fn default_policy_string_round_trip() {
        for s in ["ask", "allow_project", "deny"] {
            assert_eq!(DefaultPolicy::parse(s).unwrap().as_str(), s);
        }
        assert!(DefaultPolicy::parse("nonsense").is_none());
    }
}
