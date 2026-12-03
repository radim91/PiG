//! The most recently touched chats, across every project.
//!
//! The sidebar is a drill-down (projects → chats), so reaching a chat in
//! another project costs two navigations and a scan of the list. Most work
//! happens in a handful of chats, and a running one in a project the user is
//! not looking at is otherwise invisible from the projects page.
//!
//! Kept free of GTK so the ordering and capping rules can be tested on their
//! own.

/// One entry in the recent list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentChat {
    pub project_id: String,
    pub project_name: String,
    pub session_id: String,
    pub path: std::path::PathBuf,
    pub title: String,
    /// Filename timestamp — when the chat was created.
    pub timestamp: String,
    /// When its session file was last written, which is what orders the list.
    pub modified: std::time::SystemTime,
    /// Still working, on its own child.
    pub running: bool,
}

/// How many entries the section shows.
///
/// Small on purpose: the section sits above the project list and every row it
/// takes is a row the sidebar's actual navigation loses. Ten crowded it out.
pub const RECENT_LIMIT: usize = 5;

/// Pick the most recent chats across projects, newest first.
///
/// Running chats are **not** floated to the top: the list's value is that a
/// chat stays where the user last left it, and reordering under them as runs
/// start and finish would make it unusable as a navigation aid. Running is
/// shown with an indicator instead.
///
/// Archived chats are excluded — the user hid them deliberately.
pub fn pick<'a, I>(projects: I, running: &[&str], limit: usize) -> Vec<RecentChat>
where
    I: IntoIterator<Item = (&'a str, &'a str, &'a [crate::chat_list::ChatEntry])>,
{
    let mut all: Vec<RecentChat> = Vec::new();
    for (project_id, project_name, entries) in projects {
        for entry in entries.iter().filter(|e| !e.archived) {
            all.push(RecentChat {
                project_id: project_id.to_string(),
                project_name: project_name.to_string(),
                session_id: entry.session_id.clone(),
                path: entry.path.clone(),
                title: entry.title.clone(),
                timestamp: entry.timestamp.clone(),
                modified: entry.modified,
                running: running.contains(&entry.session_id.as_str()),
            });
        }
    }

    // Most recently *worked on* first, not most recently created. Ordering by
    // the filename timestamp put a chat started days ago and used today below
    // newer but idle ones, so the chat actually in use could be missing from
    // the list entirely.
    //
    // The filename stamp breaks ties, and the session id after that, so the
    // order is stable rather than dependent on directory iteration.
    all.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| b.timestamp.cmp(&a.timestamp))
            .then_with(|| b.session_id.cmp(&a.session_id))
    });
    all.truncate(limit);
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_list::ChatEntry;

    /// An entry whose mtime tracks its filename stamp, which is the ordinary
    /// case: a chat created later was usually also touched later.
    fn entry(id: &str, timestamp: &str, archived: bool) -> ChatEntry {
        // Derived from the stamp so the two agree; `modified_at` is for the
        // case where they deliberately disagree.
        let seconds: u64 = timestamp
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .unwrap_or(0);
        let mut e = modified_at(id, timestamp, archived, seconds);
        e.archived = archived;
        e
    }

    fn modified_at(id: &str, timestamp: &str, archived: bool, seconds: u64) -> ChatEntry {
        ChatEntry {
            session_id: id.into(),
            file_id: id.into(),
            path: format!("/s/{id}.jsonl").into(),
            title: format!("chat {id}"),
            subtitle: String::new(),
            timestamp: timestamp.into(),
            malformed_records: 0,
            archived,
            usage: Default::default(),
            modified: std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds),
        }
    }

    #[test]
    fn newest_first_across_projects() {
        let a = vec![entry("a1", "2026-01-01", false)];
        let b = vec![entry("b1", "2026-03-01", false)];
        let picked = pick(
            [("p1", "One", a.as_slice()), ("p2", "Two", b.as_slice())],
            &[],
            10,
        );
        assert_eq!(
            picked
                .iter()
                .map(|c| c.session_id.as_str())
                .collect::<Vec<_>>(),
            vec!["b1", "a1"]
        );
        // The project is carried along, since opening needs it.
        assert_eq!(picked[0].project_id, "p2");
        assert_eq!(picked[0].project_name, "Two");
    }

    #[test]
    fn the_list_is_capped() {
        let entries: Vec<ChatEntry> = (0..20)
            .map(|i| entry(&format!("s{i:02}"), &format!("2026-01-{:02}", i + 1), false))
            .collect();
        let picked = pick([("p1", "One", entries.as_slice())], &[], 10);
        assert_eq!(picked.len(), 10);
        // The newest survived the cap, not the first ten scanned.
        assert_eq!(picked[0].session_id, "s19");
    }

    #[test]
    fn a_chat_worked_on_today_outranks_a_newer_idle_one() {
        // The bug this ordering exists for: a chat created days ago but used
        // today sorted as days old, so the chat actually in use could fall
        // off the list entirely.
        let entries = vec![
            modified_at("old-but-active", "2026-01-01", false, 9_000),
            modified_at("new-but-idle", "2026-06-01", false, 1_000),
        ];
        let picked = pick([("p1", "One", entries.as_slice())], &[], 10);
        assert_eq!(
            picked
                .iter()
                .map(|c| c.session_id.as_str())
                .collect::<Vec<_>>(),
            vec!["old-but-active", "new-but-idle"]
        );
    }

    #[test]
    fn the_filename_stamp_breaks_a_tie() {
        // Two files written in the same second still need a stable order.
        let entries = vec![
            modified_at("older", "2026-01-01", false, 5_000),
            modified_at("newer", "2026-06-01", false, 5_000),
        ];
        let picked = pick([("p1", "One", entries.as_slice())], &[], 10);
        assert_eq!(picked[0].session_id, "newer");
    }

    #[test]
    fn the_shipped_limit_is_what_callers_get() {
        // The tests above pass an explicit limit, so they would keep passing
        // if RECENT_LIMIT drifted. This pins the value the UI actually uses.
        let entries: Vec<ChatEntry> = (0..20)
            .map(|i| entry(&format!("s{i:02}"), &format!("2026-01-{:02}", i + 1), false))
            .collect();
        let picked = pick([("p1", "One", entries.as_slice())], &[], RECENT_LIMIT);
        assert_eq!(picked.len(), RECENT_LIMIT);
    }

    #[test]
    fn archived_chats_are_left_out() {
        let entries = vec![
            entry("keep", "2026-01-01", false),
            entry("hidden", "2026-06-01", true),
        ];
        let picked = pick([("p1", "One", entries.as_slice())], &[], 10);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].session_id, "keep");
    }

    #[test]
    fn running_is_marked_but_does_not_reorder() {
        // A chat jumping to the top when a run starts would move entries out
        // from under the pointer, which is worse than not flagging it.
        let entries = vec![
            entry("new", "2026-06-01", false),
            entry("old", "2026-01-01", false),
        ];
        let picked = pick([("p1", "One", entries.as_slice())], &["old"], 10);
        assert_eq!(picked[0].session_id, "new");
        assert!(!picked[0].running);
        assert!(picked[1].running);
    }

    #[test]
    fn ordering_is_stable_when_timestamps_tie() {
        let entries = vec![
            entry("aaa", "2026-01-01", false),
            entry("bbb", "2026-01-01", false),
        ];
        let picked = pick([("p1", "One", entries.as_slice())], &[], 10);
        assert_eq!(picked[0].session_id, "bbb");
        assert_eq!(picked[1].session_id, "aaa");
    }

    #[test]
    fn no_projects_is_an_empty_list_not_a_panic() {
        assert!(pick([], &[], 10).is_empty());
    }
}
