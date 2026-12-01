//! Pi's RPC-mode protocol: framing, command/response correlation, event types.
//!
//! GTK-free by construction (see AGENTS.md § Crate layout): everything here is
//! testable headlessly with fixture JSONL in and decoded values out.

pub mod command;
pub mod commands;
pub mod event;
pub mod extension_ui;
pub mod framing;
pub mod message;
pub mod transport;

pub use command::{
    Command, CommandInfo, ContextUsage, Disposition, PromptAccepted, QueueMode, Response,
    SessionState, SessionStats, StreamingBehavior, TokenTotals,
};
pub use commands::{classify, complete, Completion, Submission};
pub use event::{AssistantMessageEvent, Event};
pub use extension_ui::{ExtensionUiRequest, ExtensionUiResponse, NotifyType};
pub use framing::{encode_record, FramingError, JsonlDecoder};
pub use message::{Content, ContentBlock, ImageAttachment, Message, Model, StopReason, Usage};
pub use transport::{Transport, TransportError};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One decoded record read from Pi's stdout.
///
/// Decoding is total: a record that matches no known shape becomes
/// [`Inbound::Unparsed`] rather than an error, so a protocol addition in a newer
/// Pi can never stall the stream. Callers log unparsed records — never silently
/// drop them (AGENTS.md § Conventions).
#[derive(Debug, Clone, PartialEq)]
pub enum Inbound {
    /// Reply to a command, correlated by `id`.
    Response(Response),
    /// Session activity.
    Event(Event),
    /// An extension asking for user interaction.
    ExtensionUi(ExtensionUiRequest),
    /// Valid JSON that matched no known record shape.
    Unparsed(Value),
}

/// Minimal discriminator used before committing to a full decode.
#[derive(Deserialize)]
struct RecordType<'a> {
    #[serde(borrow, default)]
    r#type: Option<&'a str>,
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("record is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// Decode one stdout record.
pub fn decode_inbound(raw: &str) -> Result<Inbound, DecodeError> {
    let value: Value = serde_json::from_str(raw)?;
    let kind = serde_json::from_str::<RecordType>(raw)
        .ok()
        .and_then(|r| r.r#type)
        .map(str::to_owned);

    Ok(match kind.as_deref() {
        Some("response") => match serde_json::from_value::<Response>(value.clone()) {
            Ok(r) => Inbound::Response(r),
            Err(_) => Inbound::Unparsed(value),
        },
        Some("extension_ui_request") => {
            match serde_json::from_value::<ExtensionUiRequest>(value.clone()) {
                Ok(r) => Inbound::ExtensionUi(r),
                Err(_) => Inbound::Unparsed(value),
            }
        }
        Some(_) => match serde_json::from_value::<Event>(value.clone()) {
            Ok(e) => Inbound::Event(e),
            Err(_) => Inbound::Unparsed(value),
        },
        None => Inbound::Unparsed(value),
    })
}

/// A command plus the id used to correlate its response.
#[derive(Debug, Clone, Serialize)]
pub struct OutboundCommand<'a> {
    pub id: &'a str,
    #[serde(flatten)]
    pub command: &'a Command,
}

/// An `extension_ui_response` record as written to stdin.
#[derive(Debug, Clone, Serialize)]
pub struct OutboundExtensionUiResponse<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(flatten)]
    pub response: &'a ExtensionUiResponse,
}

impl<'a> OutboundExtensionUiResponse<'a> {
    pub fn new(response: &'a ExtensionUiResponse) -> Self {
        Self {
            kind: "extension_ui_response",
            response,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_response_record() {
        let r = decode_inbound(
            r#"{"id":"req-1","type":"response","command":"prompt","success":true,
                "data":{"disposition":"started"}}"#,
        )
        .unwrap();
        match r {
            Inbound::Response(resp) => {
                assert_eq!(resp.id.as_deref(), Some("req-1"));
                assert_eq!(resp.command, "prompt");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn decodes_event_record() {
        let r = decode_inbound(r#"{"type":"agent_settled","aborted":false}"#).unwrap();
        assert!(matches!(
            r,
            Inbound::Event(Event::AgentSettled { aborted: false })
        ));
    }

    #[test]
    fn decodes_extension_ui_request() {
        let r = decode_inbound(
            r#"{"type":"extension_ui_request","id":"u1","method":"confirm","title":"t"}"#,
        )
        .unwrap();
        match r {
            Inbound::ExtensionUi(req) => {
                assert_eq!(req.method_name(), "confirm");
                assert!(req.expects_response());
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn untyped_json_becomes_unparsed() {
        let r = decode_inbound(r#"{"hello":"world"}"#).unwrap();
        assert!(matches!(r, Inbound::Unparsed(_)));
    }

    #[test]
    fn malformed_json_is_an_error() {
        assert!(decode_inbound("{not json").is_err());
    }

    #[test]
    fn outbound_command_flattens_id_and_type() {
        let cmd = Command::Prompt {
            message: "hi".into(),
            images: vec![],
            streaming_behavior: None,
        };
        let out = OutboundCommand {
            id: "req-9",
            command: &cmd,
        };
        let v = serde_json::to_value(&out).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"id":"req-9","type":"prompt","message":"hi"})
        );
    }

    #[test]
    fn outbound_extension_ui_response_has_type_tag() {
        let resp = ExtensionUiResponse::value("u1", "Allow");
        let v = serde_json::to_value(OutboundExtensionUiResponse::new(&resp)).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type":"extension_ui_response","id":"u1","value":"Allow"})
        );
    }

    #[test]
    fn record_with_unicode_separators_survives_decode() {
        let r = decode_inbound("{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"contentIndex\":0,\"delta\":\"a\u{2028}b\"}}").unwrap();
        match r {
            Inbound::Event(Event::MessageUpdate {
                assistant_message_event: AssistantMessageEvent::TextDelta { delta, .. },
                ..
            }) => assert_eq!(delta, "a\u{2028}b"),
            other => panic!("unexpected {other:?}"),
        }
    }
}
