//! What the agent changed during a run.
//!
//! The question is not "what is dirty in this repository" — that mixes the
//! user's own work in and is what a git client is for. It is "what did this
//! run touch", which is feedback about the run, the same kind of thing as
//! the token counter.
//!
//! Answered by comparing a snapshot taken when the run starts against one
//! taken when it settles. Measured: a file the user had edited before the
//! run appears in both and so is correctly left out, while one the agent
//! created appears only in the second.
//!
//! GTK-free so the comparison is testable without a display.

use pi_client::git::status::{Change, Entry, Status};
use std::collections::BTreeMap;

/// A snapshot of the working tree, as a path → change map.
pub type Snapshot = BTreeMap<String, Option<Change>>;

/// Reduce a status to what can be compared.
pub fn snapshot(status: &Status) -> Snapshot {
    status
        .entries
        .iter()
        .map(|e| (e.path.clone(), Some(e.primary())))
        .collect()
}

/// One path the run touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Touched {
    pub path: String,
    pub change: Change,
}

/// Paths that differ between `before` and `after`.
///
/// A path is reported when it appears, disappears, or changes kind. A file
/// the user had already modified and the agent modified again is *not*
/// reported: nothing about its status changed, and claiming the agent
/// touched it would be a guess.
///
/// That is a deliberate under-report. Over-reporting would put the user's
/// own uncommitted work in a list headed "the agent changed this", which is
/// the one way this feature could mislead.
pub fn touched(before: &Snapshot, after: &Snapshot) -> Vec<Touched> {
    let mut out = Vec::new();

    for (path, change) in after {
        let previous = before.get(path);
        if previous != Some(change) {
            if let Some(change) = change {
                out.push(Touched {
                    path: path.clone(),
                    change: *change,
                });
            }
        }
    }

    // A path that was dirty before and is clean now was reverted or
    // committed during the run — worth saying, since the file is gone from
    // the list the user might otherwise expect it in.
    for path in before.keys() {
        if !after.contains_key(path) {
            out.push(Touched {
                path: path.clone(),
                change: Change::Other('\u{2713}'),
            });
        }
    }

    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Heading for the transcript row.
pub fn summary(touched: &[Touched]) -> String {
    let n = touched.len();
    format!(
        "Agent changed {n} {}",
        if n == 1 { "file" } else { "files" }
    )
}

/// Describe one path for the expanded list.
pub fn describe(entry: &Touched) -> &'static str {
    match entry.change {
        Change::Added | Change::Untracked => "added",
        Change::Modified => "modified",
        Change::Deleted => "deleted",
        Change::Renamed => "renamed",
        Change::Conflicted => "conflicted",
        Change::Other('\u{2713}') => "no longer changed",
        Change::Other(_) => "changed",
    }
}

/// Build a snapshot from paths, for tests and for callers with no `Status`.
pub fn snapshot_of(entries: &[Entry]) -> Snapshot {
    entries
        .iter()
        .map(|e| (e.path.clone(), Some(e.primary())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, change: Change) -> Entry {
        Entry {
            path: path.into(),
            staged: Some(change),
            unstaged: None,
        }
    }

    #[test]
    fn a_file_the_agent_created_is_reported() {
        let before = snapshot_of(&[]);
        let after = snapshot_of(&[entry("new.rs", Change::Untracked)]);
        let t = touched(&before, &after);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].path, "new.rs");
        assert_eq!(describe(&t[0]), "added");
    }

    #[test]
    fn the_users_own_prior_edit_is_not_claimed_by_the_agent() {
        // The one way this could mislead: listing uncommitted work the user
        // did themselves under "the agent changed this".
        let dirty = snapshot_of(&[entry("mine.rs", Change::Modified)]);
        assert!(touched(&dirty, &dirty).is_empty());
    }

    #[test]
    fn a_file_the_agent_edited_further_is_under_reported_deliberately() {
        // Already modified before and still modified after: nothing in the
        // status changed, so claiming the agent touched it would be a guess.
        // Under-reporting beats attributing the user's work to the agent.
        let before = snapshot_of(&[entry("a.rs", Change::Modified)]);
        let after = snapshot_of(&[entry("a.rs", Change::Modified)]);
        assert!(touched(&before, &after).is_empty());
    }

    #[test]
    fn a_change_of_kind_is_reported() {
        // Untracked before, staged after: the agent did something to it.
        let before = snapshot_of(&[entry("a.rs", Change::Untracked)]);
        let after = snapshot_of(&[entry("a.rs", Change::Added)]);
        let t = touched(&before, &after);
        assert_eq!(t.len(), 1);
        assert_eq!(describe(&t[0]), "added");
    }

    #[test]
    fn a_file_that_stopped_being_dirty_is_reported() {
        // Committed or reverted during the run; otherwise it simply vanishes
        // from a list the user expected it in.
        let before = snapshot_of(&[entry("a.rs", Change::Modified)]);
        let after = snapshot_of(&[]);
        let t = touched(&before, &after);
        assert_eq!(t.len(), 1);
        assert_eq!(describe(&t[0]), "no longer changed");
    }

    #[test]
    fn nothing_changed_means_nothing_to_report() {
        // No row at all in the transcript, rather than "0 files".
        assert!(touched(&Snapshot::new(), &Snapshot::new()).is_empty());
    }

    #[test]
    fn the_list_is_sorted_and_counted() {
        let before = snapshot_of(&[]);
        let after = snapshot_of(&[
            entry("z.rs", Change::Modified),
            entry("a.rs", Change::Untracked),
        ]);
        let t = touched(&before, &after);
        assert_eq!(
            t.iter().map(|x| x.path.as_str()).collect::<Vec<_>>(),
            ["a.rs", "z.rs"]
        );
        assert_eq!(summary(&t), "Agent changed 2 files");
    }

    #[test]
    fn one_file_is_singular() {
        let t = vec![Touched {
            path: "a.rs".into(),
            change: Change::Modified,
        }];
        assert_eq!(summary(&t), "Agent changed 1 file");
    }
}
