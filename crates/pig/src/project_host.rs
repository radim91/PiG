//! Per-project child supervision, bridged to the UI thread.
//!
//! Owns the tokio side of one `pi --mode rpc` child per project and forwards
//! decoded events to the GLib main context. Lifecycle policy lives in
//! AGENTS.md § Pi integration:
//!
//! - lazy spawn on first access,
//! - keep alive regardless of focus, kill only on quit,
//! - no auto-restart on unexpected exit.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pi_client::project::{ConnectionState, DeadReason};
use pi_client::rpc::transport::{SpawnConfig, Transport, TransportEvent};
use pi_client::rpc::{
    Command, Event, ExtensionUiResponse, ImageAttachment, StreamingBehavior, Submission,
};
use tracing::Instrument;

use crate::runtime::{ui_channel, RuntimeHandle, UiReceiver, UiSender};

/// A message crossing from a tokio task to the UI thread.
///
/// Carries only owned values and the child handle itself — never raw bytes,
/// sockets, or borrowed state.
pub enum UiMessage {
    /// A project's connection state changed.
    Connection {
        project_id: String,
        state: ConnectionState,
    },
    /// A child finished spawning; the UI thread takes ownership of its handle
    /// so it can send commands. Always followed by `Connection { Ready }`.
    Connected {
        project_id: String,
        child: ChildHandle,
    },
    /// A session event for a project.
    Event {
        project_id: String,
        event: Box<Event>,
    },
    /// A diagnostics line from the child's stderr.
    Stderr { project_id: String, line: String },
    /// A record PiG could not decode. Surfaced, never silently dropped.
    Malformed { project_id: String, detail: String },
    /// A command sent from the UI failed on the wire.
    CommandFailed {
        project_id: String,
        command: &'static str,
        error: String,
    },
    /// An extension asked for user interaction. A dialog method blocks the
    /// agent until answered, so the UI must always reply.
    ExtensionUi {
        project_id: String,
        request: Box<pi_client::rpc::ExtensionUiRequest>,
    },
    /// A command the UI asked to be notified about succeeded.
    ///
    /// Only sent for commands submitted via [`ProjectHost::send_tracked`];
    /// fire-and-forget sends stay silent to keep the channel quiet.
    CommandDone {
        project_id: String,
        command: &'static str,
        data: serde_json::Value,
    },
}

/// A live child, shared between the UI thread (which sends commands) and the
/// tokio task that owns its event pump.
///
/// The mutex serializes command writes to one stdin. It is held only for the
/// duration of a single `request`, which resolves as soon as Pi answers that
/// command — for `prompt` that means *accepted*, not finished, so a long run
/// never blocks other commands.
/// A live child, shared by every task that talks to it.
///
/// Deliberately **not** `Arc<Mutex<Transport>>`. An outer mutex made every
/// command wait for the slowest one in flight, which left `abort_bash`
/// unreachable: the lock holder was the long-running `bash` it exists to
/// interrupt (measured — the abort blocked for the command's full 20s). The
/// transport serializes only its own stdin write and correlates responses by
/// id, so concurrent callers are safe without one.
pub type ChildHandle = Arc<Transport>;

impl std::fmt::Debug for UiMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UiMessage::Connection { project_id, state } => f
                .debug_struct("Connection")
                .field("project_id", project_id)
                .field("state", state)
                .finish(),
            UiMessage::Connected { project_id, .. } => f
                .debug_struct("Connected")
                .field("project_id", project_id)
                .finish_non_exhaustive(),
            UiMessage::Event { project_id, event } => f
                .debug_struct("Event")
                .field("project_id", project_id)
                .field("event", &event.type_name())
                .finish(),
            UiMessage::Stderr { project_id, line } => f
                .debug_struct("Stderr")
                .field("project_id", project_id)
                .field("line", line)
                .finish(),
            UiMessage::Malformed { project_id, detail } => f
                .debug_struct("Malformed")
                .field("project_id", project_id)
                .field("detail", detail)
                .finish(),
            UiMessage::CommandFailed {
                project_id,
                command,
                error,
            } => f
                .debug_struct("CommandFailed")
                .field("project_id", project_id)
                .field("command", command)
                .field("error", error)
                .finish(),
            UiMessage::ExtensionUi {
                project_id,
                request,
            } => f
                .debug_struct("ExtensionUi")
                .field("project_id", project_id)
                .field("method", &request.method_name())
                .finish(),
            UiMessage::CommandDone {
                project_id,
                command,
                ..
            } => f
                .debug_struct("CommandDone")
                .field("project_id", project_id)
                .field("command", command)
                .finish_non_exhaustive(),
        }
    }
}

/// Supervises every project's child process.
pub struct ProjectHost {
    runtime: RuntimeHandle,
    tx: UiSender<UiMessage>,
    /// Spawn settings shared by every project; cwd is overridden per project.
    template: SpawnConfig,
    children: HashMap<String, ChildHandle>,
    states: HashMap<String, ConnectionState>,
    /// How many times each project has been spawned.
    ///
    /// A child's event pump carries the generation it was started with, so a
    /// late message from a replaced child can be dropped instead of applied to
    /// its successor. Without this, restarting a project races: the old
    /// child's orderly `Exited` arrives *after* the new one is up and marks
    /// the live project dead (measured while adding the MCP toggle).
    generations: HashMap<String, Arc<AtomicU64>>,
    /// The id each child's event pump currently reports under.
    ///
    /// Shared with the pump so detaching a child re-routes its events in
    /// place: the pump captured an id at spawn time, and without this a
    /// backgrounded run's events would be applied to whatever chat the user
    /// opened next.
    routes: HashMap<String, Arc<Mutex<String>>>,
    /// Commands sent while a project had no child, held until one registers.
    ///
    /// Spawning is asynchronous — trust is resolved through a callback before
    /// the process starts — so a command issued in the same turn as the spawn
    /// arrives before the child does. Measured: leaving a busy chat detaches
    /// its child and starts a replacement, and the `switch_session` that
    /// follows was dropped 0.3ms before the new child registered (33 times in
    /// one session's log), so the chat silently stayed on the old one.
    queued: HashMap<String, Vec<Vec<ProjectCommand>>>,
}

impl ProjectHost {
    /// Update the spawn template (e.g. after settings change).
    ///
    /// Takes effect on the next spawn; existing children are not affected.
    pub fn update_template(&mut self, template: SpawnConfig) {
        self.template = template;
    }

    pub fn new(runtime: RuntimeHandle, template: SpawnConfig) -> (Self, UiReceiver<UiMessage>) {
        let (tx, rx) = ui_channel();
        (
            Self {
                runtime,
                tx,
                template,
                generations: HashMap::new(),
                routes: HashMap::new(),
                queued: HashMap::new(),
                children: HashMap::new(),
                states: HashMap::new(),
            },
            rx,
        )
    }

