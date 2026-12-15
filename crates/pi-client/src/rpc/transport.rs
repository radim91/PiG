//! Child-process transport: spawn `pi --mode rpc`, pump stdio, correlate
//! responses to commands by id.
//!
//! Design constraints from AGENTS.md:
//! - Lives entirely inside the tokio runtime; no `glib`/GTK types appear here.
//! - Stdout is read continuously by a dedicated task — stalling the reader
//!   stalls Pi (backpressure).
//! - Responses are matched by `id`, never by arrival order.
//! - Stderr is diagnostics only and is forwarded to `tracing`, never parsed as
//!   protocol.
//! - Child exit is surfaced, never silently swallowed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command as TokioCommand};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tracing::{debug, error, warn};

use super::command::{Command, Response};
use super::extension_ui::{ExtensionUiRequest, ExtensionUiResponse};
use super::framing::{encode_record, JsonlDecoder};
use super::{decode_inbound, Event, Inbound, OutboundCommand, OutboundExtensionUiResponse};

/// Size of the chunk buffer used when reading stdout.
const READ_CHUNK: usize = 16 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("failed to spawn `{command}`: {source}")]
    Spawn {
        command: String,
        #[source]
        source: std::io::Error,
    },
    #[error("pi process is not running")]
    NotRunning,
    #[error("i/o error writing to pi: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to encode command: {0}")]
    Encode(#[from] serde_json::Error),
    #[error("pi exited before answering command `{command}` (id {id})")]
    Disconnected { command: String, id: String },
    #[error("pi reported failure for `{command}`: {message}")]
    Command { command: String, message: String },
}

/// Something read off the child's stdout (or the child's own death), handed to
/// the consumer. Plain owned values only — safe to forward across a channel to
/// the GTK thread.
#[derive(Debug, Clone, PartialEq)]
pub enum TransportEvent {
    /// A session event.
    Event(Event),
    /// An extension requested user interaction.
    ExtensionUi(ExtensionUiRequest),
    /// A valid JSON record this build does not understand.
    Unparsed(serde_json::Value),
    /// A stdout record that was not valid JSON at all.
    MalformedRecord { raw: String, error: String },
    /// A diagnostics line from stderr (never protocol data).
    Stderr(String),
    /// The child exited. Terminal: no further events follow.
    Exited {
        code: Option<i32>,
        /// Trailing stdout bytes that were never terminated by a newline.
        truncated_tail: Option<String>,
    },
}

/// How to launch the `pi` child process.
#[derive(Debug, Clone)]
pub struct SpawnConfig {
    /// Path or bare name of the pi binary; resolved via `PATH` when bare.
    pub binary: String,
    /// Working directory of the child — the project directory.
    pub cwd: PathBuf,
    /// Extra args appended after the mandatory `--mode rpc`.
    pub extra_args: Vec<String>,
    /// Extension files to load with `-e <path>` (PiG's bundled permission
    /// extension goes here).
    pub extensions: Vec<PathBuf>,
    /// Prefix argv, e.g. `["flatpak-spawn", "--host", "--"]` inside a sandbox.
    pub argv_prefix: Vec<String>,
    /// Environment variables to set on the child.
    pub env: Vec<(String, String)>,
}

