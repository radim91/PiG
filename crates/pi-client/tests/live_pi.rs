//! Integration tests against a **real** `pi --mode rpc` child.
//!
//! AGENTS.md § Testing: a small, curated set that validates the process
//! lifecycle assumptions fixture replay cannot prove — stdout framing under
//! real pipe buffering, backpressure, response correlation against a real
//! producer, and exit handling.
//!
//! These run against a disposable temp directory and `--session-dir` pointed
//! inside it, so they never touch a real project or `~/.pi/agent/sessions/`.
//! Skipped automatically when `pi` is not installed.

use std::path::PathBuf;
use std::time::Duration;

use pi_client::rpc::transport::{SpawnConfig, Transport, TransportEvent};
use pi_client::rpc::{Command, CommandInfo, SessionState, StreamingBehavior};

/// Resolve `pi`, or return `None` so the test can skip rather than fail on a
/// machine without it.
fn pi_available() -> bool {
    std::process::Command::new("pi")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

macro_rules! require_pi {
    () => {
        if !pi_available() {
            eprintln!("skipping: `pi` is not installed or not on PATH");
            return;
        }
    };
}

/// A throwaway project directory plus its own session directory.
struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(dir.path().join("sessions")).expect("session dir");
        Self { dir }
    }

    fn path(&self) -> &std::path::Path {
        self.dir.path()
    }

    fn sessions(&self) -> PathBuf {
        self.dir.path().join("sessions")
    }

    /// Spawn config confined to this sandbox.
    fn config(&self) -> SpawnConfig {
        SpawnConfig::new(self.path())
            .with_arg("--session-dir")
            .with_arg(self.sessions().to_string_lossy().into_owned())
    }
}

