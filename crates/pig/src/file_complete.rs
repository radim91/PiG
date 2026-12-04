//! Completing `@path` references in the composer.
//!
//! **Measured against pi 1.6.1:** `@file` is a CLI/TUI feature, not a protocol
//! one. A prompt containing `@thing.txt` reaches the model verbatim over RPC —
//! the file is neither read nor attached:
//!
//! ```text
//! USER: [{'type': 'text', 'text': 'What is the value in @thing.txt? …'}]
//! ```
//!
//! So PiG resolves the reference itself. It sends the **path**, not the
//! contents: the agent has `read`, `grep` and `ls` and can take only the part
//! it needs, whereas inlining a file spends context on the whole thing before
//! anyone knows which part matters. Directories are offered for the same
//! reason — "look at `src/ui/`" is a useful thing to say, and only a path can
//! express it.
//!
//! Kept free of GTK so the scan and match rules are testable headlessly.

use std::path::{Path, PathBuf};

/// Directories never worth offering.
///
/// Measured in this repository: 21,269 files in total, 95 outside `target/`
/// and `.git/`. Without this the popover is unusable and the scan is slow
/// enough to stall the UI thread.
const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    "dist",
    "build",
    ".next",
    ".cache",
    "vendor",
    ".godot",
];

/// How deep to walk. A project laid out more deeply than this is not helped
/// by a flat list anyway.
const MAX_DEPTH: usize = 8;

/// How many entries the scan collects before giving up.
///
/// A guard against a directory nobody expected — a dataset, an extracted
/// archive — rather than a display limit; the popover caps separately.
const SCAN_LIMIT: usize = 20_000;

/// One completion candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Path relative to the project root, which is what gets inserted.
    pub path: String,
    pub is_dir: bool,
}

/// Collect the files and directories under `root` worth offering.
///
/// Sorted so the order does not depend on directory iteration: directories
/// first — they are fewer and narrow the search — then by path.
pub fn scan(root: &Path) -> Vec<Candidate> {
    let mut out = Vec::new();

    let walker = walkdir::WalkDir::new(root)
        .max_depth(MAX_DEPTH)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| !is_skipped(e));

    for entry in walker.flatten() {
        if entry.depth() == 0 {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        let Some(path) = relative.to_str() else {
            // A name that is not UTF-8 cannot be typed into the composer
            // anyway, so offering it would only mislead.
            continue;
        };
        out.push(Candidate {
            path: path.to_string(),
            is_dir: entry.file_type().is_dir(),
        });
        if out.len() >= SCAN_LIMIT {
            tracing::warn!(
                root = %root.display(),
                limit = SCAN_LIMIT,
                "stopped scanning for @ completions"
            );
            break;
        }
    }

    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.path.cmp(&b.path)));
    out
}

fn is_skipped(entry: &walkdir::DirEntry) -> bool {
    if entry.depth() == 0 {
        return false;
    }
    let Some(name) = entry.file_name().to_str() else {
        return true;
    };
    if !entry.file_type().is_dir() {
        return false;
    }
    SKIP_DIRS.contains(&name)
}

/// The `@` reference being typed at `cursor`, if any.
///
/// Returns the text between the `@` and the cursor. `None` when the cursor is
/// not inside a reference — which is most of the time, so the popover stays
/// out of the way.
///
/// A reference ends at whitespace: paths with spaces are not completable this
/// way, and treating a space as part of one would keep the popover open for
/// the rest of the message.
pub fn active_query(text: &str, cursor: usize) -> Option<&str> {
    let cursor = cursor.min(text.len());
    let before = text.get(..cursor)?;
    let at = before.rfind('@')?;

    // `foo@bar.com` is an email, not a reference: an `@` only starts one at
    // the beginning or after whitespace.
    let preceded_ok = at == 0
        || before[..at]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace);
    if !preceded_ok {
        return None;
    }

    let query = &before[at + 1..];
    if query.chars().any(char::is_whitespace) {
        return None;
    }
    Some(query)
}

