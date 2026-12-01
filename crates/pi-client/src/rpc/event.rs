//! Session events streamed on Pi's stdout in RPC mode.
//!
//! Mirrors `docs/pi-rpc/json.md`. RPC mode emits no session header record.
//!
//! Key semantics encoded here:
//! - `message_update` is **delta-only**; the cumulative `message`/`partial` fields
//!   present in the in-process SDK are stripped on the wire.
//! - `message_end` carries the authoritative message; replace accumulated state.
//! - `agent_end` is not idle — retries, compaction, steering and queued work may
//!   follow. Idle is `agent_settled`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::message::{Message, Usage};

/// One session event record from Pi's stdout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Event {
    // ---- agent / turn lifecycle ----
    #[serde(rename = "agent_start")]
    AgentStart,
    #[serde(rename = "agent_end", rename_all = "camelCase")]
    AgentEnd {
        #[serde(default)]
        messages: Vec<Message>,
        #[serde(default)]
        will_retry: bool,
    },
    /// Pi will not continue automatically. This — not `agent_end` — is idle.
    #[serde(rename = "agent_settled")]
    AgentSettled {
        #[serde(default)]
        aborted: bool,
    },
    #[serde(rename = "turn_start")]
    TurnStart,
    #[serde(rename = "turn_end", rename_all = "camelCase")]
    TurnEnd {
        #[serde(default)]
        message: Option<Message>,
        #[serde(default)]
        tool_results: Vec<Message>,
    },

    // ---- messages ----
    #[serde(rename = "message_start")]
    MessageStart { message: Message },
    /// Delta-only update for a streaming assistant message.
    #[serde(rename = "message_update", rename_all = "camelCase")]
    MessageUpdate {
        #[serde(default)]
        usage: Usage,
        assistant_message_event: AssistantMessageEvent,
    },
    /// The authoritative completed message. Replace any accumulated text with it.
    #[serde(rename = "message_end")]
    MessageEnd { message: Message },

    // ---- tool execution ----
    #[serde(rename = "tool_execution_start", rename_all = "camelCase")]
    ToolExecutionStart {
        tool_call_id: String,
        tool_name: String,
        #[serde(default)]
        args: Value,
    },
    #[serde(rename = "tool_execution_update", rename_all = "camelCase")]
    ToolExecutionUpdate {
        tool_call_id: String,
        tool_name: String,
        #[serde(default)]
        args: Value,
        #[serde(default)]
        partial_result: Value,
    },
    #[serde(rename = "tool_execution_end", rename_all = "camelCase")]
    ToolExecutionEnd {
        tool_call_id: String,
        tool_name: String,
        #[serde(default)]
        result: Value,
        #[serde(default)]
        is_error: bool,
        #[serde(default)]
        duration_ms: Option<u64>,
    },

    // ---- queue / state ----
    #[serde(rename = "queue_update", rename_all = "camelCase")]
    QueueUpdate {
        #[serde(default)]
        steering: Vec<String>,
        #[serde(default)]
        follow_up: Vec<String>,
    },
    #[serde(rename = "entry_appended")]
    EntryAppended { entry: Value },
    #[serde(rename = "session_info_changed")]
    SessionInfoChanged {
        #[serde(default)]
        name: Option<String>,
    },
    #[serde(rename = "thinking_level_changed")]
    ThinkingLevelChanged { level: String },

    // ---- compaction ----
    #[serde(rename = "compaction_start")]
    CompactionStart {
        #[serde(default)]
        reason: Option<String>,
    },
    #[serde(rename = "compaction_end", rename_all = "camelCase")]
    CompactionEnd {
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        result: Option<Value>,
        #[serde(default)]
        aborted: bool,
        #[serde(default)]
        will_retry: bool,
        #[serde(default)]
        error_message: Option<String>,
    },

    // ---- retries ----
    #[serde(rename = "auto_retry_start", rename_all = "camelCase")]
    AutoRetryStart {
        #[serde(default)]
        attempt: u32,
        #[serde(default)]
        max_attempts: u32,
        #[serde(default)]
        delay_ms: u64,
        #[serde(default)]
        error_message: Option<String>,
    },
    #[serde(rename = "auto_retry_end", rename_all = "camelCase")]
    AutoRetryEnd {
        #[serde(default)]
        success: bool,
        #[serde(default)]
        attempt: u32,
        #[serde(default)]
        final_error: Option<String>,
    },
    #[serde(rename = "summarization_retry_scheduled", rename_all = "camelCase")]
    SummarizationRetryScheduled {
        #[serde(default)]
        attempt: u32,
        #[serde(default)]
        max_attempts: u32,
        #[serde(default)]
        delay_ms: u64,
        #[serde(default)]
        error_message: Option<String>,
    },
    #[serde(rename = "summarization_retry_attempt_start")]
    SummarizationRetryAttemptStart {
        #[serde(default)]
        source: Option<String>,
        #[serde(default)]
        reason: Option<String>,
    },
    #[serde(rename = "summarization_retry_finished")]
    SummarizationRetryFinished,

    // ---- RPC-only ----
    /// Streamed output of a direct `bash` command; `id` matches the command id.
    #[serde(rename = "bash_execution_update")]
    BashExecutionUpdate {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        delta: String,
    },
    #[serde(rename = "extension_error", rename_all = "camelCase")]
    ExtensionError {
        #[serde(default)]
        extension_path: Option<String>,
        #[serde(default)]
        event: Option<String>,
        #[serde(default)]
        error: String,
    },

    /// An event type not known to this snapshot of the protocol. Kept so a newer
    /// Pi never breaks the stream; logged, never silently dropped.
    #[serde(untagged)]
    Unknown(Value),
}

