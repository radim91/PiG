//! Replay of recorded real `pi` transcripts and session files.
//!
//! Unit tests cover hand-written edge cases; these cover the shapes `pi` 1.6.1
//! actually emits. If a future `pi` changes the wire format, these fail loudly
//! instead of PiG silently mis-rendering a chat.
//!
//! See `tests/fixtures/README.md` for provenance.

use std::collections::BTreeMap;
use std::path::PathBuf;

use pi_client::rpc::{
    decode_inbound, AssistantMessageEvent, Event, Inbound, JsonlDecoder, Message, StopReason,
};
use pi_client::session::{EntryKind, SessionTree};

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel)
}

fn read_fixture(rel: &str) -> String {
    std::fs::read_to_string(fixture(rel)).unwrap_or_else(|e| panic!("missing fixture {rel}: {e}"))
}

/// Decode a transcript the way the transport does: byte framing, then
/// `decode_inbound` per record.
fn replay(rel: &str) -> Vec<Inbound> {
    let text = read_fixture(rel);
    let mut decoder = JsonlDecoder::new();
    decoder.push(text.as_bytes());

    let mut out = Vec::new();
    while let Some(record) = decoder.next_record().expect("framing error") {
        match decode_inbound(&record) {
            Ok(inbound) => out.push(inbound),
            Err(e) => panic!("failed to decode record: {e}\n  {record}"),
        }
    }
    assert_eq!(
        decoder.buffered_len(),
        0,
        "{rel} ended mid-record: every transcript must be newline-terminated"
    );
    out
}

fn event_counts(records: &[Inbound]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for r in records {
        if let Inbound::Event(e) = r {
            *counts.entry(e.type_name().to_string()).or_insert(0) += 1;
        }
    }
    counts
}

#[test]
fn every_transcript_record_decodes_to_a_known_shape() {
    for name in [
        "transcripts/stream-tool-run.jsonl",
        "transcripts/retry-run.jsonl",
    ] {
        let records = replay(name);
        assert!(!records.is_empty(), "{name} is empty");
        for r in &records {
            if let Inbound::Unparsed(v) = r {
                panic!("{name}: record did not match any known shape: {v}");
            }
        }
    }
}

#[test]
fn streaming_run_has_the_documented_event_sequence() {
    let records = replay("transcripts/stream-tool-run.jsonl");
    let counts = event_counts(&records);

    // A real run: one agent run, two turns (assistant text + tool result).
    assert_eq!(counts.get("agent_start"), Some(&1));
    assert_eq!(counts.get("agent_settled"), Some(&1));
    assert_eq!(counts.get("tool_execution_start"), Some(&1));
    assert_eq!(counts.get("tool_execution_end"), Some(&1));
    assert!(counts.get("message_update").copied().unwrap_or(0) > 0);

    // agent_settled is last: it is the real idle signal, not agent_end.
    let last_event = records
        .iter()
        .rev()
        .find_map(|r| match r {
            Inbound::Event(e) => Some(e),
            _ => None,
        })
        .expect("at least one event");
    assert!(
        last_event.is_settled(),
        "expected agent_settled last, got {}",
        last_event.type_name()
    );
}

#[test]
fn prompt_response_reports_started_disposition() {
    let records = replay("transcripts/stream-tool-run.jsonl");
    let prompt = records
        .iter()
        .find_map(|r| match r {
            Inbound::Response(resp) if resp.command == "prompt" => Some(resp),
            _ => None,
        })
        .expect("transcript contains a prompt response");

    assert!(prompt.success);
    assert!(prompt.id.is_some(), "responses must carry the command id");
    let data = prompt.clone().into_result().expect("successful");
    assert_eq!(data["disposition"], "started");
}

