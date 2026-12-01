//! Message and content-block types shared by RPC responses, session events and
//! persisted session entries.
//!
//! Mirrors `docs/pi-rpc/message-types.md`. Every type is deliberately lenient:
//! unknown roles / block kinds decode into an `Unknown` variant carrying the raw
//! JSON rather than failing the whole record, because Pi may add message kinds
//! in a version newer than the vendored snapshot.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A content block inside a message.
///
/// Wire field names are camelCase (`mimeType`, `textSignature`, …), so every
/// variant declares `rename_all = "camelCase"`: variant-level attributes are
/// not inherited from the enum.
///
/// The trailing `Unknown(Value)` is `untagged`, not `#[serde(other)]`, because
/// `other` only matches unit variants by tag and would still fail on a *known*
/// tag whose payload does not fit. `untagged` makes decoding total: any block
/// this build cannot type is preserved verbatim instead of poisoning the whole
/// message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ContentBlock {
    #[serde(rename = "text", rename_all = "camelCase")]
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_signature: Option<String>,
    },
    #[serde(rename = "image", rename_all = "camelCase")]
    Image {
        #[serde(default)]
        data: String,
        #[serde(default)]
        mime_type: String,
    },
    #[serde(rename = "thinking", rename_all = "camelCase")]
    Thinking {
        #[serde(default)]
        thinking: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking_signature: Option<String>,
        #[serde(default)]
        redacted: bool,
    },
    #[serde(rename = "toolCall", rename_all = "camelCase")]
    ToolCall {
        id: String,
        name: String,
        #[serde(default)]
        arguments: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thought_signature: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        namespace: Option<String>,
    },
    /// A block kind, or a known kind with an unexpected payload, that this
    /// snapshot of the protocol cannot type. Preserved verbatim.
    #[serde(untagged)]
    Unknown(Value),
}

impl ContentBlock {
    /// Plain text of this block, if it carries any.
    pub fn text(&self) -> Option<&str> {
        match self {
            ContentBlock::Text { text, .. } => Some(text),
            _ => None,
        }
    }

    /// Wire `type` discriminant, for logging and tool rendering.
    pub fn type_name(&self) -> &str {
        match self {
            ContentBlock::Text { .. } => "text",
            ContentBlock::Image { .. } => "image",
            ContentBlock::Thinking { .. } => "thinking",
            ContentBlock::ToolCall { .. } => "toolCall",
            ContentBlock::Unknown(v) => {
                v.get("type").and_then(Value::as_str).unwrap_or("<untyped>")
            }
        }
    }
}

/// `content` fields are `string | Block[]` on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Content {
    Text(String),
    Blocks(Vec<ContentBlock>),
}

impl Default for Content {
    fn default() -> Self {
        Content::Blocks(Vec::new())
    }
}

impl Content {
    /// Concatenated plain text of all text blocks (or the bare string).
    pub fn to_text(&self) -> String {
        match self {
            Content::Text(s) => s.clone(),
            Content::Blocks(blocks) => blocks
                .iter()
                .filter_map(ContentBlock::text)
                .collect::<Vec<_>>()
                .join(""),
        }
    }

    pub fn blocks(&self) -> &[ContentBlock] {
        match self {
            Content::Text(_) => &[],
            Content::Blocks(b) => b,
        }
    }
}

/// Token usage and cost, as reported by Pi.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<u64>,
    /// Already included in `output`; never add it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cost: Cost,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cost {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
    #[serde(default)]
    pub total: f64,
}

/// Why an assistant message stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    Pending,
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
    Deferred,
    #[serde(other)]
    Unknown,
}

/// An `AgentMessage`: the union of every message role Pi persists or streams.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role")]
pub enum Message {
    #[serde(rename = "system")]
    System {
        #[serde(default)]
        content: Content,
        #[serde(default)]
        timestamp: i64,
    },
    #[serde(rename = "user")]
    User {
        #[serde(default)]
        content: Content,
        #[serde(default)]
        timestamp: i64,
    },
    #[serde(rename = "assistant", rename_all = "camelCase")]
    Assistant {
        #[serde(default)]
        content: Content,
        #[serde(default)]
        api: String,
        #[serde(default)]
        provider: String,
        #[serde(default)]
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking_level: Option<String>,
        #[serde(default)]
        usage: Usage,
        #[serde(default = "stop_reason_unknown")]
        stop_reason: StopReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_message: Option<String>,
        #[serde(default)]
        timestamp: i64,
    },
    #[serde(rename = "toolResult", rename_all = "camelCase")]
    ToolResult {
        tool_call_id: String,
        #[serde(default)]
        tool_name: String,
        #[serde(default)]
        content: Content,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
        #[serde(default)]
        is_error: bool,
        #[serde(default)]
        timestamp: i64,
    },
    #[serde(rename = "bashExecution", rename_all = "camelCase")]
    BashExecution {
        #[serde(default)]
        command: String,
        #[serde(default)]
        output: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default)]
        cancelled: bool,
        #[serde(default)]
        truncated: bool,
        #[serde(default)]
        timestamp: i64,
    },
    #[serde(rename = "custom", rename_all = "camelCase")]
    Custom {
        #[serde(default)]
        custom_type: String,
        #[serde(default)]
        content: Content,
        #[serde(default)]
        display: bool,
        #[serde(default)]
        timestamp: i64,
    },
    #[serde(rename = "branchSummary", rename_all = "camelCase")]
    BranchSummary {
        #[serde(default)]
        summary: String,
        #[serde(default)]
        from_id: Option<String>,
        #[serde(default)]
        timestamp: i64,
    },
    #[serde(rename = "compactionSummary", rename_all = "camelCase")]
    CompactionSummary {
        #[serde(default)]
        summary: String,
        #[serde(default)]
        timestamp: i64,
    },
}

