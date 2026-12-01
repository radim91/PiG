//! On-disk session entries (JSONL v3) and the entry tree they form.
//!
//! Mirrors `docs/pi-rpc/session-format.md`. Entries link by `id` / `parentId`
//! into a tree that supports in-place branching; "the leaf" is the current
//! position. Navigation APIs can produce multiple roots, and entries whose
//! parent is missing also surface as roots — so the tree is an array of roots,
//! never a single node.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::rpc::message::{Message, Usage};

/// The first line of a session file. Metadata only: not part of the tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHeader {
    #[serde(default)]
    pub version: u32,
    pub id: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub cwd: String,
    /// Set for sessions created via fork / clone / `newSession({parentSession})`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<String>,
}

/// Fields shared by every non-header entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    /// `null` for a root entry.
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub timestamp: String,
    #[serde(flatten)]
    pub kind: EntryKind,
}

/// The typed payload of an entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum EntryKind {
    #[serde(rename = "message")]
    Message { message: Message },
    #[serde(rename = "model_change", rename_all = "camelCase")]
    ModelChange {
        #[serde(default)]
        provider: String,
        #[serde(default)]
        model_id: String,
    },
    #[serde(rename = "thinking_level_change", rename_all = "camelCase")]
    ThinkingLevelChange {
        #[serde(default)]
        thinking_level: String,
    },
    /// Model-attributed usage that is not a message and never enters context.
    /// Unknown `kind` values count as normal usage, never a decode failure.
    #[serde(rename = "usage", rename_all = "camelCase")]
    UsageEntry {
        #[serde(default)]
        kind: String,
        #[serde(default)]
        provider: String,
        #[serde(default)]
        model: String,
        #[serde(default)]
        usage: Usage,
    },
    #[serde(rename = "compaction", rename_all = "camelCase")]
    Compaction {
        #[serde(default)]
        summary: String,
        /// Required by the format: first entry retained from before compaction.
        #[serde(default)]
        first_kept_entry_id: Option<String>,
        #[serde(default)]
        tokens_before: Option<u64>,
        #[serde(default)]
        usage: Option<Usage>,
    },
    #[serde(rename = "context_edit", rename_all = "camelCase")]
    ContextEdit {
        target_id: String,
        /// `null` omits the target from model context entirely.
        #[serde(default)]
        replacement: Option<Value>,
    },
    #[serde(rename = "branch_summary", rename_all = "camelCase")]
    BranchSummary {
        #[serde(default)]
        summary: String,
        /// The abandoned leaf whose path was summarized.
        #[serde(default)]
        from_id: Option<String>,
        #[serde(default)]
        usage: Option<Usage>,
    },
    /// Extension state. Does not participate in LLM context.
    #[serde(rename = "custom", rename_all = "camelCase")]
    Custom {
        #[serde(default)]
        custom_type: String,
        #[serde(default)]
        data: Value,
    },
    /// Extension-injected message that *does* participate in LLM context.
    #[serde(rename = "custom_message", rename_all = "camelCase")]
    CustomMessage {
        #[serde(default)]
        custom_type: String,
        #[serde(default)]
        content: Value,
        #[serde(default)]
        display: bool,
    },
    #[serde(rename = "label", rename_all = "camelCase")]
    Label {
        target_id: String,
        /// Absent clears the label.
        #[serde(default)]
        label: Option<String>,
    },
    #[serde(rename = "session_info")]
    SessionInfo {
        #[serde(default)]
        name: Option<String>,
    },
    /// An entry type newer than this snapshot. Preserved verbatim.
    #[serde(untagged)]
    Unknown(Value),
}