impl SpawnConfig {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            binary: "pi".to_string(),
            cwd: cwd.into(),
            extra_args: Vec::new(),
            extensions: Vec::new(),
            argv_prefix: Vec::new(),
            env: Vec::new(),
        }
    }

    pub fn with_binary(mut self, binary: impl Into<String>) -> Self {
        self.binary = binary.into();
        self
    }

    pub fn with_extension(mut self, path: impl Into<PathBuf>) -> Self {
        self.extensions.push(path.into());
        self
    }

    pub fn with_argv_prefix(mut self, prefix: Vec<String>) -> Self {
        self.argv_prefix = prefix;
        self
    }

    pub fn with_arg(mut self, arg: impl Into<String>) -> Self {
        self.extra_args.push(arg.into());
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Full argv, prefix included. First element is the program to exec.
    ///
    /// Inside a Flatpak the environment has to travel as `--env=` arguments to
    /// `flatpak-spawn`, not as the child's environment. **Measured:** a
    /// variable exported in the sandbox and read back with
    /// `flatpak-spawn --host -- sh -c 'echo $VAR'` comes out empty — the
    /// portal starts the host process with its own environment, and
    /// `Command::env` only ever reached `flatpak-spawn` itself. That silently
    /// dropped `PIG_POLICY_FILE`, so the permission extension found no policy
    /// and fell back to asking: the approval mode in the composer appeared to
    /// do nothing in the Flatpak build.
    pub fn argv(&self) -> Vec<String> {
        let mut argv = self.argv_prefix.clone();
        if let Some(separator) = argv.iter().position(|a| a == "--") {
            // Before the `--`, which is where flatpak-spawn's own options end.
            for (i, (k, v)) in self.env.iter().enumerate() {
                argv.insert(separator + i, format!("--env={k}={v}"));
            }
        }
        argv.push(self.binary.clone());
        argv.push("--mode".into());
        argv.push("rpc".into());
        for ext in &self.extensions {
            argv.push("-e".into());
            argv.push(ext.display().to_string());
        }
        argv.extend(self.extra_args.iter().cloned());
        argv
    }

    /// Human-readable command line, for error messages that must name exactly
    /// what was attempted.
    pub fn display_command(&self) -> String {
        self.argv().join(" ")
    }
}

type PendingMap = Arc<Mutex<HashMap<String, oneshot::Sender<Response>>>>;

/// A live `pi --mode rpc` child process.
#[derive(Debug)]
pub struct Transport {
    /// Held behind its own lock so a command can be written while another is
    /// still awaiting its response.
    ///
    /// Responses are correlated by id through `pending` and awaited on a
    /// oneshot, so nothing about the protocol requires one-command-at-a-time.
    /// Taking `&mut self` for a request did impose exactly that, and it made
    /// `abort_bash` unreachable: the caller holding the transport was the
    /// long-running `bash` it was meant to interrupt. Only the stdin write is
    /// actually exclusive, and only for its own duration.
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    /// Behind the same kind of lock as `stdin`, so shutdown and kill need only
    /// a shared borrow and the whole transport can be held in an `Arc` without
    /// an outer mutex serializing unrelated commands.
    child: AsyncMutex<Option<Child>>,
    pending: PendingMap,
    next_id: AtomicU64,
    reader: Option<JoinHandle<()>>,
    stderr_reader: Option<JoinHandle<()>>,
    command_label: String,
}

impl Transport {
    /// Spawn the child and start pumping its stdio.
    ///
    /// The returned receiver yields every non-response record plus a terminal
    /// [`TransportEvent::Exited`]. Responses are routed to their waiting caller
    /// instead of appearing on this channel.
    pub async fn spawn(
        config: &SpawnConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<TransportEvent>), TransportError> {
        Self::spawn_argv(config.argv(), config).await
    }

    /// Spawn an explicit argv with `config`'s cwd/env. Used by `spawn`, and by
    /// tests that stand in a scripted child for the real `pi` binary.
    async fn spawn_argv(
        argv: Vec<String>,
        config: &SpawnConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<TransportEvent>), TransportError> {
        let (program, args) = argv
            .split_first()
            .expect("argv always contains at least the binary");

        let mut cmd = TokioCommand::new(program);
        cmd.args(args)
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|source| TransportError::Spawn {
            command: config.display_command(),
            source,
        })?;

        let stdin = child.stdin.take().expect("stdin piped");
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");

