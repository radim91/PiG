//! Commands written to Pi's stdin, and the `response` records they correlate with.
//!
//! Mirrors `docs/pi-rpc/rpc-commands.md`. Every command carries an optional `id`;
//! PiG always sets one, because command handling is asynchronous and responses
//! must be correlated by id, never by arrival order.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::message::ImageAttachment;

/// How a `prompt` should behave when the agent is already streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StreamingBehavior {
    /// Deliver after the current assistant turn finishes its tool calls.
    Steer,
    /// Deliver only once the agent stops.
    FollowUp,
}

/// Delivery mode for queued steering / follow-up messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueueMode {
    All,
    OneAtATime,
}

/// A command record sent on Pi's stdin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Command {
    // ---- prompting ----
    #[serde(rename = "prompt", rename_all = "camelCase")]
    Prompt {
        message: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        streaming_behavior: Option<StreamingBehavior>,
    },
    #[serde(rename = "steer")]
    Steer {
        message: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
    },
    #[serde(rename = "follow_up")]
    FollowUp {
        message: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
    },
    #[serde(rename = "abort")]
    Abort,
    #[serde(rename = "clear_queue")]
    ClearQueue,
    #[serde(rename = "new_session", rename_all = "camelCase")]
    NewSession {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_session: Option<String>,
    },

    // ---- state ----
    #[serde(rename = "get_state")]
    GetState,
    #[serde(rename = "get_messages")]
    GetMessages,

    // ---- model ----
    #[serde(rename = "set_model", rename_all = "camelCase")]
    SetModel { provider: String, model_id: String },
    #[serde(rename = "cycle_model")]
    CycleModel,
    #[serde(rename = "get_available_models")]
    GetAvailableModels,

    // ---- thinking ----
    #[serde(rename = "set_thinking_level")]
    SetThinkingLevel { level: String },
    #[serde(rename = "cycle_thinking_level")]
    CycleThinkingLevel,
    #[serde(rename = "get_available_thinking_levels")]
    GetAvailableThinkingLevels,

    // ---- queue modes ----
    #[serde(rename = "set_steering_mode")]
    SetSteeringMode { mode: QueueMode },
    #[serde(rename = "set_follow_up_mode")]
    SetFollowUpMode { mode: QueueMode },

    // ---- compaction / retry ----
    #[serde(rename = "compact", rename_all = "camelCase")]
    Compact {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        custom_instructions: Option<String>,
    },
    #[serde(rename = "set_auto_compaction")]
    SetAutoCompaction { enabled: bool },
    #[serde(rename = "set_auto_retry")]
    SetAutoRetry { enabled: bool },
    #[serde(rename = "abort_retry")]
    AbortRetry,

    // ---- bash ----
    #[serde(rename = "bash", rename_all = "camelCase")]
    Bash {
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exclude_from_context: Option<bool>,
    },
    #[serde(rename = "abort_bash")]
    AbortBash,

    // ---- session ----
    #[serde(rename = "get_session_stats")]
    GetSessionStats,
    #[serde(rename = "export_html", rename_all = "camelCase")]
    ExportHtml {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_path: Option<String>,
    },
    #[serde(rename = "switch_session", rename_all = "camelCase")]
    SwitchSession { session_path: String },
    #[serde(rename = "fork", rename_all = "camelCase")]
    Fork { entry_id: String },
    #[serde(rename = "clone")]
    Clone,
    #[serde(rename = "get_fork_messages")]
    GetForkMessages,
    #[serde(rename = "get_entries")]
    GetEntries {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<String>,
    },
    #[serde(rename = "get_tree")]
    GetTree,
    #[serde(rename = "get_last_assistant_text")]
    GetLastAssistantText,
    #[serde(rename = "set_session_name")]
    SetSessionName { name: String },

    // ---- discovery ----
    #[serde(rename = "get_commands")]
    GetCommands,
}

