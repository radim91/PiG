//! Per-project chat state held on the UI thread.
//!
//! One [`ChatSession`] per opened project: its transcript model plus the widget
//! rendering it. Kept alive once created so switching projects is instant in
//! both directions and a run that is not being watched keeps streaming into its
//! own conversation.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use pi_client::rpc::Event;

use crate::conversation::{Change, Conversation};
use crate::ui::chat_view::ChatView;

/// The transcript and view for one project.
pub struct ChatSession {
    pub conversation: RefCell<Conversation>,
    pub view: ChatView,
    /// Session file currently shown, if any.
    pub session_path: RefCell<Option<std::path::PathBuf>>,
    /// Whether the composer signals have been connected. Connecting twice would
    /// submit every message twice.
    wired: std::cell::Cell<bool>,
    /// Set while a `switch_session` is in flight.
    ///
    /// **Measured against pi 1.6.1:** switching ends the run in progress, and
    /// the resulting `agent_settled { aborted: true }` arrives *after* the
    /// switch command — 7ms after, in a probe. Without this the abort is
    /// folded into the chat just opened, which then shows "Aborted" for a run
    /// it never started.
    switching: std::cell::Cell<bool>,
    /// When the in-flight switch was requested, for the stale-marker backstop.
    switch_started: std::cell::Cell<Option<std::time::Instant>>,
}

impl ChatSession {
    pub fn new() -> Self {
        Self {
            conversation: RefCell::new(Conversation::new()),
            view: ChatView::new(),
            session_path: RefCell::new(None),
            wired: std::cell::Cell::new(false),
            switching: std::cell::Cell::new(false),
            switch_started: std::cell::Cell::new(None),
        }
    }

    /// Claim the one-time composer wiring. Returns `true` on the first call.
    pub fn claim_wiring(&self) -> bool {
        !self.wired.replace(true)
    }

    /// Mark that a chat switch has been requested.
    ///
    /// Paired with `end_switch` on the command's response. A switch whose
    /// response never arrives would otherwise leave this set forever, and a
    /// stuck marker swallows every event in the chat — worse than the
    /// misattributed abort it exists to prevent. `clear_stale_switch` is the
    /// backstop.
    pub fn begin_switch(&self) {
        self.switching.set(true);
        self.switch_started.set(Some(std::time::Instant::now()));
    }

    /// Release a switch marker that was never answered.
    ///
    /// Returns `true` if one was cleared.
    pub fn clear_stale_switch(&self, now: std::time::Instant, after: std::time::Duration) -> bool {
        if !self.switching.get() {
            return false;
        }
        let stale = self
            .switch_started
            .get()
            .is_some_and(|started| now.duration_since(started) >= after);
        if stale {
            tracing::warn!("switch marker was never answered; releasing it");
            self.end_switch();
        }
        stale
    }

    /// Whether a switch is in flight, for the self-test.
    pub fn is_switching(&self) -> bool {
        self.switching.get()
    }

    /// Mark the switch complete: events from here on belong to the new chat.
    pub fn end_switch(&self) {
        self.switching.set(false);
        self.switch_started.set(None);
    }

    /// Fold an event into the transcript and update the widget.
    pub fn apply(&self, event: &Event) -> Change {
        if self.switching.get() && is_previous_chats_business(event) {
            tracing::debug!(
                event = event.type_name(),
                "dropped: belongs to the chat being left"
            );
            return Change::None;
        }
        let change = self.conversation.borrow_mut().apply(event);
        if change != Change::None {
            self.view.apply(&self.conversation.borrow(), &change);
        }
        change
    }

    /// Echo a submitted message immediately, before Pi round-trips it.
    pub fn echo_user(&self, text: String) {
        let change = self.conversation.borrow_mut().push_local_user(text);
        self.view.apply(&self.conversation.borrow(), &change);
    }

    /// Put the run state back after reloading a chat that is still working.
    pub fn resume_running(&self) {
        let change = self.conversation.borrow_mut().resume_running();
        self.view.apply(&self.conversation.borrow(), &change);
    }

    /// Mark the in-flight run as failed, with a visible reason.
    pub fn fail_run(&self, reason: &str) {
        let change = self.conversation.borrow_mut().fail_run(reason);
        if change != Change::None {
            self.view.apply(&self.conversation.borrow(), &change);
        }
    }

    /// Show the result of a slash command the user invoked.
    ///
    /// Rendered as a system turn: it is presentation, not conversation — the
    /// command never reached the model and is not part of the session, so it
    /// must not look like a message either side sent.
    pub fn echo_command_output(&self, command: &str, output: &str) {
        let change = self
            .conversation
            .borrow_mut()
            .push_command_output(command, output);
        self.view.apply(&self.conversation.borrow(), &change);
    }

