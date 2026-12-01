//! Finding a project's session files on disk.
//!
//! Location (AGENTS.md § Sessions, `docs/pi-rpc/session-format.md`):
//!
//! ```text
//! ~/.pi/agent/sessions/--<path>--/<timestamp>_<session-id>.jsonl
//! ```
//!
//! `<path>` is the project cwd with its leading separator stripped and `/`, `\`
//! and `:` replaced by `-`.
//!
//! This module only ever reads. Sessions created in the Pi TUI must appear in
//! PiG, so discovery re-scans the directory rather than caching a registry.

use std::io;
use std::path::{Path, PathBuf};

use crate::session::entry::SessionTree;

/// Mangle a project path into Pi's session directory name.
///
/// Strips the leading separator, replaces `/`, `\` and `:` with `-`, and wraps
/// the result in `--` … `--`.
pub fn session_dir_name(project_path: &Path) -> String {
    let raw = project_path.to_string_lossy();
    let stripped = raw
        .strip_prefix('/')
        .or_else(|| raw.strip_prefix('\\'))
        .unwrap_or(&raw);
    let mangled: String = stripped
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' => '-',
            other => other,
        })
        .collect();
    format!("--{mangled}--")
}

/// Full path of a project's session directory under a given sessions root.
pub fn sessions_dir_for_project(sessions_root: &Path, project_path: &Path) -> PathBuf {
    sessions_root.join(session_dir_name(project_path))
}

/// One session file, with the metadata needed to render a chat list entry.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionFile {
    pub path: PathBuf,
    /// Session id parsed from the filename (the part after the first `_`).
    pub session_id: String,
    /// Raw timestamp prefix of the filename, e.g. `2026-11-30T17-41-44-568Z`.
    pub timestamp: String,
    /// Modification time, used for ordering when timestamps are unparseable.
    pub modified: Option<std::time::SystemTime>,
    pub size_bytes: u64,
}

impl SessionFile {
    /// Parse `<timestamp>_<session-id>.jsonl`.
    ///
    /// Splits at the **first** `_`, because session ids are UUIDs or caller
    /// supplied strings that may themselves contain `_`, while the timestamp
    /// prefix never does.
    pub fn from_path(path: &Path) -> Option<Self> {
        let stem = path.file_name()?.to_str()?.strip_suffix(".jsonl")?;
        let (timestamp, session_id) = stem.split_once('_')?;
        if timestamp.is_empty() || session_id.is_empty() {
            return None;
        }
        let meta = std::fs::metadata(path).ok();
        Some(Self {
            path: path.to_path_buf(),
            session_id: session_id.to_string(),
            timestamp: timestamp.to_string(),
            modified: meta.as_ref().and_then(|m| m.modified().ok()),
            size_bytes: meta.map(|m| m.len()).unwrap_or(0),
        })
    }

    /// Read and parse the whole file.
    ///
    /// Used for the chat list and when no child process is running; a live
    /// project reads its transcript through `get_entries` instead.
    pub fn read(&self) -> io::Result<SessionTree> {
        let text = std::fs::read_to_string(&self.path)?;
        Ok(SessionTree::parse(&text))
    }

    /// Chat metadata for list rendering, without holding the full transcript.
    pub fn read_summary(&self) -> io::Result<SessionSummary> {
        let tree = self.read()?;
        Ok(SessionSummary {
            session_id: tree
                .header
                .as_ref()
                .map(|h| h.id.clone())
                .unwrap_or_else(|| self.session_id.clone()),
            path: self.path.clone(),
            name: tree.name().map(str::to_owned),
            first_user_text: tree.first_user_text(),
            model: tree.model(),
            entry_count: tree.entries.len(),
            usage: tree.total_usage(),
            timestamp: self.timestamp.clone(),
            modified: self.modified,
            malformed_records: tree.malformed.len(),
        })
    }

    /// Display title: explicit name, else the first user message, else the id.
    pub fn title_from(summary: &SessionSummary) -> String {
        if let Some(name) = summary.name.as_deref().filter(|n| !n.trim().is_empty()) {
            return name.to_string();
        }
        if let Some(text) = summary.first_user_text.as_deref() {
            return first_line_truncated(text, 60);
        }
        summary.session_id.clone()
    }
}