#[test]
fn all_assistant_delta_kinds_decode() {
    let records = replay("transcripts/stream-tool-run.jsonl");
    let mut kinds = BTreeMap::new();
    for r in &records {
        if let Inbound::Event(Event::MessageUpdate {
            assistant_message_event,
            ..
        }) = r
        {
            let k = match assistant_message_event {
                AssistantMessageEvent::TextStart { .. } => "text_start",
                AssistantMessageEvent::TextDelta { .. } => "text_delta",
                AssistantMessageEvent::TextEnd { .. } => "text_end",
                AssistantMessageEvent::ToolCallStart { .. } => "toolcall_start",
                AssistantMessageEvent::ToolCallDelta { .. } => "toolcall_delta",
                AssistantMessageEvent::ToolCallEnd { .. } => "toolcall_end",
                AssistantMessageEvent::ThinkingStart { .. } => "thinking_start",
                AssistantMessageEvent::ThinkingDelta { .. } => "thinking_delta",
                AssistantMessageEvent::ThinkingEnd { .. } => "thinking_end",
                AssistantMessageEvent::Start => "start",
                AssistantMessageEvent::Done { .. } => "done",
                AssistantMessageEvent::Error { .. } => "error",
                AssistantMessageEvent::Unknown(v) => {
                    panic!("undecodable assistant event: {v}")
                }
            };
            *kinds.entry(k).or_insert(0) += 1;
        }
    }

    for required in [
        "text_start",
        "text_delta",
        "text_end",
        "toolcall_start",
        "toolcall_delta",
        "toolcall_end",
    ] {
        assert!(
            kinds.contains_key(required),
            "fixture should exercise {required}; saw {kinds:?}"
        );
    }
}

/// `message_update` carries deltas; `message_end` carries the authoritative
/// message. Accumulating deltas must reproduce the final text, and the client
/// must then *replace* rather than append.
#[test]
fn accumulated_deltas_match_the_authoritative_message() {
    let records = replay("transcripts/stream-tool-run.jsonl");

    let mut accumulated = String::new();
    let mut authoritative: Option<String> = None;

    for r in &records {
        match r {
            Inbound::Event(Event::MessageUpdate {
                assistant_message_event: AssistantMessageEvent::TextDelta { delta, .. },
                ..
            }) => accumulated.push_str(delta),
            Inbound::Event(Event::MessageEnd {
                message: Message::Assistant { content, .. },
            }) => {
                let text = content.to_text();
                if !text.trim().is_empty() {
                    authoritative = Some(text);
                }
            }
            _ => {}
        }
    }

    let authoritative = authoritative.expect("assistant message_end with text");
    assert_eq!(
        accumulated.trim(),
        authoritative.trim(),
        "delta accumulation diverged from the authoritative message"
    );
}

#[test]
fn tool_execution_lifecycle_correlates_by_tool_call_id() {
    let records = replay("transcripts/stream-tool-run.jsonl");

    let mut started: Vec<String> = Vec::new();
    let mut ended: Vec<String> = Vec::new();
    for r in &records {
        match r {
            Inbound::Event(Event::ToolExecutionStart { tool_call_id, .. }) => {
                started.push(tool_call_id.clone())
            }
            Inbound::Event(Event::ToolExecutionEnd {
                tool_call_id,
                is_error,
                ..
            }) => {
                assert!(!is_error, "fixture tool call should succeed");
                ended.push(tool_call_id.clone());
            }
            _ => {}
        }
    }
    assert!(!started.is_empty());
    assert_eq!(started, ended, "every start must have a matching end");
}

/// `agent_end` is not idle: this transcript has several before one
/// `agent_settled`, which is exactly the trap AGENTS.md warns about.
#[test]
fn retry_run_has_many_agent_ends_but_one_settled() {
    let records = replay("transcripts/retry-run.jsonl");
    let counts = event_counts(&records);

    let agent_ends = counts.get("agent_end").copied().unwrap_or(0);
    assert!(
        agent_ends > 1,
        "fixture should contain repeated agent_end, saw {agent_ends}"
    );
    assert_eq!(
        counts.get("agent_settled"),
        Some(&1),
        "exactly one agent_settled ends the run"
    );
    assert!(counts.get("auto_retry_start").copied().unwrap_or(0) > 0);
}

#[test]
fn linear_session_file_parses_into_one_branchless_chain() {
    let tree = SessionTree::parse(&read_fixture("sessions/linear.jsonl"));
    assert!(
        tree.malformed.is_empty(),
        "unexpected malformed records: {:?}",
        tree.malformed
    );

    let header = tree.header.as_ref().expect("session header");
    assert_eq!(header.version, 3);
    assert!(header.parent_session.is_none());

    let roots = tree.roots();
    assert_eq!(roots.len(), 1, "a linear session has exactly one root");

    // Walking the leaf back to the root must cover every entry.
    let leaf = tree.leaf_id().expect("leaf");
    assert_eq!(tree.path_to_root(leaf).len(), tree.entries.len());

    assert!(tree.model().is_some(), "model is recoverable from the file");
}

