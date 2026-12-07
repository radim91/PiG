//! The chat list for one project: Pi sessions, newest first.
//!
//! Plain Rust so the ordering/labelling rules are unit tested without a display
//! server. Reading the session store is `pi-client`'s job; this module only
//! decides what the sidebar shows.

use std::path::{Path, PathBuf};

use pi_client::session::discovery::{SessionFile, SessionSummary};
use pi_client::session::SessionIndex;

/// Summaries of session files that have already been read.
///
/// Keyed by path, validated by mtime *and* size: a rewritten file of the same
/// length that somehow kept its mtime is not something this has to survive,
/// but a file appended to — which is what an active chat is — changes both.
#[derive(Debug, Default)]
pub struct SummaryCache {
    entries: std::collections::HashMap<PathBuf, CachedEntry>,
    /// How many summaries the last scan reused, for the self-test.
    pub hits: usize,
    /// How many it had to read.
    pub misses: usize,
}

#[derive(Debug)]
struct CachedEntry {
    modified: Option<std::time::SystemTime>,
    size_bytes: u64,
    entry: ChatEntry,
}

impl SummaryCache {
    fn get(&mut self, file: &SessionFile) -> Option<&ChatEntry> {
        let cached = self.entries.get(&file.path)?;
        if cached.modified != file.modified || cached.size_bytes != file.size_bytes {
            self.misses += 1;
            return None;
        }
        self.hits += 1;
        Some(&cached.entry)
    }

    fn put(&mut self, file: &SessionFile, entry: &ChatEntry) {
        self.misses += 1;
        self.entries.insert(
            file.path.clone(),
            CachedEntry {
                modified: file.modified,
                size_bytes: file.size_bytes,
                entry: entry.clone(),
            },
        );
    }

    /// Drop everything, e.g. when a file is known to have been rewritten in a
    /// way the mtime cannot be trusted for.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// One row in a project's chat list.
///
/// A session has two ids: the one in its file header and the one in its
/// filename. They normally agree, but a file copied or renamed outside Pi can
/// make them diverge, so lookups accept either.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatEntry {
    /// Id from the session header, authoritative for `switch_session`.
    pub session_id: String,
    /// Id parsed from the filename.
    pub file_id: String,
    pub path: PathBuf,
    /// Explicit name, else the first user message, else the id.
    pub title: String,
    /// Model and size, shown as the row subtitle.
    pub subtitle: String,
    /// Raw filename timestamp, used for ordering.
    pub timestamp: String,
    /// Non-zero means the file had records PiG could not decode.
    pub malformed_records: usize,
    /// Hidden from the sidebar by the user. The session file is untouched.
    pub archived: bool,
    /// Token usage for this chat, summed from its session file. The only
    /// source for chats with no running child, which is most of them.
    pub usage: pi_client::rpc::Usage,
    /// When the session file was last written.
    ///
    /// Separate from `timestamp`, which comes from the filename and records
    /// when the chat was *created*. A chat started days ago and worked on
    /// today sorts as days old by that measure, which made the Recent section
    /// miss the chat actually in use.
    pub modified: std::time::SystemTime,
}

impl ChatEntry {
    fn from_summary(summary: SessionSummary, file_id: String) -> Self {
        let title = SessionFile::title_from(&summary);
        let path = summary.path;
        Self {
            session_id: summary.session_id,
            file_id,
            path: path.clone(),
            title,
            subtitle: subtitle_for(&summary.model, summary.entry_count),
            timestamp: summary.timestamp,
            malformed_records: summary.malformed_records,
            usage: summary.usage,
            archived: false,
            modified: std::fs::metadata(&path)
                .and_then(|m| m.modified())
                // No mtime (a filesystem without one, a file removed between
                // the scan and here): fall back to the epoch so it sorts
                // last rather than first.
                .unwrap_or(std::time::UNIX_EPOCH),
        }
    }

    /// Whether this entry is identified by `id`, under either id.
    pub fn matches(&self, id: &str) -> bool {
        self.session_id == id || self.file_id == id
    }
}

fn subtitle_for(model: &Option<String>, entries: usize) -> String {
    let messages = format!("{entries} entr{}", if entries == 1 { "y" } else { "ies" });
    match model {
        // Show only the model id: the provider prefix is noise in a narrow list.
        Some(m) => {
            let short = m.rsplit('/').next().unwrap_or(m);
            format!("{short} · {messages}")
        }
        None => messages,
    }
}

