//! `tracing` setup: a non-blocking file layer plus a stdout layer for dev runs.
//!
//! The file layer writes to `$XDG_STATE_HOME/pig/pig.log`. Spans carry
//! project/chat/command-id context automatically, which matters because most of
//! the codebase is concurrent tokio tasks, one set per open project.

use std::path::Path;

use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

/// Keeps the non-blocking writer's worker thread alive. Dropping it flushes.
pub struct LogGuard {
    _file: Option<tracing_appender::non_blocking::WorkerGuard>,
}

/// Install the global subscriber.
///
/// `filter` is a `tracing` directive such as `info` or `pig=debug,pi_client=trace`,
/// overridable at runtime with `RUST_LOG`.
pub fn init(log_file: &Path, filter: &str) -> LogGuard {
    let env_filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(filter))
        .unwrap_or_else(|_| EnvFilter::new("info"));

    let stdout_layer = tracing_subscriber::fmt::layer()
        .with_target(true)
        .with_writer(std::io::stderr);

    // A log file is a convenience, not a prerequisite: if the directory cannot
    // be created we still start, with stderr logging only.
    let file_layer = log_file
        .parent()
        .and_then(|dir| std::fs::create_dir_all(dir).ok().map(|_| dir))
        .and_then(|dir| {
            let name = log_file.file_name()?;
            let appender = tracing_appender::rolling::never(dir, name);
            let (writer, guard) = tracing_appender::non_blocking(appender);
            Some((
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_target(true)
                    .with_writer(writer),
                guard,
            ))
        });

    match file_layer {
        Some((layer, guard)) => {
            tracing_subscriber::registry()
                .with(env_filter)
                .with(stdout_layer)
                .with(layer)
                .init();
            LogGuard { _file: Some(guard) }
        }
        None => {
            tracing_subscriber::registry()
                .with(env_filter)
                .with(stdout_layer)
                .init();
            tracing::warn!(
                path = %log_file.display(),
                "could not open log file; logging to stderr only"
            );
            LogGuard { _file: None }
        }
    }
}