    /// The tokio runtime, for work that is neither a command nor a child.
    ///
    /// Testing a provider endpoint is network I/O with no child involved, and
    /// it still must not run on the UI thread.
    pub fn runtime(&self) -> &RuntimeHandle {
        &self.runtime
    }

    pub fn state(&self, project_id: &str) -> ConnectionState {
        self.states
            .get(project_id)
            .cloned()
            .unwrap_or(ConnectionState::Idle)
    }

    /// Whether this project already has a live child.
    pub fn is_connected(&self, project_id: &str) -> bool {
        self.children.contains_key(project_id)
    }

    /// Start a project's child if it is not already starting or up.
    ///
    /// Returns immediately; the UI learns the outcome through [`UiMessage`].
    /// Called on first access (lazy spawn) and on an explicit reconnect.
    pub fn ensure_started(&mut self, project_id: &str, cwd: PathBuf) {
        self.ensure_started_with(project_id, cwd, &[], &[]);
    }

    /// Like [`Self::ensure_started`], with per-project arguments appended after
    /// the shared template's (so a project override wins over the global
    /// default, which `pi` resolves last-one-wins) and per-project environment.
    pub fn ensure_started_with(
        &mut self,
        project_id: &str,
        cwd: PathBuf,
        extra_args: &[String],
        env: &[(String, String)],
    ) {
        if matches!(
            self.states.get(project_id),
            Some(ConnectionState::Connecting) | Some(ConnectionState::Ready)
        ) {
            return;
        }

        self.set_state(project_id, ConnectionState::Connecting);

        // A new generation: anything still in flight from a previous child of
        // this project is now stale.
        let generation = self
            .generations
            .entry(project_id.to_string())
            .or_insert_with(|| Arc::new(AtomicU64::new(0)))
            .clone();
        let spawned_as = generation.fetch_add(1, Ordering::SeqCst) + 1;

        let mut config = self.template.clone();
        config.cwd = cwd;
        config.extra_args.extend_from_slice(extra_args);
        config.env.extend_from_slice(env);

        let id = project_id.to_string();
        let route = Arc::new(Mutex::new(id.clone()));
        self.routes.insert(id.clone(), route.clone());
        let tx = self.tx.clone();
        let span = tracing::info_span!("project", project_id = %id);

        self.runtime.spawn(
            async move {
                match Transport::spawn(&config).await {
                    Ok((transport, events)) => {
                        tracing::info!(command = %config.display_command(), "pi started");
                        // Hand the child over *before* announcing Ready, so no
                        // command can be issued against a project whose handle
                        // has not been registered yet.
                        let child: ChildHandle = Arc::new(transport);
                        let _ = tx
                            .send(UiMessage::Connected {
                                project_id: id.clone(),
                                child,
                            })
                            .await;
                        let _ = tx
                            .send(UiMessage::Connection {
                                project_id: id.clone(),
                                state: ConnectionState::Ready,
                            })
                            .await;
                        pump_events(route, events, tx, generation, spawned_as).await;
                    }
                    Err(err) => {
                        tracing::error!(error = %err, "failed to start pi");
                        let _ = tx
                            .send(UiMessage::Connection {
                                project_id: id,
                                state: ConnectionState::Dead(DeadReason::SpawnFailed {
                                    command: config.display_command(),
                                    error: err.to_string(),
                                }),
                            })
                            .await;
                    }
                }
            }
            .instrument(span),
        );
    }

    /// Record a connection-state change observed on the UI thread.
    pub fn set_state(&mut self, project_id: &str, state: ConnectionState) {
        if state.is_dead() {
            self.children.remove(project_id);
        }
        self.states.insert(project_id.to_string(), state);
    }

    /// Clear a dead project's state so it can be spawned again.
    ///
    /// A dead project is otherwise refused by `ensure_started`, which is what
    /// keeps "no auto-restart on crash" true. Reconnecting is the explicit
    /// user action that opts back in.
    pub fn reset_for_reconnect(&mut self, project_id: &str) {
        if let Some(generation) = self.generations.get(project_id) {
            generation.fetch_add(1, Ordering::SeqCst);
        }
        self.children.remove(project_id);
        self.states
            .insert(project_id.to_string(), ConnectionState::Idle);
    }

    /// This project's spawn-generation counter, for tests that need to drive
    /// a child's event pump directly.
    #[cfg(test)]
    pub fn generation_for_test(&mut self, project_id: &str) -> Arc<AtomicU64> {
        self.generations
            .entry(project_id.to_string())
            .or_insert_with(|| Arc::new(AtomicU64::new(0)))
            .clone()
    }

    /// Move a project's child to another host key, leaving the project with
    /// none.
    ///
    /// Used to park a chat that is still working: the child carrying the run
    /// keeps running under its own key, and the project is free to start a
    /// replacement. Nothing is sent to the child, so the run is not disturbed.
    ///
    /// The generation counter moves with it, or the old child's eventual exit
    /// would be reported against the project's replacement.
    ///
    /// Returns `false` when the project has no child to move.
    pub fn detach(&mut self, project_id: &str, new_key: &str) -> bool {
        let Some(child) = self.children.remove(project_id) else {
            return false;
        };
        self.children.insert(new_key.to_string(), child);
        if let Some(state) = self.states.remove(project_id) {
            self.states.insert(new_key.to_string(), state);
        }
        if let Some(generation) = self.generations.remove(project_id) {
            self.generations.insert(new_key.to_string(), generation);
        }
        if let Some(route) = self.routes.remove(project_id) {
            *route.lock().expect("route poisoned") = new_key.to_string();
            self.routes.insert(new_key.to_string(), route);
        }
        true
    }

    /// Move a detached child back onto its project's key.
    ///
    /// The reverse of [`Self::detach`], used when the user returns to a chat
    /// that was left running: the child carrying the run becomes the
    /// project's child again, so its events arrive under the project id and
    /// are rendered by the ordinary path. The caller must stop whatever child
    /// the project is holding first, or it would be dropped from the map
    /// without being killed.
    ///
    /// Returns `false` when there is no child under `from_key`.
    pub fn reattach(&mut self, from_key: &str, project_id: &str) -> bool {
        debug_assert!(
            !self.children.contains_key(project_id),
            "reattach would orphan the project's current child"
        );
        self.detach(from_key, project_id)
    }

    /// Register a freshly spawned child so commands can reach it.
    pub fn register_child(&mut self, project_id: &str, child: ChildHandle) {
        self.children.insert(project_id.to_string(), child.clone());

        // Anything issued while this project was childless now has somewhere
        // to go. Drained in order: the sequences were ordered deliberately.
        if let Some(pending) = self.queued.remove(project_id) {
            tracing::info!(
                project_id,
                sequences = pending.len(),
                "flushing commands queued before the child was up"
            );
            for commands in pending {
                self.dispatch_sequence(project_id, commands, child.clone());
            }
        }
    }

