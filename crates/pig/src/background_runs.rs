//! Which chats are running, and which of them own a child of their own.
//!
//! PiG runs one `pi --mode rpc` child per project and switches chats on it
//! with `switch_session`. Measured against pi 1.6.1, that is destructive to
//! work in progress: with `bash: sleep 40` running, both `new_session` and
//! `switch_session` ended it after 4s. Leaving the chat therefore killed it.
//!
//! Also measured: two children in the same project directory get **separate**
//! session files and do not interfere — one started a new session while the
//! other's 40s command ran to completion untouched. So a chat that is busy
//! when the user leaves it can keep its own child and carry on in the
//! background, while the project's main child follows the user.
//!
//! This module is the bookkeeping for that, kept free of GTK and of the host
//! so the rules can be tested on their own.

use std::collections::HashMap;

/// A chat that is running, keyed by its session id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundRun {
    pub project_id: String,
    pub session_id: String,
    /// Host key of the child carrying this run.
    pub host_key: String,
}

/// Running chats across every project.
#[derive(Debug, Default)]
pub struct BackgroundRuns {
    /// Keyed by `session_id`, which is stable across a switch; a chat's path
    /// is not, and its row index certainly is not.
    runs: HashMap<String, BackgroundRun>,
}

/// The host key for a chat detached onto its own child.
///
/// Derived rather than random so the same chat always maps to the same child,
/// and prefixed so it can never collide with a bare project id.
pub fn detached_key(project_id: &str, session_id: &str) -> String {
    format!("{project_id}#{session_id}")
}

impl BackgroundRuns {
    /// Note that `session_id` is running on `host_key`.
    pub fn insert(&mut self, project_id: &str, session_id: &str, host_key: &str) {
        self.runs.insert(
            session_id.to_string(),
            BackgroundRun {
                project_id: project_id.to_string(),
                session_id: session_id.to_string(),
                host_key: host_key.to_string(),
            },
        );
    }

    /// Forget a run, returning the host key it was using.
    pub fn remove(&mut self, session_id: &str) -> Option<String> {
        self.runs.remove(session_id).map(|r| r.host_key)
    }

    pub fn get(&self, session_id: &str) -> Option<&BackgroundRun> {
        self.runs.get(session_id)
    }

    /// The run a detached child is carrying, if this key is one.
    ///
    /// A detached child reports under its own host key rather than the
    /// project's, so incoming messages are matched back to their chat here.
    pub fn by_host_key(&self, host_key: &str) -> Option<&BackgroundRun> {
        self.runs.values().find(|r| r.host_key == host_key)
    }

    pub fn is_running(&self, session_id: &str) -> bool {
        self.runs.contains_key(session_id)
    }

    /// Session ids running in one project.
    pub fn in_project(&self, project_id: &str) -> Vec<&str> {
        let mut ids: Vec<&str> = self
            .runs
            .values()
            .filter(|r| r.project_id == project_id)
            .map(|r| r.session_id.as_str())
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Host keys of every detached child, for shutting them all down.
    /// Projects that currently have a detached run.
    pub fn project_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.runs.values().map(|r| r.project_id.clone()).collect();
        ids.sort();
        ids.dedup();
        ids
    }

    pub fn host_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.runs.values().map(|r| r.host_key.clone()).collect();
        keys.sort();
        keys.dedup();
        keys
    }

    /// Drop every run belonging to a project, returning their host keys.
    pub fn clear_project(&mut self, project_id: &str) -> Vec<String> {
        let ids: Vec<String> = self
            .runs
            .values()
            .filter(|r| r.project_id == project_id)
            .map(|r| r.session_id.clone())
            .collect();
        ids.iter().filter_map(|id| self.remove(id)).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.runs.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_ids_are_unique_and_sorted() {
        // Used to count how many projects hold a local run; a project with
        // two detached chats must not count twice.
        let mut runs = BackgroundRuns::default();
        runs.insert("p2", "s1", "k1");
        runs.insert("p1", "s2", "k2");
        runs.insert("p1", "s3", "k3");
        assert_eq!(runs.project_ids(), vec!["p1", "p2"]);
    }

    #[test]
    fn a_detached_key_is_stable_and_cannot_collide_with_a_project() {
        let k = detached_key("p1", "s1");
        assert_eq!(k, detached_key("p1", "s1"));
        assert_ne!(k, "p1");
        // A project id never contains the separator, so no detached key can
        // be mistaken for one.
        assert!(k.contains('#'));
    }

    #[test]
    fn a_run_is_tracked_by_session_not_by_path() {
        let mut runs = BackgroundRuns::default();
        runs.insert("p1", "s1", &detached_key("p1", "s1"));

        assert!(runs.is_running("s1"));
        assert!(!runs.is_running("s2"));
        assert_eq!(runs.get("s1").unwrap().project_id, "p1");
    }

    #[test]
    fn removing_a_run_yields_its_child_for_shutdown() {
        // The caller has to stop the child it owned; losing the key would
        // leak a pi process for the rest of the session.
        let mut runs = BackgroundRuns::default();
        let key = detached_key("p1", "s1");
        runs.insert("p1", "s1", &key);

        assert_eq!(runs.remove("s1").as_deref(), Some(key.as_str()));
        assert!(!runs.is_running("s1"));
        assert_eq!(runs.remove("s1"), None);
    }

    #[test]
    fn a_detached_child_is_matched_back_to_its_chat() {
        // Its events arrive under the host key, so that is the only handle
        // available when deciding whose run just settled.
        let mut runs = BackgroundRuns::default();
        let key = detached_key("p1", "s1");
        runs.insert("p1", "s1", &key);

        assert_eq!(runs.by_host_key(&key).unwrap().session_id, "s1");
        assert!(runs.by_host_key("p1").is_none());
        assert!(runs.by_host_key("nope").is_none());
    }

    #[test]
    fn runs_are_listed_per_project() {
        let mut runs = BackgroundRuns::default();
        runs.insert("p1", "s1", "k1");
        runs.insert("p1", "s2", "k2");
        runs.insert("p2", "s3", "k3");

        assert_eq!(runs.in_project("p1"), vec!["s1", "s2"]);
        assert_eq!(runs.in_project("p2"), vec!["s3"]);
        assert!(runs.in_project("nope").is_empty());
    }

    #[test]
    fn clearing_a_project_returns_every_child_it_owned() {
        let mut runs = BackgroundRuns::default();
        runs.insert("p1", "s1", "k1");
        runs.insert("p1", "s2", "k2");
        runs.insert("p2", "s3", "k3");

        let mut keys = runs.clear_project("p1");
        keys.sort();
        assert_eq!(keys, vec!["k1", "k2"]);
        // The other project is untouched.
        assert_eq!(runs.in_project("p2"), vec!["s3"]);
    }

    #[test]
    fn host_keys_are_deduplicated() {
        let mut runs = BackgroundRuns::default();
        runs.insert("p1", "s1", "k1");
        runs.insert("p1", "s2", "k1");
        assert_eq!(runs.host_keys(), vec!["k1"]);
    }

    #[test]
    fn reinserting_the_same_chat_replaces_its_entry() {
        // A chat that resumes after finishing must not appear twice.
        let mut runs = BackgroundRuns::default();
        runs.insert("p1", "s1", "k1");
        runs.insert("p1", "s1", "k2");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs.get("s1").unwrap().host_key, "k2");
    }
}
