//! Plain-Rust UI logic, deliberately kept out of `impl` blocks on GTK types.
//!
//! AGENTS.md § Testing: there are no automated widget tests in v1, so `pig`'s
//! own logic ("given this event-bus message, which project's banner state
//! changes") lives here as ordinary structs and functions that can be unit
//! tested headlessly. The widget layer reads these decisions and applies them.

use std::collections::HashMap;

use pi_client::project::{ConnectionState, DeadReason, ErrorEvent, Severity};

/// How an error should be presented, per AGENTS.md's severity mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Presentation {
    /// Transient/recoverable: one command failed, the project is still usable.
    Toast { message: String },
    /// Connection-level: the project is unusable until an explicit reconnect.
    Banner {
        project_id: Option<String>,
        message: String,
        /// Whether to offer a Reconnect button.
        reconnect: bool,
    },
    /// Fatal/unexpected: invariant violation or malformed record.
    Dialog {
        message: String,
        detail: Option<String>,
    },
}

impl Presentation {
    /// Map a bus error onto its presentation.
    ///
    /// Every variant is also logged at `warn`/`error` by the caller, so a bug
    /// report keeps the trail even when the user dismisses the toast.
    pub fn for_error(event: &ErrorEvent, reconnectable: bool) -> Self {
        match event.severity {
            Severity::Transient => Presentation::Toast {
                message: event.message.clone(),
            },
            Severity::Connection => Presentation::Banner {
                project_id: event.project_id.clone(),
                message: event.message.clone(),
                reconnect: reconnectable,
            },
            Severity::Fatal => Presentation::Dialog {
                message: event.message.clone(),
                detail: event.detail.clone(),
            },
        }
    }
}

/// What the chat view should show for a project right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectView {
    /// Never opened: nothing to show but a placeholder.
    Placeholder,
    /// Spawn + handshake in flight.
    Connecting,
    /// Normal chat UI.
    Chat,
    /// Persistent banner with an optional Reconnect action.
    Error { message: String, reconnect: bool },
}

impl ProjectView {
    /// Whether this view is the error-banner state.
    pub fn is_error(&self) -> bool {
        matches!(self, ProjectView::Error { .. })
    }
}

/// Per-project UI state derived from `pi-client` connection state.
#[derive(Debug, Clone, Default)]
pub struct AppState {
    projects: HashMap<String, ProjectUi>,
}

#[derive(Debug, Clone, Default)]
struct ProjectUi {
    connection: Option<ConnectionState>,
    /// Latest connection-level message, shown in the banner.
    banner: Option<String>,
    /// Whether a run is active, which drives the abort affordance.
    running: bool,
}