    /// Send a command to a project's child, off the UI thread.
    ///
    /// Returns `false` when the project has no live child. Wire failures arrive
    /// asynchronously as [`UiMessage::CommandFailed`] rather than being
    /// swallowed.
    pub fn send(&self, project_id: &str, command: ProjectCommand) -> bool {
        self.dispatch(project_id, command, false)
    }

    /// Like [`Self::send`], but also reports success as
    /// [`UiMessage::CommandDone`].
    ///
    /// Use this when the UI must react to the *outcome* — e.g. `switch_session`
    /// can be vetoed by an extension (`data.cancelled`), and `new_session`
    /// creates a file the chat list has to pick up.
    pub fn send_tracked(&self, project_id: &str, command: ProjectCommand) -> bool {
        self.dispatch(project_id, command, true)
    }

    /// Answer a blocking extension dialog.
    ///
    /// Must be called for every dialog request: the extension is awaiting this
    /// reply, and never sending one hangs the agent's tool call forever.
    pub fn answer_extension_ui(&self, project_id: &str, response: ExtensionUiResponse) -> bool {
        let Some(child) = self.children.get(project_id).cloned() else {
            tracing::warn!(project_id, "no live child to answer an extension dialog");
            return false;
        };

        let id = project_id.to_string();
        let span = tracing::info_span!("extension_ui_response", project_id = %id);
        self.runtime.spawn(
            async move {
                if let Err(err) = child.send_extension_ui_response(&response).await {
                    tracing::error!(error = %err, "failed to answer extension dialog");
                }
            }
            .instrument(span),
        );
        true
    }

    /// Run commands in order, reporting each result as it lands.
    ///
    /// Needed because some commands only make sense after an earlier one has
    /// been *handled*, not merely sent: `get_available_thinking_levels` answers
    /// for whatever model is current when Pi processes it, so sending it
    /// alongside `set_model` returns the previous model's levels. Responses are
    /// correlated by id and are not ordered, so the sequencing has to be here.
    pub fn send_sequence(&self, project_id: &str, commands: Vec<ProjectCommand>) -> bool {
        let Some(child) = self.children.get(project_id).cloned() else {
            tracing::warn!(project_id, "no live child for command sequence");
            return false;
        };
        self.dispatch_sequence(project_id, commands, child);
        true
    }

    /// Send a sequence, holding it if the project's child is not up yet.
    ///
    /// Queuing rather than dropping: the caller issued the command because
    /// the user asked for it, and a spawn that is milliseconds away is not a
    /// reason to discard it.
    pub fn send_sequence_queued(&mut self, project_id: &str, commands: Vec<ProjectCommand>) {
        if let Some(child) = self.children.get(project_id).cloned() {
            self.dispatch_sequence(project_id, commands, child);
            return;
        }
        tracing::info!(
            project_id,
            count = commands.len(),
            "child not up yet; queueing commands until it registers"
        );
        self.queued
            .entry(project_id.to_string())
            .or_default()
            .push(commands);
    }

    fn dispatch_sequence(
        &self,
        project_id: &str,
        commands: Vec<ProjectCommand>,
        child: ChildHandle,
    ) {
        let id = project_id.to_string();
        let tx = self.tx.clone();
        let span = tracing::info_span!("command_sequence", project_id = %id);

        self.runtime.spawn(
            async move {
                for command in commands {
                    let wire = command.into_command();
                    let name = wire.type_name();
                    // Shared borrow: the transport serializes only the stdin
                    // write internally, so holding it across the await no
                    // longer blocks other commands (see `Transport::stdin`).
                    // This sequence is ordered deliberately, one at a time.
                    let result = child.call(&wire).await;
                    match result {
                        Ok(data) => {
                            let _ = tx
                                .send(UiMessage::CommandDone {
                                    project_id: id.clone(),
                                    command: name,
                                    data,
                                })
                                .await;
                        }
                        Err(err) => {
                            tracing::error!(command = name, error = %err, "command failed");
                            let _ = tx
                                .send(UiMessage::CommandFailed {
                                    project_id: id.clone(),
                                    command: name,
                                    error: err.to_string(),
                                })
                                .await;
                            // Later commands in the sequence depend on this
                            // one, so stop rather than act on stale state.
                            break;
                        }
                    }
                }
            }
            .instrument(span),
        );
    }

    fn dispatch(&self, project_id: &str, command: ProjectCommand, track: bool) -> bool {
        let Some(child) = self.children.get(project_id).cloned() else {
            tracing::warn!(project_id, ?command, "no live child for command");
            return false;
        };

        let id = project_id.to_string();
        let tx = self.tx.clone();
        let wire = command.into_command();
        let name = wire.type_name();
        let span = tracing::info_span!("command", project_id = %id, command = name);

        self.runtime.spawn(
            async move {
                // Only the write is exclusive. Awaiting the response while
                // holding the child's lock would serialize every command
                // against the slowest one in flight — which made `abort_bash`
                // unreachable, since the command holding the lock was the
                // long-running `bash` it exists to interrupt.
                let result = child.call(&wire).await;
                match result {
                    Ok(data) => {
                        tracing::debug!(?data, "command succeeded");
                        if track {
                            let _ = tx
                                .send(UiMessage::CommandDone {
                                    project_id: id,
                                    command: name,
                                    data,
                                })
                                .await;
                        }
                    }
                    Err(err) => {
                        tracing::error!(error = %err, "command failed");
                        let _ = tx
                            .send(UiMessage::CommandFailed {
                                project_id: id,
                                command: name,
                                error: err.to_string(),
                            })
                            .await;
                    }
                }
            }
            .instrument(span),
        );
        true
    }

    /// Kill a project's child abruptly, leaving its state untouched.
    ///
    /// Used by the self-test to simulate a crash: the event pump sees the exit
    /// and reports it as a dead connection, exactly as a real crash would.
    pub fn kill_for_test(&self, project_id: &str) -> bool {
        let Some(child) = self.children.get(project_id).cloned() else {
            return false;
        };
        self.runtime.spawn(async move {
            let _ = child.kill().await;
        });
        true
    }

    /// Stop one project's child, e.g. when the project is removed.
    ///
    /// Without this the child would keep running with nothing able to reach or
    /// kill it until the app quits.
    pub fn stop(&mut self, project_id: &str) {
        self.states.remove(project_id);
        // Retire this child's generation: its shutdown is expected, so the
        // `Exited` it is about to emit must not be reported as a failure.
        if let Some(generation) = self.generations.get(project_id) {
            generation.fetch_add(1, Ordering::SeqCst);
        }
        let Some(child) = self.children.remove(project_id) else {
            return;
        };
        tracing::info!(project_id, "stopping pi");
        self.runtime.spawn(async move {
            match tokio::time::timeout(std::time::Duration::from_secs(5), child.shutdown()).await {
                Ok(Ok(code)) => tracing::info!(?code, "pi exited"),
                Ok(Err(e)) => tracing::warn!(error = %e, "error during shutdown"),
                Err(_) => {
                    tracing::warn!("pi did not exit in time; killing");
                    let _ = child.kill().await;
                }
            }
        });
    }

