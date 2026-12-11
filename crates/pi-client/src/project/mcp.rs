//! MCP server configuration and live state.
//!
//! What is reachable over RPC was measured rather than assumed; see
//! `docs/mcp-feasibility.md`. In short:
//!
//! - There is **no** structured command for listing servers. `/mcp` is
//!   reachable through `prompt`, but answers with a fire-and-forget `notify`
//!   holding one human-readable line per server.
//! - `login`, `logout` and `reconnect` work as `/mcp <verb> <server>`. Enabling,
//!   disabling and exposure changes are TUI-only.
//!
//! So the server *list* comes from the documented `mcp.json` files, which are
//! stable standard-format JSON, and live state is overlaid by parsing the
//! notify text. A line PiG cannot parse yields [`ServerState::Unknown`] rather
//! than an error: the config is the source of truth, the prose is a bonus.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One entry in an `mcp.json` file.
///
/// Only the fields PiG displays are typed. Unknown fields are **not** preserved
/// by this struct, so it must never be used to write a config back — see
/// [`set_enabled`], which edits the raw JSON for exactly that reason.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfig {
    /// Stdio servers. Mutually exclusive with `url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// HTTP servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Absent means enabled: `enabled: false` keeps an entry without
    /// connecting to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl ServerConfig {
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// How the server is reached, for display.
    pub fn transport(&self) -> String {
        if let Some(url) = &self.url {
            return url.clone();
        }
        match &self.command {
            Some(command) if self.args.is_empty() => command.clone(),
            Some(command) => format!("{command} {}", self.args.join(" ")),
            // An entry with neither only overrides `enabled`/exposure of a
            // user-level server with the same name.
            None => "(override)".to_string(),
        }
    }
}

/// The `mcp.json` document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpConfig {
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, ServerConfig>,
}

/// Where a server was configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigScope {
    /// `~/.pi/agent/mcp.json`.
    User,
    /// `<project>/.pi/mcp.json`, read only after project trust is granted.
    Project,
}

/// Live state of a server, parsed from `/mcp`'s output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerState {
    Connected {
        tools: usize,
    },
    Disabled,
    Failed {
        error: String,
    },
    /// Needs sign-in before it will connect.
    NeedsAuth,
    /// No line for this server, or a line PiG could not parse.
    Unknown,
}

impl ServerState {
    /// What the row should say, given whether `mcp.json` enables the server.
    ///
    /// `label` alone answers only half the question. A server switched off in
    /// `mcp.json` is never started, so pi reports it as `disabled` — and a
    /// server that is on but broken, or on and not yet contacted, can print
    /// words that read much the same. All three then showed as "Disabled"
    /// beside a switch, which is exactly the state a user cannot tell apart
    /// from "on but not working": reported by one, answered only by reading
    /// the log.
    ///
    /// So the *configured* flag leads, since it is the thing the switch
    /// controls and the thing the user can change, and the live state is
    /// added only when it says something the flag does not.
    pub fn describe(&self, enabled: bool) -> String {
        if !enabled {
            // Deliberately names the file: this is a decision someone made,
            // possibly from the Pi terminal, and the row should say where it
            // is written rather than only that it happened.
            return "Off in mcp.json \u{2014} not started".to_string();
        }
        match self {
            ServerState::Connected { .. } => self.label(),
            ServerState::Disabled => {
                // On in the file, off in the running child: the flag is read
                // at startup, so this is the gap before a restart.
                "On \u{2014} not in this session yet".to_string()
            }
            // The reason, not just the fact: "Failed" alone sends the reader
            // to a log to learn what every other part of this panel could
            // have told them.
            ServerState::Failed { error } if !error.trim().is_empty() => {
                format!("Failed \u{2014} {}", error.trim())
            }
            ServerState::Failed { .. } => "Failed".to_string(),
            ServerState::NeedsAuth => "On \u{2014} sign-in required".to_string(),
            ServerState::Unknown => "On \u{2014} state unknown".to_string(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            ServerState::Connected { tools } => {
                format!(
                    "Connected · {tools} tool{}",
                    if *tools == 1 { "" } else { "s" }
                )
            }
            ServerState::Disabled => "Disabled".into(),
            ServerState::Failed { .. } => "Failed".into(),
            ServerState::NeedsAuth => "Sign-in required".into(),
            ServerState::Unknown => "Unknown".into(),
        }
    }

    /// Whether offering Reconnect makes sense. Those are the only actions RPC
    /// exposes, so a disabled server offers nothing.
    pub fn is_reconnectable(&self) -> bool {
        matches!(
            self,
            ServerState::Failed { .. } | ServerState::Connected { .. } | ServerState::NeedsAuth
        )
    }

    pub fn needs_attention(&self) -> bool {
        matches!(self, ServerState::Failed { .. } | ServerState::NeedsAuth)
    }
}

/// A configured server with whatever live state is known.
#[derive(Debug, Clone, PartialEq)]
pub struct McpServer {
    pub name: String,
    pub config: ServerConfig,
    pub scope: ConfigScope,
    pub state: ServerState,
}

/// Path of the user-level MCP config.
pub fn user_config_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| h.join(".pi").join("agent").join("mcp.json"))
}