impl Event {
    /// Wire `type` discriminant, for logging and routing.
    pub fn type_name(&self) -> &str {
        match self {
            Event::AgentStart => "agent_start",
            Event::AgentEnd { .. } => "agent_end",
            Event::AgentSettled { .. } => "agent_settled",
            Event::TurnStart => "turn_start",
            Event::TurnEnd { .. } => "turn_end",
            Event::MessageStart { .. } => "message_start",
            Event::MessageUpdate { .. } => "message_update",
            Event::MessageEnd { .. } => "message_end",
            Event::ToolExecutionStart { .. } => "tool_execution_start",
            Event::ToolExecutionUpdate { .. } => "tool_execution_update",
            Event::ToolExecutionEnd { .. } => "tool_execution_end",
            Event::QueueUpdate { .. } => "queue_update",
            Event::EntryAppended { .. } => "entry_appended",
            Event::SessionInfoChanged { .. } => "session_info_changed",
            Event::ThinkingLevelChanged { .. } => "thinking_level_changed",
            Event::CompactionStart { .. } => "compaction_start",
            Event::CompactionEnd { .. } => "compaction_end",
            Event::AutoRetryStart { .. } => "auto_retry_start",
            Event::AutoRetryEnd { .. } => "auto_retry_end",
            Event::SummarizationRetryScheduled { .. } => "summarization_retry_scheduled",
            Event::SummarizationRetryAttemptStart { .. } => "summarization_retry_attempt_start",
            Event::SummarizationRetryFinished => "summarization_retry_finished",
            Event::BashExecutionUpdate { .. } => "bash_execution_update",
            Event::ExtensionError { .. } => "extension_error",
            Event::Unknown(v) => v.get("type").and_then(Value::as_str).unwrap_or("<untyped>"),
        }
    }

    /// True when Pi has no remaining automatic work for this run.
    pub fn is_settled(&self) -> bool {
        matches!(self, Event::AgentSettled { .. })
    }
}