impl Command {
    /// The wire `type` value, also echoed back in the response's `command` field.
    pub fn type_name(&self) -> &'static str {
        match self {
            Command::Prompt { .. } => "prompt",
            Command::Steer { .. } => "steer",
            Command::FollowUp { .. } => "follow_up",
            Command::Abort => "abort",
            Command::ClearQueue => "clear_queue",
            Command::NewSession { .. } => "new_session",
            Command::GetState => "get_state",
            Command::GetMessages => "get_messages",
            Command::SetModel { .. } => "set_model",
            Command::CycleModel => "cycle_model",
            Command::GetAvailableModels => "get_available_models",
            Command::SetThinkingLevel { .. } => "set_thinking_level",
            Command::CycleThinkingLevel => "cycle_thinking_level",
            Command::GetAvailableThinkingLevels => "get_available_thinking_levels",
            Command::SetSteeringMode { .. } => "set_steering_mode",
            Command::SetFollowUpMode { .. } => "set_follow_up_mode",
            Command::Compact { .. } => "compact",
            Command::SetAutoCompaction { .. } => "set_auto_compaction",
            Command::SetAutoRetry { .. } => "set_auto_retry",
            Command::AbortRetry => "abort_retry",
            Command::Bash { .. } => "bash",
            Command::AbortBash => "abort_bash",
            Command::GetSessionStats => "get_session_stats",
            Command::ExportHtml { .. } => "export_html",
            Command::SwitchSession { .. } => "switch_session",
            Command::Fork { .. } => "fork",
            Command::Clone => "clone",
            Command::GetForkMessages => "get_fork_messages",
            Command::GetEntries { .. } => "get_entries",
            Command::GetTree => "get_tree",
            Command::GetLastAssistantText => "get_last_assistant_text",
            Command::SetSessionName { .. } => "set_session_name",
            Command::GetCommands => "get_commands",
        }
    }
}

/// A `response` record: exactly one per command, correlated by `id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Response {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Echo of the originating command's `type`; `"parse"` for malformed input.
    pub command: String,
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    /// Convert into `Ok(data)` / `Err(message)`. A successful response with no
    /// `data` yields `Value::Null`.
    pub fn into_result(self) -> Result<Value, String> {
        if self.success {
            Ok(self.data.unwrap_or(Value::Null))
        } else {
            Err(self.error.unwrap_or_else(|| {
                format!("command `{}` failed without an error message", self.command)
            }))
        }
    }
}

/// What Pi did with a submitted prompt. Accepted is not finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Disposition {
    /// A run started; wait for `agent_settled`.
    Started,
    /// Queued during an active run.
    Queued,
    /// Consumed by an extension command or input handler — no run started,
    /// so do not wait for completion.
    Handled,
    #[serde(other)]
    Unknown,
}

impl Disposition {
    /// Whether a caller should expect a run to settle because of this prompt.
    pub fn starts_run(self) -> bool {
        matches!(self, Disposition::Started)
    }
}

/// `data` of a successful `prompt` / `steer` / `follow_up` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptAccepted {
    pub disposition: Disposition,
}

/// `data` of `get_state`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionState {
    #[serde(default)]
    pub model: Option<super::message::Model>,
    #[serde(default)]
    pub thinking_level: Option<String>,
    #[serde(default)]
    pub is_streaming: bool,
    #[serde(default)]
    pub is_compacting: bool,
    #[serde(default)]
    pub steering_mode: Option<String>,
    #[serde(default)]
    pub follow_up_mode: Option<String>,
    #[serde(default)]
    pub session_file: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub session_name: Option<String>,
    #[serde(default)]
    pub auto_compaction_enabled: bool,
    #[serde(default)]
    pub message_count: u64,
    #[serde(default)]
    pub pending_message_count: u64,
}

/// `data` of `get_session_stats`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStats {
    #[serde(default)]
    pub session_file: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub user_messages: u64,
    #[serde(default)]
    pub assistant_messages: u64,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub tool_results: u64,
    #[serde(default)]
    pub total_messages: u64,
    #[serde(default)]
    pub tokens: TokenTotals,
    #[serde(default)]
    pub cost: f64,
    /// Omitted when no model or context window is available.
    #[serde(default)]
    pub context_usage: Option<ContextUsage>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenTotals {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub total: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    /// `null` immediately after compaction until a fresh response reports usage.
    #[serde(default)]
    pub tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub percent: Option<f64>,
}