/// Path of a project's MCP config.
pub fn project_config_path(project_path: &Path) -> PathBuf {
    project_path.join(".pi").join("mcp.json")
}

/// Read one `mcp.json`. A missing file is an empty config, not an error.
pub fn read_config(path: &Path) -> std::io::Result<McpConfig> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(McpConfig::default()),
        Err(e) => return Err(e),
    };
    serde_json::from_str(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Enable or disable one server in an `mcp.json`, in place.
///
/// **This is the one file outside PiG's own XDG directories that it writes**,
/// and it is deliberate: there is no RPC command to enable or disable a server
/// (`/mcp enable` answers with a usage string listing only login, logout and
/// reconnect — measured, pi 1.6.1). The `enabled` flag in `mcp.json` is the
/// mechanism pi itself reads, and the one other MCP managers use, so writing it
/// is the only way to offer the toggle at all.
///
/// Edited as a `serde_json::Value` rather than through [`McpConfig`]: that
/// struct types only the fields PiG displays, so round-tripping a real config
/// through it would silently drop `env`, `headers`, `timeout` and anything else
/// pi or another tool put there.
///
/// Written atomically (temp file + rename) so a crash mid-write cannot leave
/// the user with a truncated config and no MCP servers at all.
pub fn set_enabled(path: &Path, server: &str, enabled: bool) -> std::io::Result<()> {
    let invalid = |e: String| std::io::Error::new(std::io::ErrorKind::InvalidData, e);

    let mut doc: Value = match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| invalid(e.to_string()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(e),
    };

    let entry = doc
        .as_object_mut()
        .ok_or_else(|| invalid("mcp.json is not an object".into()))?
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| invalid("mcpServers is not an object".into()))?
        .entry(server)
        .or_insert_with(|| serde_json::json!({}));

    entry
        .as_object_mut()
        .ok_or_else(|| invalid(format!("server {server:?} is not an object")))?
        .insert("enabled".into(), Value::Bool(enabled));

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Same directory, so the rename is atomic rather than a cross-device copy.
    let temp = path.with_extension("json.pig-tmp");
    let mut text = serde_json::to_string_pretty(&doc).map_err(|e| invalid(e.to_string()))?;
    text.push('\n');
    std::fs::write(&temp, text)?;
    match std::fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&temp);
            Err(e)
        }
    }
}

/// Merge user and project configuration the way Pi does.
///
/// A project entry replaces the user-level entry of the same name. An entry
/// with neither `command` nor `url` overrides only `enabled`, keeping the rest
/// of the user-level definition.
pub fn merge(user: &McpConfig, project: &McpConfig) -> Vec<McpServer> {
    let mut servers: BTreeMap<String, McpServer> = user
        .mcp_servers
        .iter()
        .map(|(name, config)| {
            (
                name.clone(),
                McpServer {
                    name: name.clone(),
                    config: config.clone(),
                    scope: ConfigScope::User,
                    state: ServerState::Unknown,
                },
            )
        })
        .collect();

    for (name, config) in &project.mcp_servers {
        let is_override = config.command.is_none() && config.url.is_none();
        match servers.get_mut(name) {
            Some(existing) if is_override => {
                // Keep the user-level definition, take only `enabled`.
                existing.config.enabled = config.enabled;
                existing.scope = ConfigScope::Project;
            }
            _ => {
                servers.insert(
                    name.clone(),
                    McpServer {
                        name: name.clone(),
                        config: config.clone(),
                        scope: ConfigScope::Project,
                        state: ServerState::Unknown,
                    },
                );
            }
        }
    }

    servers.into_values().collect()
}

