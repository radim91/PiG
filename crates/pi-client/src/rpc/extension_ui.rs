//! The extension-UI subprotocol: `extension_ui_request` (stdout) and
//! `extension_ui_response` (stdin).
//!
//! Mirrors `docs/pi-rpc/rpc-extension-ui.md`. This is how PiG's bundled
//! permission extension raises dialogs: there is no structured permission
//! message in the protocol, only generic `select` / `confirm` dialogs whose
//! `title` / `message` carry free text.
//!
//! Dialog methods (`select`, `confirm`, `input`, `editor`) block the extension
//! until a matching `extension_ui_response` arrives. Fire-and-forget methods
//! (`notify`, `setStatus`, `setWidget`, `setTitle`, `set_editor_text`) expect no
//! reply and may be rendered or ignored.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A request from an extension for user interaction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method")]
pub enum ExtensionUiRequest {
    #[serde(rename = "select")]
    Select {
        id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        options: Vec<String>,
        /// Milliseconds. The agent side auto-resolves when it expires, so a
        /// client need not track the timeout itself.
        #[serde(default)]
        timeout: Option<u64>,
    },
    #[serde(rename = "confirm")]
    Confirm {
        id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        timeout: Option<u64>,
    },
    #[serde(rename = "input")]
    Input {
        id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        placeholder: Option<String>,
        #[serde(default)]
        timeout: Option<u64>,
    },
    #[serde(rename = "editor")]
    Editor {
        id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        prefill: Option<String>,
        #[serde(default)]
        timeout: Option<u64>,
    },
    #[serde(rename = "notify", rename_all = "camelCase")]
    Notify {
        id: String,
        #[serde(default)]
        message: String,
        #[serde(default)]
        notify_type: Option<NotifyType>,
    },
    #[serde(rename = "setStatus", rename_all = "camelCase")]
    SetStatus {
        id: String,
        #[serde(default)]
        status_key: Option<String>,
        /// Absent clears the entry for `status_key`.
        #[serde(default)]
        status_text: Option<String>,
    },
    #[serde(rename = "setWidget", rename_all = "camelCase")]
    SetWidget {
        id: String,
        #[serde(default)]
        widget_key: Option<String>,
        /// Absent clears the widget.
        #[serde(default)]
        widget_lines: Option<Vec<String>>,
        #[serde(default)]
        widget_placement: Option<String>,
    },
    #[serde(rename = "setTitle")]
    SetTitle {
        id: String,
        #[serde(default)]
        title: Option<String>,
    },
    #[serde(rename = "set_editor_text")]
    SetEditorText {
        id: String,
        #[serde(default)]
        text: String,
    },
    /// A method not known to this snapshot. Never answered automatically.
    #[serde(untagged)]
    Unknown(Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifyType {
    Info,
    Warning,
    Error,
    #[serde(other)]
    Unknown,
}

impl ExtensionUiRequest {
    pub fn id(&self) -> Option<&str> {
        match self {
            ExtensionUiRequest::Select { id, .. }
            | ExtensionUiRequest::Confirm { id, .. }
            | ExtensionUiRequest::Input { id, .. }
            | ExtensionUiRequest::Editor { id, .. }
            | ExtensionUiRequest::Notify { id, .. }
            | ExtensionUiRequest::SetStatus { id, .. }
            | ExtensionUiRequest::SetWidget { id, .. }
            | ExtensionUiRequest::SetTitle { id, .. }
            | ExtensionUiRequest::SetEditorText { id, .. } => Some(id),
            ExtensionUiRequest::Unknown(v) => v.get("id").and_then(Value::as_str),
        }
    }

    /// Whether Pi blocks waiting for an `extension_ui_response` with this id.
    pub fn expects_response(&self) -> bool {
        matches!(
            self,
            ExtensionUiRequest::Select { .. }
                | ExtensionUiRequest::Confirm { .. }
                | ExtensionUiRequest::Input { .. }
                | ExtensionUiRequest::Editor { .. }
        )
    }

    pub fn method_name(&self) -> &str {
        match self {
            ExtensionUiRequest::Select { .. } => "select",
            ExtensionUiRequest::Confirm { .. } => "confirm",
            ExtensionUiRequest::Input { .. } => "input",
            ExtensionUiRequest::Editor { .. } => "editor",
            ExtensionUiRequest::Notify { .. } => "notify",
            ExtensionUiRequest::SetStatus { .. } => "setStatus",
            ExtensionUiRequest::SetWidget { .. } => "setWidget",
            ExtensionUiRequest::SetTitle { .. } => "setTitle",
            ExtensionUiRequest::SetEditorText { .. } => "set_editor_text",
            ExtensionUiRequest::Unknown(v) => v
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("<unknown>"),
        }
    }
}

/// The client's answer to a dialog request. Exactly one of `value`,
/// `confirmed`, or `cancelled` is meaningful per dialog kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionUiResponse {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<bool>,
}

impl ExtensionUiResponse {
    /// Answer `select` / `input` / `editor` with a value.
    pub fn value(id: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            value: Some(value.into()),
            confirmed: None,
            cancelled: None,
        }
    }

    /// Answer `confirm`.
    pub fn confirmed(id: impl Into<String>, confirmed: bool) -> Self {
        Self {
            id: id.into(),
            value: None,
            confirmed: Some(confirmed),
            cancelled: None,
        }
    }

    /// Dismiss any dialog: the extension sees `undefined` (or `false` for
    /// `confirm`).
    pub fn cancelled(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            value: None,
            confirmed: None,
            cancelled: Some(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decodes_select_request() {
        let r: ExtensionUiRequest = serde_json::from_str(
            r#"{"type":"extension_ui_request","id":"uuid-1","method":"select",
                "title":"Allow dangerous command?","options":["Allow","Block"],"timeout":10000}"#,
        )
        .unwrap();
        assert_eq!(r.id(), Some("uuid-1"));
        assert!(r.expects_response());
        match r {
            ExtensionUiRequest::Select {
                options, timeout, ..
            } => {
                assert_eq!(options, vec!["Allow", "Block"]);
                assert_eq!(timeout, Some(10000));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn notify_is_fire_and_forget() {
        let r: ExtensionUiRequest = serde_json::from_str(
            r#"{"type":"extension_ui_request","id":"uuid-5","method":"notify",
                "message":"Command blocked by user","notifyType":"warning"}"#,
        )
        .unwrap();
        assert!(!r.expects_response());
        assert_eq!(r.method_name(), "notify");
    }

    #[test]
    fn unknown_method_is_preserved_and_not_auto_answered() {
        let r: ExtensionUiRequest = serde_json::from_str(
            r#"{"type":"extension_ui_request","id":"x","method":"future_thing"}"#,
        )
        .unwrap();
        assert_eq!(r.method_name(), "future_thing");
        assert_eq!(r.id(), Some("x"));
        assert!(!r.expects_response());
    }

    #[test]
    fn response_encodings_are_minimal() {
        assert_eq!(
            serde_json::to_value(ExtensionUiResponse::value("uuid-1", "Allow")).unwrap(),
            json!({"id":"uuid-1","value":"Allow"})
        );
        assert_eq!(
            serde_json::to_value(ExtensionUiResponse::confirmed("uuid-2", true)).unwrap(),
            json!({"id":"uuid-2","confirmed":true})
        );
        assert_eq!(
            serde_json::to_value(ExtensionUiResponse::cancelled("uuid-3")).unwrap(),
            json!({"id":"uuid-3","cancelled":true})
        );
    }
}
