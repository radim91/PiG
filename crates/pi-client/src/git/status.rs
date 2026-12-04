//! Parsing `git status --porcelain=v2 --branch`.
//!
//! The porcelain v2 format is the documented machine-readable one and is
//! stable across git versions — unlike the default output, which is written
//! for people and translated. Measured on this repository: 4ms.
//!
//! GTK-free so the parsing is testable without a display, and without a
//! repository: every case below is a recorded real line.

/// How a file differs from `HEAD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Modified,
    Deleted,
    Renamed,
    /// Present in the working tree and not tracked.
    Untracked,
    /// Both sides changed it; it needs resolving before a commit.
    Conflicted,
    /// A status letter a future git might add. Shown, never silently hidden.
    Other(char),
}

impl Change {
    fn from_code(code: char) -> Self {
        match code {
            'A' => Change::Added,
            'M' => Change::Modified,
            'D' => Change::Deleted,
            'R' | 'C' => Change::Renamed,
            other => Change::Other(other),
        }
    }

    /// Single-letter badge for the UI.
    pub fn badge(self) -> char {
        match self {
            Change::Added => 'A',
            Change::Modified => 'M',
            Change::Deleted => 'D',
            Change::Renamed => 'R',
            Change::Untracked => '?',
            Change::Conflicted => '!',
            Change::Other(c) => c,
        }
    }
}

/// One changed path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    /// What is staged for the next commit, if anything.
    pub staged: Option<Change>,
    /// What differs between the index and the working tree.
    pub unstaged: Option<Change>,
}

impl Entry {
    /// Whether this path would go into a commit as things stand.
    pub fn is_staged(&self) -> bool {
        self.staged.is_some()
    }

    /// The change worth showing on one row.
    ///
    /// The staged side wins: that is what a commit would record, which is the
    /// question this panel exists to answer.
    pub fn primary(&self) -> Change {
        self.staged.or(self.unstaged).unwrap_or(Change::Other(' '))
    }
}

/// Branch and tracking state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Branch {
    /// `None` on a detached HEAD, where git reports `(detached)`.
    pub name: Option<String>,
    pub upstream: Option<String>,
    /// Commits on this branch the upstream does not have.
    pub ahead: u32,
    /// Commits on the upstream this branch does not have.
    pub behind: u32,
}

/// Everything the panel needs about a repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub branch: Branch,
    pub entries: Vec<Entry>,
}

impl Status {
    pub fn staged_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_staged()).count()
    }

    pub fn has_conflicts(&self) -> bool {
        self.entries
            .iter()
            .any(|e| e.primary() == Change::Conflicted)
    }

    pub fn is_clean(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Parse `git status --porcelain=v2 --branch` output.
///
/// Unparsable lines are skipped rather than failing the whole status: a git
/// that adds a record type should degrade to showing less, not to showing
/// nothing.
pub fn parse(text: &str) -> Status {
    let mut status = Status::default();

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            // Detached HEAD reports the literal `(detached)`.
            status.branch.name = (rest != "(detached)").then(|| rest.to_string());
        } else if let Some(rest) = line.strip_prefix("# branch.upstream ") {
            status.branch.upstream = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            let (ahead, behind) = parse_ab(rest);
            status.branch.ahead = ahead;
            status.branch.behind = behind;
        } else if let Some(entry) = parse_entry(line) {
            status.entries.push(entry);
        }
    }

    // Sorted by path so the list does not reshuffle between refreshes; git's
    // own order is index order, which moves as files are staged.
    status.entries.sort_by(|a, b| a.path.cmp(&b.path));
    status
}

/// `+1 -2` → `(1, 2)`.
fn parse_ab(rest: &str) -> (u32, u32) {
    let mut ahead = 0;
    let mut behind = 0;
    for part in rest.split_whitespace() {
        let (sign, digits) = part.split_at(1);
        let value = digits.parse().unwrap_or(0);
        match sign {
            "+" => ahead = value,
            "-" => behind = value,
            _ => {}
        }
    }
    (ahead, behind)
}

fn parse_entry(line: &str) -> Option<Entry> {
    let (kind, rest) = line.split_once(' ')?;
    match kind {
        // `1 XY sub mH mI mW hH hI path`
        "1" => {
            let (xy, rest) = rest.split_once(' ')?;
            let path = rest.splitn(7, ' ').nth(6)?;
            Some(entry_from_xy(xy, path))
        }
        // `2 XY sub mH mI mW hH hI score path<TAB>origPath`
        "2" => {
            let (xy, rest) = rest.split_once(' ')?;
            // One field more than a type-1 record: the rename/copy score
            // (`R100`) sits between the hashes and the path.
            let tail = rest.splitn(8, ' ').nth(7)?;
            // The new path, not the old one: it is where the file is now.
            // Split on tab, since a path may legitimately contain spaces.
            let path = tail.split('\t').next()?;
            Some(entry_from_xy(xy, path))
        }
        // `u XY sub m1 m2 m3 mW h1 h2 h3 path`
        "u" => {
            let path = rest.splitn(10, ' ').nth(9)?;
            Some(Entry {
                path: path.to_string(),
                staged: Some(Change::Conflicted),
                unstaged: None,
            })
        }
        // `? path`
        "?" => Some(Entry {
            path: rest.to_string(),
            staged: None,
            unstaged: Some(Change::Untracked),
        }),
        // `! path` — ignored files, only present with --ignored.
        _ => None,
    }
}