fn stop_reason_unknown() -> StopReason {
    StopReason::Unknown
}

impl Message {
    /// Role discriminant as it appears on the wire.
    pub fn role(&self) -> &'static str {
        match self {
            Message::System { .. } => "system",
            Message::User { .. } => "user",
            Message::Assistant { .. } => "assistant",
            Message::ToolResult { .. } => "toolResult",
            Message::BashExecution { .. } => "bashExecution",
            Message::Custom { .. } => "custom",
            Message::BranchSummary { .. } => "branchSummary",
            Message::CompactionSummary { .. } => "compactionSummary",
        }
    }

    pub fn timestamp(&self) -> i64 {
        match self {
            Message::System { timestamp, .. }
            | Message::User { timestamp, .. }
            | Message::Assistant { timestamp, .. }
            | Message::ToolResult { timestamp, .. }
            | Message::BashExecution { timestamp, .. }
            | Message::Custom { timestamp, .. }
            | Message::BranchSummary { timestamp, .. }
            | Message::CompactionSummary { timestamp, .. } => *timestamp,
        }
    }

    pub fn content(&self) -> Option<&Content> {
        match self {
            Message::System { content, .. }
            | Message::User { content, .. }
            | Message::Assistant { content, .. }
            | Message::ToolResult { content, .. }
            | Message::Custom { content, .. } => Some(content),
            _ => None,
        }
    }

    pub fn usage(&self) -> Option<&Usage> {
        match self {
            Message::Assistant { usage, .. } => Some(usage),
            Message::ToolResult { usage, .. } => usage.as_ref(),
            _ => None,
        }
    }
}

/// A model definition as returned by model commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub api: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub input: Vec<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<Cost>,
    /// Per-model remapping of PiG-facing thinking levels onto provider ones.
    /// A `null` value means the model does not offer that level. Absent for
    /// models that use the standard set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level_map: Option<std::collections::BTreeMap<String, Option<String>>>,
}

impl Model {
    /// `provider/id`, the form PiG stores in `config.toml` / `projects.toml`.
    pub fn qualified_id(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }

    /// Human label, falling back to the raw id.
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }
}

/// An image attachment as accepted by `prompt` / `steer` / `follow_up`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageAttachment {
    #[serde(rename = "type")]
    pub kind: ImageKind,
    /// Base64-encoded image bytes.
    pub data: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ImageKind {
    #[serde(rename = "image")]
    #[default]
    Image,
}

impl ImageAttachment {
    pub fn new(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        Self {
            kind: ImageKind::Image,
            data: data.into(),
            mime_type: mime_type.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_assistant_message() {
        let json = r#"{
            "role":"assistant",
            "content":[{"type":"text","text":"Hi!"}],
            "api":"anthropic-messages",
            "provider":"anthropic",
            "model":"claude-sonnet-4-5",
            "usage":{"input":10,"output":2,"cacheRead":0,"cacheWrite":0,"totalTokens":12,
                     "cost":{"input":0.1,"output":0.2,"cacheRead":0,"cacheWrite":0,"total":0.3}},
            "stopReason":"stop",
            "timestamp":1733234402000
        }"#;
        let msg: Message = serde_json::from_str(json).unwrap();
        match &msg {
            Message::Assistant {
                stop_reason, usage, ..
            } => {
                assert_eq!(*stop_reason, StopReason::Stop);
                assert_eq!(usage.total_tokens, 12);
                assert_eq!(usage.cost.total, 0.3);
            }
            other => panic!("expected assistant, got {other:?}"),
        }
        assert_eq!(msg.content().unwrap().to_text(), "Hi!");
    }

    #[test]
    fn decodes_string_content_user_message() {
        let msg: Message =
            serde_json::from_str(r#"{"role":"user","content":"Hello","timestamp":1}"#).unwrap();
        assert_eq!(msg.content().unwrap().to_text(), "Hello");
    }

    #[test]
    fn unknown_content_block_does_not_fail_decode() {
        let msg: Message = serde_json::from_str(
            r#"{"role":"user","content":[{"type":"something_new","x":1},{"type":"text","text":"ok"}],"timestamp":1}"#,
        )
        .unwrap();
        let blocks = msg.content().unwrap().blocks();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].type_name(), "something_new");
        assert!(matches!(blocks[0], ContentBlock::Unknown(_)));
        assert_eq!(msg.content().unwrap().to_text(), "ok");
    }