/// The nested, delta-only assistant stream event inside `message_update`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum AssistantMessageEvent {
    #[serde(rename = "start")]
    Start,
    #[serde(rename = "text_start", rename_all = "camelCase")]
    TextStart { content_index: usize },
    #[serde(rename = "text_delta", rename_all = "camelCase")]
    TextDelta { content_index: usize, delta: String },
    #[serde(rename = "text_end", rename_all = "camelCase")]
    TextEnd {
        content_index: usize,
        #[serde(default)]
        content: String,
    },
    #[serde(rename = "thinking_start", rename_all = "camelCase")]
    ThinkingStart { content_index: usize },
    #[serde(rename = "thinking_delta", rename_all = "camelCase")]
    ThinkingDelta { content_index: usize, delta: String },
    #[serde(rename = "thinking_end", rename_all = "camelCase")]
    ThinkingEnd {
        content_index: usize,
        #[serde(default)]
        content: String,
    },
    #[serde(rename = "toolcall_start", rename_all = "camelCase")]
    ToolCallStart {
        content_index: usize,
        id: String,
        tool_name: String,
    },
    #[serde(rename = "toolcall_delta", rename_all = "camelCase")]
    ToolCallDelta { content_index: usize, delta: String },
    #[serde(rename = "toolcall_end", rename_all = "camelCase")]
    ToolCallEnd {
        content_index: usize,
        #[serde(default)]
        tool_call: Value,
    },
    #[serde(rename = "done")]
    Done {
        #[serde(default)]
        reason: Option<String>,
    },
    #[serde(rename = "error")]
    Error {
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        error: Option<Value>,
    },
    #[serde(untagged)]
    Unknown(Value),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(json: &str) -> Event {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn decodes_text_delta_update() {
        let e = ev(
            r#"{"type":"message_update","usage":{"input":100,"output":1,"cacheRead":0,
            "cacheWrite":0,"totalTokens":101,"cost":{"input":0,"output":0,"cacheRead":0,
            "cacheWrite":0,"total":0}},
            "assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Hello "}}"#,
        );
        match e {
            Event::MessageUpdate {
                usage,
                assistant_message_event,
            } => {
                assert_eq!(usage.total_tokens, 101);
                assert_eq!(
                    assistant_message_event,
                    AssistantMessageEvent::TextDelta {
                        content_index: 0,
                        delta: "Hello ".into()
                    }
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn decodes_toolcall_start_with_wire_only_fields() {
        let e = ev(r#"{"type":"message_update","assistantMessageEvent":
            {"type":"toolcall_start","contentIndex":1,"id":"call_1","toolName":"bash"}}"#);
        match e {
            Event::MessageUpdate {
                assistant_message_event:
                    AssistantMessageEvent::ToolCallStart {
                        content_index,
                        id,
                        tool_name,
                    },
                ..
            } => {
                assert_eq!(content_index, 1);
                assert_eq!(id, "call_1");
                assert_eq!(tool_name, "bash");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn agent_end_is_not_settled() {
        let e = ev(r#"{"type":"agent_end","messages":[],"willRetry":false}"#);
        assert!(!e.is_settled());
        assert!(ev(r#"{"type":"agent_settled","aborted":false}"#).is_settled());
    }

    #[test]
    fn decodes_tool_execution_lifecycle() {
        let start = ev(
            r#"{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"ls"}}"#,
        );
        assert_eq!(start.type_name(), "tool_execution_start");
        let end = ev(
            r#"{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash",
            "result":{"content":[{"type":"text","text":"out"}]},"isError":false,"durationMs":12}"#,
        );
        match end {
            Event::ToolExecutionEnd {
                duration_ms,
                is_error,
                ..
            } => {
                assert_eq!(duration_ms, Some(12));
                assert!(!is_error);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn unknown_event_type_is_preserved_not_rejected() {
        let e = ev(r#"{"type":"brand_new_event","payload":42}"#);
        assert_eq!(e.type_name(), "brand_new_event");
        assert!(matches!(e, Event::Unknown(_)));
    }

    #[test]
    fn decodes_bash_execution_update_with_command_id() {
        match ev(r#"{"type":"bash_execution_update","id":"req-1","delta":"total 48\n"}"#) {
            Event::BashExecutionUpdate { id, delta } => {
                assert_eq!(id.as_deref(), Some("req-1"));
                assert_eq!(delta, "total 48\n");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn decodes_queue_update() {
        match ev(r#"{"type":"queue_update","steering":["a"],"followUp":["b","c"]}"#) {
            Event::QueueUpdate {
                steering,
                follow_up,
            } => {
                assert_eq!(steering, vec!["a"]);
                assert_eq!(follow_up, vec!["b", "c"]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
