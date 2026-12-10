//! Search across every chat on disk, not just the one on screen.
//!
//! `pig`'s own `search.rs` works over one loaded `Conversation`, which is the
//! right tool once you know which chat you want. This answers the question
//! before that one — *which chat was it?* — and that question is unanswerable
//! today except by opening chats one at a time.
//!
//! Read from the session files rather than from running children: most chats
//! have no child and never will. GTK-free and off the UI thread, like the
//! usage statistics it sits beside, because it touches every file in the
//! store.

use serde::Deserialize;

/// How much of the matching line to keep for the result list.
const SNIPPET_CHARS: usize = 160;

/// One matching message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Which message in the file matched, counting from zero.
    ///
    /// A message index, not a byte offset: it is what lets the UI anchor the
    /// transcript near the match once the chat is opened.
    pub message: usize,
    pub role: String,
    /// The matching text, trimmed to something that fits a list row.
    pub snippet: String,
}

/// Matches within one chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMatches {
    pub path: std::path::PathBuf,
    /// Hits kept for display, oldest first.
    pub hits: Vec<Hit>,
    /// Hits found, which may exceed `hits.len()` when a chat is full of them.
    pub total: usize,
}

/// What a search found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FindReport {
    pub chats: Vec<ChatMatches>,
    /// Files that could not be read or parsed at all.
    ///
    /// Surfaced rather than skipped: "no results" and "I could not look"
    /// are different answers, and only one of them means the text is not
    /// there.
    pub unreadable: usize,
    /// Files searched, so "nothing found" can say where it looked.
    pub searched: usize,
}

impl FindReport {
    pub fn total_hits(&self) -> usize {
        self.chats.iter().map(|c| c.total).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.chats.is_empty()
    }
}

#[derive(Deserialize)]
struct Record {
    #[serde(default)]
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    role: String,
    #[serde(default)]
    content: serde_json::Value,
}

/// Plain text of a message, whatever shape its content is in.
///
/// `content` is a bare string for a user message and an array of blocks for
/// an assistant one; tool calls and their results carry structure that is
/// not prose. Only text blocks are searched: matching inside a tool's JSON
/// arguments would return the chat where an agent happened to pass the word
/// as a parameter, which is not what "where did I discuss this?" means.
fn message_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Case-insensitive substring test, per character.
///
/// Lowercasing the haystack and searching that would be faster and wrong in
/// exactly the text this application is full of: `İ` lowercases to two
/// characters, so offsets taken from a lowered copy do not refer to the
/// original. Here only the *answer* is needed, not an offset, but the
/// snippet is cut from the original string, so the same care applies.
fn contains_fold(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    haystack.to_lowercase().contains(needle_lower)
}

/// The part of `text` worth showing for a match.
///
/// The matching line rather than the whole message: a reply can be pages
/// long, and a result row has one line to say why it is a result.
pub fn snippet(text: &str, needle_lower: &str) -> String {
    let line = text
        .lines()
        .find(|line| contains_fold(line, needle_lower))
        .unwrap_or_else(|| text.lines().next().unwrap_or(""))
        .trim();

    if line.chars().count() <= SNIPPET_CHARS {
        return line.to_string();
    }

    // Centred on the match: a snippet cut from the start of a long line
    // often does not contain the word that made it a result.
    let lowered: Vec<char> = line.to_lowercase().chars().collect();
    let needle: Vec<char> = needle_lower.chars().collect();
    let at = lowered
        .windows(needle.len().max(1))
        .position(|w| w == needle.as_slice())
        .unwrap_or(0);

    let chars: Vec<char> = line.chars().collect();
    let start = at.saturating_sub(SNIPPET_CHARS / 3);
    let end = (start + SNIPPET_CHARS).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('\u{2026}');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('\u{2026}');
    }
    out
}

/// Why a file produced no results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Unreadable {
    /// Nothing in it decoded as a session record.
    ///
    /// Distinct from "no matches": one means the text is not there, the
    /// other means the search could not look.
    #[error("no records could be decoded")]
    Undecodable,
}

