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
    /// The answer to a command PiG issued for itself. Already consumed by
    /// whatever asked for it, so showing it would be noise.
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
    /// Until when a starting child's unprompted notifications are swallowed.
    startup_silence: HashMap<String, std::time::Instant>,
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

    /// Silence every notification this project emits until something claims
    /// one, used while a child is starting.
    ///
    /// A fresh child announces its MCP servers unprompted *and* answers the
    /// `/mcp` PiG sends once it is ready, so a single one-shot marker leaves
    /// the other as a toast. Neither was asked for.
    pub fn silence_startup(&mut self, project_id: &str, until: std::time::Instant) {
        if matches!(self.pending.get(project_id), Some(Pending::User(_))) {
            return;
        }
        self.startup_silence.insert(project_id.to_string(), until);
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
        self.route_at(project_id, message, std::time::Instant::now())
    }

    /// As [`Self::route`], with an explicit clock so the startup window is
    /// testable.
    pub fn route_at(
        &mut self,
        project_id: &str,
        message: &str,
        now: std::time::Instant,
    ) -> NotifyRoute {
        match self.pending.remove(project_id) {
            Some(Pending::User(command)) => {
                return NotifyRoute::CommandOutput {
                    command,
                    message: message.to_string(),
                }
            }
            Some(Pending::Internal) => return NotifyRoute::Silent,
            None => {}
        }

        // Still coming up: a child announces its servers on its own, and
        // answers PiG's own `/mcp` moments later. Both are consequences of
        // connecting, not of anything the user did.
        match self.startup_silence.get(project_id) {
            Some(until) if now < *until => NotifyRoute::Silent,
            Some(_) => {
                self.startup_silence.remove(project_id);
                NotifyRoute::Toast {
                    message: message.to_string(),
                }
            }
            None => NotifyRoute::Toast {
                message: message.to_string(),
            },
        }
    }

    /// Forget a project's expectation, e.g. when its child dies.
    pub fn clear(&mut self, project_id: &str) {
        self.pending.remove(project_id);
        self.startup_silence.remove(project_id);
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
    fn pigs_own_request_is_not_announced() {
        // PiG sends /mcp on every connect and reconnect; with the MCP toggle
        // restarting the child, routing those to toasts was a stream of
        // notifications nobody asked for.
        let mut p = PendingCommands::default();
        p.expect_internal("p1");
        assert_eq!(p.route("p1", "gimp: disabled"), NotifyRoute::Silent);
    }

    #[test]
    fn an_internal_marker_is_consumed_like_any_other() {
        // Only the reply it was armed for is silenced; a later, unrelated
        // notification must still reach the user.
        let mut p = PendingCommands::default();
        p.expect_internal("p1");
        assert_eq!(p.route("p1", "first"), NotifyRoute::Silent);
        assert!(matches!(p.route("p1", "second"), NotifyRoute::Toast { .. }));
    }

    #[test]
    fn a_user_command_still_wins_over_an_internal_one() {
        // The user typing /mcp after PiG armed its own refresh must still see
        // the answer: the later marker replaces the earlier.
        let mut p = PendingCommands::default();
        p.expect_internal("p1");
        p.expect("p1", "/mcp");
        assert!(matches!(
            p.route("p1", "gimp: disabled"),
            NotifyRoute::CommandOutput { .. }
        ));
    }

    #[test]
    fn a_starting_child_is_silent_for_a_while() {
        use std::time::{Duration, Instant};
        let mut p = PendingCommands::default();
        let now = Instant::now();
        p.silence_startup("p1", now + Duration::from_secs(20));

        // Both of a restart's notifications are swallowed, not just one.
        assert_eq!(p.route_at("p1", "servers", now), NotifyRoute::Silent);
        assert_eq!(
            p.route_at("p1", "servers again", now + Duration::from_secs(1)),
            NotifyRoute::Silent
        );

        // Later, an unsolicited notification still reaches the user.
        assert!(matches!(
            p.route_at("p1", "something else", now + Duration::from_secs(60)),
            NotifyRoute::Toast { .. }
        ));
    }

    #[test]
    fn startup_silence_never_swallows_a_users_answer() {
        use std::time::{Duration, Instant};
        let mut p = PendingCommands::default();
        let now = Instant::now();
        p.silence_startup("p1", now + Duration::from_secs(20));
        p.expect("p1", "/mcp");

        assert!(matches!(
            p.route_at("p1", "gimp: disabled", now),
            NotifyRoute::CommandOutput { .. }
        ));
    }

    #[test]
    fn a_users_command_is_not_displaced_by_an_internal_one() {
        let mut p = PendingCommands::default();
        p.expect("p1", "/mcp");
        p.expect_internal("p1");
        assert!(matches!(
            p.route("p1", "gimp: disabled"),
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
        assert_eq!(p.route("p1", "x"), NotifyRoute::Silent);

        let mut p = PendingCommands::default();
        p.expect("p1", "/mcp");
        p.clear_user("p1");
        assert!(matches!(p.route("p1", "x"), NotifyRoute::Toast { .. }));
    }

    #[test]
    fn clearing_forgets_the_expectation() {
        let mut p = PendingCommands::default();
        p.expect("p1", "/mcp");
        p.clear("p1");
        assert!(matches!(p.route("p1", "x"), NotifyRoute::Toast { .. }));
    }
}