/// Parse `/mcp`'s notify text into per-server state.
///
/// Measured format (pi 1.6.1), one line per server plus optional indented
/// detail:
///
/// ```text
/// gimp: disabled (codemode)
/// everything: connected, 17 tools (codemode)
/// broken: failed (codemode)
///     spawn definitely-not-a-binary ENOENT
/// ```
///
/// This is prose that upstream may reword, so nothing load-bearing depends on
/// it: an unrecognized line simply yields no entry, leaving the server
/// [`ServerState::Unknown`].
pub fn parse_status(text: &str) -> BTreeMap<String, ServerState> {
    let mut out: BTreeMap<String, ServerState> = BTreeMap::new();
    let mut last: Option<String> = None;

    for line in text.lines() {
        // An indented line is detail for the server above it.
        if line.starts_with(char::is_whitespace) {
            let detail = line.trim();
            if detail.is_empty() {
                continue;
            }
            if let Some(name) = &last {
                if let Some(ServerState::Failed { error }) = out.get_mut(name) {
                    if error.is_empty() {
                        *error = detail.to_string();
                    }
                }
            }
            continue;
        }

        let Some((name, rest)) = line.split_once(':') else {
            // Headers like "MCP servers need attention:" have no state.
            last = None;
            continue;
        };
        let name = name.trim();
        if name.is_empty() || name.contains(' ') {
            last = None;
            continue;
        }

        // Strip the trailing "(codemode, global)" exposure note.
        let rest = rest.trim();
        let status = rest.rsplit_once('(').map_or(rest, |(head, _)| head).trim();

        let state = if status.starts_with("disabled") {
            ServerState::Disabled
        } else if status.starts_with("connected") {
            ServerState::Connected {
                tools: parse_tool_count(status),
            }
        } else if status.starts_with("failed") {
            // The reason may be on this line after "failed: ", or indented
            // below it.
            let inline = status
                .strip_prefix("failed:")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_default();
            ServerState::Failed {
                error: inline.to_string(),
            }
        } else if status.contains("sign in") || status.contains("needs authentication") {
            ServerState::NeedsAuth
        } else {
            last = None;
            continue;
        };

        out.insert(name.to_string(), state);
        last = Some(name.to_string());
    }

    out
}

