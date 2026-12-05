//! Per-project child lifecycle.
//!
//! Policy from AGENTS.md § Pi integration:
//!
//! - One long-lived `pi --mode rpc` child per project, cwd = the project dir.
//! - Spawn **lazily**, on first access; show a connecting state meanwhile.
//! - Once spawned, keep alive regardless of UI focus; kill only on app quit.
//!   An in-flight run keeps going while another project is focused.
//! - Chats are switched with `switch_session` on that same child, never by
//!   spawning more processes.
//! - On unexpected exit: do **not** auto-restart. Mark the connection dead with
//!   a reason and offer an explicit reconnect action.

use std::fmt;

/// Connection state of one project's child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    /// Never accessed, so never spawned. Not an error.
    Idle,
    /// Spawn + handshake in flight; the UI shows a connecting state.
    Connecting,
    /// Child is up and answering.
    Ready,
    /// Child is gone. Requires an explicit user action to respawn.
    Dead(DeadReason),
}

impl ConnectionState {
    pub fn is_ready(&self) -> bool {
        matches!(self, ConnectionState::Ready)
    }

    pub fn is_dead(&self) -> bool {
        matches!(self, ConnectionState::Dead(_))
    }

    /// Whether a user action should trigger a spawn attempt.
    ///
    /// A dead connection is deliberately excluded: recovery is always explicit
    /// (no transparent auto-restart, which would mask failures).
    pub fn needs_spawn(&self) -> bool {
        matches!(self, ConnectionState::Idle)
    }

    /// User-facing reason, when dead.
    pub fn reason(&self) -> Option<&DeadReason> {
        match self {
            ConnectionState::Dead(r) => Some(r),
            _ => None,
        }
    }
}

/// Why a project's connection is dead. Every variant names what was attempted,
/// so the banner can be actionable rather than generic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeadReason {
    /// The binary could not be executed at all (not on PATH, bad `pi_binary`).
    SpawnFailed { command: String, error: String },
    /// The child exited on its own.
    ///
    /// `tail` is what it wrote to stderr before going. pi explains itself
    /// there — `Error: Model "..." not found` — and without it the user sees
    /// only "pi exited before answering command", which is true and useless.
    Exited {
        code: Option<i32>,
        tail: Vec<String>,
    },
    /// The stdio pipes broke while the child was supposedly alive.
    TransportLost { detail: String },
    /// Shut down deliberately (app quit, user disconnect).
    ShutDown,
}

impl fmt::Display for DeadReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeadReason::SpawnFailed { command, error } => {
                write!(f, "Could not start `{command}`: {error}")
            }
            DeadReason::Exited { code, tail } => {
                match code {
                    Some(code) => write!(f, "Pi exited with status {code}")?,
                    None => write!(f, "Pi exited unexpectedly")?,
                }
                if let Some(why) = explain(tail) {
                    write!(f, ": {why}")?;
                }
                Ok(())
            }
            DeadReason::TransportLost { detail } => {
                write!(f, "Lost connection to Pi: {detail}")
            }
            DeadReason::ShutDown => write!(f, "Disconnected"),
        }
    }
}

/// The line from stderr worth showing a user.
///
/// pi prints warnings about extension packages before the real problem, and
/// the last line is not always the informative one — so an `Error` line wins
/// over whatever came after it, and generic noise is skipped entirely.
pub fn explain(tail: &[String]) -> Option<String> {
    let usable = |line: &&String| {
        let line = line.trim();
        !line.is_empty()
            && !line.starts_with("Warning: Extension package")
            && !line.starts_with("Stack backtrace")
    };

    // The last error specifically, else the last line that is not noise.
    let chosen = tail
        .iter()
        .rev()
        .find(|line| usable(line) && line.trim_start().starts_with("Error"))
        .or_else(|| tail.iter().rev().find(usable))?;

    let line = chosen.trim();
    // Bounded, since this goes into a banner: a stack trace formatted onto
    // one line is not something a banner can show.
    const MAX: usize = 200;
    Some(if line.chars().count() > MAX {
        format!("{}[..]", line.chars().take(MAX).collect::<String>())
    } else {
        line.to_string()
    })
}