/// Search one session file's text.
///
/// `max_hits` caps what is kept per chat; `total` still counts them all, so
/// the UI can say "showing 5 of 112" rather than quietly truncating.
pub fn search_session(
    text: &str,
    needle_lower: &str,
    max_hits: usize,
) -> Result<(Vec<Hit>, usize), Unreadable> {
    let mut hits = Vec::new();
    let mut total = 0;
    let mut index = 0;
    let mut decoded_any = false;

    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Record>(line) else {
            continue;
        };
        decoded_any = true;
        let Some(message) = record.message else {
            continue;
        };
        let body = message_text(&message.content);
        let here = index;
        index += 1;
        if body.is_empty() || !contains_fold(&body, needle_lower) {
            continue;
        }
        total += 1;
        if hits.len() < max_hits {
            hits.push(Hit {
                message: here,
                role: message.role.clone(),
                snippet: snippet(&body, needle_lower),
            });
        }
    }

    if !decoded_any && !text.trim().is_empty() {
        return Err(Unreadable::Undecodable);
    }
    Ok((hits, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(messages: &[(&str, &str)]) -> String {
        let mut out =
            String::from(r#"{"type":"session","version":3,"id":"s","timestamp":"t","cwd":"/p"}"#);
        out.push('\n');
        for (role, text) in messages {
            let content = if *role == "user" {
                serde_json::Value::String((*text).into())
            } else {
                serde_json::json!([{ "type": "text", "text": text }])
            };
            let record = serde_json::json!({
                "type": "message",
                "id": "m",
                "message": { "role": role, "content": content },
            });
            out.push_str(&record.to_string());
            out.push('\n');
        }
        out
    }

    #[test]
    fn a_match_is_found_in_either_role() {
        let text = session(&[
            ("user", "how do Pango offsets work?"),
            ("assistant", "Pango attribute indices are bytes."),
        ]);
        let (hits, total) = search_session(&text, "pango", 10).unwrap();
        assert_eq!(total, 2);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].role, "user");
        assert_eq!(hits[0].message, 0);
        assert_eq!(hits[1].message, 1);
    }

    #[test]
    fn matching_is_case_insensitive_including_czech() {
        let text = session(&[("user", "příliš ŽLUŤOUČKÝ kůň")]);
        assert_eq!(search_session(&text, "žluťoučký", 10).unwrap().1, 1);
        assert_eq!(search_session(&text, "PŘÍLIŠ", 10).unwrap().1, 0);
    }

    #[test]
    fn tool_arguments_are_not_searched() {
        // "Where did I discuss ripgrep?" must not return every chat where an
        // agent happened to pass it as a parameter: that is machinery, not
        // conversation.
        let text = r#"{"type":"message","id":"m","message":{"role":"assistant","content":[{"type":"toolCall","id":"t","name":"bash","arguments":{"command":"ripgrep foo"}}]}}"#;
        assert_eq!(search_session(text, "ripgrep", 10).unwrap().1, 0);
    }

    #[test]
    fn a_chat_full_of_matches_is_capped_but_counted() {
        // The count is what makes "showing 3 of 40" possible; truncating
        // silently would misreport which chat is the best answer.
        let messages: Vec<(&str, &str)> = (0..40).map(|_| ("user", "needle here")).collect();
        let text = session(&messages);
        let (hits, total) = search_session(&text, "needle", 3).unwrap();
        assert_eq!(hits.len(), 3);
        assert_eq!(total, 40);
    }

    #[test]
    fn a_file_that_decodes_to_nothing_is_an_error_not_an_empty_result() {
        // "No results" and "I could not look" are different answers.
        assert!(search_session("this is not jsonl at all", "x", 10).is_err());
        // An empty file is simply empty, not broken.
        assert_eq!(search_session("", "x", 10).unwrap().1, 0);
    }

    #[test]
    fn the_snippet_contains_the_word_that_made_it_a_match() {
        // Cutting from the start of a long line usually loses the match,
        // which makes the row unreadable as a result.
        let long = format!("{} needle {}", "a".repeat(400), "b".repeat(400));
        let text = session(&[("user", &long)]);
        let (hits, _) = search_session(&text, "needle", 10).unwrap();
        assert!(hits[0].snippet.contains("needle"), "{}", hits[0].snippet);
        assert!(hits[0].snippet.chars().count() <= SNIPPET_CHARS + 2);
    }

    #[test]
    fn the_snippet_is_the_matching_line_not_the_whole_message() {
        let text = session(&[("assistant", "first line\nthe needle is here\nthird line")]);
        let (hits, _) = search_session(&text, "needle", 10).unwrap();
        assert_eq!(hits[0].snippet, "the needle is here");
    }

    #[test]
    fn an_empty_query_matches_nothing() {
        // Otherwise "search" with an empty box returns every message in the
        // store, which is not a useful answer and is expensive to render.
        let text = session(&[("user", "anything")]);
        assert_eq!(search_session(&text, "", 10).unwrap().1, 0);
    }
}
