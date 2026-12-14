//! The displayable transcript model.
//!
//! Plain Rust, no GTK types: AGENTS.md § Testing requires `pig`'s own logic to
//! be separable from `impl` blocks on GTK types and unit tested, since there
//! are no automated widget tests in v1.
//!
//! Streaming rules this model enforces (`docs/pi-rpc/json.md`):
//!
//! - `message_update` carries **deltas only**; they are accumulated per
//!   `contentIndex`.
//! - `*_end` events carry authoritative content for one block, which
//!   **replaces** whatever was accumulated.
//! - `message_end` carries the authoritative whole message, which replaces the
//!   entire in-progress message.
//! - `agent_end` is **not** idle; only `agent_settled` is.

use std::collections::BTreeMap;

use crate::download_progress::DownloadProgress;
use pi_client::rpc::event::AssistantMessageEvent;
use pi_client::rpc::{Content, ContentBlock, Event, Message, StopReason, Usage};

/// One rendered block inside a turn.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text(String),
    /// Model reasoning. Rendered collapsed by default.
    Thinking(String),
    ToolCall(ToolCall),
    Image {
        mime_type: String,
        data: String,
    },
    /// Files the agent changed during one run.
    ///
    /// Reported in the transcript rather than in a panel: it is feedback
    /// about a run, like the token counter, not standing state. Managing the
    /// repository is a separate task with its own applications.
    FileChanges(Vec<ChangedFile>),
}

/// One path a run touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    /// "added", "modified", … — already resolved for display.
    pub kind: String,
}

/// A tool call and, once it arrives, its result.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Serialized arguments. Accumulated from deltas while streaming, then
    /// replaced by the authoritative value.
    pub arguments: String,
    pub status: ToolStatus,
    /// Result text, once the tool has run.
    pub output: Option<String>,
    pub duration_ms: Option<u64>,
    /// How far a download inside this call has got, while it runs.
    ///
    /// Only ever set for a `bash` call whose command is a recognised
    /// downloader, and cleared when the call ends: a finished tool reports a
    /// duration, and a bar frozen at 97% beside it would claim the transfer
    /// never completed.
    pub progress: Option<DownloadProgress>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    /// Arguments still streaming.
    Pending,
    /// Executing.
    Running,
    Ok,
    Error,
}

/// Who produced a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    /// A direct `bash` command, an extension message, or a branch/compaction
    /// summary — shown, but visually distinct from the conversation proper.
    System,
}

/// One message in the transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub role: Role,
    pub blocks: Vec<Block>,
    /// True while this turn is still streaming.
    pub streaming: bool,
    pub usage: Option<Usage>,
    /// Set when the turn ended in an error or was aborted.
    pub error: Option<String>,
    /// Why the model stopped, when it stopped for a reason worth acting on.
    ///
    /// Only `Length` is kept: a reply cut off at the output limit is the one
    /// case where offering to continue is the obvious next step.
    pub truncated: bool,
}

impl Turn {
    /// Create a new turn with the given role.
    pub fn new(role: Role) -> Self {
        Self {
            role,
            blocks: Vec::new(),
            streaming: false,
            usage: None,
            error: None,
            truncated: false,
        }
    }

    /// Concatenated visible text, for titles and accessibility labels.
    /// Whether this turn carries an answer worth copying.
    ///
    /// A turn made only of reasoning or tool calls is not one: those are
    /// machinery, and copying them is never what "copy this reply" means.
    pub fn has_answer(&self) -> bool {
        self.blocks
            .iter()
            .any(|b| matches!(b, Block::Text(t) if !t.trim().is_empty()))
    }