    /// Show what the agent changed during the run that just settled.
    pub fn echo_file_changes(&self, touched: &[crate::agent_changes::Touched]) {
        let files = touched
            .iter()
            .map(|t| crate::conversation::ChangedFile {
                path: t.path.clone(),
                kind: crate::agent_changes::describe(t).to_string(),
            })
            .collect();
        let change = self.conversation.borrow_mut().push_file_changes(files);
        self.view.apply(&self.conversation.borrow(), &change);
    }

    /// Replace the transcript, e.g. after switching chats.
    /// Redraw the transcript from the model it already holds.
    ///
    /// Used when a display setting changes — the conversation is unchanged,
    /// only how it is rendered.
    pub fn redraw(&self) {
        self.view.apply(
            &self.conversation.borrow(),
            &crate::conversation::Change::Reset,
        );
    }

    pub fn load(&self, messages: Vec<pi_client::rpc::Message>) {
        let change = self.conversation.borrow_mut().load(messages);
        self.view.apply(&self.conversation.borrow(), &change);
    }

    pub fn is_running(&self) -> bool {
        self.conversation.borrow().is_running()
    }
}

/// Whether an event arriving during a switch belongs to the chat being left.
///
/// Only the tail of an interrupted run: the abort pi raises by switching, and
/// anything still streaming from it. A `session_switched` or a fresh
/// `agent_start` is about the *new* chat and must get through, or the chat
/// would never become live again.
pub fn is_previous_chats_business(event: &Event) -> bool {
    match event {
        // The one this exists for.
        Event::AgentSettled { .. } | Event::AgentEnd { .. } => true,
        // Deltas still draining from the interrupted reply.
        Event::MessageUpdate { .. } | Event::MessageEnd { .. } => true,
        Event::ToolExecutionStart { .. } | Event::ToolExecutionEnd { .. } => true,
        _ => false,
    }
}

impl Default for ChatSession {
    fn default() -> Self {
        Self::new()
    }
}

/// Every opened project's chat state.
///
/// Sessions are created lazily on first open and never evicted: switching away
/// from a project must not discard its transcript or interrupt its run.
#[derive(Default)]
pub struct SessionRegistry {
    sessions: RefCell<HashMap<String, Rc<ChatSession>>>,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Get or create the session for a project.
    pub fn get_or_create(&self, project_id: &str) -> Rc<ChatSession> {
        self.sessions
            .borrow_mut()
            .entry(project_id.to_string())
            .or_insert_with(|| Rc::new(ChatSession::new()))
            .clone()
    }

    /// Get the session for a project if it has been opened.
    pub fn get(&self, project_id: &str) -> Option<Rc<ChatSession>> {
        self.sessions.borrow().get(project_id).cloned()
    }

    pub fn len(&self) -> usize {
        self.sessions.borrow().len()
    }

    /// Every open session, for settings that affect all of them.
    pub fn all(&self) -> Vec<Rc<ChatSession>> {
        self.sessions.borrow().values().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.borrow().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Measured against pi 1.6.1: switching chats ends the run in progress,
    /// and the abort lands ~7ms *after* the switch command. These assert the
    /// rule that keeps that tail out of the chat just opened.
    #[test]
    fn the_abort_caused_by_switching_is_not_the_new_chats() {
        assert!(is_previous_chats_business(&Event::AgentSettled {
            aborted: true
        }));
        assert!(is_previous_chats_business(&Event::AgentEnd {
            messages: Vec::new(),
            will_retry: false,
        }));
    }

    #[test]
    fn output_still_draining_from_the_old_run_is_dropped() {
        // Deltas from the interrupted reply would otherwise append to the
        // transcript of the chat being opened.
        assert!(is_previous_chats_business(&Event::MessageUpdate {
            usage: Default::default(),
            assistant_message_event: pi_client::rpc::AssistantMessageEvent::TextDelta {
                content_index: 0,
                delta: "tail".into(),
            },
        }));
    }

    #[test]
    fn a_new_run_in_the_new_chat_gets_through() {
        // Dropping this would leave the chat unable to ever become live
        // again — a worse failure than the one being fixed.
        assert!(!is_previous_chats_business(&Event::AgentStart));
    }

    // The marker's own lifecycle needs a ChatSession, which builds widgets
    // and so cannot run headless; the self-test covers it against the real
    // window instead.
}