    /// Regression: real `codemode` tool results carry an image block, and the
    /// wire field is `mimeType`. A snake_case field name here silently failed
    /// the whole untagged `Content` enum, turning the entry into `Unknown`.
    #[test]
    fn decodes_image_block_with_camel_case_mime_type() {
        let msg: Message = serde_json::from_str(
            r#"{"role":"toolResult","toolCallId":"c1","toolName":"codemode",
                "content":[{"type":"text","text":"Script completed"},
                           {"type":"image","data":"iVBOR","mimeType":"image/png"}],
                "isError":false,"timestamp":1}"#,
        )
        .unwrap();
        let blocks = msg.content().unwrap().blocks();
        assert_eq!(blocks.len(), 2);
        assert_eq!(
            blocks[1],
            ContentBlock::Image {
                data: "iVBOR".into(),
                mime_type: "image/png".into()
            }
        );
    }

    #[test]
    fn decodes_tool_call_block_with_thought_signature() {
        let msg: Message = serde_json::from_str(
            r#"{"role":"assistant","content":[{"type":"toolCall","id":"c1","name":"bash",
                "arguments":{"command":"ls"},"thoughtSignature":"opaque"}],
                "stopReason":"toolUse","timestamp":1}"#,
        )
        .unwrap();
        match &msg.content().unwrap().blocks()[0] {
            ContentBlock::ToolCall {
                name,
                arguments,
                thought_signature,
                ..
            } => {
                assert_eq!(name, "bash");
                assert_eq!(arguments["command"], "ls");
                assert_eq!(thought_signature.as_deref(), Some("opaque"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn text_signature_uses_camel_case_on_the_wire() {
        let msg: Message = serde_json::from_str(
            r#"{"role":"user","content":[{"type":"text","text":"hi","textSignature":"sig"}],"timestamp":1}"#,
        )
        .unwrap();
        assert_eq!(
            msg.content().unwrap().blocks()[0],
            ContentBlock::Text {
                text: "hi".into(),
                text_signature: Some("sig".into())
            }
        );
    }

    #[test]
    fn unknown_stop_reason_decodes_to_unknown() {
        let msg: Message = serde_json::from_str(
            r#"{"role":"assistant","content":[],"stopReason":"brand_new","timestamp":1}"#,
        )
        .unwrap();
        match msg {
            Message::Assistant { stop_reason, .. } => assert_eq!(stop_reason, StopReason::Unknown),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn decodes_tool_result() {
        let msg: Message = serde_json::from_str(
            r#"{"role":"toolResult","toolCallId":"call_1","toolName":"bash",
                "content":[{"type":"text","text":"out"}],"isError":false,"timestamp":3}"#,
        )
        .unwrap();
        match &msg {
            Message::ToolResult {
                tool_call_id,
                tool_name,
                is_error,
                ..
            } => {
                assert_eq!(tool_call_id, "call_1");
                assert_eq!(tool_name, "bash");
                assert!(!is_error);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn model_decodes_thinking_level_map() {
        // Some models remap or withdraw levels; `null` means "not offered".
        let m: Model = serde_json::from_str(
            r#"{"id":"claude-fable-5","provider":"anthropic","reasoning":true,
                "thinkingLevelMap":{"xhigh":"xhigh","max":"max","off":null}}"#,
        )
        .unwrap();
        let map = m.thinking_level_map.unwrap();
        assert_eq!(map.get("xhigh"), Some(&Some("xhigh".to_string())));
        assert_eq!(map.get("off"), Some(&None));
    }

    #[test]
    fn model_without_thinking_level_map_decodes() {
        let m: Model = serde_json::from_str(
            r#"{"id":"m","provider":"p","reasoning":true,"thinkingLevelMap":null}"#,
        )
        .unwrap();
        assert!(m.thinking_level_map.is_none());
    }

    #[test]
    fn model_qualified_id() {
        let m: Model = serde_json::from_str(
            r#"{"id":"claude-sonnet-4-5","name":"Claude Sonnet 4.5","provider":"anthropic",
                "api":"anthropic-messages","reasoning":true,"input":["text","image"],
                "contextWindow":200000,"maxTokens":16384}"#,
        )
        .unwrap();
        assert_eq!(m.qualified_id(), "anthropic/claude-sonnet-4-5");
        assert_eq!(m.label(), "Claude Sonnet 4.5");
    }
}
