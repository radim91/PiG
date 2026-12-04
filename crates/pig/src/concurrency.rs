//! Whether a second child may run against the same model.
//!
//! Detaching a busy chat leaves its `pi` child running and starts a
//! replacement, so two children can be live for one project. AGENTS.md
//! accepts that: "several concurrent runs mean several `pi` processes".
//!
//! **Measured, that is not safe for a local single-slot server.** A
//! llama.cpp server with `total_slots: 1` serves one request at a time and
//! evicts the older one — its log says so plainly:
//!
//! ```text
//! slot select: id 0 | selected slot by LRU
//! srv    stop: cancel task, id_task = 23013
//! ```
//!
//! Verified directly against the running server: two concurrent chat
//! completions, the second returned `finish_reason: length` with an **empty**
//! message. From PiG's side that is a run that produced nothing and then
//! settled — indistinguishable from an abort, which is exactly what was
//! reported.

/// Where a model is served from.
///
/// Only the distinction that matters is modelled: a remote API scales with
/// concurrent requests, a local server generally does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// A hosted API. Concurrency is the provider's problem.
    Remote,
    /// A server on this machine, which may have a single slot.
    Local,
}

/// Classify a provider's base URL.
///
/// By host, not by provider name: a provider called `llamacpp-qwen4` is a
/// convention, `127.0.0.1` is a fact.
pub fn backend_of(base_url: Option<&str>) -> Backend {
    let Some(url) = base_url else {
        // No base URL means a built-in provider, which is remote.
        return Backend::Remote;
    };
    let host = url
        .split("//")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("");
    // IPv6 literals are bracketed (`[::1]:8080`), so the port cannot be cut
    // at the first colon — that would leave `[` and classify ::1 as remote.
    let host = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };

    let local = matches!(host, "localhost" | "127.0.0.1" | "::1" | "0.0.0.0")
        || host.ends_with(".local")
        || host.starts_with("192.168.")
        || host.starts_with("10.")
        || host.starts_with("172.");

    if local {
        Backend::Local
    } else {
        Backend::Remote
    }
}

/// What to do with a busy chat the user is leaving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaveBusyChat {
    /// Hand the child over and start a replacement; the run continues.
    Detach,
    /// Let the switch abort the run rather than start a competing child.
    ///
    /// Chosen when a second child would contend for the same single-slot
    /// local server: detaching would not preserve the run, it would corrupt
    /// *both* — the detached one gets evicted and the new one inherits a
    /// server that is still busy.
    AbortAndSay,
}

/// Decide how to leave a chat that is still working.
pub fn on_leaving_busy_chat(backend: Backend, other_local_runs: usize) -> LeaveBusyChat {
    match backend {
        Backend::Remote => LeaveBusyChat::Detach,
        // One local run is the one being left; a second would contend.
        Backend::Local if other_local_runs == 0 => LeaveBusyChat::Detach,
        Backend::Local => LeaveBusyChat::AbortAndSay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_and_lan_hosts_are_local() {
        for url in [
            "http://127.0.0.1:18090/v1",
            "http://localhost:8080/v1",
            "http://192.168.0.5:1234/v1",
            "http://10.0.0.2/v1",
            "http://[::1]:8080/v1",
            "http://workstation.local:5000/v1",
        ] {
            assert_eq!(backend_of(Some(url)), Backend::Local, "{url}");
        }
    }

    #[test]
    fn hosted_apis_are_remote() {
        for url in [
            "https://api.openai.com/v1",
            "https://api.anthropic.com",
            "https://chat.ai.e-infra.cz/api/v1",
        ] {
            assert_eq!(backend_of(Some(url)), Backend::Remote, "{url}");
        }
        // A built-in provider has no base URL at all.
        assert_eq!(backend_of(None), Backend::Remote);
    }

    #[test]
    fn a_remote_model_always_detaches() {
        // Concurrency is the provider's problem, and several runs at once is
        // the whole point of background chats.
        assert_eq!(
            on_leaving_busy_chat(Backend::Remote, 3),
            LeaveBusyChat::Detach
        );
    }

    #[test]
    fn the_first_local_run_may_detach() {
        // Nothing to contend with yet.
        assert_eq!(
            on_leaving_busy_chat(Backend::Local, 0),
            LeaveBusyChat::Detach
        );
    }

    #[test]
    fn a_second_local_run_is_refused_rather_than_detached() {
        // Measured: a single-slot llama.cpp server evicts the older request
        // and answers the newer with an empty message, so detaching would
        // corrupt both runs instead of preserving one.
        assert_eq!(
            on_leaving_busy_chat(Backend::Local, 1),
            LeaveBusyChat::AbortAndSay
        );
        assert_eq!(
            on_leaving_busy_chat(Backend::Local, 5),
            LeaveBusyChat::AbortAndSay
        );
    }

    #[test]
    fn a_malformed_url_is_treated_as_remote() {
        // Guessing "local" would silently disable background runs for a
        // provider whose URL simply failed to parse.
        assert_eq!(backend_of(Some("not a url")), Backend::Remote);
        assert_eq!(backend_of(Some("")), Backend::Remote);
    }
}
