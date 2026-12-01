//! Classifying composer input against Pi's command registry.
//!
//! Pi accepts three structurally different things on the same `prompt` channel,
//! and tells them apart only by consulting its own registry. All three were
//! measured against pi 1.6.1 (see `docs/slash-commands.md`):
//!
//! - **Extension commands** (`/mcp`, `/remote-pi status`) execute immediately,
//!   start no run (`disposition: "handled"`), and report through a
//!   fire-and-forget `notify`.
//! - **Skills and prompt templates** (`/skill:name`, `/fix-tests`) are expanded
//!   server-side into a normal run.
//! - **Anything else** — including Pi's TUI-only commands like `/help` and
//!   `/compact` — is **not an error**. Pi forwards it to the model verbatim, so
//!   `/compact` silently becomes a billed turn in which the model improvises a
//!   reply instead of compaction happening.
//!
//! That last case is why this classifier exists: the wire protocol gives no
//! signal at all distinguishing "command ran" from "your command text was sent
//! to an LLM as prose", so PiG has to recognise it *before* sending.

use super::command::CommandInfo;

/// Marker prefixing every command, extension or otherwise.
const PREFIX: char = '/';

/// Pi's TUI-only commands, which `get_commands` deliberately omits.
///
/// Upstream (`rpc-commands.md` § get_commands): *"Built-in TUI commands
/// (`/settings`, `/hotkeys`, etc.) are not included. They are handled only in
/// interactive mode and would not execute if sent via `prompt`."* Measured:
/// they do not merely fail to execute, they are passed to the model as text.
///
/// Listing them lets PiG say *why* a command will not work, and lets the UI
/// offer its own equivalent where it has one, instead of letting the input
/// become an accidental chat message.
const TUI_ONLY: &[&str] = &[
    "help", "settings", "hotkeys", "compact", "model", "models", "thinking", "clear", "new",
    "exit", "quit", "resume", "sessions", "init", "login", "logout", "export", "tools", "theme",
];

/// What Pi will do with a line of composer input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Submission {
    /// An extension command. Executes immediately, starts no run, and is the
    /// one class Pi refuses to queue: `steer` and `follow_up` both answer
    /// `Extension command "/x" cannot be queued`. It must go out as `prompt`
    /// even mid-run.
    ExtensionCommand { name: String },
    /// A skill or prompt template. Expanded by Pi, then run normally, so it
    /// follows the same prompt/steer routing as ordinary chat.
    Expanded { name: String },
    /// Ordinary prose.
    Chat,
    /// Looks like a command but Pi has no such command registered.
    ///
    /// Not sendable as-is: Pi would hand the literal text to the model.
    /// `builtin` names a TUI-only command that PiG may be able to offer itself.
    Unknown { name: String, builtin: bool },
}

impl Submission {
    /// True when the input must be sent as `prompt` regardless of run state.
    pub fn requires_prompt(&self) -> bool {
        matches!(self, Submission::ExtensionCommand { .. })
    }

    /// True when sending the text unchanged would mislead the user.
    pub fn is_unknown(&self) -> bool {
        matches!(self, Submission::Unknown { .. })
    }
}

/// A command offered as a completion for what the user has typed so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion<'a> {
    pub name: &'a str,
    pub description: Option<&'a str>,
    /// `extension`, `prompt`, `skill`, … as reported by `get_commands`.
    pub source: Option<&'a str>,
}

/// Commands matching a partially typed `/`-prefixed line.
///
/// Returns `None` when `input` is not a command being typed, so the caller can
/// distinguish "no popover" from "popover with no matches" — the latter is
/// worth showing, because it tells the user the name is wrong *before* they
/// submit and discover pi would have sent it to the model as prose.
///
/// Matching is a case-insensitive substring over the name, not a prefix:
/// multi-word names like `remote-pi daemon start` are otherwise unreachable
/// without typing the leading segment exactly.
pub fn complete<'a>(input: &str, commands: &'a [CommandInfo]) -> Option<Vec<Completion<'a>>> {
    let trimmed = input.trim_start();
    let rest = trimmed.strip_prefix(PREFIX)?;

    // Only while still on the command itself. Once the user has typed an
    // argument the name is settled, and a popover would sit in the way.
    if rest.contains('\n') {
        return None;
    }

    let needle = rest.to_lowercase();
    let mut matches: Vec<Completion<'a>> = commands
        .iter()
        .filter(|c| needle.is_empty() || c.name.to_lowercase().contains(&needle))
        .map(|c| Completion {
            name: c.name.as_str(),
            description: c.description.as_deref(),
            source: c.source.as_deref(),
        })
        .collect();

    // Shortest first: `/mcp` should outrank `/mcp login` when both match, and
    // an exact name should never be buried under its own subcommands.
    matches.sort_by(|a, b| a.name.len().cmp(&b.name.len()).then(a.name.cmp(b.name)));
    Some(matches)
}