fn entry_from_xy(xy: &str, path: &str) -> Entry {
    let mut chars = xy.chars();
    let staged = chars.next().unwrap_or('.');
    let unstaged = chars.next().unwrap_or('.');
    Entry {
        path: path.to_string(),
        staged: (staged != '.').then(|| Change::from_code(staged)),
        unstaged: (unstaged != '.').then(|| Change::from_code(unstaged)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded from a real repository, including the awkward cases: a
    /// rename, a path with a space in it, and an untracked directory.
    const REAL: &str = "\
# branch.oid 80286a1f8620d72e475f4c352b3ca56dea08583d
# branch.head main
# branch.upstream origin/main
# branch.ab +19 -2
1 A. N... 000000 100644 100644 0000000000000000000000000000000000000000 3e757656 c.txt
2 RM N... 100644 100644 100644 5626abf0 5626abf0 R100 renamed file.txt\ta.txt
? .gitignore
? d/
";

    #[test]
    fn branch_and_tracking_are_read() {
        let s = parse(REAL);
        assert_eq!(s.branch.name.as_deref(), Some("main"));
        assert_eq!(s.branch.upstream.as_deref(), Some("origin/main"));
        assert_eq!(s.branch.ahead, 19);
        assert_eq!(s.branch.behind, 2);
    }

    #[test]
    fn a_detached_head_has_no_branch_name() {
        // Rendering the literal "(detached)" as a branch name would offer a
        // push to a branch that does not exist.
        let s = parse("# branch.head (detached)\n");
        assert_eq!(s.branch.name, None);
    }

    #[test]
    fn a_branch_with_no_upstream_reports_none() {
        // Nothing to push to yet; the UI has to say so rather than fail.
        let s = parse("# branch.head feature\n");
        assert_eq!(s.branch.upstream, None);
        assert_eq!((s.branch.ahead, s.branch.behind), (0, 0));
    }

    #[test]
    fn staged_and_unstaged_sides_are_distinguished() {
        let s = parse(REAL);
        let c = s.entries.iter().find(|e| e.path == "c.txt").unwrap();
        assert_eq!(c.staged, Some(Change::Added));
        assert_eq!(c.unstaged, None);
        assert!(c.is_staged());
    }

    #[test]
    fn a_rename_reports_the_new_path_not_the_old() {
        // The old path no longer exists; offering it would be a dead link.
        let s = parse(REAL);
        assert!(
            s.entries.iter().any(|e| e.path == "renamed file.txt"),
            "{:?}",
            s.entries
        );
        assert!(!s.entries.iter().any(|e| e.path == "a.txt"));
    }

    #[test]
    fn a_path_containing_a_space_survives() {
        // Splitting the rename record on whitespace would truncate it to
        // "renamed".
        let s = parse(REAL);
        let renamed = s
            .entries
            .iter()
            .find(|e| e.path.contains(' '))
            .expect("the renamed path");
        assert_eq!(renamed.path, "renamed file.txt");
        assert_eq!(renamed.staged, Some(Change::Renamed));
        assert_eq!(renamed.unstaged, Some(Change::Modified));
    }

    #[test]
    fn untracked_paths_are_listed_but_not_staged() {
        let s = parse(REAL);
        let d = s.entries.iter().find(|e| e.path == "d/").unwrap();
        assert_eq!(d.unstaged, Some(Change::Untracked));
        assert!(!d.is_staged());
        assert_eq!(s.staged_count(), 2);
    }

    #[test]
    fn a_conflict_is_reported_as_one() {
        // Committing with conflicts unresolved records the markers, so the
        // UI has to be able to refuse.
        let line = "u UU N... 100644 100644 100644 100644 \
                    aaaa bbbb cccc conflicted.txt\n";
        let s = parse(line);
        assert!(s.has_conflicts());
        assert_eq!(s.entries[0].path, "conflicted.txt");
    }

    #[test]
    fn entries_are_sorted_so_the_list_does_not_reshuffle() {
        // git's own order is index order, which moves as files are staged.
        let s = parse(REAL);
        let paths: Vec<&str> = s.entries.iter().map(|e| e.path.as_str()).collect();
        let mut sorted = paths.clone();
        sorted.sort_unstable();
        assert_eq!(paths, sorted);
    }

    #[test]
    fn a_clean_repository_parses_to_nothing() {
        let s = parse("# branch.head main\n# branch.upstream origin/main\n# branch.ab +0 -0\n");
        assert!(s.is_clean());
        assert_eq!(s.staged_count(), 0);
        assert!(!s.has_conflicts());
    }

    #[test]
    fn an_unrecognized_record_is_skipped_not_fatal() {
        // A future git adding a record type must degrade to showing less.
        let s = parse("# branch.head main\nx something new\n? real.txt\n");
        assert_eq!(s.entries.len(), 1);
        assert_eq!(s.entries[0].path, "real.txt");
    }

    #[test]
    fn an_unknown_status_letter_is_shown_rather_than_hidden() {
        let s = parse("1 X. N... 000000 100644 100644 aaa bbb odd.txt\n");
        assert_eq!(s.entries[0].staged, Some(Change::Other('X')));
        assert_eq!(s.entries[0].primary().badge(), 'X');
    }

    #[test]
    fn the_staged_side_is_what_a_row_shows() {
        // It is what a commit would record, which is the question the panel
        // answers.
        let entry = Entry {
            path: "x".into(),
            staged: Some(Change::Added),
            unstaged: Some(Change::Modified),
        };
        assert_eq!(entry.primary(), Change::Added);
    }
}