    /// The answer text, for the clipboard.
    ///
    /// Text blocks only. Reasoning is scaffolding around the answer and tool
    /// arguments are machine detail; pasting either into a document is not
    /// what the reader asked for.
    pub fn text_for_copy(&self) -> String {
        self.blocks
            .iter()
            .filter_map(|b| match b {
                Block::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Everything in this turn that a reader could search for.
    ///
    /// Wider than `text()`: reasoning, tool arguments and tool output are all
    /// on screen, so a search that skipped them would miss what the reader
    /// can see and failed to find.
    pub fn searchable(&self) -> String {
        let mut out = String::new();
        for block in &self.blocks {
            match block {
                Block::Text(t) | Block::Thinking(t) => out.push_str(t),
                Block::ToolCall(call) => {
                    out.push_str(&call.name);
                    out.push(' ');
                    out.push_str(&call.arguments);
                    if let Some(output) = &call.output {
                        out.push(' ');
                        out.push_str(output);
                    }
                }
                Block::FileChanges(files) => {
                    for file in files {
                        out.push_str(&file.path);
                        out.push(' ');
                    }
                }
                Block::Image { .. } => {}
            }
            out.push('\n');
        }
        out
    }

    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .filter_map(|b| match b {
                Block::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.blocks.iter().filter_map(|b| match b {
            Block::ToolCall(tc) => Some(tc),
            _ => None,
        })
    }
}

/// What changed, so the view can update incrementally instead of rebuilding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Nothing visible changed.
    None,
    /// A turn was appended.
    Appended(usize),
    /// An existing turn changed.
    Updated(usize),
    /// Run state changed (spinner / abort button).
    RunState,
    /// Everything changed; rebuild.
    Reset,
}

/// The transcript of one chat.
#[derive(Debug, Clone, Default)]
pub struct Conversation {
    turns: Vec<Turn>,
    /// Index of the assistant turn currently streaming, if any.
    active: Option<usize>,
    /// Accumulated deltas for the active message, keyed by `contentIndex`.
    /// Separate from `turns` so an authoritative `message_end` can discard them
    /// wholesale rather than trying to reconcile.
    pending: BTreeMap<usize, PendingBlock>,
    /// True between `agent_start` and `agent_settled`.
    running: bool,
    /// A prompt is in flight and the agent has not produced output yet.
    awaiting_agent: bool,
    /// Pending steering / follow-up messages, from `queue_update`.
    queued: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum PendingBlock {
    Text(String),
    Thinking(String),
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
}

impl Conversation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Name of a tool currently executing, if any.
    ///
    /// Searched from the end: a long-running tool is in the newest turn, and
    /// an older `Running` status can only be a call whose end event never
    /// arrived.
    pub fn running_tool(&self) -> Option<&str> {
        self.turns.iter().rev().find_map(|turn| {
            turn.tool_calls()
                .find(|tc| tc.status == ToolStatus::Running)
                .map(|tc| tc.name.as_str())
        })
    }

    /// Whether a running tool is one `abort_bash` can interrupt.
    ///
    /// `abort` ends the agent's whole turn; `abort_bash` targets the shell
    /// command specifically, which is the only tool pi exposes a separate
    /// abort for.
    pub fn running_bash(&self) -> bool {
        self.running_tool() == Some("bash")
    }

    pub fn queued(&self) -> &[String] {
        &self.queued
    }

    /// Forget the queue, after it has been taken back.
    ///
    /// The texts have been returned to the composer, so leaving them on the
    /// status line would claim they are still pending.
    pub fn clear_queued(&mut self) -> Change {
        self.queued.clear();
        Change::RunState
    }

    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    /// The transcript as messages, for operations that reload it (forking
    /// rewinds the history, so it needs the current one back out).
    ///
    /// Reconstructed from the displayed turns, so it carries what the user can
    /// see rather than everything Pi holds; tool results travel with their
    /// call, as they do in `load`.
    pub fn messages(&self) -> Vec<Message> {
        self.turns
            .iter()
            .filter_map(|turn| match turn.role {
                Role::User => Some(Message::User {
                    content: Content::Text(turn.text()),
                    timestamp: 0,
                }),
                Role::Assistant => Some(Message::Assistant {
                    content: Content::Blocks(
                        turn.blocks
                            .iter()
                            .filter_map(|b| match b {
                                Block::Text(t) => Some(ContentBlock::Text {
                                    text: t.clone(),
                                    text_signature: None,
                                }),
                                Block::ToolCall(tc) => Some(ContentBlock::ToolCall {
                                    id: tc.id.clone(),
                                    name: tc.name.clone(),
                                    arguments: serde_json::from_str(&tc.arguments)
                                        .unwrap_or(serde_json::Value::Null),
                                    thought_signature: None,
                                    namespace: None,
                                }),
                                _ => None,
                            })
                            .collect(),
                    ),
                    api: String::new(),
                    provider: String::new(),
                    model: String::new(),
                    thinking_level: None,
                    usage: turn.usage.clone().unwrap_or_default(),
                    stop_reason: StopReason::Stop,
                    error_message: turn.error.clone(),
                    timestamp: 0,
                }),
                Role::System => None,
            })
            .collect()
    }

    /// Replace the whole transcript, e.g. after `get_entries` on chat switch.
    ///
    /// Tool results are persisted as their own `toolResult` messages rather
    /// than attached to the call, so they are folded back onto the matching
    /// `ToolCall` here. Without this, a reopened chat shows every tool stuck
    /// at `Pending` with no output.
    pub fn load(&mut self, messages: impl IntoIterator<Item = Message>) -> Change {
        let mut turns: Vec<Turn> = Vec::new();

        for message in messages {
            if let Message::ToolResult {
                tool_call_id,
                content,
                is_error,
                ..
            } = &message
            {
                attach_tool_result(&mut turns, tool_call_id, &content.to_text(), *is_error);
                continue;
            }
            if let Some(turn) = turn_from_message(message) {
                turns.push(turn);
            }
        }

        self.turns = turns;
        self.active = None;
        self.pending.clear();
        // Chats in a project share this object, so a stale `running` would
        // mark a freshly opened chat as busy with nothing started in it.
        self.running = false;
        self.awaiting_agent = false;
        Change::Reset
    }

    /// Append a locally submitted user message immediately, so the UI echoes
    /// input without waiting for Pi to round-trip it.
    pub fn push_local_user(&mut self, text: String) -> Change {
        let mut turn = Turn::new(Role::User);
        turn.blocks.push(Block::Text(text));
        self.turns.push(turn);
        // The run starts at submission, not at `agent_start`. Measured
        // against a local qwen: `agent_start` arrives 547ms after the prompt
        // and the first visible output 14s after that. Until then the chat
        // looked idle — no spinner, no Stop button — and leaving it did not
        // detach the child, so switching away killed the run.
        self.running = true;
        self.awaiting_agent = true;
        Change::Appended(self.turns.len() - 1)
    }

    /// Mark the transcript as running again after it was reloaded.
    ///
    /// `load` clears the run state, because chats in a project share this
    /// object and a stale `running` would mark a freshly opened chat as busy.
    /// A chat that was left running in the background is the one case where
    /// the run really does outlive the reload: its child kept working while
    /// the user was elsewhere, so re-opening it has to put the spinner and
    /// the Stop button back rather than show an idle chat that is about to
    /// start producing output on its own.
    ///
    /// Not `awaiting_agent`: the run is past its warm-up by definition.
    pub fn resume_running(&mut self) -> Change {
        self.running = true;
        self.awaiting_agent = false;
        Change::RunState
    }

    /// Report that the run could not start or was cut short.
    ///
    /// A failed prompt otherwise leaves the chat spinning forever: the run
    /// state is only cleared by `agent_settled`, which never arrives when the
    /// command itself failed. The reason is attached to the user's turn, so
    /// it sits where the message that failed is, not only in a toast that is
    /// gone a few seconds later.
    pub fn fail_run(&mut self, reason: &str) -> Change {
        self.running = false;
        self.awaiting_agent = false;

        // The streaming turn if there is one, otherwise the last turn, which
        // is the user message that could not be sent.
        let idx = self
            .active
            .take()
            .or_else(|| self.turns.len().checked_sub(1));
        let Some(idx) = idx else {
            return Change::RunState;
        };
        self.finish_streaming(idx);
        self.turns[idx].error = Some(reason.to_string());
        self.pending.clear();
        Change::Updated(idx)
    }

    /// Whether a prompt has been sent but the agent has not reported yet.
    ///
    /// Distinct from `is_running`: it says *why* nothing is on screen, which
    /// is what the user is asking when a local model takes 14s to warm up.
    pub fn is_awaiting_agent(&self) -> bool {
        self.awaiting_agent
    }

    /// Append the files a run changed, as a system turn.
    pub fn push_file_changes(&mut self, files: Vec<ChangedFile>) -> Change {
        let mut turn = Turn::new(Role::System);
        turn.blocks.push(Block::FileChanges(files));
        self.turns.push(turn);
        Change::Appended(self.turns.len() - 1)
    }

    /// Append the output of a locally invoked slash command.
    ///
    /// A system turn, because the command never reached the model: it is not
    /// part of the conversation, and rendering it as a user or assistant
    /// message would misrepresent the session. Pi's own transcript has no
    /// record of it either, so this is local-only and disappears on reload —
    /// correct, since it reflects a UI action rather than session state.
    pub fn push_command_output(&mut self, command: &str, output: &str) -> Change {
        let mut turn = Turn::new(Role::System);
        turn.blocks
            .push(Block::Text(format!("{command}\n\n{output}")));
        self.turns.push(turn);
        Change::Appended(self.turns.len() - 1)
    }

    /// Fold one session event into the transcript.
    pub fn apply(&mut self, event: &Event) -> Change {
        match event {
            Event::AgentStart => {
                self.running = true;
                Change::RunState
            }

            // `agent_end` is NOT idle: retries, compaction, steering and queued
            // work may still follow. Only `agent_settled` clears the run.
            Event::AgentEnd { .. } => Change::None,
            Event::AgentSettled { aborted } => {
                self.running = false;
                self.awaiting_agent = false;
                if *aborted {
                    if let Some(idx) = self.active.take() {
                        self.finish_streaming(idx);
                        self.turns[idx].error = Some("Aborted".into());
                        self.pending.clear();
                        return Change::Updated(idx);
                    }
                }
                self.active = None;
                self.pending.clear();
                Change::RunState
            }

            Event::MessageStart { message } => {
                // Output has begun: the warm-up notice gives way to the
                // content itself.
                self.awaiting_agent = false;
                self.on_message_start(message)
            }
            Event::MessageUpdate {
                assistant_message_event,
                usage,
            } => self.on_update(assistant_message_event, usage),
            Event::MessageEnd { message } => self.on_message_end(message),

            Event::ToolExecutionStart { tool_call_id, .. } => {
                self.set_tool_status(tool_call_id, ToolStatus::Running, None, None)
            }

            // Partial output of a running tool. Interesting only when it
            // carries download progress: these arrive at about 8 Hz, and
            // every reported change rebuilds the turn's widgets on the UI
            // thread. Anything else is dropped here rather than repainting
            // the row several times a second for no visible difference.
            Event::ToolExecutionUpdate {
                tool_call_id,
                tool_name,
                partial_result,
                ..
            } => {
                let text = tool_result_text(partial_result).unwrap_or_default();
                self.set_tool_progress(tool_call_id, tool_name, &text)
            }

            Event::ToolExecutionEnd {
                tool_call_id,
                result,
                is_error,
                duration_ms,
                ..
            } => {
                let status = if *is_error {
                    ToolStatus::Error
                } else {
                    ToolStatus::Ok
                };
                let output = tool_result_text(result);
                self.set_tool_status(tool_call_id, status, output, *duration_ms)
            }

            Event::QueueUpdate {
                steering,
                follow_up,
            } => {
                self.queued = steering.iter().chain(follow_up).cloned().collect();
                Change::RunState
            }

            _ => Change::None,
        }
    }

    fn on_message_start(&mut self, message: &Message) -> Change {
        match message {
            Message::Assistant { .. } => {
                let mut turn = Turn::new(Role::Assistant);
                turn.streaming = true;
                self.turns.push(turn);
                let idx = self.turns.len() - 1;
                self.active = Some(idx);
                self.pending.clear();
                Change::Appended(idx)
            }
            // A user message echoed by Pi duplicates what `push_local_user`
            // already showed; only append when it is genuinely new.
            Message::User { content, .. } => {
                let text = content.to_text();
                if self
                    .turns
                    .last()
                    .is_some_and(|t| t.role == Role::User && t.text() == text)
                {
                    return Change::None;
                }
                match turn_from_message(message.clone()) {
                    Some(turn) => {
                        self.turns.push(turn);
                        Change::Appended(self.turns.len() - 1)
                    }
                    None => Change::None,
                }
            }
            _ => Change::None,
        }
    }

    fn on_update(&mut self, event: &AssistantMessageEvent, usage: &Usage) -> Change {
        let Some(idx) = self.active else {
            return Change::None;
        };

        match event {
            AssistantMessageEvent::TextStart { content_index } => {
                self.pending
                    .insert(*content_index, PendingBlock::Text(String::new()));
            }
            AssistantMessageEvent::TextDelta {
                content_index,
                delta,
            } => match self.pending.get_mut(content_index) {
                Some(PendingBlock::Text(buf)) => buf.push_str(delta),
                _ => {
                    self.pending
                        .insert(*content_index, PendingBlock::Text(delta.clone()));
                }
            },
            // Authoritative content for this block replaces the accumulation.
            AssistantMessageEvent::TextEnd {
                content_index,
                content,
            } => {
                self.pending
                    .insert(*content_index, PendingBlock::Text(content.clone()));
            }

            AssistantMessageEvent::ThinkingStart { content_index } => {
                self.pending
                    .insert(*content_index, PendingBlock::Thinking(String::new()));
            }
            AssistantMessageEvent::ThinkingDelta {
                content_index,
                delta,
            } => match self.pending.get_mut(content_index) {
                Some(PendingBlock::Thinking(buf)) => buf.push_str(delta),
                _ => {
                    self.pending
                        .insert(*content_index, PendingBlock::Thinking(delta.clone()));
                }
            },
            AssistantMessageEvent::ThinkingEnd {
                content_index,
                content,
            } => {
                self.pending
                    .insert(*content_index, PendingBlock::Thinking(content.clone()));
            }

            AssistantMessageEvent::ToolCallStart {
                content_index,
                id,
                tool_name,
            } => {
                self.pending.insert(
                    *content_index,
                    PendingBlock::ToolCall {
                        id: id.clone(),
                        name: tool_name.clone(),
                        arguments: String::new(),
                    },
                );
            }
            AssistantMessageEvent::ToolCallDelta {
                content_index,
                delta,
            } => {
                if let Some(PendingBlock::ToolCall { arguments, .. }) =
                    self.pending.get_mut(content_index)
                {
                    arguments.push_str(delta);
                }
            }
            AssistantMessageEvent::ToolCallEnd {
                content_index,
                tool_call,
            } => {
                let id = tool_call
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let name = tool_call
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let arguments = tool_call
                    .get("arguments")
                    .map(pretty_json)
                    .unwrap_or_default();
                self.pending.insert(
                    *content_index,
                    PendingBlock::ToolCall {
                        id,
                        name,
                        arguments,
                    },
                );
            }

            AssistantMessageEvent::Error { reason, error } => {
                let detail = error
                    .as_ref()
                    .map(|e| e.to_string())
                    .or_else(|| reason.clone())
                    .unwrap_or_else(|| "stream error".into());
                self.turns[idx].error = Some(detail);
            }

            AssistantMessageEvent::Start
            | AssistantMessageEvent::Done { .. }
            | AssistantMessageEvent::Unknown(_) => {}
        }

        self.turns[idx].usage = Some(usage.clone());
        self.rebuild_active_blocks(idx);
        Change::Updated(idx)
    }

    /// `message_end` is authoritative: replace the whole in-progress message.
    fn on_message_end(&mut self, message: &Message) -> Change {
        match message {
            Message::Assistant {
                content,
                usage,
                error_message,
                stop_reason,
                ..
            } => {
                let Some(idx) = self.active else {
                    // An assistant message we never saw start (e.g. replayed
                    // history) is still worth showing.
                    return match turn_from_message(message.clone()) {
                        Some(turn) => {
                            self.turns.push(turn);
                            Change::Appended(self.turns.len() - 1)
                        }
                        None => Change::None,
                    };
                };

                // Preserve tool results already attached to streamed calls: the
                // authoritative message carries the calls but not their output.
                let results: BTreeMap<String, (ToolStatus, Option<String>, Option<u64>)> = self
                    .turns[idx]
                    .tool_calls()
                    .map(|tc| {
                        (
                            tc.id.clone(),
                            (tc.status, tc.output.clone(), tc.duration_ms),
                        )
                    })
                    .collect();

                let mut blocks = blocks_from_content(content);
                for block in &mut blocks {
                    if let Block::ToolCall(tc) = block {
                        if let Some((status, output, duration)) = results.get(&tc.id) {
                            tc.status = *status;
                            tc.output = output.clone();
                            tc.duration_ms = *duration;
                        }
                    }
                }

                let turn = &mut self.turns[idx];
                turn.blocks = blocks;
                turn.streaming = false;
                turn.usage = Some(usage.clone());
                turn.truncated = matches!(stop_reason, StopReason::Length);
                if let Some(err) = error_message {
                    turn.error = Some(err.clone());
                }

                self.active = None;
                self.pending.clear();
                Change::Updated(idx)
            }
            Message::User { .. } => Change::None,
            other => match turn_from_message(other.clone()) {
                Some(turn) => {
                    self.turns.push(turn);
                    Change::Appended(self.turns.len() - 1)
                }
                None => Change::None,
            },
        }
    }

    /// Project accumulated deltas onto the active turn, preserving any tool
    /// results already received.
    ///
    /// Download progress is carried across too. It lives on the block rather
    /// than in `pending`, which holds only what the model streamed, so
    /// rebuilding from `pending` alone discards it — and the rebuild runs on
    /// every delta. A second tool call declared while the first is still
    /// downloading is enough to clear the first one's bar.
    #[allow(clippy::type_complexity)]
    fn rebuild_active_blocks(&mut self, idx: usize) {
        let results: BTreeMap<
            String,
            (
                ToolStatus,
                Option<String>,
                Option<u64>,
                Option<DownloadProgress>,
            ),
        > = self.turns[idx]
            .tool_calls()
            .map(|tc| {
                (
                    tc.id.clone(),
                    (
                        tc.status,
                        tc.output.clone(),
                        tc.duration_ms,
                        tc.progress.clone(),
                    ),
                )
            })
            .collect();

        let blocks = self
            .pending
            .values()
            .map(|p| match p {
                PendingBlock::Text(t) => Block::Text(t.clone()),
                PendingBlock::Thinking(t) => Block::Thinking(t.clone()),
                PendingBlock::ToolCall {
                    id,
                    name,
                    arguments,
                } => {
                    let (status, output, duration, progress) = results
                        .get(id)
                        .cloned()
                        .unwrap_or((ToolStatus::Pending, None, None, None));
                    Block::ToolCall(ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        arguments: arguments.clone(),
                        status,
                        output,
                        duration_ms: duration,
                        progress,
                    })
                }
            })
            .collect();

        self.turns[idx].blocks = blocks;
    }

    fn finish_streaming(&mut self, idx: usize) {
        if let Some(turn) = self.turns.get_mut(idx) {
            turn.streaming = false;
        }
    }

    /// Update a tool call wherever it lives, searching newest turn first.
    fn set_tool_status(
        &mut self,
        tool_call_id: &str,
        status: ToolStatus,
        output: Option<String>,
        duration_ms: Option<u64>,
    ) -> Change {
        for (idx, turn) in self.turns.iter_mut().enumerate().rev() {
            for block in &mut turn.blocks {
                if let Block::ToolCall(tc) = block {
                    if tc.id == tool_call_id {
                        tc.status = status;
                        if output.is_some() {
                            tc.output = output;
                        }
                        if duration_ms.is_some() {
                            tc.duration_ms = duration_ms;
                        }
                        // A finished call reports a duration. A bar left at
                        // 97% beside it would claim the transfer never
                        // completed, which is the opposite of what happened.
                        if status != ToolStatus::Running {
                            tc.progress = None;
                        }
                        return Change::Updated(idx);
                    }
                }
            }
        }
        Change::None
    }

    /// Fold a running tool's partial output into its download progress.
    ///
    /// Reports `Change::None` unless the row would actually look different,
    /// so a download that streams 346 updates — measured over one 39s
    /// transfer — repaints about once per whole percent instead.
    fn set_tool_progress(&mut self, tool_call_id: &str, tool_name: &str, output: &str) -> Change {
        for (idx, turn) in self.turns.iter_mut().enumerate().rev() {
            for block in &mut turn.blocks {
                if let Block::ToolCall(tc) = block {
                    if tc.id != tool_call_id {
                        continue;
                    }
                    let Some(progress) =
                        crate::download_progress::for_tool_call(tool_name, &tc.arguments, output)
                    else {
                        return Change::None;
                    };
                    if tc
                        .progress
                        .as_ref()
                        .is_some_and(|p| p.looks_same_as(&progress))
                    {
                        return Change::None;
                    }
                    tc.progress = Some(progress);
                    return Change::Updated(idx);
                }
            }
        }
        Change::None
    }
}

/// Convert a persisted/authoritative message into a turn.
///
/// Returns `None` for messages that carry no displayable content (system
/// prompts, usage-only records).
fn turn_from_message(message: Message) -> Option<Turn> {
    match message {
        // The system prompt is Pi's business, not chat content.
        Message::System { .. } => None,

        Message::User { content, .. } => {
            let mut turn = Turn::new(Role::User);
            turn.blocks = blocks_from_content(&content);
            (!turn.blocks.is_empty()).then_some(turn)
        }

        Message::Assistant {
            content,
            usage,
            error_message,
            ..
        } => {
            let mut turn = Turn::new(Role::Assistant);
            turn.blocks = blocks_from_content(&content);
            turn.usage = Some(usage);
            turn.error = error_message;
            (!turn.blocks.is_empty() || turn.error.is_some()).then_some(turn)
        }

        // Tool results are attached to their call by `Conversation::load`, not
        // shown as their own turn.
        Message::ToolResult { .. } => None,

        Message::BashExecution {
            command,
            output,
            exit_code,
            ..
        } => {
            let mut turn = Turn::new(Role::System);
            turn.blocks.push(Block::ToolCall(ToolCall {
                id: String::new(),
                name: "bash".into(),
                arguments: command,
                status: if exit_code.unwrap_or(0) == 0 {
                    ToolStatus::Ok
                } else {
                    ToolStatus::Error
                },
                output: Some(output),
                duration_ms: None,
                progress: None,
            }));
            Some(turn)
        }

        Message::Custom {
            content, display, ..
        } => {
            if !display {
                return None;
            }
            let mut turn = Turn::new(Role::System);
            turn.blocks = blocks_from_content(&content);
            (!turn.blocks.is_empty()).then_some(turn)
        }

        Message::BranchSummary { summary, .. } | Message::CompactionSummary { summary, .. } => {
            let mut turn = Turn::new(Role::System);
            turn.blocks.push(Block::Text(summary));
            Some(turn)
        }
    }
}

/// Fold a persisted tool result onto the call it belongs to, searching the most
/// recent turns first.
fn attach_tool_result(turns: &mut [Turn], tool_call_id: &str, text: &str, is_error: bool) {
    for turn in turns.iter_mut().rev() {
        for block in &mut turn.blocks {
            if let Block::ToolCall(tc) = block {
                if tc.id == tool_call_id {
                    tc.status = if is_error {
                        ToolStatus::Error
                    } else {
                        ToolStatus::Ok
                    };
                    if !text.is_empty() {
                        tc.output = Some(text.to_string());
                    }
                    return;
                }
            }
        }
    }
}

fn blocks_from_content(content: &Content) -> Vec<Block> {
    match content {
        Content::Text(t) => {
            if t.is_empty() {
                Vec::new()
            } else {
                vec![Block::Text(t.clone())]
            }
        }
        Content::Blocks(blocks) => blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text, .. } if !text.is_empty() => {
                    Some(Block::Text(text.clone()))
                }
                ContentBlock::Thinking {
                    thinking, redacted, ..
                } => {
                    if *redacted {
                        Some(Block::Thinking("[redacted]".into()))
                    } else if thinking.is_empty() {
                        None
                    } else {
                        Some(Block::Thinking(thinking.clone()))
                    }
                }
                ContentBlock::ToolCall {
                    id,
                    name,
                    arguments,
                    ..
                } => Some(Block::ToolCall(ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: pretty_json(arguments),
                    status: ToolStatus::Pending,
                    output: None,
                    duration_ms: None,
                    progress: None,
                })),
                ContentBlock::Image { data, mime_type } => Some(Block::Image {
                    mime_type: mime_type.clone(),
                    data: data.clone(),
                }),
                _ => None,
            })
            .collect(),
    }
}

