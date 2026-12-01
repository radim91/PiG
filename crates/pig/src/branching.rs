//! Forking and cloning a chat.
//!
//! Plain Rust so the rules are unit tested without a display server
//! (AGENTS.md § Testing).
//!
//! Measured semantics (pi 1.6.1), which are not obvious from the command names:
//!
//! - **Fork** rewinds to just *before* a chosen user message and continues in a
//!   **new session file** whose header carries `parentSession`. The response
//!   returns the text of the message forked from, which PiG puts back in the
//!   composer so the user can edit and resend it.
//! - **Clone** duplicates the *current* branch into a new session file, also
//!   with `parentSession`, keeping the history so far.
//! - Both switch the child onto the new session, so the UI must follow it.
//! - Both are lazy: the new file is not written until its first message, the
//!   same as `new_session`. So the chat list cannot be refreshed on success —
//!   it has to wait for the run to settle.
//! - Either can be vetoed by a `session_before_fork` extension handler, which
//!   answers `success: true` with `data.cancelled: true`.

use pi_client::rpc::Message;

/// A user message a chat can be forked from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkPoint {
    /// Session entry id, passed to the `fork` command.
    pub entry_id: String,
    /// The message text, for the picker.
    pub text: String,
}

impl ForkPoint {
    /// One-line label for a list row.
    pub fn label(&self) -> String {
        let line = self
            .text
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        let line = line.trim();
        if line.chars().count() <= 70 {
            return line.to_string();
        }
        let head: String = line.chars().take(70).collect();
        format!("{}…", head.trim_end())
    }
}

/// Decode `get_fork_messages`'s `data.messages`.
pub fn parse_fork_points(data: &serde_json::Value) -> Vec<ForkPoint> {
    data.get("messages")
        .and_then(|m| m.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    Some(ForkPoint {
                        entry_id: item.get("entryId")?.as_str()?.to_string(),
                        text: item
                            .get("text")
                            .and_then(|t| t.as_str())
                            .unwrap_or_default()
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The text `fork` returns, to be restored into the composer.
///
/// Absent when an extension vetoed the fork, so the caller cannot mistake a
/// cancellation for an empty prompt.
pub fn forked_text(data: &serde_json::Value) -> Option<String> {
    if data
        .get("cancelled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    data.get("text").and_then(|t| t.as_str()).map(str::to_owned)
}

/// Drop the turns at and after the fork point, leaving what the forked chat
/// starts from.
///
/// Pi rewinds to *before* the chosen user message, so the UI must do the same
/// rather than keep showing history the forked session no longer contains.
pub fn truncate_at_fork(messages: &[Message], fork_text: &str) -> Vec<Message> {
    let position = messages.iter().position(|m| {
        matches!(m, Message::User { .. })
            && m.content()
                .is_some_and(|c| c.to_text().trim() == fork_text.trim())
    });
    match position {
        Some(idx) => messages[..idx].to_vec(),
        // Fork point not found (an edited or compacted history): keep what we
        // have rather than blanking the transcript.
        None => messages.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(text: &str) -> Message {
        serde_json::from_value(json!({"role":"user","content":text,"timestamp":1})).unwrap()
    }

    fn assistant(text: &str) -> Message {
        serde_json::from_value(json!({
            "role":"assistant","content":[{"type":"text","text":text}],
            "stopReason":"stop","timestamp":2
        }))
        .unwrap()
    }

    /// Shape captured from a real `get_fork_messages` response.
    #[test]
    fn parses_a_real_fork_messages_payload() {
        let points = parse_fork_points(&json!({"messages":[
            {"entryId":"4c09e4d9","text":"Reply with exactly: ONE"},
            {"entryId":"ebab3f89","text":"Reply with exactly: TWO"}
        ]}));
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].entry_id, "4c09e4d9");
        assert_eq!(points[1].text, "Reply with exactly: TWO");
    }

    #[test]
    fn a_session_with_nothing_to_fork_yields_no_points() {
        assert!(parse_fork_points(&json!({"messages": []})).is_empty());
        assert!(parse_fork_points(&json!({})).is_empty());
        assert!(parse_fork_points(&serde_json::Value::Null).is_empty());
    }

    #[test]
    fn malformed_entries_are_skipped_not_fatal() {
        let points = parse_fork_points(&json!({"messages":[
            {"text":"no entry id"},
            {"entryId":"ok","text":"fine"}
        ]}));
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].entry_id, "ok");
    }

    #[test]
    fn labels_use_the_first_line_and_are_truncated() {
        let short = ForkPoint {
            entry_id: "a".into(),
            text: "  Fix the parser  \nsecond line".into(),
        };
        assert_eq!(short.label(), "Fix the parser");

        let long = ForkPoint {
            entry_id: "b".into(),
            text: "x".repeat(200),
        };
        assert_eq!(long.label().chars().count(), 71);
        assert!(long.label().ends_with('…'));
    }

    #[test]
    fn forked_text_is_returned_for_the_composer() {
        assert_eq!(
            forked_text(&json!({"text":"Reply with exactly: ONE","cancelled":false})).as_deref(),
            Some("Reply with exactly: ONE")
        );
    }

    /// A vetoed fork answers `success: true`, so the cancellation flag is the
    /// only signal that nothing happened.
    #[test]
    fn a_cancelled_fork_yields_no_text() {
        assert_eq!(forked_text(&json!({"cancelled": true})), None);
        // Even if a text somehow accompanies the cancellation.
        assert_eq!(forked_text(&json!({"cancelled": true, "text": "x"})), None);
    }

    #[test]
    fn truncation_drops_the_fork_point_and_everything_after() {
        let messages = vec![user("ONE"), assistant("1"), user("TWO"), assistant("2")];
        let kept = truncate_at_fork(&messages, "TWO");
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].content().unwrap().to_text(), "ONE");

        // Forking from the first message leaves an empty transcript, which is
        // correct: the fork starts before it.
        assert!(truncate_at_fork(&messages, "ONE").is_empty());
    }

    #[test]
    fn truncation_ignores_padding_differences() {
        let messages = vec![user("  TWO  "), assistant("x")];
        assert!(truncate_at_fork(&messages, "TWO").is_empty());
    }

    /// A fork point that is not in the loaded history (compacted or edited)
    /// must not blank the transcript.
    #[test]
    fn an_unmatched_fork_point_keeps_the_transcript() {
        let messages = vec![user("ONE"), assistant("1")];
        assert_eq!(truncate_at_fork(&messages, "MISSING").len(), 2);
    }

    #[test]
    fn truncation_only_matches_user_messages() {
        // An assistant message with the same text must not be a fork point.
        let messages = vec![user("ONE"), assistant("TWO"), user("TWO")];
        let kept = truncate_at_fork(&messages, "TWO");
        assert_eq!(
            kept.len(),
            2,
            "must match the user turn, not the assistant's"
        );
    }
}