/// `connected, 17 tools` → 17.
fn parse_tool_count(status: &str) -> usize {
    status
        .split(|c: char| !c.is_ascii_digit())
        .find(|s| !s.is_empty())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// Overlay parsed live state onto configured servers.
pub fn apply_status(servers: &mut [McpServer], status: &BTreeMap<String, ServerState>) {
    for server in servers {
        if let Some(state) = status.get(&server.name) {
            server.state = state.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured verbatim from a real `/mcp` over RPC, with a connected server,
    /// two disabled ones and one that failed to spawn.
    const REAL_STATUS: &str = "gimp: disabled (codemode)
chrome-devtools: disabled (codemode)
everything: connected, 17 tools (codemode)
broken: failed (codemode)
    spawn definitely-not-a-binary ENOENT";

    #[test]
    fn parses_the_measured_status_output() {
        let status = parse_status(REAL_STATUS);
        assert_eq!(status.len(), 4);
        assert_eq!(status["gimp"], ServerState::Disabled);
        assert_eq!(status["chrome-devtools"], ServerState::Disabled);
        assert_eq!(status["everything"], ServerState::Connected { tools: 17 });
        assert_eq!(
            status["broken"],
            ServerState::Failed {
                error: "spawn definitely-not-a-binary ENOENT".into()
            }
        );
    }

    /// The startup warning has a header line and an inline reason; it must not
    /// be mistaken for a server entry.
    #[test]
    fn parses_the_startup_warning_shape() {
        let status = parse_status(
            "MCP servers need attention:\n  broken: failed: spawn x ENOENT\nRun /mcp to fix.",
        );
        assert_eq!(status.len(), 0, "indented entries are detail, not servers");
    }

    #[test]
    fn inline_failure_reason_is_captured() {
        let status = parse_status("broken: failed: spawn x ENOENT (codemode)");
        assert_eq!(
            status["broken"],
            ServerState::Failed {
                error: "spawn x ENOENT".into()
            }
        );
    }

    #[test]
    fn exposure_suffix_is_stripped() {
        let status = parse_status("everything: connected, 5 tools (codemode, global)");
        assert_eq!(status["everything"], ServerState::Connected { tools: 5 });
    }

    /// Prose upstream may reword must degrade to Unknown, never to an error or
    /// a wrong state.
    #[test]
    fn unrecognized_lines_yield_no_entry() {
        let status = parse_status("weird: something we have never seen (codemode)");
        assert!(status.is_empty());
        assert!(parse_status("").is_empty());
        assert!(parse_status("no colon here").is_empty());
    }

    #[test]
    fn single_tool_reads_correctly() {
        let status = parse_status("x: connected, 1 tools (codemode)");
        assert_eq!(
            ServerState::Connected { tools: 1 }.label(),
            "Connected · 1 tool"
        );
        assert_eq!(status["x"], ServerState::Connected { tools: 1 });
    }

    #[test]
    fn only_reconnectable_states_offer_an_action() {
        assert!(ServerState::Connected { tools: 1 }.is_reconnectable());
        assert!(ServerState::Failed {
            error: String::new()
        }
        .is_reconnectable());
        assert!(ServerState::NeedsAuth.is_reconnectable());
        // Enabling is TUI-only, so a disabled server has nothing to offer.
        assert!(!ServerState::Disabled.is_reconnectable());
        assert!(!ServerState::Unknown.is_reconnectable());
    }

    #[test]
    fn failures_and_auth_need_attention() {
        assert!(ServerState::Failed {
            error: String::new()
        }
        .needs_attention());
        assert!(ServerState::NeedsAuth.needs_attention());
        assert!(!ServerState::Connected { tools: 1 }.needs_attention());
        assert!(!ServerState::Disabled.needs_attention());
    }

    fn config(json: &str) -> McpConfig {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn reads_the_documented_config_format() {
        let c = config(
            r#"{"mcpServers":{
                "filesystem":{"command":"npx","args":["-y","@modelcontextprotocol/server-filesystem","."]},
                "docs":{"url":"https://example.com/mcp","description":"Product docs"},
                "off":{"command":"x","enabled":false}
            }}"#,
        );
        assert_eq!(c.mcp_servers.len(), 3);
        assert!(c.mcp_servers["filesystem"].is_enabled());
        assert!(!c.mcp_servers["off"].is_enabled());
        assert_eq!(
            c.mcp_servers["filesystem"].transport(),
            "npx -y @modelcontextprotocol/server-filesystem ."
        );
        assert_eq!(c.mcp_servers["docs"].transport(), "https://example.com/mcp");
    }

    #[test]
    fn missing_config_file_is_empty_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let c = read_config(&dir.path().join("mcp.json")).unwrap();
        assert!(c.mcp_servers.is_empty());
    }

    #[test]
    fn malformed_config_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, "{not json").unwrap();
        assert!(read_config(&path).is_err());
    }

    #[test]
    fn project_entries_replace_user_entries_of_the_same_name() {
        let user = config(r#"{"mcpServers":{"a":{"command":"user-cmd"}}}"#);
        let project = config(r#"{"mcpServers":{"a":{"command":"project-cmd"}}}"#);
        let merged = merge(&user, &project);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].config.command.as_deref(), Some("project-cmd"));
        assert_eq!(merged[0].scope, ConfigScope::Project);
    }

    /// A project entry with no command or url overrides only `enabled`, keeping
    /// the user-level definition — the documented way to turn a server off in
    /// one project.
    #[test]
    fn bare_project_entry_overrides_only_enabled() {
        let user = config(r#"{"mcpServers":{"internal":{"command":"user-cmd","args":["x"]}}}"#);
        let project = config(r#"{"mcpServers":{"internal":{"enabled":false}}}"#);
        let merged = merge(&user, &project);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].config.command.as_deref(), Some("user-cmd"));
        assert_eq!(merged[0].config.args, vec!["x"]);
        assert!(!merged[0].config.is_enabled());
        assert_eq!(merged[0].scope, ConfigScope::Project);
    }

    #[test]
    fn merge_keeps_servers_from_both_scopes() {
        let user = config(r#"{"mcpServers":{"a":{"command":"x"}}}"#);
        let project = config(r#"{"mcpServers":{"b":{"command":"y"}}}"#);
        let merged = merge(&user, &project);
        let names: Vec<&str> = merged.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b"]);
    }

    #[test]
    fn status_overlays_configured_servers() {
        let user = config(
            r#"{"mcpServers":{"everything":{"command":"npx"},"gimp":{"command":"uvx"},"ghost":{"command":"z"}}}"#,
        );
        let mut servers = merge(&user, &McpConfig::default());
        apply_status(&mut servers, &parse_status(REAL_STATUS));

        let by_name = |n: &str| servers.iter().find(|s| s.name == n).unwrap().state.clone();
        assert_eq!(by_name("everything"), ServerState::Connected { tools: 17 });
        assert_eq!(by_name("gimp"), ServerState::Disabled);
        // Configured but absent from the status text: unknown, not an error.
        assert_eq!(by_name("ghost"), ServerState::Unknown);
    }

    #[test]
    fn override_only_entry_displays_as_such() {
        let c = config(r#"{"mcpServers":{"a":{"enabled":false}}}"#);
        assert_eq!(c.mcp_servers["a"].transport(), "(override)");
    }

    #[test]
    fn set_enabled_preserves_unknown_fields() {
        // The typed struct knows nothing about `env` or `timeout`; writing
        // through it would silently delete them from the user's config.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        std::fs::write(
            &path,
            r#"{"mcpServers":{"a":{"command":"x","env":{"K":"V"},"timeout":30}},"other":1}"#,
        )
        .unwrap();

        set_enabled(&path, "a", false).unwrap();

        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["mcpServers"]["a"]["enabled"], Value::Bool(false));
        assert_eq!(v["mcpServers"]["a"]["env"]["K"], "V");
        assert_eq!(v["mcpServers"]["a"]["timeout"], 30);
        assert_eq!(v["mcpServers"]["a"]["command"], "x");
        // Unrelated top-level keys survive too.
        assert_eq!(v["other"], 1);
    }

    #[test]
    fn set_enabled_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, r#"{"mcpServers":{"a":{"command":"x"}}}"#).unwrap();

        set_enabled(&path, "a", false).unwrap();
        assert!(!read_config(&path).unwrap().mcp_servers["a"].is_enabled());

        set_enabled(&path, "a", true).unwrap();
        assert!(read_config(&path).unwrap().mcp_servers["a"].is_enabled());
    }

    #[test]
    fn set_enabled_creates_a_missing_file() {
        // A user who never wrote an mcp.json can still disable a server that
        // a project config introduced.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/mcp.json");

        set_enabled(&path, "a", false).unwrap();

        assert!(!read_config(&path).unwrap().mcp_servers["a"].is_enabled());
    }

    #[test]
    fn set_enabled_refuses_a_malformed_config() {
        // Overwriting a file PiG could not parse would discard whatever the
        // user actually had there.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, "{not json").unwrap();

        assert!(set_enabled(&path, "a", false).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
    }

    #[test]
    fn set_enabled_leaves_no_temp_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, r#"{"mcpServers":{"a":{"command":"x"}}}"#).unwrap();

        set_enabled(&path, "a", false).unwrap();

        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "mcp.json")
            .collect();
        assert!(leftovers.is_empty(), "left behind {leftovers:?}");
    }

    #[test]
    fn project_config_path_is_under_dot_pi() {
        assert_eq!(
            project_config_path(Path::new("/home/u/proj")),
            PathBuf::from("/home/u/proj/.pi/mcp.json")
        );
    }

    #[test]
    fn a_server_switched_off_says_so_rather_than_looking_broken() {
        // The reported confusion: three rows reading "Disabled" beside three
        // switches, with no way to tell "I turned this off" from "this is
        // not working" without reading a log.
        let off = ServerState::Disabled.describe(false);
        assert!(off.contains("mcp.json"), "{off}");
        assert!(off.contains("Off"), "{off}");
        // Even a server pi has said nothing about is described by its flag:
        // the flag is what the switch controls.
        assert_eq!(ServerState::Unknown.describe(false), off);
    }

    #[test]
    fn an_enabled_server_is_never_called_off() {
        for state in [
            ServerState::Connected { tools: 3 },
            ServerState::Unknown,
            ServerState::NeedsAuth,
            ServerState::Disabled,
        ] {
            let text = state.describe(true);
            assert!(!text.contains("Off in mcp.json"), "{state:?} -> {text}");
        }
        assert_eq!(
            ServerState::Connected { tools: 3 }.describe(true),
            "Connected \u{b7} 3 tools"
        );
        // On in the file, not in the running child: the flag is read at
        // startup, so this is the gap before a restart.
        assert!(ServerState::Disabled
            .describe(true)
            .contains("not in this session"));
    }

    #[test]
    fn a_failure_carries_its_reason() {
        // "Failed" alone sends the reader to a log for something this row
        // already knows.
        let text = ServerState::Failed {
            error: "spawn npx ENOENT".into(),
        }
        .describe(true);
        assert!(text.contains("spawn npx ENOENT"), "{text}");

        // An empty reason must not render a dangling dash.
        assert_eq!(
            ServerState::Failed { error: "  ".into() }.describe(true),
            "Failed"
        );
    }
}
