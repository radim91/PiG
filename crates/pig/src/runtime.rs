//! The tokio ⇄ GLib bridge.
//!
//! GTK4's main loop is single-threaded and widgets may only be touched from the
//! GLib main context. Pi child-process I/O therefore runs on a `tokio` runtime
//! on a dedicated OS thread, **off** the UI thread, and results cross back over
//! an `async_channel`.
//!
//! Only plain owned Rust values cross that channel — never raw bytes, sockets
//! or tokio handles. This is what makes "no blocking I/O on the UI thread"
//! structurally true rather than a discipline that can be silently violated:
//! `pi-client` has no `glib` dependency, so it *cannot* touch a widget.

use std::future::Future;
use std::sync::Arc;

use tokio::runtime::Runtime;

/// Owns the tokio runtime that drives every `pi-client` task.
///
/// Started on a dedicated background thread at app startup and shut down on
/// quit. One per application.
#[derive(Clone)]
pub struct RuntimeHandle {
    runtime: Arc<Runtime>,
}

impl RuntimeHandle {
    /// Build the runtime. Fails only if the OS refuses to start its threads.
    pub fn new() -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("pig-tokio")
            .build()?;
        Ok(Self {
            runtime: Arc::new(runtime),
        })
    }

    /// Spawn a future onto the tokio runtime (off the UI thread).
    ///
    /// The future must be `Send`: it does not run on the GLib main context and
    /// must not capture GTK types.
    pub fn spawn<F>(&self, future: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.runtime.spawn(future)
    }

    /// Access the raw handle, for code that needs `Handle::enter`.
    pub fn handle(&self) -> &tokio::runtime::Handle {
        self.runtime.handle()
    }
}

impl std::fmt::Debug for RuntimeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeHandle").finish_non_exhaustive()
    }
}

/// Sending half of a tokio → GTK channel. `Send`, usable from tokio tasks.
pub type UiSender<T> = async_channel::Sender<T>;
/// Receiving half, drained on the GLib main context.
pub type UiReceiver<T> = async_channel::Receiver<T>;

/// Create a channel for handing values from tokio tasks to the UI thread.
pub fn ui_channel<T>() -> (UiSender<T>, UiReceiver<T>) {
    async_channel::unbounded()
}

/// Drain `rx` on the GLib main context, invoking `handler` per value.
///
/// `handler` runs on the main thread, so it may touch widgets freely. The task
/// ends when every sender is dropped.
pub fn attach_to_main_context<T, F>(rx: UiReceiver<T>, mut handler: F)
where
    T: 'static,
    F: FnMut(T) + 'static,
{
    gtk::glib::spawn_future_local(async move {
        while let Ok(value) = rx.recv().await {
            handler(value);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_executes_spawned_work_off_the_calling_thread() {
        let rt = RuntimeHandle::new().unwrap();
        let caller = std::thread::current().id();
        let worker = rt.runtime.block_on(async {
            tokio::spawn(async { std::thread::current().id() })
                .await
                .unwrap()
        });
        assert_ne!(
            caller, worker,
            "tokio work must not run on the caller thread"
        );
    }

    #[test]
    fn handle_is_cloneable_and_shares_one_runtime() {
        let rt = RuntimeHandle::new().unwrap();
        let clone = rt.clone();
        assert!(Arc::ptr_eq(&rt.runtime, &clone.runtime));
    }

    #[test]
    fn ui_channel_sender_is_send_and_values_survive_the_hop() {
        let (tx, rx) = ui_channel::<u32>();
        std::thread::spawn(move || {
            tx.send_blocking(7).unwrap();
        })
        .join()
        .unwrap();
        assert_eq!(rx.recv_blocking().unwrap(), 7);
    }

    #[test]
    fn channel_closes_when_all_senders_drop() {
        let (tx, rx) = ui_channel::<u32>();
        drop(tx);
        assert!(rx.recv_blocking().is_err());
    }
}
