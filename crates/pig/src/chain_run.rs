//! Running a prompt chain: the state machine, with no GTK in it.
//!
//! A chain run is a cursor over the chain's steps plus the rule for what to
//! do when a step settles. Kept apart from the widgets because that rule is
//! the part that can be wrong in ways a screenshot does not show — a step
//! skipped on failure, a chain that reports success after an abort — and
//! those are exactly the cases a display-less test can pin down.
//!
//! The runner drives an ordinary session. Each step is `set_model` (when the
//! step names one) followed by the normal submit path, and the step ends when
//! the run settles. Nothing here knows how any of that is sent.

use pi_client::chain::{Chain, RunMode, Step};

/// What the runner should do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Advance {
    /// Send this step, 0-based.
    Send(usize),
    /// Review mode: the step finished and the user decides when to go on.
    /// Carries the 0-based index of the step that just completed.
    Pause(usize),
    /// Every step ran.
    Finished,
    /// Stop here. The step is 0-based; the reason is shown to the user.
    Failed { step: usize, reason: String },
}

/// Where a run has got to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// A step is in flight.
    Running,
    /// Waiting for the user to continue, in review mode.
    Paused,
    Finished,
    /// Stopped, with the reason written where the user will read it.
    Failed {
        reason: String,
    },
    /// The user stopped it.
    Stopped,
}

impl Status {
    /// Whether the run still holds the session.
    ///
    /// A paused run holds it too: the next step is going into this
    /// conversation, and anything sent meanwhile would land between two steps
    /// of someone else's recipe.
    pub fn is_active(&self) -> bool {
        matches!(self, Status::Running | Status::Paused)
    }
}

/// One chain, part-way through.
#[derive(Debug, Clone)]
pub struct ChainRun {
    pub chain_name: String,
    /// The chat the chain is posting into. A chain belongs to one
    /// conversation; that is what makes step 2 able to say "based on step 1".
    ///
    /// Checked before every step rather than only at the start: a chat can be
    /// switched mid-chain, and sending step 3 into whatever happens to be on
    /// screen would put a recipe's middle into someone else's conversation.
    pub session_id: Option<String>,
    steps: Vec<Step>,
    run_mode: RunMode,
    /// The step in flight, or the one that just finished when paused.
    current: usize,
    status: Status,
}

impl ChainRun {
    pub fn new(chain: &Chain, session_id: Option<String>) -> Self {
        Self {
            chain_name: chain.name.clone(),
            session_id,
            steps: chain.steps.clone(),
            run_mode: chain.run_mode,
            current: 0,
            status: Status::Running,
        }
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn is_active(&self) -> bool {
        self.status.is_active()
    }

    /// The step in flight, 0-based.
    pub fn current_index(&self) -> usize {
        self.current
    }

    /// `Step 2 of 4`, for the status line. 1-based, as the editor numbers them.
    pub fn progress_label(&self) -> String {
        format!(
            "{} \u{2014} step {} of {}",
            self.chain_name,
            self.current + 1,
            self.steps.len()
        )
    }

    pub fn step(&self, index: usize) -> Option<&Step> {
        self.steps.get(index)
    }

    /// Begin. A chain with no steps finishes rather than hanging on nothing.
    pub fn start(&mut self) -> Advance {
        if self.steps.is_empty() {
            self.status = Status::Finished;
            return Advance::Finished;
        }
        self.current = 0;
        self.status = Status::Running;
        Advance::Send(0)
    }

    /// The step's run settled.
    ///
    /// An abort stops the chain rather than moving on: the user either
    /// pressed Stop or pi ended the run, and in both cases the next step
    /// would build on an answer that was never finished.
    pub fn on_settled(&mut self, aborted: bool) -> Advance {
        if !self.status.is_active() {
            // A late settle from something else — a detached run, a stale
            // abort — must not move a chain that is already over.
            return Advance::Finished;
        }
        if aborted {
            let reason = "the run was stopped before the step finished".to_string();
            self.status = Status::Failed {
                reason: reason.clone(),
            };
            return Advance::Failed {
                step: self.current,
                reason,
            };
        }
        if self.current + 1 >= self.steps.len() {
            self.status = Status::Finished;
            return Advance::Finished;
        }
        match self.run_mode {
            RunMode::Review => {
                self.status = Status::Paused;
                Advance::Pause(self.current)
            }
            RunMode::Automatic => {
                self.current += 1;
                Advance::Send(self.current)
            }
        }
    }

    /// Continue from a review pause.
    pub fn resume(&mut self) -> Advance {
        if self.status != Status::Paused {
            return Advance::Finished;
        }
        if self.current + 1 >= self.steps.len() {
            self.status = Status::Finished;
            return Advance::Finished;
        }
        self.current += 1;
        self.status = Status::Running;
        Advance::Send(self.current)
    }

    /// The step could not be sent at all, or the child died.
    pub fn fail(&mut self, reason: impl Into<String>) -> Advance {
        let reason = reason.into();
        self.status = Status::Failed {
            reason: reason.clone(),
        };
        Advance::Failed {
            step: self.current,
            reason,
        }
    }

    /// The user stopped the chain.
    pub fn stop(&mut self) {
        self.status = Status::Stopped;
    }

    /// Retry the step that failed, from wherever it stopped.
    pub fn retry(&mut self) -> Advance {
        self.status = Status::Running;
        Advance::Send(self.current)
    }

    /// Give up on the failed step and run the next one.
    ///
    /// Offered, but never automatic: a chain whose step 2 was skipped
    /// produces a step 3 built on an answer that does not exist, and doing
    /// that silently is the one outcome worse than stopping.
    pub fn skip(&mut self) -> Advance {
        if self.current + 1 >= self.steps.len() {
            self.status = Status::Finished;
            return Advance::Finished;
        }
        self.current += 1;
        self.status = Status::Running;
        Advance::Send(self.current)
    }
}

/// Models the chain names that the machine cannot resolve.
///
/// Returned as `(step number, model)` with the step 1-based, so the message
/// can say which step is wrong rather than only which model is missing — the
/// same model may appear in several steps.
///
/// Checked before step 1 rather than when the step is reached: pi answers a
/// missing model by exiting at startup, so discovering it three steps in
/// means the earlier steps have already been paid for.
pub fn unresolvable_models<'a>(chain: &'a Chain, available: &[String]) -> Vec<(usize, &'a str)> {
    chain
        .steps
        .iter()
        .enumerate()
        .filter_map(|(index, step)| {
            let model = step.model.as_deref()?;
            (!available.iter().any(|a| a == model)).then_some((index + 1, model))
        })
        .collect()
}