#[test]
fn forked_session_file_records_its_parent_and_keeps_entry_ids() {
    let child = SessionTree::parse(&read_fixture("sessions/forked-child.jsonl"));
    let parent = SessionTree::parse(&read_fixture("sessions/linear.jsonl"));

    let parent_session = child
        .header
        .as_ref()
        .expect("header")
        .parent_session
        .as_deref()
        .expect("fork records parentSession");
    assert!(parent_session.ends_with(".jsonl"), "{parent_session}");

    // The fork keeps the original entry ids, so a client can correlate the two
    // files instead of treating them as unrelated chats.
    let parent_ids: Vec<&str> = parent.entries.iter().map(|e| e.id.as_str()).collect();
    let shared = child
        .entries
        .iter()
        .filter(|e| parent_ids.contains(&e.id.as_str()))
        .count();
    assert!(
        shared > 0,
        "forked file should share entry ids with its parent"
    );
}

#[test]
fn branched_session_file_exposes_both_branches() {
    let tree = SessionTree::parse(&read_fixture("sessions/branched.jsonl"));
    assert!(tree.malformed.is_empty());

    // Exactly one entry has two children: the branch point.
    fn count_forks(nodes: &[pi_client::session::TreeNode], forks: &mut Vec<(String, usize)>) {
        for n in nodes {
            if n.children.len() > 1 {
                forks.push((n.entry.id.clone(), n.children.len()));
            }
            count_forks(&n.children, forks);
        }
    }
    let mut forks = Vec::new();
    count_forks(&tree.roots(), &mut forks);
    assert_eq!(forks.len(), 1, "expected one branch point, got {forks:?}");
    assert_eq!(forks[0].1, 2);

    // The two branches are genuinely different paths from the same parent.
    let (branch_point, _) = &forks[0];
    let leaf = tree.leaf_id().expect("leaf");
    let path: Vec<&str> = tree
        .path_to_root(leaf)
        .iter()
        .map(|e| e.id.as_str())
        .collect();
    assert!(
        path.contains(&branch_point.as_str()),
        "active branch must descend from the branch point: {path:?}"
    );
    assert!(
        path.len() < tree.entries.len(),
        "a branched file has entries off the active path"
    );
}

#[test]
fn session_entries_decode_to_typed_kinds_not_unknown() {
    for name in [
        "sessions/linear.jsonl",
        "sessions/forked-child.jsonl",
        "sessions/branched.jsonl",
    ] {
        let tree = SessionTree::parse(&read_fixture(name));
        for entry in &tree.entries {
            assert!(
                !matches!(entry.kind, EntryKind::Unknown(_)),
                "{name}: entry {} ({}) decoded as Unknown",
                entry.id,
                entry.type_name()
            );
        }
    }
}

#[test]
fn assistant_messages_carry_usage_and_a_terminal_stop_reason() {
    let tree = SessionTree::parse(&read_fixture("sessions/linear.jsonl"));
    let mut assistants = 0;
    for entry in &tree.entries {
        if let Some(Message::Assistant {
            stop_reason, usage, ..
        }) = entry.message()
        {
            assistants += 1;
            assert_ne!(
                *stop_reason,
                StopReason::Pending,
                "pending assistant messages are never persisted"
            );
            assert_ne!(
                *stop_reason,
                StopReason::Unknown,
                "unrecognized stopReason in a real session file"
            );
            assert!(usage.total_tokens > 0, "assistant messages report usage");
        }
    }
    assert!(assistants > 0, "fixture has assistant messages");
    assert!(tree.total_usage().total_tokens > 0);
}

/// Framing must survive arbitrary chunk boundaries: the real transport reads
/// fixed-size chunks from a pipe, never whole records.
#[test]
fn transcripts_decode_identically_under_adversarial_chunking() {
    for name in [
        "transcripts/stream-tool-run.jsonl",
        "transcripts/retry-run.jsonl",
    ] {
        let text = read_fixture(name);
        let whole = replay(name).len();

        for chunk_size in [1usize, 3, 7, 64, 997] {
            let mut decoder = JsonlDecoder::new();
            let mut count = 0;
            for chunk in text.as_bytes().chunks(chunk_size) {
                decoder.push(chunk);
                while let Some(record) = decoder.next_record().expect("framing error") {
                    decode_inbound(&record).expect("decode");
                    count += 1;
                }
            }
            assert_eq!(
                count, whole,
                "{name}: chunk size {chunk_size} changed the record count"
            );
            assert_eq!(decoder.buffered_len(), 0);
        }
    }
}