/// A project's chats, newest first.
///
/// `entries` holds only what the sidebar shows; archived chats are kept
/// separately so they can be listed and restored, but never clutter the list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatList {
    pub entries: Vec<ChatEntry>,
    /// Chats the user has archived, newest first.
    pub archived: Vec<ChatEntry>,
    /// Files that could not be read at all, with the reason.
    pub unreadable: Vec<(PathBuf, String)>,
}

impl ChatList {
    /// Scan a project's session directory.
    ///
    /// A project with no sessions yet is an empty list, not an error. Files
    /// that fail to read are collected rather than dropped, so the caller can
    /// report them instead of silently showing a short list.
    pub fn scan(sessions_root: &Path, project_path: &Path) -> std::io::Result<Self> {
        Self::scan_with_archive(sessions_root, project_path, &[])
    }

    /// Scan through a cache shared across calls.
    pub fn scan_with_cache(
        cache: &mut SummaryCache,
        sessions_root: &Path,
        project_path: &Path,
        archived: &[String],
    ) -> std::io::Result<Self> {
        Self::scan_cached(cache, sessions_root, project_path, archived)
    }

    /// Scan, hiding the chats whose session id appears in `archived`.
    ///
    /// Matching accepts either id a chat is known by, because a file renamed
    /// outside Pi can make its header id and filename id diverge; an archived
    /// chat must stay hidden either way.
    pub fn scan_with_archive(
        sessions_root: &Path,
        project_path: &Path,
        archived: &[String],
    ) -> std::io::Result<Self> {
        Self::scan_cached(
            &mut SummaryCache::default(),
            sessions_root,
            project_path,
            archived,
        )
    }

    /// Scan, reusing summaries of files that have not changed.
    fn scan_cached(
        cache: &mut SummaryCache,
        sessions_root: &Path,
        project_path: &Path,
        archived: &[String],
    ) -> std::io::Result<Self> {
        let index = SessionIndex::scan(sessions_root, project_path)?;

        let mut entries = Vec::new();
        let mut archived_entries = Vec::new();
        let mut unreadable = Vec::new();
        for file in &index.files {
            // Parsing a session file costs proportionally to its size: 93ms
            // for this project's 13 chats, measured in a release build, and
            // the Recent section rescans *every* project — 139ms on the UI
            // thread, on every run start and every run that settles. A file
            // whose mtime and size are unchanged cannot have a different
            // summary, so it is read once.
            if let Some(entry) = cache.get(file) {
                let mut entry = entry.clone();
                entry.archived = archived.iter().any(|id| entry.matches(id));
                if entry.archived {
                    archived_entries.push(entry);
                } else {
                    entries.push(entry);
                }
                continue;
            }
            match file.read_summary() {
                Ok(summary) => {
                    let mut entry = ChatEntry::from_summary(summary, file.session_id.clone());
                    cache.put(file, &entry);
                    entry.archived = archived.iter().any(|id| entry.matches(id));
                    if entry.archived {
                        archived_entries.push(entry);
                    } else {
                        entries.push(entry);
                    }
                }
                Err(e) => unreadable.push((file.path.clone(), e.to_string())),
            }
        }

        // SessionIndex already sorts newest first; keep that order.
        Ok(Self {
            entries,
            archived: archived_entries,
            unreadable,
        })
    }

