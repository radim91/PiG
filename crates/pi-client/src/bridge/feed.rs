//! Turning Pi's events into what the phone shows.
//!
//! Separate from the server so the mapping is testable without binding a
//! port, and separate from the GTK side so it is testable without a display.

use super::state::Update;
use crate::rpc::{AssistantMessageEvent, Event, Message};

/// What the phone should be told about `event`, if anything.
///
/// Most events are machinery a person reading on a small screen has no use
/// for; returning `None` for them keeps the stream to what is worth showing.
pub fn translate(event: &Event) -> Option<Update> {
    match event {
        Event::AgentStart => Some(Update::Running { running: true }),

        // `agent_end` is not idle — retries, compaction and queued work can
        // follow — so only `agent_settled` reports a run as over.
        Event::AgentSettled { .. } => Some(Update::Running { running: false }),

        Event::MessageUpdate {
            assistant_message_event,
            ..
        } => translate_assistant(assistant_message_event),

        Event::MessageEnd { message } => {
            let text = message_text(message);
            // A tool-only turn has no text; forwarding it opens an empty
            // bubble on the phone.
            if text.trim().is_empty() {
                None
            } else {
                Some(Update::Message {
                    role: role_of(message).to_string(),
                    text,
                })
            }
        }

        _ => None,
    }
}

fn translate_assistant(event: &AssistantMessageEvent) -> Option<Update> {
    match event {
        AssistantMessageEvent::TextDelta { delta, .. } => Some(Update::Delta {
            text: delta.clone(),
        }),

        // Reasoning is deliberately not mirrored. It is the bulkiest part of
        // a run and the least useful on a phone screen, and the point of the
        // bridge is to see what the agent is doing, not how it got there.
        AssistantMessageEvent::ToolCallStart { tool_name, .. } => Some(Update::Tool {
            name: tool_name.clone(),
            summary: String::new(),
        }),

        _ => None,
    }
}

fn message_text(message: &Message) -> String {
    match message {
        Message::System { content, .. }
        | Message::User { content, .. }
        | Message::Assistant { content, .. } => content.to_text(),
        // Tool results are reported by their call, not replayed in full: a
        // `read` of a large file would otherwise flood the phone.
        _ => String::new(),
    }
}

fn role_of(message: &Message) -> &'static str {
    match message {
        Message::System { .. } => "system",
        Message::User { .. } => "user",
        _ => "assistant",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::{Content, ContentBlock};

    fn blocks(text: &str) -> Content {
        Content::Blocks(vec![ContentBlock::Text {
            text: text.into(),
            text_signature: None,
        }])
    }

    fn assistant(content: Content) -> Message {
        Message::Assistant {
            content,
            api: String::new(),
            provider: String::new(),
            model: String::new(),
            thinking_level: None,
            usage: Default::default(),
            stop_reason: crate::rpc::StopReason::Stop,
            error_message: None,
            timestamp: 0,
        }
    }

    fn update(event: AssistantMessageEvent) -> Event {
        Event::MessageUpdate {
            usage: Default::default(),
            assistant_message_event: event,
        }
    }

    #[test]
    fn a_run_starting_and_settling_is_reported() {
        assert!(matches!(
            translate(&Event::AgentStart),
            Some(Update::Running { running: true })
        ));
        assert!(matches!(
            translate(&Event::AgentSettled { aborted: false }),
            Some(Update::Running { running: false })
        ));
    }

    #[test]
    fn agent_end_is_not_treated_as_idle() {
        // Retries, compaction and queued work follow it; only
        // `agent_settled` means the run is over.
        let event = Event::AgentEnd {
            messages: Vec::new(),
            will_retry: false,
        };
        assert!(translate(&event).is_none());
    }

    #[test]
    fn text_deltas_are_forwarded() {
        let event = update(AssistantMessageEvent::TextDelta {
            content_index: 0,
            delta: "hello".into(),
        });
        assert!(matches!(
            translate(&event),
            Some(Update::Delta { text }) if text == "hello"
        ));
    }

    #[test]
    fn reasoning_is_not_mirrored() {
        // The bulkiest part of a run and the least useful on a phone.
        let event = update(AssistantMessageEvent::ThinkingDelta {
            content_index: 0,
            delta: "pondering".into(),
        });
        assert!(translate(&event).is_none());
    }

    #[test]
    fn a_finished_message_is_authoritative() {
        let event = Event::MessageEnd {
            message: assistant(blocks("done")),
        };
        match translate(&event) {
            Some(Update::Message { role, text }) => {
                assert_eq!(role, "assistant");
                assert_eq!(text, "done");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn multiple_text_blocks_are_joined() {
        let content = Content::Blocks(vec![
            ContentBlock::Text {
                text: "one ".into(),
                text_signature: None,
            },
            ContentBlock::Text {
                text: "two".into(),
                text_signature: None,
            },
        ]);
        let event = Event::MessageEnd {
            message: assistant(content),
        };
        assert!(matches!(
            translate(&event),
            Some(Update::Message { text, .. }) if text == "one two"
        ));
    }

    #[test]
    fn a_user_message_keeps_its_role() {
        // The phone styles the two differently; getting this wrong makes a
        // transcript unreadable.
        let event = Event::MessageEnd {
            message: Message::User {
                content: blocks("my question"),
                timestamp: 0,
            },
        };
        assert!(matches!(
            translate(&event),
            Some(Update::Message { role, .. }) if role == "user"
        ));
    }

    #[test]
    fn a_message_with_no_text_is_dropped() {
        // A tool-only turn would render as an empty bubble.
        let event = Event::MessageEnd {
            message: assistant(Content::Blocks(Vec::new())),
        };
        assert!(translate(&event).is_none());
    }

    #[test]
    fn tool_calls_are_named() {
        let event = update(AssistantMessageEvent::ToolCallStart {
            content_index: 0,
            id: "t1".into(),
            tool_name: "bash".into(),
        });
        assert!(matches!(
            translate(&event),
            Some(Update::Tool { name, .. }) if name == "bash"
        ));
    }
}