impl DeadReason {
    /// Whether offering a Reconnect action makes sense.
    ///
    /// A deliberate shutdown is not an error to recover from; everything else
    /// is retryable, including a missing binary (the user may have just
    /// installed it).
    pub fn is_reconnectable(&self) -> bool {
        !matches!(self, DeadReason::ShutDown)
    }
}

/// Severity classes that map onto PiG's presentation rules (AGENTS.md § Error
/// handling): toast / banner / dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// One command failed; the project is still usable. → toast
    Transient,
    /// The child is gone; the project is unusable until reconnect. → banner
    Connection,
    /// Invariant violation or malformed record. → alert dialog
    Fatal,
}

/// A user-visible error destined for PiG's central event bus.
///
/// `pi-client` emits these over the same channel as RPC events; `pig`'s
/// top-level app object is the only subscriber that renders them. `Result`
/// returns still exist for callers that need to react programmatically — the
/// bus is for presentation, not a `Result` replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorEvent {
    /// Project id this error belongs to, if any.
    pub project_id: Option<String>,
    pub severity: Severity,
    /// Short, user-facing summary.
    pub message: String,
    /// Longer technical detail for the log and the "details" expander.
    pub detail: Option<String>,
}

impl ErrorEvent {
    pub fn transient(project_id: Option<String>, message: impl Into<String>) -> Self {
        Self {
            project_id,
            severity: Severity::Transient,
            message: message.into(),
            detail: None,
        }
    }

    pub fn connection(project_id: Option<String>, reason: &DeadReason) -> Self {
        Self {
            project_id,
            severity: Severity::Connection,
            message: reason.to_string(),
            detail: None,
        }
    }

    pub fn fatal(project_id: Option<String>, message: impl Into<String>) -> Self {
        Self {
            project_id,
            severity: Severity::Fatal,
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_is_the_only_state_that_auto_spawns() {
        assert!(ConnectionState::Idle.needs_spawn());
        assert!(!ConnectionState::Connecting.needs_spawn());
        assert!(!ConnectionState::Ready.needs_spawn());
        assert!(!ConnectionState::Dead(DeadReason::Exited {
            code: Some(1),
            tail: Vec::new(),
        })
        .needs_spawn());
    }

    #[test]
    fn dead_state_carries_an_actionable_reason() {
        let state = ConnectionState::Dead(DeadReason::SpawnFailed {
            command: "flatpak-spawn --host -- pi --mode rpc".into(),
            error: "No such file or directory".into(),
        });
        assert!(state.is_dead());
        let text = state.reason().unwrap().to_string();
        assert!(
            text.contains("flatpak-spawn --host -- pi --mode rpc"),
            "{text}"
        );
        assert!(text.contains("No such file or directory"), "{text}");
    }

    #[test]
    fn exit_reason_mentions_status_code() {
        assert_eq!(
            DeadReason::Exited {
                code: Some(127),
                tail: Vec::new(),
            }
            .to_string(),
            "Pi exited with status 127"
        );
        assert_eq!(
            DeadReason::Exited {
                code: None,
                tail: Vec::new(),
            }
            .to_string(),
            "Pi exited unexpectedly"
        );
    }

    #[test]
    fn deliberate_shutdown_offers_no_reconnect() {
        assert!(!DeadReason::ShutDown.is_reconnectable());
        assert!(DeadReason::Exited {
            code: Some(1),
            tail: Vec::new(),
        }
        .is_reconnectable());
        assert!(DeadReason::SpawnFailed {
            command: "pi".into(),
            error: "not found".into()
        }
        .is_reconnectable());
    }

    #[test]
    fn connection_errors_map_to_banner_severity() {
        let e = ErrorEvent::connection(
            Some("p1".into()),
            &DeadReason::Exited {
                code: Some(1),
                tail: Vec::new(),
            },
        );
        assert_eq!(e.severity, Severity::Connection);
        assert_eq!(e.project_id.as_deref(), Some("p1"));
    }

    #[test]
    fn error_event_constructors_set_severity() {
        assert_eq!(
            ErrorEvent::transient(None, "x").severity,
            Severity::Transient
        );
        assert_eq!(
            ErrorEvent::fatal(None, "x")
                .with_detail("d")
                .detail
                .as_deref(),
            Some("d")
        );
    }
}