/// The sentence shown when a chain cannot start.
pub fn unresolvable_message(missing: &[(usize, &str)]) -> String {
    match missing {
        [] => String::new(),
        [(step, model)] => format!("Step {step} needs {model}, which is not available"),
        _ => {
            let list = missing
                .iter()
                .map(|(step, model)| format!("step {step} ({model})"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("These steps name models that are not available: {list}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(steps: &[(&str, Option<&str>)], mode: RunMode) -> Chain {
        Chain {
            id: "01TEST".into(),
            name: "Build a game".into(),
            run_mode: mode,
            steps: steps
                .iter()
                .map(|(prompt, model)| Step {
                    prompt: (*prompt).into(),
                    model: model.map(str::to_string),
                })
                .collect(),
        }
    }

    fn run(steps: &[(&str, Option<&str>)], mode: RunMode) -> ChainRun {
        ChainRun::new(&chain(steps, mode), Some("s1".into()))
    }

    #[test]
    fn an_automatic_chain_runs_every_step_in_order() {
        let mut r = run(
            &[("a", None), ("b", Some("x/y")), ("c", None)],
            RunMode::Automatic,
        );
        assert_eq!(r.start(), Advance::Send(0));
        assert_eq!(r.on_settled(false), Advance::Send(1));
        assert_eq!(r.on_settled(false), Advance::Send(2));
        assert_eq!(r.on_settled(false), Advance::Finished);
        assert_eq!(*r.status(), Status::Finished);
        assert!(!r.is_active());
    }

    #[test]
    fn review_mode_stops_after_each_step() {
        let mut r = run(&[("a", None), ("b", None)], RunMode::Review);
        assert_eq!(r.start(), Advance::Send(0));
        assert_eq!(r.on_settled(false), Advance::Pause(0));
        assert_eq!(*r.status(), Status::Paused);
        assert_eq!(r.resume(), Advance::Send(1));
        assert_eq!(r.on_settled(false), Advance::Finished);
    }

    /// A paused run still holds the session: the next step is going into this
    /// conversation.
    #[test]
    fn a_paused_run_is_still_active() {
        let mut r = run(&[("a", None), ("b", None)], RunMode::Review);
        r.start();
        r.on_settled(false);
        assert!(r.is_active());
    }

    /// The last step must finish the chain rather than pause for a step that
    /// does not exist.
    #[test]
    fn review_mode_does_not_pause_after_the_last_step() {
        let mut r = run(&[("only", None)], RunMode::Review);
        r.start();
        assert_eq!(r.on_settled(false), Advance::Finished);
    }

    /// An abort means the answer was never finished, so building the next
    /// step on it would be building on nothing.
    #[test]
    fn an_abort_stops_the_chain_naming_the_step() {
        let mut r = run(&[("a", None), ("b", None)], RunMode::Automatic);
        r.start();
        let advance = r.on_settled(true);
        match advance {
            Advance::Failed { step, reason } => {
                assert_eq!(step, 0);
                assert!(reason.contains("stopped"), "{reason}");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
        assert!(!r.is_active());
    }

    /// A failure is offered a retry and a skip, and both continue from the
    /// right place.
    #[test]
    fn a_failed_step_can_be_retried_or_skipped() {
        let mut r = run(&[("a", None), ("b", None)], RunMode::Automatic);
        r.start();
        r.on_settled(true);
        assert_eq!(r.retry(), Advance::Send(0), "retry re-runs the same step");

        r.on_settled(true);
        assert_eq!(r.skip(), Advance::Send(1), "skip moves past it");
        assert!(r.is_active());
    }

    #[test]
    fn skipping_the_last_step_finishes() {
        let mut r = run(&[("only", None)], RunMode::Automatic);
        r.start();
        r.on_settled(true);
        assert_eq!(r.skip(), Advance::Finished);
    }

    /// A send that never leaves PiG — a dead child — gets no `agent_settled`,
    /// so the runner has to be told directly or the chain hangs forever.
    #[test]
    fn a_send_that_fails_stops_the_chain() {
        let mut r = run(&[("a", None), ("b", None)], RunMode::Automatic);
        r.start();
        match r.fail("not connected to Pi") {
            Advance::Failed { step, reason } => {
                assert_eq!(step, 0);
                assert_eq!(reason, "not connected to Pi");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    /// A late `agent_settled` — a detached run, a stale abort — must not move
    /// a chain that is already over.
    #[test]
    fn a_settle_after_the_end_changes_nothing() {
        let mut r = run(&[("a", None)], RunMode::Automatic);
        r.start();
        r.on_settled(false);
        assert_eq!(*r.status(), Status::Finished);
        assert_eq!(r.on_settled(false), Advance::Finished);
        assert_eq!(*r.status(), Status::Finished, "status must not change");
    }

    #[test]
    fn stopping_ends_the_run() {
        let mut r = run(&[("a", None), ("b", None)], RunMode::Automatic);
        r.start();
        r.stop();
        assert_eq!(*r.status(), Status::Stopped);
        assert!(!r.is_active());
        assert_eq!(r.on_settled(false), Advance::Finished, "no step may follow");
    }

    #[test]
    fn an_empty_chain_finishes_rather_than_hanging() {
        let mut r = run(&[], RunMode::Automatic);
        assert_eq!(r.start(), Advance::Finished);
    }

    #[test]
    fn the_progress_label_counts_from_one() {
        let mut r = run(&[("a", None), ("b", None)], RunMode::Automatic);
        r.start();
        assert_eq!(r.progress_label(), "Build a game \u{2014} step 1 of 2");
        r.on_settled(false);
        assert_eq!(r.progress_label(), "Build a game \u{2014} step 2 of 2");
    }

    #[test]
    fn a_resolvable_chain_reports_nothing_missing() {
        let c = chain(&[("a", Some("x/y")), ("b", None)], RunMode::Automatic);
        let available = vec!["x/y".to_string()];
        assert!(unresolvable_models(&c, &available).is_empty());
    }

    /// Named by step, not only by model: the same model can appear in
    /// several steps, and "which step is wrong" is the question.
    #[test]
    fn a_missing_model_is_named_with_its_step() {
        let c = chain(
            &[("a", Some("gone/model")), ("b", Some("x/y"))],
            RunMode::Automatic,
        );
        let available = vec!["x/y".to_string()];
        let missing = unresolvable_models(&c, &available);
        assert_eq!(missing, vec![(1, "gone/model")]);
        assert_eq!(
            unresolvable_message(&missing),
            "Step 1 needs gone/model, which is not available"
        );
    }

    #[test]
    fn several_missing_models_are_listed_together() {
        let c = chain(
            &[("a", Some("gone/one")), ("b", Some("gone/two"))],
            RunMode::Automatic,
        );
        let missing = unresolvable_models(&c, &[]);
        assert_eq!(
            unresolvable_message(&missing),
            "These steps name models that are not available: step 1 (gone/one), step 2 (gone/two)"
        );
    }

    #[test]
    fn no_missing_models_produces_no_message() {
        assert!(unresolvable_message(&[]).is_empty());
    }
}