/// The command name at the start of `input`, if it is shaped like one.
///
/// Returns the longest registered name that matches, because extension command
/// names contain spaces: `/remote-pi daemon start` and `/remote-pi` are both
/// registered, and the longer one must win or arguments get misread as a
/// shorter command's arguments.
fn match_registered<'a>(input: &str, commands: &'a [CommandInfo]) -> Option<&'a CommandInfo> {
    let rest = input.strip_prefix(PREFIX)?;
    commands
        .iter()
        .filter(|c| {
            // A name matches when it is followed by nothing or by whitespace;
            // `/mcpx` must not match the command `mcp`.
            rest.strip_prefix(c.name.as_str())
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
        })
        .max_by_key(|c| c.name.len())
}

/// The bare word immediately after the slash, for reporting an unknown command.
///
/// Deliberately not `split_whitespace`, which would skip leading spaces and
/// read `/ spaced` as the command `spaced`. The slash must be attached to the
/// name, as it is in every real command.
fn leading_word(input: &str) -> String {
    input
        .strip_prefix(PREFIX)
        .unwrap_or(input)
        .split(char::is_whitespace)
        .next()
        .unwrap_or("")
        .to_string()
}

/// Classify one line of composer input against the registry from
/// `get_commands`.
///
/// `commands` empty means the registry is not known yet (the child is still
/// connecting, or the call failed). Input is then treated as [`Submission::Chat`]
/// rather than being rejected: refusing a legitimate `/mcp` because PiG has not
/// finished asking would be worse than letting Pi arbitrate, which it does
/// correctly on its own.
pub fn classify(input: &str, commands: &[CommandInfo]) -> Submission {
    let trimmed = input.trim_start();
    if !trimmed.starts_with(PREFIX) {
        return Submission::Chat;
    }

    // A bare "/" or "/ foo" is prose, not a command.
    let name = leading_word(trimmed);
    if name.is_empty() {
        return Submission::Chat;
    }

    if let Some(found) = match_registered(trimmed, commands) {
        return match found.source.as_deref() {
            Some("extension") => Submission::ExtensionCommand {
                name: found.name.clone(),
            },
            // "prompt", "skill", or a source a newer Pi adds: all are expanded
            // into a normal run. Treating an unrecognised source as expandable
            // is the safe default — it is what every non-extension source has
            // done so far, and the cost of being wrong is a normal prompt.
            _ => Submission::Expanded {
                name: found.name.clone(),
            },
        };
    }

    if commands.is_empty() {
        return Submission::Chat;
    }

    Submission::Unknown {
        builtin: TUI_ONLY.contains(&name.as_str()),
        name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(name: &str, source: &str) -> CommandInfo {
        CommandInfo {
            name: name.into(),
            description: None,
            source: Some(source.into()),
            source_info: None,
        }
    }

    fn registry() -> Vec<CommandInfo> {
        vec![
            cmd("mcp", "extension"),
            cmd("remote-pi", "extension"),
            cmd("remote-pi daemon start", "extension"),
            cmd("fix-tests", "prompt"),
            cmd("skill:agent-network", "skill"),
        ]
    }

    #[test]
    fn plain_text_is_chat() {
        assert_eq!(classify("hello world", &registry()), Submission::Chat);
    }

    #[test]
    fn leading_whitespace_does_not_hide_a_command() {
        assert_eq!(
            classify("   /mcp", &registry()),
            Submission::ExtensionCommand { name: "mcp".into() }
        );
    }

    #[test]
    fn a_path_like_message_is_not_a_command() {
        // A message that merely contains a slash must not be misread.
        assert_eq!(
            classify("look at src/main.rs", &registry()),
            Submission::Chat
        );
    }

    #[test]
    fn bare_slash_is_chat() {
        assert_eq!(classify("/", &registry()), Submission::Chat);
        assert_eq!(classify("/ spaced", &registry()), Submission::Chat);
    }

    #[test]
    fn extension_command_is_recognised_with_arguments() {
        assert_eq!(
            classify("/mcp login everything", &registry()),
            Submission::ExtensionCommand { name: "mcp".into() }
        );
    }

    #[test]
    fn longest_registered_name_wins() {
        // `/remote-pi` is also registered; the multi-word command must win so
        // "daemon start" is not mistaken for arguments to `/remote-pi`.
        assert_eq!(
            classify("/remote-pi daemon start x", &registry()),
            Submission::ExtensionCommand {
                name: "remote-pi daemon start".into()
            }
        );
    }

    #[test]
    fn prefix_must_end_at_a_word_boundary() {
        assert_eq!(
            classify("/mcpx", &registry()),
            Submission::Unknown {
                name: "mcpx".into(),
                builtin: false
            }
        );
    }

    #[test]
    fn skills_and_templates_are_expanded_not_extension_commands() {
        assert_eq!(
            classify("/fix-tests", &registry()),
            Submission::Expanded {
                name: "fix-tests".into()
            }
        );
        assert_eq!(
            classify("/skill:agent-network", &registry()),
            Submission::Expanded {
                name: "skill:agent-network".into()
            }
        );
    }

    #[test]
    fn tui_only_commands_are_flagged_as_builtin() {
        // Measured: pi sends these to the model as prose instead of running
        // them, so they must never be forwarded unchanged.
        assert_eq!(
            classify("/compact", &registry()),
            Submission::Unknown {
                name: "compact".into(),
                builtin: true
            }
        );
        assert_eq!(
            classify("/help", &registry()),
            Submission::Unknown {
                name: "help".into(),
                builtin: true
            }
        );
    }

    #[test]
    fn unregistered_command_is_unknown() {
        assert_eq!(
            classify("/nonexistent-xyz", &registry()),
            Submission::Unknown {
                name: "nonexistent-xyz".into(),
                builtin: false
            }
        );
    }

    #[test]
    fn unknown_registry_defers_to_pi() {
        // Registry not fetched yet: let Pi arbitrate rather than refuse a
        // command that is probably valid.
        assert_eq!(classify("/mcp", &[]), Submission::Chat);
    }

    #[test]
    fn completion_is_offered_only_while_typing_a_command() {
        assert!(complete("hello", &registry()).is_none());
        assert!(complete("look at src/main.rs", &registry()).is_none());
        // A bare slash offers everything: that is the discovery case.
        assert_eq!(complete("/", &registry()).unwrap().len(), registry().len());
    }

    #[test]
    fn completion_matches_anywhere_in_a_multi_word_name() {
        // Prefix-only matching would make `remote-pi daemon start`
        // unreachable without typing the leading segment exactly.
        let r = registry();
        let found = complete("/daemon", &r).unwrap();
        assert_eq!(
            found.iter().map(|c| c.name).collect::<Vec<_>>(),
            vec!["remote-pi daemon start"]
        );
    }

    #[test]
    fn completion_is_case_insensitive() {
        let r = registry();
        let found = complete("/MCP", &r).unwrap();
        assert_eq!(
            found.iter().map(|c| c.name).collect::<Vec<_>>(),
            vec!["mcp"]
        );
    }

    #[test]
    fn an_exact_name_outranks_its_subcommands() {
        let r = registry();
        let found = complete("/remote-pi", &r).unwrap();
        assert_eq!(found[0].name, "remote-pi");
    }

    #[test]
    fn a_wrong_name_completes_to_an_empty_list_not_to_nothing() {
        // Some(vec![]) means "show that nothing matches"; None would mean
        // "this is not a command at all" and hide the popover, which is how a
        // typo currently reaches submission unnoticed.
        assert_eq!(complete("/nope-xyz", &registry()), Some(vec![]));
    }

    #[test]
    fn completion_stops_once_the_line_is_multi_line() {
        assert!(complete("/mcp\nmore text", &registry()).is_none());
    }

    #[test]
    fn completion_carries_description_and_source() {
        let r = registry();
        let found = complete("/fix-tests", &r).unwrap();
        assert_eq!(found[0].source, Some("prompt"));
    }

    #[test]
    fn only_extension_commands_require_prompt() {
        assert!(classify("/mcp", &registry()).requires_prompt());
        assert!(!classify("/fix-tests", &registry()).requires_prompt());
        assert!(!classify("hi", &registry()).requires_prompt());
    }
}