        let (tx, rx) = mpsc::unbounded_channel();
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));

        let reader = tokio::spawn(read_stdout(stdout, tx.clone(), Arc::clone(&pending)));
        let stderr_reader = tokio::spawn(read_stderr(stderr, tx));

        Ok((
            Self {
                stdin: Arc::new(AsyncMutex::new(Some(stdin))),
                child: AsyncMutex::new(Some(child)),
                pending,
                next_id: AtomicU64::new(1),
                reader: Some(reader),
                stderr_reader: Some(stderr_reader),
                command_label: config.display_command(),
            },
            rx,
        ))
    }

    /// The command line this transport was spawned with.
    pub fn command_label(&self) -> &str {
        &self.command_label
    }

    fn alloc_id(&self) -> String {
        format!("pig-{}", self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    /// Send a command and await its correlated response.
    ///
    /// Resolves as soon as Pi answers; for `prompt` that means *accepted*, not
    /// finished — the caller must watch events for completion.
    pub async fn request(&self, command: &Command) -> Result<Response, TransportError> {
        let id = self.alloc_id();
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .expect("pending map poisoned")
            .insert(id.clone(), tx);

        let bytes = encode_record(&OutboundCommand { id: &id, command })?;

        if let Err(err) = self.write_all(&bytes).await {
            self.pending
                .lock()
                .expect("pending map poisoned")
                .remove(&id);
            // A write that fails because the pipe is gone *is* a
            // disconnection, and callers branch on `Disconnected`. Reporting
            // it as a raw I/O error made one event look like two different
            // failures depending on which side lost the race: a child that
            // exits before the write gives `BrokenPipe`, one that exits after
            // it gives `Disconnected`. That is also why the test for this
            // failed intermittently rather than never.
            if matches!(
                &err,
                TransportError::Io(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::NotConnected
                    )
            ) {
                return Err(TransportError::Disconnected {
                    command: command.type_name().to_string(),
                    id,
                });
            }
            return Err(err);
        }

        rx.await.map_err(|_| TransportError::Disconnected {
            command: command.type_name().to_string(),
            id,
        })
    }

    /// Send a command and unwrap its `data`, turning `success: false` into an
    /// error so callers never mistake a failed command for a successful one.
    pub async fn call(&self, command: &Command) -> Result<serde_json::Value, TransportError> {
        let response = self.request(command).await?;
        response
            .into_result()
            .map_err(|message| TransportError::Command {
                command: command.type_name().to_string(),
                message,
            })
    }

    /// Answer a blocking extension dialog. Produces no response record.
    pub async fn send_extension_ui_response(
        &self,
        response: &ExtensionUiResponse,
    ) -> Result<(), TransportError> {
        let bytes = encode_record(&OutboundExtensionUiResponse::new(response))?;
        self.write_all(&bytes).await
    }

    async fn write_all(&self, bytes: &[u8]) -> Result<(), TransportError> {
        let mut guard = self.stdin.lock().await;
        let stdin = guard.as_mut().ok_or(TransportError::NotRunning)?;
        stdin.write_all(bytes).await?;
        stdin.flush().await?;
        Ok(())
    }

    /// Request an orderly shutdown by closing stdin, then wait for exit.
    ///
    /// Pi disposes its runtime and finishes pending work before exiting, so the
    /// caller must allow time; `kill` is the escalation path.
    pub async fn shutdown(&self) -> Result<Option<i32>, TransportError> {
        drop(self.stdin.lock().await.take());
        let mut guard = self.child.lock().await;
        let Some(child) = guard.as_mut() else {
            return Ok(None);
        };
        let status = child.wait().await?;
        *guard = None;
        Ok(status.code())
    }

    /// Force-kill the child. Used when an orderly shutdown times out.
    pub async fn kill(&self) -> Result<(), TransportError> {
        drop(self.stdin.lock().await.take());
        let mut guard = self.child.lock().await;
        if let Some(child) = guard.as_mut() {
            child.kill().await?;
            *guard = None;
        }
        Ok(())
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        // kill_on_drop handles the process; just stop the pumps.
        if let Some(h) = self.reader.take() {
            h.abort();
        }
        if let Some(h) = self.stderr_reader.take() {
            h.abort();
        }
    }
}

/// Continuously drain stdout, framing records and routing them.
async fn read_stdout(
    mut stdout: tokio::process::ChildStdout,
    tx: mpsc::UnboundedSender<TransportEvent>,
    pending: PendingMap,
) {
    let mut decoder = JsonlDecoder::new();
    let mut chunk = vec![0u8; READ_CHUNK];

    'read: loop {
        let n = match stdout.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => {
                error!(error = %err, "error reading pi stdout");
                break;
            }
        };
        decoder.push(&chunk[..n]);

        loop {
            match decoder.next_record() {
                Ok(Some(raw)) => {
                    if !dispatch_record(&raw, &tx, &pending) {
                        // The event consumer is gone. Stop reading, but fall
                        // through to the cleanup below rather than returning:
                        // a bare `return` here leaves every in-flight request
                        // waiting on a oneshot that is never resolved and
                        // never dropped, so callers hang forever instead of
                        // seeing `Disconnected`.
                        warn!("event consumer dropped; stopping stdout reader");
                        break 'read;
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    error!(error = %err, "framing error on pi stdout");
                    let _ = tx.send(TransportEvent::MalformedRecord {
                        raw: String::new(),
                        error: err.to_string(),
                    });
                    break;
                }
            }
        }
    }

    let tail = decoder.take_remainder();
    let truncated_tail = if tail.is_empty() {
        None
    } else {
        warn!(
            bytes = tail.len(),
            "pi stdout ended mid-record; discarding truncated tail"
        );
        Some(String::from_utf8_lossy(&tail).into_owned())
    };

    // Fail every in-flight request: their senders drop, so awaiting callers get
    // `Disconnected` rather than hanging forever.
    pending.lock().expect("pending map poisoned").clear();

    let _ = tx.send(TransportEvent::Exited {
        code: None,
        truncated_tail,
    });
}

