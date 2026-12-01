//! Exporting a chat to HTML.
//!
//! Plain Rust so the naming and outcome rules are unit tested without a display
//! server (AGENTS.md § Testing).
//!
//! Measured against pi 1.6.1:
//!
//! - **`export_html` with no `outputPath` writes into the child's cwd** — the
//!   project directory — as `pi-session-<timestamp>_<id>.html`. PiG must never
//!   write into a user's repository (AGENTS.md § Storage), so it always passes
//!   an explicit path the user chose.
//! - **An empty session is refused**, `success: false` with `"Nothing to export
//!   yet - start a conversation first"`. Like compaction's refusal, that is an
//!   ordinary outcome rather than a failure.
//! - An unwritable path fails with the underlying OS error, which is worth
//!   showing verbatim: it names the path.

/// What an `export_html` command produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportOutcome {
    /// Written to this path.
    Written(std::path::PathBuf),
    /// The chat has no messages to export. Informational, not an error.
    NothingToExport,
    Failed(String),
}

/// Classify a failed `export_html` response.
pub fn classify_error(message: &str) -> ExportOutcome {
    if message.to_ascii_lowercase().contains("nothing to export") {
        ExportOutcome::NothingToExport
    } else {
        ExportOutcome::Failed(message.to_string())
    }
}

/// The path from a successful response.
pub fn parse_path(data: &serde_json::Value) -> Option<std::path::PathBuf> {
    data.get("path")
        .and_then(|p| p.as_str())
        .map(std::path::PathBuf::from)
}

/// A filename to offer in the save dialog, derived from the chat's title.
///
/// Sanitized because a chat title is free text and may contain separators or
/// characters a filesystem rejects.
pub fn suggested_filename(chat_title: &str) -> String {
    let cleaned: String = chat_title
        .chars()
        .map(|c| match c {
            // Path separators and characters Windows refuses, plus control
            // characters, all collapse to a dash.
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect();

    let trimmed = cleaned.trim().trim_matches(['-', '.']).trim();
    let base = if trimmed.is_empty() { "chat" } else { trimmed };

    // Leave room for the extension without splitting a character.
    let base: String = base.chars().take(80).collect();
    format!("{}.html", base.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Captured verbatim from a real refusal.
    #[test]
    fn an_empty_chat_is_not_an_error() {
        assert_eq!(
            classify_error("Nothing to export yet - start a conversation first"),
            ExportOutcome::NothingToExport
        );
    }

    /// A write failure names the path, so it is worth surfacing as-is.
    #[test]
    fn a_write_failure_stays_a_failure() {
        let message = "ENOENT: no such file or directory, open '/proc/nope/x.html'";
        match classify_error(message) {
            ExportOutcome::Failed(m) => assert_eq!(m, message),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn parses_the_path_from_a_successful_export() {
        assert_eq!(
            parse_path(&json!({"path": "/tmp/exprobe/out.html"})),
            Some(std::path::PathBuf::from("/tmp/exprobe/out.html"))
        );
        assert_eq!(parse_path(&json!({})), None);
    }

    #[test]
    fn filenames_come_from_the_chat_title() {
        assert_eq!(suggested_filename("Fix the parser"), "Fix the parser.html");
    }

    /// A chat title is free text; a separator in it must not become a path.
    #[test]
    fn path_separators_are_neutralized() {
        assert_eq!(
            suggested_filename("src/main.rs rewrite"),
            "src-main.rs rewrite.html"
        );
        assert_eq!(suggested_filename("a\\b"), "a-b.html");
        assert_eq!(suggested_filename("C:temp"), "C-temp.html");
    }

    #[test]
    fn characters_filesystems_reject_are_replaced() {
        // The trailing `>` becomes a dash and is then stripped as trailing.
        assert_eq!(suggested_filename("what? *now* <x>"), "what- -now- -x.html");
        assert_eq!(suggested_filename("line\nbreak"), "line-break.html");
    }

    /// Leading dots would make a hidden file; leading dashes look like flags.
    #[test]
    fn leading_dots_and_dashes_are_stripped() {
        assert_eq!(suggested_filename("...hidden"), "hidden.html");
        assert_eq!(suggested_filename("--flag"), "flag.html");
    }

    #[test]
    fn an_empty_or_unusable_title_falls_back() {
        assert_eq!(suggested_filename(""), "chat.html");
        assert_eq!(suggested_filename("   "), "chat.html");
        assert_eq!(suggested_filename("///"), "chat.html");
    }

    #[test]
    fn long_titles_are_truncated_to_a_sane_filename() {
        let name = suggested_filename(&"x".repeat(300));
        assert_eq!(name.chars().count(), 85, "80 chars plus .html");
        assert!(name.ends_with(".html"));
    }

    #[test]
    fn multibyte_titles_are_not_split_mid_character() {
        let name = suggested_filename(&"á".repeat(200));
        assert!(name.ends_with(".html"));
        // Truncation counts characters, so the result stays valid UTF-8.
        assert_eq!(name.chars().filter(|c| *c == 'á').count(), 80);
    }
}