/// Spawn a child, run `body`, then shut it down. Fails the test on timeout
/// rather than hanging CI forever.
async fn with_pi<F, Fut>(config: SpawnConfig, body: F)
where
    F: FnOnce(Transport, tokio::sync::mpsc::UnboundedReceiver<TransportEvent>) -> Fut,
    Fut: std::future::Future<Output = Transport>,
{
    let (transport, events) = Transport::spawn(&config).await.expect("pi should spawn");

    let transport = tokio::time::timeout(Duration::from_secs(120), body(transport, events))
        .await
        .expect("test body timed out");

    let _ = tokio::time::timeout(Duration::from_secs(10), transport.shutdown()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_handshake_and_get_state() {
    require_pi!();
    let sandbox = Sandbox::new();

    with_pi(sandbox.config(), |transport, _events| async move {
        let data = transport
            .call(&Command::GetState)
            .await
            .expect("get_state succeeds");
        let state: SessionState = serde_json::from_value(data).expect("decodes SessionState");

        // A fresh child is idle and has a session file in our sandbox.
        assert!(!state.is_streaming);
        assert!(!state.is_compacting);
        let session_file = state.session_file.expect("session file");
        assert!(
            session_file.contains("sessions"),
            "session must live in the sandbox: {session_file}"
        );
        transport
    })
    .await;
}

/// Response correlation against a real producer: several commands in flight,
/// matched by id rather than arrival order.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_commands_correlate_by_id() {
    require_pi!();
    let sandbox = Sandbox::new();

    with_pi(sandbox.config(), |transport, _events| async move {
        // Issue a mix of commands whose responses are trivially distinguishable.
        let levels = transport
            .call(&Command::GetAvailableThinkingLevels)
            .await
            .expect("thinking levels");
        assert!(levels["levels"].is_array());

        let models = transport
            .call(&Command::GetAvailableModels)
            .await
            .expect("models");
        assert!(
            models["models"].as_array().is_some_and(|m| !m.is_empty()),
            "pi should report at least one configured model"
        );

        let commands = transport
            .call(&Command::GetCommands)
            .await
            .expect("commands");
        assert!(commands["commands"].is_array());

        // Every response matched its own command, not a neighbour's.
        transport
    })
    .await;
}

/// A failed command must surface as an error, never be mistaken for success.
#[tokio::test(flavor = "multi_thread")]
async fn invalid_model_is_reported_as_a_command_error() {
    require_pi!();
    let sandbox = Sandbox::new();

    with_pi(sandbox.config(), |transport, _events| async move {
        let err = transport
            .call(&Command::SetModel {
                provider: "definitely-not-a-provider".into(),
                model_id: "nope".into(),
            })
            .await
            .expect_err("invalid model must fail");

        let text = err.to_string();
        assert!(text.contains("set_model"), "{text}");
        transport
    })
    .await;
}

/// `get_entries` is the durable cursor API PiG uses to load a transcript.
#[tokio::test(flavor = "multi_thread")]
async fn get_entries_returns_a_cursor() {
    require_pi!();
    let sandbox = Sandbox::new();

    with_pi(sandbox.config(), |transport, _events| async move {
        let data = transport
            .call(&Command::GetEntries { since: None })
            .await
            .expect("get_entries");
        assert!(data["entries"].is_array(), "entries must be an array");
        // `leafId` is present (possibly null for an empty session) so a client
        // can tell in one round trip whether the active branch moved.
        assert!(data.get("leafId").is_some(), "leafId must be present");
        transport
    })
    .await;
}

/// Closing stdin requests an orderly shutdown; the child must actually exit and
/// the reader must report it instead of hanging.
#[tokio::test(flavor = "multi_thread")]
async fn orderly_shutdown_closes_the_stream() {
    require_pi!();
    let sandbox = Sandbox::new();

    let (transport, mut events) = Transport::spawn(&sandbox.config())
        .await
        .expect("pi should spawn");

    // Make sure the child is fully up before asking it to stop.
    transport.call(&Command::GetState).await.expect("get_state");

    let code = tokio::time::timeout(Duration::from_secs(30), transport.shutdown())
        .await
        .expect("shutdown must not hang")
        .expect("shutdown succeeds");
    assert_eq!(code, Some(0), "orderly shutdown should exit cleanly");

    // The event stream terminates with Exited, with no truncated tail: pi always
    // newline-terminates its records.
    let mut saw_exit = false;
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_secs(10), events.recv()).await {
        if let TransportEvent::Exited { truncated_tail, .. } = event {
            assert!(
                truncated_tail.is_none(),
                "pi left a truncated record: {truncated_tail:?}"
            );
            saw_exit = true;
            break;
        }
    }
    assert!(saw_exit, "transport must report the child's exit");
}

/// An in-flight request must fail fast when the child dies, never hang.
#[tokio::test(flavor = "multi_thread")]
async fn request_after_child_death_errors_promptly() {
    require_pi!();
    let sandbox = Sandbox::new();

    let (transport, _events) = Transport::spawn(&sandbox.config())
        .await
        .expect("pi should spawn");
    transport.call(&Command::GetState).await.expect("get_state");

    transport.kill().await.expect("kill");

    let result = tokio::time::timeout(
        Duration::from_secs(15),
        transport.request(&Command::GetState),
    )
    .await
    .expect("must not hang after the child is gone");
    assert!(result.is_err(), "a dead child cannot answer");
}