    pub fn archived_count(&self) -> usize {
        self.archived.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn get(&self, idx: usize) -> Option<&ChatEntry> {
        self.entries.get(idx)
    }

    pub fn find(&self, session_id: &str) -> Option<&ChatEntry> {
        self.entries.iter().find(|e| e.matches(session_id))
    }

    /// Index of a session, for restoring the last-opened chat from `state.toml`.
    pub fn position(&self, session_id: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.matches(session_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, project: &Path, filename: &str, body: &str) {
        let dir = pi_client::session::sessions_dir_for_project(root, project);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(filename), body).unwrap();
    }

    const PROJECT: &str = "/home/u/proj";

    /// A session file whose header id matches `id`, as pi writes them.
    fn session_body_with_id(id: &str, name: Option<&str>, user: &str) -> String {
        let mut out = format!(
            r#"{{"type":"session","version":3,"id":"{id}","timestamp":"t","cwd":"/home/u/proj"}}
"#
        );
        out.push_str(&format!(
            r#"{{"type":"message","id":"a","parentId":null,"timestamp":"t","message":{{"role":"user","content":"{user}","timestamp":1}}}}
"#
        ));
        out.push_str(
            r#"{"type":"message","id":"b","parentId":"a","timestamp":"t","message":{"role":"assistant","content":[{"type":"text","text":"hi"}],"provider":"anthropic","model":"claude-sonnet-4-5","stopReason":"stop","usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":2,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},"timestamp":2}}
"#,
        );
        if let Some(n) = name {
            out.push_str(&format!(
                r#"{{"type":"session_info","id":"c","parentId":"b","timestamp":"t","name":"{n}"}}
"#
            ));
        }
        out
    }

    fn session_body(name: Option<&str>, user: &str) -> String {
        session_body_with_id("sess", name, user)
    }

    #[test]
    fn project_without_sessions_yields_an_empty_list() {
        let tmp = tempfile::tempdir().unwrap();
        let list = ChatList::scan(tmp.path(), Path::new("/no/such")).unwrap();
        assert!(list.is_empty());
        assert!(list.unreadable.is_empty());
    }

    #[test]
    fn a_cached_summary_is_reused_until_the_file_changes() {
        // Parsing dominates the scan (93ms for this project's 13 chats,
        // release build), and the Recent section rescans every project on
        // every run start and settle. A file that has not changed must not be
        // read again — and one that has must not be served from the cache.
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_sess.jsonl",
            &session_body(Some("first"), "hello"),
        );

        let mut cache = SummaryCache::default();
        let first = ChatList::scan_with_cache(&mut cache, tmp.path(), p, &[]).unwrap();
        assert_eq!(cache.misses, 1, "the first scan must read the file");
        assert_eq!(cache.hits, 0);
        assert_eq!(first.entries[0].title, "first");

        let again = ChatList::scan_with_cache(&mut cache, tmp.path(), p, &[]).unwrap();
        assert_eq!(cache.hits, 1, "an unchanged file must be reused");
        assert_eq!(again.entries, first.entries);

        // Rewritten: size and mtime both move, so the summary is read again
        // and the new name shows.
        std::thread::sleep(std::time::Duration::from_millis(10));
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_sess.jsonl",
            &session_body(Some("renamed later"), "hello"),
        );
        let fresh = ChatList::scan_with_cache(&mut cache, tmp.path(), p, &[]).unwrap();
        assert_eq!(fresh.entries[0].title, "renamed later");
        assert_eq!(cache.hits, 1, "a changed file must not be served stale");
    }

    #[test]
    fn an_archived_chat_is_still_hidden_when_its_summary_is_cached() {
        // The archive flag is not part of the summary: it comes from
        // `projects.toml` and can change between two scans of the same file.
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_sess.jsonl",
            &session_body(None, "hello"),
        );

        let mut cache = SummaryCache::default();
        let listed = ChatList::scan_with_cache(&mut cache, tmp.path(), p, &[]).unwrap();
        assert_eq!(listed.entries.len(), 1);
        assert!(listed.archived.is_empty());

        let hidden =
            ChatList::scan_with_cache(&mut cache, tmp.path(), p, &["sess".to_string()]).unwrap();
        assert!(cache.hits > 0, "the summary must have come from the cache");
        assert!(hidden.entries.is_empty());
        assert_eq!(hidden.archived.len(), 1);
    }

    #[test]
    fn chats_are_listed_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_old.jsonl",
            &session_body(None, "older"),
        );
        write(
            tmp.path(),
            p,
            "2026-06-01T00-00-00-000Z_new.jsonl",
            &session_body(None, "newer"),
        );

        let list = ChatList::scan(tmp.path(), p).unwrap();
        let ids: Vec<&str> = list.entries.iter().map(|e| e.file_id.as_str()).collect();
        assert_eq!(ids, vec!["new", "old"]);
    }

    /// A file whose name disagrees with its header must still be findable by
    /// either id, and `switch_session` must use the header's.
    #[test]
    fn lookup_accepts_both_header_and_filename_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_renamed.jsonl",
            &session_body(None, "hi"),
        );
        let list = ChatList::scan(tmp.path(), p).unwrap();
        let entry = &list.entries[0];
        assert_eq!(entry.session_id, "sess", "header id wins for switching");
        assert_eq!(entry.file_id, "renamed");
        assert!(list.find("sess").is_some());
        assert!(list.find("renamed").is_some());
    }

    #[test]
    fn title_prefers_session_name_then_first_message() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_named.jsonl",
            &session_body_with_id("named", Some("Refactor auth"), "whatever"),
        );
        write(
            tmp.path(),
            p,
            "2026-02-01T00-00-00-000Z_unnamed.jsonl",
            &session_body_with_id("unnamed", None, "Fix the parser"),
        );

        let list = ChatList::scan(tmp.path(), p).unwrap();
        assert_eq!(list.find("named").unwrap().title, "Refactor auth");
        assert_eq!(list.find("unnamed").unwrap().title, "Fix the parser");
    }

    #[test]
    fn subtitle_shows_bare_model_id_and_entry_count() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_s.jsonl",
            &session_body(None, "hi"),
        );
        let list = ChatList::scan(tmp.path(), p).unwrap();
        let sub = &list.entries[0].subtitle;
        assert!(sub.starts_with("claude-sonnet-4-5"), "{sub}");
        assert!(sub.contains("2 entries"), "{sub}");
    }

    #[test]
    fn singular_entry_count_reads_correctly() {
        assert_eq!(subtitle_for(&None, 1), "1 entry");
        assert_eq!(subtitle_for(&None, 0), "0 entries");
    }

    #[test]
    fn position_locates_a_session_for_state_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_a.jsonl",
            &session_body_with_id("a", None, "a"),
        );
        write(
            tmp.path(),
            p,
            "2026-02-01T00-00-00-000Z_b.jsonl",
            &session_body_with_id("b", None, "b"),
        );
        let list = ChatList::scan(tmp.path(), p).unwrap();
        assert_eq!(list.position("b"), Some(0));
        assert_eq!(list.position("a"), Some(1));
        assert_eq!(list.position("missing"), None);
    }

    #[test]
    fn entries_carry_usage_from_the_session_file() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_s.jsonl",
            &session_body(None, "hi"),
        );
        let list = ChatList::scan(tmp.path(), p).unwrap();
        // The fixture's assistant message reports 2 total tokens.
        assert_eq!(list.entries[0].usage.total_tokens, 2);
    }

    #[test]
    fn archived_chats_are_kept_out_of_the_sidebar_list() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_keep.jsonl",
            &session_body_with_id("keep", None, "keep me"),
        );
        write(
            tmp.path(),
            p,
            "2026-02-01T00-00-00-000Z_hide.jsonl",
            &session_body_with_id("hide", None, "hide me"),
        );

        let list = ChatList::scan_with_archive(tmp.path(), p, &["hide".to_string()]).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list.entries[0].session_id, "keep");
        assert_eq!(list.archived_count(), 1);
        assert_eq!(list.archived[0].session_id, "hide");
        assert!(list.archived[0].archived);
        // The archived chat is still findable, just not listed.
        assert!(
            list.find("hide").is_none(),
            "find() searches the visible list"
        );
    }

    /// A file renamed outside Pi can make its header id and filename id
    /// diverge; an archived chat must stay hidden under either.
    #[test]
    fn archiving_matches_either_id() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_renamed.jsonl",
            &session_body_with_id("original", None, "hi"),
        );

        for id in ["original", "renamed"] {
            let list = ChatList::scan_with_archive(tmp.path(), p, &[id.to_string()]).unwrap();
            assert_eq!(list.len(), 0, "archived by {id}");
            assert_eq!(list.archived_count(), 1);
        }
    }

    #[test]
    fn archiving_an_unknown_id_hides_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_s.jsonl",
            &session_body(None, "hi"),
        );
        let list = ChatList::scan_with_archive(tmp.path(), p, &["nope".into()]).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list.archived_count(), 0);
    }

    #[test]
    fn scanning_without_an_archive_shows_everything() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_s.jsonl",
            &session_body(None, "hi"),
        );
        let list = ChatList::scan(tmp.path(), p).unwrap();
        assert_eq!(list.len(), 1);
        assert!(list.archived.is_empty());
        assert!(!list.entries[0].archived);
    }

    #[test]
    fn malformed_records_are_counted_not_hidden() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        let mut body = session_body(None, "hi");
        body.push_str("this line is not json\n");
        write(tmp.path(), p, "2026-01-01T00-00-00-000Z_s.jsonl", &body);

        let list = ChatList::scan(tmp.path(), p).unwrap();
        assert_eq!(list.entries[0].malformed_records, 1);
    }

    #[test]
    fn non_session_files_are_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Path::new(PROJECT);
        write(
            tmp.path(),
            p,
            "2026-01-01T00-00-00-000Z_s.jsonl",
            &session_body(None, "hi"),
        );
        let dir = pi_client::session::sessions_dir_for_project(tmp.path(), p);
        std::fs::write(dir.join("notes.txt"), "ignore").unwrap();

        assert_eq!(ChatList::scan(tmp.path(), p).unwrap().len(), 1);
    }
}