    /// Kill every child. Called once, on app quit.
    pub fn shutdown_all(&mut self) {
        for (id, child) in self.children.drain() {
            tracing::info!(project_id = %id, "stopping pi");
            self.runtime.spawn(async move {
                // Closing stdin requests an orderly shutdown; Pi finishes
                // pending work first, so allow time before escalating.
                match tokio::time::timeout(std::time::Duration::from_secs(5), child.shutdown())
                    .await
                {
                    Ok(Ok(code)) => tracing::info!(?code, "pi exited"),
                    Ok(Err(e)) => tracing::warn!(error = %e, "error during shutdown"),
                    Err(_) => {
                        tracing::warn!("pi did not exit in time; killing");
                        let _ = child.kill().await;
                    }
                }
            });
        }
        self.states
            .values_mut()
            .for_each(|s| *s = ConnectionState::Dead(DeadReason::ShutDown));
    }
}

/// Forward a child's event stream to the UI until it exits.
async fn pump_events(
    route: Arc<Mutex<String>>,
    mut events: tokio::sync::mpsc::UnboundedReceiver<TransportEvent>,
    tx: UiSender<UiMessage>,
    generation: Arc<AtomicU64>,
    spawned_as: u64,
) {
    // What the child last wrote to stderr, so an exit can say why.
    //
    // pi explains its own failures there, and without this the user sees
    // only "pi exited before answering command", which is true and useless.
    // Bounded: this is a banner, not a log.
    let mut stderr_tail: Vec<String> = Vec::new();
    const STDERR_KEPT: usize = 8;

    while let Some(event) = events.recv().await {
        // Re-read every time: a child detached mid-run must stop reporting
        // under the project it left.
        let project_id = route.lock().expect("route poisoned").clone();
        // Replaced by a newer child: stop forwarding rather than reporting
        // this one's events, and especially its exit, against its successor.
        if generation.load(Ordering::SeqCst) != spawned_as {
            tracing::debug!(
                project_id,
                spawned_as,
                "dropping events from a replaced child"
            );
            break;
        }
        let message = match event {
            TransportEvent::Event(e) => UiMessage::Event {
                project_id: project_id.clone(),
                event: Box::new(e),
            },
            TransportEvent::Stderr(line) => {
                if stderr_tail.len() == STDERR_KEPT {
                    stderr_tail.remove(0);
                }
                stderr_tail.push(line.clone());
                UiMessage::Stderr {
                    project_id: project_id.clone(),
                    line,
                }
            }
            TransportEvent::MalformedRecord { raw, error } => UiMessage::Malformed {
                project_id: project_id.clone(),
                detail: format!("{error}: {raw}"),
            },
            TransportEvent::Unparsed(value) => UiMessage::Malformed {
                project_id: project_id.clone(),
                detail: format!("unrecognized record: {value}"),
            },
            TransportEvent::ExtensionUi(request) => UiMessage::ExtensionUi {
                project_id: project_id.clone(),
                request: Box::new(request),
            },
            TransportEvent::Exited {
                code,
                truncated_tail,
            } => {
                if let Some(tail) = truncated_tail {
                    tracing::warn!(tail, "pi stdout ended mid-record");
                }
                // Unexpected exit: mark dead with a reason. Never auto-restart.
                let _ = tx
                    .send(UiMessage::Connection {
                        project_id: project_id.clone(),
                        state: ConnectionState::Dead(DeadReason::Exited {
                            code,
                            tail: stderr_tail.clone(),
                        }),
                    })
                    .await;
                break;
            }
        };

        if tx.send(message).await.is_err() {
            // The UI is gone; stop pumping.
            break;
        }
    }
}

/// Commands a project's child can be asked to run from the UI thread.
#[derive(Debug, Clone)]
pub enum ProjectCommand {
    /// Start a run. Rejected by Pi if the agent is already streaming — use
    /// [`ProjectCommand::Steer`] or [`ProjectCommand::FollowUp`] instead.
    Prompt(String),
    /// An extension command (`/mcp`, `/remote-pi status`).
    ///
    /// Sent as `prompt` with `streamingBehavior: steer` whatever the run
    /// state, because this is the one class Pi refuses to queue: both `steer`
    /// and `follow_up` answer `Extension command "/x" cannot be queued`
    /// (measured, pi 1.6.1). The behaviour is accepted while idle too,
    /// answering `disposition: "handled"`, so one path covers both states.
    ExtensionCommand(String),
    /// A prompt carrying image attachments.
    PromptWithImages {
        message: String,
        images: Vec<ImageAttachment>,
    },
    /// Queue a message for delivery after the current assistant turn finishes
    /// its tool calls.
    Steer(String),
    /// A steering message carrying image attachments.
    SteerWithImages {
        message: String,
        images: Vec<ImageAttachment>,
    },
    /// Queue a message for delivery once the agent stops.
    FollowUp(String),
    Abort,
    /// Drop the queued steering and follow-up messages, returning their text.
    ClearQueue,
    /// Stop a running shell command without ending the agent's turn.
    ///
    /// Distinct from [`ProjectCommand::Abort`], which aborts the whole run:
    /// `abort_bash` is the only per-tool interrupt pi exposes.
    AbortBash,
    SwitchSession(PathBuf),
    NewSession,
    GetEntries {
        since: Option<String>,
    },
    /// Ask which session file the child is on. Used after a brand-new chat's
    /// first run, when PiG does not yet know the path Pi chose for it.
    GetState,
    GetAvailableModels,
    SetModel {
        provider: String,
        model_id: String,
    },
    GetAvailableThinkingLevels,
    SetThinkingLevel {
        level: String,
    },
    GetSessionStats,
    /// Ask which slash commands this child offers (extension commands, prompt
    /// templates, skills). Needed before composer input can be classified.
    GetCommands,
    SetSessionName {
        name: String,
    },
    /// List the user messages this chat can be forked from.
    GetForkMessages,
    /// Rewind to before `entry_id` and continue in a new session.
    Fork {
        entry_id: String,
    },
    /// Duplicate the current branch into a new session.
    Clone,
    /// Summarize older messages to free context.
    Compact,
    SetAutoCompaction {
        enabled: bool,
    },
    /// Export the open chat to HTML.
    ///
    /// The path is always explicit: without one, Pi writes into the child's
    /// cwd, which is the user's project directory.
    ExportHtml {
        output_path: PathBuf,
    },
}