/// Candidates matching `query`, best first.
///
/// Matching is case-insensitive and substring-based rather than prefix-only:
/// a file is usually remembered by its name, not by the directory it sits in,
/// so `main` has to find `crates/pig/src/main.rs`.
pub fn matches<'a>(query: &str, candidates: &'a [Candidate], limit: usize) -> Vec<&'a Candidate> {
    let needle = query.to_lowercase();

    let mut scored: Vec<(u8, &Candidate)> = candidates
        .iter()
        .filter_map(|c| {
            if needle.is_empty() {
                return Some((2, c));
            }
            let lower = c.path.to_lowercase();
            let name = file_name_of(&lower);
            // Ranked so the file whose *name* matches beats one that merely
            // has the text somewhere in its directory path.
            if name.starts_with(&needle) {
                Some((0, c))
            } else if name.contains(&needle) {
                Some((1, c))
            } else if lower.contains(&needle) {
                Some((2, c))
            } else {
                None
            }
        })
        .collect();

    // Stable within a rank: `scan` already ordered them, and a list that
    // reshuffles between keystrokes is hard to aim at.
    scored.sort_by_key(|(rank, _)| *rank);
    scored.into_iter().map(|(_, c)| c).take(limit).collect()
}

fn file_name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Replace the reference under the cursor with `path`, returning the new text
/// and where the cursor should land.
///
/// A trailing space is added so the next word does not extend the reference,
/// and a directory keeps its `/` so it reads as one.
pub fn accept(text: &str, cursor: usize, candidate: &Candidate) -> (String, usize) {
    let cursor = cursor.min(text.len());
    let Some(before) = text.get(..cursor) else {
        return (text.to_string(), cursor);
    };
    let Some(at) = before.rfind('@') else {
        return (text.to_string(), cursor);
    };

    let suffix = if candidate.is_dir { "/ " } else { " " };
    let replacement = format!("@{}{suffix}", candidate.path);
    let mut out = String::with_capacity(text.len() + replacement.len());
    out.push_str(&text[..at]);
    out.push_str(&replacement);
    let new_cursor = out.len();
    out.push_str(&text[cursor..]);
    (out, new_cursor)
}

