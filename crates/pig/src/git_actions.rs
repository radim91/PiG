//! What the git panel may do, and how it describes itself.
//!
//! Separated from the widgets so the rules — which are the part that can be
//! wrong in a damaging way — are testable without a display.

use crate::ui::git_panel::GitAction;
use pi_client::git::status::{Change, Entry, Status};

/// Whether a control should be clickable.
///
/// Disabling says "not now" before the click; letting git refuse afterwards
/// reads as a failure the user caused.
pub fn is_enabled(action: &GitAction, status: &Status) -> bool {
    match action {
        // Fetching only needs a remote, and git finds that itself.
        GitAction::Fetch => true,

        // Pull and push need a branch. A detached HEAD has none, and git
        // would refuse with advice the user has to act on elsewhere.
        GitAction::Pull | GitAction::Push => status.branch.name.is_some(),

        GitAction::StageAll => status.entries.iter().any(|e| !e.is_staged()),

        GitAction::Stage(_) | GitAction::Unstage(_) => true,
        GitAction::Commit(_) => false,
    }
}

/// Whether a commit may be attempted.
pub fn can_commit(staged: usize, has_conflicts: bool, message: &str) -> bool {
    staged > 0 && !has_conflicts && !message.is_empty()
}

/// Why a commit is not possible, for the button's tooltip.
///
/// `None` when it is — a tooltip explaining an enabled button is noise.
pub fn commit_blocker(staged: usize, has_conflicts: bool, message: &str) -> Option<&'static str> {
    if has_conflicts {
        // First, and regardless of the rest: committing over conflict
        // markers records them, which is the one outcome that is hard to
        // notice and expensive to undo.
        Some("Resolve the conflicts first")
    } else if staged == 0 {
        Some("Stage something to commit")
    } else if message.is_empty() {
        Some("Write a commit message")
    } else {
        None
    }
}

/// Ahead/behind, as shown beside the branch name.
///
/// Empty when there is nothing to say, so the row does not carry a permanent
/// "0↑ 0↓" that means "nothing to do".
pub fn tracking_label(status: &Status) -> String {
    if status.branch.upstream.is_none() {
        return "no upstream".to_string();
    }
    let mut parts = Vec::new();
    if status.branch.ahead > 0 {
        parts.push(format!("{}\u{2191}", status.branch.ahead));
    }
    if status.branch.behind > 0 {
        parts.push(format!("{}\u{2193}", status.branch.behind));
    }
    parts.join(" ")
}

/// Summary for the button that opens the file list.
///
/// Says how many are staged only when some are: "3 changed" is the common
/// case, and "3 changed, 0 staged" spends words on a zero.
pub fn changes_summary(total: usize, staged: usize) -> String {
    let files = if total == 1 { "file" } else { "files" };
    if staged > 0 {
        format!("{total} changed {files}, {staged} staged")
    } else {
        format!("{total} changed {files}")
    }
}