/// Whether a `switch_session` / `new_session` / `fork` / `clone` response says
/// an extension vetoed the operation.
///
/// These commands answer `success: true` with `data.cancelled: true` when a
/// `session_before_switch` / `session_before_fork` handler cancels, so a plain
/// success check would wrongly conclude the session changed.
pub fn was_cancelled(data: &serde_json::Value) -> bool {
    data.get("cancelled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

impl ProjectCommand {
    /// Pick the right queueing command for the current run state.
    ///
    /// Sending a bare `prompt` while Pi is streaming is an error, so a composer
    /// that submits during a run must steer instead.
    pub fn submit(message: String, running: bool) -> Self {
        if running {
            ProjectCommand::Steer(message)
        } else {
            ProjectCommand::Prompt(message)
        }
    }

    /// As [`Self::submit`], carrying image attachments.
    ///
    /// `steer` accepts the same `images` field as `prompt`, so attachments work
    /// mid-run too.
    pub fn submit_with_images(
        message: String,
        images: Vec<ImageAttachment>,
        running: bool,
    ) -> Self {
        if images.is_empty() {
            return Self::submit(message, running);
        }
        if running {
            ProjectCommand::SteerWithImages { message, images }
        } else {
            ProjectCommand::PromptWithImages { message, images }
        }
    }

    /// As [`Self::submit_with_images`], but routed by what Pi will actually do
    /// with the text rather than by run state alone.
    ///
    /// Extension commands bypass the queueing choice entirely: Pi rejects them
    /// on `steer`/`follow_up`, so steering one mid-run — which run-state
    /// routing alone would do — fails outright.
    ///
    /// Such a command also carries no attachments: it never reaches a model,
    /// so images would be silently discarded. The caller is responsible for
    /// not offering that combination; here the command wins and the images are
    /// dropped rather than being sent somewhere they cannot be read.
    pub fn submit_classified_with_images(
        message: String,
        images: Vec<ImageAttachment>,
        kind: &Submission,
        running: bool,
    ) -> Self {
        if kind.requires_prompt() {
            ProjectCommand::ExtensionCommand(message)
        } else {
            Self::submit_with_images(message, images, running)
        }
    }

    /// Translate into the wire command.
    pub fn into_command(self) -> Command {
        match self {
            ProjectCommand::Prompt(message) => Command::Prompt {
                message,
                images: Vec::new(),
                streaming_behavior: None,
            },
            ProjectCommand::ExtensionCommand(message) => Command::Prompt {
                message,
                images: Vec::new(),
                // Explicit even though the agent may be idle: without it, a
                // command submitted mid-run is rejected outright.
                streaming_behavior: Some(StreamingBehavior::Steer),
            },
            ProjectCommand::PromptWithImages { message, images } => Command::Prompt {
                message,
                images,
                streaming_behavior: None,
            },
            ProjectCommand::Steer(message) => Command::Steer {
                message,
                images: Vec::new(),
            },
            ProjectCommand::SteerWithImages { message, images } => {
                Command::Steer { message, images }
            }
            ProjectCommand::FollowUp(message) => Command::FollowUp {
                message,
                images: Vec::new(),
            },
            ProjectCommand::Abort => Command::Abort,
            ProjectCommand::ClearQueue => Command::ClearQueue,
            ProjectCommand::AbortBash => Command::AbortBash,
            ProjectCommand::SwitchSession(path) => Command::SwitchSession {
                session_path: path.to_string_lossy().into_owned(),
            },
            ProjectCommand::NewSession => Command::NewSession {
                parent_session: None,
            },
            ProjectCommand::GetEntries { since } => Command::GetEntries { since },
            ProjectCommand::GetState => Command::GetState,
            ProjectCommand::GetAvailableModels => Command::GetAvailableModels,
            ProjectCommand::SetModel { provider, model_id } => {
                Command::SetModel { provider, model_id }
            }
            ProjectCommand::GetAvailableThinkingLevels => Command::GetAvailableThinkingLevels,
            ProjectCommand::SetThinkingLevel { level } => Command::SetThinkingLevel { level },
            ProjectCommand::GetSessionStats => Command::GetSessionStats,
            ProjectCommand::GetCommands => Command::GetCommands,
            ProjectCommand::SetSessionName { name } => Command::SetSessionName { name },
            ProjectCommand::GetForkMessages => Command::GetForkMessages,
            ProjectCommand::Fork { entry_id } => Command::Fork { entry_id },
            ProjectCommand::Clone => Command::Clone,
            ProjectCommand::Compact => Command::Compact {
                custom_instructions: None,
            },
            ProjectCommand::SetAutoCompaction { enabled } => Command::SetAutoCompaction { enabled },
            ProjectCommand::ExportHtml { output_path } => Command::ExportHtml {
                output_path: Some(output_path.to_string_lossy().into_owned()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> (ProjectHost, UiReceiver<UiMessage>) {
        let rt = RuntimeHandle::new().unwrap();
        ProjectHost::new(rt, SpawnConfig::new("/tmp"))
    }

    #[test]
    fn projects_start_idle_and_unconnected() {
        let (host, _rx) = host();
        assert_eq!(host.state("p1"), ConnectionState::Idle);
        assert!(!host.is_connected("p1"));
    }

    #[test]
    fn ensure_started_moves_to_connecting() {
        let (mut host, _rx) = host();
        host.ensure_started("p1", PathBuf::from("/tmp"));
        assert_eq!(host.state("p1"), ConnectionState::Connecting);
    }

    #[test]
    fn ensure_started_is_idempotent_while_connecting() {
        let (mut host, _rx) = host();
        host.ensure_started("p1", PathBuf::from("/tmp"));
        host.set_state("p1", ConnectionState::Ready);
        // A second open must not respawn a live child.
        host.ensure_started("p1", PathBuf::from("/tmp"));
        assert_eq!(host.state("p1"), ConnectionState::Ready);
    }

    #[test]
    fn dead_state_drops_the_child_handle() {
        let (mut host, _rx) = host();
        host.set_state("p1", ConnectionState::Ready);
        host.set_state(
            "p1",
            ConnectionState::Dead(DeadReason::Exited {
                code: Some(1),
                tail: Vec::new(),
            }),
        );
        assert!(!host.is_connected("p1"));
        assert!(host.state("p1").is_dead());
    }

    #[test]
    fn spawn_failure_reaches_the_ui_with_the_attempted_command() {
        let rt = RuntimeHandle::new().unwrap();
        let template = SpawnConfig::new("/tmp").with_binary("pig-definitely-not-a-binary");
        let (mut host, rx) = ProjectHost::new(rt, template);
        host.ensure_started("p1", PathBuf::from("/tmp"));

        match rx.recv_blocking().expect("a message") {
            UiMessage::Connection { project_id, state } => {
                assert_eq!(project_id, "p1");
                match state.reason() {
                    Some(DeadReason::SpawnFailed { command, .. }) => {
                        assert!(command.contains("pig-definitely-not-a-binary"), "{command}");
                        assert!(command.contains("--mode rpc"), "{command}");
                    }
                    other => panic!("unexpected {other:?}"),
                }
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn cancelled_sessions_are_detected() {
        use serde_json::json;
        assert!(was_cancelled(&json!({"cancelled": true})));
        assert!(!was_cancelled(&json!({"cancelled": false})));
        // A response without the field (or a null payload) is not a veto.
        assert!(!was_cancelled(&json!({})));
        assert!(!was_cancelled(&serde_json::Value::Null));
    }

    #[test]
    fn stopping_a_project_forgets_its_child_and_state() {
        let rt = RuntimeHandle::new().unwrap();
        let (mut host, _rx) = ProjectHost::new(rt.clone(), SpawnConfig::new("/tmp"));
        let (transport, _events) = rt.handle().block_on(async {
            let mut cfg = SpawnConfig::new(std::env::temp_dir());
            cfg.binary = "sh".into();
            cfg.extra_args = vec!["-c".into(), "sleep 2".into()];
            Transport::spawn(&cfg).await.expect("spawn stub")
        });
        host.register_child("p1", Arc::new(transport));
        host.set_state("p1", ConnectionState::Ready);

        host.stop("p1");
        assert!(!host.is_connected("p1"));
        assert_eq!(host.state("p1"), ConnectionState::Idle);
        // Commands must no longer reach a stopped project.
        assert!(!host.send("p1", ProjectCommand::Abort));
    }

    /// A replaced child's exit must not be reported against its successor.
    ///
    /// Restarting a project (as the MCP toggle does) stops one child and
    /// spawns another. The old child's `Exited` arrives afterwards, and
    /// without the generation check it marked the freshly started project
    /// dead — measured: the new child was alive and the UI showed
    /// `Dead(Exited)`.
    ///
    /// Driven through `register_child` + `pump_events` directly so the exit is
    /// guaranteed to land *after* the replacement, which a timing-based
    /// version of this test could not promise.
    #[test]
    fn a_replaced_childs_exit_does_not_kill_its_successor() {
        let rt = RuntimeHandle::new().unwrap();
        let (mut host, rx) = ProjectHost::new(rt.clone(), SpawnConfig::new("/tmp"));

        // Stand in for a child's event stream, so the exit can be delivered on
        // demand rather than when a process happens to end.
        let (events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel();
        let generation = host.generation_for_test("p1");
        let spawned_as = generation.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let tx = host.tx.clone();
            let generation = generation.clone();
            rt.spawn(async move {
                pump_events(
                    Arc::new(Mutex::new("p1".to_string())),
                    events_rx,
                    tx,
                    generation,
                    spawned_as,
                )
                .await;
            });
        }

        // The project is restarted: this pump now belongs to a stale child.
        host.stop("p1");

        // Only now does the old child report its exit.
        let _ = events_tx.send(TransportEvent::Exited {
            code: Some(0),
            truncated_tail: None,
        });

        let seen = rt.handle().block_on(async {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
            let mut seen = Vec::new();
            loop {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                match tokio::time::timeout(left, rx.recv()).await {
                    Ok(Ok(UiMessage::Connection { state, .. })) => seen.push(state),
                    Ok(Ok(_)) => {}
                    _ => break,
                }
            }
            seen
        });

        assert!(
            !seen
                .iter()
                .any(|s| matches!(s, ConnectionState::Dead(DeadReason::Exited { .. }))),
            "a replaced child's exit was reported against its successor: {seen:?}"
        );
    }

    /// Detaching hands the live child to a new key, leaving the project free
    /// to start a replacement without touching the run in progress.
    #[test]
    fn a_command_sent_before_the_child_is_up_is_not_lost() {
        // Measured in a real session: leaving a busy chat detaches its child
        // and starts a replacement, and the switch_session that followed was
        // dropped 0.3ms before the new child registered — 33 times in one
        // log — so the view stayed on a chat the child was not on.
        let rt = RuntimeHandle::new().unwrap();
        let (mut host, _rx) = ProjectHost::new(rt.clone(), SpawnConfig::new("/tmp"));

        // No child yet: the old send_sequence would have dropped this.
        assert!(!host.send_sequence("p1", vec![ProjectCommand::Abort]));
        host.send_sequence_queued("p1", vec![ProjectCommand::Abort]);
        assert_eq!(host.queued.get("p1").map(Vec::len), Some(1));

        let (transport, _events) = rt.handle().block_on(async {
            let mut cfg = SpawnConfig::new(std::env::temp_dir());
            cfg.binary = "sh".into();
            cfg.extra_args = vec!["-c".into(), "sleep 2".into()];
            Transport::spawn(&cfg).await.expect("spawn stub")
        });
        host.register_child("p1", Arc::new(transport));

        // Registering the child flushes the queue rather than stranding it.
        assert!(
            !host.queued.contains_key("p1"),
            "queued commands were not flushed when the child registered"
        );
    }

    #[test]
    fn a_command_sent_with_a_live_child_is_not_queued() {
        // The queue must not delay the ordinary path.
        let rt = RuntimeHandle::new().unwrap();
        let (mut host, _rx) = ProjectHost::new(rt.clone(), SpawnConfig::new("/tmp"));
        let (transport, _events) = rt.handle().block_on(async {
            let mut cfg = SpawnConfig::new(std::env::temp_dir());
            cfg.binary = "sh".into();
            cfg.extra_args = vec!["-c".into(), "sleep 2".into()];
            Transport::spawn(&cfg).await.expect("spawn stub")
        });
        host.register_child("p1", Arc::new(transport));

        host.send_sequence_queued("p1", vec![ProjectCommand::Abort]);
        assert!(!host.queued.contains_key("p1"));
    }

    #[test]
    fn detaching_moves_the_child_to_its_own_key() {
        let rt = RuntimeHandle::new().unwrap();
        let (mut host, _rx) = ProjectHost::new(rt.clone(), SpawnConfig::new("/tmp"));
        let (transport, _events) = rt.handle().block_on(async {
            let mut cfg = SpawnConfig::new(std::env::temp_dir());
            cfg.binary = "sh".into();
            cfg.extra_args = vec!["-c".into(), "sleep 2".into()];
            Transport::spawn(&cfg).await.expect("spawn stub")
        });
        host.register_child("p1", Arc::new(transport));
        host.set_state("p1", ConnectionState::Ready);

        assert!(host.detach("p1", "p1#s1"));

        // The project is free again; the run is reachable under its own key.
        assert!(!host.is_connected("p1"));
        assert!(host.is_connected("p1#s1"));
        assert!(host.send("p1#s1", ProjectCommand::Abort));
        assert!(!host.send("p1", ProjectCommand::Abort));
    }

    #[test]
    fn a_detached_child_can_be_taken_back_by_its_project() {
        // Returning to a chat left running: its child becomes the project's
        // again, so its events arrive under the project id and are rendered.
        let rt = RuntimeHandle::new().unwrap();
        let (mut host, _rx) = ProjectHost::new(rt.clone(), SpawnConfig::new("/tmp"));
        let (transport, _events) = rt.handle().block_on(async {
            let mut cfg = SpawnConfig::new(std::env::temp_dir());
            cfg.binary = "sh".into();
            cfg.extra_args = vec!["-c".into(), "sleep 2".into()];
            Transport::spawn(&cfg).await.expect("spawn stub")
        });
        host.register_child("p1", Arc::new(transport));
        host.set_state("p1", ConnectionState::Ready);
        assert!(host.detach("p1", "p1#s1"));

        assert!(host.reattach("p1#s1", "p1"));
        assert!(host.is_connected("p1"));
        assert!(!host.is_connected("p1#s1"));
        assert!(host.send("p1", ProjectCommand::Abort));
        // Nothing is left behind under the detached key.
        assert!(!host.send("p1#s1", ProjectCommand::Abort));

        // A key carrying nothing cannot be reattached, and says so rather
        // than leaving the project silently childless.
        assert!(!host.reattach("p1#nope", "p2"));
    }

    #[test]
    fn detaching_a_project_with_no_child_reports_failure() {
        // The caller must not record a background run that nothing is
        // carrying, or the chat would show as running forever.
        let (mut host, _rx) = host();
        assert!(!host.detach("p1", "p1#s1"));
    }

    #[test]
    fn stopping_an_unknown_project_is_harmless() {
        let (mut host, _rx) = host();
        host.stop("nope");
        assert_eq!(host.state("nope"), ConnectionState::Idle);
    }

    #[test]
    fn reconnect_clears_dead_state_so_a_respawn_is_allowed() {
        let (mut host, _rx) = host();
        host.set_state(
            "p1",
            ConnectionState::Dead(DeadReason::Exited {
                code: Some(1),
                tail: Vec::new(),
            }),
        );
        assert!(host.state("p1").is_dead());
        assert!(!host.state("p1").needs_spawn());

        host.reset_for_reconnect("p1");
        assert_eq!(host.state("p1"), ConnectionState::Idle);
        assert!(host.state("p1").needs_spawn());
        assert!(!host.is_connected("p1"));
    }

    #[test]
    fn send_without_a_live_child_is_refused_not_silently_dropped() {
        let (host, _rx) = host();
        assert!(
            !host.send("p1", ProjectCommand::Prompt("hi".into())),
            "a project with no child cannot accept commands"
        );
    }

    #[test]
    fn registering_a_child_enables_sending() {
        let rt = RuntimeHandle::new().unwrap();
        let (mut host, _rx) = ProjectHost::new(rt.clone(), SpawnConfig::new("/tmp"));

        // A scripted child standing in for pi: accepts a command, answers it.
        let (transport, _events) = rt.handle().block_on(async {
            let mut cfg = SpawnConfig::new(std::env::temp_dir());
            cfg.binary = "sh".into();
            cfg.extra_args = vec!["-c".into(), "sleep 2".into()];
            Transport::spawn(&cfg).await.expect("spawn stub")
        });

        assert!(!host.is_connected("p1"));
        host.register_child("p1", Arc::new(transport));
        assert!(host.is_connected("p1"));
        assert!(host.send("p1", ProjectCommand::Abort));
    }

    #[test]
    fn death_unregisters_the_child_so_commands_are_refused() {
        let rt = RuntimeHandle::new().unwrap();
        let (mut host, _rx) = ProjectHost::new(rt.clone(), SpawnConfig::new("/tmp"));
        let (transport, _events) = rt.handle().block_on(async {
            let mut cfg = SpawnConfig::new(std::env::temp_dir());
            cfg.binary = "sh".into();
            cfg.extra_args = vec!["-c".into(), "sleep 2".into()];
            Transport::spawn(&cfg).await.expect("spawn stub")
        });
        host.register_child("p1", Arc::new(transport));

        host.set_state(
            "p1",
            ConnectionState::Dead(DeadReason::Exited {
                code: Some(1),
                tail: Vec::new(),
            }),
        );
        assert!(!host.is_connected("p1"));
        assert!(!host.send("p1", ProjectCommand::Abort));
    }

    #[test]
    fn submit_steers_during_a_run_and_prompts_when_idle() {
        // A bare `prompt` during streaming is rejected by Pi, so the composer
        // must switch to steering.
        assert!(matches!(
            ProjectCommand::submit("x".into(), false),
            ProjectCommand::Prompt(_)
        ));
        assert!(matches!(
            ProjectCommand::submit("x".into(), true),
            ProjectCommand::Steer(_)
        ));
    }

    #[test]
    fn extension_commands_never_steer() {
        // Measured against pi 1.6.1: `steer` and `follow_up` both reject an
        // extension command with `Extension command "/mcp" cannot be queued`.
        // Routing by run state alone therefore breaks `/mcp` mid-run, which is
        // exactly the defect this guards.
        let kind = Submission::ExtensionCommand { name: "mcp".into() };
        for running in [false, true] {
            match ProjectCommand::submit_classified_with_images(
                "/mcp".into(),
                vec![],
                &kind,
                running,
            )
            .into_command()
            {
                Command::Prompt {
                    message,
                    streaming_behavior,
                    ..
                } => {
                    assert_eq!(message, "/mcp");
                    // Explicit even when idle: pi accepts it either way and
                    // answers `handled`, so one path covers both states.
                    assert_eq!(streaming_behavior, Some(StreamingBehavior::Steer));
                }
                other => panic!("running={running}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn expanded_and_chat_submissions_keep_run_state_routing() {
        // Skills and prompt templates are expanded into a normal run, so they
        // queue like any other message.
        let kind = Submission::Expanded {
            name: "fix-tests".into(),
        };
        assert!(matches!(
            ProjectCommand::submit_classified_with_images("/fix-tests".into(), vec![], &kind, true),
            ProjectCommand::Steer(_)
        ));
        assert!(matches!(
            ProjectCommand::submit_classified_with_images(
                "hi".into(),
                vec![],
                &Submission::Chat,
                false
            ),
            ProjectCommand::Prompt(_)
        ));
    }

    #[test]
    fn an_extension_command_drops_images_rather_than_sending_them_nowhere() {
        // An extension command never reaches a model, so images cannot be
        // read; they must not be smuggled onto a command that ignores them.
        let kind = Submission::ExtensionCommand { name: "mcp".into() };
        let image = ImageAttachment::new("Zm9v", "image/png");
        match ProjectCommand::submit_classified_with_images(
            "/mcp".into(),
            vec![image],
            &kind,
            false,
        )
        .into_command()
        {
            Command::Prompt { images, .. } => assert!(images.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn image_attachments_ride_on_prompt_and_steer() {
        let image = ImageAttachment::new("Zm9v", "image/png");

        match ProjectCommand::submit_with_images("hi".into(), vec![image.clone()], false)
            .into_command()
        {
            Command::Prompt {
                message, images, ..
            } => {
                assert_eq!(message, "hi");
                assert_eq!(images, vec![image.clone()]);
            }
            other => panic!("unexpected {other:?}"),
        }

        // Mid-run submits steer, and `steer` takes the same images field.
        match ProjectCommand::submit_with_images("hi".into(), vec![image.clone()], true)
            .into_command()
        {
            Command::Steer { message, images } => {
                assert_eq!(message, "hi");
                assert_eq!(images, vec![image]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn submitting_without_images_uses_the_plain_commands() {
        assert!(matches!(
            ProjectCommand::submit_with_images("hi".into(), vec![], false),
            ProjectCommand::Prompt(_)
        ));
        assert!(matches!(
            ProjectCommand::submit_with_images("hi".into(), vec![], true),
            ProjectCommand::Steer(_)
        ));
    }

    #[test]
    fn queueing_commands_map_to_their_wire_forms() {
        assert_eq!(
            ProjectCommand::Steer("s".into()).into_command(),
            Command::Steer {
                message: "s".into(),
                images: vec![]
            }
        );
        assert_eq!(
            ProjectCommand::FollowUp("f".into()).into_command(),
            Command::FollowUp {
                message: "f".into(),
                images: vec![]
            }
        );
        assert_eq!(
            ProjectCommand::NewSession.into_command(),
            Command::NewSession {
                parent_session: None
            }
        );
        assert_eq!(
            ProjectCommand::GetEntries { since: None }.into_command(),
            Command::GetEntries { since: None }
        );
    }

    #[test]
    fn model_commands_map_to_wire_commands() {
        assert_eq!(
            ProjectCommand::GetAvailableModels.into_command(),
            Command::GetAvailableModels
        );
        assert_eq!(
            ProjectCommand::SetModel {
                provider: "anthropic".into(),
                model_id: "claude-sonnet-5".into()
            }
            .into_command(),
            Command::SetModel {
                provider: "anthropic".into(),
                model_id: "claude-sonnet-5".into()
            }
        );
        assert_eq!(
            ProjectCommand::GetAvailableThinkingLevels.into_command(),
            Command::GetAvailableThinkingLevels
        );
        assert_eq!(
            ProjectCommand::GetSessionStats.into_command(),
            Command::GetSessionStats
        );
        assert_eq!(
            ProjectCommand::SetSessionName {
                name: "My work".into()
            }
            .into_command(),
            Command::SetSessionName {
                name: "My work".into()
            }
        );
        assert_eq!(
            ProjectCommand::GetForkMessages.into_command(),
            Command::GetForkMessages
        );
        assert_eq!(
            ProjectCommand::Fork {
                entry_id: "abc123".into()
            }
            .into_command(),
            Command::Fork {
                entry_id: "abc123".into()
            }
        );
        assert_eq!(ProjectCommand::Clone.into_command(), Command::Clone);
        assert_eq!(
            ProjectCommand::Compact.into_command(),
            Command::Compact {
                custom_instructions: None
            }
        );
        assert_eq!(
            ProjectCommand::SetAutoCompaction { enabled: false }.into_command(),
            Command::SetAutoCompaction { enabled: false }
        );
        // Always explicit: an absent path makes Pi write into the project.
        assert_eq!(
            ProjectCommand::ExportHtml {
                output_path: "/home/u/chat.html".into()
            }
            .into_command(),
            Command::ExportHtml {
                output_path: Some("/home/u/chat.html".into())
            }
        );
        assert_eq!(
            ProjectCommand::SetThinkingLevel {
                level: "high".into()
            }
            .into_command(),
            Command::SetThinkingLevel {
                level: "high".into()
            }
        );
    }

    #[test]
    fn send_sequence_without_a_child_is_refused() {
        let (host, _rx) = host();
        assert!(!host.send_sequence("p1", vec![ProjectCommand::GetAvailableModels]));
    }

    /// A sequence must run in order and stop at the first failure, because
    /// later commands depend on the earlier ones having been handled.
    #[test]
    fn send_sequence_runs_in_order_and_stops_on_failure() {
        let rt = RuntimeHandle::new().unwrap();
        let (mut host, rx) = ProjectHost::new(rt.clone(), SpawnConfig::new("/tmp"));

        // A scripted child that fails the first command and would succeed the
        // second, so a wrongly-continuing sequence is observable.
        let script = r#"
            read -r first
            printf '%s\n' '{"id":"pig-1","type":"response","command":"set_model","success":false,"error":"nope"}'
            read -r second
            printf '%s\n' '{"id":"pig-2","type":"response","command":"get_available_thinking_levels","success":true,"data":{"levels":["off"]}}'
            sleep 1
        "#;
        let (transport, _events) = rt.handle().block_on(async {
            let mut cfg = SpawnConfig::new(std::env::temp_dir());
            cfg.binary = "sh".into();
            cfg.extra_args = vec!["-c".into(), script.into()];
            Transport::spawn(&cfg).await.expect("spawn stub")
        });
        host.register_child("p1", Arc::new(transport));

        assert!(host.send_sequence(
            "p1",
            vec![
                ProjectCommand::SetModel {
                    provider: "x".into(),
                    model_id: "y".into()
                },
                ProjectCommand::GetAvailableThinkingLevels,
            ]
        ));

        match rx.recv_blocking().expect("a message") {
            UiMessage::CommandFailed { command, .. } => assert_eq!(command, "set_model"),
            other => panic!("unexpected {other:?}"),
        }
        // Nothing further: the sequence aborted rather than querying levels
        // against a model that was never set.
        assert!(rx.try_recv().is_err(), "sequence must stop after a failure");
    }

    #[test]
    fn project_commands_map_to_wire_commands() {
        assert_eq!(
            ProjectCommand::Prompt("hi".into()).into_command(),
            Command::Prompt {
                message: "hi".into(),
                images: vec![],
                streaming_behavior: None
            }
        );
        assert_eq!(ProjectCommand::Abort.into_command(), Command::Abort);
        assert_eq!(
            ProjectCommand::SwitchSession(PathBuf::from("/s.jsonl")).into_command(),
            Command::SwitchSession {
                session_path: "/s.jsonl".into()
            }
        );
    }
}