/// Route one decoded record. Returns `false` when the consumer is gone.
fn dispatch_record(
    raw: &str,
    tx: &mpsc::UnboundedSender<TransportEvent>,
    pending: &PendingMap,
) -> bool {
    match decode_inbound(raw) {
        Ok(Inbound::Response(response)) => {
            match response.id.clone() {
                Some(id) => {
                    let waiter = pending.lock().expect("pending map poisoned").remove(&id);
                    match waiter {
                        Some(sender) => {
                            let _ = sender.send(response);
                        }
                        None => {
                            // No waiter: either a late response after timeout, or a
                            // parse-error response that carries no id we issued.
                            warn!(
                                id = %id,
                                command = %response.command,
                                "response with no matching pending command"
                            );
                        }
                    }
                }
                None => {
                    // Malformed-input responses arrive without an id.
                    warn!(
                        command = %response.command,
                        error = response.error.as_deref().unwrap_or(""),
                        "response without id"
                    );
                    let _ = tx.send(TransportEvent::Unparsed(
                        serde_json::to_value(&response).unwrap_or(serde_json::Value::Null),
                    ));
                }
            }
            true
        }
        Ok(Inbound::Event(event)) => {
            debug!(event = event.type_name(), "pi event");
            tx.send(TransportEvent::Event(event)).is_ok()
        }
        Ok(Inbound::ExtensionUi(request)) => tx.send(TransportEvent::ExtensionUi(request)).is_ok(),
        Ok(Inbound::Unparsed(value)) => {
            warn!(record = %value, "unrecognized pi record");
            tx.send(TransportEvent::Unparsed(value)).is_ok()
        }
        Err(err) => {
            error!(error = %err, "malformed record on pi stdout");
            tx.send(TransportEvent::MalformedRecord {
                raw: raw.to_string(),
                error: err.to_string(),
            })
            .is_ok()
        }
    }
}

/// Forward stderr to tracing and to the consumer. Never parsed as protocol.
async fn read_stderr(
    stderr: tokio::process::ChildStderr,
    tx: mpsc::UnboundedSender<TransportEvent>,
) {
    let mut lines = BufReader::new(stderr).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                debug!(target: "pi::stderr", "{line}");
                if tx.send(TransportEvent::Stderr(line)).is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(err) => {
                warn!(error = %err, "error reading pi stderr");
                break;
            }
        }
    }
}