impl Entry {
    pub fn type_name(&self) -> &str {
        match &self.kind {
            EntryKind::Message { .. } => "message",
            EntryKind::ModelChange { .. } => "model_change",
            EntryKind::ThinkingLevelChange { .. } => "thinking_level_change",
            EntryKind::UsageEntry { .. } => "usage",
            EntryKind::Compaction { .. } => "compaction",
            EntryKind::ContextEdit { .. } => "context_edit",
            EntryKind::BranchSummary { .. } => "branch_summary",
            EntryKind::Custom { .. } => "custom",
            EntryKind::CustomMessage { .. } => "custom_message",
            EntryKind::Label { .. } => "label",
            EntryKind::SessionInfo { .. } => "session_info",
            EntryKind::Unknown(v) => v.get("type").and_then(Value::as_str).unwrap_or("<untyped>"),
        }
    }

    pub fn message(&self) -> Option<&Message> {
        match &self.kind {
            EntryKind::Message { message } => Some(message),
            _ => None,
        }
    }

    /// Usage this entry contributes to session totals. Assistant messages,
    /// tool results with nested work, usage entries, compaction and branch
    /// summaries all count.
    pub fn usage(&self) -> Option<&Usage> {
        match &self.kind {
            EntryKind::Message { message } => message.usage(),
            EntryKind::UsageEntry { usage, .. } => Some(usage),
            EntryKind::Compaction { usage, .. } | EntryKind::BranchSummary { usage, .. } => {
                usage.as_ref()
            }
            _ => None,
        }
    }
}

/// One node of a parsed session tree.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeNode {
    pub entry: Entry,
    pub children: Vec<TreeNode>,
}

/// A parsed session file: header, entries in append order, and the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionTree {
    pub header: Option<SessionHeader>,
    /// Append order, exactly as read. The durable cursor for `get_entries`.
    pub entries: Vec<Entry>,
    /// Records that could not be decoded, with the reason. Surfaced rather than
    /// silently dropped.
    pub malformed: Vec<MalformedRecord>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MalformedRecord {
    /// 1-based line number in the file.
    pub line: usize,
    pub raw: String,
    pub error: String,
}

impl SessionTree {
    /// Parse a whole session file body.
    ///
    /// Splits on LF only — the same framing rule as the RPC stream, for the same
    /// reason: `U+2028` / `U+2029` are legal inside JSON strings.
    pub fn parse(text: &str) -> Self {
        let mut header = None;
        let mut entries = Vec::new();
        let mut malformed = Vec::new();

        for (idx, line) in text.split('\n').enumerate() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.trim().is_empty() {
                continue;
            }

            let value: Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(err) => {
                    malformed.push(MalformedRecord {
                        line: idx + 1,
                        raw: line.to_string(),
                        error: err.to_string(),
                    });
                    continue;
                }
            };

            if value.get("type").and_then(Value::as_str) == Some("session") {
                match serde_json::from_value::<SessionHeader>(value.clone()) {
                    Ok(h) => header = Some(h),
                    Err(err) => malformed.push(MalformedRecord {
                        line: idx + 1,
                        raw: line.to_string(),
                        error: err.to_string(),
                    }),
                }
                continue;
            }