/// Chat-list metadata for one session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSummary {
    pub session_id: String,
    pub path: PathBuf,
    pub name: Option<String>,
    pub first_user_text: Option<String>,
    pub model: Option<String>,
    pub entry_count: usize,
    pub usage: crate::rpc::message::Usage,
    pub timestamp: String,
    pub modified: Option<std::time::SystemTime>,
    /// Non-zero means the file had records PiG could not decode.
    pub malformed_records: usize,
}

/// A scan of one project's session directory.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionIndex {
    pub dir: PathBuf,
    /// Newest first.
    pub files: Vec<SessionFile>,
}

impl SessionIndex {
    /// Scan a project's session directory.
    ///
    /// A missing directory is normal — it simply means the project has no
    /// sessions yet — and yields an empty index, not an error.
    pub fn scan(sessions_root: &Path, project_path: &Path) -> io::Result<Self> {
        let dir = sessions_dir_for_project(sessions_root, project_path);
        let read_dir = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    dir,
                    files: Vec::new(),
                })
            }
            Err(e) => return Err(e),
        };

        let mut files: Vec<SessionFile> = read_dir
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
            .filter_map(|p| SessionFile::from_path(&p))
            .collect();

        // Filename timestamps sort lexicographically because the format is
        // zero-padded ISO-8601; mtime breaks ties for identical prefixes.
        files.sort_by(|a, b| {
            b.timestamp
                .cmp(&a.timestamp)
                .then_with(|| b.modified.cmp(&a.modified))
        });

        Ok(Self { dir, files })
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn find(&self, session_id: &str) -> Option<&SessionFile> {
        self.files.iter().find(|f| f.session_id == session_id)
    }
}

/// Longest session name PiG will submit.
///
/// Pi itself imposes no limit (a 300-character name was accepted and stored
/// verbatim), but a name is a sidebar row title, so an unbounded one is a UI
/// problem rather than a protocol one.
pub const MAX_SESSION_NAME_CHARS: usize = 120;

/// Why a proposed chat name cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    /// Pi rejects an empty or whitespace-only name with
    /// `"Session name cannot be empty"`, so PiG catches it first rather than
    /// surfacing a failed command.
    #[error("A chat name cannot be empty")]
    Empty,
    #[error("A chat name cannot be longer than {MAX_SESSION_NAME_CHARS} characters")]
    TooLong,
}

/// Validate and normalize a chat name for `set_session_name`.
///
/// Trims, matching what Pi does with a padded name (`"  Padded  "` is stored
/// as `"Padded"`), so the name PiG shows is the name Pi keeps.
pub fn validate_session_name(name: &str) -> Result<String, NameError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(NameError::Empty);
    }
    if trimmed.chars().count() > MAX_SESSION_NAME_CHARS {
        return Err(NameError::TooLong);
    }
    Ok(trimmed.to_string())
}

