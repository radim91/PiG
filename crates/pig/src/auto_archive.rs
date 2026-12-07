//! Which chats have gone stale enough to hide from the sidebar.
//!
//! A project accumulates chats faster than anyone prunes them, and the list is
//! how chats are navigated — a year of one-off questions buries the handful in
//! use. Archiving is the one safe answer available: PiG must not write to the
//! session store (AGENTS.md § Conventions), so the file stays exactly where Pi
//! put it, the chat is still listed in the archive dialog and in the Pi TUI,
//! and its tokens still count toward the project's totals.
//!
//! Age is measured by the session file's **mtime**, not by the timestamp in
//! its filename: that records when the chat was *created*, so one started
//! weeks ago and worked on this morning would be archived out from under the
//! user. The same reasoning the Recent section uses.
//!
//! A free function so the rule is testable without a display, a registry or a
//! clock.

use std::time::{Duration, SystemTime};

/// A chat considered for archiving.
pub struct Candidate<'a> {
    pub session_id: &'a str,
    /// When the session file was last written.
    pub modified: SystemTime,
    /// Already hidden; archiving it again would be a no-op write.
    pub archived: bool,
    /// Open on screen, or carrying a run.
    pub in_use: bool,
}

/// Session ids to archive, given the age limit.
///
/// `after_days == 0` disables the rule entirely, and is the one way to turn it
/// off: a user who does not want chats disappearing must be able to say so.
pub fn stale<'a>(
    candidates: impl IntoIterator<Item = Candidate<'a>>,
    now: SystemTime,
    after_days: u32,
) -> Vec<String> {
    if after_days == 0 {
        return Vec::new();
    }
    let limit = Duration::from_secs(u64::from(after_days) * 24 * 60 * 60);

    candidates
        .into_iter()
        .filter(|c| !c.archived && !c.in_use)
        .filter(|c| match now.duration_since(c.modified) {
            Ok(age) => age >= limit,
            // Written in the future — a clock change, or a file copied with
            // its timestamp. Not evidence of age, so it is left alone.
            Err(_) => false,
        })
        .map(|c| c.session_id.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn days_ago(now: SystemTime, days: u64) -> SystemTime {
        now - Duration::from_secs(days * 24 * 60 * 60)
    }

    fn candidate(id: &str, modified: SystemTime) -> Candidate<'_> {
        Candidate {
            session_id: id,
            modified,
            archived: false,
            in_use: false,
        }
    }

    #[test]
    fn only_chats_past_the_limit_are_archived() {
        let now = SystemTime::now();
        let picked = stale(
            [
                candidate("old", days_ago(now, 11)),
                candidate("exactly", days_ago(now, 10)),
                candidate("recent", days_ago(now, 9)),
                candidate("today", now),
            ],
            now,
            10,
        );
        assert_eq!(picked, vec!["old", "exactly"]);
    }

    #[test]
    fn a_chat_in_use_is_never_archived() {
        // The open chat and a chat carrying a background run are both old by
        // mtime if the file has not been written to yet — archiving either
        // would hide the chat the user is looking at.
        let now = SystemTime::now();
        let picked = stale(
            [
                Candidate {
                    in_use: true,
                    ..candidate("open", days_ago(now, 30))
                },
                Candidate {
                    archived: true,
                    ..candidate("already", days_ago(now, 30))
                },
                candidate("stale", days_ago(now, 30)),
            ],
            now,
            10,
        );
        assert_eq!(picked, vec!["stale"]);
    }

    #[test]
    fn zero_days_turns_the_rule_off() {
        let now = SystemTime::now();
        assert!(stale([candidate("ancient", days_ago(now, 365))], now, 0).is_empty());
    }

    #[test]
    fn a_file_dated_in_the_future_is_left_alone() {
        // A clock change or a copied timestamp is not evidence of age, and
        // `duration_since` fails rather than reporting a negative age.
        let now = SystemTime::now();
        let future = now + Duration::from_secs(60 * 60);
        assert!(stale([candidate("tomorrow", future)], now, 10).is_empty());
    }
}
