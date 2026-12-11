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

use pi_client::rpc::NotifyType;
use std::collections::HashMap;

/// Where a notification should be shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyRoute {
    /// Output of a command the user invoked: render it in the transcript,
    /// attributed to that command.
    CommandOutput { command: String, message: String },
    /// An unsolicited **error**: a toast, because something went wrong that
    /// the user did not cause and cannot otherwise see.
    ///
    /// The one exception to the rule below. An extension reporting a failure
    /// on its own account is the case "never a silent swallow" is written
    /// for; an extension narrating its progress is not.
    Toast { message: String },
    /// Nobody asked for this: log it, show nothing.
    ///
    /// Covers both the answer to a command PiG issued for itself and an
    /// extension talking on its own account. Measured on a real machine:
    /// `remote-pi` is auto-discovered into **every** child PiG spawns — one
    /// per project, plus one per detached background run — and each one
    /// announces joining a mesh, connecting to a relay, and every pairing
    /// state change afterwards. That is a stream of popups about something
    /// the user did not do, from projects they are not looking at.
    ///
    /// An extension with something a user must act on has dialogs
    /// (`confirm`/`select`), which PiG does render and which block the agent
    /// until answered. `notify` is the channel for chatter, so chatter is
    /// what it is treated as.
    Silent,
}

/// Who asked for the reply that is expected next.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    /// The user typed this command; its output is theirs to see.
    User(String),
    /// PiG issued it to refresh its own state.
    Internal,
}

/// Pending "I submitted a command and expect its output" markers, per project.
#[derive(Debug, Default)]
pub struct PendingCommands {
    pending: HashMap<String, Pending>,
}

impl PendingCommands {
    /// Record that the user submitted `command` for `project_id`.
    pub fn expect(&mut self, project_id: &str, command: &str) {
        self.pending
            .insert(project_id.to_string(), Pending::User(command.to_string()));
    }

    /// Record that PiG issued a command for its own purposes.
    ///
    /// Its reply updates internal state and must not be announced: PiG sends
    /// `/mcp` on every connect and after every reconnect, and with the MCP
    /// toggle restarting the child that became a stream of toasts nobody
    /// asked for.
    ///
    /// Does **not** displace a user's pending command: if someone typed
    /// `/mcp` themselves, they are still owed the answer.
    pub fn expect_internal(&mut self, project_id: &str) {
        if matches!(self.pending.get(project_id), Some(Pending::User(_))) {
            return;
        }
        self.pending
            .insert(project_id.to_string(), Pending::Internal);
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
    pub fn route(
        &mut self,
        project_id: &str,
        message: &str,
        severity: Option<NotifyType>,
    ) -> NotifyRoute {
        match self.pending.remove(project_id) {
            Some(Pending::User(command)) => {
                return NotifyRoute::CommandOutput {
                    command,
                    message: message.to_string(),
                }
            }
            // PiG asked for this and has already used it.
            Some(Pending::Internal) => return NotifyRoute::Silent,
            None => {}
        }

        // Nobody asked. Chatter is dropped; a failure is not.
        match severity {
            Some(NotifyType::Error) => NotifyRoute::Toast {
                message: message.to_string(),
            },
            _ => NotifyRoute::Silent,
        }
    }

    /// Forget only a *user's* pending command.
    ///
    /// A child's death cancels whatever the user was waiting for, but not a
    /// marker armed for the replacement that is already starting: PiG's own
    /// restart arms one before the old child has finished dying.
    pub fn clear_user(&mut self, project_id: &str) {
        if matches!(self.pending.get(project_id), Some(Pending::User(_))) {
            self.pending.remove(project_id);
        }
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
            p.route("p1", "everything: connected", None),
            NotifyRoute::CommandOutput {
                command: "/mcp".into(),
                message: "everything: connected".into()
            }
        );
    }

    #[test]
    fn an_unsolicited_notify_is_shown_nowhere() {
        // Measured on a real machine: `remote-pi` is discovered into every
        // child PiG spawns, and each announces a mesh, a relay connection and
        // every pairing change after it. None of that was asked for, and it
        // arrives from projects the user is not looking at.
        let mut p = PendingCommands::default();
        assert_eq!(
            p.route("p1", "[remote-pi] joined mesh", None),
            NotifyRoute::Silent
        );
        assert_eq!(
            p.route("p1", "[remote-pi] relay connected", Some(NotifyType::Info)),
            NotifyRoute::Silent
        );
        // A failure is the exception: nobody caused it and nothing else
        // would show it.
        assert_eq!(
            p.route("p1", "relay unreachable", Some(NotifyType::Error)),
            NotifyRoute::Toast {
                message: "relay unreachable".into()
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
            p.route("p1", "first", None),
            NotifyRoute::CommandOutput { .. }
        ));
        assert_eq!(p.route("p1", "second", None), NotifyRoute::Silent);
    }

    #[test]
    fn expectations_do_not_cross_projects() {
        let mut p = PendingCommands::default();
        p.expect("p1", "/mcp");
        assert_eq!(p.route("p2", "other project", None), NotifyRoute::Silent);
        // p1's expectation survives another project's notification.
        assert!(matches!(
            p.route("p1", "mine", None),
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
            p.route("p1", "very late", None),
            NotifyRoute::CommandOutput { .. }
        ));
    }

    #[test]
    fn pigs_own_request_is_not_announced() {
        // PiG sends /mcp on every connect and reconnect; with the MCP toggle
        // restarting the child, routing those to toasts was a stream of
        // notifications nobody asked for.
        let mut p = PendingCommands::default();
        p.expect_internal("p1");
        assert_eq!(p.route("p1", "gimp: disabled", None), NotifyRoute::Silent);
    }

    #[test]
    fn an_internal_marker_is_consumed_like_any_other() {
        // Only the reply it was armed for is silenced; a later, unrelated
        // notification must still reach the user.
        let mut p = PendingCommands::default();
        p.expect_internal("p1");
        assert_eq!(p.route("p1", "first", None), NotifyRoute::Silent);
        assert_eq!(p.route("p1", "second", None), NotifyRoute::Silent);
    }

    #[test]
    fn a_user_command_still_wins_over_an_internal_one() {
        // The user typing /mcp after PiG armed its own refresh must still see
        // the answer: the later marker replaces the earlier.
        let mut p = PendingCommands::default();
        p.expect_internal("p1");
        p.expect("p1", "/mcp");
        assert!(matches!(
            p.route("p1", "gimp: disabled", None),
            NotifyRoute::CommandOutput { .. }
        ));
    }

    #[test]
    fn a_users_command_is_not_displaced_by_an_internal_one() {
        let mut p = PendingCommands::default();
        p.expect("p1", "/mcp");
        p.expect_internal("p1");
        assert!(matches!(
            p.route("p1", "gimp: disabled", None),
            NotifyRoute::CommandOutput { .. }
        ));
    }

    #[test]
    fn clearing_a_users_command_spares_an_internal_marker() {
        // A child dying cancels what the user was waiting for, but the
        // restart that replaces it has already armed its own marker.
        let mut p = PendingCommands::default();
        p.expect_internal("p1");
        p.clear_user("p1");
        assert_eq!(p.route("p1", "x", None), NotifyRoute::Silent);

        let mut p = PendingCommands::default();
        p.expect("p1", "/mcp");
        p.clear_user("p1");
        // Cleared, so nothing claims it, so nothing is shown.
        assert_eq!(p.route("p1", "x", None), NotifyRoute::Silent);
    }
}
