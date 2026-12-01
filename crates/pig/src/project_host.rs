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
use std::sync::Arc;

use pi_client::project::{ConnectionState, DeadReason};
use pi_client::rpc::transport::{SpawnConfig, Transport, TransportEvent};
use pi_client::rpc::{Command, Event};
use tokio::sync::Mutex;
use tracing::Instrument;

use crate::runtime::{ui_channel, RuntimeHandle, UiReceiver, UiSender};

/// A message crossing from a tokio task to the UI thread.
///
/// Only plain owned values: no sockets, no tokio handles, no raw bytes.
#[derive(Debug)]
pub enum UiMessage {
    /// A project's connection state changed.
    Connection {
        project_id: String,
        state: ConnectionState,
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
}

/// Supervises every project's child process.
pub struct ProjectHost {
    runtime: RuntimeHandle,
    tx: UiSender<UiMessage>,
    /// Spawn settings shared by every project; cwd is overridden per project.
    template: SpawnConfig,
    children: HashMap<String, Arc<Mutex<Transport>>>,
    states: HashMap<String, ConnectionState>,
}

impl ProjectHost {
    pub fn new(runtime: RuntimeHandle, template: SpawnConfig) -> (Self, UiReceiver<UiMessage>) {
        let (tx, rx) = ui_channel();
        (
            Self {
                runtime,
                tx,
                template,
                children: HashMap::new(),
                states: HashMap::new(),
            },
            rx,
        )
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
        if matches!(
            self.states.get(project_id),
            Some(ConnectionState::Connecting) | Some(ConnectionState::Ready)
        ) {
            return;
        }

        self.set_state(project_id, ConnectionState::Connecting);

        let mut config = self.template.clone();
        config.cwd = cwd;

        let id = project_id.to_string();
        let tx = self.tx.clone();
        let span = tracing::info_span!("project", project_id = %id);

        self.runtime.spawn(
            async move {
                match Transport::spawn(&config).await {
                    Ok((transport, events)) => {
                        tracing::info!(command = %config.display_command(), "pi started");
                        let _ = tx
                            .send(UiMessage::Connection {
                                project_id: id.clone(),
                                state: ConnectionState::Ready,
                            })
                            .await;
                        pump_events(id, transport, events, tx).await;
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

    /// Kill every child. Called once, on app quit.
    pub fn shutdown_all(&mut self) {
        for (id, child) in self.children.drain() {
            tracing::info!(project_id = %id, "stopping pi");
            self.runtime.spawn(async move {
                let mut transport = child.lock().await;
                // Closing stdin requests an orderly shutdown; Pi finishes
                // pending work first, so allow time before escalating.
                match tokio::time::timeout(std::time::Duration::from_secs(5), transport.shutdown())
                    .await
                {
                    Ok(Ok(code)) => tracing::info!(?code, "pi exited"),
                    Ok(Err(e)) => tracing::warn!(error = %e, "error during shutdown"),
                    Err(_) => {
                        tracing::warn!("pi did not exit in time; killing");
                        let _ = transport.kill().await;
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
    project_id: String,
    _transport: Transport,
    mut events: tokio::sync::mpsc::UnboundedReceiver<TransportEvent>,
    tx: UiSender<UiMessage>,
) {
    while let Some(event) = events.recv().await {
        let message = match event {
            TransportEvent::Event(e) => UiMessage::Event {
                project_id: project_id.clone(),
                event: Box::new(e),
            },
            TransportEvent::Stderr(line) => UiMessage::Stderr {
                project_id: project_id.clone(),
                line,
            },
            TransportEvent::MalformedRecord { raw, error } => UiMessage::Malformed {
                project_id: project_id.clone(),
                detail: format!("{error}: {raw}"),
            },
            TransportEvent::Unparsed(value) => UiMessage::Malformed {
                project_id: project_id.clone(),
                detail: format!("unrecognized record: {value}"),
            },
            TransportEvent::ExtensionUi(request) => {
                // Permission dialogs land here once the bundled extension is
                // wired up; until then they are logged, never auto-answered.
                tracing::warn!(
                    method = request.method_name(),
                    "extension UI request received before the dialog layer exists"
                );
                continue;
            }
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
                        state: ConnectionState::Dead(DeadReason::Exited { code }),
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
    Prompt(String),
    Abort,
    SwitchSession(PathBuf),
}

impl ProjectCommand {
    /// Translate into the wire command.
    pub fn into_command(self) -> Command {
        match self {
            ProjectCommand::Prompt(message) => Command::Prompt {
                message,
                images: Vec::new(),
                streaming_behavior: None,
            },
            ProjectCommand::Abort => Command::Abort,
            ProjectCommand::SwitchSession(path) => Command::SwitchSession {
                session_path: path.to_string_lossy().into_owned(),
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
            ConnectionState::Dead(DeadReason::Exited { code: Some(1) }),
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
