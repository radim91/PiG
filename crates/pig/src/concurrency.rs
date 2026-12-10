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
}

/// Decide how to leave a chat that is still working.
///
/// **Always detach, whatever the backend.** Leaving a chat is reading, and
/// reading costs the model nothing: the detached child carries on with the
/// request it already has, and the replacement is idle until the user sends
/// something. The earlier rule aborted the run when the model was a
/// single-slot local server, which punished the one action that creates no
/// contention at all — "I only wanted to read the other chat".
///
/// Contention happens at *submission*, not at the switch, so that is where
/// it is now handled: see [`on_submitting`].
pub fn on_leaving_busy_chat(_backend: Backend, _other_local_runs: usize) -> LeaveBusyChat {
    LeaveBusyChat::Detach
}

/// What to do with a message the user has just submitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submit {
    /// Send it to the child now.
    Now,
    /// Hold it until the local server is free.
    ///
    /// A second concurrent request to a single-slot llama.cpp evicts the
    /// first — measured: `selected slot by LRU`, then `cancel task`, and the
    /// newer request answers with an empty message. Waiting costs the user
    /// the time the first run still needs; sending costs them both runs.
    Wait,
}

/// Decide whether a submission can go out now.
///
/// `local_runs_elsewhere` counts runs in flight against a local server that
/// belong to *other* chats — the chat being submitted into cannot contend
/// with itself, because a message sent during its own run is steering, which
/// pi serializes onto the same request.
pub fn on_submitting(backend: Backend, local_runs_elsewhere: usize) -> Submit {
    match backend {
        // Concurrency is the provider's problem.
        Backend::Remote => Submit::Now,
        Backend::Local if local_runs_elsewhere == 0 => Submit::Now,
        Backend::Local => Submit::Wait,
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
    fn leaving_a_chat_never_costs_the_run() {
        // Reading another chat creates no contention: the detached child
        // carries on with the request it already has, and the replacement is
        // idle until something is sent. Aborting here punished the one
        // action that cannot clash.
        for backend in [Backend::Remote, Backend::Local] {
            for others in [0, 1, 5] {
                assert_eq!(
                    on_leaving_busy_chat(backend, others),
                    LeaveBusyChat::Detach,
                    "{backend:?} with {others} other runs"
                );
            }
        }
    }

    #[test]
    fn a_submission_waits_only_for_a_busy_local_server() {
        // Remote: the provider handles concurrency.
        assert_eq!(on_submitting(Backend::Remote, 3), Submit::Now);
        // Local and free.
        assert_eq!(on_submitting(Backend::Local, 0), Submit::Now);
        // Local and busy elsewhere: waiting costs the time the first run
        // still needs, sending costs both runs.
        assert_eq!(on_submitting(Backend::Local, 1), Submit::Wait);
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
    fn a_malformed_url_is_treated_as_remote() {
        // Guessing "local" would silently disable background runs for a
        // provider whose URL simply failed to parse.
        assert_eq!(backend_of(Some("not a url")), Backend::Remote);
        assert_eq!(backend_of(Some("")), Backend::Remote);
    }
}