            match serde_json::from_value::<Entry>(value) {
                Ok(entry) => entries.push(entry),
                Err(err) => malformed.push(MalformedRecord {
                    line: idx + 1,
                    raw: line.to_string(),
                    error: err.to_string(),
                }),
            }
        }

        Self {
            header,
            entries,
            malformed,
        }
    }

    /// Build the forest of roots.
    ///
    /// A root is an entry with `parentId: null` **or** one whose parent is not
    /// present in the file (a broken chain). Children keep append order.
    pub fn roots(&self) -> Vec<TreeNode> {
        let known: HashSet<&str> = self.entries.iter().map(|e| e.id.as_str()).collect();

        let mut children: HashMap<&str, Vec<&Entry>> = HashMap::new();
        let mut roots: Vec<&Entry> = Vec::new();

        for entry in &self.entries {
            match entry.parent_id.as_deref() {
                Some(parent) if known.contains(parent) => {
                    children.entry(parent).or_default().push(entry);
                }
                // null parent, or a parent that is not in this file
                _ => roots.push(entry),
            }
        }

        roots
            .into_iter()
            .map(|e| build_node(e, &children))
            .collect()
    }

    /// The current leaf: the last entry that has no children.
    ///
    /// Append order decides between several childless entries, matching Pi's
    /// "the leaf is the current position" semantics.
    pub fn leaf_id(&self) -> Option<&str> {
        let parents: HashSet<&str> = self
            .entries
            .iter()
            .filter_map(|e| e.parent_id.as_deref())
            .collect();
        self.entries
            .iter()
            .rev()
            .find(|e| !parents.contains(e.id.as_str()))
            .map(|e| e.id.as_str())
    }

    /// Walk from `leaf` to its root, returning the path in root-to-leaf order.
    pub fn path_to_root(&self, leaf: &str) -> Vec<&Entry> {
        let by_id: HashMap<&str, &Entry> =
            self.entries.iter().map(|e| (e.id.as_str(), e)).collect();

        let mut path = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = Some(leaf);

        while let Some(id) = cursor {
            // Guard against a cycle in a corrupt file rather than looping forever.
            if !seen.insert(id) {
                break;
            }
            let Some(entry) = by_id.get(id) else { break };
            path.push(*entry);
            cursor = entry.parent_id.as_deref();
        }

        path.reverse();
        path
    }

    /// Display name of the session, from the latest `session_info` entry.
    pub fn name(&self) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find_map(|e| match &e.kind {
                EntryKind::SessionInfo { name } => Some(name.as_deref()),
                _ => None,
            })
            .flatten()
    }

    /// The model in effect at the end of the file: the latest `model_change`,
    /// else the model named by the latest assistant message.
    pub fn model(&self) -> Option<String> {
        if let Some(m) = self.entries.iter().rev().find_map(|e| match &e.kind {
            EntryKind::ModelChange { provider, model_id } => Some(format!("{provider}/{model_id}")),
            _ => None,
        }) {
            return Some(m);
        }
        self.entries.iter().rev().find_map(|e| match e.message() {
            Some(Message::Assistant {
                provider, model, ..
            }) if !model.is_empty() => Some(format!("{provider}/{model}")),
            _ => None,
        })
    }

    /// Text of the first user message — the fallback chat title when the
    /// session has no explicit name.
    pub fn first_user_text(&self) -> Option<String> {
        self.entries.iter().find_map(|e| match e.message() {
            Some(Message::User { content, .. }) => {
                let text = content.to_text();
                (!text.trim().is_empty()).then_some(text)
            }
            _ => None,
        })
    }

    /// Summed usage across every entry that contributes to session totals.
    pub fn total_usage(&self) -> Usage {
        let mut total = Usage::default();
        for usage in self.entries.iter().filter_map(Entry::usage) {
            total.input += usage.input;
            total.output += usage.output;
            total.cache_read += usage.cache_read;
            total.cache_write += usage.cache_write;
            total.total_tokens += usage.total_tokens;
            total.cost.input += usage.cost.input;
            total.cost.output += usage.cost.output;
            total.cost.cache_read += usage.cost.cache_read;
            total.cost.cache_write += usage.cost.cache_write;
            total.cost.total += usage.cost.total;
        }
        total
    }
}