/// Extract displayable text from a tool result payload.
fn tool_result_text(result: &serde_json::Value) -> Option<String> {
    let content = result.get("content")?.as_array()?;
    let text: String = content
        .iter()
        .filter_map(|b| {
            if b.get("type")?.as_str()? == "text" {
                b.get("text")?.as_str().map(str::to_owned)
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then_some(text)
}

fn pretty_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(json: serde_json::Value) -> Event {
        serde_json::from_value(json).expect("valid event")
    }

    fn assistant_start() -> Event {
        ev(json!({"type":"message_start","message":{
            "role":"assistant","content":[],"stopReason":"pending","timestamp":1}}))
    }

    fn delta(index: usize, text: &str) -> Event {
        ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"text_delta","contentIndex":index,"delta":text}}))
    }

    #[test]
    fn accumulates_text_deltas() {
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        c.apply(&delta(0, "Hel"));
        c.apply(&delta(0, "lo"));
        assert_eq!(c.turns()[0].text(), "Hello");
        assert!(c.turns()[0].streaming);
    }

    /// The rule that is easy to get wrong: `message_end` replaces, never appends.
    #[test]
    fn message_end_replaces_accumulated_text() {
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        c.apply(&delta(0, "partial garbled"));
        c.apply(&ev(json!({"type":"message_end","message":{
            "role":"assistant","content":[{"type":"text","text":"Final answer"}],
            "stopReason":"stop","timestamp":2}})));

        assert_eq!(c.turns().len(), 1, "must not append a second turn");
        assert_eq!(c.turns()[0].text(), "Final answer");
        assert!(!c.turns()[0].streaming);
    }

    /// `text_end` is authoritative for its block too.
    #[test]
    fn text_end_replaces_its_block() {
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        c.apply(&delta(0, "gar"));
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"text_end","contentIndex":0,"content":"clean"}})));
        assert_eq!(c.turns()[0].text(), "clean");
    }

    #[test]
    fn blocks_keep_content_index_order() {
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        // Deliver out of order; display order must follow contentIndex.
        c.apply(&delta(1, "second"));
        c.apply(&delta(0, "first"));
        assert_eq!(c.turns()[0].text(), "firstsecond");
    }

    #[test]
    fn thinking_is_a_separate_block_from_text() {
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"thinking_delta","contentIndex":0,"delta":"hmm"}})));
        c.apply(&delta(1, "answer"));

        let blocks = &c.turns()[0].blocks;
        assert_eq!(blocks[0], Block::Thinking("hmm".into()));
        assert_eq!(blocks[1], Block::Text("answer".into()));
        // Thinking must not leak into the visible text.
        assert_eq!(c.turns()[0].text(), "answer");
    }

    #[test]
    fn loading_another_chat_clears_the_run_state() {
        // Chats in a project share one Conversation object, so a load that
        // leaves `running` set marks the newly opened chat as busy when
        // nothing was ever started in it.
        let mut c = Conversation::new();
        c.apply(&Event::AgentStart);
        assert!(c.is_running());

        c.load(Vec::new());
        assert!(!c.is_running(), "a freshly loaded chat is not running");
    }

    #[test]
    fn a_chat_reopened_while_it_still_works_keeps_its_run_state() {
        // Re-opening a chat that was left running reloads it from the file,
        // which clears `running`. Without putting it back the chat shows no
        // spinner and no Stop button while its child is still working, and
        // leaving it again would not detach it.
        let mut c = Conversation::new();
        c.load(Vec::new());
        assert!(!c.is_running());

        assert_eq!(c.resume_running(), Change::RunState);
        assert!(c.is_running());
        // Past the warm-up by definition: output has already been produced.
        assert!(!c.is_awaiting_agent());

        // A settle still ends it, exactly as for a run started here.
        c.apply(&ev(json!({"type":"agent_settled"})));
        assert!(!c.is_running());
    }

    #[test]
    fn a_reply_after_many_turns_is_still_updated() {
        // The reported deepseek case: a finished reply that did not appear
        // until the chat was reopened. `message_end` must report the index of
        // the turn it actually changed, whatever else is in the transcript.
        let mut c = Conversation::new();
        for i in 0..60 {
            c.apply(&assistant_start());
            c.apply(&delta(0, &format!("old {i}")));
            c.apply(&ev(json!({"type":"message_end","message":{
                "role":"assistant","content":[{"type":"text","text":"old"}],
                "stopReason":"stop","timestamp":1}})));
        }
        c.apply(&assistant_start());
        c.apply(&delta(0, "partial"));
        let change = c.apply(&ev(json!({"type":"message_end","message":{
            "role":"assistant","content":[{"type":"text","text":"FINAL ANSWER"}],
            "stopReason":"stop","timestamp":1}})));

        let last = c.turns().len() - 1;
        assert_eq!(change, Change::Updated(last), "wrong row reported");
        assert_eq!(c.turns()[last].text(), "FINAL ANSWER");
    }

    #[test]
    fn a_submitted_prompt_counts_as_running_immediately() {
        // Measured against a local qwen: `agent_start` lands 547ms after the
        // prompt and the first output 14s later. Until the run counts as
        // running there is no spinner, no Stop button, and leaving the chat
        // does not detach its child — so switching away killed the run.
        let mut c = Conversation::new();
        assert!(!c.is_running());
        c.push_local_user("do something slow".into());
        assert!(c.is_running(), "a sent prompt is a running chat");
        assert!(c.is_awaiting_agent(), "nothing has come back yet");
    }

    #[test]
    fn output_ends_the_waiting_state_but_not_the_run() {
        let mut c = Conversation::new();
        c.push_local_user("hi".into());
        c.apply(&assistant_start());
        assert!(!c.is_awaiting_agent(), "output has begun");
        assert!(c.is_running(), "the run is still going");

        c.apply(&ev(json!({"type":"agent_settled","aborted":false})));
        assert!(!c.is_running());
    }

    #[test]
    fn a_failed_send_stops_the_spinner_and_says_why() {
        // `agent_settled` never arrives when the command itself failed, so
        // without this the chat spins forever.
        let mut c = Conversation::new();
        c.push_local_user("hello".into());
        assert!(c.is_running());

        let change = c.fail_run("Could not send: broken pipe");
        assert!(!c.is_running());
        assert!(!c.is_awaiting_agent());
        assert_eq!(change, Change::Updated(0));
        assert_eq!(
            c.turns()[0].error.as_deref(),
            Some("Could not send: broken pipe"),
            "the reason belongs where the message is"
        );
    }

    #[test]
    fn a_failure_mid_stream_lands_on_the_streaming_turn() {
        let mut c = Conversation::new();
        c.push_local_user("hello".into());
        c.apply(&assistant_start());
        c.apply(&delta(0, "partial"));

        c.fail_run("Run stopped: child exited");
        let last = c.turns().len() - 1;
        assert_eq!(
            c.turns()[last].error.as_deref(),
            Some("Run stopped: child exited")
        );
        assert!(!c.turns()[last].streaming, "the turn must stop streaming");
    }

    #[test]
    fn loading_a_chat_clears_the_waiting_state() {
        // Chats share one Conversation; a stale wait would show "Working…"
        // in a chat where nothing was sent.
        let mut c = Conversation::new();
        c.push_local_user("hi".into());
        c.load(Vec::new());
        assert!(!c.is_awaiting_agent());
        assert!(!c.is_running());
    }

    #[test]
    fn only_a_turn_with_an_answer_offers_copy() {
        // Reasoning and tool calls are machinery; offering to copy them
        // invites pasting scaffolding into a document.
        let mut reasoning = Turn::new(Role::Assistant);
        reasoning
            .blocks
            .push(Block::Thinking("weighing it up".into()));
        assert!(!reasoning.has_answer());

        let mut tool = Turn::new(Role::Assistant);
        tool.blocks.push(Block::ToolCall(ToolCall {
            id: "t".into(),
            name: "bash".into(),
            arguments: "ls".into(),
            status: ToolStatus::Ok,
            output: Some("a".into()),
            duration_ms: None,
            progress: None,
        }));
        assert!(!tool.has_answer());

        let mut answer = Turn::new(Role::Assistant);
        answer.blocks.push(Block::Text("the reply".into()));
        assert!(answer.has_answer());

        // Whitespace is not an answer.
        let mut blank = Turn::new(Role::Assistant);
        blank.blocks.push(Block::Text("   ".into()));
        assert!(!blank.has_answer());
    }

    #[test]
    fn copying_takes_the_answer_and_not_the_reasoning() {
        let mut turn = Turn::new(Role::Assistant);
        turn.blocks.push(Block::Thinking("private working".into()));
        turn.blocks.push(Block::Text("the answer".into()));
        turn.blocks.push(Block::ToolCall(ToolCall {
            id: "t".into(),
            name: "bash".into(),
            arguments: "ls -la".into(),
            status: ToolStatus::Ok,
            output: Some("output".into()),
            duration_ms: None,
            progress: None,
        }));

        let copied = turn.text_for_copy();
        assert!(copied.contains("the answer"), "{copied}");
        assert!(!copied.contains("private working"), "{copied}");
        assert!(!copied.contains("ls -la"), "{copied}");
    }

    #[test]
    fn interleaved_blocks_keep_their_order() {
        // Measured from a real deepseek run (openai-completions API): a tool
        // call opens at index 1 while thinking at index 0 is still streaming,
        // and `thinking_end` arrives *after* it. Blocks must come out ordered
        // by index, not by the order their end events landed.
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"thinking_start","contentIndex":0}})));
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"thinking_delta","contentIndex":0,"delta":"weighing"}})));
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"toolcall_start","contentIndex":1,"id":"call-1","toolName":"bash"}})));
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"thinking_end","contentIndex":0,"content":"weighing"}})));

        let kinds: Vec<&str> = c.turns()[0]
            .blocks
            .iter()
            .map(|b| match b {
                Block::Thinking(_) => "thinking",
                Block::ToolCall(_) => "tool",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["thinking", "tool"], "blocks came out reordered");
    }

    #[test]
    fn a_running_bash_is_reported_until_it_ends() {
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"toolcall_start","contentIndex":0,"id":"c1","toolName":"bash"}})));
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"toolcall_end","contentIndex":0,
             "toolCall":{"id":"c1","name":"bash","arguments":{"command":"sleep 30"}}}})));

        // Streaming the call is not running it: nothing to abort yet.
        assert!(!c.running_bash());

        c.apply(&ev(
            json!({"type":"tool_execution_start","toolCallId":"c1","toolName":"bash"}),
        ));
        assert_eq!(c.running_tool(), Some("bash"));
        assert!(c.running_bash());

        c.apply(&ev(
            json!({"type":"tool_execution_end","toolCallId":"c1","toolName":"bash",
            "result":{"content":[{"type":"text","text":"out"}]},"isError":false}),
        ));
        assert!(!c.running_bash(), "a finished command is not abortable");
    }

    #[test]
    fn a_running_non_bash_tool_is_not_bash_abortable() {
        // `abort_bash` targets the shell specifically; other tools have no
        // separate abort, so offering one would promise what pi cannot do.
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"toolcall_start","contentIndex":0,"id":"c1","toolName":"read"}})));
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"toolcall_end","contentIndex":0,
             "toolCall":{"id":"c1","name":"read","arguments":{}}}})));
        c.apply(&ev(
            json!({"type":"tool_execution_start","toolCallId":"c1","toolName":"read"}),
        ));

        assert_eq!(c.running_tool(), Some("read"));
        assert!(!c.running_bash());
    }

    #[test]
    fn tool_call_streams_then_executes() {
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"toolcall_start","contentIndex":0,"id":"c1","toolName":"bash"}})));
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"toolcall_delta","contentIndex":0,"delta":"{\"command\":"}})));

        let tc = c.turns()[0].tool_calls().next().unwrap().clone();
        assert_eq!(tc.name, "bash");
        assert_eq!(tc.status, ToolStatus::Pending);

        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"toolcall_end","contentIndex":0,
             "toolCall":{"id":"c1","name":"bash","arguments":{"command":"ls"}}}})));
        c.apply(&ev(
            json!({"type":"tool_execution_start","toolCallId":"c1","toolName":"bash"}),
        ));
        assert_eq!(
            c.turns()[0].tool_calls().next().unwrap().status,
            ToolStatus::Running
        );

        c.apply(&ev(
            json!({"type":"tool_execution_end","toolCallId":"c1","toolName":"bash",
            "result":{"content":[{"type":"text","text":"out"}]},"isError":false,"durationMs":12}),
        ));

        let tc = c.turns()[0].tool_calls().next().unwrap().clone();
        assert_eq!(tc.status, ToolStatus::Ok);
        assert_eq!(tc.output.as_deref(), Some("out"));
        assert_eq!(tc.duration_ms, Some(12));
        assert!(tc.arguments.contains("ls"));
    }

    /// The authoritative message carries tool calls but not their results, so
    /// the replace must not wipe output already received.
    #[test]
    fn message_end_preserves_tool_results() {
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"toolcall_end","contentIndex":0,
             "toolCall":{"id":"c1","name":"bash","arguments":{"command":"ls"}}}})));
        c.apply(&ev(
            json!({"type":"tool_execution_end","toolCallId":"c1","toolName":"bash",
            "result":{"content":[{"type":"text","text":"out"}]},"isError":false,"durationMs":5}),
        ));

        c.apply(&ev(json!({"type":"message_end","message":{
            "role":"assistant",
            "content":[{"type":"toolCall","id":"c1","name":"bash","arguments":{"command":"ls"}}],
            "stopReason":"toolUse","timestamp":2}})));

        let tc = c.turns()[0].tool_calls().next().unwrap();
        assert_eq!(tc.status, ToolStatus::Ok);
        assert_eq!(tc.output.as_deref(), Some("out"), "result must survive");
    }

    #[test]
    fn failed_tool_is_marked_error() {
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"toolcall_end","contentIndex":0,
             "toolCall":{"id":"c1","name":"read","arguments":{}}}})));
        c.apply(&ev(
            json!({"type":"tool_execution_end","toolCallId":"c1","toolName":"read",
            "result":{"content":[{"type":"text","text":"ENOENT"}]},"isError":true}),
        ));
        let tc = c.turns()[0].tool_calls().next().unwrap();
        assert_eq!(tc.status, ToolStatus::Error);
        assert_eq!(tc.output.as_deref(), Some("ENOENT"));
    }

    /// `agent_end` is not idle; only `agent_settled` is.
    #[test]
    fn only_agent_settled_clears_the_running_flag() {
        let mut c = Conversation::new();
        c.apply(&ev(json!({"type":"agent_start"})));
        assert!(c.is_running());

        c.apply(&ev(
            json!({"type":"agent_end","messages":[],"willRetry":true}),
        ));
        assert!(c.is_running(), "agent_end must not mark the run finished");

        c.apply(&ev(json!({"type":"agent_settled","aborted":false})));
        assert!(!c.is_running());
    }

    #[test]
    fn abort_marks_the_streaming_turn() {
        let mut c = Conversation::new();
        c.apply(&ev(json!({"type":"agent_start"})));
        c.apply(&assistant_start());
        c.apply(&delta(0, "partial"));
        c.apply(&ev(json!({"type":"agent_settled","aborted":true})));

        assert!(!c.is_running());
        assert_eq!(c.turns()[0].error.as_deref(), Some("Aborted"));
        assert!(!c.turns()[0].streaming);
        assert_eq!(c.turns()[0].text(), "partial", "partial output is kept");
    }

    #[test]
    fn locally_echoed_user_message_is_not_duplicated() {
        let mut c = Conversation::new();
        c.push_local_user("hello".into());
        c.apply(&ev(json!({"type":"message_start","message":{
            "role":"user","content":"hello","timestamp":1}})));
        assert_eq!(c.turns().len(), 1, "echo must not duplicate the turn");

        c.apply(&ev(json!({"type":"message_start","message":{
            "role":"user","content":"different","timestamp":2}})));
        assert_eq!(c.turns().len(), 2);
    }

    #[test]
    fn queue_update_is_surfaced() {
        let mut c = Conversation::new();
        c.apply(&ev(
            json!({"type":"queue_update","steering":["a"],"followUp":["b"]}),
        ));
        assert_eq!(c.queued(), ["a", "b"]);
    }

    #[test]
    fn load_drops_system_prompts_and_tool_results() {
        let messages: Vec<Message> = vec![
            serde_json::from_value(json!({"role":"system","content":"prompt","timestamp":1}))
                .unwrap(),
            serde_json::from_value(json!({"role":"user","content":"hi","timestamp":2})).unwrap(),
            serde_json::from_value(json!({"role":"assistant",
                "content":[{"type":"text","text":"hey"}],"stopReason":"stop","timestamp":3}))
            .unwrap(),
            serde_json::from_value(
                json!({"role":"toolResult","toolCallId":"c1","toolName":"bash",
                "content":[{"type":"text","text":"out"}],"isError":false,"timestamp":4}),
            )
            .unwrap(),
        ];
        let mut c = Conversation::new();
        assert_eq!(c.load(messages), Change::Reset);

        let roles: Vec<Role> = c.turns().iter().map(|t| t.role).collect();
        assert_eq!(roles, vec![Role::User, Role::Assistant]);
    }

    /// Regression: a reopened chat must show tool output. Results are persisted
    /// as separate `toolResult` messages, so loading has to reattach them; the
    /// live-event path cannot help here because there are no events on reload.
    #[test]
    fn load_reattaches_persisted_tool_results() {
        let messages: Vec<Message> = vec![
            serde_json::from_value(json!({"role":"user","content":"run it","timestamp":1}))
                .unwrap(),
            serde_json::from_value(json!({"role":"assistant",
                "content":[{"type":"toolCall","id":"c1","name":"bash",
                            "arguments":{"command":"echo hi"}}],
                "stopReason":"toolUse","timestamp":2}))
            .unwrap(),
            serde_json::from_value(json!({"role":"toolResult","toolCallId":"c1",
                "toolName":"bash","content":[{"type":"text","text":"hi\n"}],
                "isError":false,"timestamp":3}))
            .unwrap(),
        ];

        let mut c = Conversation::new();
        c.load(messages);

        let tc = c
            .turns()
            .iter()
            .flat_map(|t| t.tool_calls())
            .next()
            .expect("tool call present");
        assert_eq!(tc.status, ToolStatus::Ok, "must not stay Pending on reload");
        assert_eq!(tc.output.as_deref(), Some("hi\n"));
        // The result must not also appear as a turn of its own.
        assert_eq!(c.turns().len(), 2);
    }

    #[test]
    fn load_marks_failed_tool_results_as_errors() {
        let messages: Vec<Message> = vec![
            serde_json::from_value(json!({"role":"assistant",
                "content":[{"type":"toolCall","id":"c1","name":"read","arguments":{}}],
                "stopReason":"toolUse","timestamp":1}))
            .unwrap(),
            serde_json::from_value(json!({"role":"toolResult","toolCallId":"c1",
                "toolName":"read","content":[{"type":"text","text":"ENOENT"}],
                "isError":true,"timestamp":2}))
            .unwrap(),
        ];
        let mut c = Conversation::new();
        c.load(messages);
        let tc = c.turns()[0].tool_calls().next().unwrap();
        assert_eq!(tc.status, ToolStatus::Error);
        assert_eq!(tc.output.as_deref(), Some("ENOENT"));
    }

    #[test]
    fn orphan_tool_result_on_load_is_dropped_not_rendered() {
        // A result whose call is not in this branch must not create a turn.
        let messages: Vec<Message> = vec![serde_json::from_value(json!({"role":"toolResult",
            "toolCallId":"missing","toolName":"bash",
            "content":[{"type":"text","text":"x"}],"isError":false,"timestamp":1}))
        .unwrap()];
        let mut c = Conversation::new();
        c.load(messages);
        assert!(c.is_empty());
    }

    #[test]
    fn bash_execution_renders_as_a_system_tool_block() {
        let msg: Message = serde_json::from_value(json!({"role":"bashExecution",
            "command":"ls","output":"a\nb","exitCode":0,"cancelled":false,
            "truncated":false,"timestamp":1}))
        .unwrap();
        let turn = turn_from_message(msg).unwrap();
        assert_eq!(turn.role, Role::System);
        let tc = turn.tool_calls().next().unwrap();
        assert_eq!(tc.arguments, "ls");
        assert_eq!(tc.status, ToolStatus::Ok);
    }

    #[test]
    fn hidden_custom_messages_are_not_shown() {
        let hidden: Message = serde_json::from_value(json!({"role":"custom",
            "customType":"x","content":"secret","display":false,"timestamp":1}))
        .unwrap();
        assert!(turn_from_message(hidden).is_none());

        let shown: Message = serde_json::from_value(json!({"role":"custom",
            "customType":"x","content":"visible","display":true,"timestamp":1}))
        .unwrap();
        assert_eq!(turn_from_message(shown).unwrap().text(), "visible");
    }

    #[test]
    fn images_become_image_blocks() {
        let msg: Message = serde_json::from_value(json!({"role":"user",
            "content":[{"type":"image","data":"iVBOR","mimeType":"image/png"}],
            "timestamp":1}))
        .unwrap();
        let turn = turn_from_message(msg).unwrap();
        assert_eq!(
            turn.blocks[0],
            Block::Image {
                mime_type: "image/png".into(),
                data: "iVBOR".into()
            }
        );
    }

    #[test]
    fn stream_error_is_recorded_on_the_turn() {
        let mut c = Conversation::new();
        c.apply(&assistant_start());
        c.apply(&ev(json!({"type":"message_update","assistantMessageEvent":
            {"type":"error","reason":"overloaded"}})));
        assert_eq!(c.turns()[0].error.as_deref(), Some("overloaded"));
    }

    #[test]
    fn events_without_an_active_message_are_ignored_safely() {
        let mut c = Conversation::new();
        // Deltas with no message_start must not panic or invent a turn.
        assert_eq!(c.apply(&delta(0, "orphan")), Change::None);
        assert!(c.is_empty());
    }

    #[test]
    fn messages_round_trip_back_through_load() {
        let mut c = Conversation::new();
        c.push_local_user("hello".into());
        c.apply(&assistant_start());
        c.apply(&delta(0, "hi there"));
        c.apply(&ev(json!({"type":"message_end","message":{
            "role":"assistant","content":[{"type":"text","text":"hi there"}],
            "stopReason":"stop","timestamp":2}})));

        let messages = c.messages();
        assert_eq!(messages.len(), 2);

        let mut reloaded = Conversation::new();
        reloaded.load(messages);
        assert_eq!(reloaded.turns().len(), 2);
        assert_eq!(reloaded.turns()[0].text(), "hello");
        assert_eq!(reloaded.turns()[1].text(), "hi there");
    }

    #[test]
    fn messages_omit_system_turns() {
        let mut c = Conversation::new();
        c.load(vec![serde_json::from_value(json!({"role":"branchSummary",
            "summary":"earlier work","fromId":null,"timestamp":1}))
        .unwrap()]);
        assert_eq!(c.turns().len(), 1);
        assert_eq!(c.turns()[0].role, Role::System);
        // System turns are presentation, not conversation.
        assert!(c.messages().is_empty());
    }

    #[test]
    fn change_reports_the_affected_turn() {
        let mut c = Conversation::new();
        assert_eq!(c.apply(&assistant_start()), Change::Appended(0));
        assert_eq!(c.apply(&delta(0, "x")), Change::Updated(0));
    }

    // ---- replay of recorded real `pi` output ----
    //
    // Synthetic events only prove the model handles what I imagined. These
    // replay the transcripts captured from an actual `pi --mode rpc` run that
    // `pi-client`'s fixtures already cover, so the view model is validated
    // against the same ground truth as the protocol layer.

    fn replay_fixture(name: &str) -> Conversation {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../pi-client/tests/fixtures/transcripts")
            .join(name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("missing fixture {}: {e}", path.display()));

        let mut c = Conversation::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            if let Ok(pi_client::rpc::Inbound::Event(event)) = pi_client::rpc::decode_inbound(line)
            {
                c.apply(&event);
            }
        }
        c
    }

    #[test]
    fn replays_a_real_streaming_tool_run() {
        let c = replay_fixture("stream-tool-run.jsonl");

        assert!(!c.is_running(), "run ended at agent_settled");
        assert!(!c.is_empty(), "transcript must not be empty");
        assert!(
            c.turns().iter().all(|t| !t.streaming),
            "no turn may still be marked streaming after the run settled"
        );

        // The run executed one bash tool call, which must be attached to a turn
        // with its result, not left pending.
        let tools: Vec<&ToolCall> = c.turns().iter().flat_map(|t| t.tool_calls()).collect();
        assert_eq!(tools.len(), 1, "fixture runs exactly one tool");
        assert_eq!(tools[0].name, "bash");
        assert_eq!(tools[0].status, ToolStatus::Ok);
        assert!(
            tools[0].output.is_some(),
            "tool result must survive the authoritative message_end"
        );
        assert!(
            !tools[0].arguments.is_empty(),
            "tool arguments must be reconstructed from deltas"
        );

        // Assistant text arrived as deltas and must be present.
        let text: String = c
            .turns()
            .iter()
            .filter(|t| t.role == Role::Assistant)
            .map(|t| t.text())
            .collect();
        assert!(!text.trim().is_empty(), "assistant text was lost");
    }

    #[test]
    fn replays_a_real_retry_run_without_ending_early() {
        // This transcript has several `agent_end`s before one `agent_settled`.
        let c = replay_fixture("retry-run.jsonl");
        assert!(!c.is_running(), "only agent_settled may clear the run flag");
        assert!(!c.is_empty());
        assert!(c.turns().iter().all(|t| !t.streaming));
    }

    /// A conversation holding one running `bash` call, ready for updates.
    fn with_running_bash(command: &str) -> Conversation {
        let mut c = Conversation::new();
        let mut turn = Turn::new(Role::Assistant);
        turn.blocks.push(Block::ToolCall(ToolCall {
            id: "call-1".into(),
            name: "bash".into(),
            arguments: json!({ "command": command }).to_string(),
            status: ToolStatus::Running,
            output: None,
            duration_ms: None,
            progress: None,
        }));
        c.turns.push(turn);
        c
    }

    fn tool_update(text: &str) -> Event {
        ev(json!({"type":"tool_execution_update","toolCallId":"call-1",
            "toolName":"bash","args":{},
            "partialResult":{"content":[{"type":"text","text":text}]}}))
    }

    fn progress_of(c: &Conversation) -> Option<f64> {
        c.turns()[0]
            .tool_calls()
            .next()?
            .progress
            .as_ref()
            .map(|p| p.percent)
    }

    #[test]
    fn a_downloads_partial_output_becomes_progress() {
        let mut c = with_running_bash("wget -O out https://example.com/big.bin");
        let change = c.apply(&tool_update("   50K ....... 12%  139K 36s"));
        assert_eq!(change, Change::Updated(0));
        assert_eq!(progress_of(&c), Some(12.0));
    }

    /// The repaint guard. Updates arrive at about 8 Hz and each reported
    /// change rebuilds the turn's widgets, so a reading that rounds to the
    /// percent already shown must report nothing.
    #[test]
    fn an_unchanged_reading_reports_no_change() {
        let mut c = with_running_bash("wget -O out https://example.com/big.bin");
        c.apply(&tool_update("12%  139K 36s"));
        let change = c.apply(&tool_update("12%  139K 36s"));
        assert_eq!(change, Change::None);

        let change = c.apply(&tool_update("13%  139K 35s"));
        assert_eq!(change, Change::Updated(0));
    }

    /// Most tools stream output that is not progress. Repainting for those
    /// would cost a widget rebuild several times a second for nothing.
    #[test]
    fn a_non_download_update_reports_no_change() {
        let mut c = with_running_bash("cargo build --release");
        assert_eq!(c.apply(&tool_update("Compiling pig v1.0.0")), Change::None);
        assert_eq!(progress_of(&c), None);
    }

    /// A bar frozen at 97% beside a reported duration would claim the
    /// transfer never finished.
    #[test]
    fn finishing_the_call_clears_the_bar() {
        let mut c = with_running_bash("wget -O out https://example.com/big.bin");
        c.apply(&tool_update("97%  139K 1s"));
        assert_eq!(progress_of(&c), Some(97.0));

        c.apply(&ev(
            json!({"type":"tool_execution_end","toolCallId":"call-1",
            "toolName":"bash","result":{"content":[{"type":"text","text":"done"}]},
            "isError":false,"durationMs":39000}),
        ));
        assert_eq!(progress_of(&c), None);
    }

    /// The whole path against a real recording: a model asked to `wget` a
    /// file, captured from pi 1.9.1 over a throttled server.
    ///
    /// What fixture replay proves and the unit tests cannot: that the real
    /// `partialResult` shape decodes, that the output really is cumulative,
    /// and that the readings climb rather than jumping about.
    #[test]
    fn replays_a_real_download() {
        let mut c = Conversation::new();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../pi-client/tests/fixtures/transcripts/download-progress.jsonl");
        let text = std::fs::read_to_string(&path).expect("fixture is readable");

        let mut readings = Vec::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let Ok(pi_client::rpc::Inbound::Event(event)) = pi_client::rpc::decode_inbound(line)
            else {
                continue;
            };
            let change = c.apply(&event);
            if matches!(change, Change::Updated(_)) {
                if let Some(p) = c
                    .turns()
                    .iter()
                    .flat_map(|t| t.tool_calls())
                    .find_map(|tc| tc.progress.as_ref())
                {
                    readings.push(p.percent);
                }
            }
        }

        assert!(
            readings.len() >= 4,
            "a real download must report progress more than once, got {readings:?}"
        );
        assert!(
            readings.windows(2).all(|w| w[1] > w[0]),
            "readings must climb, got {readings:?}"
        );
        assert!(
            readings.iter().all(|p| (0.0..=100.0).contains(p)),
            "every reading must be a percentage, got {readings:?}"
        );
        assert!(
            readings.last().is_some_and(|p| *p >= 80.0),
            "a completed download must get near the end, got {readings:?}"
        );

        // The run finished, so nothing may still claim to be downloading.
        assert!(
            c.turns()
                .iter()
                .flat_map(|t| t.tool_calls())
                .all(|tc| tc.progress.is_none()),
            "a finished call must leave no bar behind"
        );
    }

    /// The capture ran under a Czech locale, so wget reported its rate as
    /// `18,9K` — a comma decimal. Nothing may depend on an English locale.
    #[test]
    fn the_real_download_was_recorded_in_a_localized_shell() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../pi-client/tests/fixtures/transcripts/download-progress.jsonl");
        let text = std::fs::read_to_string(&path).expect("fixture is readable");
        assert!(
            text.contains("ulo\u{17e}eno"),
            "the fixture should keep its localized wget output"
        );
    }

    /// A delta arriving while a download runs must not clear its bar.
    ///
    /// The active turn's blocks are rebuilt from `pending` on every delta,
    /// and `pending` holds only what the model streamed — so progress, which
    /// comes from the tool rather than the model, was dropped by the next
    /// delta. Found by rendering two downloads at once: the first lost its
    /// bar the moment the second was declared.
    #[test]
    fn a_later_delta_does_not_clear_the_bar() {
        let mut c = Conversation::new();
        c.apply(&assistant_start());

        let declare = |index: usize, id: &str, command: &str| {
            ev(json!({"type":"message_update","assistantMessageEvent":{
                "type":"toolcall_end","contentIndex":index,
                "toolCall":{"id":id,"name":"bash",
                    "arguments":{"command":command}}}}))
        };

        c.apply(&declare(0, "a", "wget -O out https://example.com/big.bin"));
        c.apply(&ev(json!({"type":"tool_execution_update","toolCallId":"a",
            "toolName":"bash","args":{},
            "partialResult":{"content":[{"type":"text","text":"33% 139K 20s"}]}})));

        let progress_of = |c: &Conversation, id: &str| {
            c.turns()
                .iter()
                .flat_map(|t| t.tool_calls())
                .find(|tc| tc.id == id)
                .and_then(|tc| tc.progress.as_ref().map(|p| p.percent))
        };
        assert_eq!(progress_of(&c, "a"), Some(33.0));

        // A second call declared in the same turn rebuilds its blocks.
        c.apply(&declare(1, "b", "curl -o x https://example.com/y"));
        assert_eq!(
            progress_of(&c, "a"),
            Some(33.0),
            "the first download's bar must survive the rebuild"
        );

        // Plain text deltas rebuild the turn too.
        c.apply(&delta(2, "downloading"));
        assert_eq!(progress_of(&c, "a"), Some(33.0));
    }

    /// An update for a call that is not in the transcript must not panic or
    /// attach progress to some other tool.
    #[test]
    fn an_unknown_call_id_is_ignored() {
        let mut c = with_running_bash("wget -O out https://example.com/big.bin");
        let stray = ev(json!({"type":"tool_execution_update","toolCallId":"other",
            "toolName":"bash","args":{},
            "partialResult":{"content":[{"type":"text","text":"50%"}]}}));
        assert_eq!(c.apply(&stray), Change::None);
        assert_eq!(progress_of(&c), None);
    }
}