/// One-line description of a file's state.
pub fn describe(entry: &Entry) -> String {
    let word = |c: Change| match c {
        Change::Added => "added",
        Change::Modified => "modified",
        Change::Deleted => "deleted",
        Change::Renamed => "renamed",
        Change::Untracked => "untracked",
        Change::Conflicted => "conflicted",
        Change::Other(_) => "changed",
    };

    match (entry.staged, entry.unstaged) {
        // Both sides differ: the commit would record one and leave the other
        // behind, which is worth saying plainly.
        (Some(s), Some(u)) => format!("{} \u{2014} {} unstaged", word(s), word(u)),
        (Some(s), None) => format!("{} \u{2014} staged", word(s)),
        (None, Some(u)) => word(u).to_string(),
        (None, None) => "unchanged".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_client::git::status::Branch;

    fn status_with(entries: Vec<Entry>, branch: Branch) -> Status {
        Status { branch, entries }
    }

    fn entry(path: &str, staged: Option<Change>, unstaged: Option<Change>) -> Entry {
        Entry {
            path: path.into(),
            staged,
            unstaged,
        }
    }

    fn on_branch() -> Branch {
        Branch {
            name: Some("main".into()),
            upstream: Some("origin/main".into()),
            ahead: 0,
            behind: 0,
        }
    }

    #[test]
    fn a_commit_needs_something_staged_and_something_said() {
        assert!(can_commit(1, false, "a message"));
        assert!(!can_commit(0, false, "a message"), "nothing staged");
        assert!(!can_commit(1, false, ""), "no message");
    }

    #[test]
    fn conflicts_block_a_commit_whatever_else_is_true() {
        // Committing over conflict markers records them, which is hard to
        // notice and expensive to undo.
        assert!(!can_commit(5, true, "looks fine to me"));
        assert_eq!(
            commit_blocker(5, true, "looks fine to me"),
            Some("Resolve the conflicts first")
        );
    }

    #[test]
    fn the_blocker_names_the_first_thing_to_fix() {
        assert_eq!(
            commit_blocker(0, false, ""),
            Some("Stage something to commit")
        );
        assert_eq!(commit_blocker(2, false, ""), Some("Write a commit message"));
        // An enabled button needs no explanation.
        assert_eq!(commit_blocker(2, false, "done"), None);
    }

    #[test]
    fn pushing_is_offered_only_on_a_branch() {
        // A detached HEAD has nothing to push; git refuses with advice that
        // has to be acted on elsewhere.
        let detached = status_with(Vec::new(), Branch::default());
        assert!(!is_enabled(&GitAction::Push, &detached));
        assert!(!is_enabled(&GitAction::Pull, &detached));
        // Fetching is still fine: it needs a remote, not a branch.
        assert!(is_enabled(&GitAction::Fetch, &detached));

        let on_main = status_with(Vec::new(), on_branch());
        assert!(is_enabled(&GitAction::Push, &on_main));
    }

    #[test]
    fn stage_all_is_offered_only_when_something_is_unstaged() {
        let nothing = status_with(Vec::new(), on_branch());
        assert!(!is_enabled(&GitAction::StageAll, &nothing));

        let all_staged = status_with(vec![entry("a", Some(Change::Added), None)], on_branch());
        assert!(!is_enabled(&GitAction::StageAll, &all_staged));

        let some_not = status_with(
            vec![
                entry("a", Some(Change::Added), None),
                entry("b", None, Some(Change::Untracked)),
            ],
            on_branch(),
        );
        assert!(is_enabled(&GitAction::StageAll, &some_not));
    }

    #[test]
    fn tracking_says_nothing_when_there_is_nothing_to_say() {
        // A permanent "0↑ 0↓" is a label that means "no news".
        assert_eq!(tracking_label(&status_with(Vec::new(), on_branch())), "");
    }

    #[test]
    fn tracking_reports_both_directions() {
        let branch = Branch {
            ahead: 3,
            behind: 2,
            ..on_branch()
        };
        assert_eq!(
            tracking_label(&status_with(Vec::new(), branch)),
            "3\u{2191} 2\u{2193}"
        );
    }

    #[test]
    fn a_branch_without_an_upstream_says_so() {
        // Otherwise the row looks identical to "up to date", and Push would
        // be the first hint that nothing is tracked.
        let branch = Branch {
            name: Some("feature".into()),
            upstream: None,
            ahead: 0,
            behind: 0,
        };
        assert_eq!(
            tracking_label(&status_with(Vec::new(), branch)),
            "no upstream"
        );
    }

    #[test]
    fn the_summary_mentions_staging_only_when_there_is_some() {
        // "3 changed, 0 staged" spends words on a zero.
        assert_eq!(changes_summary(3, 0), "3 changed files");
        assert_eq!(changes_summary(3, 2), "3 changed files, 2 staged");
        assert_eq!(changes_summary(1, 0), "1 changed file");
        assert_eq!(changes_summary(1, 1), "1 changed file, 1 staged");
    }

    #[test]
    fn a_file_changed_on_both_sides_says_so() {
        // The commit records one side and leaves the other behind.
        let both = entry("a", Some(Change::Added), Some(Change::Modified));
        assert_eq!(describe(&both), "added \u{2014} modified unstaged");
    }

    #[test]
    fn describing_an_untracked_file_does_not_claim_it_is_staged() {
        let untracked = entry("a", None, Some(Change::Untracked));
        assert_eq!(describe(&untracked), "untracked");

        let staged = entry("b", Some(Change::Added), None);
        assert_eq!(describe(&staged), "added \u{2014} staged");
    }
}