fn first_line_truncated(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let truncated: String = line.chars().take(max_chars).collect();
    format!("{}…", truncated.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mangles_unix_project_path() {
        assert_eq!(
            session_dir_name(Path::new("/home/radim/dev/PiG")),
            "--home-radim-dev-PiG--"
        );
    }

    #[test]
    fn mangles_root_and_colons() {
        assert_eq!(session_dir_name(Path::new("/home/radim")), "--home-radim--");
        assert_eq!(
            session_dir_name(Path::new("/mnt/c:/work")),
            "--mnt-c--work--"
        );
    }

    #[test]
    fn parses_session_filename() {
        let f = SessionFile::from_path(Path::new(
            "/s/--p--/2026-11-30T17-41-44-568Z_01a22d8c-61f8-76d2-84ef-d1006a3961c7.jsonl",
        ))
        .unwrap();
        assert_eq!(f.timestamp, "2026-11-30T17-41-44-568Z");
        assert_eq!(f.session_id, "01a22d8c-61f8-76d2-84ef-d1006a3961c7");
    }

    #[test]
    fn session_id_may_contain_underscores() {
        let f = SessionFile::from_path(Path::new("/s/--p--/2026-01-01T00-00-00-000Z_my_id.jsonl"))
            .unwrap();
        assert_eq!(f.session_id, "my_id");
    }

    #[test]
    fn rejects_non_session_filenames() {
        assert!(SessionFile::from_path(Path::new("/s/--p--/notes.txt")).is_none());
        assert!(SessionFile::from_path(Path::new("/s/--p--/no-underscore.jsonl")).is_none());
    }

    #[test]
    fn missing_session_dir_is_empty_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let idx = SessionIndex::scan(dir.path(), Path::new("/no/such/project")).unwrap();
        assert!(idx.is_empty());
    }

    fn write_session(root: &Path, project: &Path, filename: &str, body: &str) -> PathBuf {
        let dir = sessions_dir_for_project(root, project);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(filename);
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn scan_lists_newest_first_and_ignores_other_files() {
        let tmp = tempfile::tempdir().unwrap();
        let project = Path::new("/home/u/proj");
        write_session(
            tmp.path(),
            project,
            "2026-01-01T00-00-00-000Z_old.jsonl",
            "",
        );
        write_session(
            tmp.path(),
            project,
            "2026-06-01T00-00-00-000Z_new.jsonl",
            "",
        );
        let dir = sessions_dir_for_project(tmp.path(), project);
        std::fs::write(dir.join("README.md"), "ignore me").unwrap();

        let idx = SessionIndex::scan(tmp.path(), project).unwrap();
        let ids: Vec<&str> = idx.files.iter().map(|f| f.session_id.as_str()).collect();
        assert_eq!(ids, vec!["new", "old"]);
        assert!(idx.find("old").is_some());
        assert!(idx.find("nope").is_none());
    }

    #[test]
    fn summary_prefers_explicit_name_then_first_user_text() {
        let tmp = tempfile::tempdir().unwrap();
        let project = Path::new("/home/u/proj");
        let body = r#"{"type":"session","version":3,"id":"sess-9","timestamp":"t","cwd":"/home/u/proj"}
{"type":"message","id":"a","parentId":null,"timestamp":"t","message":{"role":"user","content":"Fix the parser\nsecond line","timestamp":1}}
"#;
        let path = write_session(
            tmp.path(),
            project,
            "2026-01-01T00-00-00-000Z_sess-9.jsonl",
            body,
        );

        let f = SessionFile::from_path(&path).unwrap();
        let summary = f.read_summary().unwrap();
        assert_eq!(summary.session_id, "sess-9");
        assert_eq!(summary.entry_count, 1);
        assert_eq!(SessionFile::title_from(&summary), "Fix the parser");

        let named = SessionSummary {
            name: Some("My chat".into()),
            ..summary
        };
        assert_eq!(SessionFile::title_from(&named), "My chat");
    }

    #[test]
    fn long_title_is_truncated_with_ellipsis() {
        let summary = SessionSummary {
            session_id: "s".into(),
            path: PathBuf::new(),
            name: None,
            first_user_text: Some("x".repeat(100)),
            model: None,
            entry_count: 0,
            usage: Default::default(),
            timestamp: String::new(),
            modified: None,
            malformed_records: 0,
        };
        let title = SessionFile::title_from(&summary);
        assert_eq!(title.chars().count(), 61);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn blank_names_are_rejected_before_reaching_pi() {
        // Pi answers `success: false` for these; catching them here turns a
        // failed command into an inline message.
        assert_eq!(validate_session_name(""), Err(NameError::Empty));
        assert_eq!(validate_session_name("   "), Err(NameError::Empty));
        assert_eq!(validate_session_name("\t\n"), Err(NameError::Empty));
    }

    #[test]
    fn names_are_trimmed_to_match_what_pi_stores() {
        assert_eq!(validate_session_name("  Padded  ").unwrap(), "Padded");
        assert_eq!(validate_session_name("Plain").unwrap(), "Plain");
    }

    #[test]
    fn overlong_names_are_refused() {
        let ok = "x".repeat(MAX_SESSION_NAME_CHARS);
        assert_eq!(validate_session_name(&ok).unwrap(), ok);

        let too_long = "x".repeat(MAX_SESSION_NAME_CHARS + 1);
        assert_eq!(validate_session_name(&too_long), Err(NameError::TooLong));
    }

    #[test]
    fn length_is_counted_in_characters_not_bytes() {
        // Multi-byte names must not be refused early.
        let name = "\u{e1}".repeat(MAX_SESSION_NAME_CHARS);
        assert!(
            name.len() > MAX_SESSION_NAME_CHARS,
            "test needs multi-byte chars"
        );
        assert!(validate_session_name(&name).is_ok());
    }

    #[test]
    fn title_falls_back_to_session_id() {
        let summary = SessionSummary {
            session_id: "sess-id".into(),
            path: PathBuf::new(),
            name: None,
            first_user_text: None,
            model: None,
            entry_count: 0,
            usage: Default::default(),
            timestamp: String::new(),
            modified: None,
            malformed_records: 0,
        };
        assert_eq!(SessionFile::title_from(&summary), "sess-id");
    }
}
