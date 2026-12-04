//! What the bridge serves: a snapshot of a session, and a feed of changes.
//!
//! Read-only by construction. There is no command channel here at all, so
//! "the phone can only watch" is a property of the type, not a rule someone
//! has to remember to enforce at each endpoint.

use serde::Serialize;
use std::collections::VecDeque;
use tokio::sync::broadcast;

/// How many recent events a late-joining phone replays.
///
/// A phone that unlocks mid-run should see how the run got here, not just
/// its tail. Bounded because this is held in memory for the life of the
/// bridge.
const REPLAY_BUFFER: usize = 500;

/// Capacity of the live broadcast channel.
///
/// A phone that stalls past this misses events and is told so, rather than
/// silently receiving a transcript with holes in it.
const BROADCAST_CAPACITY: usize = 256;

/// One thing that happened, as the phone sees it.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Update {
    /// A chunk of assistant text.
    Delta { text: String },
    /// A finished message, replacing what the deltas accumulated.
    Message { role: String, text: String },
    /// A tool call started.
    Tool { name: String, summary: String },
    /// Run state changed.
    Running { running: bool },
    /// Which chat is being mirrored.
    Chat { project: String, title: String },
    /// The bridge dropped events because this client fell behind.
    ///
    /// Said out loud: a transcript missing pieces without saying so is worse
    /// than one that admits the gap.
    Lagged { skipped: u64 },
}

/// The live state of one mirrored session.
#[derive(Debug)]
pub struct Mirror {
    sender: broadcast::Sender<Update>,
    /// Recent updates, for a phone that connects mid-run.
    history: std::sync::Mutex<VecDeque<Update>>,
}

impl Default for Mirror {
    fn default() -> Self {
        Self::new()
    }
}

impl Mirror {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            sender,
            history: std::sync::Mutex::new(VecDeque::new()),
        }
    }

    /// Publish an update to every connected phone.
    pub fn publish(&self, update: Update) {
        if let Ok(mut history) = self.history.lock() {
            if history.len() == REPLAY_BUFFER {
                history.pop_front();
            }
            history.push_back(update.clone());
        }
        // An error means nobody is listening, which is the normal case while
        // no phone is connected and not worth reporting.
        let _ = self.sender.send(update);
    }

    /// What a phone connecting right now should be shown first.
    pub fn snapshot(&self) -> Vec<Update> {
        self.history
            .lock()
            .map(|h| h.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Subscribe to updates from this point on.
    pub fn subscribe(&self) -> broadcast::Receiver<Update> {
        self.sender.subscribe()
    }

    /// Forget the mirrored transcript.
    ///
    /// Called when the watched chat changes: replaying another chat's
    /// history into a phone that just switched would read as the current
    /// conversation.
    pub fn reset(&self) {
        if let Ok(mut history) = self.history.lock() {
            history.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta(text: &str) -> Update {
        Update::Delta { text: text.into() }
    }

    #[test]
    fn a_late_joiner_sees_what_it_missed() {
        let mirror = Mirror::new();
        mirror.publish(delta("one"));
        mirror.publish(delta("two"));

        let seen = mirror.snapshot();
        assert_eq!(seen.len(), 2);
        assert!(matches!(&seen[0], Update::Delta { text } if text == "one"));
    }

    #[test]
    fn history_is_bounded() {
        // Held for the life of the bridge, so an all-day run must not grow
        // without limit.
        let mirror = Mirror::new();
        for i in 0..(REPLAY_BUFFER + 100) {
            mirror.publish(delta(&i.to_string()));
        }
        assert_eq!(mirror.snapshot().len(), REPLAY_BUFFER);
        // The oldest are the ones dropped.
        let first = mirror.snapshot().remove(0);
        assert!(matches!(first, Update::Delta { text } if text == "100"));
    }

    #[test]
    fn switching_chats_clears_the_mirror() {
        // Otherwise the phone replays the previous chat as if it were this
        // one.
        let mirror = Mirror::new();
        mirror.publish(delta("old chat"));
        mirror.reset();
        assert!(mirror.snapshot().is_empty());
    }

    #[tokio::test]
    async fn a_subscriber_receives_live_updates() {
        let mirror = Mirror::new();
        let mut rx = mirror.subscribe();
        mirror.publish(delta("live"));
        let got = rx.recv().await.unwrap();
        assert!(matches!(got, Update::Delta { text } if text == "live"));
    }

    #[tokio::test]
    async fn a_subscriber_only_gets_what_follows_it() {
        // Backfill is the snapshot's job; mixing the two would duplicate
        // everything a phone sees on connect.
        let mirror = Mirror::new();
        mirror.publish(delta("before"));
        let mut rx = mirror.subscribe();
        mirror.publish(delta("after"));
        let got = rx.recv().await.unwrap();
        assert!(matches!(got, Update::Delta { text } if text == "after"));
    }

    #[test]
    fn publishing_with_nobody_listening_is_fine() {
        // The normal state: the bridge runs with no phone connected.
        let mirror = Mirror::new();
        mirror.publish(delta("nobody there"));
        assert_eq!(mirror.snapshot().len(), 1);
    }

    #[test]
    fn updates_serialize_with_a_discriminator() {
        // The phone switches on `kind`; without it every update looks alike.
        let json = serde_json::to_string(&delta("hi")).unwrap();
        assert!(json.contains(r#""kind":"delta""#), "{json}");
        let json = serde_json::to_string(&Update::Running { running: true }).unwrap();
        assert!(json.contains(r#""kind":"running""#), "{json}");
    }
}
