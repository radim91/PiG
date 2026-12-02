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
}

impl ChatSession {
    pub fn new() -> Self {
        Self {
            conversation: RefCell::new(Conversation::new()),
            view: ChatView::new(),
            session_path: RefCell::new(None),
            wired: std::cell::Cell::new(false),
        }
    }

    /// Claim the one-time composer wiring. Returns `true` on the first call.
    pub fn claim_wiring(&self) -> bool {
        !self.wired.replace(true)
    }

    /// Fold an event into the transcript and update the widget.
    pub fn apply(&self, event: &Event) -> Change {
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