/// `data` of `get_commands`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandInfo {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub source_info: Option<Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn encode(cmd: &Command, id: &str) -> Value {
        let mut v = serde_json::to_value(cmd).unwrap();
        v.as_object_mut().unwrap().insert("id".into(), json!(id));
        v
    }

    #[test]
    fn prompt_omits_empty_optional_fields() {
        let v = encode(
            &Command::Prompt {
                message: "Hello".into(),
                images: vec![],
                streaming_behavior: None,
            },
            "req-1",
        );
        assert_eq!(v, json!({"id":"req-1","type":"prompt","message":"Hello"}));
    }

    #[test]
    fn prompt_with_steering_behavior_uses_camel_case() {
        let v = encode(
            &Command::Prompt {
                message: "x".into(),
                images: vec![],
                streaming_behavior: Some(StreamingBehavior::FollowUp),
            },
            "r",
        );
        assert_eq!(v["streamingBehavior"], json!("followUp"));
    }

    #[test]
    fn set_model_uses_wire_field_names() {
        let v = encode(
            &Command::SetModel {
                provider: "anthropic".into(),
                model_id: "claude-sonnet-4-20250514".into(),
            },
            "r",
        );
        assert_eq!(
            v,
            json!({"id":"r","type":"set_model","provider":"anthropic",
                   "modelId":"claude-sonnet-4-20250514"})
        );
    }

    #[test]
    fn queue_mode_serializes_kebab_case() {
        let v = encode(
            &Command::SetSteeringMode {
                mode: QueueMode::OneAtATime,
            },
            "r",
        );
        assert_eq!(v["mode"], json!("one-at-a-time"));
    }

    #[test]
    fn get_entries_cursor_is_optional() {
        assert_eq!(
            encode(&Command::GetEntries { since: None }, "r"),
            json!({"id":"r","type":"get_entries"})
        );
        assert_eq!(
            encode(
                &Command::GetEntries {
                    since: Some("abc123".into())
                },
                "r"
            ),
            json!({"id":"r","type":"get_entries","since":"abc123"})
        );
    }

    #[test]
    fn response_success_into_result() {
        let r: Response = serde_json::from_str(
            r#"{"id":"req-1","type":"response","command":"prompt","success":true,
                "data":{"disposition":"started"}}"#,
        )
        .unwrap();
        let data = r.into_result().unwrap();
        let accepted: PromptAccepted = serde_json::from_value(data).unwrap();
        assert!(accepted.disposition.starts_run());
    }

    #[test]
    fn response_failure_into_result() {
        let r: Response = serde_json::from_str(
            r#"{"id":"req-3","type":"response","command":"set_model","success":false,
                "error":"Model not found: invalid/model"}"#,
        )
        .unwrap();
        assert_eq!(
            r.into_result().unwrap_err(),
            "Model not found: invalid/model"
        );
    }

    #[test]
    fn parse_failure_response_has_no_id() {
        let r: Response = serde_json::from_str(
            r#"{"type":"response","command":"parse","success":false,"error":"Failed to parse"}"#,
        )
        .unwrap();
        assert!(r.id.is_none());
        assert_eq!(r.command, "parse");
    }

    #[test]
    fn handled_disposition_does_not_start_run() {
        let a: PromptAccepted = serde_json::from_value(json!({"disposition":"handled"})).unwrap();
        assert!(!a.disposition.starts_run());
        let u: PromptAccepted = serde_json::from_value(json!({"disposition":"wat"})).unwrap();
        assert_eq!(u.disposition, Disposition::Unknown);
        assert!(!u.disposition.starts_run());
    }

    #[test]
    fn session_state_decodes_full_payload() {
        let s: SessionState = serde_json::from_str(
            r#"{"model":{"id":"m","provider":"p"},"thinkingLevel":"medium","isStreaming":false,
                "isCompacting":false,"steeringMode":"all","followUpMode":"one-at-a-time",
                "sessionFile":"/tmp/s.jsonl","sessionId":"abc123","sessionName":"work",
                "autoCompactionEnabled":true,"messageCount":5,"pendingMessageCount":0}"#,
        )
        .unwrap();
        assert_eq!(s.session_id.as_deref(), Some("abc123"));
        assert_eq!(s.model.unwrap().qualified_id(), "p/m");
    }

    #[test]
    fn session_stats_context_usage_nullable_after_compaction() {
        let s: SessionStats = serde_json::from_str(
            r#"{"sessionId":"a","tokens":{"input":1,"output":2,"cacheRead":0,"cacheWrite":0,"total":3},
                "cost":0.45,"contextUsage":{"tokens":null,"contextWindow":200000,"percent":null}}"#,
        )
        .unwrap();
        let cu = s.context_usage.unwrap();
        assert_eq!(cu.tokens, None);
        assert_eq!(cu.context_window, Some(200000));
    }
}
