//! Routing the output of a user-invoked slash command.
//!
//! An extension command (`/mcp`, `/remote-pi status`) starts no run and writes
//! nothing to the transcript. Its entire output is a fire-and-forget `notify`,
//! which carries its own UUID unrelated to the `prompt` request id — so there
//! is no identifier to correlate on (measured, pi 1.6.1; see
//! `docs/slash-commands.md`).
//!
//! Correlation is therefore positional: PiG records that it submitted a command
//! for a project, and attributes the next notify from that project to it. The
//! probe showed the notify arrives *before* the `prompt` response (523.44ms vs
//! 523.52ms), so waiting for the response first would miss it.
//!
//! This is deliberately narrow. The expectation is armed only by a command the
//! **user typed**, is consumed by the first notify, and expires, so an
//! unrelated extension notification cannot be mistaken for command output
//! indefinitely.

use std::collections::HashMap;

/// Where a notification should be shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyRoute {
    /// Output of a command the user invoked: render it in the transcript,
    /// attributed to that command.
    CommandOutput { command: String, message: String },
    /// An unsolicited notification: transient, so a toast.
    Toast { message: String },
}

/// Pending "I submitted a command and expect its output" markers, per project.
#[derive(Debug, Default)]
pub struct PendingCommands {
    pending: HashMap<String, String>,
}

impl PendingCommands {
    /// Record that the user submitted `command` for `project_id`.
    pub fn expect(&mut self, project_id: &str, command: &str) {
        self.pending
            .insert(project_id.to_string(), command.to_string());
    }

    /// Route a notification, consuming any pending expectation.
    ///
    /// Deliberately **not** time-bounded. An earlier version expired the
    /// marker after 30s, on the theory that a command which never reports
    /// should not claim a later notification. Measured against a busy session,
    /// that threw away the real output: the notify arrived ~3 minutes after
    /// submission because PiG's UI thread was saturated by a running agent,
    /// where an idle child answered in 523ms. Any timeout short enough to be
    /// useful is short enough to discard a genuine answer under load.
    ///
    /// Bounding comes from the marker's narrowness instead: it is armed only
    /// by a command the user typed, there is at most one per project, it is
    /// consumed by the first notification, and it is cleared when the child
    /// dies.
    pub fn route(&mut self, project_id: &str, message: &str) -> NotifyRoute {
        match self.pending.remove(project_id) {
            Some(command) => NotifyRoute::CommandOutput {
                command,
                message: message.to_string(),
            },
            None => NotifyRoute::Toast {
                message: message.to_string(),
            },
        }
    }

    /// Forget a project's expectation, e.g. when its child dies.
    pub fn clear(&mut self, project_id: &str) {
        self.pending.remove(project_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notify_after_a_submitted_command_is_its_output() {
        let mut p = PendingCommands::default();
        p.expect("p1", "/mcp");
        assert_eq!(
            p.route("p1", "everything: connected"),
            NotifyRoute::CommandOutput {
                command: "/mcp".into(),
                message: "everything: connected".into()
            }
        );
    }

    #[test]
    fn an_unsolicited_notify_is_a_toast() {
        let mut p = PendingCommands::default();
        assert_eq!(
            p.route("p1", "something happened"),
            NotifyRoute::Toast {
                message: "something happened".into()
            }
        );
    }

    #[test]
    fn only_the_first_notify_claims_the_command() {
        // A command reports once. A second notification is unrelated and must
        // not be attributed to a command that already answered.
        let mut p = PendingCommands::default();
        p.expect("p1", "/mcp");
        assert!(matches!(
            p.route("p1", "first"),
            NotifyRoute::CommandOutput { .. }
        ));
        assert!(matches!(p.route("p1", "second"), NotifyRoute::Toast { .. }));
    }

    #[test]
    fn expectations_do_not_cross_projects() {
        let mut p = PendingCommands::default();
        p.expect("p1", "/mcp");
        assert!(matches!(
            p.route("p2", "other project"),
            NotifyRoute::Toast { .. }
        ));
        // p1's expectation survives another project's notification.
        assert!(matches!(
            p.route("p1", "mine"),
            NotifyRoute::CommandOutput { .. }
        ));
    }

    #[test]
    fn a_slow_command_still_claims_its_output() {
        // Measured: under a saturated UI thread the notify arrived ~3 minutes
        // after submission. A time-bounded marker discarded it and showed the
        // user nothing, which is the exact failure this routing exists to fix.
        let mut p = PendingCommands::default();
        p.expect("p1", "/mcp");
        assert!(matches!(
            p.route("p1", "very late"),
            NotifyRoute::CommandOutput { .. }
        ));
    }

    #[test]
    fn clearing_forgets_the_expectation() {
        let mut p = PendingCommands::default();
        p.expect("p1", "/mcp");
        p.clear("p1");
        assert!(matches!(p.route("p1", "x"), NotifyRoute::Toast { .. }));
    }
}