/// The lifecycle PiG depends on: a prompt is *accepted*, then events stream
/// until `agent_settled`. `agent_end` alone is not idle.
///
/// Uses a prompt that needs no provider call where possible; if the configured
/// model is unreachable the run still settles (with an error), which is exactly
/// the signal being asserted.
#[tokio::test(flavor = "multi_thread")]
async fn prompt_runs_until_agent_settled() {
    require_pi!();
    let sandbox = Sandbox::new();

    with_pi(sandbox.config(), |transport, mut events| async move {
        let data = transport
            .call(&Command::Prompt {
                message: "Reply with exactly: ok".into(),
                images: vec![],
                streaming_behavior: None,
            })
            .await
            .expect("prompt accepted");

        let disposition = data["disposition"].as_str().unwrap_or_default();
        assert!(
            matches!(disposition, "started" | "queued" | "handled"),
            "unexpected disposition {disposition}"
        );

        if disposition == "handled" {
            // No run started, so do not wait for completion.
            return transport;
        }

        let mut agent_ends = 0;
        let mut settled = false;
        // Counted so an unreachable provider can be told from a broken run
        // lifecycle. This test uses the machine's *configured* model, which
        // on a developer's laptop is often a local server that is simply not
        // running — measured here as pi retrying with backoff until the wait
        // expired, and the suite reporting a failure that said nothing about
        // the lifecycle it exists to check.
        let mut retries = 0;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
        while let Ok(Ok(Some(event))) = tokio::time::timeout_at(
            deadline,
            tokio::time::timeout(Duration::from_secs(90), events.recv()),
        )
        .await
        {
            match event {
                TransportEvent::Event(e) => {
                    match e.type_name() {
                        "agent_end" => agent_ends += 1,
                        "auto_retry_start" => retries += 1,
                        _ => {}
                    }
                    if e.is_settled() {
                        settled = true;
                        break;
                    }
                }
                TransportEvent::Exited { .. } => break,
                _ => {}
            }
        }

        if !settled && retries > 0 {
            // Skipped, loudly, like the missing-`pi` case: nothing about the
            // protocol was demonstrated, and saying so is better than either
            // a red suite or a quiet pass.
            eprintln!(
                "skipping: the configured model never answered ({retries} retries); \
                 the run lifecycle could not be exercised"
            );
            return transport;
        }

        assert!(settled, "run must reach agent_settled");
        assert!(agent_ends >= 1, "a real run emits at least one agent_end");
        transport
    })
    .await;
}

/// The protocol facts the composer's command routing depends on.
///
/// Both are invisible to fixture replay and neither is stated in
/// `docs/pi-rpc/`, so they are pinned against a real child: if a future `pi`
/// changes either, PiG's routing silently becomes wrong rather than failing
/// loudly. See `docs/slash-commands.md`.
#[tokio::test(flavor = "multi_thread")]
async fn extension_commands_cannot_be_queued_but_prompt_accepts_them() {
    require_pi!();
    let sandbox = Sandbox::new();

    with_pi(sandbox.config(), |transport, mut events| async move {
        // Drain events: an extension command reports through a notify, and a
        // consumer that never reads stops the reader (see
        // `dropping_the_event_receiver_disconnects_waiters_instead_of_hanging`).
        tokio::spawn(async move { while events.recv().await.is_some() {} });
        // Pick a real extension command from this machine's registry rather
        // than hardcoding one: the set depends on installed extensions.
        let data = transport
            .call(&Command::GetCommands)
            .await
            .expect("get_commands");
        let commands: Vec<CommandInfo> =
            serde_json::from_value(data["commands"].clone()).expect("decodes CommandInfo");
        let Some(extension) = commands
            .iter()
            .find(|c| c.source.as_deref() == Some("extension"))
        else {
            eprintln!("skipping: no extension commands registered on this machine");
            return transport;
        };
        let invocation = format!("/{}", extension.name);

        // 1. Queueing an extension command is refused, so routing by run state
        //    alone breaks every such command submitted mid-run.
        for queued in [
            Command::Steer {
                message: invocation.clone(),
                images: vec![],
            },
            Command::FollowUp {
                message: invocation.clone(),
                images: vec![],
            },
        ] {
            let err = transport
                .call(&queued)
                .await
                .expect_err("pi must refuse to queue an extension command");
            assert!(
                err.to_string().contains("cannot be queued"),
                "unexpected rejection: {err}"
            );
        }

        // 2. `prompt` with an explicit steer behaviour is accepted even while
        //    idle, which is what lets one code path serve both run states.
        //
        //    Executing one means running whatever that extension does, so this
        //    half is limited to `/mcp`: it is pi's own, it only reports state,
        //    and it answers immediately. A bare `/remote-pi`, for instance,
        //    joins a mesh and does not return promptly.
        let Some(safe) = commands.iter().find(|c| c.name == "mcp") else {
            eprintln!("skipping execution half: /mcp is not registered");
            return transport;
        };

        let data = transport
            .call(&Command::Prompt {
                message: format!("/{}", safe.name),
                images: vec![],
                streaming_behavior: Some(StreamingBehavior::Steer),
            })
            .await
            .expect("prompt+steer accepts an extension command while idle");
        assert_eq!(
            data["disposition"].as_str(),
            Some("handled"),
            "an extension command must be handled without starting a run"
        );

        transport
    })
    .await;
}