impl AppState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a connection-state change and return the view it implies.
    pub fn set_connection(&mut self, project_id: &str, state: ConnectionState) -> ProjectView {
        let entry = self.projects.entry(project_id.to_string()).or_default();
        entry.banner = state.reason().map(DeadReason::to_string);
        if state.is_dead() {
            // A dead child cannot still be running a turn.
            entry.running = false;
        }
        entry.connection = Some(state);
        self.view(project_id)
    }

    /// The view for a project, without mutating anything.
    pub fn view(&self, project_id: &str) -> ProjectView {
        match self
            .projects
            .get(project_id)
            .and_then(|p| p.connection.as_ref())
        {
            None | Some(ConnectionState::Idle) => ProjectView::Placeholder,
            Some(ConnectionState::Connecting) => ProjectView::Connecting,
            Some(ConnectionState::Ready) => ProjectView::Chat,
            Some(ConnectionState::Dead(reason)) => ProjectView::Error {
                message: reason.to_string(),
                reconnect: reason.is_reconnectable(),
            },
        }
    }

    /// Whether opening this project should trigger a spawn.
    ///
    /// Lazy spawn: a project's child starts on first access, not eagerly at
    /// launch. A dead project never auto-respawns — recovery is explicit.
    pub fn should_spawn_on_open(&self, project_id: &str) -> bool {
        match self
            .projects
            .get(project_id)
            .and_then(|p| p.connection.as_ref())
        {
            None => true,
            Some(state) => state.needs_spawn(),
        }
    }

    /// Clear a dead project back to idle so it can be spawned again.
    ///
    /// Recovery from a dead child is always an explicit user action
    /// ([`ConnectionState::needs_spawn`] deliberately refuses while dead), so
    /// this is the one way back. Returns `false` when the project was not dead,
    /// which means the caller raced the state and must not respawn.
    pub fn reset_for_reconnect(&mut self, project_id: &str) -> bool {
        let Some(entry) = self.projects.get_mut(project_id) else {
            return false;
        };
        if !entry
            .connection
            .as_ref()
            .is_some_and(ConnectionState::is_dead)
        {
            return false;
        }
        entry.connection = Some(ConnectionState::Idle);
        entry.banner = None;
        entry.running = false;
        true
    }

    /// Mark a run started/finished. Idle is `agent_settled`, not `agent_end`.
    pub fn set_running(&mut self, project_id: &str, running: bool) {
        self.projects
            .entry(project_id.to_string())
            .or_default()
            .running = running;
    }

    pub fn is_running(&self, project_id: &str) -> bool {
        self.projects.get(project_id).is_some_and(|p| p.running)
    }

    /// Projects with a live child. Switching between these must be instant, and
    /// their runs continue while another project is focused.
    pub fn connected_projects(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self
            .projects
            .iter()
            .filter(|(_, p)| p.connection.as_ref().is_some_and(ConnectionState::is_ready))
            .map(|(id, _)| id.as_str())
            .collect();
        ids.sort_unstable();
        ids
    }

    pub fn banner(&self, project_id: &str) -> Option<&str> {
        self.projects
            .get(project_id)
            .and_then(|p| p.banner.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dead(reason: DeadReason) -> ConnectionState {
        ConnectionState::Dead(reason)
    }

    #[test]
    fn unknown_project_shows_placeholder_and_spawns_on_open() {
        let state = AppState::new();
        assert_eq!(state.view("p1"), ProjectView::Placeholder);
        assert!(state.should_spawn_on_open("p1"));
    }

    #[test]
    fn connection_states_map_to_views() {
        let mut state = AppState::new();
        assert_eq!(
            state.set_connection("p1", ConnectionState::Connecting),
            ProjectView::Connecting
        );
        assert_eq!(
            state.set_connection("p1", ConnectionState::Ready),
            ProjectView::Chat
        );
    }

    #[test]
    fn dead_project_shows_banner_with_reconnect() {
        let mut state = AppState::new();
        let view = state.set_connection("p1", dead(DeadReason::Exited { code: Some(1) }));
        match view {
            ProjectView::Error { message, reconnect } => {
                assert!(message.contains("status 1"), "{message}");
                assert!(reconnect);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(state.banner("p1").is_some());
    }

    #[test]
    fn deliberate_shutdown_offers_no_reconnect() {
        let mut state = AppState::new();
        match state.set_connection("p1", dead(DeadReason::ShutDown)) {
            ProjectView::Error { reconnect, .. } => assert!(!reconnect),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn dead_project_does_not_auto_respawn_on_open() {
        let mut state = AppState::new();
        state.set_connection("p1", dead(DeadReason::Exited { code: None }));
        assert!(
            !state.should_spawn_on_open("p1"),
            "recovery from a dead child must be an explicit user action"
        );
    }

    #[test]
    fn connecting_project_is_not_spawned_twice() {
        let mut state = AppState::new();
        state.set_connection("p1", ConnectionState::Connecting);
        assert!(!state.should_spawn_on_open("p1"));
    }

    #[test]
    fn child_death_clears_the_running_flag() {
        let mut state = AppState::new();
        state.set_connection("p1", ConnectionState::Ready);
        state.set_running("p1", true);
        assert!(state.is_running("p1"));
        state.set_connection("p1", dead(DeadReason::Exited { code: Some(9) }));
        assert!(!state.is_running("p1"));
    }

    #[test]
    fn runs_continue_for_unfocused_projects() {
        // Focus is not modelled at all: a running project stays running
        // regardless of which project the UI is showing.
        let mut state = AppState::new();
        state.set_connection("a", ConnectionState::Ready);
        state.set_connection("b", ConnectionState::Ready);
        state.set_running("a", true);
        assert_eq!(state.connected_projects(), vec!["a", "b"]);
        assert!(state.is_running("a"));
        assert!(!state.is_running("b"));
    }

    #[test]
    fn reconnect_returns_a_dead_project_to_idle() {
        let mut state = AppState::new();
        state.set_connection("p1", dead(DeadReason::Exited { code: Some(1) }));
        assert!(!state.should_spawn_on_open("p1"));

        assert!(state.reset_for_reconnect("p1"));
        assert_eq!(state.view("p1"), ProjectView::Placeholder);
        assert!(
            state.should_spawn_on_open("p1"),
            "after an explicit reconnect the project may spawn again"
        );
        assert!(state.banner("p1").is_none());
    }

    #[test]
    fn reconnect_refuses_when_the_project_is_not_dead() {
        let mut state = AppState::new();
        // Unknown project.
        assert!(!state.reset_for_reconnect("p1"));

        // Live project: resetting would orphan a running child.
        state.set_connection("p1", ConnectionState::Ready);
        assert!(!state.reset_for_reconnect("p1"));
        assert_eq!(state.view("p1"), ProjectView::Chat);

        state.set_connection("p1", ConnectionState::Connecting);
        assert!(!state.reset_for_reconnect("p1"));
    }

    #[test]
    fn reconnect_clears_a_stale_running_flag() {
        let mut state = AppState::new();
        state.set_connection("p1", ConnectionState::Ready);
        state.set_running("p1", true);
        state.set_connection("p1", dead(DeadReason::TransportLost { detail: "x".into() }));
        state.reset_for_reconnect("p1");
        assert!(!state.is_running("p1"));
    }

    #[test]
    fn transient_error_becomes_a_toast() {
        let e = ErrorEvent::transient(Some("p1".into()), "Command failed");
        assert_eq!(
            Presentation::for_error(&e, true),
            Presentation::Toast {
                message: "Command failed".into()
            }
        );
    }

    #[test]
    fn connection_error_becomes_a_banner() {
        let e = ErrorEvent::connection(Some("p1".into()), &DeadReason::Exited { code: Some(2) });
        match Presentation::for_error(&e, true) {
            Presentation::Banner {
                project_id,
                reconnect,
                ..
            } => {
                assert_eq!(project_id.as_deref(), Some("p1"));
                assert!(reconnect);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn fatal_error_becomes_a_dialog_with_detail() {
        let e = ErrorEvent::fatal(None, "Malformed record").with_detail("line 12");
        assert_eq!(
            Presentation::for_error(&e, false),
            Presentation::Dialog {
                message: "Malformed record".into(),
                detail: Some("line 12".into())
            }
        );
    }

    #[test]
    fn spawn_failure_banner_names_the_attempted_command() {
        let reason = DeadReason::SpawnFailed {
            command: "flatpak-spawn --host -- pi --mode rpc".into(),
            error: "No such file or directory".into(),
        };
        let e = ErrorEvent::connection(Some("p1".into()), &reason);
        match Presentation::for_error(&e, reason.is_reconnectable()) {
            Presentation::Banner { message, .. } => {
                assert!(message.contains("pi --mode rpc"), "{message}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