fn build_node<'a>(entry: &'a Entry, children: &HashMap<&'a str, Vec<&'a Entry>>) -> TreeNode {
    TreeNode {
        entry: entry.clone(),
        children: children
            .get(entry.id.as_str())
            .map(|kids| kids.iter().map(|k| build_node(k, children)).collect())
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINEAR: &str = r#"{"type":"session","version":3,"id":"sess-1","timestamp":"2024-12-03T14:00:00.000Z","cwd":"/project"}
{"type":"message","id":"a1","parentId":null,"timestamp":"2024-12-03T14:00:01.000Z","message":{"role":"user","content":"Hello","timestamp":1}}
{"type":"message","id":"b2","parentId":"a1","timestamp":"2024-12-03T14:00:02.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Hi!"}],"api":"anthropic-messages","provider":"anthropic","model":"claude-sonnet-4-5","usage":{"input":10,"output":5,"cacheRead":0,"cacheWrite":0,"totalTokens":15,"cost":{"input":0.1,"output":0.2,"cacheRead":0,"cacheWrite":0,"total":0.3}},"stopReason":"stop","timestamp":2}}
"#;

    #[test]
    fn parses_header_and_entries() {
        let s = SessionTree::parse(LINEAR);
        let header = s.header.as_ref().unwrap();
        assert_eq!(header.version, 3);
        assert_eq!(header.id, "sess-1");
        assert_eq!(header.cwd, "/project");
        assert_eq!(s.entries.len(), 2);
        assert!(s.malformed.is_empty());
    }

    #[test]
    fn linear_session_has_one_root_and_last_leaf() {
        let s = SessionTree::parse(LINEAR);
        let roots = s.roots();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].entry.id, "a1");
        assert_eq!(roots[0].children.len(), 1);
        assert_eq!(roots[0].children[0].entry.id, "b2");
        assert_eq!(s.leaf_id(), Some("b2"));
    }

    const BRANCHED: &str = r#"{"type":"session","version":3,"id":"s","timestamp":"t","cwd":"/p"}
{"type":"message","id":"a1","parentId":null,"timestamp":"t","message":{"role":"user","content":"root","timestamp":1}}
{"type":"message","id":"b1","parentId":"a1","timestamp":"t","message":{"role":"assistant","content":[{"type":"text","text":"branch one"}],"stopReason":"stop","timestamp":2}}
{"type":"message","id":"b2","parentId":"a1","timestamp":"t","message":{"role":"assistant","content":[{"type":"text","text":"branch two"}],"stopReason":"stop","timestamp":3}}
{"type":"message","id":"c1","parentId":"b2","timestamp":"t","message":{"role":"user","content":"continue two","timestamp":4}}
"#;

    #[test]
    fn fork_produces_two_children_on_the_same_parent() {
        let s = SessionTree::parse(BRANCHED);
        let roots = s.roots();
        assert_eq!(roots.len(), 1);
        let kids = &roots[0].children;
        assert_eq!(kids.len(), 2);
        assert_eq!(kids[0].entry.id, "b1");
        assert_eq!(kids[1].entry.id, "b2");
        assert_eq!(kids[1].children[0].entry.id, "c1");
        // Newest childless entry in append order wins.
        assert_eq!(s.leaf_id(), Some("c1"));
    }

    #[test]
    fn path_to_root_follows_the_active_branch_only() {
        let s = SessionTree::parse(BRANCHED);
        let ids: Vec<&str> = s.path_to_root("c1").iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["a1", "b2", "c1"]);
    }

    #[test]
    fn orphaned_entry_becomes_an_additional_root() {
        let text = r#"{"type":"message","id":"a1","parentId":null,"timestamp":"t","message":{"role":"user","content":"x","timestamp":1}}
{"type":"message","id":"z9","parentId":"missing-parent","timestamp":"t","message":{"role":"user","content":"orphan","timestamp":2}}
"#;
        let s = SessionTree::parse(text);
        let roots = s.roots();
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[1].entry.id, "z9");
    }

    #[test]
    fn cyclic_parent_chain_does_not_hang() {
        let text = r#"{"type":"message","id":"a","parentId":"b","timestamp":"t","message":{"role":"user","content":"1","timestamp":1}}
{"type":"message","id":"b","parentId":"a","timestamp":"t","message":{"role":"user","content":"2","timestamp":2}}
"#;
        let s = SessionTree::parse(text);
        let path = s.path_to_root("a");
        assert_eq!(path.len(), 2);
    }

    #[test]
    fn malformed_line_is_recorded_not_fatal() {
        let text = "{\"type\":\"message\",\"id\":\"a\",\"parentId\":null,\"timestamp\":\"t\",\"message\":{\"role\":\"user\",\"content\":\"ok\",\"timestamp\":1}}\nnot json\n";
        let s = SessionTree::parse(text);
        assert_eq!(s.entries.len(), 1);
        assert_eq!(s.malformed.len(), 1);
        assert_eq!(s.malformed[0].line, 2);
    }

    #[test]
    fn unicode_separators_inside_strings_are_not_line_breaks() {
        let text = "{\"type\":\"message\",\"id\":\"a\",\"parentId\":null,\"timestamp\":\"t\",\"message\":{\"role\":\"user\",\"content\":\"a\u{2028}b\u{2029}c\",\"timestamp\":1}}\n";
        let s = SessionTree::parse(text);
        assert_eq!(s.entries.len(), 1);
        assert!(s.malformed.is_empty());
        assert_eq!(s.first_user_text().unwrap(), "a\u{2028}b\u{2029}c");
    }

    #[test]
    fn decodes_non_message_entry_types() {
        let text = r#"{"type":"model_change","id":"m1","parentId":null,"timestamp":"t","provider":"openai","modelId":"gpt-4o"}
{"type":"thinking_level_change","id":"t1","parentId":"m1","timestamp":"t","thinkingLevel":"high"}
{"type":"compaction","id":"c1","parentId":"t1","timestamp":"t","summary":"sum","firstKeptEntryId":"m1","tokensBefore":50000}
{"type":"label","id":"l1","parentId":"c1","timestamp":"t","targetId":"m1","label":"checkpoint-1"}
{"type":"session_info","id":"i1","parentId":"l1","timestamp":"t","name":"Refactor auth module"}
"#;
        let s = SessionTree::parse(text);
        assert!(s.malformed.is_empty());
        let names: Vec<&str> = s.entries.iter().map(Entry::type_name).collect();
        assert_eq!(
            names,
            vec![
                "model_change",
                "thinking_level_change",
                "compaction",
                "label",
                "session_info"
            ]
        );
        assert_eq!(s.name(), Some("Refactor auth module"));
        assert_eq!(s.model().as_deref(), Some("openai/gpt-4o"));
    }

    #[test]
    fn unknown_entry_type_is_preserved() {
        let text = r#"{"type":"brand_new","id":"x1","parentId":null,"timestamp":"t","payload":1}"#;
        let s = SessionTree::parse(text);
        assert!(s.malformed.is_empty());
        assert_eq!(s.entries[0].type_name(), "brand_new");
    }

    #[test]
    fn model_falls_back_to_last_assistant_message() {
        let s = SessionTree::parse(LINEAR);
        assert_eq!(s.model().as_deref(), Some("anthropic/claude-sonnet-4-5"));
    }

    #[test]
    fn usage_entries_contribute_to_totals() {
        let text = r#"{"type":"message","id":"a","parentId":null,"timestamp":"t","message":{"role":"assistant","content":[],"stopReason":"stop","usage":{"input":10,"output":5,"cacheRead":0,"cacheWrite":0,"totalTokens":15,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0.3}},"timestamp":1}}
{"type":"usage","id":"u","parentId":"a","timestamp":"t","kind":"cache_warm","provider":"anthropic","model":"m","usage":{"input":0,"output":0,"cacheRead":50000,"cacheWrite":0,"totalTokens":50000,"cost":{"input":0,"output":0,"cacheRead":0.015,"cacheWrite":0,"total":0.015}}}
"#;
        let s = SessionTree::parse(text);
        let total = s.total_usage();
        assert_eq!(total.total_tokens, 50015);
        assert_eq!(total.cache_read, 50000);
        assert!((total.cost.total - 0.315).abs() < 1e-9);
    }

    #[test]
    fn first_user_text_is_the_title_fallback() {
        let s = SessionTree::parse(BRANCHED);
        assert_eq!(s.first_user_text().as_deref(), Some("root"));
        assert_eq!(s.name(), None);
    }

    #[test]
    fn empty_file_parses_to_nothing() {
        let s = SessionTree::parse("");
        assert!(s.header.is_none());
        assert!(s.entries.is_empty());
        assert_eq!(s.leaf_id(), None);
        assert!(s.roots().is_empty());
    }
}