/// True when this build is running inside a Flatpak sandbox.
///
/// `/.flatpak-info` is the standard detection file Flatpak creates inside the
/// sandbox. Checked once and cached by callers; `pi` runs on the host via
/// `flatpak-spawn --host --`.
pub fn in_flatpak_sandbox() -> bool {
    // `PIG_FORCE_FLATPAK` exists so the sandbox code path can be exercised
    // outside a sandbox: `/.flatpak-info` cannot be created on a normal
    // system, which would otherwise leave the Flatpak branch — host spawning
    // and extension staging — untested until a real build.
    match std::env::var_os("PIG_FORCE_FLATPAK") {
        Some(v) if v == "1" => return true,
        Some(v) if v == "0" => return false,
        _ => {}
    }
    Path::new("/.flatpak-info").exists()
}

/// The argv prefix needed to reach the host, empty outside a sandbox.
pub fn host_argv_prefix() -> Vec<String> {
    if in_flatpak_sandbox() {
        vec!["flatpak-spawn".into(), "--host".into(), "--".into()]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_spawn_carries_the_environment_as_arguments() {
        // Measured: `flatpak-spawn --host` does not forward the caller's
        // environment, so `Command::env` sets variables on flatpak-spawn and
        // nowhere else. The child needs them as its own options.
        let cfg = SpawnConfig::new("/tmp/project")
            .with_argv_prefix(vec!["flatpak-spawn".into(), "--host".into(), "--".into()])
            .with_env("PIG_POLICY_FILE", "/state/pig/policies/p1.json")
            .with_env("OTHER", "x");
        let argv = cfg.argv();

        let separator = argv.iter().position(|a| a == "--").expect("separator");
        let env_args: Vec<&String> = argv[..separator]
            .iter()
            .filter(|a| a.starts_with("--env="))
            .collect();
        assert_eq!(
            env_args,
            vec![
                "--env=PIG_POLICY_FILE=/state/pig/policies/p1.json",
                "--env=OTHER=x"
            ]
        );
        // Order is preserved and nothing lands after the separator, where it
        // would be read as an argument to `pi`.
        assert_eq!(argv[separator + 1], "pi");
        assert!(!argv[separator..].iter().any(|a| a.starts_with("--env=")));
    }

    #[test]
    fn outside_a_sandbox_the_environment_stays_in_the_environment() {
        // No prefix, so there is no `--` to insert before: the variables are
        // set on the child directly, as they always were.
        let cfg = SpawnConfig::new("/tmp/project").with_env("PIG_POLICY_FILE", "/x.json");
        assert!(!cfg.argv().iter().any(|a| a.starts_with("--env=")));
        assert_eq!(cfg.argv().first().unwrap(), "pi");
    }

    #[test]
    fn argv_includes_mode_rpc_and_extensions() {
        let cfg = SpawnConfig::new("/tmp/project")
            .with_extension("/opt/pig/ext.ts")
            .with_arg("--no-session");
        assert_eq!(
            cfg.argv(),
            vec![
                "pi",
                "--mode",
                "rpc",
                "-e",
                "/opt/pig/ext.ts",
                "--no-session"
            ]
        );
    }

    /// The override must drive both branches, so the Flatpak path is testable
    /// outside a sandbox. Not run in parallel-safe isolation, hence one test.
    #[test]
    fn sandbox_detection_can_be_forced_for_testing() {
        // SAFETY: single-threaded within this test; no other test reads these.
        unsafe {
            std::env::set_var("PIG_FORCE_FLATPAK", "1");
        }
        assert!(in_flatpak_sandbox());
        assert_eq!(
            host_argv_prefix(),
            vec!["flatpak-spawn", "--host", "--"],
            "inside a sandbox pi must be launched on the host"
        );

        unsafe {
            std::env::set_var("PIG_FORCE_FLATPAK", "0");
        }
        assert!(!in_flatpak_sandbox());
        assert!(host_argv_prefix().is_empty());

        unsafe {
            std::env::remove_var("PIG_FORCE_FLATPAK");
        }
    }

    #[test]
    fn argv_prefix_leads_for_flatpak() {
        let cfg = SpawnConfig::new("/tmp/p").with_argv_prefix(vec![
            "flatpak-spawn".into(),
            "--host".into(),
            "--".into(),
        ]);
        let argv = cfg.argv();
        assert_eq!(&argv[..4], &["flatpak-spawn", "--host", "--", "pi"]);
        assert_eq!(
            cfg.display_command(),
            "flatpak-spawn --host -- pi --mode rpc"
        );
    }

    #[test]
    fn custom_binary_path_is_used() {
        let cfg = SpawnConfig::new("/tmp/p").with_binary("/usr/local/bin/pi");
        assert_eq!(cfg.argv()[0], "/usr/local/bin/pi");
    }

    #[tokio::test]
    async fn spawn_failure_names_the_command() {
        let cfg = SpawnConfig::new("/tmp").with_binary("pig-no-such-binary-xyz");
        let err = Transport::spawn(&cfg).await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("pig-no-such-binary-xyz --mode rpc"), "{msg}");
    }

    /// Run `sh -c <script>` in place of the real `pi` binary, so the framing,
    /// correlation and exit paths can be driven by a scripted child.
    async fn scripted_pi(script: &str) -> (Transport, mpsc::UnboundedReceiver<TransportEvent>) {
        let cfg = SpawnConfig::new(std::env::temp_dir());
        let argv = vec!["sh".to_string(), "-c".to_string(), script.to_string()];
        Transport::spawn_argv(argv, &cfg)
            .await
            .expect("spawn test child")
    }

    /// A dropped event receiver must not strand in-flight requests.
    ///
    /// The reader stops when the consumer is gone, which is correct — but it
    /// has to run the same cleanup as any other exit. Returning early instead
    /// left the pending map populated, so callers awaited a oneshot that was
    /// neither resolved nor dropped and hung indefinitely.
    #[tokio::test]
    async fn dropping_the_event_receiver_disconnects_waiters_instead_of_hanging() {
        // Emits an event (which the dropped receiver refuses), then a response
        // that can therefore never be delivered.
        let script = r#"
            read -r first
            printf '%s\n' "{\"type\":\"agent_start\"}"
            printf '%s\n' "{\"id\":\"pig-1\",\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{}}"
            sleep 5
        "#;
        let (transport, rx) = scripted_pi(script).await;
        drop(rx);

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            transport.call(&Command::GetState),
        )
        .await
        .expect("a request must not hang when the event consumer is gone");

        assert!(
            matches!(result, Err(TransportError::Disconnected { .. })),
            "expected Disconnected, got {result:?}"
        );
    }

    #[tokio::test]
    async fn correlates_responses_by_id_not_order() {
        // Answers two commands in reverse order of arrival.
        let script = r#"
            read -r first
            read -r second
            printf '%s\n' "{\"id\":\"pig-2\",\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{\"n\":2}}"
            printf '%s\n' "{\"id\":\"pig-1\",\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{\"n\":1}}"
            sleep 0.2
        "#;
        let (transport, _rx) = scripted_pi(script).await;

        let first = transport.alloc_id();
        let second = transport.alloc_id();
        assert_eq!(first, "pig-1");
        assert_eq!(second, "pig-2");
        // Reset so the real requests reuse pig-1/pig-2.
        transport.next_id.store(1, Ordering::Relaxed);

        let (tx1, rx1) = oneshot::channel();
        let (tx2, rx2) = oneshot::channel();
        {
            let mut p = transport.pending.lock().unwrap();
            p.insert("pig-1".into(), tx1);
            p.insert("pig-2".into(), tx2);
        }
        transport
            .write_all(b"{\"id\":\"pig-1\",\"type\":\"get_state\"}\n")
            .await
            .unwrap();
        transport
            .write_all(b"{\"id\":\"pig-2\",\"type\":\"get_state\"}\n")
            .await
            .unwrap();

        let r1 = rx1.await.unwrap();
        let r2 = rx2.await.unwrap();
        assert_eq!(r1.data.unwrap()["n"], 1);
        assert_eq!(r2.data.unwrap()["n"], 2);
    }

    #[tokio::test]
    async fn events_reach_the_consumer_and_exit_is_reported() {
        let script = r#"
            printf '%s\n' '{"type":"agent_start"}'
            printf '%s\n' '{"type":"agent_settled","aborted":false}'
        "#;
        let (_transport, mut rx) = scripted_pi(script).await;

        let mut seen = Vec::new();
        while let Some(ev) = rx.recv().await {
            match ev {
                TransportEvent::Event(e) => seen.push(e.type_name().to_string()),
                TransportEvent::Exited { .. } => break,
                _ => {}
            }
        }
        assert_eq!(seen, vec!["agent_start", "agent_settled"]);
    }

    #[tokio::test]
    async fn pending_request_errors_when_child_exits() {
        // Child exits immediately without answering.
        let (transport, _rx) = scripted_pi("exit 0").await;
        let err = transport
            .request(&Command::GetState)
            .await
            .expect_err("must not hang");
        assert!(
            matches!(err, TransportError::Disconnected { .. }),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn failed_command_response_becomes_error() {
        let script = r#"
            read -r line
            printf '%s\n' '{"id":"pig-1","type":"response","command":"set_model","success":false,"error":"Model not found"}'
            sleep 0.2
        "#;
        let (transport, _rx) = scripted_pi(script).await;
        let err = transport
            .call(&Command::SetModel {
                provider: "x".into(),
                model_id: "y".into(),
            })
            .await
            .unwrap_err();
        match err {
            TransportError::Command { command, message } => {
                assert_eq!(command, "set_model");
                assert_eq!(message, "Model not found");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn stderr_is_forwarded_not_parsed() {
        let script = r#"
            printf '%s\n' 'some diagnostic' >&2
            printf '%s\n' '{"type":"agent_settled","aborted":false}'
        "#;
        let (_transport, mut rx) = scripted_pi(script).await;
        let mut stderr_lines = Vec::new();
        while let Some(ev) = rx.recv().await {
            match ev {
                TransportEvent::Stderr(line) => stderr_lines.push(line),
                // `Exited` can overtake a stderr line that is already
                // queued: they come from two readers, and under a loaded
                // machine the exit wins. Drain what is left rather than
                // asserting on a race — measured as an intermittent failure
                // of this test under `cargo test --workspace`.
                TransportEvent::Exited { .. } => {
                    while let Ok(ev) = rx.try_recv() {
                        if let TransportEvent::Stderr(line) = ev {
                            stderr_lines.push(line);
                        }
                    }
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(stderr_lines, vec!["some diagnostic"]);
    }

    #[tokio::test]
    async fn truncated_tail_is_reported_on_exit() {
        let (_transport, mut rx) = scripted_pi("printf '{\"type\":\"ag'").await;
        loop {
            match rx.recv().await {
                Some(TransportEvent::Exited { truncated_tail, .. }) => {
                    assert_eq!(truncated_tail.as_deref(), Some("{\"type\":\"ag"));
                    break;
                }
                Some(_) => continue,
                None => panic!("channel closed without Exited"),
            }
        }
    }

    #[tokio::test]
    async fn malformed_record_is_surfaced_not_swallowed() {
        let script = r#"
            printf '%s\n' 'not json at all'
            printf '%s\n' '{"type":"agent_settled","aborted":false}'
        "#;
        let (_transport, mut rx) = scripted_pi(script).await;
        let mut malformed = 0;
        let mut settled = false;
        while let Some(ev) = rx.recv().await {
            match ev {
                TransportEvent::MalformedRecord { raw, .. } => {
                    assert_eq!(raw, "not json at all");
                    malformed += 1;
                }
                TransportEvent::Event(e) if e.is_settled() => settled = true,
                TransportEvent::Exited { .. } => break,
                _ => {}
            }
        }
        assert_eq!(malformed, 1);
        assert!(settled, "stream must continue after a malformed record");
    }
}