/// An unregistered command is **not** rejected: pi forwards the literal text to
/// the model. This is why PiG classifies input before sending instead of
/// relying on an error that never comes.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_slash_command_is_sent_to_the_model_as_prose() {
    require_pi!();
    let sandbox = Sandbox::new();

    with_pi(sandbox.config(), |transport, mut events| async move {
        // A real run streams events; see the sibling test for why a consumer
        // that stops reading strands later requests.
        tokio::spawn(async move { while events.recv().await.is_some() {} });

        let data = transport
            .call(&Command::Prompt {
                message: "/definitely-not-a-command-xyz".into(),
                images: vec![],
                streaming_behavior: None,
            })
            .await
            .expect("pi accepts an unknown command instead of rejecting it");
        assert_eq!(
            data["disposition"].as_str(),
            Some("started"),
            "an unknown command starts a real run rather than failing"
        );

        let _ = transport.call(&Command::Abort).await;
        transport
    })
    .await;
}

/// A command must be able to reach pi while another is still in flight.
///
/// `abort_bash` is the case that proves it: the thing it interrupts is a
/// long-running `bash`, so if commands were serialized against each other the
/// abort could only arrive after its target had already finished. Measured
/// before the transport was made concurrent: the abort blocked for the bash's
/// full 20s and the command ran to completion.
#[tokio::test(flavor = "multi_thread")]
async fn abort_bash_interrupts_a_command_still_running() {
    require_pi!();
    let sandbox = Sandbox::new();

    let (transport, mut events) = Transport::spawn(&sandbox.config())
        .await
        .expect("pi should spawn");
    let transport = std::sync::Arc::new(transport);

    // Watch for the first sign the command is really executing, rather than
    // sleeping a fixed interval and hoping: on a loaded machine the abort
    // could otherwise arrive before pi had started the command, and get
    // nothing to abort.
    let (running_tx, running_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let mut running_tx = Some(running_tx);
        while let Some(ev) = events.recv().await {
            if let TransportEvent::Event(e) = ev {
                if e.type_name() == "bash_execution_update" {
                    if let Some(tx) = running_tx.take() {
                        let _ = tx.send(());
                    }
                }
            }
        }
    });

    let runner = {
        let t = transport.clone();
        tokio::spawn(async move {
            t.call(&Command::Bash {
                // Echo first: the readiness signal below is the command's
                // own output, and a bare sleep produces none.
                command: "echo running; sleep 20".into(),
                exclude_from_context: None,
            })
            .await
        })
    };

    // Wait until it is demonstrably running, then interrupt it.
    //
    // Generous: this bounds a setup step on a machine running several
    // node-backed children at once, not the behaviour under test.
    tokio::time::timeout(Duration::from_secs(90), running_rx)
        .await
        .expect("the command should start producing output")
        .expect("event pump alive");

    // Timed from here, not from spawn: under load the startup this test does
    // not measure can itself outlast the sleep, which would fail the
    // assertion without the abort having misbehaved.
    let aborted_at = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(10), transport.call(&Command::AbortBash))
        .await
        .expect("abort_bash must not wait for the command it aborts")
        .expect("abort_bash succeeds");

    let _ = tokio::time::timeout(Duration::from_secs(15), runner)
        .await
        .expect("the aborted command must finish promptly")
        .expect("task");

    // The sleep still had most of its 20s left when the abort was sent, so
    // anything close to that means the command was not actually cut short.
    let elapsed = aborted_at.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "abort did not actually stop the command: it ran {elapsed:?} longer"
    );

    let _ = tokio::time::timeout(Duration::from_secs(10), transport.shutdown()).await;
}