/// Absolute paths for the `@` references in a message.
///
/// Used to tell the agent what the user pointed at. A reference to something
/// that does not exist is dropped rather than sent: it is a typo, and naming
/// a missing file would send the agent looking for it.
pub fn referenced_paths(text: &str, root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for token in text.split_whitespace() {
        let Some(rest) = token.strip_prefix('@') else {
            continue;
        };
        let rest = rest.trim_end_matches(['.', ',', ';', ':', ')']);
        if rest.is_empty() {
            continue;
        }
        let full = root.join(rest.trim_end_matches('/'));
        if full.exists() && !out.contains(&full) {
            out.push(full);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(path: &str, is_dir: bool) -> Candidate {
        Candidate {
            path: path.into(),
            is_dir,
        }
    }

    #[test]
    fn a_query_is_recognised_only_inside_a_reference() {
        assert_eq!(active_query("look at @src", 12), Some("src"));
        assert_eq!(active_query("@", 1), Some(""));
        // Not a reference at all.
        assert_eq!(active_query("look at src", 11), None);
        // An email is not a reference.
        assert_eq!(active_query("mail me@example.com", 19), None);
        // Once a space is typed the reference is finished.
        assert_eq!(active_query("@src/main.rs and then", 21), None);
    }

    #[test]
    fn the_query_follows_the_cursor_not_the_end_of_the_line() {
        // Editing mid-message must complete the reference being edited.
        let text = "@src plus more";
        assert_eq!(active_query(text, 4), Some("src"));
        assert_eq!(active_query(text, 2), Some("s"));
    }

    #[test]
    fn a_name_match_outranks_a_directory_match() {
        // `main` should find main.rs, not every file under a `main/` folder.
        let candidates = vec![
            candidate("main/other.rs", false),
            candidate("crates/pig/src/main.rs", false),
        ];
        let got = matches("main", &candidates, 10);
        assert_eq!(got[0].path, "crates/pig/src/main.rs");
    }

    #[test]
    fn matching_is_case_insensitive_and_not_prefix_only() {
        let candidates = vec![candidate("crates/pig/src/Main.rs", false)];
        assert_eq!(matches("main", &candidates, 10).len(), 1);
        assert_eq!(matches("MAIN", &candidates, 10).len(), 1);
        // Found by a fragment of the directory too.
        assert_eq!(matches("pig/src", &candidates, 10).len(), 1);
    }

    #[test]
    fn an_empty_query_offers_everything_up_to_the_limit() {
        let candidates: Vec<Candidate> = (0..50)
            .map(|i| candidate(&format!("f{i}.rs"), false))
            .collect();
        assert_eq!(matches("", &candidates, 10).len(), 10);
    }

    #[test]
    fn a_query_matching_nothing_returns_nothing() {
        let candidates = vec![candidate("src/main.rs", false)];
        assert!(matches("nonexistent-xyz", &candidates, 10).is_empty());
    }

    #[test]
    fn accepting_replaces_the_reference_and_leaves_a_space() {
        // Without the trailing space the next word would extend the
        // reference and the popover would stay open.
        let (text, cursor) = accept("look at @ma", 11, &candidate("src/main.rs", false));
        assert_eq!(text, "look at @src/main.rs ");
        assert_eq!(cursor, text.len());
    }

    #[test]
    fn accepting_a_directory_keeps_its_slash() {
        let (text, _) = accept("@ui", 3, &candidate("crates/pig/src/ui", true));
        assert_eq!(text, "@crates/pig/src/ui/ ");
    }

    #[test]
    fn accepting_mid_message_keeps_the_rest() {
        let (text, cursor) = accept("@ma and more", 3, &candidate("src/main.rs", false));
        assert_eq!(text, "@src/main.rs  and more");
        // The cursor sits after the inserted reference, not at the end.
        assert_eq!(&text[..cursor], "@src/main.rs ");
    }

    /// Timing against this repository, which is the case that matters:
    /// 21,269 files in total, 95 outside target/ and .git/.
    #[test]
    fn scanning_a_real_project_is_fast_and_small() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        if !root.join("Cargo.toml").exists() {
            return;
        }
        let started = std::time::Instant::now();
        let found = scan(root);
        let elapsed = started.elapsed();
        eprintln!("scanned {} entries in {elapsed:?}", found.len());

        // The scan runs on the UI thread when the popover opens, so this is
        // a real budget, not a nicety.
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "scan took {elapsed:?}"
        );
        assert!(
            found.len() < 2000,
            "{} entries — a skip rule is missing",
            found.len()
        );
        assert!(found.iter().any(|c| c.path.ends_with("src/main.rs")));
    }

    #[test]
    fn scanning_skips_the_directories_that_make_it_useless() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join(".git/objects")).unwrap();
        std::fs::write(root.join("src/main.rs"), "").unwrap();
        std::fs::write(root.join("target/debug/binary"), "").unwrap();
        std::fs::write(root.join(".git/objects/abc"), "").unwrap();
        std::fs::write(root.join("README.md"), "").unwrap();

        let found: Vec<String> = scan(root).into_iter().map(|c| c.path).collect();
        assert!(found.contains(&"src/main.rs".to_string()));
        assert!(found.contains(&"README.md".to_string()));
        assert!(
            !found.iter().any(|p| p.starts_with("target")),
            "target was scanned: {found:?}"
        );
        assert!(
            !found.iter().any(|p| p.starts_with(".git")),
            ".git was scanned: {found:?}"
        );
    }

    #[test]
    fn directories_are_offered_and_sorted_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("a.txt"), "").unwrap();

        let found = scan(root);
        assert_eq!(found[0].path, "src");
        assert!(found[0].is_dir);
        assert!(found.iter().any(|c| c.path == "a.txt" && !c.is_dir));
    }

    #[test]
    fn referenced_paths_resolve_against_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), "").unwrap();

        let got = referenced_paths("look at @src/main.rs and @src/", root);
        assert_eq!(got, vec![root.join("src/main.rs"), root.join("src")]);
    }

    #[test]
    fn a_reference_to_something_missing_is_dropped() {
        // A typo must not send the agent hunting for a file that is not
        // there.
        let dir = tempfile::tempdir().unwrap();
        assert!(referenced_paths("@nope.rs", dir.path()).is_empty());
    }

    #[test]
    fn trailing_punctuation_is_not_part_of_the_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "").unwrap();
        assert_eq!(
            referenced_paths("see @a.rs, please", dir.path()),
            vec![dir.path().join("a.rs")]
        );
    }

    #[test]
    fn the_same_reference_twice_resolves_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "").unwrap();
        assert_eq!(referenced_paths("@a.rs then @a.rs", dir.path()).len(), 1);
    }
}
