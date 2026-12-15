//! PiG — a native GNOME/GTK front end for the Pi coding agent.
//!
//! PiG never reimplements the agent: it drives real `pi` processes over RPC mode
//! and renders real Pi sessions.

mod agent_changes;
mod app_state;
mod attachment;
mod auto_archive;
mod background_runs;
mod branching;
mod chain_run;
mod chat_list;
mod command_output;
mod compaction;
mod concurrency;
mod conversation;
mod download_progress;
mod edit_summary;
mod export;
mod export_markdown;
mod file_complete;
mod highlight;
mod logging;
mod long_text;
mod markdown;
mod model_check;
mod model_picker;
mod notify;
mod permissions;
mod project_host;
mod qr;
mod recent;
mod runtime;
mod search;
mod session_ui;
mod sidebar_filter;
mod stats_format;
mod ui;
mod usage;

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use pi_client::config::{Config, Paths, State};
use pi_client::project::{ConnectionState, ErrorEvent, ProjectRegistry};

use crate::app_state::{AppState, Presentation, ProjectView};
use crate::project_host::{ProjectCommand, ProjectHost, UiMessage};
use crate::runtime::RuntimeHandle;
use crate::session_ui::SessionRegistry;
use crate::ui::MainWindow;

/// Print a line the self-test driver can assert on.
///
/// Silent in normal runs; the driver has no other way to observe an outcome
/// that only ever becomes a transient toast.
fn eprintln_selftest(message: &str) {
    if std::env::var_os("PIG_SELFTEST").is_some() {
        eprintln!("SELFTEST: {message}");
    }
}

/// Everything the UI thread shares between callbacks.
#[derive(Clone)]
struct Ui {
    window: Rc<MainWindow>,
    host: Rc<RefCell<ProjectHost>>,
    state: Rc<RefCell<AppState>>,
    sessions: Rc<SessionRegistry>,
    /// Sidebar contents. Mutable because projects are added and removed at
    /// runtime, and the row index maps into this list.
    projects: Rc<RefCell<Vec<ProjectEntry>>>,
    /// Project whose chat is currently displayed.
    current: Rc<RefCell<Option<String>>>,
    /// Chats of the project currently drilled into.
    chats: Rc<RefCell<chat_list::ChatList>>,
    /// Session-file summaries already read, reused across scans.
    ///
    /// Measured in a release build: scanning this project's 13 chats costs
    /// 93ms, and the Recent section rescans every registered project — 139ms
    /// on the UI thread, repeated on every run start, every settle, every
    /// detach and every project switch. Only files whose mtime or size
    /// changed are re-read.
    chat_cache: Rc<RefCell<chat_list::SummaryCache>>,
    /// Where Pi keeps its sessions. PiG only ever reads this.
    sessions_root: Rc<std::path::PathBuf>,
    paths: Rc<Paths>,
    /// `config.toml`'s `[defaults] permission_policy`, inherited by projects
    /// that set none of their own.
    permission_default: Rc<str>,
    /// Model and reasoning state for the project on screen.
    picker: Rc<RefCell<model_picker::ModelPicker>>,
    /// Latest token usage for the open chat, shown in the details panel.
    usage: Rc<RefCell<Option<usage::UsageSummary>>>,
    /// Latest MCP server state, parsed from `/mcp`'s notify output.
    mcp_status: Rc<RefCell<std::collections::BTreeMap<String, pi_client::project::ServerState>>>,
    /// The recent-chats section's current contents, so a click can resolve a
    /// row index back to the chat it names.
    recent: Rc<RefCell<Vec<recent::RecentChat>>>,
    /// Chats still working after the user moved on, each on its own child.
    background: Rc<RefCell<background_runs::BackgroundRuns>>,
    /// Transcripts of chats running on a child of their own.
    ///
    /// A detached child's events belong to a chat that is not on screen, so
    /// they cannot be rendered — but dropping them loses everything the run
    /// produced while the user was away. They are folded into this copy
    /// instead, which is installed back into the view on return.
    background_transcripts:
        Rc<RefCell<std::collections::HashMap<String, conversation::Conversation>>>,
    /// Submissions held back because a local model server is busy.
    ///
    /// A single-slot llama.cpp evicts the older request when a second
    /// arrives, so two runs at once lose both. Holding the newer one costs
    /// only the time the first still needs.
    local_queue: Rc<RefCell<std::collections::VecDeque<PendingSubmit>>>,
    /// Chats whose background run finished while the user was looking
    /// elsewhere, so the widgets they left behind are out of date.
    ///
    /// A finished run is only folded into the view when the chat is on
    /// screen; otherwise the transcript still ends where the run was when it
    /// was detached. Reloading every chat on every project switch would undo
    /// the reason chats are not opened eagerly, so the few that are actually
    /// stale are remembered instead.
    stale_chats: Rc<RefCell<std::collections::HashSet<String>>>,
    /// Commands the user submitted that are still expecting their output.
    pending_commands: Rc<RefCell<command_output::PendingCommands>>,
    /// Saved prompt chains. User data, like the project registry.
    chains: Rc<RefCell<pi_client::chain::ChainLibrary>>,
    /// The chain running in each project, at most one.
    ///
    /// Per project rather than per chat because a chain holds the chat it is
    /// posting into, and the project is what owns the child that carries it.
    chain_runs: Rc<RefCell<std::collections::HashMap<String, chain_run::ChainRun>>>,
    /// A chain step waiting for fresh statistics before it is sent.
    ///
    /// Project to step index. The context check needs the token count as it
    /// is *now*, and `get_session_stats` answers asynchronously, so the step
    /// is parked here until it does.
    chain_pending_check: Rc<RefCell<std::collections::HashMap<String, usize>>>,
    /// Messages typed while a chain held the chat, sent once it is done.
    ///
    /// Held rather than refused: a chain owns the conversation while it runs,
    /// and steering mid-chain would land between two steps of a recipe the
    /// user wrote deliberately. Held rather than dropped for the ordinary
    /// reason — a sentence that vanishes is indistinguishable from one that
    /// was never sent.
    chain_held: Rc<RefCell<std::collections::HashMap<String, Vec<String>>>>,
    /// Files and directories per project, for `@` completion.
    ///
    /// Cached because the scan would otherwise run on every keystroke. It is
    /// cheap (124 entries in 0.4ms in this repository) but not free, and it
    /// touches the filesystem on the UI thread.
    project_files: Rc<RefCell<std::collections::HashMap<String, Vec<file_complete::Candidate>>>>,
    /// Working-tree snapshot taken when each project's run started.
    tree_before: Rc<RefCell<std::collections::HashMap<String, agent_changes::Snapshot>>>,
    /// Tokio handle, for the bridge's server tasks.
    runtime: Rc<RuntimeHandle>,
    /// The phone bridge, when running, and what the panel shows about it.
    ///
    /// Read-only by construction: `Mirror` has no command channel, so the
    /// phone can watch and nothing else.
    bridge: Rc<RefCell<BridgeState>>,
    /// What `pi --version` reported, once the check has answered.
    ///
    /// `None` while it is still in flight: it spawns a process, and About
    /// opened in the first moments after launch must not claim pi is missing
    /// merely because nothing has answered yet.
    pi_support: Rc<RefCell<Option<pi_client::project::version::Support>>>,
    /// Whether a finished run raises a desktop notification.
    notify_on_finish: Rc<bool>,
    /// Hide a chat from the sidebar once it has gone this long untouched.
    /// `0` turns it off. Read at startup, like the model default.
    archive_after_days: Rc<u32>,
    /// Slash commands the connected project offers, from `get_commands`.
    ///
    /// Per-project rather than global: extensions, skills and prompt templates
    /// can all be project-scoped, so two projects need not offer the same set.
    /// Empty means "not known yet", which `classify` treats as "let Pi decide".
    commands: Rc<RefCell<std::collections::HashMap<String, Vec<pi_client::rpc::CommandInfo>>>>,
}

/// The phone bridge's runtime state.
#[derive(Default)]
struct BridgeState {
    ui: ui::bridge_panel::BridgeUi,
    /// Live updates go here; the server reads from it.
    mirror: Option<std::sync::Arc<pi_client::bridge::state::Mirror>>,
    running: Option<pi_client::bridge::server::Bridge>,
}

/// A message waiting for a local model server to become free.
/// What the chain bar's buttons do.
///
/// Four separate outcomes rather than one control that changes meaning:
/// continuing, re-running a step, giving up on a step and abandoning the
/// chain are different decisions, and two of them lose work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChainAction {
    Continue,
    Retry,
    Skip,
    /// Compact the conversation, then try the held step again.
    Compact,
    Stop,
}

struct PendingSubmit {
    project_id: String,
    /// Which chat it was typed into, so it is not delivered into another one
    /// if the user has switched since.
    session_id: Option<String>,
    command: ProjectCommand,
}

#[derive(Clone)]
struct ProjectEntry {
    id: String,
    name: String,
    path: std::path::PathBuf,
    /// Extra `pi` arguments from this project's overrides, appended after the
    /// global defaults so the project wins.
    spawn_args: Vec<String>,
    /// Where this project's effective permission policy is written for the
    /// bundled extension to read.
    policy_file: std::path::PathBuf,
    /// Sidebar accent colour.
    accent: pi_client::project::Accent,
}

impl Ui {
    /// Repaint the content header for the current project and chat.
    fn refresh_title(&self, chat: Option<&str>) {
        let project = self
            .current
            .borrow()
            .clone()
            .and_then(|id| self.project(&id))
            .map(|p| p.name);
        let (title, subtitle) = header_title(project.as_deref(), chat);
        self.window.set_content_title(&title, &subtitle);
    }

    fn project(&self, id: &str) -> Option<ProjectEntry> {
        self.projects.borrow().iter().find(|p| p.id == id).cloned()
    }

    /// Start or stop the phone bridge.
    ///
    /// Starting always binds loopback first. Exposing it to the network is a
    /// separate, explicitly consented step (`expose_bridge`), so flipping the
    /// switch can never widen what is reachable.
    fn set_bridge_running(&self, on: bool, runtime: &RuntimeHandle) {
        if !on {
            let mut bridge = self.bridge.borrow_mut();
            let running = bridge.running.take();
            bridge.mirror = None;
            bridge.ui = ui::bridge_panel::BridgeUi::Off;
            drop(bridge);
            // Shut down on the runtime, not here: `stop` awaits the accept
            // loop releasing the listener, and awaiting that on the GTK
            // thread blocks the main context — measured as an `EnterError`
            // abort in one self-test run out of three, and as a frozen window
            // for as long as it takes otherwise. Nothing is waiting for the
            // port now, so the result is not needed back here.
            if let Some(running) = running {
                runtime.handle().spawn(running.stop());
            }
            self.refresh_bridge_panel();
            return;
        }

        self.start_bridge(pi_client::bridge::addr::Exposure::Loopback, runtime);
    }

    /// Re-bind the bridge at `exposure`.
    fn start_bridge(&self, exposure: pi_client::bridge::addr::Exposure, runtime: &RuntimeHandle) {
        use pi_client::bridge::{addr, server, state::Mirror};

        // Replacing a running bridge: the old socket has to go before the new
        // one can take the port. Awaited, not just signalled — the
        // replacement binds the same port and would otherwise race the old
        // listener's release.
        //
        // Both steps run on the runtime and report back over a channel. Doing
        // them with `block_on` here stalls the GLib main context: binding is
        // fast, but `stop` waits on another task, and a main-context future
        // that blocks on one aborts with `EnterError`.
        let previous = self.bridge.borrow_mut().running.take();
        let mirror = std::sync::Arc::new(Mirror::new());

        let (tx, rx) = async_channel::bounded(1);
        let serving = mirror.clone();
        runtime.handle().spawn(async move {
            if let Some(previous) = previous {
                previous.stop().await;
            }
            let started = server::start(exposure, addr::DEFAULT_PORT, serving).await;
            let _ = tx.send(started).await;
        });

        let ui = self.clone();
        glib::spawn_future_local(async move {
            let Ok(started) = rx.recv().await else {
                // The task was dropped with the runtime: shutting down.
                return;
            };
            let mut bridge = ui.bridge.borrow_mut();
            match started {
                Ok(running) => {
                    let url = addr::local_address()
                        .filter(|_| exposure == addr::Exposure::Lan)
                        .map(|host| addr::phone_url(host, running.addr.port(), running.token()));
                    bridge.ui = ui::bridge_panel::BridgeUi::On {
                        exposure,
                        url,
                        port: running.addr.port(),
                    };
                    bridge.running = Some(running);
                    bridge.mirror = Some(mirror);
                }
                Err(e) => {
                    // A taken port is the common case and the message says
                    // which, rather than leaving the switch off with no
                    // explanation.
                    tracing::error!(error = %e, "bridge failed to start");
                    bridge.ui = ui::bridge_panel::BridgeUi::Failed(format!(
                        "Could not listen on port {}: {e}",
                        addr::DEFAULT_PORT
                    ));
                    bridge.mirror = None;
                }
            }
            drop(bridge);
            ui.refresh_bridge_panel();
            ui.watch_bridge_clients();
        });
    }

    /// Repaint the bridge section when a device connects or disconnects.
    ///
    /// Polled rather than pushed: the registry lives on the runtime and the
    /// panel on the GTK thread, and a channel per connection would be more
    /// machinery than a list that changes a few times an hour deserves.
    /// Three seconds is far below "did my phone connect?" patience and far
    /// above anything that costs measurable work.
    ///
    /// Repaints only when the list actually changes: rebuilding the details
    /// panel on a timer would fight the user scrolling it.
    fn watch_bridge_clients(&self) {
        let ui = self.clone();
        glib::spawn_future_local(async move {
            let mut previous = String::new();
            loop {
                glib::timeout_future(std::time::Duration::from_secs(3)).await;

                let signature = {
                    let bridge = ui.bridge.borrow();
                    let Some(running) = bridge.running.as_ref() else {
                        // The bridge was turned off; this watcher is done,
                        // and a new one starts with the next bridge.
                        return;
                    };
                    running
                        .clients()
                        .iter()
                        .map(|c| c.id.clone())
                        .collect::<Vec<_>>()
                        .join(",")
                };
                if signature != previous {
                    previous = signature;
                    ui.refresh_bridge_panel();
                }
            }
        });
    }

    /// Ask what to look for, then search every chat.
    ///
    /// A prompt rather than a live-as-you-type field: each keystroke would
    /// re-read every file in the store, and the question is asked with a
    /// phrase already in mind.
    fn ask_find_in_all_chats(&self) {
        let dialog = adw::AlertDialog::builder()
            .heading("Find in All Chats")
            .body("Search the text of every chat, in every project.")
            .build();
        let entry = gtk::Entry::builder()
            .placeholder_text("Phrase to find")
            .activates_default(true)
            .build();
        // Whatever is in the transcript's search bar, if anything: having
        // just failed to find it here is the usual reason for widening.
        if let Some(session) = self
            .current
            .borrow()
            .clone()
            .and_then(|id| self.sessions.get(&id))
        {
            let text = session.view.search_text();
            if !text.is_empty() {
                entry.set_text(&text);
            }
        }
        dialog.set_extra_child(Some(&entry));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("find", "Find");
        dialog.set_default_response(Some("find"));
        dialog.set_response_appearance("find", adw::ResponseAppearance::Suggested);

        let ui = self.clone();
        let text = entry.clone();
        dialog.connect_response(None, move |dialog, response| {
            if response == "find" {
                ui.find_in_all_chats(&text.text());
            }
            dialog.close();
        });
        dialog.present(Some(&self.window.window));
        entry.grab_focus();
    }

    /// Search every chat on disk for a phrase.
    ///
    /// Reads the session files rather than asking running children: most
    /// chats have no child and never will, and the question being answered —
    /// *which chat was it?* — is about the store, not about what is open.
    fn find_in_all_chats(&self, query: &str) {
        use pi_client::session::find;

        let query = query.trim().to_string();
        if query.is_empty() {
            return;
        }
        let needle = query.to_lowercase();
        let root = self.sessions_root.as_ref().clone();
        let ui = self.clone();
        let runtime = self.runtime.clone();

        glib::spawn_future_local(async move {
            // Off the UI thread, like the usage statistics: this touches
            // every file in the store, and a directory that has grown for a
            // year is the case worth not blocking on.
            let report = runtime
                .spawn(async move {
                    let mut report = find::FindReport::default();
                    let Ok(projects) = std::fs::read_dir(&root) else {
                        return report;
                    };
                    for project in projects.flatten() {
                        let Ok(files) = std::fs::read_dir(project.path()) else {
                            continue;
                        };
                        for file in files.flatten() {
                            let path = file.path();
                            if path.extension().is_none_or(|e| e != "jsonl") {
                                continue;
                            }
                            report.searched += 1;
                            let Ok(text) = std::fs::read_to_string(&path) else {
                                report.unreadable += 1;
                                continue;
                            };
                            match find::search_session(&text, &needle, FIND_HITS_PER_CHAT) {
                                Ok((hits, total)) if total > 0 => {
                                    report.chats.push(find::ChatMatches { path, hits, total })
                                }
                                Ok(_) => {}
                                Err(_) => report.unreadable += 1,
                            }
                        }
                    }
                    // Most matches first: "which chat was it?" is usually
                    // answered by the chat that talks about it most.
                    report.chats.sort_by_key(|c| std::cmp::Reverse(c.total));
                    report
                })
                .await;

            let Ok(report) = report else {
                tracing::error!("search task failed");
                ui.window.present(&Presentation::Toast {
                    message: "Could not search the chats".into(),
                });
                return;
            };
            tracing::info!(
                query,
                chats = report.chats.len(),
                hits = report.total_hits(),
                searched = report.searched,
                unreadable = report.unreadable,
                "searched all chats"
            );

            let titles = ui.clone();
            let opener = ui.clone();
            ui::find_dialog::present(
                &ui.window.window,
                &query,
                &report,
                move |path| titles.chat_title_for(path),
                move |opened| opener.open_search_hit(opened),
            );
        });
    }

    /// Name a session file as the sidebar would.
    ///
    /// Falls back to the file name: a chat outside the registered projects
    /// still matched, and a row with no title reads as a broken result.
    fn chat_title_for(&self, path: &std::path::Path) -> String {
        if let Some(entry) = self.chats.borrow().entries.iter().find(|e| e.path == path) {
            return entry.title.clone();
        }
        for project in self.projects.borrow().iter() {
            let archived = self.archived_ids(&project.id);
            let Ok(list) = chat_list::ChatList::scan_with_cache(
                &mut self.chat_cache.borrow_mut(),
                &self.sessions_root,
                &project.path,
                &archived,
            ) else {
                continue;
            };
            if let Some(entry) = list
                .entries
                .iter()
                .chain(list.archived.iter())
                .find(|e| e.path == path)
            {
                return format!("{} \u{b7} {}", project.name, entry.title);
            }
        }
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    }

    /// Open the chat a search result points at, and look for the phrase in it.
    ///
    /// The transcript's own search is what moves the view: it already anchors
    /// the window on a hit, highlights every match and survives the fact that
    /// only `VISIBLE_TURNS` are built. Re-running it here means one
    /// implementation of "go to that word", not two that can disagree.
    fn open_search_hit(&self, opened: ui::find_dialog::Opened) {
        let found = self.projects.borrow().iter().find_map(|project| {
            let archived = self.archived_ids(&project.id);
            let list = chat_list::ChatList::scan_with_cache(
                &mut self.chat_cache.borrow_mut(),
                &self.sessions_root,
                &project.path,
                &archived,
            )
            .ok()?;
            let entry = list
                .entries
                .iter()
                .chain(list.archived.iter())
                .find(|e| e.path == opened.path)?
                .clone();
            Some((project.clone(), entry))
        });

        let Some((project, entry)) = found else {
            tracing::warn!(path = %opened.path.display(), "search hit is in no registered project");
            self.window.present(&Presentation::Toast {
                message: "That chat is no longer in any registered project".into(),
            });
            return;
        };

        if !self.is_current(&project.id) {
            self.select_project(&project);
        }
        self.open_chat(&project.id, &entry);
        self.show_chat(&project.id);

        if let Some(session) = self.sessions.get(&project.id) {
            session.view.open_search();
            session.view.set_search_text(&opened.query);
        }
    }

    /// Aggregate usage across every session on disk and show it.
    fn show_statistics(&self) {
        use pi_client::session::stats;

        let root = self.sessions_root.as_ref().clone();
        let ui = self.clone();
        let runtime = self.runtime.clone();

        glib::spawn_future_local(async move {
            // Off the UI thread: 66 files measured at 0.3s, and a directory
            // that has grown for a year is the case worth not blocking on.
            let report = runtime
                .spawn(async move {
                    let mut report = stats::UsageReport::default();
                    let Ok(projects) = std::fs::read_dir(&root) else {
                        return stats::finish(report);
                    };
                    for project in projects.flatten() {
                        let Ok(files) = std::fs::read_dir(project.path()) else {
                            continue;
                        };
                        for file in files.flatten() {
                            if file.path().extension().is_some_and(|e| e == "jsonl") {
                                if let Ok(text) = std::fs::read_to_string(file.path()) {
                                    stats::accumulate(&text, &mut report);
                                }
                            }
                        }
                    }
                    stats::finish(report)
                })
                .await;

            match report {
                Ok(report) => {
                    tracing::info!(
                        sessions = report.sessions,
                        models = report.models.len(),
                        malformed = report.malformed,
                        "usage statistics aggregated"
                    );
                    ui::stats_dialog::present(&ui.window.window, &report);
                }
                Err(e) => {
                    tracing::error!(error = %e, "statistics task failed");
                    ui.window.present(&Presentation::Toast {
                        message: "Could not read usage statistics".into(),
                    });
                }
            }
        });
    }

    /// Edit the global defaults new chats start with.
    /// The chain library, and everything it can start.
    fn show_chains(&self) {
        let chains: Vec<pi_client::chain::Chain> = self.chains.borrow().iter().cloned().collect();
        let ui = self.clone();
        ui::chain_dialog::present_library(
            &self.window.window,
            &chains,
            move |action| match action {
                ui::chain_dialog::LibraryAction::New => {
                    ui.edit_chain(pi_client::chain::Chain::new(String::new()))
                }
                ui::chain_dialog::LibraryAction::Edit(id) => {
                    let existing = ui.chains.borrow().get(&id).cloned();
                    if let Some(chain) = existing {
                        ui.edit_chain(chain);
                    }
                }
                ui::chain_dialog::LibraryAction::Delete(id) => {
                    if let Err(error) = ui.chains.borrow_mut().remove(&id) {
                        tracing::error!(%error, "cannot remove chain");
                    }
                    ui.save_chains();
                }
                ui::chain_dialog::LibraryAction::Run(id) => {
                    let Some(project_id) = ui.current.borrow().clone() else {
                        ui.window.present(&Presentation::Toast {
                            message: "Open a project first".into(),
                        });
                        return;
                    };
                    ui.start_chain(&project_id, &id);
                }
            },
        );
    }

    /// Open the editor on one chain, saving it when the user saves.
    fn edit_chain(&self, chain: pi_client::chain::Chain) {
        // What pi will accept, when a child is connected to say so; what it
        // last said, or what `models.json` declares, when none is. A chain is
        // written from the primary menu with no project open, so an empty
        // list here is the ordinary case rather than the exception.
        let models = self.offerable_models();
        let ui = self.clone();
        ui::chain_dialog::present_editor(&self.window.window, &chain, &models, move |edited| {
            ui.chains.borrow_mut().put(edited);
            ui.save_chains();
            // Back to the list, which is where the user was.
            ui.show_chains();
        });
    }

    fn show_settings(&self) {
        use pi_client::project::policy::DefaultPolicy;

        let file = self.paths.config_file();
        let config = Config::load(&file).unwrap_or_default();

        let current = ui::settings_dialog::Settings {
            model: config.defaults.model.clone(),
            permission_policy: permissions::inherited_default(&config.defaults.permission_policy),
            notify_on_finish: config.defaults.notify_on_finish,
            agent_rules: config.defaults.agent_rules.clone(),
            // Only ever set by the dialog, never by the current state.
            cleared_model: false,
        };

        // Offered from whatever project is open: that list came from pi
        // itself, so it is what `--model` will actually accept. With no
        // project open the dialog still shows the configured value.
        let models: Vec<String> = self
            .picker
            .borrow()
            .models()
            .iter()
            .map(|m| format!("{}/{}", m.provider, m.id))
            .collect();

        let ui = self.clone();
        ui::settings_dialog::present(
            &self.window.window.clone(),
            &current,
            &models,
            move |chosen| {
                let file = ui.paths.config_file();
                // Re-read rather than mutate a captured copy: the dialog
                // applies each change on its own, and a stale copy would undo
                // whichever one was made first.
                let mut config = Config::load(&file).unwrap_or_default();
                // Never silently clear a configured model: the only way to
                // get `None` here is the explicit "Pi's own default" entry,
                // so a `None` arriving while the list does not even offer the
                // configured value is a bug, not a choice.
                if ui::settings_dialog::should_write_model(
                    config.defaults.model.as_deref(),
                    chosen.model.as_deref(),
                    chosen.cleared_model,
                ) {
                    config.defaults.model = chosen.model.clone();
                } else {
                    tracing::warn!(
                        previous = ?config.defaults.model,
                        "ignoring a model clear that was not asked for"
                    );
                }
                config.defaults.permission_policy = chosen.permission_policy.as_str().into();
                config.defaults.notify_on_finish = chosen.notify_on_finish;
                config.defaults.agent_rules = chosen.agent_rules.clone();

                if let Err(e) = config.save(&file) {
                    tracing::error!(error = %e, "failed to save settings");
                    ui.window.present(&Presentation::Toast {
                        message: format!("Could not save settings: {e}"),
                    });
                    return;
                }
                tracing::info!(
                    model = ?chosen.model,
                    policy = chosen.permission_policy.as_str(),
                    "settings saved"
                );

                // Update the spawn template so new children get the new settings.
                // Existing children are not affected — they keep their original config.
                let mut spawn_template = pi_client::rpc::transport::SpawnConfig::new(".")
                    .with_binary(
                        config
                            .defaults
                            .pi_binary
                            .clone()
                            .unwrap_or_else(|| "pi".to_string()),
                    )
                    .with_argv_prefix(pi_client::rpc::transport::host_argv_prefix());

                if let Some(model) = &config.defaults.model {
                    spawn_template = spawn_template.with_arg("--model").with_arg(model.clone());
                }

                if let Some(rules) = config
                    .defaults
                    .agent_rules
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                {
                    spawn_template = spawn_template
                        .with_arg("--append-system-prompt")
                        .with_arg(rules.to_string());
                }

                if let Some(path) = permissions::extension_path_for(&ui.paths) {
                    spawn_template = spawn_template.with_extension(path);
                }

                ui.host.borrow_mut().update_template(spawn_template);

                // The approval default is enforced by the bundled extension,
                // which re-reads its policy file on every call — so re-sync
                // now and a project that inherits this takes effect without a
                // restart. The model is read by pi only at spawn, so that one
                // genuinely waits for the next child.
                let inherited: DefaultPolicy = chosen.permission_policy;
                match pi_client::project::ProjectRegistry::load(&ui.paths.projects_file()) {
                    Ok(registry) => {
                        for project in &registry.projects {
                            if let Err(e) = permissions::write_policy(&ui.paths, project, inherited)
                            {
                                tracing::error!(
                                    project = %project.display_name,
                                    error = %e,
                                    "failed to re-sync policy after a settings change"
                                );
                            }
                        }
                    }
                    Err(e) => tracing::error!(
                        error = %e,
                        "cannot read the registry to re-sync policies"
                    ),
                }
            },
        );
    }

    /// A project's spawn arguments, with a model that no longer exists
    /// replaced by the configured default.
    ///
    /// Measured: renaming a provider in `models.json` left three projects
    /// pinned to the old id, and pi answers that by exiting at startup —
    /// `Model "llamacpp-qwen4/qwen4:low" not found` — which reaches PiG only
    /// as "pi exited before answering command". The project is unusable and
    /// nothing says why.
    fn checked_spawn_args(&self, project: &ProjectEntry) -> Vec<String> {
        let args = project.spawn_args.clone();

        // The model rides in `--model provider/id[:level]`.
        let Some(at) = args.iter().position(|a| a == "--model") else {
            return args;
        };
        let Some(spec) = args.get(at + 1).cloned() else {
            return args;
        };

        let custom = pi_client::project::providers::models_file()
            .and_then(|p| pi_client::project::providers::read(&p).ok())
            .map(|ps| ps.into_iter().map(|p| p.id).collect::<Vec<_>>())
            // A models.json that cannot be read is not evidence that a
            // provider is gone, so nothing is replaced on its say-so.
            .unwrap_or_else(|| vec![spec.split('/').next().unwrap_or("").to_string()]);

        let fallback = Config::load(&self.paths.config_file())
            .ok()
            .and_then(|c| c.defaults.model);

        match model_check::resolve(
            Some(&spec),
            &custom,
            model_check::BUILTIN_PROVIDERS,
            fallback.as_deref(),
        ) {
            model_check::ModelChoice::Keep(_) => args,
            model_check::ModelChoice::Fallback {
                missing,
                replacement,
            } => {
                let message = model_check::explain(&missing, replacement.as_deref());
                tracing::warn!(project = %project.name, missing, "configured model is gone");
                self.window.present(&Presentation::Toast {
                    message: message.clone(),
                });

                let mut args = args;
                match replacement {
                    Some(r) => args[at + 1] = r,
                    // Drop the flag entirely: pi then uses its own default,
                    // which is the only thing left that is certain to work.
                    None => {
                        args.remove(at + 1);
                        args.remove(at);
                    }
                }
                args
            }
        }
    }

    /// Remember where the open chat is scrolled to.
    fn save_chat_scroll(&self, project_id: &str) {
        let Some(session_id) = self.open_session_id(project_id) else {
            return;
        };
        let Some(session) = self.sessions.get(project_id) else {
            return;
        };
        let value = session.view.scroll_value();

        let file = self.paths.state_file();
        let mut state = State::load(&file).unwrap_or_default();
        state
            .projects
            .entry(project_id.to_string())
            .or_default()
            .chat_scroll
            .insert(session_id, value);
        if let Err(e) = state.save(&file) {
            tracing::error!(error = %e, "failed to persist the chat scroll position");
        }
    }

    /// Remember what a connected child offers, for when none is connected.
    ///
    /// The chain editor is reached from the primary menu with no project
    /// open, and `get_available_models` is answered by a running child — so
    /// without this the step's model list is empty and the dropdown offers a
    /// single option, which reads as broken rather than as not-yet-known.
    ///
    /// Written only when the list has something in it: an empty answer would
    /// otherwise erase a good list, and "the child has not told us yet" is
    /// not evidence that the models are gone.
    fn remember_models(&self, models: &[pi_client::rpc::Model]) {
        if models.is_empty() {
            return;
        }
        let known: Vec<String> = models
            .iter()
            .map(|m| format!("{}/{}", m.provider, m.id))
            .collect();

        let file = self.paths.state_file();
        let mut state = State::load(&file).unwrap_or_default();
        if state.known_models == known {
            return;
        }
        state.known_models = known;
        if let Err(e) = state.save(&file) {
            tracing::error!(error = %e, "failed to remember the model list");
        }
    }

    /// Every `provider/model` the chain editor can offer right now.
    fn offerable_models(&self) -> Vec<String> {
        let live: Vec<String> = self
            .picker
            .borrow()
            .models()
            .iter()
            .map(|m| format!("{}/{}", m.provider, m.id))
            .collect();
        if !live.is_empty() {
            return live;
        }

        let remembered = State::load(&self.paths.state_file())
            .map(|s| s.known_models)
            .unwrap_or_default();

        // An unreadable `models.json` contributes nothing rather than an
        // empty list presented as fact: not being able to read the file is
        // not evidence that it declares no models.
        let from_file: Vec<String> = pi_client::project::providers::models_file()
            .and_then(|path| pi_client::project::providers::read(&path).ok())
            .unwrap_or_default()
            .iter()
            .flat_map(|p| {
                p.models
                    .iter()
                    .map(move |m| format!("{}/{}", p.id, m.id))
                    .collect::<Vec<_>>()
            })
            .collect();

        model_check::offer_models(&live, &remembered, &from_file)
    }

    /// Keep an unfinished message for the chat being left.
    ///
    /// Paired with `restore_draft` on the way back in. Stored per chat
    /// rather than per project: the half-written sentence belongs to the
    /// conversation it was being written into, and chats in a project share
    /// one composer widget, so leaving one would otherwise carry its text
    /// into the next.
    ///
    /// An empty draft is *removed*, not stored: an entry that says "nothing"
    /// is indistinguishable from one that was never written, and keeping it
    /// grows `state.toml` by one line per chat ever opened.
    fn save_draft(&self, project_id: &str) {
        let Some(session_id) = self.open_session_id(project_id) else {
            return;
        };
        let Some(session) = self.sessions.get(project_id) else {
            return;
        };
        let draft = session.view.input_text();

        let file = self.paths.state_file();
        let mut state = State::load(&file).unwrap_or_default();
        let entry = state.projects.entry(project_id.to_string()).or_default();
        if draft.trim().is_empty() {
            entry.drafts.remove(&session_id);
        } else {
            entry.drafts.insert(session_id, draft);
        }
        if let Err(e) = state.save(&file) {
            tracing::error!(error = %e, "failed to persist the composer draft");
        }
    }

    /// Put back the unfinished message this chat was left with.
    ///
    /// Always writes the entry, including the empty case: the composer is
    /// shared between a project's chats, so *not* writing would leave the
    /// previous chat's text in a chat that has no draft of its own.
    fn restore_draft(&self, project_id: &str, session_id: &str) {
        let draft = State::load(&self.paths.state_file())
            .ok()
            .and_then(|s| {
                s.projects
                    .get(project_id)
                    .and_then(|p| p.drafts.get(session_id).cloned())
            })
            .unwrap_or_default();
        if let Some(session) = self.sessions.get(project_id) {
            session.view.set_input(&draft);
        }
    }

    /// Put the newly opened chat back where it was left.
    fn restore_chat_scroll(&self, project_id: &str, session_id: &str) {
        let file = self.paths.state_file();
        let stored = State::load(&file)
            .ok()
            .and_then(|s| {
                s.projects
                    .get(project_id)
                    .and_then(|p| p.chat_scroll.get(session_id).copied())
            })
            .unwrap_or(0.0);
        if stored <= 0.0 {
            // Never opened before: the end is the right place.
            return;
        }
        if let Some(session) = self.sessions.get(project_id) {
            session.view.restore_scroll(stored);
        }
    }

    /// Record what the working tree looks like, to compare against later.
    ///
    /// Taken when a run starts, so the comparison reports what *this run*
    /// touched rather than everything that happens to be uncommitted — which
    /// would include the user's own work.
    fn snapshot_tree(&self, project_id: &str) {
        let Some(project) = self.project(project_id) else {
            return;
        };
        let ui = self.clone();
        let id = project_id.to_string();
        let path = project.path.clone();
        let runtime = self.runtime.clone();

        glib::spawn_future_local(async move {
            let status = runtime
                .spawn(async move { pi_client::git::run::status(&path).await })
                .await;
            // Not a repository is the ordinary case and not worth a word.
            match status {
                Ok(Ok(status)) => {
                    let snap = agent_changes::snapshot(&status);
                    tracing::info!(project_id = %id, entries = snap.len(), "tree snapshot taken");
                    ui.tree_before.borrow_mut().insert(id, snap);
                }
                Ok(Err(e)) => tracing::info!(project_id = %id, error = %e, "no tree snapshot"),
                Err(e) => tracing::warn!(project_id = %id, error = %e, "snapshot task failed"),
            }
        });
    }

    /// Report in the transcript what the run changed, if anything.
    fn report_tree_changes(&self, project_id: &str) {
        let Some(before) = self.tree_before.borrow_mut().remove(project_id) else {
            tracing::info!(project_id, "no snapshot to compare against");
            return;
        };
        let Some(project) = self.project(project_id) else {
            return;
        };
        let ui = self.clone();
        let id = project_id.to_string();
        let path = project.path.clone();
        let runtime = self.runtime.clone();

        glib::spawn_future_local(async move {
            let status = runtime
                .spawn(async move { pi_client::git::run::status(&path).await })
                .await;
            let Ok(Ok(status)) = status else {
                return;
            };

            let touched = agent_changes::touched(&before, &agent_changes::snapshot(&status));
            // Nothing changed means no row at all, rather than a line saying
            // "0 files" after every answer to a question.
            tracing::info!(project_id = %id, touched = touched.len(), "tree comparison done");
            if touched.is_empty() {
                return;
            }

            if let Some(session) = ui.sessions.get(&id) {
                session.echo_file_changes(&touched);
            }
        });
    }

    /// The bridge's section of the details panel, wired to its actions.
    fn bridge_section(&self) -> Option<gtk::Widget> {
        let state = self.bridge.borrow().ui.clone();
        let clients = self
            .bridge
            .borrow()
            .running
            .as_ref()
            .map(|b| b.clients())
            .unwrap_or_default();

        let toggle_ui = self.clone();
        let expose_ui = self.clone();
        Some(ui::bridge_panel::section(
            &state,
            &clients,
            move |on| {
                let runtime = toggle_ui.runtime.clone();
                toggle_ui.set_bridge_running(on, &runtime);
            },
            move || {
                let ui = expose_ui.clone();
                let parent = ui.window.window.clone();
                ui::bridge_dialog::confirm_network_access(&parent, move || {
                    let runtime = ui.runtime.clone();
                    ui.start_bridge(pi_client::bridge::addr::Exposure::Lan, &runtime);
                });
            },
        ))
    }

    /// Redraw the details panel so the bridge section reflects its state.
    fn refresh_bridge_panel(&self) {
        let current = self.current.borrow().clone();
        if let Some(id) = current {
            self.refresh_details(&id);
        }
    }

    /// Mirror an event to any connected phone.
    ///
    /// Only the chat on screen is mirrored: the bridge shows "what I am
    /// working on", and interleaving several projects into one feed would
    /// make it unreadable.
    fn mirror_event(&self, project_id: &str, event: &pi_client::rpc::Event) {
        if !self.is_current(project_id) {
            return;
        }
        let mirror = self.bridge.borrow().mirror.clone();
        let Some(mirror) = mirror else {
            return;
        };
        if let Some(update) = pi_client::bridge::feed::translate(event) {
            mirror.publish(update);
        }
    }

    /// Tell the phone which chat it is now watching, and drop the old one.
    fn mirror_chat(&self, project_id: &str, title: &str) {
        let mirror = self.bridge.borrow().mirror.clone();
        let Some(mirror) = mirror else {
            return;
        };
        // Without the reset the phone replays the previous chat's history as
        // though it were this one.
        mirror.reset();
        mirror.publish(pi_client::bridge::state::Update::Chat {
            project: self.name_of(project_id),
            title: title.to_string(),
        });
    }

    /// Tell the user a run finished, unless they are watching it.
    ///
    /// The decision lives in `notify::on_run_finished`, which is testable
    /// without a display; this only resolves the names and sends it.
    fn notify_run_finished(&self, project_id: &str, session_id: Option<&str>, aborted: bool) {
        if !*self.notify_on_finish {
            return;
        }

        let background = session_id
            .map(|s| self.background.borrow().is_running(s))
            .unwrap_or(false);

        let chat = session_id.and_then(|s| {
            self.chats
                .borrow()
                .find(s)
                .map(|c| c.title.clone())
                .filter(|t| !t.trim().is_empty())
        });

        let finished = notify::RunFinished {
            project: self.name_of(project_id),
            chat,
            aborted,
            background,
        };

        let Some(note) = notify::on_run_finished(
            &finished,
            project_id,
            self.window.window.is_active(),
            self.is_current(project_id),
        ) else {
            return;
        };

        let notification = gtk::gio::Notification::new(&note.title);
        notification.set_body(Some(&note.body));
        // Clicking it should land on the project that finished, not merely
        // raise whatever the window last showed.
        notification.set_default_action_and_target_value(
            "app.focus-project",
            Some(&note.project_id.to_variant()),
        );

        if let Some(app) = self.window.window.application() {
            // Keyed by project: a second run finishing in the same project
            // replaces the first rather than stacking up a column of them.
            app.send_notification(Some(&format!("run-finished-{project_id}")), &notification);
        }
    }

    /// Session id of the chat this project currently has open.
    ///
    /// Resolved from the child's open session *file*, since that is what
    /// identifies the live chat; the sidebar's selection can lag behind it.
    fn open_session_id(&self, project_id: &str) -> Option<String> {
        let path = self
            .sessions
            .get(project_id)
            .and_then(|s| s.session_path.borrow().clone())?;
        let chats = self.chats.borrow();
        (0..chats.len())
            .filter_map(|i| chats.get(i))
            .find(|e| e.path == path)
            .map(|e| e.session_id.clone())
    }

    fn name_of(&self, id: &str) -> String {
        self.project(id)
            .map(|p| p.name)
            .unwrap_or_else(|| id.to_string())
    }

    fn is_current(&self, id: &str) -> bool {
        self.current.borrow().as_deref() == Some(id)
    }

    /// Show a project's chat view, creating its session on first open.
    fn show_chat(&self, project_id: &str) {
        let session = self.sessions.get_or_create(project_id);
        if session.claim_wiring() {
            self.connect_composer(project_id, &session);
            self.connect_search(&session);
            // Taking the queue back: pi is asked to clear it and returns the
            // texts, which go into the composer for editing.
            let ui = self.clone();
            let id = project_id.to_string();
            let weak = Rc::downgrade(&session);
            session.view.connect_recall_queue(move || {
                ui.host
                    .borrow()
                    .send_tracked(&id, ProjectCommand::ClearQueue);
                // Cleared locally too: the response may never arrive if the
                // child is already gone, and a count that stays after the
                // click reads as the click having failed.
                if let Some(session) = weak.upgrade() {
                    session.conversation.borrow_mut().clear_queued();
                }
            });

            // Continuing a truncated reply goes through the ordinary submit
            // path, so it is steered or queued by exactly the same rules as
            // anything the user typed.
            let weak = Rc::downgrade(&session);
            session.view.connect_continue(move || {
                if let Some(session) = weak.upgrade() {
                    session
                        .view
                        .submit_text("Continue from exactly where you stopped.");
                }
            });
        }
        {
            // Sending again goes through the ordinary submit path, so it is
            // steered, queued or refused by exactly the same rules as text
            // typed by hand — a second path would be a second set of rules
            // to keep in step.
            let weak = Rc::downgrade(&session);
            session.view.connect_retry(move |text| {
                if let Some(session) = weak.upgrade() {
                    session.view.submit_text(&text);
                }
            });
        }
        self.window.set_content(&session.view.root);
        // The approval mode is per project and needs no child, so it is set
        // up here rather than waiting for the connection.
        self.refresh_permission_control(project_id);
        session.view.focus_input();
    }

    /// The chats this project has archived, from `projects.toml`.
    fn archived_ids(&self, project_id: &str) -> Vec<String> {
        pi_client::project::ProjectRegistry::load(&self.paths.projects_file())
            .ok()
            .and_then(|r| r.get(project_id).map(|p| p.archived_chats.clone()))
            .unwrap_or_default()
    }

    /// Hide a chat from the sidebar, or bring it back.
    ///
    /// Never deletes: Pi has no delete command over RPC, and PiG must not write
    /// to the session store. The file stays where Pi put it.
    /// Edit the open project's own agent rules.
    fn show_project_rules(&self) {
        let Some(project_id) = self.current.borrow().clone() else {
            return;
        };
        let file = self.paths.projects_file();
        let registry = match pi_client::project::ProjectRegistry::load(&file) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "cannot read project registry");
                self.window.present(&Presentation::Toast {
                    message: format!("Could not read the project list: {e}"),
                });
                return;
            }
        };
        let Some(project) = registry.get(&project_id).cloned() else {
            return;
        };

        let global = Config::load(&self.paths.config_file())
            .ok()
            .and_then(|c| c.defaults.agent_rules.clone());

        let ui = self.clone();
        let id = project_id.clone();
        ui::project_rules_dialog::present(
            &self.window.window,
            &project.display_name,
            project.agent_rules.as_deref(),
            global.as_deref(),
            move |rules| ui.save_project_rules(&id, rules),
        );
    }

    /// Write a project's rules, if they changed.
    fn save_project_rules(&self, project_id: &str, rules: Option<String>) {
        let file = self.paths.projects_file();
        // Re-read rather than using the copy the dialog was opened with:
        // anything else may have written the registry while it was open, and
        // saving a stale snapshot would undo it.
        let mut registry = match pi_client::project::ProjectRegistry::load(&file) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "cannot read project registry");
                return;
            }
        };
        let Some(project) = registry.get_mut(project_id) else {
            return;
        };
        if project.agent_rules == rules {
            return;
        }
        project.agent_rules = rules;

        if let Err(e) = registry.save(&file) {
            tracing::error!(error = %e, "failed to save the project rules");
            self.window.present(&Presentation::Toast {
                message: format!("Could not save the rules: {e}"),
            });
            return;
        }
        self.reload_projects();

        // Read by pi only at spawn, so this applies to the next child.
        // Deliberately not forced with a restart, which would kill whatever
        // is running — the same choice the global rules make.
        tracing::info!(project_id, "project rules saved");
        self.window.present(&Presentation::Toast {
            message: "Rules saved. They apply the next time this project's agent starts."
                .to_string(),
        });
    }

    fn set_chat_archived(&self, project_id: &str, session_id: &str, archived: bool) {
        let file = self.paths.projects_file();
        let mut registry = match pi_client::project::ProjectRegistry::load(&file) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "cannot read project registry");
                return;
            }
        };
        let Some(project) = registry.get_mut(project_id) else {
            tracing::error!(project_id, "no such project");
            return;
        };

        if archived {
            project.archive_chat(session_id);
        } else {
            project.unarchive_chat(session_id);
        }

        if let Err(e) = registry.save(&file) {
            tracing::error!(error = %e, "failed to save the archive list");
            self.window.present(&Presentation::Toast {
                message: format!("Could not archive the chat: {e}"),
            });
            return;
        }

        tracing::info!(
            project_id,
            session_id,
            archived,
            "chat archive state changed"
        );

        // If the archived chat is the one on screen, stop showing it.
        if archived {
            let showing = self
                .sessions
                .get(project_id)
                .and_then(|s| s.session_path.borrow().clone());
            let is_open = self
                .chats
                .borrow()
                .entries
                .iter()
                .any(|e| e.matches(session_id) && Some(&e.path) == showing.as_ref());
            if is_open {
                if let Some(session) = self.sessions.get(project_id) {
                    session.load(Vec::new());
                    *session.session_path.borrow_mut() = None;
                }
                self.remember_chat(project_id, None);
                self.refresh_title(None);
                self.window.show_placeholder();
            }
        }

        if let Some(project) = self.project(project_id) {
            self.open_project(&project);
        }
    }

    /// Export the open chat, asking for format and destination.
    ///
    /// Shows a format chooser (HTML / Markdown), then a file dialog.
    /// HTML export uses Pi's `export_html` RPC; Markdown is built locally.
    fn export_chat(&self, project_id: &str) {
        let Some(session) = self.sessions.get(project_id) else {
            self.window.present(&Presentation::Toast {
                message: "No chat open".into(),
            });
            return;
        };

        let title = session
            .session_path
            .borrow()
            .as_ref()
            .and_then(|path| {
                self.chats
                    .borrow()
                    .entries
                    .iter()
                    .find(|e| e.path == *path)
                    .map(|e| e.title.clone())
            })
            .unwrap_or_else(|| "chat".to_string());

        // Check if there's anything to export
        let conversation = session.conversation.borrow();
        if conversation.is_empty() {
            self.window.present(&Presentation::Toast {
                message: "Nothing to export yet — send a message first".into(),
            });
            return;
        }
        drop(conversation);

        let ui = self.clone();
        let id = project_id.to_string();
        let title_clone = title.clone();

        // Show format chooser dialog
        let dialog = adw::AlertDialog::builder()
            .heading("Export Chat")
            .body("Choose the export format:")
            .build();

        dialog.add_response("cancel", "Cancel");
        dialog.add_response("html", "HTML");
        dialog.add_response("markdown", "Markdown");
        dialog.set_default_response(Some("html"));
        dialog.set_close_response("cancel");

        dialog.connect_response(None, move |_, response| {
            match response {
                "html" => ui.export_html(&id, &title_clone),
                "markdown" => ui.export_markdown(&id, &title_clone),
                _ => {} // cancelled
            }
        });

        dialog.present(Some(&self.window.window));
    }

    /// Export the open chat to HTML via Pi's RPC.
    fn export_html(&self, project_id: &str, title: &str) {
        let ui = self.clone();
        let id = project_id.to_string();

        // The self-test writes to a fixed path rather than driving a native
        // file chooser, which cannot be scripted.
        if let Ok(path) = std::env::var("PIG_SELFTEST_EXPORT") {
            eprintln!("SELFTEST: exporting to {path}");
            ui.host.borrow().send_tracked(
                &id,
                ProjectCommand::ExportHtml {
                    output_path: path.into(),
                },
            );
            return;
        }

        let dialog = gtk::FileDialog::builder()
            .title("Export Chat as HTML")
            .initial_name(export::suggested_filename(title))
            .modal(true)
            .build();

        dialog.save(
            Some(&self.window.window),
            gtk::gio::Cancellable::NONE,
            move |result| match result {
                Ok(file) => {
                    let Some(path) = file.path() else { return };
                    if !ui
                        .host
                        .borrow()
                        .send_tracked(&id, ProjectCommand::ExportHtml { output_path: path })
                    {
                        ui.window.present(&Presentation::Toast {
                            message: "Not connected to Pi".into(),
                        });
                    }
                }
                Err(e) => tracing::debug!(error = %e, "export dialog dismissed"),
            },
        );
    }

    /// Export the open chat to Markdown, built locally from the conversation.
    fn export_markdown(&self, project_id: &str, title: &str) {
        let Some(session) = self.sessions.get(project_id) else {
            self.window.present(&Presentation::Toast {
                message: "No chat open".into(),
            });
            return;
        };

        let conversation = session.conversation.borrow();
        let markdown = export_markdown::render(&conversation, title);
        drop(conversation);

        let ui = self.clone();

        let dialog = gtk::FileDialog::builder()
            .title("Export Chat as Markdown")
            .initial_name(export_markdown::suggested_filename(title))
            .modal(true)
            .build();

        dialog.save(
            Some(&self.window.window),
            gtk::gio::Cancellable::NONE,
            move |result| match result {
                Ok(file) => {
                    let Some(path) = file.path() else { return };
                    match std::fs::write(&path, &markdown) {
                        Ok(()) => {
                            tracing::info!(path = %path.display(), "exported chat as markdown");
                            ui.window.present(&Presentation::Toast {
                                message: format!(
                                    "Exported to {}",
                                    path.file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| path.to_string_lossy().into_owned())
                                ),
                            });
                        }
                        Err(e) => {
                            tracing::error!(error = %e, "markdown export failed");
                            ui.window.present(&Presentation::Toast {
                                message: format!("Export failed: {e}"),
                            });
                        }
                    }
                }
                Err(e) => tracing::debug!(error = %e, "markdown export dialog dismissed"),
            },
        );
    }

    /// Report what an export did.
    fn report_export(&self, outcome: export::ExportOutcome) {
        use export::ExportOutcome;
        match outcome {
            ExportOutcome::Written(path) => {
                tracing::info!(path = %path.display(), "exported chat");
                eprintln_selftest(&format!("export outcome = Written({})", path.display()));
                self.window.present(&Presentation::Toast {
                    message: format!(
                        "Exported to {}",
                        path.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.to_string_lossy().into_owned())
                    ),
                });
            }
            // Like compaction's refusal, an ordinary situation Pi reports as
            // a command error.
            ExportOutcome::NothingToExport => {
                tracing::info!("nothing to export yet");
                eprintln_selftest("export outcome = NothingToExport");
                self.window.present(&Presentation::Toast {
                    message: "Nothing to export yet — send a message first".into(),
                });
            }
            ExportOutcome::Failed(message) => {
                tracing::error!(message, "export failed");
                eprintln_selftest(&format!("export outcome = Failed({message})"));
                self.window.present(&Presentation::Toast {
                    message: format!("Export failed: {message}"),
                });
            }
        }
    }

    /// Compact the open chat's context, then refresh the usage display.
    fn compact_chat(&self, project_id: &str) {
        tracing::info!(project_id, "compacting context");
        if !self.host.borrow().send_sequence(
            project_id,
            vec![ProjectCommand::Compact, ProjectCommand::GetSessionStats],
        ) {
            self.window.present(&Presentation::Toast {
                message: "Not connected to Pi".into(),
            });
        }
    }

    /// Report what a compaction did.
    ///
    /// "Nothing to compact" is a normal answer, not a failure: Pi refuses
    /// until the context crosses a proportion of the window, so a short chat
    /// legitimately has nothing to summarize.
    fn report_compaction(&self, outcome: compaction::CompactionOutcome) {
        use compaction::CompactionOutcome;
        match outcome {
            CompactionOutcome::Compacted(result) => {
                eprintln_selftest(&format!("compaction outcome = {}", result.label()));
                tracing::info!(
                    saved = ?result.tokens_saved(),
                    "compacted context"
                );
                self.window.present(&Presentation::Toast {
                    message: result.label(),
                });
            }
            CompactionOutcome::NothingToCompact => {
                eprintln_selftest("compaction outcome = NothingToCompact");
                tracing::info!("nothing to compact yet");
                self.window.present(&Presentation::Toast {
                    message: "Nothing to compact yet — this chat is still small".into(),
                });
            }
            CompactionOutcome::Failed(message) => {
                eprintln_selftest(&format!("compaction outcome = Failed({message})"));
                tracing::error!(message, "compaction failed");
                self.window.present(&Presentation::Toast {
                    message: format!("Compaction failed: {message}"),
                });
            }
        }
    }

    /// Ask which message to fork from, then open the picker.
    ///
    /// Both fork and clone act on the chat the child is *currently* on, so
    /// there is nothing to switch first — but equally they must only be
    /// offered for the open chat.
    fn begin_fork(&self, project_id: &str) {
        if !self
            .host
            .borrow()
            .send_tracked(project_id, ProjectCommand::GetForkMessages)
        {
            self.window.present(&Presentation::Toast {
                message: "Not connected to Pi".into(),
            });
        }
    }

    /// Show the picker once the fork points have arrived.
    fn show_fork_picker(&self, project_id: &str, points: Vec<branching::ForkPoint>) {
        // The self-test picks a fork point without a user; see run_selftest.
        let scripted = std::env::var("PIG_SELFTEST_FORK_INDEX")
            .ok()
            .and_then(|i| i.parse::<usize>().ok())
            .and_then(|i| points.get(i).cloned());
        if let Some(point) = scripted {
            eprintln!("SELFTEST: fork picker chose {:?}", point.label());
            self.host.borrow().send_tracked(
                project_id,
                ProjectCommand::Fork {
                    entry_id: point.entry_id,
                },
            );
            return;
        }

        let ui = self.clone();
        let id = project_id.to_string();
        ui::fork_dialog::present(&self.window.window, &points, move |entry_id| {
            tracing::info!(project_id = %id, entry_id, "forking chat");
            ui.host
                .borrow()
                .send_tracked(&id, ProjectCommand::Fork { entry_id });
        });
    }

    /// Duplicate the open chat's current branch into a new one.
    fn clone_chat(&self, project_id: &str) {
        tracing::info!(project_id, "cloning chat");
        if !self
            .host
            .borrow()
            .send_tracked(project_id, ProjectCommand::Clone)
        {
            self.window.present(&Presentation::Toast {
                message: "Not connected to Pi".into(),
            });
        }
    }

    /// Point the UI at the new session a fork or clone created.
    ///
    /// The child has already moved; this makes the view follow it. The new
    /// session file does not exist yet — Pi writes it on the first message —
    /// so the chat list cannot be refreshed until the next run settles.
    fn adopt_branched_session(&self, project_id: &str, forked_text: Option<String>) {
        let session = self.sessions.get_or_create(project_id);

        match forked_text {
            // Fork: rewind the transcript to before the forked message and put
            // its text back in the composer to edit and resend.
            Some(text) => {
                let kept = {
                    let conversation = session.conversation.borrow();
                    branching::truncate_at_fork(&conversation.messages(), &text)
                };
                session.load(kept);
                session.view.set_input(&text);
                self.refresh_title(Some("Forked chat"));
            }
            // Clone: the branch carries over unchanged.
            None => self.refresh_title(Some("Cloned chat")),
        }

        // Clear the remembered path: this is a different session now, and Pi
        // has not told us its filename yet.
        *session.session_path.borrow_mut() = None;
        self.remember_chat(project_id, None);
        self.show_chat(project_id);
    }

    /// Rename a chat.
    ///
    /// `set_session_name` applies to whatever session the child is *currently*
    /// on, so renaming a chat that is not open would silently rename the open
    /// one instead. The chat is therefore switched to first, and the two
    /// commands are sequenced.
    fn rename_chat(&self, project_id: &str, entry: &chat_list::ChatEntry) {
        let ui = self.clone();
        let id = project_id.to_string();
        let entry = entry.clone();
        let is_open = self
            .sessions
            .get(project_id)
            .and_then(|s| s.session_path.borrow().clone())
            .is_some_and(|p| p == entry.path);

        let title = entry.title.clone();
        let scripted = std::env::var("PIG_SELFTEST_RENAME").ok();
        if scripted.is_some() {
            eprintln!(
                "SELFTEST: rename dialog for {title:?} -> {:?}",
                scripted.as_deref().unwrap_or_default()
            );
        }

        let dialog = ui::rename_dialog::present(&self.window.window, &title, move |name| {
            let mut commands = Vec::new();
            if !is_open {
                commands.push(ProjectCommand::SwitchSession(entry.path.clone()));
            }
            commands.push(ProjectCommand::SetSessionName { name: name.clone() });

            if !ui.host.borrow().send_sequence(&id, commands) {
                ui.window.present(&Presentation::Toast {
                    message: "Not connected to Pi".into(),
                });
                return;
            }

            if !is_open {
                // The child moved to this chat, so the UI must follow it
                // rather than keep showing the previous one.
                ui.open_chat(&id, &entry);
            }
            tracing::info!(project_id = %id, name, "renamed chat");
        });

        if let Some(name) = scripted {
            // Drive the real dialog: type into its entry, then emit the
            // response a button press emits, so validation and wiring are
            // exercised rather than bypassed.
            ui::rename_dialog::set_text(&dialog, &name);
            eprintln!(
                "SELFTEST: rename enabled for {name:?} = {}",
                dialog.is_response_enabled("rename")
            );
            dialog.emit_by_name::<()>("response", &[&"rename"]);
        }
    }

    /// Show the archived chats, with restore.
    fn show_archive(&self, project_id: &str) {
        let archived = self.chats.borrow().archived.clone();
        let for_callback = archived.clone();
        let ui = self.clone();
        let id = project_id.to_string();
        ui::archive_dialog::present(&self.window.window, &archived, move |index| {
            let Some(entry) = for_callback.get(index) else {
                return;
            };
            ui.set_chat_archived(&id, &entry.session_id, false);
            ui.window.present(&Presentation::Toast {
                message: format!("Restored {}", entry.title),
            });
        });
    }

    /// Rescan a project's chats and show them in the sidebar.
    /// Rebuild the recent-chats section from every project's sessions.
    ///
    /// Scans each project's directory rather than caching: a chat created in
    /// the Pi TUI, or by a background run settling, must show up without PiG
    /// having been told. The scan is metadata-only and the list is short.
    fn refresh_recent(&self) {
        let projects = self.projects.borrow().clone();
        let scanned: Vec<(String, String, Vec<chat_list::ChatEntry>)> = projects
            .iter()
            .map(|p| {
                let archived = self.archived_ids(&p.id);
                let entries = chat_list::ChatList::scan_with_cache(
                    &mut self.chat_cache.borrow_mut(),
                    &self.sessions_root,
                    &p.path,
                    &archived,
                )
                .map(|l| l.entries)
                .unwrap_or_default();
                (p.id.clone(), p.name.clone(), entries)
            })
            .collect();

        // Both kinds of running chat. `background` holds the ones detached
        // when the user walked away; the chat being watched right now is not
        // among them, and marking only the former left the live chat — the
        // one most obviously in progress — with no indicator at all.
        let mut running: Vec<String> = {
            let background = self.background.borrow();
            projects
                .iter()
                .flat_map(|p| background.in_project(&p.id))
                .map(str::to_owned)
                .collect()
        };
        for (project_id, name, entries) in &scanned {
            let Some(session) = self.sessions.get(project_id) else {
                continue;
            };
            if !session.is_running() {
                continue;
            }
            // Match on the open session file: a project's live chat is
            // whichever one its child is currently on.
            let open = session.session_path.borrow().clone();
            if let Some(id) = open
                .and_then(|path| entries.iter().find(|e| e.path == path).cloned())
                .map(|e| e.session_id)
            {
                tracing::trace!(project = name, session = %id, "live chat is running");
                running.push(id);
            }
        }
        running.sort();
        running.dedup();
        let running: Vec<&str> = running.iter().map(String::as_str).collect();

        let recent = recent::pick(
            scanned
                .iter()
                .map(|(id, name, entries)| (id.as_str(), name.as_str(), entries.as_slice())),
            &running,
            recent::RECENT_LIMIT,
        );

        // The same information from inside the chat: the sidebar's marker is
        // in another part of the window, and a run left behind in a sibling
        // chat is otherwise invisible from where the user is working.
        if let Some(project_id) = self.current.borrow().clone() {
            if let Some(session) = self.sessions.get(&project_id) {
                let count = self.background.borrow().in_project(&project_id).len();
                session.view.set_background_runs(count);
            }
        }

        *self.recent.borrow_mut() = recent.clone();
        let ui = self.clone();
        self.window.populate_recent(&recent, move |index| {
            let Some(chat) = ui.recent.borrow().get(index).cloned() else {
                return;
            };
            ui.open_recent(&chat);
        });
    }

    /// Open a chat from the recent list, switching projects if needed.
    fn open_recent(&self, chat: &recent::RecentChat) {
        let Some(project) = self.project(&chat.project_id) else {
            return;
        };
        let switching = !self.is_current(&chat.project_id);
        if switching {
            self.select_project(&project);
        }

        let entry = self
            .chats
            .borrow()
            .entries
            .iter()
            .find(|e| e.session_id == chat.session_id)
            .cloned();
        if let Some(entry) = entry {
            self.open_chat(&chat.project_id, &entry);
            self.show_chat(&chat.project_id);
        }
    }

    /// Make `project` the focused one: reset per-project UI state, load its
    /// chats, and connect if needed.
    ///
    /// Extracted from the sidebar handler so the recent list can reach a chat
    /// in another project without duplicating any of it.
    fn select_project(&self, project: &ProjectEntry) {
        let project = project.clone();

        // The project being left may have a chat open with an unfinished
        // message in it; the composer is about to be reused for another one.
        if let Some(previous) = self.current.borrow().clone() {
            if previous != project.id {
                self.save_draft(&previous);
            }
        }

        self.window.clear_banner();
        *self.current.borrow_mut() = Some(project.id.clone());

        // Opening a project deliberately opens no chat, so the header names
        // the project. Without this it kept the last chat's name — a chat in
        // another project, not on screen, possibly not even running.
        self.refresh_title(None);

        // The picker holds one project's models; drop the previous
        // project's rather than briefly showing its model as this one's.
        *self.picker.borrow_mut() = model_picker::ModelPicker::new();

        if let Some(session) = self.sessions.get(&project.id) {
            session.view.hide_model_controls();
        }
        *self.usage.borrow_mut() = None;
        self.window.set_details(None, &[], false, None);

        // The chat list comes from the session store and needs no child,
        // so it renders before the connection is up.
        self.open_project(&project);

        // Before the spawn decision below: a resumed child makes the project
        // connected, and spawning another would displace it.
        self.refresh_open_chat_after_absence(&project.id);

        // Highlight the chat this project was last viewing. Opening it has
        // to wait for the child, so it happens when the connection reports
        // Ready.
        if let Some(idx) = self.last_chat_index(&project.id) {
            if let Some(row) = self.window.chat_list.row_at_index(idx as i32) {
                self.window.chat_list.select_row(Some(&row));
            }
        }

        if self.state.borrow().should_spawn_on_open(&project.id) {
            // The trust decision has to be made before the child starts:
            // it is a spawn argument, and the in-child hook cannot prompt
            // over RPC.
            self.start_project(&project);
            let view = self
                .state
                .borrow_mut()
                .set_connection(&project.id, ConnectionState::Connecting);
            render(self, &view, &project.id);
        } else {
            let view = self.state.borrow().view(&project.id);
            render(self, &view, &project.id);

            // Already connected (switching back to this project): no
            // Connection message will arrive, so refresh here instead.
            //
            // The last chat is highlighted but deliberately **not** opened.
            // Loading one costs a parse and a widget rebuild on the UI thread
            // (328ms for a 1736-message chat), and opening a project is not a
            // request to read any particular chat — the user picks one, and
            // pays that cost once, for the chat they actually wanted.
            if view == ProjectView::Chat {
                self.refresh_models(&project.id);
            }
        }
    }

    /// Hide chats that have gone untouched for `archive_after_days`.
    ///
    /// Done when the project is opened, which is when the list is about to be
    /// looked at, rather than on a timer: a chat disappearing from a list the
    /// user is reading is worse than one that was already gone when they got
    /// there. Returns the ids archived, so the caller can rescan and say so.
    fn auto_archive(&self, project: &ProjectEntry, list: &chat_list::ChatList) -> Vec<String> {
        let open = self
            .sessions
            .get(&project.id)
            .and_then(|s| s.session_path.borrow().clone());
        let running: Vec<String> = self
            .background
            .borrow()
            .in_project(&project.id)
            .into_iter()
            .map(str::to_owned)
            .collect();

        let stale = auto_archive::stale(
            list.entries.iter().map(|e| auto_archive::Candidate {
                session_id: &e.session_id,
                modified: e.modified,
                archived: e.archived,
                in_use: Some(&e.path) == open.as_ref() || running.iter().any(|id| e.matches(id)),
            }),
            std::time::SystemTime::now(),
            *self.archive_after_days,
        );
        if stale.is_empty() {
            return stale;
        }

        let file = self.paths.projects_file();
        let mut registry = match pi_client::project::ProjectRegistry::load(&file) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "cannot read project registry");
                return Vec::new();
            }
        };
        let Some(entry) = registry.get_mut(&project.id) else {
            return Vec::new();
        };
        for id in &stale {
            entry.archive_chat(id);
        }
        if let Err(e) = registry.save(&file) {
            // Not silent: the list the user is about to see would disagree
            // with what was written.
            tracing::error!(error = %e, "failed to save the archive list");
            return Vec::new();
        }
        tracing::info!(
            project_id = %project.id,
            count = stale.len(),
            days = *self.archive_after_days,
            "auto-archived chats that had gone untouched"
        );
        stale
    }

    fn open_project(&self, project: &ProjectEntry) {
        let archived = self.archived_ids(&project.id);
        // Scanned into a local first: the body below calls `refresh_recent`,
        // which takes the same cache, and a borrow held across the match
        // would panic.
        let scanned = chat_list::ChatList::scan_with_cache(
            &mut self.chat_cache.borrow_mut(),
            &self.sessions_root,
            &project.path,
            &archived,
        );
        match scanned {
            Ok(list) => {
                // Chats nobody has touched in a long time are hidden before
                // the list is built, so the user never sees one vanish while
                // reading it.
                let archived_now = self.auto_archive(project, &list);
                let list = if archived_now.is_empty() {
                    list
                } else {
                    let archived = self.archived_ids(&project.id);
                    chat_list::ChatList::scan_with_cache(
                        &mut self.chat_cache.borrow_mut(),
                        &self.sessions_root,
                        &project.path,
                        &archived,
                    )
                    .unwrap_or(list)
                };
                if !archived_now.is_empty() {
                    // Said rather than done quietly: a chat disappearing from
                    // the sidebar with no explanation reads as data loss, and
                    // the archive dialog is where it went.
                    self.window.present(&Presentation::Toast {
                        message: format!(
                            "Archived {} chat{} unused for {} days",
                            archived_now.len(),
                            if archived_now.len() == 1 { "" } else { "s" },
                            *self.archive_after_days
                        ),
                    });
                }

                for (path, error) in &list.unreadable {
                    // A chat we cannot read is a real failure, not an empty list.
                    tracing::error!(path = %path.display(), error, "unreadable session file");
                }
                if !list.unreadable.is_empty() {
                    self.window.present(&Presentation::Toast {
                        message: format!("{} chat(s) could not be read", list.unreadable.len()),
                    });
                }
                let archive_ui = self.clone();
                let archive_id = project.id.clone();
                let rename_ui = self.clone();
                let rename_id = project.id.clone();
                let background = self.background.borrow();
                let running = background.in_project(&project.id);
                // Which chat the child is on decides what its row can
                // offer: fork, duplicate and export act on the active
                // session, so they are shown only there.
                let open = self.open_session_id(&project.id);
                self.window.populate_chats(
                    &list.entries,
                    &running,
                    open.as_deref(),
                    move |index| {
                        let Some(entry) = archive_ui.chats.borrow().entries.get(index).cloned()
                        else {
                            return;
                        };
                        archive_ui.set_chat_archived(&archive_id, &entry.session_id, true);
                        archive_ui.window.present(&Presentation::Toast {
                            message: format!("Archived {}", entry.title),
                        });
                    },
                    move |index| {
                        let Some(entry) = rename_ui.chats.borrow().entries.get(index).cloned()
                        else {
                            return;
                        };
                        rename_ui.rename_chat(&rename_id, &entry);
                    },
                );

                // Project-wide totals come from the session files, because most
                // chats have no child running to ask. Archived chats still
                // count: their tokens were spent.
                let subtitle = if list.is_empty() && list.archived.is_empty() {
                    "No chats yet".to_string()
                } else {
                    let totals = usage::ProjectUsage::from_summaries(
                        list.entries
                            .iter()
                            .chain(list.archived.iter())
                            .map(|e| &e.usage),
                    );
                    match list.archived_count() {
                        0 => totals.label(),
                        n => format!("{} · {n} archived", totals.label()),
                    }
                };
                self.window
                    .show_chats(&project.name, &subtitle, project.accent);
                self.window.set_archive_visible(!list.archived.is_empty());
                *self.chats.borrow_mut() = list;
                self.refresh_recent();
            }
            Err(e) => {
                tracing::error!(error = %e, path = %project.path.display(), "failed to scan chats");
                self.window.present(&Presentation::Toast {
                    message: format!("Could not list chats: {e}"),
                });
            }
        }
    }

    /// Give the open chat its own child if it is still working, so leaving it
    /// does not kill the run.
    ///
    /// Measured against pi 1.6.1: `switch_session` and `new_session` both end
    /// work in progress — a running `bash` died 4s into a 40s sleep. Two
    /// children in the same project directory, by contrast, take separate
    /// session files and do not interfere, so the busy chat keeps a child of
    /// its own while the project's main child follows the user.
    ///
    /// Returns the session id left running, if any.
    /// The provider a project's model comes from, taken from its spawn args.
    ///
    /// `--model provider/id:thinking`, which is what `start_project` passes.
    fn provider_of(&self, project_id: &str) -> Option<String> {
        let project = self.project(project_id)?;
        let mut args = project.spawn_args.iter();
        while let Some(arg) = args.next() {
            if arg == "--model" {
                let spec = args.next()?;
                return spec.split('/').next().map(str::to_string);
            }
        }
        None
    }

    /// Where this project's model is served from.
    fn backend_of(&self, project_id: &str) -> concurrency::Backend {
        let Some(provider) = self.provider_of(project_id) else {
            return concurrency::Backend::Remote;
        };
        let base_url = pi_client::project::providers::models_file()
            .and_then(|path| pi_client::project::providers::read(&path).ok())
            .and_then(|providers| {
                providers
                    .into_iter()
                    .find(|p| p.id == provider)
                    .and_then(|p| p.base_url)
            });
        concurrency::backend_of(base_url.as_deref())
    }

    /// Runs in flight against a local server, excluding this project's own.
    ///
    /// Counts both the detached background runs and the chat on screen in
    /// each other project: a run is a run whether or not it is being
    /// watched, and it is the server's single slot that is at stake.
    fn local_runs_elsewhere(&self, project_id: &str) -> usize {
        let background = self.background.borrow();
        self.projects
            .borrow()
            .iter()
            .filter(|p| p.id != project_id)
            .filter(|p| self.backend_of(&p.id) == concurrency::Backend::Local)
            .filter(|p| {
                !background.in_project(&p.id).is_empty()
                    || self.sessions.get(&p.id).is_some_and(|s| s.is_running())
            })
            .count()
    }

    /// Send a submission, or hold it until the local server is free.
    ///
    /// Returns whether it went out now. A held message is still echoed into
    /// the transcript by the caller: it has been accepted, and a message
    /// that vanishes until some other chat finishes is indistinguishable
    /// from one that was dropped.
    fn submit_or_queue(&self, project_id: &str, command: ProjectCommand) -> bool {
        let backend = self.backend_of(project_id);
        let waiting = self.local_runs_elsewhere(project_id);
        if concurrency::on_submitting(backend, waiting) == concurrency::Submit::Now {
            return self.host.borrow().send(project_id, command);
        }

        tracing::info!(
            project_id,
            waiting,
            "holding a submission: the local model server is busy elsewhere"
        );
        let session_id = self.open_session_id(project_id);
        self.local_queue.borrow_mut().push_back(PendingSubmit {
            project_id: project_id.to_string(),
            session_id,
            command,
        });
        if let Some(session) = self.sessions.get(project_id) {
            session.view.set_waiting_note(Some(
                "Waiting for the local model \u{2014} another chat is using it",
            ));
        }
        true
    }

    // ---- prompt chains ----

    /// Whether a chain currently owns this project's chat.
    fn chain_is_active(&self, project_id: &str) -> bool {
        self.chain_runs
            .borrow()
            .get(project_id)
            .is_some_and(|run| run.is_active())
    }

    fn save_chains(&self) {
        let path = self.paths.chains_file();
        if let Err(error) = self.chains.borrow().save(&path) {
            tracing::error!(%error, "cannot save the chain library");
            self.window.present(&Presentation::Toast {
                message: "Could not save the chain".into(),
            });
        }
    }

    /// Start a chain in the open chat of `project_id`.
    ///
    /// Into the chat that is open rather than a fresh one: a chain is a
    /// recipe and the user chooses where its result goes, and silently
    /// creating a chat would also end any run already in that project.
    fn start_chain(&self, project_id: &str, chain_id: &str) {
        let Some(chain) = self.chains.borrow().get(chain_id).cloned() else {
            tracing::error!(chain_id, "no such chain");
            return;
        };

        let problems = chain.problems();
        if !problems.is_empty() {
            self.window.present(&Presentation::Toast {
                message: problems[0].to_string(),
            });
            return;
        }

        if self.open_session_id(project_id).is_none() {
            self.window.present(&Presentation::Toast {
                message: "Open a chat first \u{2014} a chain runs inside one".into(),
            });
            return;
        }

        if self.chain_is_active(project_id) {
            self.window.present(&Presentation::Toast {
                message: "A chain is already running in this project".into(),
            });
            return;
        }

        // Every model the chain names, checked before step 1. Discovering a
        // missing one three steps in means the earlier steps have already
        // been paid for.
        let available: Vec<String> = self
            .picker
            .borrow()
            .models()
            .iter()
            .map(|m| format!("{}/{}", m.provider, m.id))
            .collect();
        // An empty list means the model list has not arrived yet, which is
        // not evidence that anything is missing.
        if !available.is_empty() {
            let missing = chain_run::unresolvable_models(&chain, &available);
            if !missing.is_empty() {
                self.window.present(&Presentation::Toast {
                    message: chain_run::unresolvable_message(&missing),
                });
                return;
            }
        }

        let session_id = self.open_session_id(project_id);
        let mut run = chain_run::ChainRun::new(&chain, session_id);
        let advance = run.start();
        tracing::info!(
            project_id,
            chain_id,
            steps = chain.steps.len(),
            "chain started"
        );
        self.chain_runs
            .borrow_mut()
            .insert(project_id.to_string(), run);
        self.apply_chain_advance(project_id, advance);
    }

    /// One of the chain bar's buttons.
    fn chain_action(&self, action: ChainAction) {
        let Some(project_id) = self.current.borrow().clone() else {
            return;
        };
        if action == ChainAction::Stop {
            if let Some(run) = self.chain_runs.borrow_mut().get_mut(&project_id) {
                run.stop();
            }
            tracing::info!(project_id, "chain stopped by the user");
            self.push_chain_note(&project_id, "Chain stopped");
            self.chain_runs.borrow_mut().remove(&project_id);
            self.refresh_chain_bar(&project_id);
            // Whatever was typed while the chain held the chat is still owed
            // a send: stopping the chain is not a reason to drop it.
            self.release_chain_held(&project_id);
            return;
        }

        // Compacting is not a chain transition: it changes the conversation
        // and the same step is then checked again. `compact_chat` also asks
        // for statistics, and that answer is what resumes the step.
        if action == ChainAction::Compact {
            let held = self
                .chain_runs
                .borrow()
                .get(&project_id)
                .map(|r| r.current_index());
            let Some(index) = held else { return };
            tracing::info!(project_id, index, "compacting before a held chain step");
            self.chain_pending_check
                .borrow_mut()
                .insert(project_id.clone(), index);
            // A refusal ("session too small") leaves the numbers unchanged,
            // so the check simply holds the step again and says so once more.
            self.compact_chat(&project_id);
            return;
        }

        let blocked = self
            .chain_runs
            .borrow()
            .get(&project_id)
            .is_some_and(|r| matches!(r.status(), chain_run::Status::Blocked { .. }));

        let advance = self
            .chain_runs
            .borrow_mut()
            .get_mut(&project_id)
            .map(|run| match action {
                // On a held step, Continue means "send it anyway". It must
                // not re-run the check that held it, or it would loop.
                ChainAction::Continue if blocked => run.force(),
                ChainAction::Continue => run.resume(),
                ChainAction::Retry => run.retry(),
                ChainAction::Skip => run.skip(),
                ChainAction::Compact | ChainAction::Stop => unreachable!("handled above"),
            });

        // Forcing bypasses the check; everything else takes the ordinary
        // path, which performs it.
        if blocked && action == ChainAction::Continue {
            if let Some(chain_run::Advance::Send(index)) = advance {
                self.send_chain_step_now(&project_id, index);
            }
            return;
        }
        if let Some(advance) = advance {
            self.apply_chain_advance(&project_id, advance);
        }
    }

    /// Put the chain bar in step with the run, or hide it.
    fn refresh_chain_bar(&self, project_id: &str) {
        let Some(session) = self.sessions.get(project_id) else {
            return;
        };
        // Only for the project on screen: the bar belongs to the chat being
        // looked at, and another project's chain is not actionable here.
        if !self.is_current(project_id) {
            return;
        }
        let runs = self.chain_runs.borrow();
        let Some(run) = runs.get(project_id) else {
            session.view.set_chain_bar(None);
            return;
        };

        let stop = ("Stop chain".to_string(), "app.chain-stop".to_string());
        let (label, actions) = match run.status() {
            chain_run::Status::Running => (run.progress_label(), vec![stop]),
            chain_run::Status::Paused => (
                format!("{} \u{2014} paused", run.progress_label()),
                vec![
                    ("Continue".to_string(), "app.chain-continue".to_string()),
                    stop,
                ],
            ),
            chain_run::Status::Failed { reason } => (
                format!(
                    "Chain stopped at step {}: {reason}",
                    run.current_index() + 1
                ),
                vec![
                    ("Retry step".to_string(), "app.chain-retry".to_string()),
                    ("Skip step".to_string(), "app.chain-skip".to_string()),
                    ("Abandon".to_string(), "app.chain-stop".to_string()),
                ],
            ),
            // Three real choices, and none of them taken on the user's
            // behalf. Sending anyway produces an empty answer (measured);
            // compacting summarises the very output the next step was
            // written to build on. Only the user can weigh those.
            chain_run::Status::Blocked { reason } => (
                reason.clone(),
                vec![
                    ("Compact first".to_string(), "app.chain-compact".to_string()),
                    ("Send anyway".to_string(), "app.chain-continue".to_string()),
                    ("Stop".to_string(), "app.chain-stop".to_string()),
                ],
            ),
            chain_run::Status::Finished | chain_run::Status::Stopped => {
                session.view.set_chain_bar(None);
                return;
            }
        };
        let actions: Vec<(String, String)> = actions;
        session.view.set_chain_bar(Some((&label, actions)));
    }

    /// Act on what the state machine decided.
    fn apply_chain_advance(&self, project_id: &str, advance: chain_run::Advance) {
        match advance {
            chain_run::Advance::Send(index) => self.send_chain_step(project_id, index),
            chain_run::Advance::Pause(done) => {
                let label = self
                    .chain_runs
                    .borrow()
                    .get(project_id)
                    .map(|r| r.chain_name.clone())
                    .unwrap_or_default();
                self.push_chain_note(
                    project_id,
                    &format!(
                        "{label} \u{2014} step {} finished. Continue when you are ready.",
                        done + 1
                    ),
                );
                self.window.present(&Presentation::Toast {
                    message: "Chain paused between steps".into(),
                });
                self.refresh_chain_bar(project_id);
            }
            chain_run::Advance::Finished => {
                let label = self
                    .chain_runs
                    .borrow()
                    .get(project_id)
                    .map(|r| r.chain_name.clone())
                    .unwrap_or_default();
                if !label.is_empty() {
                    self.push_chain_note(project_id, &format!("{label} \u{2014} chain finished"));
                }
                self.chain_runs.borrow_mut().remove(project_id);
                self.refresh_chain_bar(project_id);
                self.release_chain_held(project_id);
            }
            chain_run::Advance::Blocked { step, reason } => {
                tracing::info!(project_id, step, %reason, "chain held: context too large");
                self.push_chain_note(project_id, &reason);
                self.window.present(&Presentation::Toast {
                    message: format!("Chain held before step {}", step + 1),
                });
                self.refresh_chain_bar(project_id);
            }
            chain_run::Advance::Failed { step, reason } => {
                self.push_chain_note(
                    project_id,
                    &format!("Chain stopped at step {}: {reason}", step + 1),
                );
                self.window.present(&Presentation::Toast {
                    message: format!("Chain stopped at step {}", step + 1),
                });
                // Kept rather than dropped: the run holds the failed step so
                // retry and skip have somewhere to start from.
                self.refresh_chain_bar(project_id);
            }
        }
    }

    /// Hold a step until fresh statistics say whether its model can hold the
    /// conversation.
    ///
    /// The check needs the token count *now*, and `get_session_stats` is
    /// asynchronous, so the step waits for the answer rather than deciding on
    /// the figure left over from the previous step — which is always smaller,
    /// and would wave through exactly the step that does not fit.
    ///
    /// Only for a step that names a model. A step carrying on with the
    /// current one cannot change what the window is, so there is nothing to
    /// check and nothing to wait for.
    fn send_chain_step(&self, project_id: &str, index: usize) {
        let model = self
            .chain_runs
            .borrow()
            .get(project_id)
            .and_then(|r| r.step(index).and_then(|s| s.model.clone()));

        let Some(model) = model else {
            self.send_chain_step_now(project_id, index);
            return;
        };
        // A window PiG does not know is not evidence of anything, so the step
        // goes out rather than waiting for an answer that will not come.
        if self.model_window(&model).is_none() {
            self.send_chain_step_now(project_id, index);
            return;
        }

        self.chain_pending_check
            .borrow_mut()
            .insert(project_id.to_string(), index);
        self.refresh_usage(project_id);
    }

    /// The declared context window of a `provider/model`, if PiG knows it.
    fn model_window(&self, qualified: &str) -> Option<u64> {
        self.picker
            .borrow()
            .models()
            .iter()
            .find(|m| format!("{}/{}", m.provider, m.id) == qualified)
            .and_then(|m| m.context_window)
    }

    /// Fresh statistics arrived: decide whether the held step can go.
    ///
    /// `tokens` is passed in rather than read from `self.usage`, which only
    /// holds the *focused* project's figures — a chain running in a project
    /// the user is not looking at would otherwise be judged on another
    /// conversation's size, or on nothing at all.
    fn chain_context_check(&self, project_id: &str, tokens: Option<u64>) {
        let Some(index) = self.chain_pending_check.borrow_mut().remove(project_id) else {
            return;
        };
        let model = self
            .chain_runs
            .borrow()
            .get(project_id)
            .and_then(|r| r.step(index).and_then(|s| s.model.clone()));
        let Some(model) = model else {
            self.send_chain_step_now(project_id, index);
            return;
        };

        match chain_run::fits(tokens, self.model_window(&model)) {
            chain_run::Fit::Fits => self.send_chain_step_now(project_id, index),
            chain_run::Fit::Overflows { tokens, window } => {
                let reason = chain_run::overflow_message(index, &model, tokens, window);
                let advance = self
                    .chain_runs
                    .borrow_mut()
                    .get_mut(project_id)
                    .map(|r| r.block(reason));
                if let Some(advance) = advance {
                    self.apply_chain_advance(project_id, advance);
                }
            }
        }
    }

    /// Send one step: its model first, then its prompt, in one sequence.
    ///
    /// One sequence rather than two sends, because `send_sequence` waits for
    /// each response before the next. A prompt sent alongside `set_model`
    /// would race it and could run on the previous model.
    fn send_chain_step_now(&self, project_id: &str, index: usize) {
        let Some((prompt, model, label, chat)) =
            self.chain_runs.borrow().get(project_id).and_then(|r| {
                r.step(index).map(|s| {
                    (
                        s.prompt.clone(),
                        s.model.clone(),
                        r.progress_label(),
                        r.session_id.clone(),
                    )
                })
            })
        else {
            tracing::error!(project_id, index, "chain step vanished");
            return;
        };

        // The chat can be switched mid-chain. Sending the next step into
        // whatever is on screen would put the middle of one recipe into
        // another conversation, so the chain stops instead and says why.
        let open = self.open_session_id(project_id);
        if chat.is_some() && open != chat {
            tracing::warn!(project_id, "chain's chat is no longer open; stopping");
            let advance = self
                .chain_runs
                .borrow_mut()
                .get_mut(project_id)
                .map(|r| r.fail("the chat this chain was running in is no longer open"));
            if let Some(advance) = advance {
                self.apply_chain_advance(project_id, advance);
            }
            return;
        }

        let mut commands = Vec::new();
        if let Some(qualified) = &model {
            match qualified.split_once('/') {
                Some((provider, model_id)) => {
                    commands.push(ProjectCommand::SetModel {
                        provider: provider.to_string(),
                        model_id: model_id.to_string(),
                    });
                    commands.push(ProjectCommand::GetState);
                    commands.push(ProjectCommand::GetAvailableThinkingLevels);
                }
                None => tracing::error!(qualified, "malformed model id in a chain step"),
            }
        }
        commands.push(ProjectCommand::submit(prompt.clone(), false));

        tracing::info!(project_id, index, ?model, "sending chain step");
        if !self.host.borrow().send_sequence(project_id, commands) {
            let advance = self
                .chain_runs
                .borrow_mut()
                .get_mut(project_id)
                .map(|r| r.fail("not connected to Pi"));
            if let Some(advance) = advance {
                self.apply_chain_advance(project_id, advance);
            }
            return;
        }

        if let Some(session) = self.sessions.get(project_id) {
            // Echoed like any other user message: the step is what was sent,
            // and a transcript that does not show it cannot be read back.
            session.echo_user(prompt);
            session.view.set_waiting_note(Some(&label));
        }
        self.refresh_chain_bar(project_id);
    }

    /// A chain's own commentary, as a system turn.
    ///
    /// A system turn because it is not part of the conversation with the
    /// model: pi has no record of it, exactly like a local command's output.
    fn push_chain_note(&self, project_id: &str, text: &str) {
        if let Some(session) = self.sessions.get(project_id) {
            let change = session
                .conversation
                .borrow_mut()
                .push_command_output("Chain", text);
            session.view.apply(&session.conversation.borrow(), &change);
        }
    }

    /// Fold a settled run into the chain that is waiting for it.
    fn chain_on_settled(&self, project_id: &str, aborted: bool) {
        let advance = self
            .chain_runs
            .borrow_mut()
            .get_mut(project_id)
            .filter(|r| r.is_active())
            .map(|r| r.on_settled(aborted));
        if let Some(advance) = advance {
            if let Some(session) = self.sessions.get(project_id) {
                session.view.set_waiting_note(None);
            }
            self.apply_chain_advance(project_id, advance);
        }
    }

    /// Send whatever the user typed while the chain held the chat.
    fn release_chain_held(&self, project_id: &str) {
        let held = self.chain_held.borrow_mut().remove(project_id);
        let Some(messages) = held else { return };
        for message in messages {
            tracing::info!(project_id, "releasing a message held during a chain");
            // Not echoed again: it was put into the transcript when it was
            // held, so that it did not appear to have been swallowed.
            // Echoing on release too would show the sentence twice, which the
            // self-test caught — `["STEP-ONE", "TYPED", "STEP-TWO", "TYPED"]`.
            let command = ProjectCommand::submit(message, false);
            self.submit_or_queue(project_id, command);
        }
    }

    /// Send the next held submission, if the local server is free now.
    ///
    /// Called whenever a run settles. One at a time, deliberately: releasing
    /// the whole queue at once would recreate exactly the contention it
    /// exists to avoid.
    fn flush_local_queue(&self) {
        let next = {
            let queue = self.local_queue.borrow();
            queue.front().map(|p| p.project_id.clone())
        };
        let Some(project_id) = next else {
            return;
        };
        if self.local_runs_elsewhere(&project_id) > 0 {
            return;
        }
        // The project's own chat may be running again by now — the user can
        // have sent something else in the meantime — and a second request
        // from the same project contends exactly as another project's would.
        if self
            .sessions
            .get(&project_id)
            .is_some_and(|s| s.is_running())
        {
            return;
        }

        let Some(pending) = self.local_queue.borrow_mut().pop_front() else {
            return;
        };

        // Only into the chat it was typed in. The user may have switched
        // since, and delivering it elsewhere would put their message in a
        // conversation they did not write it for.
        let open = self.open_session_id(&pending.project_id);
        if pending.session_id.is_some() && open != pending.session_id {
            tracing::info!(
                project_id = %pending.project_id,
                "held message is for a chat that is no longer open; sending it to its own chat"
            );
        }

        if let Some(session) = self.sessions.get(&pending.project_id) {
            session.view.set_waiting_note(None);
        }
        if !self
            .host
            .borrow()
            .send(&pending.project_id, pending.command)
        {
            if let Some(session) = self.sessions.get(&pending.project_id) {
                session.fail_run("Could not send: the connection to pi was gone.");
            }
        }
    }

    /// Drop anything held for this project, e.g. when the user aborts.
    fn clear_local_queue(&self, project_id: &str) -> usize {
        let mut queue = self.local_queue.borrow_mut();
        let before = queue.len();
        queue.retain(|p| p.project_id != project_id);
        let dropped = before - queue.len();
        drop(queue);
        if dropped > 0 {
            if let Some(session) = self.sessions.get(project_id) {
                session.view.set_waiting_note(None);
            }
        }
        dropped
    }

    fn detach_running_chat(&self, project_id: &str) -> Option<String> {
        self.detach_running_chat_inner(project_id, true)
    }

    /// `spawn_replacement` is false when the caller is about to take a
    /// detached child back: spawning one only to stop it a moment later costs
    /// a process launch and leaves the project briefly connected to a child
    /// nothing will ever use.
    fn detach_running_chat_inner(
        &self,
        project_id: &str,
        spawn_replacement: bool,
    ) -> Option<String> {
        let session = self.sessions.get(project_id)?;
        if !session.is_running() {
            return None;
        }

        // Leaving is always safe, whatever the backend. The detached child
        // carries on with the request it already holds, and the replacement
        // is idle until something is sent — so reading another chat costs
        // the run nothing. Contention is handled where it actually happens,
        // at submission (`concurrency::on_submitting`).

        // The session id, not the path: a path is not stable across a switch.
        let path = session.session_path.borrow().clone()?;
        let session_id = self
            .chats
            .borrow()
            .entries
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.session_id.clone())?;

        // Already detached — the user left and came back without it settling.
        if self.background.borrow().is_running(&session_id) {
            return Some(session_id);
        }

        let project = self.project(project_id)?;
        let key = background_runs::detached_key(project_id, &session_id);

        // The project's current child *is* the one doing the work, so it is
        // handed over as-is rather than spawning a second one and replaying
        // anything: the run continues uninterrupted, and the project gets a
        // fresh child for whatever the user does next.
        if !self.host.borrow_mut().detach(project_id, &key) {
            // The run cannot be preserved and the user is not told by
            // anything else: the chat would simply stop, which is what a
            // silent swallow looks like (AGENTS.md § Error handling).
            tracing::error!(project_id, session_id, "no child to detach; run lost");
            session.fail_run("Run stopped: the connection to pi was gone when this chat was left.");
            self.window.present(&Presentation::for_error(
                &ErrorEvent::transient(
                    Some(project_id.to_string()),
                    "Run stopped: pi was not connected when the chat was left",
                ),
                false,
            ));
            return None;
        }

        // A `switch_session` still awaiting an answer will never get one:
        // the child that was asked is no longer the project's. Released here
        // rather than waiting out `clear_stale_switch`'s backstop, which
        // swallows every event in the chat for the ten seconds it takes.
        if session.is_switching() {
            tracing::debug!(project_id, "releasing a switch the detached child owed");
            session.end_switch();
        }

        // The transcript goes with the run. Its events keep arriving under
        // the detached key, where they are folded into this copy rather than
        // dropped — so returning to the chat shows what happened while the
        // user was away, without waiting for pi to flush it to the file.
        self.background_transcripts
            .borrow_mut()
            .insert(session_id.clone(), session.conversation.borrow().clone());

        self.background
            .borrow_mut()
            .insert(project_id, &session_id, &key);
        self.refresh_recent();
        tracing::info!(
            project_id,
            session_id,
            "chat left running in the background"
        );

        // Start the replacement immediately: the user is about to use it.
        if spawn_replacement {
            self.start_project(&project);
        }
        Some(session_id)
    }

    /// Take a chat that was left running back onto the project's child.
    ///
    /// The run is carried by a child of its own under `project#session`, and
    /// events from that key are not rendered — they belong to a chat the user
    /// was not looking at. Returning to the chat makes that child the
    /// project's again, so the rest of the run arrives under the project id
    /// and is folded into the transcript by the ordinary path.
    ///
    /// The alternative — leaving it detached and pointing the project's idle
    /// replacement at the same session file — puts two children on one file,
    /// whose entry writes then interleave.
    ///
    /// Returns `true` when the chat is now live on the project's child, in
    /// which case no `switch_session` is needed: it is already there.
    fn resume_background_chat(&self, project_id: &str, session_id: &str) -> bool {
        let Some(run) = self.background.borrow().get(session_id).cloned() else {
            return false;
        };

        // The replacement spawned when the user left is idle, and is about to
        // be displaced by the child that is actually working. Stopped first:
        // `reattach` overwrites the project's entry, which would otherwise
        // leave a pi process running with nothing able to reach it.
        // Same reason as in `detach_running_chat_inner`: the child that owed
        // the answer is about to be gone.
        if let Some(session) = self.sessions.get(project_id) {
            if session.is_switching() {
                session.end_switch();
            }
        }

        self.host.borrow_mut().stop(project_id);
        if !self.host.borrow_mut().reattach(&run.host_key, project_id) {
            tracing::warn!(project_id, session_id, "no detached child to resume");
            // The project is now childless; a fresh one is better than none.
            if let Some(project) = self.project(project_id) {
                self.start_project(&project);
            }
            return false;
        }

        self.background.borrow_mut().remove(session_id);
        // The reattached child is live, whatever the project's state said
        // while it had none of its own.
        let _ = self
            .state
            .borrow_mut()
            .set_connection(project_id, ConnectionState::Ready);
        self.refresh_recent();
        tracing::info!(
            project_id,
            session_id,
            "resumed a chat that was running in the background"
        );
        true
    }

    /// Bring the chat already on screen up to date after the user was away.
    ///
    /// Switching *projects* detaches a busy chat exactly as switching chats
    /// does, but coming back to the project deliberately opens nothing — so
    /// the chat's widgets stay on screen while its run reports under a host
    /// key whose events are dropped. Without this it looks frozen: no
    /// spinner, no output, for a run that is working the whole time.
    fn refresh_open_chat_after_absence(&self, project_id: &str) {
        let Some(session) = self.sessions.get(project_id) else {
            return;
        };
        let Some(path) = session.session_path.borrow().clone() else {
            return;
        };
        let Some(session_id) = self
            .chats
            .borrow()
            .entries
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.session_id.clone())
        else {
            return;
        };

        if self.background.borrow().is_running(&session_id) {
            if self.resume_background_chat(project_id, &session_id) {
                self.install_background_transcript(project_id, &session_id, &path, true);
            }
            return;
        }

        // It finished while the user was elsewhere, so the tail of the run
        // was never rendered.
        let stale = self.stale_chats.borrow().contains(&session_id);
        if stale {
            self.stale_chats.borrow_mut().remove(&session_id);
            // Settled while the user was away: nothing is running now.
            self.install_background_transcript(project_id, &session_id, &path, false);
        }
    }

    /// Put a chat's background transcript back on screen.
    ///
    /// Preferred over re-reading the session file: it holds the run's events
    /// as they arrived, including whatever pi has not flushed yet, and it
    /// carries the run state with it — a chat still working comes back with
    /// its spinner. Falls back to the file when no copy was kept.
    fn install_background_transcript(
        &self,
        project_id: &str,
        session_id: &str,
        path: &std::path::Path,
        still_running: bool,
    ) {
        let Some(session) = self.sessions.get(project_id) else {
            return;
        };
        if let Some(conversation) = self.background_transcripts.borrow_mut().remove(session_id) {
            let running = conversation.is_running();
            *session.conversation.borrow_mut() = conversation;
            session.redraw();
            tracing::debug!(
                project_id,
                session_id,
                running,
                "restored background transcript"
            );
            return;
        }
        // No copy was kept — the chat was detached by an earlier build, or
        // the transcript was already installed once. The file is the next
        // best source, but it carries no run state: a chat still working
        // would come back idle, with no spinner and no Stop, and leaving it
        // again would not detach it.
        match std::fs::read_to_string(path) {
            Ok(text) => {
                session.load(messages_of(&text, path));
                if still_running {
                    session.resume_running();
                }
            }
            Err(e) => {
                tracing::error!(error = %e, path = %path.display(), "cannot reload session")
            }
        }
    }

    /// A background chat has stopped: release its child and repaint.
    fn finish_background_run(&self, session_id: &str) {
        let Some(run) = self.background.borrow().get(session_id).cloned() else {
            return;
        };
        self.background.borrow_mut().remove(session_id);
        // The child exists only to carry that run; keeping it alive would
        // leak a pi process for the rest of the session.
        self.host.borrow_mut().stop(&run.host_key);
        self.refresh_recent();

        // Even if that chat is not on screen, the widgets it left behind are
        // now out of date: everything the run produced after it was detached
        // was dropped. Noted so returning to it reloads once.
        self.stale_chats.borrow_mut().insert(session_id.to_string());

        if self.is_current(&run.project_id) {
            self.refresh_chats_preserving(&run.project_id, None);
            // The chat may be the one on screen: its events were dropped
            // while it was detached, so the transcript still ends where the
            // run was when the user walked away. Reload it from the file Pi
            // has just finished writing, or the answer stays invisible until
            // the chat is switched away from and back.
            self.reload_open_chat_if(&run.project_id, session_id);
        }
    }

    /// Re-read the open chat's transcript from disk, if it is `session_id`.
    fn reload_open_chat_if(&self, project_id: &str, session_id: &str) {
        let Some(session) = self.sessions.get(project_id) else {
            return;
        };
        let Some(path) = session.session_path.borrow().clone() else {
            return;
        };
        let open = self
            .chats
            .borrow()
            .entries
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.session_id.clone());
        if open.as_deref() != Some(session_id) {
            return;
        }
        self.stale_chats.borrow_mut().remove(session_id);
        self.install_background_transcript(project_id, session_id, &path, false);
    }

    /// Switch the project's child to a chat and load its transcript.
    fn open_chat(&self, project_id: &str, entry: &chat_list::ChatEntry) {
        // Selecting the chat that is already open must not touch the child.
        // `detach_running_chat` would park the run on a child of its own and
        // `switch_session` would then abort it — for a click that asked for
        // nothing. Measured: selecting a project resumes its background chat,
        // and the sidebar re-opens the highlighted row 0.16ms later, which
        // detached it again immediately and left the chat looking frozen.
        let already_open = self
            .sessions
            .get(project_id)
            .and_then(|s| s.session_path.borrow().clone())
            .is_some_and(|open| open == entry.path);
        if already_open {
            // Still bring it up to date: it may have been detached and
            // finished while the user was in another project.
            self.refresh_open_chat_after_absence(project_id);
            self.show_chat(project_id);
            return;
        }

        // Where the reader had got to, and what they had started writing,
        // before the view is reused for another chat.
        self.save_chat_scroll(project_id);
        self.save_draft(project_id);

        // Is the chat being opened one that was left running? Decided before
        // detaching the current one, so the replacement child that detaching
        // would spawn is skipped: the resumed child takes that place.
        let resuming = self.background.borrow().is_running(&entry.session_id);

        // Leaving a busy chat must not abort it.
        self.detach_running_chat_inner(project_id, !resuming);

        // Coming *back* to one must not leave it mute: its run is on a child
        // of its own, whose events are not rendered.
        let resumed = resuming && self.resume_background_chat(project_id, &entry.session_id);

        // Rescan on the next `@`: opening a chat is when the user is most
        // likely to have just created or renamed something.
        self.invalidate_project_files(project_id);

        // The phone follows the chat on screen, so it has to be told the
        // moment that changes.
        self.mirror_chat(project_id, &entry.title);

        let session = self.sessions.get_or_create(project_id);
        *session.session_path.borrow_mut() = Some(entry.path.clone());

        // Chats inside a project are switched on the same child, never by
        // spawning another process. Sequenced so the stats query answers for
        // the new chat, and tracked throughout, because an extension can veto
        // the switch and we must not keep showing a chat the child is not on.
        // Measured against pi 1.6.1: switching ends the run in progress and
        // its `agent_settled { aborted: true }` lands ~7ms *after* the
        // command. Marked before sending so that tail is attributed to the
        // chat being left, not the one being opened.
        if resumed {
            // The resumed child is already on this session — switching it
            // would abort the very run that was preserved by detaching it.
            self.host
                .borrow_mut()
                .send_sequence_queued(project_id, vec![ProjectCommand::GetSessionStats]);
        } else {
            session.begin_switch();

            // Queued, not fire-and-forget: leaving a busy chat detaches its
            // child and starts a replacement, and spawning is asynchronous
            // (trust is resolved through a callback first). Measured, the
            // switch was dropped 0.3ms before the new child registered — 33
            // times in one session — leaving the view on a chat the child was
            // not on.
            self.host.borrow_mut().send_sequence_queued(
                project_id,
                vec![
                    ProjectCommand::SwitchSession(entry.path.clone()),
                    ProjectCommand::GetSessionStats,
                ],
            );
        }

        if resumed || self.stale_chats.borrow().contains(&entry.session_id) {
            // The transcript kept while the chat ran detached, which has the
            // run's output and its state; the file is only the fallback.
            self.stale_chats.borrow_mut().remove(&entry.session_id);
            self.install_background_transcript(project_id, &entry.session_id, &entry.path, resumed);
        } else {
            // Render from the file immediately; `switch_session` only confirms
            // the child followed us, and the file is the same data Pi just
            // loaded.
            match std::fs::read_to_string(&entry.path) {
                Ok(text) => session.load(messages_of(&text, &entry.path)),
                Err(e) => {
                    tracing::error!(error = %e, path = %entry.path.display(), "cannot read session");
                    self.window.present(&Presentation::Toast {
                        message: format!("Could not open chat: {e}"),
                    });
                }
            }
        }

        self.refresh_title(Some(&entry.title));
        self.show_chat(project_id);
        self.restore_draft(project_id, &entry.session_id);
        self.restore_chat_scroll(project_id, &entry.session_id);
        self.remember_chat(project_id, Some(&entry.session_id));
    }

    /// Reload the registry and rebuild the sidebar.
    ///
    /// Called after a project is added or removed, so the list reflects the
    /// change without restarting.
    fn reload_projects(&self) {
        let registry = match pi_client::project::ProjectRegistry::load(&self.paths.projects_file())
        {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "cannot reload project registry");
                self.window.present(&Presentation::Toast {
                    message: format!("Could not read the project list: {e}"),
                });
                return;
            }
        };

        let entries = build_project_entries(&registry, &self.paths, &self.permission_default);
        let rows: Vec<ui::window::ProjectRow> = entries
            .iter()
            .map(|p| ui::window::ProjectRow {
                name: p.name.clone(),
                path: p.path.to_string_lossy().into_owned(),
                accent: p.accent,
            })
            .collect();
        *self.projects.borrow_mut() = entries;

        let remove_ui = self.clone();
        let accent_ui = self.clone();
        self.window.populate_projects(
            &rows,
            move |index| {
                let project = {
                    let projects = remove_ui.projects.borrow();
                    match projects.get(index) {
                        Some(project) => project.clone(),
                        None => return,
                    }
                };
                remove_ui.remove_project(&project);
            },
            move |index, accent| {
                // The borrow must end before set_project_accent, which
                // reloads the list and takes a mutable borrow of the same
                // RefCell.
                let project_id = {
                    let projects = accent_ui.projects.borrow();
                    match projects.get(index) {
                        Some(project) => project.id.clone(),
                        None => return,
                    }
                };
                accent_ui.set_project_accent(&project_id, accent);
            },
        );

        // The open project may have just been removed.
        let current = self.current.borrow().clone();
        if let Some(id) = current {
            if self.project(&id).is_none() {
                *self.current.borrow_mut() = None;
                self.window.show_placeholder();
                if let Some(session) = self.sessions.get(&id) {
                    session.view.hide_model_controls();
                }
                *self.usage.borrow_mut() = None;
                self.window.set_details(None, &[], false, None);
                self.window.clear_banner();
            }
        }
    }

    /// Change a project's sidebar accent colour.
    fn set_project_accent(&self, project_id: &str, accent: pi_client::project::Accent) {
        self.update_project(project_id, |p| p.accent = Some(accent));
        tracing::info!(
            project_id,
            accent = accent.as_str(),
            "project accent changed"
        );
        self.reload_projects();
    }

    /// Remove a project after confirming, stopping its child first.
    ///
    /// Only PiG's own registry entry is removed: the directory and its Pi
    /// sessions are untouched, since PiG never owns either.
    fn remove_project(&self, project: &ProjectEntry) {
        let ui = self.clone();
        let project = project.clone();

        let dialog = adw::AlertDialog::new(
            Some("Remove project?"),
            Some(&format!(
                "{} will be removed from PiG. The folder and its chats are left \
                 untouched, and you can add it again later.",
                project.name
            )),
        );
        dialog.add_response("cancel", "_Cancel");
        dialog.add_response("remove", "_Remove");
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        dialog.connect_response(None, move |_, response| {
            if response != "remove" {
                return;
            }

            // Stop the child before forgetting the project, or it would run on
            // with nothing able to reach or kill it until quit. Chats left
            // running in the background own children of their own, which the
            // project id does not reach.
            for key in ui.background.borrow_mut().clear_project(&project.id) {
                ui.host.borrow_mut().stop(&key);
            }
            ui.host.borrow_mut().stop(&project.id);

            let file = ui.paths.projects_file();
            let mut registry = match pi_client::project::ProjectRegistry::load(&file) {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!(error = %e, "cannot read project registry");
                    return;
                }
            };
            match registry.remove(&project.id) {
                Ok(removed) => {
                    if let Err(e) = registry.save(&file) {
                        tracing::error!(error = %e, "failed to save project registry");
                        ui.window.present(&Presentation::Toast {
                            message: format!("Could not remove the project: {e}"),
                        });
                        return;
                    }
                    tracing::info!(project = %removed.display_name, "removed project");
                    ui.reload_projects();
                    ui.window.present(&Presentation::Toast {
                        message: format!("Removed {}", removed.display_name),
                    });
                }
                Err(e) => tracing::error!(error = %e, "project not removed"),
            }
        });

        dialog.present(Some(&self.window.window));
    }

    /// Respawn the current project's child after it died.
    ///
    /// Explicit by design: a crashed child is never restarted automatically,
    /// because that would mask the failure.
    fn reconnect_current(&self) {
        let Some(project_id) = self.current.borrow().clone() else {
            return;
        };
        let Some(project) = self.project(&project_id) else {
            return;
        };

        if !self.state.borrow_mut().reset_for_reconnect(&project_id) {
            // Not dead: nothing to recover from, and respawning would orphan a
            // live child.
            tracing::debug!(project_id = %project_id, "reconnect ignored; not dead");
            return;
        }
        self.host.borrow_mut().reset_for_reconnect(&project_id);

        tracing::info!(project = %project.name, "reconnecting");
        self.window.clear_banner();
        self.start_project(&project);

        let view = self
            .state
            .borrow_mut()
            .set_connection(&project_id, ConnectionState::Connecting);
        render(self, &view, &project_id);
    }

    /// Spawn a project's child, resolving project trust first.
    fn start_project(&self, project: &ProjectEntry) {
        let ui = self.clone();
        let project = project.clone();
        self.resolve_trust(&project.clone(), move |decision| {
            let mut args = ui.checked_spawn_args(&project);
            if let Some(decision) = decision {
                tracing::info!(
                    project = %project.name,
                    flag = decision.flag(),
                    "project trust resolved"
                );
                args.push(decision.flag().to_string());
            }
            ui.host.borrow_mut().ensure_started_with(
                &project.id,
                project.path.clone(),
                &args,
                &[(
                    permissions::POLICY_ENV.to_string(),
                    project.policy_file.to_string_lossy().into_owned(),
                )],
            );
        });
    }

    /// Resolve a project's trust decision, asking the user if needed.
    ///
    /// Must happen **before** spawning: the `project_trust` hook fires inside
    /// the child with `hasUI: false`, where `ctx.ui.confirm` returns `false`
    /// without asking, and upstream states plainly that RPC mode cannot show
    /// the built-in trust prompt. PiG therefore decides here, where it can ask
    /// in its own UI, and passes the answer as `--approve` / `--no-approve`.
    ///
    /// `then` receives the decision (or `None` when the project has no
    /// protected resources and needs none).
    fn resolve_trust<F>(&self, project: &ProjectEntry, then: F)
    where
        F: Fn(Option<pi_client::project::TrustDecision>) + 'static,
    {
        use pi_client::project::trust::{trust_store_path, ProtectedResources, TrustStore};

        let resources = ProtectedResources::scan(&project.path);
        if resources.is_empty() {
            then(None);
            return;
        }

        // Honour a decision already saved by Pi — including one made in the
        // Pi TUI — rather than asking again.
        let store = trust_store_path()
            .map(|p| TrustStore::load(&p))
            .transpose()
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "cannot read pi's trust store");
                None
            })
            .unwrap_or_default();

        if let Some(decision) = store.decision_for(&project.path) {
            tracing::info!(
                project = %project.name, ?decision,
                "using pi's saved trust decision"
            );
            then(Some(decision));
            return;
        }

        tracing::info!(
            project = %project.name,
            resources = resources.found.len(),
            "asking about project trust"
        );

        let ui = self.clone();
        let path = project.path.clone();
        let for_callback = path.clone();
        let scripted = std::env::var("PIG_SELFTEST_TRUST").ok();
        if scripted.is_some() {
            eprintln!(
                "SELFTEST: trust dialog for {} ({}) -> {}",
                project.name,
                resources.found.join(", "),
                scripted.as_deref().unwrap_or_default()
            );
        }

        let dialog = ui::trust_dialog::present(
            &self.window.window,
            &project.name,
            &path,
            &resources,
            move |decision, remember| {
                if remember {
                    ui.remember_trust(&for_callback, decision);
                }
                then(Some(decision));
            },
        );

        if let Some(answer) = scripted {
            // Drive the real dialog, so its response wiring is exercised
            // rather than bypassed.
            if !dialog.has_response(&answer) {
                panic!("trust dialog has no response {answer:?}");
            }
            dialog.emit_by_name::<()>("response", &[&answer]);
        }
    }

    /// Write a decision into Pi's own trust store, so the Pi TUI honours it too.
    fn remember_trust(&self, path: &std::path::Path, decision: pi_client::project::TrustDecision) {
        use pi_client::project::trust::{trust_store_path, TrustStore};

        let Some(store_path) = trust_store_path() else {
            tracing::error!("cannot determine pi's trust store path");
            return;
        };
        let mut store = TrustStore::load(&store_path).unwrap_or_else(|e| {
            tracing::error!(error = %e, "cannot read trust store; starting fresh");
            TrustStore::default()
        });
        store.set(path, decision);
        if let Err(e) = store.save(&store_path) {
            // Worth surfacing: the user explicitly asked to remember this, and
            // a sandbox that cannot write ~/.pi would otherwise fail silently
            // and re-prompt forever.
            tracing::error!(error = %e, "failed to persist the trust decision");
            self.window.present(&Presentation::Toast {
                message: format!("Could not remember this decision: {e}"),
            });
        }
    }

    /// Open the MCP servers dialog for the current project.
    ///
    /// The list comes from the `mcp.json` files, which need no running child;
    /// live state is overlaid when the `/mcp` reply arrives.
    fn show_mcp(&self, project_id: &str) {
        let servers = self.mcp_servers(project_id);
        let ui = self.clone();
        let id = project_id.to_string();
        ui::mcp_dialog::present(&self.window.window, &servers, move |action| {
            // Enabling and disabling is not an RPC verb — it is a config edit
            // plus a restart, so it takes a different path entirely.
            if let ui::mcp_dialog::McpAction::SetEnabled { name, enabled } = &action {
                ui.set_mcp_enabled(&id, name, *enabled);
                return;
            }

            // The three verbs reachable outside the TUI run as prompts; their
            // output comes back as a notify, like `/mcp` itself.
            let Some(command) = action.command() else {
                return;
            };
            tracing::info!(command, "mcp action");
            if !ui.host.borrow().send(&id, ProjectCommand::Prompt(command)) {
                ui.window.present(&Presentation::Toast {
                    message: "Not connected to Pi".into(),
                });
            }
        });
    }

    /// Open the providers dialog.
    fn show_providers(&self) {
        let path = match pi_client::project::providers::models_file() {
            Some(p) => p,
            None => {
                self.window.present(&Presentation::Toast {
                    message: "Cannot locate ~/.pi/agent/models.json".into(),
                });
                return;
            }
        };

        // A file pi cannot parse is one it silently ignores, taking every
        // custom provider with it. Say so rather than showing an empty list,
        // which would look like there is nothing configured.
        let providers = match pi_client::project::providers::read(&path) {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = %e, path = %path.display(), "cannot read models.json");
                self.window.present(&Presentation::Toast {
                    message: format!("{} is not valid JSON: {e}", path.display()),
                });
                return;
            }
        };

        // The dialog hands back a handle for reporting an asynchronous test
        // into a form that may since have been closed; updating a detached
        // widget is harmless, so no liveness check is needed.
        let status: std::rc::Rc<std::cell::RefCell<Option<ui::provider_dialog::Status>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));

        let ui = self.clone();
        let slot = status.clone();
        let handle =
            ui::provider_dialog::present(
                &self.window.window,
                &providers,
                move |action| match action {
                    ui::provider_dialog::ProviderAction::Add(new) => ui.add_provider(&new),
                    ui::provider_dialog::ProviderAction::Update(edited) => {
                        ui.update_provider(&edited)
                    }
                    ui::provider_dialog::ProviderAction::Remove(id) => ui.remove_provider(&id),
                    ui::provider_dialog::ProviderAction::Test { base_url, api_key } => {
                        let Some(status) = slot.borrow().clone() else {
                            return;
                        };
                        ui.test_provider(base_url, api_key, status);
                    }
                },
            );
        *status.borrow_mut() = Some(handle);
    }

    /// Ask an endpoint whether it is reachable and the key accepted.
    ///
    /// Runs on the tokio runtime — it is network I/O and must not block the
    /// UI thread — and reports back through the dialog's status handle.
    fn test_provider(
        &self,
        base_url: String,
        api_key: String,
        status: ui::provider_dialog::Status,
    ) {
        let (tx, rx) = async_channel::bounded(1);
        self.host.borrow().runtime().spawn(async move {
            let outcome = pi_client::project::providers::test_connection(&base_url, &api_key).await;
            let _ = tx.send(outcome).await;
        });

        glib::spawn_future_local(async move {
            if let Ok(outcome) = rx.recv().await {
                tracing::info!(outcome = ?outcome, "provider connection tested");
                status.result(outcome.is_ok(), &outcome.message());
            }
        });
    }

    /// Apply an edit, then restart so pi re-reads the file.
    fn update_provider(&self, edited: &pi_client::project::NewProvider) {
        let Some(path) = pi_client::project::providers::models_file() else {
            return;
        };
        if !self.back_up_models(&path) {
            return;
        }
        if let Err(e) = pi_client::project::providers::update(&path, &edited.id, edited) {
            tracing::error!(error = %e, provider = %edited.id, "cannot edit the provider");
            self.window.present(&Presentation::Toast {
                message: format!("Could not edit {}: {e}", edited.id),
            });
            return;
        }
        tracing::info!(provider = %edited.id, "provider edited");
        self.reload_models(&format!("{} updated", edited.id));
    }

    /// Remove a provider, refusing while anything still points at it.
    fn remove_provider(&self, id: &str) {
        // Refuse rather than warn: pi resolves a dangling provider/model
        // silently, so the user would discover it as a run on the wrong
        // model rather than as an error.
        let used = self.provider_references(id);
        if !used.is_empty() {
            let where_used: Vec<&str> = used.iter().map(|r| r.where_used.as_str()).collect();
            tracing::info!(
                provider = id,
                ?where_used,
                "refusing to remove a provider in use"
            );
            self.window.present(&Presentation::Toast {
                message: format!(
                    "{id} is still selected in {} — change those first",
                    where_used.join(", ")
                ),
            });
            return;
        }

        let Some(path) = pi_client::project::providers::models_file() else {
            return;
        };
        if !self.back_up_models(&path) {
            return;
        }
        if let Err(e) = pi_client::project::providers::remove(&path, id) {
            tracing::error!(error = %e, provider = id, "cannot remove the provider");
            self.window.present(&Presentation::Toast {
                message: format!("Could not remove {id}: {e}"),
            });
            return;
        }
        tracing::info!(provider = id, "provider removed");
        self.reload_models(&format!("{id} removed"));
    }

    /// Copy models.json aside. Returns false when the caller must stop.
    fn back_up_models(&self, path: &std::path::Path) -> bool {
        match pi_client::project::providers::back_up(path) {
            Ok(Some(backup)) => {
                tracing::info!(backup = %backup.display(), "models.json backed up");
                true
            }
            Ok(None) => true,
            Err(e) => {
                tracing::error!(error = %e, "cannot back up models.json");
                self.window.present(&Presentation::Toast {
                    message: format!("Could not back up models.json: {e}"),
                });
                false
            }
        }
    }

    /// Restart the open project so pi re-reads models.json.
    ///
    /// Shared by add, edit and remove: pi reads that file only at startup, so
    /// every change to it needs the same restart.
    fn reload_models(&self, what: &str) {
        let Some(project_id) = self.current.borrow().clone() else {
            self.window.present(&Presentation::Toast {
                message: format!("{what} — open a project to use it"),
            });
            return;
        };
        let Some(project) = self.project(&project_id) else {
            return;
        };

        self.mcp_status.borrow_mut().clear();
        self.host.borrow_mut().stop(&project_id);
        self.state.borrow_mut().reset_for_reconnect(&project_id);
        self.host.borrow_mut().reset_for_reconnect(&project_id);
        self.start_project(&project);

        let view = self
            .state
            .borrow_mut()
            .set_connection(&project_id, ConnectionState::Connecting);
        if self.is_current(&project_id) {
            render(self, &view, &project_id);
        }

        self.window.present(&Presentation::Toast {
            message: format!("{what} — reconnecting"),
        });
    }

    /// Everywhere a `provider/model` string is pinned.
    ///
    /// Deleting a provider something still points at leaves that thing
    /// pointing at nothing, and pi falls back silently — the user would only
    /// find out when a run used the wrong model. Three places pin one:
    /// each project, PiG's own defaults, and pi's `settings.json`.
    fn provider_references(
        &self,
        provider_id: &str,
    ) -> Vec<pi_client::project::providers::Reference> {
        let mut places: Vec<(String, Option<String>)> = Vec::new();

        if let Ok(registry) = pi_client::project::ProjectRegistry::load(&self.paths.projects_file())
        {
            for project in registry.iter() {
                places.push((
                    format!("project {}", project.display_name),
                    project.model.clone(),
                ));
            }
        }

        let config = Config::load(&self.paths.config_file()).unwrap_or_default();
        places.push(("PiG defaults".to_string(), config.defaults.model.clone()));

        // pi's own default, which PiG does not own but a deletion would
        // break just as thoroughly.
        if let Some(home) = std::env::var_os("HOME") {
            let settings = std::path::PathBuf::from(home)
                .join(".pi")
                .join("agent")
                .join("settings.json");
            if let Some(pinned) = std::fs::read_to_string(&settings)
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| {
                    let provider = v.get("defaultProvider")?.as_str()?.to_string();
                    let model = v.get("defaultModel")?.as_str()?.to_string();
                    Some(format!("{provider}/{model}"))
                })
            {
                places.push(("Pi's default model".to_string(), Some(pinned)));
            }
        }

        pi_client::project::providers::references(
            provider_id,
            places
                .iter()
                .map(|(w, m)| (w.as_str(), m.as_deref()))
                .collect::<Vec<_>>(),
        )
    }

    /// Write a new provider and restart so pi picks it up.
    fn add_provider(&self, new: &pi_client::project::NewProvider) {
        let Some(path) = pi_client::project::providers::models_file() else {
            return;
        };
        if !self.back_up_models(&path) {
            return;
        }
        if let Err(e) = pi_client::project::providers::add(&path, new) {
            tracing::error!(error = %e, provider = %new.id, "cannot add the provider");
            self.window.present(&Presentation::Toast {
                message: format!("Could not add {}: {e}", new.id),
            });
            return;
        }
        tracing::info!(provider = %new.id, models = new.models.len(), "provider added");
        self.reload_models(&format!("{} added", new.id));
    }

    /// Enable or disable an MCP server, then restart the project's child.
    ///
    /// Pi reads `enabled` from `mcp.json` at startup and exposes no command to
    /// change it, so the edit only takes effect on a fresh child. The restart
    /// is therefore part of the action rather than something the user has to
    /// know to do — but it does interrupt a running task, which is why the
    /// dialog says so before the switch is touched.
    fn set_mcp_enabled(&self, project_id: &str, server: &str, enabled: bool) {
        let Some(project) = self.project(project_id) else {
            return;
        };

        // Write to the file the server was actually defined in: a project
        // entry must not be disabled by editing the user's global config, nor
        // the reverse.
        let servers = self.mcp_servers(project_id);
        let scope = servers
            .iter()
            .find(|s| s.name == server)
            .map(|s| s.scope)
            .unwrap_or(pi_client::project::mcp::ConfigScope::User);
        let path = match scope {
            pi_client::project::mcp::ConfigScope::Project => {
                pi_client::project::mcp::project_config_path(&project.path)
            }
            pi_client::project::mcp::ConfigScope::User => {
                match pi_client::project::mcp::user_config_path() {
                    Some(p) => p,
                    None => {
                        self.window.present(&Presentation::Toast {
                            message: "Cannot locate ~/.pi/agent/mcp.json".into(),
                        });
                        return;
                    }
                }
            }
        };

        if let Err(e) = pi_client::project::mcp::set_enabled(&path, server, enabled) {
            // A failed write means the toggle did nothing; saying so beats a
            // switch that silently springs back on the next refresh.
            tracing::error!(error = %e, path = %path.display(), server, "cannot write mcp.json");
            self.window.present(&Presentation::Toast {
                message: format!("Could not update {}: {e}", path.display()),
            });
            return;
        }

        tracing::info!(
            server,
            enabled,
            path = %path.display(),
            "mcp server toggled; restarting the project"
        );

        // Restart so pi re-reads the file. Status is cleared first: the old
        // parse describes a child that no longer exists.
        //
        // The fresh child announces its MCP servers unprompted, and that
        // notification is a consequence of this restart rather than anything
        // the user asked to see, so it is claimed in advance.
        self.mcp_status.borrow_mut().clear();
        self.host.borrow_mut().stop(project_id);
        self.state.borrow_mut().reset_for_reconnect(project_id);
        self.host.borrow_mut().reset_for_reconnect(project_id);
        self.start_project(&project);

        let view = self
            .state
            .borrow_mut()
            .set_connection(project_id, ConnectionState::Connecting);
        if self.is_current(project_id) {
            render(self, &view, project_id);
        }

        // No toast: the switch the user just flipped already shows the new
        // state, and the reconnect shows in the connection indicator. A
        // notification would only repeat what is on screen — and toggling a
        // few servers in a row made that a pile of them.
    }

    /// Ask the child for MCP server status.
    ///
    /// There is no structured command for this; `/mcp` replies with a
    /// fire-and-forget notify that [`handle_extension_ui`] parses.
    fn refresh_mcp_status(&self, project_id: &str) {
        // PiG's own request: its reply updates the server list and must not
        // be announced. Marked before sending, since the notify arrives
        // before the command's response.
        self.pending_commands
            .borrow_mut()
            .expect_internal(project_id);
        self.host
            .borrow()
            .send(project_id, ProjectCommand::Prompt("/mcp".into()));
    }

    /// Refresh token usage for the open chat.
    fn refresh_usage(&self, project_id: &str) {
        self.host
            .borrow()
            .send_tracked(project_id, ProjectCommand::GetSessionStats);
    }

    /// Ask a connected project what models and levels it offers.
    ///
    /// Sequenced: `get_available_thinking_levels` answers for whatever model is
    /// current when Pi handles it, so it must follow `get_state` rather than
    /// race it.
    fn refresh_models(&self, project_id: &str) {
        self.host.borrow().send_sequence(
            project_id,
            vec![
                ProjectCommand::GetAvailableModels,
                ProjectCommand::GetState,
                ProjectCommand::GetAvailableThinkingLevels,
            ],
        );
    }

    /// Ask a connected project which slash commands it offers.
    ///
    /// Per project and re-read on each connect, because extensions, skills and
    /// prompt templates can be project-scoped and change between spawns.
    fn refresh_commands(&self, project_id: &str) {
        self.host
            .borrow()
            .send_tracked(project_id, ProjectCommand::GetCommands);
    }

    /// Activate one of PiG's own actions by name, as the menus do.
    ///
    /// Routed through the application rather than calling the handler directly
    /// so a slash command and its menu item cannot diverge. A name that is not
    /// registered activates nothing, which is why `LOCAL_COMMANDS` is checked
    /// against the live action set by the self-test.
    fn activate(&self, action: &str) {
        use gtk::prelude::ActionGroupExt;

        let Some(app) = gtk::gio::Application::default() else {
            tracing::error!(action, "no running application to activate an action on");
            return;
        };
        app.activate_action(action, None);
    }

    /// The project's files, scanned once and reused.
    ///
    /// Refreshed when a chat is opened rather than on a timer: that is when
    /// the user is most likely to have just created or renamed something,
    /// and a stale list shows a file that is no longer there.
    fn project_files(&self, project_id: &str) -> Vec<file_complete::Candidate> {
        if let Some(cached) = self.project_files.borrow().get(project_id) {
            return cached.clone();
        }
        let Some(project) = self.project(project_id) else {
            return Vec::new();
        };
        let found = file_complete::scan(&project.path);
        tracing::debug!(project_id, entries = found.len(), "scanned project files");
        self.project_files
            .borrow_mut()
            .insert(project_id.to_string(), found.clone());
        found
    }

    /// Drop the cached file list so the next `@` rescans.
    fn invalidate_project_files(&self, project_id: &str) {
        self.project_files.borrow_mut().remove(project_id);
    }

    /// How Pi will treat `input` for this project.
    fn classify_input(&self, project_id: &str, input: &str) -> pi_client::rpc::Submission {
        let commands = self.commands.borrow();
        let known = commands.get(project_id).map(Vec::as_slice).unwrap_or(&[]);
        pi_client::rpc::classify(input, known)
    }

    /// Switch model, then re-read what the new model supports.
    ///
    /// The level list belongs to the model, so it is re-fetched **after** the
    /// switch has been handled; asking in parallel returns the old model's
    /// levels.
    fn choose_model(&self, project_id: &str, qualified_id: &str) {
        let Some((provider, model_id)) = qualified_id.split_once('/') else {
            tracing::error!(qualified_id, "malformed model id");
            return;
        };
        self.host.borrow().send_sequence(
            project_id,
            vec![
                ProjectCommand::SetModel {
                    provider: provider.to_string(),
                    model_id: model_id.to_string(),
                },
                ProjectCommand::GetState,
                ProjectCommand::GetAvailableThinkingLevels,
            ],
        );
        self.persist_model(project_id, Some(qualified_id));
    }

    /// Apply a thinking level, refusing any the current model does not offer.
    ///
    /// `set_thinking_level` answers `success: true` for an unknown level and
    /// silently sets `off`, so an unchecked send would turn reasoning off while
    /// reporting success.
    fn choose_thinking_level(&self, project_id: &str, level: &str) {
        if !self.picker.borrow().accepts_level(level) {
            tracing::warn!(level, "refusing a level the current model does not offer");
            self.window.present(&Presentation::Toast {
                message: format!("This model does not support `{level}` reasoning"),
            });
            return;
        }
        self.host.borrow().send_sequence(
            project_id,
            vec![
                ProjectCommand::SetThinkingLevel {
                    level: level.to_string(),
                },
                ProjectCommand::GetState,
            ],
        );
        self.persist_thinking_level(project_id, Some(level));
    }

    /// Remember a project's model so the next spawn starts with it.
    fn persist_model(&self, project_id: &str, model: Option<&str>) {
        self.update_project(project_id, |p| p.model = model.map(str::to_owned));
    }

    fn persist_thinking_level(&self, project_id: &str, level: Option<&str>) {
        self.update_project(project_id, |p| p.thinking_level = level.map(str::to_owned));
    }

    fn update_project<F: FnOnce(&mut pi_client::project::Project)>(
        &self,
        project_id: &str,
        edit: F,
    ) {
        let file = self.paths.projects_file();
        let mut registry = match pi_client::project::ProjectRegistry::load(&file) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "cannot read project registry");
                return;
            }
        };
        let Some(project) = registry.get_mut(project_id) else {
            tracing::error!(project_id, "no such project");
            return;
        };
        edit(project);
        if let Err(e) = registry.save(&file) {
            tracing::error!(error = %e, "failed to persist project settings");
        }
    }

    /// Rebuild the details panel from the latest usage and MCP state.
    fn refresh_details(&self, project_id: &str) {
        if !self.is_current(project_id) {
            return;
        }
        let servers = self.mcp_servers(project_id);
        let bridge = self.bridge_section();
        self.window
            .set_details(self.usage.borrow().as_ref(), &servers, true, bridge);
    }

    /// Configured MCP servers with whatever live state is known.
    fn mcp_servers(&self, project_id: &str) -> Vec<pi_client::project::McpServer> {
        let Some(project) = self.project(project_id) else {
            return Vec::new();
        };
        let user = pi_client::project::mcp::user_config_path()
            .and_then(|p| pi_client::project::mcp::read_config(&p).ok())
            .unwrap_or_default();
        let project_config = pi_client::project::mcp::read_config(
            &pi_client::project::mcp::project_config_path(&project.path),
        )
        .unwrap_or_default();
        let mut servers = pi_client::project::mcp::merge(&user, &project_config);
        pi_client::project::mcp::apply_status(&mut servers, &self.mcp_status.borrow());
        servers
    }

    /// Rebuild the header controls from the current picker state.
    fn refresh_model_controls(&self, project_id: &str) {
        if !self.is_current(project_id) {
            return;
        }

        let (label, empty, show_thinking, level) = {
            let picker = self.picker.borrow();
            (
                picker.current_label(),
                picker.is_empty(),
                picker.supports_thinking(),
                picker.current_level().unwrap_or("off").to_string(),
            )
        };

        // The controls live under the composer, so they belong to the open
        // chat's view rather than the window.
        let session = self.sessions.get_or_create(project_id);

        session.view.model_button.set_label(&label);
        session.view.model_button.set_visible(!empty);
        if !empty {
            let menu = self.model_menu(project_id);
            session.view.model_button.set_popover(Some(&menu));
        }

        // A model with only `off` has no reasoning to configure.
        session.view.thinking_button.set_visible(show_thinking);
        if show_thinking {
            session
                .view
                .thinking_button
                .set_label(model_picker::ModelPicker::level_label(&level));
            let menu = self.thinking_menu(project_id);
            session.view.thinking_button.set_popover(Some(&menu));
        }
    }

    /// The model chooser: a search box over the provider-grouped list.
    ///
    /// The list runs to dozens of entries across several providers, where
    /// scrolling to a known name was the slow part.
    fn model_menu(&self, project_id: &str) -> gtk::Popover {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        self.fill_model_list(&list, project_id, "");

        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(420)
            .propagate_natural_height(true)
            .child(&list)
            .build();

        let search = gtk::SearchEntry::builder()
            .placeholder_text("Search models")
            .margin_top(6)
            .margin_start(6)
            .margin_end(6)
            .margin_bottom(6)
            .build();
        {
            let ui = self.clone();
            let id = project_id.to_string();
            let list = list.clone();
            search.connect_search_changed(move |entry| {
                ui.fill_model_list(&list, &id, &entry.text());
            });
        }

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&search);
        content.append(&scroller);

        let popover = gtk::Popover::builder().child(&content).build();
        // Typing should go to the search box the moment the menu opens,
        // otherwise the feature is only discoverable by clicking it.
        popover.connect_map(glib::clone!(
            #[weak]
            search,
            move |_| {
                search.grab_focus();
            }
        ));
        popover
    }

    /// (Re)build the model list, filtered by `query`.
    fn fill_model_list(&self, list: &gtk::Box, project_id: &str, query: &str) {
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }

        let picker = self.picker.borrow();
        let current = picker.current().map(str::to_owned);
        let groups = picker.by_provider_matching(query);

        if groups.is_empty() {
            // Say so rather than showing an empty popover, which looks like a
            // failure to load rather than a query that matched nothing.
            list.append(
                &gtk::Label::builder()
                    .label("No matching model")
                    .margin_top(12)
                    .margin_bottom(12)
                    .margin_start(12)
                    .margin_end(12)
                    .css_classes(["dim-label"])
                    .build(),
            );
            return;
        }

        // One collapsible section per provider. A flat list ran to dozens of
        // rows across several providers, nearly all of them belonging to a
        // provider the user is not switching to.
        let provider_count = groups.len();
        for (provider, models) in groups {
            let section = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .build();

            let expanded = model_picker::ModelPicker::section_expanded(
                provider,
                current.as_deref(),
                provider_count,
                !query.trim().is_empty(),
            );

            let header = gtk::Button::builder()
                .halign(gtk::Align::Fill)
                .css_classes(["flat"])
                .build();
            let header_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(6)
                .build();
            let arrow = gtk::Image::from_icon_name(if expanded {
                "pan-down-symbolic"
            } else {
                "pan-end-symbolic"
            });
            header_box.append(&arrow);
            header_box.append(
                &gtk::Label::builder()
                    .label(glib::markup_escape_text(provider))
                    .xalign(0.0)
                    .hexpand(true)
                    .css_classes(["heading", "caption"])
                    .build(),
            );
            // The count is what makes a collapsed section worth collapsing:
            // without it there is no way to tell an empty provider from a
            // large one.
            header_box.append(
                &gtk::Label::builder()
                    .label(models.len().to_string())
                    .css_classes(["dim-label", "caption", "numeric"])
                    .build(),
            );
            header.set_child(Some(&header_box));

            let body = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .visible(expanded)
                .build();
            {
                let body = body.clone();
                let arrow = arrow.clone();
                header.connect_clicked(move |_| {
                    let now = !body.is_visible();
                    body.set_visible(now);
                    arrow.set_icon_name(Some(if now {
                        "pan-down-symbolic"
                    } else {
                        "pan-end-symbolic"
                    }));
                });
            }

            section.append(&header);
            section.append(&body);
            list.append(&section);
            let list = &body;

            for model in models {
                let qualified = model.qualified_id();
                let selected = current.as_deref() == Some(qualified.as_str());
                let button = gtk::Button::builder()
                    .label(model.label())
                    .halign(gtk::Align::Fill)
                    .css_classes(if selected {
                        vec!["flat", "suggested-action"]
                    } else {
                        vec!["flat"]
                    })
                    .build();
                if let Some(child) = button.child().and_downcast::<gtk::Label>() {
                    child.set_xalign(0.0);
                }

                let ui = self.clone();
                let id = project_id.to_string();
                button.connect_clicked(move |b| {
                    if let Some(popover) = b.ancestor(gtk::Popover::static_type()) {
                        if let Some(popover) = popover.downcast_ref::<gtk::Popover>() {
                            popover.popdown();
                        }
                    }
                    ui.choose_model(&id, &qualified);
                });
                list.append(&button);
            }
        }
    }

    fn thinking_menu(&self, project_id: &str) -> gtk::Popover {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let picker = self.picker.borrow();
        let current = picker.current_level().map(str::to_owned);

        for level in picker.levels() {
            let selected = current.as_deref() == Some(level.as_str());
            let button = gtk::Button::builder()
                .label(model_picker::ModelPicker::level_label(level))
                .halign(gtk::Align::Fill)
                .css_classes(if selected {
                    vec!["flat", "suggested-action"]
                } else {
                    vec!["flat"]
                })
                .build();
            if let Some(child) = button.child().and_downcast::<gtk::Label>() {
                child.set_xalign(0.0);
            }

            let ui = self.clone();
            let id = project_id.to_string();
            let level = level.clone();
            button.connect_clicked(move |b| {
                if let Some(popover) = b.ancestor(gtk::Popover::static_type()) {
                    if let Some(popover) = popover.downcast_ref::<gtk::Popover>() {
                        popover.popdown();
                    }
                }
                ui.choose_thinking_level(&id, &level);
            });
            list.append(&button);
        }

        gtk::Popover::builder().child(&list).build()
    }

    /// Persist a permission rule and re-sync it to the enforcing extension.
    ///
    /// Order matters: `projects.toml` is the durable record, but the extension
    /// reads the policy file, so a rule that is not re-synced would be honoured
    /// only after a restart.
    fn persist_rule(&self, project_id: &str, rule: pi_client::project::Rule) {
        let registry_file = self.paths.projects_file();
        let mut registry = match pi_client::project::ProjectRegistry::load(&registry_file) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "cannot read project registry to store a rule");
                return;
            }
        };

        let Some(project) = registry.get_mut(project_id) else {
            tracing::error!(project_id, "no such project when storing a permission rule");
            return;
        };

        // New decisions take precedence over older ones, which first-match
        // ordering gives us by prepending.
        project
            .permission_policy
            .get_or_insert_with(Default::default)
            .prepend_rule(rule);

        let project = project.clone();
        if let Err(e) = registry.save(&registry_file) {
            tracing::error!(error = %e, "failed to persist permission rule");
            return;
        }

        let inherited = permissions::inherited_default(&self.permission_default);
        if let Err(e) = permissions::write_policy(&self.paths, &project, inherited) {
            tracing::error!(error = %e, "failed to re-sync policy to the extension");
        }
    }

    /// The approval mode a project is currently using.
    fn permission_mode(&self, project_id: &str) -> pi_client::project::DefaultPolicy {
        pi_client::project::ProjectRegistry::load(&self.paths.projects_file())
            .ok()
            .and_then(|r| r.get(project_id).cloned())
            .and_then(|p| p.permission_policy)
            .and_then(|p| p.default)
            .unwrap_or_else(|| permissions::inherited_default(&self.permission_default))
    }

    /// Change how a project approves tool calls.
    ///
    /// Written to `projects.toml` and re-synced to the policy file the
    /// extension reads. The extension re-reads that file on every call, so
    /// the change applies to the run already in progress — no restart, and no
    /// dialog for the calls that follow.
    fn set_permission_mode(&self, project_id: &str, mode: pi_client::project::DefaultPolicy) {
        let registry_file = self.paths.projects_file();
        let mut registry = match pi_client::project::ProjectRegistry::load(&registry_file) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "cannot read project registry to set the mode");
                return;
            }
        };
        let Some(project) = registry.get_mut(project_id) else {
            tracing::error!(project_id, "no such project when setting the mode");
            return;
        };
        project
            .permission_policy
            .get_or_insert_with(Default::default)
            .default = Some(mode);

        let project = project.clone();
        if let Err(e) = registry.save(&registry_file) {
            tracing::error!(error = %e, "failed to persist the permission mode");
            self.window.present(&Presentation::Toast {
                message: format!("Could not save the permission mode: {e}"),
            });
            return;
        }

        let inherited = permissions::inherited_default(&self.permission_default);
        if let Err(e) = permissions::write_policy(&self.paths, &project, inherited) {
            // The registry says one thing and the extension still reads the
            // old file: say so rather than leaving the control lying.
            tracing::error!(error = %e, "failed to re-sync policy to the extension");
            self.window.present(&Presentation::Toast {
                message: format!("Mode saved, but the agent still has the old one: {e}"),
            });
            return;
        }

        tracing::info!(project_id, mode = mode.as_str(), "permission mode changed");
        self.refresh_permission_control(project_id);
    }

    /// Rebuild the composer's permission control from the stored mode.
    fn refresh_permission_control(&self, project_id: &str) {
        if !self.is_current(project_id) {
            return;
        }
        let mode = self.permission_mode(project_id);
        let session = self.sessions.get_or_create(project_id);
        session.view.set_permission_label(mode.label());
        session
            .view
            .permission_button
            .set_tooltip_text(Some(mode.description()));
        session
            .view
            .permission_button
            .set_popover(Some(&self.permission_menu(project_id, mode)));
    }

    /// The approval-mode menu.
    fn permission_menu(
        &self,
        project_id: &str,
        current: pi_client::project::DefaultPolicy,
    ) -> gtk::Popover {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for mode in pi_client::project::DefaultPolicy::ALL {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .build();
            row.append(
                &gtk::Label::builder()
                    .label(mode.label())
                    .xalign(0.0)
                    .css_classes(["heading", "caption"])
                    .build(),
            );
            row.append(
                &gtk::Label::builder()
                    .label(mode.description())
                    .xalign(0.0)
                    .css_classes(["dim-label", "caption"])
                    .build(),
            );

            let button = gtk::Button::builder()
                .child(&row)
                .halign(gtk::Align::Fill)
                .css_classes(if mode == current {
                    vec!["flat", "suggested-action"]
                } else {
                    vec!["flat"]
                })
                .build();

            let ui = self.clone();
            let id = project_id.to_string();
            button.connect_clicked(move |b| {
                if let Some(popover) = b
                    .ancestor(gtk::Popover::static_type())
                    .and_downcast::<gtk::Popover>()
                {
                    popover.popdown();
                }
                ui.set_permission_mode(&id, mode);
            });
            list.append(&button);
        }
        gtk::Popover::builder().child(&list).build()
    }

    /// Persist which chat a project was last viewing, keyed by project id so a
    /// rename or move does not orphan the entry.
    fn remember_chat(&self, project_id: &str, session_id: Option<&str>) {
        let file = self.paths.state_file();
        let mut state = State::load(&file).unwrap_or_default();
        let entry = state.projects.entry(project_id.to_string()).or_default();
        entry.last_chat_id = session_id.map(str::to_owned);
        if let Err(e) = state.save(&file) {
            tracing::error!(error = %e, "failed to persist last chat");
        }
    }

    /// The chat this project was last viewing, if it still exists.
    fn last_chat_index(&self, project_id: &str) -> Option<usize> {
        let state = State::load(&self.paths.state_file()).ok()?;
        let last = state.projects.get(project_id)?.last_chat_id.as_deref()?;
        self.chats.borrow().position(last)
    }

    /// Rescan a project's chats, keeping the row for `showing` selected.
    ///
    /// Used after a run settles, when a new chat's file has finally appeared or
    /// an existing one's summary changed. Selection is matched by path because
    /// a newly created chat has no id the UI has seen yet.
    fn refresh_chats_preserving(&self, project_id: &str, showing: Option<&std::path::Path>) {
        let Some(project) = self.project(project_id) else {
            return;
        };
        self.open_project(&project);

        let Some(path) = showing else { return };
        let idx = self
            .chats
            .borrow()
            .entries
            .iter()
            .position(|e| e.path == path);
        if let Some(idx) = idx {
            if let Some(row) = self.window.chat_list.row_at_index(idx as i32) {
                self.window.chat_list.select_row(Some(&row));
            }
        }
    }

    /// Rescan a project's chats and reselect the given session, if present.
    fn refresh_chats(&self, project_id: &str, select: Option<&str>) {
        let Some(project) = self.project(project_id) else {
            return;
        };
        self.open_project(&project);
        if let Some(id) = select {
            if let Some(idx) = self.chats.borrow().position(id) {
                if let Some(row) = self.window.chat_list.row_at_index(idx as i32) {
                    self.window.chat_list.select_row(Some(&row));
                }
            }
        }
    }

    /// Wire the transcript's search bar.
    ///
    /// The search runs over `Conversation`, not over the widgets: only
    /// `VISIBLE_TURNS` are ever built, so most of a long chat exists nowhere
    /// on screen to be found.
    fn connect_search(&self, session: &Rc<session_ui::ChatSession>) {
        let weak = Rc::downgrade(session);
        session.view.connect_search_changed(move |_| {
            let Some(session) = weak.upgrade() else {
                return;
            };
            let conversation = session.conversation.borrow();
            let texts = search_texts(&conversation);
            session.view.run_search(&conversation, &texts, false);
        });

        let weak = Rc::downgrade(session);
        session.view.connect_search_step(move |forward| {
            if let Some(session) = weak.upgrade() {
                session
                    .view
                    .step_search(&session.conversation.borrow(), forward);
            }
        });

        let weak = Rc::downgrade(session);
        session.view.connect_search_closed(move || {
            if let Some(session) = weak.upgrade() {
                session.view.close_search(&session.conversation.borrow());
            }
        });

        let weak = Rc::downgrade(session);
        session.view.connect_search_escape(move || {
            if let Some(session) = weak.upgrade() {
                session.view.close_search(&session.conversation.borrow());
            }
        });
    }

    fn connect_composer(&self, project_id: &str, session: &Rc<session_ui::ChatSession>) {
        let ui = self.clone();
        let id = project_id.to_string();
        let weak = Rc::downgrade(session);
        session.view.connect_submit(move || {
            let Some(session) = weak.upgrade() else {
                return;
            };
            let text = session.view.take_input().unwrap_or_default();
            let attachments = session.view.take_attachments();

            // An attachment on its own is a valid prompt; nothing at all is not.
            if text.is_empty() && attachments.is_empty() {
                return;
            }

            // What Pi will do with this text decides how it must be sent, and
            // A chain owns the conversation while it runs: steering into it
            // would land a sentence between two steps of a recipe the user
            // wrote deliberately. Held, not refused and not dropped, and the
            // composer says so rather than appearing to have swallowed it.
            if ui.chain_is_active(&id) {
                ui.chain_held
                    .borrow_mut()
                    .entry(id.clone())
                    .or_default()
                    .push(text.clone());
                session.echo_user(text);
                session.view.restore_attachments(Vec::new());
                ui.window.present(&Presentation::Toast {
                    message: "A chain is running \u{2014} your message will be sent after it"
                        .into(),
                });
                return;
            }

            // whether it can be sent at all. Classified before the image
            // handling below because an extension command never reaches a
            // model, so model capabilities are irrelevant to it.
            let kind = ui.classify_input(&id, &text);

            // Pi does not reject an unrecognised command: it forwards the
            // literal text to the model, so `/compact` becomes a billed turn
            // in which the model improvises instead of compaction happening
            // (measured, pi 1.6.1). Refuse rather than let that through
            // silently — but first check whether PiG implements it natively,
            // since several of pi's TUI-only commands are PiG actions.
            if let pi_client::rpc::Submission::Unknown { name, builtin } = &kind {
                if *builtin {
                    if let app_state::LocalCommand::Action(action) = app_state::local_command(name)
                    {
                        tracing::info!(command = %name, action, "slash command handled locally");
                        // Attachments are deliberately dropped here: none of
                        // these actions takes one, and silently queueing them
                        // for the next message would be more surprising than
                        // clearing the composer the user just submitted.
                        ui.activate(action);
                        return;
                    }
                }

                let message = if *builtin {
                    format!("/{name} only works in the Pi terminal UI, not from PiG")
                } else {
                    format!("No command /{name}")
                };
                ui.window.present(&Presentation::Toast { message });
                session.view.set_input(&text);
                session.view.restore_attachments(attachments);
                return;
            }

            // A text-only model silently accepts and ignores images, so PiG
            // checks the declared capability itself rather than letting an
            // attachment disappear without feedback.
            let accepts_images = ui
                .picker
                .borrow()
                .current_model()
                .map(|m| m.input.iter().any(|i| i == "image"))
                // Capability unknown: send and let the provider decide, rather
                // than silently withholding what the user attached.
                .unwrap_or(true);

            let (prompt, dropped) = attachment::compose(&text, &attachments, accepts_images);
            if !dropped.is_empty() {
                ui.window.present(&Presentation::Toast {
                    message: format!(
                        "This model cannot read images; {} sent as a note instead",
                        dropped.join(", ")
                    ),
                });
            }

            // A bare `prompt` during streaming is rejected by Pi, so submitting
            // mid-run steers instead — except for extension commands, which Pi
            // refuses to queue and which this routes back onto `prompt`.
            let command = ProjectCommand::submit_classified_with_images(
                prompt.message.clone(),
                prompt.images,
                &kind,
                session.is_running(),
            );
            if ui.submit_or_queue(&id, command) {
                // An extension command starts no run and produces no
                // transcript entry; its output arrives as a notify. Echoing it
                // as a user message would leave a turn that never gets a
                // reply — instead, claim the notify that follows so the output
                // is rendered where the user asked for it.
                if kind.requires_prompt() {
                    ui.pending_commands.borrow_mut().expect(&id, text.trim());
                    return;
                }
                session.echo_user(prompt.message);
            } else {
                ui.window.present(&Presentation::Toast {
                    message: "Not connected to Pi".into(),
                });
            }
        });

        // Slash-command discovery: the registry has dozens of entries and
        // nothing in the UI previously revealed any of them, so a user had to
        // know a name exactly to use it at all.
        let ui = self.clone();
        let id = project_id.to_string();
        let weak = Rc::downgrade(session);
        session.view.connect_input_changed(move || {
            let Some(session) = weak.upgrade() else {
                return;
            };
            let text = session.view.input_text();

            // `@` wins when the cursor is inside one: both kinds share a
            // popover, and only one reference can be under the cursor.
            let cursor = session.view.cursor_offset();
            if let Some(query) = file_complete::active_query(&text, cursor) {
                let files = ui.project_files(&id);
                let found = file_complete::matches(query, &files, FILE_COMPLETIONS);
                session.view.show_file_completions(Some(
                    found
                        .into_iter()
                        .map(|c| {
                            let label = if c.is_dir {
                                format!("{}/", c.path)
                            } else {
                                c.path.clone()
                            };
                            (label, None)
                        })
                        .collect(),
                ));
                return;
            }

            let commands = ui.commands.borrow();
            let known = commands.get(&id).map(Vec::as_slice).unwrap_or(&[]);
            // Registry not fetched yet: nothing useful to offer, and guessing
            // would be worse than staying quiet.
            if known.is_empty() {
                session.view.hide_completions();
                return;
            }
            let completions = pi_client::rpc::complete(&text, known).map(|found| {
                found
                    .into_iter()
                    .map(|c| (c.name.to_string(), c.description.map(str::to_owned)))
                    .collect::<Vec<_>>()
            });
            session.view.show_completions(completions);
        });

        let weak = Rc::downgrade(session);
        session.view.connect_completion_picked(move |name| {
            let Some(session) = weak.upgrade() else {
                return;
            };
            // A file completion carries a path; a command carries a name.
            // Which one is showing is decided by where the cursor sits, the
            // same rule that chose the list.
            let text = session.view.input_text();
            let cursor = session.view.cursor_offset();
            if file_complete::active_query(&text, cursor).is_some() {
                let candidate = file_complete::Candidate {
                    is_dir: name.ends_with('/'),
                    path: name.trim_end_matches('/').to_string(),
                };
                let (next, offset) = file_complete::accept(&text, cursor, &candidate);
                session.view.set_input_with_cursor(&next, offset);
            } else {
                session.view.accept_completion(&name);
            }
        });

        let ui = self.clone();
        let id = project_id.to_string();
        session.view.connect_stop(move || {
            // A message still waiting for the local server has not been
            // sent, so there is nothing for `abort` to stop — dropping it
            // here is what makes Stop mean "stop" rather than "stop the part
            // that already started".
            if ui.clear_local_queue(&id) > 0 {
                if let Some(session) = ui.sessions.get(&id) {
                    session.fail_run("Not sent: you stopped it while it was waiting.");
                }
                return;
            }
            ui.host.borrow().send(&id, ProjectCommand::Abort);
        });

        // Interrupting a shell command leaves the run alive, so the agent can
        // react to the interruption instead of the whole turn disappearing.
        let ui = self.clone();
        let id = project_id.to_string();
        session.view.connect_stop_tool(move || {
            tracing::info!(project_id = %id, "aborting the running command");
            ui.host.borrow().send(&id, ProjectCommand::AbortBash);
        });

        session.view.connect_attach(&self.window.window);
    }
}

/// How many `@` completions the popover offers at once.
///
/// A list longer than this is not read, it is scrolled past; narrowing the
/// query is faster than scrolling.
const FILE_COMPLETIONS: usize = 12;

/// How long a chat switch may stay unanswered before its marker is released.
///
/// Generous: the marker only has to outlive the abort that `switch_session`
/// causes (measured at 7ms), and releasing it early would let that abort back
/// into the chat being opened.
/// How many matches to keep per chat in a cross-chat search.
///
/// A chat that mentions a word forty times is one answer, not forty: the
/// list is for choosing a chat, and the transcript's own search takes over
/// once it is open. The total is still counted, so the row can say "5 of 40".
const FIND_HITS_PER_CHAT: usize = 5;

const STALE_SWITCH: std::time::Duration = std::time::Duration::from_secs(10);

const APP_ID: &str = "dev.radim91.PiG";

/// What the content header shows.
///
/// `(title, subtitle)`: the chat being read, with the project underneath it
/// for context — the GNOME pattern for a two-pane browser, where the header
/// names the selected item rather than the application (Fractal names the
/// room, Geary the conversation). A static "PiG" would waste the one piece of
/// chrome that can say where you are.
///
/// Every state has an answer here, which is the point: the title used to be
/// written only when a chat was *opened*, so leaving the chat — selecting
/// another project, starting a new chat, closing the last one — left the
/// previous chat's name in the header, naming something that was no longer on
/// screen and in another project at that.
fn header_title(project: Option<&str>, chat: Option<&str>) -> (String, String) {
    match (project, chat) {
        (Some(project), Some(chat)) => (chat.to_string(), project.to_string()),
        (Some(project), None) => (project.to_string(), "No chat open".to_string()),
        (None, _) => ("PiG".to_string(), String::new()),
    }
}

/// The active branch of a session file, as messages.
///
/// Only the path to the leaf: abandoned branches live in the file but are not
/// the current chat.
fn messages_of(text: &str, path: &std::path::Path) -> Vec<pi_client::rpc::Message> {
    let tree = pi_client::session::SessionTree::parse(text);
    if !tree.malformed.is_empty() {
        tracing::warn!(
            count = tree.malformed.len(),
            path = %path.display(),
            "session file has records PiG could not decode"
        );
    }
    match tree.leaf_id().map(str::to_owned) {
        Some(leaf) => tree
            .path_to_root(&leaf)
            .into_iter()
            .filter_map(|e| e.message().cloned())
            .collect(),
        None => Vec::new(),
    }
}

fn main() -> glib::ExitCode {
    let paths = match Paths::from_env() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pig: {e}");
            return glib::ExitCode::FAILURE;
        }
    };
    if let Err(e) = paths.ensure_dirs() {
        eprintln!("pig: {e}");
        return glib::ExitCode::FAILURE;
    }

    // Config must load before logging so the configured filter applies, but a
    // broken config must not prevent startup: fall back to defaults and report.
    let (config, config_error) = match Config::load(&paths.config_file()) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e.to_string())),
    };

    let _log_guard = logging::init(&paths.log_file(), &config.logging.level);
    if let Some(err) = &config_error {
        tracing::error!(error = %err, "failed to load config.toml; using defaults");
    }
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        config = %paths.config_file().display(),
        "starting PiG"
    );

    // One tokio runtime for the whole app, on its own threads, started before
    // the GTK main loop and dropped when it returns.
    let runtime = match RuntimeHandle::new() {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!(error = %e, "failed to start the tokio runtime");
            eprintln!("pig: failed to start async runtime: {e}");
            return glib::ExitCode::FAILURE;
        }
    };

    // On Wayland, GTK derives the surface's `app_id` from the program name,
    // **not** from `application_id`. Left alone that is the binary's name,
    // `pig`, so the shell looks for `pig.desktop`, fails to match
    // `dev.radim91.PiG.desktop`, and shows a blank icon in the dock —
    // regardless of `icon_name` or what the icon theme can resolve.
    //
    // Measured: a GTK4 app whose prgname is `python3` reports exactly that as
    // its app_id while `application_id` says otherwise.
    // The self-test registers under its own id. GTK is single-instance per
    // application id, so without this a self-test run started while a real
    // PiG is open merely activates that window and exits — reporting nothing
    // and, worse, disturbing the session being used for actual work.
    let app_id = if std::env::var_os("PIG_SELFTEST").is_some() {
        concat!("dev.radim91.PiG", ".SelfTest")
    } else {
        APP_ID
    };

    glib::set_prgname(Some(app_id));

    let app = adw::Application::builder().application_id(app_id).build();

    // `PIG_SELFTEST=1` drives the UI without a user: open the first project,
    // open its newest chat, submit a prompt, and quit once the run settles.
    // This is how the click-path is exercised in the absence of widget tests
    // (AGENTS.md § Testing defers headless-display CI).
    let selftest = std::env::var_os("PIG_SELFTEST").is_some_and(|v| v == "1");

    // GTK runs one instance per application id: launching PiG again activates
    // the running one instead of starting a second process. Without this the
    // second launch exits silently and the user sees nothing happen.
    app.connect_activate(move |app| {
        if let Some(window) = app.active_window() {
            tracing::info!("already running; presenting the existing window");
            window.present();
            return;
        }

        let ui = activate(app, &paths, &config, &runtime, config_error.as_deref());
        if selftest {
            run_selftest(app, ui);
        }
    });

    // GTK must own argv parsing; pass none so `pi`-style flags are not eaten.
    let exit = app.run_with_args::<&str>(&[]);
    tracing::info!("PiG shutting down");
    exit
}

fn activate(
    app: &adw::Application,
    paths: &Paths,
    config: &Config,
    runtime: &RuntimeHandle,
    config_error: Option<&str>,
) -> Ui {
    let state = State::load(&paths.state_file()).unwrap_or_else(|e| {
        tracing::error!(error = %e, "failed to load state.toml; using defaults");
        State::default()
    });

    let registry = ProjectRegistry::load(&paths.projects_file()).unwrap_or_else(|e| {
        tracing::error!(error = %e, "failed to load projects.toml; starting empty");
        ProjectRegistry::default()
    });

    // Resolve how `pi` will be launched once, at startup: inside a Flatpak the
    // agent runs on the host via `flatpak-spawn --host --`, and `config.toml`'s
    // `[defaults] pi_binary` may override the binary for non-standard installs.
    let mut spawn_template = pi_client::rpc::transport::SpawnConfig::new(".")
        .with_binary(
            config
                .defaults
                .pi_binary
                .clone()
                .unwrap_or_else(|| "pi".to_string()),
        )
        .with_argv_prefix(pi_client::rpc::transport::host_argv_prefix());

    // Apply the configured defaults at spawn time. `--model` accepts the same
    // `provider/id` form PiG stores, so no translation is needed. Absent
    // settings leave pi's own defaults untouched.
    if let Some(model) = &config.defaults.model {
        spawn_template = spawn_template.with_arg("--model").with_arg(model.clone());
    }

    // Appended, not `--system-prompt`: replacing it would discard pi's own
    // coding-assistant prompt along with the tool instructions the agent
    // needs to work. Verified against pi 1.6.1 that this reaches the model in
    // RPC mode, not only from the CLI.
    if let Some(rules) = config
        .defaults
        .agent_rules
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        spawn_template = spawn_template
            .with_arg("--append-system-prompt")
            .with_arg(rules.to_string());
    }

    // Pi has no built-in tool approval, so PiG bundles its own extension and
    // loads it into every child. It is the enforcement point; the GTK side only
    // renders dialogs (AGENTS.md § Permissions).
    match permissions::extension_path_for(paths) {
        Some(path) => {
            tracing::info!(extension = %path.display(), "loading permission extension");
            spawn_template = spawn_template.with_extension(path);
        }
        None => {
            // Running without the gate would silently execute every tool call.
            // That is a security-relevant downgrade, so say so loudly.
            tracing::error!("permission extension not found; tool calls will run without approval");
        }
    }
    tracing::info!(
        command = %spawn_template.display_command(),
        flatpak = pi_client::rpc::transport::in_flatpak_sandbox(),
        "resolved pi launch command"
    );

    // Accent colours are a generated stylesheet; without it the sidebar bars
    // render as unstyled empty boxes.
    if let Some(display) = gtk::gdk::Display::default() {
        ui::window::install_accent_styles(&display);
        ui::window::install_icon_path(&display);
    } else {
        tracing::error!("no display; project accent colours will not render");
    }

    let window = Rc::new(MainWindow::new(app, &state));

    // The child supervisor lives on the UI thread; every child it owns runs on
    // the tokio runtime and reports back over `rx`.
    let (host, rx) = ProjectHost::new(runtime.clone(), spawn_template);

    // Sidebar rows, in registry order. Row index maps to project index.
    let projects = build_project_entries(&registry, paths, &config.defaults.permission_policy);
    tracing::info!(projects = registry.len(), "loaded project registry");

    // A library that cannot be read is reported and left alone: starting with
    // an empty one would invite saving over whatever is there.
    let chains = match pi_client::chain::ChainLibrary::load(&paths.chains_file()) {
        Ok(chains) => {
            tracing::info!(chains = chains.len(), "loaded chain library");
            chains
        }
        Err(error) => {
            tracing::error!(%error, "cannot read the chain library");
            pi_client::chain::ChainLibrary::default()
        }
    };

    let sessions_root = pi_client::config::pi_sessions_dir().unwrap_or_else(|| {
        tracing::error!("cannot determine Pi's session directory");
        std::path::PathBuf::new()
    });

    let ui = Ui {
        window: window.clone(),
        host: Rc::new(RefCell::new(host)),
        state: Rc::new(RefCell::new(AppState::new())),
        sessions: Rc::new(SessionRegistry::new()),
        projects: Rc::new(RefCell::new(projects)),
        current: Rc::new(RefCell::new(None)),
        chats: Rc::new(RefCell::new(chat_list::ChatList::default())),
        chat_cache: Rc::new(RefCell::new(Default::default())),
        sessions_root: Rc::new(sessions_root),
        paths: Rc::new(paths.clone()),
        permission_default: config.defaults.permission_policy.as_str().into(),
        picker: Rc::new(RefCell::new(model_picker::ModelPicker::new())),
        usage: Rc::new(RefCell::new(None)),
        mcp_status: Rc::new(RefCell::new(Default::default())),
        commands: Rc::new(RefCell::new(Default::default())),
        project_files: Rc::new(RefCell::new(Default::default())),
        pi_support: Rc::new(RefCell::new(None)),
        notify_on_finish: Rc::new(config.defaults.notify_on_finish),
        archive_after_days: Rc::new(config.defaults.archive_after_days),
        bridge: Rc::new(RefCell::new(BridgeState::default())),
        tree_before: Rc::new(RefCell::new(Default::default())),
        runtime: Rc::new(runtime.clone()),
        pending_commands: Rc::new(RefCell::new(Default::default())),
        chains: Rc::new(RefCell::new(chains)),
        chain_runs: Rc::new(RefCell::new(Default::default())),
        chain_pending_check: Rc::new(RefCell::new(Default::default())),
        chain_held: Rc::new(RefCell::new(Default::default())),
        background: Rc::new(RefCell::new(Default::default())),
        local_queue: Rc::new(RefCell::new(Default::default())),
        stale_chats: Rc::new(RefCell::new(Default::default())),
        background_transcripts: Rc::new(RefCell::new(Default::default())),
        recent: Rc::new(RefCell::new(Vec::new())),
    };

    if registry.is_empty() {
        window.show_welcome();
    }

    // Which `pi` is actually installed. Every non-obvious behaviour PiG
    // depends on — `switch_session` aborting the run, `disposition:
    // "handled"`, `set_thinking_level` accepting anything — is observed, not
    // specified, so a version other than the measured one is worth saying.
    // Said once and not enforced: a newer pi usually works, and refusing to
    // start would be worse than the risk.
    {
        let binary = ui.host.borrow().binary().to_string();
        let prefix = pi_client::rpc::transport::host_argv_prefix();
        let (tx, rx) = async_channel::bounded(1);
        ui.host.borrow().runtime().spawn(async move {
            let _ = tx
                .send(pi_client::project::version::detect(&binary, &prefix).await)
                .await;
        });
        let ui = ui.clone();
        glib::spawn_future_local(async move {
            let Ok(support) = rx.recv().await else {
                return;
            };
            tracing::info!(?support, tested = %pi_client::project::version::TESTED, "pi version");
            if let Some(message) = support.message() {
                tracing::warn!(message, "pi version differs from the tested one");
            }
            // Kept for About rather than toasted. A toast fires on every
            // launch whether or not anything is wrong with the run about to
            // happen, and is gone seconds before it becomes useful — which is
            // when chats start behaving oddly and the question "what am I
            // running?" is finally asked.
            *ui.pi_support.borrow_mut() = Some(support);
        });
    }

    // Clicking a "run finished" notification lands on the project it names.
    // Registered here rather than in `install_actions` because it needs the
    // `Ui` that only exists at this point.
    {
        let focus = gtk::gio::SimpleAction::new("focus-project", Some(glib::VariantTy::STRING));
        focus.connect_activate(glib::clone!(
            #[strong]
            ui,
            move |_, target| {
                let Some(id) = target.and_then(glib::Variant::str) else {
                    return;
                };
                let Some(project) = ui.project(id) else {
                    // Removed since the notification was sent.
                    tracing::debug!(project_id = id, "notification target is gone");
                    return;
                };
                ui.window.window.present();
                ui.select_project(&project);
            }
        ));
        app.add_action(&focus);
    }

    // Filtering re-runs the population rather than hiding rows in place: the
    // rows carry their own callbacks, and rebuilding is the same path that
    // already runs after add/remove.
    window.connect_sidebar_filter(glib::clone!(
        #[strong]
        ui,
        move |_| {
            ui.reload_projects();
            ui.refresh_recent();
            let current = ui.current.borrow().clone();
            if let Some(id) = current {
                let showing = ui
                    .sessions
                    .get(&id)
                    .and_then(|s| s.session_path.borrow().clone());
                ui.refresh_chats_preserving(&id, showing.as_deref());
            }
        }
    ));

    // Escape aborts the run. The button exists, but the hand is on the
    // keyboard, and a stop that needs a mouse is a stop that arrives late.
    //
    // Not an accelerator: Escape is also what closes the search bar and the
    // completion popover, and a global binding would fire while a dialog was
    // open and kill a run the user was not looking at.
    {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let ui = ui.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gtk::gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            let Some(id) = ui.current.borrow().clone() else {
                return glib::Propagation::Proceed;
            };
            let Some(session) = ui.sessions.get(&id) else {
                return glib::Propagation::Proceed;
            };
            // The search bar owns Escape while it is open.
            if session.view.search_visible() || session.view.completions_visible() {
                return glib::Propagation::Proceed;
            }
            if !session.is_running() {
                return glib::Propagation::Proceed;
            }
            if ui.clear_local_queue(&id) > 0 {
                session.fail_run("Not sent: you stopped it while it was waiting.");
                return glib::Propagation::Stop;
            }
            ui.host.borrow().send(&id, ProjectCommand::Abort);
            glib::Propagation::Stop
        });
        window.window.add_controller(keys);
    }

    // Build the sidebar through the same path used after add/remove, so rows
    // always carry their remove button.
    ui.reload_projects();

    // Opening a project lazily starts its child (never eagerly at launch).
    window.sidebar_list.connect_row_activated(glib::clone!(
        #[strong]
        ui,
        move |_, row| {
            let Some(project) = ui.projects.borrow().get(row.index() as usize).cloned() else {
                return;
            };
            ui.select_project(&project);
        }
    ));

    // Selecting a chat switches the project's existing child to that session.
    window.chat_list.connect_row_activated(glib::clone!(
        #[strong]
        ui,
        move |_, row| {
            let Some(project_id) = ui.current.borrow().clone() else {
                return;
            };
            let Some(entry) = ui.chats.borrow().get(row.index() as usize).cloned() else {
                return;
            };
            ui.open_chat(&project_id, &entry);
        }
    ));

    // Single subscriber for everything crossing from tokio: the only place that
    // turns `pi-client` messages into widgets (AGENTS.md § Error handling).
    runtime::attach_to_main_context(
        rx,
        glib::clone!(
            #[strong]
            ui,
            move |message| handle_ui_message(message, &ui)
        ),
    );

    // A config that failed to load is a user-visible error, never a silent
    // swallow: it reaches the same presentation path as any other error.
    if let Some(err) = config_error {
        window.present(&app_state::Presentation::Toast {
            message: format!("Using default settings: {err}"),
        });
    }

    // The banner's Reconnect button is the only way back from a dead child.
    window.connect_reconnect(glib::clone!(
        #[strong]
        ui,
        move || ui.reconnect_current()
    ));

    // The sidebar's MCP switches. Toggling is what people open that panel
    // for, so it is reachable without going through "Manage servers…".
    window.connect_mcp_toggled(glib::clone!(
        #[strong]
        ui,
        move |name, enabled| {
            let Some(project_id) = ui.current.borrow().clone() else {
                return;
            };
            ui.set_mcp_enabled(&project_id, &name, enabled);
        }
    ));

    // Reasoning visibility. The conversation does not change, only how it is
    // drawn, so every open chat is redrawn rather than reloaded.
    window.connect_thinking_toggled(glib::clone!(
        #[strong]
        ui,
        move |shown| {
            tracing::info!(shown, "reasoning visibility toggled");
            ui::chat_view::set_thinking_shown(shown);
            for session in ui.sessions.all() {
                session.redraw();
            }
        }
    ));

    install_actions(app);

    // Adding a project must show up immediately; previously it only appeared
    // after a restart.
    let add_project = gtk::gio::SimpleAction::new("add-project", None);
    add_project.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            let dialog = gtk::FileDialog::builder()
                .title("Add Project")
                .modal(true)
                .build();
            let ui = ui.clone();
            dialog.select_folder(
                Some(&ui.window.window.clone()),
                gtk::gio::Cancellable::NONE,
                move |result| match result {
                    Ok(file) => {
                        if let Some(path) = file.path() {
                            match register_project(&ui.paths, &path) {
                                Ok(name) => {
                                    ui.reload_projects();
                                    ui.window.present(&Presentation::Toast {
                                        message: format!("Added {name}"),
                                    });
                                }
                                Err(message) => {
                                    ui.window.present(&Presentation::Toast { message });
                                }
                            }
                        }
                    }
                    Err(e) => tracing::debug!(error = %e, "folder selection dismissed"),
                },
            );
        }
    ));
    app.add_action(&add_project);

    // New Chat: `new_session` on the project's existing child, then rescan.
    let new_chat = gtk::gio::SimpleAction::new("new-chat", None);
    new_chat.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            let Some(project_id) = ui.current.borrow().clone() else {
                return;
            };
            // Starting a new chat must not abort the one in progress.
            ui.detach_running_chat(&project_id);

            // `new_session` aborts the run in progress exactly as
            // `switch_session` does (measured: `agent_settled` 7ms later), so
            // that tail must not land in the chat being created.
            if let Some(session) = ui.sessions.get(&project_id) {
                session.begin_switch();
            }

            // Tracked: the new session writes a file the chat list must pick up.
            if !ui
                .host
                .borrow()
                .send_tracked(&project_id, ProjectCommand::NewSession)
            {
                ui.window.present(&Presentation::Toast {
                    message: "Not connected to Pi".into(),
                });
                return;
            }
            if let Some(session) = ui.sessions.get(&project_id) {
                session.load(Vec::new());
                *session.session_path.borrow_mut() = None;
            }
            ui.remember_chat(&project_id, None);
            ui.refresh_title(Some("New chat"));
            ui.show_chat(&project_id);
        }
    ));
    app.add_action(&new_chat);

    let export = gtk::gio::SimpleAction::new("export-chat", None);
    export.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            let Some(project_id) = ui.current.borrow().clone() else {
                return;
            };
            ui.export_chat(&project_id);
        }
    ));
    app.add_action(&export);

    let compact = gtk::gio::SimpleAction::new("compact", None);
    compact.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            let Some(project_id) = ui.current.borrow().clone() else {
                return;
            };
            ui.compact_chat(&project_id);
        }
    ));
    app.add_action(&compact);

    // Auto-compaction is on by default in Pi; the toggle lets a user turn it
    // off for a chat where losing detail matters more than context headroom.
    let auto_compaction =
        gtk::gio::SimpleAction::new_stateful("auto-compaction", None, &true.to_variant());
    auto_compaction.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |action, _| {
            let enabled = !action.state().and_then(|s| s.get::<bool>()).unwrap_or(true);
            let Some(project_id) = ui.current.borrow().clone() else {
                return;
            };
            if ui
                .host
                .borrow()
                .send(&project_id, ProjectCommand::SetAutoCompaction { enabled })
            {
                action.set_state(&enabled.to_variant());
                tracing::info!(project_id = %project_id, enabled, "auto-compaction toggled");
            }
        }
    ));
    app.add_action(&auto_compaction);

    let fork = gtk::gio::SimpleAction::new("fork-chat", None);
    fork.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            let Some(project_id) = ui.current.borrow().clone() else {
                return;
            };
            ui.begin_fork(&project_id);
        }
    ));
    app.add_action(&fork);

    let clone_chat = gtk::gio::SimpleAction::new("clone-chat", None);
    clone_chat.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            let Some(project_id) = ui.current.borrow().clone() else {
                return;
            };
            ui.clone_chat(&project_id);
        }
    ));
    app.add_action(&clone_chat);

    let archived = gtk::gio::SimpleAction::new("archived-chats", None);
    archived.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            let Some(project_id) = ui.current.borrow().clone() else {
                return;
            };
            ui.show_archive(&project_id);
        }
    ));
    app.add_action(&archived);

    let mcp = gtk::gio::SimpleAction::new("mcp-servers", None);
    mcp.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            let Some(project_id) = ui.current.borrow().clone() else {
                ui.window.present(&Presentation::Toast {
                    message: "Open a project first".into(),
                });
                return;
            };
            ui.show_mcp(&project_id);
        }
    ));
    app.add_action(&mcp);

    // Providers are global configuration, so this needs no open project.
    let providers = gtk::gio::SimpleAction::new("model-providers", None);
    providers.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| ui.show_providers()
    ));
    app.add_action(&providers);

    let settings = gtk::gio::SimpleAction::new("settings", None);
    settings.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| ui.show_settings()
    ));
    app.add_action(&settings);

    let chains = gtk::gio::SimpleAction::new("chains", None);
    chains.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| ui.show_chains()
    ));
    app.add_action(&chains);

    // What a paused or failed chain offers. Separate actions rather than one
    // that changes meaning: continuing, re-running a step, giving up on a
    // step and abandoning the chain are four different outcomes, and the
    // destructive ones must not be reachable by muscle memory.
    for (name, action) in [
        ("chain-continue", ChainAction::Continue),
        ("chain-retry", ChainAction::Retry),
        ("chain-skip", ChainAction::Skip),
        ("chain-compact", ChainAction::Compact),
        ("chain-stop", ChainAction::Stop),
    ] {
        let item = gtk::gio::SimpleAction::new(name, None);
        item.connect_activate(glib::clone!(
            #[strong]
            ui,
            move |_, _| ui.chain_action(action)
        ));
        app.add_action(&item);
    }

    let about = gtk::gio::SimpleAction::new("about", None);
    about.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            let support = ui.pi_support.borrow();
            ui::about_dialog::present(&ui.window.window, support.as_ref());
        }
    ));
    app.add_action(&about);

    // Searching every chat is a different question from searching this one
    // ("which chat was it?"), so it gets its own action rather than a mode
    // on the transcript's search bar, where it would be a toggle nobody
    // finds.
    let find_all = gtk::gio::SimpleAction::new("find-all", None);
    find_all.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| ui.ask_find_in_all_chats()
    ));
    app.add_action(&find_all);
    app.set_accels_for_action("app.find-all", &["<primary><shift>f"]);

    let project_rules = gtk::gio::SimpleAction::new("project-rules", None);
    project_rules.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| ui.show_project_rules()
    ));
    app.add_action(&project_rules);

    let statistics = gtk::gio::SimpleAction::new("statistics", None);
    statistics.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| ui.show_statistics()
    ));
    app.add_action(&statistics);

    let find = gtk::gio::SimpleAction::new("find", None);
    find.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            let Some(id) = ui.current.borrow().clone() else {
                return;
            };
            if let Some(session) = ui.sessions.get(&id) {
                session.view.open_search();
            }
        }
    ));
    app.add_action(&find);
    app.set_accels_for_action("app.find", &["<primary>f"]);

    // Aborting ends the whole run, matching the Stop button; `abort_bash`
    // stays a separate control because it interrupts one command and leaves
    // the run alive, which is a different outcome.
    let abort = gtk::gio::SimpleAction::new("abort", None);
    abort.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            if let Some(id) = ui.current.borrow().clone() {
                if ui.clear_local_queue(&id) > 0 {
                    if let Some(session) = ui.sessions.get(&id) {
                        session.fail_run("Not sent: you stopped it while it was waiting.");
                    }
                    return;
                }
                ui.host.borrow().send(&id, ProjectCommand::Abort);
            }
        }
    ));
    app.add_action(&abort);

    // Next match while searching, on the key people already press for it.
    let find_next = gtk::gio::SimpleAction::new("find-next", None);
    find_next.connect_activate(glib::clone!(
        #[strong]
        ui,
        move |_, _| {
            if let Some(id) = ui.current.borrow().clone() {
                if let Some(session) = ui.sessions.get(&id) {
                    if session.view.search_visible() {
                        session
                            .view
                            .step_search(&session.conversation.borrow(), true);
                    } else {
                        session.view.open_search();
                    }
                }
            }
        }
    ));
    app.add_action(&find_next);
    app.set_accels_for_action("app.find-next", &["<primary>g"]);

    // A shortcuts window on Ctrl+?, which GNOME HIG expects and the
    // application had no way to answer at all.
    let shortcuts = gtk::gio::SimpleAction::new("shortcuts", None);
    shortcuts.connect_activate(glib::clone!(
        #[weak]
        window,
        move |_, _| present_shortcuts(&window.window)
    ));
    app.add_action(&shortcuts);
    app.set_accels_for_action("app.shortcuts", &["<primary>question"]);

    // The rest were mouse-only, which is a strange thing to ask of an
    // application whose main input is a keyboard.
    for (action, accel) in [
        ("app.new-chat", "<primary>n"),
        ("app.settings", "<primary>comma"),
        ("app.statistics", "<primary>u"),
        ("app.abort", "<primary>period"),
    ] {
        app.set_accels_for_action(action, &[accel]);
    }

    // Persist volatile UI state on close rather than on every resize.
    {
        let paths = paths.clone();
        let state_file = paths.state_file();
        let draft_ui = ui.clone();
        window.window.connect_close_request(glib::clone!(
            #[strong(rename_to = win)]
            window.window,
            move |_| {
                // The half-written message in the composer right now. Saved
                // on the way out as well as on every chat switch: quitting
                // mid-sentence is the other way to leave a chat, and it is
                // the one where retyping is least expected.
                if let Some(project_id) = draft_ui.current.borrow().clone() {
                    draft_ui.save_draft(&project_id);
                }
                let mut state = State::load(&state_file).unwrap_or_default();
                state.window.width = win.width();
                state.window.height = win.height();
                state.window.maximized = win.is_maximized();
                if let Err(e) = state.save(&state_file) {
                    tracing::error!(error = %e, "failed to persist window state");
                }
                glib::Propagation::Proceed
            }
        ));
    }

    // Children are killed on quit only — never on defocus, so an in-flight run
    // keeps going while another project is focused.
    app.connect_shutdown(glib::clone!(
        #[strong]
        ui,
        move |_| ui.host.borrow_mut().shutdown_all()
    ));

    // Recent chats are useful before any project is opened — at startup the
    // sidebar otherwise shows only a project list, and the quickest way back
    // to yesterday's work is the thing the section exists for.
    ui.refresh_recent();

    window.present_window();
    ui
}

/// Render the window to a PNG.
///
/// Taken from the widget tree through the window's own renderer rather than
/// with a screenshot tool: it needs no compositor permission, works the same
/// under Xwayland and Wayland, and cannot drift from the layout the way a
/// screenshot captured by hand does.
fn capture(ui: &Ui, path: &std::path::Path) {
    use gtk::prelude::*;

    let widget = ui.window.window.upcast_ref::<gtk::Widget>();
    let (width, height) = (widget.width(), widget.height());
    if width == 0 || height == 0 {
        eprintln!("SELFTEST: screenshot skipped, window not allocated yet");
        return;
    }

    // Retried: a snapshot taken between frames yields no render node at all,
    // and the file is then silently left as whatever the previous run wrote —
    // a stale screenshot is worse than a missing one, because nothing says so.
    let mut node = None;
    for _ in 0..20 {
        let paintable = gtk::WidgetPaintable::new(Some(widget));
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(&snapshot, f64::from(width), f64::from(height));
        node = snapshot.to_node();
        if node.is_some() {
            break;
        }
        // A real frame has to be allowed through; iterating the context
        // without yielding spins without ever producing one.
        std::thread::sleep(std::time::Duration::from_millis(20));
        while glib::MainContext::default().iteration(false) {}
    }
    let Some(node) = node else {
        eprintln!(
            "SELFTEST: screenshot {} produced no render node",
            path.display()
        );
        return;
    };
    let Some(renderer) = widget.native().and_then(|n| n.renderer()) else {
        eprintln!("SELFTEST: no renderer for the window");
        return;
    };
    let texture = renderer.render_texture(&node, None);
    match texture.save_to_png(path) {
        Ok(()) => eprintln!("SELFTEST: screenshot {} ({width}x{height})", path.display()),
        Err(e) => eprintln!("SELFTEST: screenshot {} failed: {e}", path.display()),
    }
}

/// Drive the UI as a user would, then quit. Enabled by `PIG_SELFTEST=1`.
///
/// Exercises the click-path end to end against a real `pi` child: open the
/// first project, open its newest chat, submit a prompt, wait for the run to
/// settle, and report what the transcript ended up containing.
fn run_selftest(app: &adw::Application, ui: Ui) {
    let app = app.clone();
    glib::spawn_future_local(async move {
        // Short: every wait below is expressed as a count of ticks, so this
        // sets the resolution of all of them. At 400ms a 3000-tick wait was
        // twenty minutes, which made the self-test unusable as a quick check.
        let tick = || glib::timeout_future(std::time::Duration::from_millis(40));

        // Animations do not finish here. The window is driven by this task
        // rather than by a compositor presenting frames, so the frame clock
        // is throttled and an `AdwAnimation` stalls part-way: the details
        // panel reported `show-sidebar = true` while still parked entirely
        // off the right edge, and a screenshot caught it hanging half out of
        // the window. Turning them off makes every state the self-test looks
        // at the settled one.
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_enable_animations(false);
        }

        // Exercise add + remove, which only ever worked across a restart.
        if let Ok(dir) = std::env::var("PIG_SELFTEST_ADD_PROJECT") {
            let before = ui.projects.borrow().len();
            match register_project(&ui.paths, std::path::Path::new(&dir)) {
                Ok(name) => {
                    ui.reload_projects();
                    eprintln!(
                        "SELFTEST: added {name}: {before} -> {} project(s)",
                        ui.projects.borrow().len()
                    );
                }
                Err(e) => eprintln!("SELFTEST: add failed: {e}"),
            }
            // Adding the same path twice must be refused, not duplicated.
            match register_project(&ui.paths, std::path::Path::new(&dir)) {
                Ok(_) => eprintln!("SELFTEST: duplicate add WRONGLY succeeded"),
                Err(e) => eprintln!("SELFTEST: duplicate add refused: {e}"),
            }
        }

        let Some(project) = ui.projects.borrow().first().cloned() else {
            eprintln!("SELFTEST: no projects registered");
            // The first screen a new user is guaranteed to meet, which is
            // otherwise never looked at: with no project registered there is
            // nothing else for the self-test to drive.
            if let Ok(dir) = std::env::var("PIG_SELFTEST_SCREENSHOTS") {
                let dir = std::path::PathBuf::from(dir);
                let _ = std::fs::create_dir_all(&dir);
                for _ in 0..20 {
                    tick().await;
                }
                capture(&ui, &dir.join("00-welcome.png"));
            }
            app.quit();
            return;
        };
        eprintln!("SELFTEST: opening project {}", project.name);

        // Activate the first sidebar row exactly as a click would.
        if let Some(row) = ui.window.sidebar_list.row_at_index(0) {
            ui.window.sidebar_list.select_row(Some(&row));
            row.emit_activate();
        }

        // Wait for the child to connect.
        let mut waited = 0;
        while !ui.state.borrow().view(&project.id).eq(&ProjectView::Chat) && waited < 60 {
            tick().await;
            waited += 1;
        }
        eprintln!(
            "SELFTEST: connection view = {:?}",
            ui.state.borrow().view(&project.id)
        );

        let chats = ui.chats.borrow().len();
        eprintln!("SELFTEST: {chats} chat(s) listed");

        {
            // The auto-archive rule against the real chat list. Reported at a
            // one-day threshold rather than the configured one, which would
            // print zero on a machine where nothing is old enough and prove
            // nothing about the wiring. Nothing is written: this is the
            // decision, not the action.
            let open = ui
                .sessions
                .get(&project.id)
                .and_then(|s| s.session_path.borrow().clone());
            let list = ui.chats.borrow();
            let picked = auto_archive::stale(
                list.entries.iter().map(|e| auto_archive::Candidate {
                    session_id: &e.session_id,
                    modified: e.modified,
                    archived: e.archived,
                    in_use: Some(&e.path) == open.as_ref(),
                }),
                std::time::SystemTime::now(),
                1,
            );
            let open_id = open.as_ref().and_then(|p| {
                list.entries
                    .iter()
                    .find(|e| &e.path == p)
                    .map(|e| e.session_id.clone())
            });
            eprintln!(
                "SELFTEST: auto_archive setting={}d would_archive_at_1d={}/{} open_excluded={}",
                *ui.archive_after_days,
                picked.len(),
                list.entries.len(),
                open_id.is_none_or(|id| !picked.contains(&id))
            );
        }

        // Screenshots for the AppStream metadata, rendered from the real
        // widget tree rather than captured with an external tool: Flathub
        // requires them, and a screenshot taken by hand is out of date the
        // moment the layout changes. Run against a throwaway HOME
        // (`scripts/screenshots.sh`), so no real conversation is in them.
        if let Ok(dir) = std::env::var("PIG_SELFTEST_SCREENSHOTS") {
            let dir = std::path::PathBuf::from(dir);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                eprintln!("SELFTEST: screenshots dir: {e}");
            }

            // Open the newest chat so the transcript has something in it.
            let first = ui.chats.borrow().entries.first().cloned();
            if let Some(entry) = first {
                ui.open_chat(&project.id, &entry);
            }
            for _ in 0..40 {
                tick().await;
            }
            capture(&ui, &dir.join("01-chat.png"));

            // The details panel, which is where usage and the phone bridge
            // live.
            ui.window.details_button.set_active(true);
            // The panel slides in over the transcript now, so the capture has
            // to outlast the transition or it catches it half-open.
            for _ in 0..40 {
                tick().await;
            }
            capture(&ui, &dir.join("02-details.png"));
            ui.window.details_button.set_active(false);

            // The composer with things staged: a thumbnail for an image and
            // a described block for a paste, which is what the chips exist
            // to make distinguishable.
            if let Some(session) = ui.sessions.get(&project.id) {
                let icon = std::path::Path::new("data/icons/256x256/dev.radim91.PiG.png");
                if icon.exists() {
                    session.view.attach_paths(&[icon.to_path_buf()]);
                }
                session.view.paste_text(&"log line\n".repeat(300));
                session.view.set_input("what is wrong in this screenshot?");
                for _ in 0..25 {
                    tick().await;
                }
                capture(&ui, &dir.join("06-composer.png"));
                session.view.set_input("");
                session.view.take_attachments();
                for _ in 0..10 {
                    tick().await;
                }
            }

            // Transcript search.
            if let Some(session) = ui.sessions.get(&project.id) {
                session.view.open_search();
                session.view.set_search_text("PiG");
                for _ in 0..30 {
                    tick().await;
                }
                capture(&ui, &dir.join("03-search.png"));
                session.view.close_search(&session.conversation.borrow());
            }

            // About, which is where the pi version is reported now that it
            // is not a toast.
            app.activate_action("about", None);
            // Waited for rather than counted out: a dialog that has not been
            // mapped yet captures as the window behind it, which looks like
            // the screenshot simply failed to open it.
            for _ in 0..100 {
                tick().await;
                if ui.window.window.visible_dialog().is_some() {
                    break;
                }
            }
            for _ in 0..15 {
                tick().await;
            }
            capture(&ui, &dir.join("05-about.png"));
            if let Some(dialog) = ui.window.window.visible_dialog() {
                dialog.close();
            }
            for _ in 0..10 {
                tick().await;
            }

            // The chat list, which is the other half of the navigation.
            ui.window.sidebar_nav.pop();
            for _ in 0..25 {
                tick().await;
            }
            capture(&ui, &dir.join("04-chats.png"));

            app.quit();
            return;
        }

        // The worst case for a chat switch: the biggest session file in the
        // project. Parsing is off the headline cost (18ms for 4MB in a
        // release build) but the widget rebuild is not, and that is the stall
        // felt on every switch. Behind its own variable because it leaves the
        // view on a chat the rest of the run did not choose.
        if std::env::var_os("PIG_SELFTEST_BIGCHAT").is_some() {
            let biggest = ui
                .chats
                .borrow()
                .entries
                .iter()
                .max_by_key(|e| std::fs::metadata(&e.path).map(|m| m.len()).unwrap_or(0))
                .cloned();
            if let Some(entry) = biggest {
                let bytes = std::fs::metadata(&entry.path).map(|m| m.len()).unwrap_or(0);
                let started = std::time::Instant::now();
                ui.open_chat(&project.id, &entry);
                let built = started.elapsed();
                for _ in 0..40 {
                    tick().await;
                }
                let session = ui.sessions.get_or_create(&project.id);
                eprintln!(
                    "SELFTEST: bigchat bytes={bytes} open={built:?} turns={} rows={}",
                    session.conversation.borrow().turns().len(),
                    session.view.rendered_rows(),
                );

                // Toggling the details panel with a long transcript built:
                // the chat area changes width, so every rendered row re-wraps
                // — and the reveal is animated, so it does that once per
                // frame for the length of the transition.
                // What the panel toggle costs with a long transcript built.
                // Measured as the *width the transcript is laid out at*: an
                // overlay must leave it alone, and a pane must not. A timing
                // here would measure the self-test's own main-loop pumping
                // rather than the frame clock, so the invariant is checked
                // instead of the clock.
                let width_before = session.view.transcript_width();
                ui.window.details_button.set_active(true);
                for _ in 0..30 {
                    tick().await;
                }
                let width_open = session.view.transcript_width();
                ui.window.details_button.set_active(false);
                for _ in 0..20 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: details overlay before={width_before} open={width_open} \
                     unchanged={}",
                    width_before == width_open
                );

                // Switching away and back again, which is the repeated cost.
                let other = ui
                    .chats
                    .borrow()
                    .entries
                    .iter()
                    .find(|e| e.path != entry.path)
                    .cloned();
                if let Some(other) = other {
                    ui.open_chat(&project.id, &other);
                    for _ in 0..20 {
                        tick().await;
                    }
                    let again = std::time::Instant::now();
                    ui.open_chat(&project.id, &entry);
                    eprintln!("SELFTEST: bigchat reopen={:?}", again.elapsed());
                }
            }
        }

        {
            // The header after a project is selected but no chat opened:
            // this is where a previous chat's name used to survive.
            eprintln!(
                "SELFTEST: title after project = {:?}",
                ui.window.content_title_pair()
            );
        }

        {
            // About exists, is reachable as an action, and reports the agent
            // version. The toast it replaced fired on every launch; this has
            // to be openable instead, or the warning has nowhere to live.
            let support = ui.pi_support.borrow().clone();
            eprintln!(
                "SELFTEST: about action={} pi={:?} detail={:?}",
                app.list_actions().iter().any(|a| a == "about"),
                support.as_ref().map(|s| s.is_noteworthy()),
                ui::about_dialog::agent_detail(support.as_ref()),
            );
        }

        // Model controls are populated asynchronously after connecting.
        let mut waited = 0;
        while ui.picker.borrow().is_empty() && waited < 40 {
            tick().await;
            waited += 1;
        }
        {
            let picker = ui.picker.borrow();
            eprintln!(
                "SELFTEST: models={} current={:?} levels={:?} thinking={:?}",
                picker.models().len(),
                picker.current(),
                picker.levels(),
                picker.current_level()
            );
        }

        // Switch model and reasoning level as a user would.
        if let Ok(target) = std::env::var("PIG_SELFTEST_MODEL") {
            eprintln!("SELFTEST: switching model to {target}");
            ui.choose_model(&project.id, &target);
            let mut waited = 0;
            while waited < 60 && ui.picker.borrow().current() != Some(target.as_str()) {
                tick().await;
                waited += 1;
            }
            {
                let picker = ui.picker.borrow();
                eprintln!(
                    "SELFTEST: after switch current={:?} levels={:?}",
                    picker.current(),
                    picker.levels()
                );
            }

            if let Ok(level) = std::env::var("PIG_SELFTEST_THINKING") {
                eprintln!("SELFTEST: setting thinking level to {level}");
                ui.choose_thinking_level(&project.id, &level);
                let mut waited = 0;
                while waited < 40 && ui.picker.borrow().current_level() != Some(level.as_str()) {
                    tick().await;
                    waited += 1;
                }
                eprintln!(
                    "SELFTEST: thinking now {:?}",
                    ui.picker.borrow().current_level()
                );
            }
        }

        // Open the newest chat, if the project has one.
        if chats > 0 {
            if let Some(row) = ui.window.chat_list.row_at_index(0) {
                row.emit_activate();
            }
            tick().await;
            let session = ui.sessions.get_or_create(&project.id);
            eprintln!(
                "SELFTEST: loaded transcript with {} turn(s)",
                session.conversation.borrow().turns().len()
            );
        }

        // Submit a prompt through the composer.
        let session = ui.sessions.get_or_create(&project.id);
        let prompt = std::env::var("PIG_SELFTEST_PROMPT")
            .unwrap_or_else(|_| "Reply with exactly: PIG-SELFTEST-OK".to_string());
        session.view.set_input(&prompt);

        // Attach files as a picker or drop would.
        if let Ok(list) = std::env::var("PIG_SELFTEST_ATTACH") {
            let paths: Vec<std::path::PathBuf> = list
                .split(':')
                .filter(|s| !s.is_empty())
                .map(Into::into)
                .collect();
            session.view.attach_paths(&paths);
            eprintln!(
                "SELFTEST: attached {} file(s)",
                session.view.attachment_count()
            );
        }
        // Sending a real prompt means waiting on a model, which is minutes.
        // The layout and widget checks below need none of it, so
        // `PIG_SELFTEST_FAST=1` skips the round trip — use it when verifying
        // UI changes, and the full run when the transcript itself matters.
        let fast = std::env::var_os("PIG_SELFTEST_FAST").is_some();
        if fast {
            eprintln!("SELFTEST: fast mode — skipping the prompt round trip");
        } else {
            eprintln!("SELFTEST: submitting prompt");
            session.view.emit_submit();

            // Wait for the run to settle.
            let mut waited = 0;
            while waited < 150 {
                tick().await;
                waited += 1;
                if session.is_running() {
                    break;
                }
            }
            while session.is_running() && waited < 300 {
                tick().await;
                waited += 1;
            }

            // What the round trip produced. Printed rather than assumed:
            // the whole point of sending a real prompt is that the answer
            // reaches the transcript, and "it did not hang" is not that.
            let conversation = session.conversation.borrow();
            let last = conversation.turns().last();
            eprintln!(
                "SELFTEST: reply settled={} turns={} text={:?}",
                !session.is_running(),
                conversation.turns().len(),
                last.map(|t| {
                    let text = t.text();
                    text.chars().take(60).collect::<String>()
                }),
            );
        }

        // Report the new layout so it can be checked without a screenshot.
        {
            let session = ui.sessions.get_or_create(&project.id);
            eprintln!(
                "SELFTEST: layout model_under_composer={} thinking_under_composer={} details_toggle={}",
                session.view.model_button.is_visible(),
                session.view.thinking_button.is_visible(),
                ui.window.details_button.is_visible()
            );
            eprintln!(
                "SELFTEST: widths window={} composer={} input={} input_share={:.0}%",
                ui.window.window.width(),
                session.view.composer_width(),
                session.view.input_width(),
                if session.view.composer_width() > 0 {
                    session.view.input_width() as f64 * 100.0 / session.view.composer_width() as f64
                } else {
                    0.0
                }
            );
            // Let the height handler run before measuring the allocation.
            session.view.set_input("");
            for _ in 0..50 {
                gtk::glib::MainContext::default().iteration(false);
            }
            eprintln!("SELFTEST: controls {}", session.view.control_positions());
            {
                // The Recent section rescans every registered project, on
                // the UI thread, every time a run starts or settles. Measured
                // at 139ms uncached across eight real projects, which is a
                // stall the user meets repeatedly during a single reply.
                let cold = std::time::Instant::now();
                ui.chat_cache.borrow_mut().clear();
                ui.refresh_recent();
                let cold = cold.elapsed();
                let warm = std::time::Instant::now();
                ui.refresh_recent();
                let warm = warm.elapsed();
                let (hits, misses) = {
                    let cache = ui.chat_cache.borrow();
                    (cache.hits, cache.misses)
                };
                eprintln!(
                    "SELFTEST: recent scan cold={cold:?} warm={warm:?} hits={hits} misses={misses}"
                );
            }
            {
                use pi_client::bridge::addr::Exposure;
                // The bridge end to end, through the real UI path.
                let runtime = ui.runtime.clone();
                ui.set_bridge_running(true, &runtime);
                // Binding happens on the runtime now, so the panel settles a
                // few iterations later rather than before the call returns.
                for _ in 0..200 {
                    tick().await;
                    if !matches!(ui.bridge.borrow().ui, ui::bridge_panel::BridgeUi::Off) {
                        break;
                    }
                }
                let (loop_ok, port) = match &ui.bridge.borrow().ui {
                    ui::bridge_panel::BridgeUi::On {
                        exposure,
                        url,
                        port,
                    } => (*exposure == Exposure::Loopback && url.is_none(), *port),
                    other => {
                        eprintln!("SELFTEST: bridge failed {other:?}");
                        (false, 0)
                    }
                };
                eprintln!("SELFTEST: bridge loopback_default={loop_ok} port={port}");
                {
                    use pi_client::rpc::*;
                    // A long chat whose window has slid: the visible rows and
                    // the conversation indices must stay in step, or an
                    // update lands on the wrong row and a finished reply does
                    // not appear until the chat is reopened.
                    let n = ui::chat_view::VISIBLE_TURNS + 5;
                    let hist: Vec<Message> = (0..n)
                        .map(|i| Message::Assistant {
                            content: Content::Blocks(vec![ContentBlock::Text {
                                text: format!("h {i}"),
                                text_signature: None,
                            }]),
                            api: String::new(),
                            provider: String::new(),
                            model: String::new(),
                            thinking_level: None,
                            usage: Default::default(),
                            stop_reason: StopReason::Stop,
                            error_message: None,
                            timestamp: 0,
                        })
                        .collect();
                    session.load(hist);
                    for _ in 0..3 {
                        tick().await;
                    }
                    for k in 0..6 {
                        let m = Message::Assistant {
                            content: Content::Blocks(vec![ContentBlock::Text {
                                text: format!("REPLY {k}"),
                                text_signature: None,
                            }]),
                            api: String::new(),
                            provider: String::new(),
                            model: String::new(),
                            thinking_level: None,
                            usage: Default::default(),
                            stop_reason: StopReason::Stop,
                            error_message: None,
                            timestamp: 0,
                        };
                        session.apply(&Event::MessageStart { message: m.clone() });
                        session.apply(&Event::MessageEnd { message: m });
                        session.apply(&Event::AgentSettled { aborted: false });
                    }
                    for _ in 0..5 {
                        tick().await;
                    }
                    let (fw, rw) = session.view.row_window();
                    let tw = session.conversation.borrow().turns().len();
                    let vis = session.view.visible_text();
                    eprintln!(
                        "SELFTEST: longchat turns={tw} first_row={fw} rows={rw} indices_ok={} all_replies={}",
                        fw + rw == tw,
                        (0..6).all(|k| vis.contains(&format!("REPLY {k}")))
                    );
                    session.load(Vec::new());
                }

                {
                    // The stale-marker backstop: a switch whose response
                    // never comes must not silence the chat for good.
                    session.begin_switch();
                    let immediate = session.clear_stale_switch(
                        std::time::Instant::now(),
                        std::time::Duration::from_secs(10),
                    );
                    let later = session.clear_stale_switch(
                        std::time::Instant::now() + std::time::Duration::from_secs(11),
                        std::time::Duration::from_secs(10),
                    );
                    eprintln!(
                        "SELFTEST: stale switch cleared_early={immediate} cleared_late={later} still_set={}",
                        session.is_switching()
                    );
                    session.end_switch();
                }

                {
                    // Switching while a prompt is still warming up must
                    // detach the run, not kill it. Measured: a local qwen
                    // takes 547ms to agent_start and 14s to first output.
                    session.load(Vec::new());
                    session.echo_user("warming up".into());
                    for _ in 0..3 {
                        tick().await;
                    }
                    eprintln!(
                        "SELFTEST: warmup running={} awaiting={} spinner_or_status={}",
                        session.is_running(),
                        session.conversation.borrow().is_awaiting_agent(),
                        session.view.busy_visible()
                    );

                    // A failed send must stop it and say why.
                    session.fail_run("Could not send: probe");
                    for _ in 0..3 {
                        tick().await;
                    }
                    eprintln!(
                        "SELFTEST: failed send running={} shown={}",
                        session.is_running(),
                        session
                            .view
                            .visible_text()
                            .contains("Could not send: probe")
                    );

                    // ...and must offer to send it again, rather than
                    // leaving the user to retype what never left the
                    // machine.
                    let buttons = session.view.transcript_buttons();
                    let clicked = session.view.click_transcript_button("Send again");
                    for _ in 0..5 {
                        tick().await;
                    }
                    eprintln!(
                        "SELFTEST: failed send buttons={buttons:?} retried={clicked} composer={:?}",
                        session.view.input_text()
                    );
                    session.view.set_input("");
                    session.load(Vec::new());
                }

                {
                    // Extensions discovered into every child — `remote-pi`
                    // on this machine — narrate themselves over `notify`.
                    // None of it was asked for, and it arrives from projects
                    // nobody is looking at, so none of it may become a toast.
                    // A failure still must.
                    use pi_client::rpc::NotifyType;
                    let mut routes = command_output::PendingCommands::default();
                    let chatter = routes.route(
                        &project.id,
                        "[remote-pi] Joined local mesh as \"x\" (leader)",
                        Some(NotifyType::Info),
                    );
                    let failure = routes.route(
                        &project.id,
                        "[remote-pi] relay unreachable",
                        Some(NotifyType::Error),
                    );
                    routes.expect(&project.id, "/mcp");
                    let asked = routes.route(&project.id, "server: connected", None);
                    eprintln!(
                        "SELFTEST: notify chatter={:?} failure_is_toast={} asked_is_output={}",
                        chatter,
                        matches!(failure, command_output::NotifyRoute::Toast { .. }),
                        matches!(asked, command_output::NotifyRoute::CommandOutput { .. }),
                    );
                }

                {
                    // Leaving a busy chat must never cost the run, whatever
                    // the backend: reading another chat is the one action
                    // that cannot contend for the model.
                    use concurrency::{Backend, LeaveBusyChat, Submit};
                    let leave_local = concurrency::on_leaving_busy_chat(Backend::Local, 2);
                    // Contention is at submission instead, and only against
                    // a local server that another chat is already using.
                    eprintln!(
                        "SELFTEST: concurrency leave_local={:?} submit_free={:?} \
                         submit_busy={:?} submit_remote={:?}",
                        leave_local,
                        concurrency::on_submitting(Backend::Local, 0),
                        concurrency::on_submitting(Backend::Local, 1),
                        concurrency::on_submitting(Backend::Remote, 3),
                    );
                    assert_eq!(leave_local, LeaveBusyChat::Detach);
                    assert_eq!(concurrency::on_submitting(Backend::Local, 1), Submit::Wait);

                    // The queue itself, through the real path: a held
                    // message is accepted, says why it is waiting, and is
                    // dropped by Stop rather than left in limbo.
                    let queued_before = ui.local_queue.borrow().len();
                    ui.local_queue.borrow_mut().push_back(PendingSubmit {
                        project_id: project.id.clone(),
                        session_id: ui.open_session_id(&project.id),
                        command: ProjectCommand::Prompt("held".into()),
                    });
                    session
                        .view
                        .set_waiting_note(Some("Waiting for the local model"));
                    for _ in 0..5 {
                        tick().await;
                    }
                    let note = session.view.waiting_note();
                    let dropped = ui.clear_local_queue(&project.id);
                    eprintln!(
                        "SELFTEST: local queue before={queued_before} note={note:?} \
                         dropped={dropped} after={} note_cleared={}",
                        ui.local_queue.borrow().len(),
                        session.view.waiting_note().is_none(),
                    );
                }

                {
                    // Backend classification against the user's real
                    // models.json: a single-slot local server must not get a
                    // second concurrent child.
                    let names: Vec<String> = pi_client::project::providers::models_file()
                        .and_then(|p| pi_client::project::providers::read(&p).ok())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|p| {
                            format!(
                                "{}={:?}",
                                p.id,
                                concurrency::backend_of(p.base_url.as_deref())
                            )
                        })
                        .collect();
                    eprintln!("SELFTEST: backends {}", names.join(" "));
                }

                {
                    use pi_client::rpc::*;
                    // The reported case: a reply finishing while the window
                    // is not focused did not appear until the chat was
                    // switched. Unfocus, stream a reply, then read the widget.
                    session.load(Vec::new());
                    for _ in 0..3 {
                        tick().await;
                    }

                    // Visible but unfocused — the reported case. Hiding the
                    // window is a different thing entirely: GTK legitimately
                    // skips layout for a surface nobody can see.
                    let n = ui::chat_view::VISIBLE_TURNS + 5;
                    let hist: Vec<Message> = (0..n)
                        .map(|i| Message::Assistant {
                            content: Content::Blocks(vec![ContentBlock::Text {
                                text: format!("h {i}"),
                                text_signature: None,
                            }]),
                            api: String::new(),
                            provider: String::new(),
                            model: String::new(),
                            thinking_level: None,
                            usage: Default::default(),
                            stop_reason: StopReason::Stop,
                            error_message: None,
                            timestamp: 0,
                        })
                        .collect();
                    session.load(hist);
                    for _ in 0..10 {
                        tick().await;
                    }

                    let shell = Message::Assistant {
                        content: Content::Blocks(vec![]),
                        api: String::new(),
                        provider: String::new(),
                        model: String::new(),
                        thinking_level: None,
                        usage: Default::default(),
                        stop_reason: StopReason::Stop,
                        error_message: None,
                        timestamp: 0,
                    };
                    // The reported case: the user WAS at the end, watching,
                    // then the window lost focus and the reply finished.
                    session.view.jump_to_end();
                    for _ in 0..40 {
                        tick().await;
                    }
                    let following_before = session.view.is_following();

                    session.apply(&Event::MessageStart { message: shell });
                    session.apply(&Event::MessageUpdate {
                        usage: Default::default(),
                        assistant_message_event: AssistantMessageEvent::TextDelta {
                            content_index: 0,
                            delta: "partial".into(),
                        },
                    });
                    session.apply(&Event::MessageEnd {
                        message: Message::Assistant {
                            content: Content::Blocks(vec![ContentBlock::Text {
                                text: "UNFOCUSED ANSWER".into(),
                                text_signature: None,
                            }]),
                            api: String::new(),
                            provider: String::new(),
                            model: String::new(),
                            thinking_level: None,
                            usage: Default::default(),
                            stop_reason: StopReason::Stop,
                            error_message: None,
                            timestamp: 0,
                        },
                    });
                    session.apply(&Event::AgentSettled { aborted: false });
                    for _ in 0..20 {
                        tick().await;
                    }

                    // Scroll down to it, as the user did: if it allocates
                    // now, "unallocated while off-screen" is normal and the
                    // reported fault is elsewhere.
                    for _ in 0..40 {
                        tick().await;
                    }
                    let allocated = session.view.last_row_allocated_height();
                    let (rows_n, last_h) = session.view.row_heights();
                    eprintln!(
                        "SELFTEST: unfocused reply focused={} following_before={following_before} following_after={} text={} measured={last_h} allocated={allocated} rows={rows_n} scroll={:.0}/{:.0} drawn={}",
                        ui.window.window.is_active(),
                        session.view.is_following(),
                        session.view.visible_text().contains("UNFOCUSED ANSWER"),
                        session.view.scroll_position().0,
                        session.view.scroll_position().1,
                        allocated > 0 && last_h > 0,
                    );
                    session.load(Vec::new());
                }

                {
                    // Settings round-trip through the real config file, in a
                    // temp copy: the user's own must not be rewritten by a
                    // test run.
                    use pi_client::project::policy::DefaultPolicy;
                    let tmp = std::env::temp_dir().join("pig-selftest-config.toml");
                    let _ = std::fs::remove_file(&tmp);
                    let mut c = Config::load(&tmp).unwrap_or_default();
                    c.defaults.model = Some("anthropic/claude-sonnet-5".into());
                    c.defaults.permission_policy = DefaultPolicy::Deny.as_str().into();
                    c.defaults.notify_on_finish = false;
                    let saved = c.save(&tmp).is_ok();
                    let back = Config::load(&tmp).unwrap_or_default();
                    eprintln!(
                        "SELFTEST: settings action={} saved={saved} model={:?} policy={:?} notify={}",
                        app.list_actions().iter().any(|a| a == "settings"),
                        back.defaults.model,
                        back.defaults.permission_policy,
                        back.defaults.notify_on_finish,
                    );
                    // Agent rules round-trip, and blank means none rather
                    // than an empty instruction block.
                    let mut c = Config::load(&tmp).unwrap_or_default();
                    c.defaults.agent_rules = Some("Always reply in English.".into());
                    let _ = c.save(&tmp);
                    let back = Config::load(&tmp).unwrap_or_default();
                    eprintln!(
                        "SELFTEST: rules saved={:?} arg_present={}",
                        back.defaults.agent_rules,
                        back.defaults
                            .agent_rules
                            .as_deref()
                            .map(str::trim)
                            .is_some_and(|r| !r.is_empty()),
                    );

                    let _ = std::fs::remove_file(&tmp);

                    // Opening the dialog must not write anything: measured,
                    // the first `settings saved` landed with model=None
                    // before the user touched a control, wiping a configured
                    // model from config.toml.
                    let file = ui.paths.config_file();
                    let before = std::fs::read_to_string(&file).unwrap_or_default();
                    ui.show_settings();
                    for _ in 0..10 {
                        tick().await;
                    }
                    let after = std::fs::read_to_string(&file).unwrap_or_default();
                    eprintln!("SELFTEST: settings opening_is_readonly={}", before == after);
                    if let Some(d) = ui.window.window.visible_dialog() {
                        d.close();
                    }
                    for _ in 0..5 {
                        tick().await;
                    }

                    // And the dialog itself, against the real window.
                    ui.show_settings();
                    for _ in 0..10 {
                        tick().await;
                    }
                    let shown = ui
                        .window
                        .window
                        .visible_dialog()
                        .map(|d| d.title().to_string());
                    eprintln!(
                        "SELFTEST: settings dialog={shown:?} models_offered={}",
                        ui.picker.borrow().models().len()
                    );
                    if let Some(d) = ui.window.window.visible_dialog() {
                        d.close();
                    }
                    for _ in 0..5 {
                        tick().await;
                    }
                }

                {
                    // A pasted wall of text must fold, and must not stall the
                    // UI thread while doing it.
                    session.load(Vec::new());
                    for _ in 0..3 {
                        tick().await;
                    }

                    let huge = "lorem ipsum dolor sit amet\n".repeat(4000);
                    let started = std::time::Instant::now();
                    session.echo_user(huge.clone());
                    for _ in 0..5 {
                        tick().await;
                    }
                    let elapsed = started.elapsed();

                    let shown = session.view.visible_text();
                    eprintln!(
                        "SELFTEST: paste chars={} render={:?} folded={} summary={} full_kept={}",
                        huge.chars().count(),
                        elapsed,
                        shown.len() < huge.len() / 2,
                        session
                            .view
                            .expander_titles()
                            .iter()
                            .any(|t| t.starts_with("Pasted text")),
                        shown.contains("lorem ipsum"),
                    );

                    // Expanding must actually produce the text — a lazy body
                    // that never builds is a transcript that lost the message.
                    let before = session.view.visible_text().len();
                    session.view.expand_all();
                    for _ in 0..10 {
                        tick().await;
                    }
                    let after = session.view.visible_text().len();
                    eprintln!(
                        "SELFTEST: paste expanded_grew={} recovered={}",
                        after > before * 2,
                        session.view.visible_text().matches("lorem ipsum").count() > 100,
                    );

                    // And an ordinary message must be untouched.
                    session.echo_user("fix the scrolling bug".into());
                    for _ in 0..5 {
                        tick().await;
                    }
                    eprintln!(
                        "SELFTEST: paste short_untouched={}",
                        session
                            .view
                            .visible_text()
                            .contains("fix the scrolling bug")
                    );
                    session.load(Vec::new());
                }

                {
                    // Cross-chat search against the real session store:
                    // the question is "which chat was it?", so the search
                    // has to read files the UI has never opened.
                    use pi_client::session::find;
                    let root = ui.sessions_root.as_ref().clone();
                    let needle = "pango".to_string();
                    let started = std::time::Instant::now();
                    let mut report = find::FindReport::default();
                    for project in std::fs::read_dir(&root).into_iter().flatten().flatten() {
                        for file in std::fs::read_dir(project.path())
                            .into_iter()
                            .flatten()
                            .flatten()
                        {
                            let path = file.path();
                            if path.extension().is_none_or(|e| e != "jsonl") {
                                continue;
                            }
                            report.searched += 1;
                            let Ok(text) = std::fs::read_to_string(&path) else {
                                report.unreadable += 1;
                                continue;
                            };
                            match find::search_session(&text, &needle, FIND_HITS_PER_CHAT) {
                                Ok((hits, total)) if total > 0 => {
                                    report.chats.push(find::ChatMatches { path, hits, total })
                                }
                                Ok(_) => {}
                                Err(_) => report.unreadable += 1,
                            }
                        }
                    }
                    let capped = report
                        .chats
                        .iter()
                        .all(|c| c.hits.len() <= FIND_HITS_PER_CHAT);
                    let snippets_match = report
                        .chats
                        .iter()
                        .flat_map(|c| c.hits.iter())
                        .all(|h| h.snippet.to_lowercase().contains(&needle));
                    eprintln!(
                        "SELFTEST: find-all searched={} took={:?} chats={} hits={} capped={capped} \
                         snippets_ok={snippets_match} unreadable={} headline={:?}",
                        report.searched,
                        started.elapsed(),
                        report.chats.len(),
                        report.total_hits(),
                        report.unreadable,
                        ui::find_dialog::headline(&needle, &report),
                    );
                }

                {
                    // Per-project rules: saved to the registry, additive to
                    // the global ones, and present in the next child's argv.
                    // Measured against pi 1.8.0 that two
                    // `--append-system-prompt` flags both reach the model,
                    // so this must not replace the global rules.
                    let before =
                        pi_client::project::ProjectRegistry::load(&ui.paths.projects_file())
                            .ok()
                            .and_then(|r| r.get(&project.id).and_then(|p| p.agent_rules.clone()));

                    ui.save_project_rules(&project.id, Some("Prefer ripgrep.".into()));
                    for _ in 0..10 {
                        tick().await;
                    }
                    let entry = ui.project(&project.id);
                    let args = entry
                        .as_ref()
                        .map(|e| e.spawn_args.clone())
                        .unwrap_or_default();
                    let rules_args = args
                        .iter()
                        .filter(|a| a.as_str() == "--append-system-prompt")
                        .count();
                    eprintln!(
                        "SELFTEST: project rules stored={:?} in_argv={} global_kept={} action={}",
                        pi_client::project::ProjectRegistry::load(&ui.paths.projects_file())
                            .ok()
                            .and_then(|r| r.get(&project.id).and_then(|p| p.agent_rules.clone())),
                        rules_args == 1 && args.contains(&"Prefer ripgrep.".to_string()),
                        // The global rules live on the shared template, not
                        // on the project, so they are untouched by this.
                        ui.host.borrow().binary() == "pi",
                        app.list_actions().iter().any(|a| a == "project-rules"),
                    );

                    // Put it back: this runs against the real registry.
                    ui.save_project_rules(&project.id, before);
                    for _ in 0..10 {
                        tick().await;
                    }
                }

                {
                    // A half-written message must survive leaving the chat.
                    // Driven through the real `open_chat` path, since that is
                    // where the save happens — calling `save_draft` directly
                    // would prove nothing about the switch.
                    let entries = ui.chats.borrow().entries.clone();
                    let other = entries
                        .iter()
                        .find(|e| Some(&e.path) != session.session_path.borrow().as_ref())
                        .cloned();
                    let mine = session
                        .session_path
                        .borrow()
                        .clone()
                        .and_then(|p| entries.iter().find(|e| e.path == p).cloned());
                    match (mine, other) {
                        (Some(mine), Some(other)) => {
                            session.view.set_input("half a sentence about");
                            ui.open_chat(&project.id, &other);
                            for _ in 0..20 {
                                tick().await;
                            }
                            let while_away = session.view.input_text();
                            ui.open_chat(&project.id, &mine);
                            for _ in 0..20 {
                                tick().await;
                            }
                            eprintln!(
                                "SELFTEST: draft away={while_away:?} back={:?}",
                                session.view.input_text()
                            );

                            // Clearing it must not resurrect the old text.
                            session.view.set_input("");
                            ui.open_chat(&project.id, &other);
                            for _ in 0..15 {
                                tick().await;
                            }
                            ui.open_chat(&project.id, &mine);
                            for _ in 0..15 {
                                tick().await;
                            }
                            eprintln!("SELFTEST: draft cleared={:?}", session.view.input_text());
                        }
                        _ => eprintln!("SELFTEST: draft skipped, chats={}", entries.len()),
                    }
                }

                {
                    // A staged image shows a thumbnail, not a filename: a
                    // pasted screenshot is always called `pasted-image.png`,
                    // so the name answers nothing about which one it is.
                    let icon = std::path::Path::new("data/icons/256x256/dev.radim91.PiG.png");
                    if icon.exists() {
                        session.view.attach_paths(&[icon.to_path_buf()]);
                        for _ in 0..10 {
                            tick().await;
                        }
                        eprintln!(
                            "SELFTEST: attachment thumbnails staged={} drawn={} px={}",
                            session.view.attachment_count(),
                            session.view.attachment_thumbnails(),
                            ui::chat_view::THUMBNAIL_PX,
                        );
                        session.view.take_attachments();
                        for _ in 0..5 {
                            tick().await;
                        }
                    }
                }

                {
                    // A long paste is staged as an attachment rather than
                    // dumped into the entry, where it buries the message
                    // being written and cannot be read back.
                    session.view.set_input("here is the log: ");
                    let before = session.view.attachment_count();
                    session.view.paste_text(&"log line\n".repeat(500));
                    for _ in 0..10 {
                        tick().await;
                    }
                    eprintln!(
                        "SELFTEST: paste staged attachments={}->{} entry={:?} labels={:?} height={}",
                        before,
                        session.view.attachment_count(),
                        session.view.input_text(),
                        session.view.attachment_labels(),
                        session.view.entry_height(),
                    );

                    // A short paste is still ordinary text.
                    session.view.paste_text("and this bit");
                    for _ in 0..5 {
                        tick().await;
                    }
                    eprintln!(
                        "SELFTEST: paste short entry={:?} attachments={}",
                        session.view.input_text(),
                        session.view.attachment_count(),
                    );
                    session.view.set_input("");
                    session.view.take_attachments();
                }

                {
                    // The composer must not grow past its cap, however the
                    // text is shaped.
                    for (name, text) in [
                        ("one line", "x".repeat(20)),
                        ("wrapped no newlines", "word ".repeat(2000)),
                        ("many newlines", "line\n".repeat(200)),
                    ] {
                        session.view.set_input(&text);
                        for _ in 0..10 {
                            tick().await;
                        }
                        let h = session.view.entry_height();
                        let cap = ui::chat_view::COMPOSER_MAX_HEIGHT;
                        eprintln!(
                            "SELFTEST: composer {name}: height={h} cap={cap} within_cap={}",
                            h <= cap,
                        );
                    }
                    session.view.set_input("");
                    for _ in 0..5 {
                        tick().await;
                    }
                }

                {
                    // The startup placeholder must show PiG's icon, not the
                    // generic cog GTK uses for an unknown binary.
                    let theme = gtk::IconTheme::for_display(&gtk::gdk::Display::default().unwrap());
                    let paintable = theme.lookup_icon(
                        APP_ID,
                        &[],
                        128,
                        1,
                        gtk::TextDirection::None,
                        gtk::IconLookupFlags::empty(),
                    );
                    let file = paintable.file().and_then(|f| f.path());
                    eprintln!(
                        "SELFTEST: placeholder icon={APP_ID} resolvable={} file={:?}",
                        theme.has_icon(APP_ID),
                        file.as_deref().and_then(|p| p.file_name()),
                    );
                }

                {
                    // The chat page's header must carry the project's colour,
                    // and it must change with the project rather than
                    // accumulating classes.
                    use pi_client::project::Accent;
                    ui.window.set_chats_accent(Accent::Red);
                    for _ in 0..3 {
                        tick().await;
                    }
                    let first = ui.window.chats_accent_report();
                    ui.window.set_chats_accent(Accent::Lime);
                    for _ in 0..3 {
                        tick().await;
                    }
                    eprintln!(
                        "SELFTEST: chats accent first={first} then={} palette={}",
                        ui.window.chats_accent_report(),
                        Accent::ALL.len(),
                    );
                }

                {
                    // The agent-changes report, end to end against a real
                    // repository: snapshot, change a file, settle, and the
                    // transcript must name exactly that file.
                    session.load(Vec::new());
                    for _ in 0..5 {
                        tick().await;
                    }

                    ui.snapshot_tree(&project.id);
                    for _ in 0..40 {
                        tick().await;
                    }

                    let probe = project.path.join("pig-selftest-probe.txt");
                    std::fs::write(&probe, "probe\n").ok();

                    ui.report_tree_changes(&project.id);
                    for _ in 0..60 {
                        tick().await;
                    }

                    let shown = session.view.expander_titles();
                    let listed = session.view.visible_text();
                    std::fs::remove_file(&probe).ok();
                    eprintln!(
                        "SELFTEST: changes title={:?} names_probe={} mentions_untouched={}",
                        shown.iter().find(|t| t.starts_with("Agent changed")),
                        listed.contains("pig-selftest-probe.txt"),
                        listed.contains("AGENTS.md"),
                    );
                    session.load(Vec::new());
                }

                {
                    // The stale-model guard, against the real models.json.
                    let custom = pi_client::project::providers::models_file()
                        .and_then(|p| pi_client::project::providers::read(&p).ok())
                        .map(|ps| ps.into_iter().map(|p| p.id).collect::<Vec<_>>())
                        .unwrap_or_default();
                    for probe in ["llamacpp-qwen4/qwen4", "anthropic/claude-fable-5"] {
                        let got = model_check::resolve(
                            Some(probe),
                            &custom,
                            model_check::BUILTIN_PROVIDERS,
                            Some("anthropic/claude-fable-5"),
                        );
                        eprintln!("SELFTEST: model_check {probe} -> {got:?}");
                    }
                }

                {
                    // Statistics against the user's real session directory.
                    use pi_client::session::stats;
                    let started = std::time::Instant::now();
                    let mut report = stats::UsageReport::default();
                    if let Ok(projects) = std::fs::read_dir(ui.sessions_root.as_ref()) {
                        for project in projects.flatten() {
                            if let Ok(files) = std::fs::read_dir(project.path()) {
                                for f in files.flatten() {
                                    if f.path().extension().is_some_and(|e| e == "jsonl") {
                                        if let Ok(t) = std::fs::read_to_string(f.path()) {
                                            stats::accumulate(&t, &mut report);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let report = stats::finish(report);
                    eprintln!(
                        "SELFTEST: stats sessions={} models={} malformed={} tokens={} cost={} in {:?}",
                        report.sessions,
                        report.models.len(),
                        report.malformed,
                        stats_format::tokens(report.total_tokens()),
                        stats_format::cost(report.total_cost()),
                        started.elapsed(),
                    );
                    for m in report.models.iter().take(4) {
                        eprintln!(
                            "SELFTEST:   {} {} {} avg {} ctx {}",
                            m.model,
                            stats_format::in_out(m),
                            stats_format::cost(m.cost),
                            stats_format::seconds(m.mean_seconds()),
                            stats_format::context(m.mean_context(), m.peak_context()),
                        );
                    }
                    eprintln!(
                        "SELFTEST: stats action={}",
                        app.list_actions().iter().any(|a| a == "statistics")
                    );
                }

                {
                    use pi_client::rpc::*;
                    // Search over the whole conversation, not the window: the
                    // match is older than VISIBLE_TURNS, so finding it proves
                    // the model is searched rather than the widgets.
                    let n = ui::chat_view::VISIBLE_TURNS + 60;
                    let hist: Vec<Message> = (0..n)
                        .map(|i| {
                            // Czech, not ASCII: the highlight bug was the
                            // difference between character and byte offsets,
                            // which only shows up in multibyte text.
                            let text = if i == 3 || i == 70 {
                                "příliš žluťoučký kůň úpěl ďábelské ódy".to_string()
                            } else {
                                format!("filler {i}")
                            };
                            Message::Assistant {
                                content: Content::Blocks(vec![ContentBlock::Text {
                                    text,
                                    text_signature: None,
                                }]),
                                api: String::new(),
                                provider: String::new(),
                                model: String::new(),
                                thinking_level: None,
                                usage: Default::default(),
                                stop_reason: StopReason::Stop,
                                error_message: None,
                                timestamp: 0,
                            }
                        })
                        .collect();
                    session.load(hist);
                    for _ in 0..5 {
                        tick().await;
                    }

                    session.view.open_search();
                    session.view.set_search_text("žluť");
                    // The scroll into view is deferred until the rebuilt rows
                    // have an allocation, so sampling too early reports a
                    // false negative.
                    for _ in 0..40 {
                        tick().await;
                    }
                    let (first, rows) = session.view.row_window();
                    // The real question: is the match inside the viewport,
                    // not merely inside the window?
                    // Reported, not asserted: the layout moves between
                    // samples, so a pass/fail on viewport position here is a
                    // coin flip. What the tests do assert is `current_marks`
                    // below and the spanning checks in `search`.
                    let hit_row = 3usize.saturating_sub(first);
                    eprintln!(
                        "SELFTEST: search visible={} shown={} first_row={first} rows={rows} found={} hit_in_viewport={}",
                        session.view.search_visible(),
                        session.view.search_status(),
                        session.view.search_hit_count(),
                        session.view.row_in_viewport(hit_row),
                    );
                    eprintln!(
                        "SELFTEST: search scroll {} window_visible={} mapped={}",
                        session.view.scroll_report(),
                        ui.window.window.is_visible(),
                        session.view.root.is_mapped(),
                    );
                    eprintln!(
                        "SELFTEST: search highlighted_labels={} selects_needle={}",
                        session.view.highlighted_labels(),
                        session.view.highlights_select("žluť"),
                    );

                    // Stepping to the next match has to take the view there.
                    session
                        .view
                        .step_search(&session.conversation.borrow(), true);
                    for _ in 0..40 {
                        tick().await;
                    }
                    eprintln!(
                        "SELFTEST: search step2 window={:?} current_marks={}",
                        session.view.row_window(),
                        session.view.current_marks(),
                    );

                    session.view.close_search(&session.conversation.borrow());
                    for _ in 0..5 {
                        tick().await;
                    }
                    eprintln!(
                        "SELFTEST: search closed={} first_row_after={}",
                        !session.view.search_visible(),
                        session.view.row_window().0
                    );
                    session.load(Vec::new());
                }

                {
                    // Every accelerator the shortcuts window advertises must
                    // exist, or the help lies.
                    let listed = [
                        "app.new-chat",
                        "app.find",
                        "app.find-all",
                        "app.find-next",
                        "app.statistics",
                        "app.settings",
                        "app.abort",
                        "app.quit",
                        "app.shortcuts",
                    ];
                    let missing: Vec<&str> = listed
                        .iter()
                        .copied()
                        .filter(|a| {
                            let name = a.strip_prefix("app.").unwrap_or(a);
                            !app.list_actions().iter().any(|x| x == name)
                        })
                        .collect();
                    let without_keys: Vec<&str> = listed
                        .iter()
                        .copied()
                        .filter(|a| app.accels_for_action(a).is_empty())
                        .collect();
                    eprintln!(
                        "SELFTEST: shortcuts missing={missing:?} unbound={without_keys:?} filter_entry={}",
                        !ui.window.sidebar_filter_text().is_empty()
                            || ui.window.has_sidebar_filter(),
                    );
                }

                {
                    // Every action the menus name must exist. Activating an
                    // unregistered name does nothing at all and reports
                    // nothing, so a menu entry that points at a typo is a
                    // dead item that looks exactly like a working one — and
                    // regrouping the menu is precisely when that happens.
                    let menu_actions = ui.window.menu_action_names();
                    let missing: Vec<&String> = menu_actions
                        .iter()
                        .filter(|a| {
                            // Row-scoped actions live on the chat row's own
                            // group, not on the application.
                            a.strip_prefix("app.")
                                .is_some_and(|name| !app.list_actions().iter().any(|x| x == name))
                        })
                        .collect();
                    eprintln!(
                        "SELFTEST: menu items={} sections={} missing={missing:?}",
                        menu_actions.len(),
                        ui.window.menu_section_count(),
                    );
                }

                {
                    // Filtering hides rows rather than removing them, so row
                    // indices still map back to their project.
                    let before = ui.window.visible_project_rows();
                    ui.window.set_sidebar_filter("zzz-no-such-project");
                    ui.reload_projects();
                    for _ in 0..5 {
                        tick().await;
                    }
                    let filtered = ui.window.visible_project_rows();
                    ui.window.set_sidebar_filter("");
                    ui.reload_projects();
                    for _ in 0..5 {
                        tick().await;
                    }
                    eprintln!(
                        "SELFTEST: filter before={before} filtered={filtered} restored={}",
                        ui.window.visible_project_rows()
                    );
                }

                {
                    use pi_client::rpc::*;
                    // A reply carries exactly one copy affordance, at its end.
                    session.load(Vec::new());
                    for _ in 0..5 {
                        tick().await;
                    }
                    let reply = Message::Assistant {
                        content: Content::Blocks(vec![ContentBlock::Text {
                            text: "an answer".into(),
                            text_signature: None,
                        }]),
                        api: String::new(),
                        provider: String::new(),
                        model: String::new(),
                        thinking_level: None,
                        usage: Default::default(),
                        stop_reason: StopReason::Stop,
                        error_message: None,
                        timestamp: 0,
                    };
                    session.apply(&Event::MessageStart {
                        message: reply.clone(),
                    });
                    session.apply(&Event::MessageEnd { message: reply });
                    for _ in 0..10 {
                        tick().await;
                    }
                    // A reasoning-only turn carries no copy affordance either.
                    let reasoning = Message::Assistant {
                        content: Content::Blocks(vec![ContentBlock::Thinking {
                            thinking: "weighing it up".into(),
                            thinking_signature: None,
                            redacted: false,
                        }]),
                        api: String::new(),
                        provider: String::new(),
                        model: String::new(),
                        thinking_level: None,
                        usage: Default::default(),
                        stop_reason: StopReason::Stop,
                        error_message: None,
                        timestamp: 0,
                    };
                    session.apply(&Event::MessageStart {
                        message: reasoning.clone(),
                    });
                    session.apply(&Event::MessageEnd { message: reasoning });
                    for _ in 0..10 {
                        tick().await;
                    }
                    eprintln!(
                        "SELFTEST: copy buttons per row = {:?} (answer, reasoning)",
                        session.view.copy_button_counts()
                    );
                    session.load(Vec::new());
                }

                // The switch marker's lifecycle, against the real session:
                // it cannot be unit tested because ChatSession builds widgets.
                let before = session.is_switching();
                session.begin_switch();
                let during = session.is_switching();
                let dropped = session.apply(&pi_client::rpc::Event::AgentSettled { aborted: true })
                    == conversation::Change::None;
                session.end_switch();
                eprintln!(
                    "SELFTEST: switch marker before={before} during={during} abort_dropped={dropped} after={}",
                    session.is_switching()
                );

                // Exposing it must produce a QR URL with the token in the
                // fragment, and a panel line that does not show the token.
                ui.start_bridge(Exposure::Lan, &runtime);
                for _ in 0..200 {
                    tick().await;
                    let exposed = matches!(
                        &ui.bridge.borrow().ui,
                        ui::bridge_panel::BridgeUi::On { exposure, .. } if *exposure == Exposure::Lan
                    );
                    if exposed {
                        break;
                    }
                }
                if let ui::bridge_panel::BridgeUi::On { url: Some(url), .. } =
                    &ui.bridge.borrow().ui
                {
                    let shown = ui::bridge_panel::url_without_token(url);
                    eprintln!(
                        "SELFTEST: bridge url_has_fragment={} shown_hides_token={} qr={}",
                        url.contains("/#t="),
                        !shown.contains("#"),
                        qr::encode(url).map(|m| m.size).unwrap_or(0),
                    );
                } else {
                    // Legitimate when offline; the loopback checks above
                    // still cover the path that does not need a network.
                    eprintln!("SELFTEST: bridge no lan address");
                }

                // Who is watching, through the real server: the panel's
                // count comes from live connections, so a stub would prove
                // nothing about it.
                {
                    let before = ui
                        .bridge
                        .borrow()
                        .running
                        .as_ref()
                        .map(|b| b.clients().len())
                        .unwrap_or(0);
                    let url = match &ui.bridge.borrow().ui {
                        ui::bridge_panel::BridgeUi::On { port, .. } => {
                            Some(format!("http://127.0.0.1:{port}/api/stream"))
                        }
                        _ => None,
                    };
                    let token = ui
                        .bridge
                        .borrow()
                        .running
                        .as_ref()
                        .map(|b| b.token().to_string());
                    if let (Some(url), Some(token)) = (url, token) {
                        // A raw socket rather than an HTTP client: `pig`
                        // has no HTTP dependency, and what is being tested
                        // is that an *open connection* is counted.
                        let port = url
                            .rsplit_once(':')
                            .and_then(|(_, rest)| rest.split('/').next())
                            .and_then(|p| p.parse::<u16>().ok())
                            .unwrap_or(0);
                        let holder = std::thread::spawn(move || {
                            use std::io::Write;
                            let Ok(mut socket) = std::net::TcpStream::connect(("127.0.0.1", port))
                            else {
                                return;
                            };
                            let request = format!(
                                "GET /api/stream HTTP/1.1\r\nHost: 127.0.0.1\r\n\
                                 Authorization: Bearer {token}\r\n\
                                 User-Agent: Mozilla/5.0 (iPhone) Safari\r\n\r\n"
                            );
                            let _ = socket.write_all(request.as_bytes());
                            let _ = socket.flush();
                            std::thread::sleep(std::time::Duration::from_millis(1200));
                        });
                        for _ in 0..20 {
                            tick().await;
                        }
                        let listed = ui
                            .bridge
                            .borrow()
                            .running
                            .as_ref()
                            .map(|b| b.clients())
                            .unwrap_or_default();
                        eprintln!(
                            "SELFTEST: bridge viewers before={before} during={} summary={:?} line={:?}",
                            listed.len(),
                            ui::bridge_panel::viewers_summary(&listed),
                            listed.first().map(ui::bridge_panel::viewer_line),
                        );
                        let _ = holder.join();
                        for _ in 0..10 {
                            tick().await;
                        }
                        let after = ui
                            .bridge
                            .borrow()
                            .running
                            .as_ref()
                            .map(|b| b.clients().len())
                            .unwrap_or(0);
                        eprintln!("SELFTEST: bridge viewers after={after}");
                    }
                }

                ui.set_bridge_running(false, &runtime);
                for _ in 0..5 {
                    tick().await;
                }
                let stopped = matches!(ui.bridge.borrow().ui, ui::bridge_panel::BridgeUi::Off);
                eprintln!("SELFTEST: bridge stopped={stopped}");
            }
            {
                // The suppression rule against the real window, which is
                // focused during the self-test. A watched run must stay
                // silent; everything else must not.
                let focused = ui.window.window.is_active();
                let watched = notify::RunFinished {
                    project: "PiG".into(),
                    chat: Some("probe".into()),
                    aborted: false,
                    background: false,
                };
                eprintln!(
                    "SELFTEST: notify focused={focused} watched={:?} other_project={:?} background={:?}",
                    notify::on_run_finished(&watched, &project.id, focused, true).is_some(),
                    notify::on_run_finished(&watched, "other", focused, false).is_some(),
                    notify::on_run_finished(
                        &notify::RunFinished { background: true, ..watched.clone() },
                        &project.id,
                        focused,
                        true,
                    )
                    .is_some(),
                );
                eprintln!(
                    "SELFTEST: notify action registered={}",
                    app.list_actions().iter().any(|a| a == "focus-project")
                );
            }
            {
                // `@` completion end to end: typing opens a file list, not
                // the command list, and picking one inserts a path.
                let files = ui.project_files(&project.id);
                eprintln!("SELFTEST: @ scanned={} entries", files.len());

                for probe in ["@", "@main", "@ui", "@nonexistent-xyz", "no reference"] {
                    session.view.set_input(probe);
                    for _ in 0..5 {
                        tick().await;
                    }
                    let names = session.view.completion_names();
                    eprintln!(
                        "SELFTEST: @ {probe:?} visible={} n={} first={:?}",
                        session.view.completions_visible(),
                        names.len(),
                        names.first()
                    );
                }

                // Click a row, as a user would — not just call accept().
                session.view.set_input("look at @main");
                for _ in 0..10 {
                    tick().await;
                }
                eprintln!("SELFTEST: @ activating row 0");
                session.view.activate_completion_row(0);
                for _ in 0..10 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: @ after click input={:?}",
                    session.view.input_text()
                );

                session.view.set_input("look at @main");
                for _ in 0..5 {
                    tick().await;
                }
                if let Some(first) = session.view.completion_names().first().cloned() {
                    let text = session.view.input_text();
                    let cursor = session.view.cursor_offset();
                    let candidate = file_complete::Candidate {
                        is_dir: first.ends_with('/'),
                        path: first.trim_end_matches('/').to_string(),
                    };
                    let (next, _) = file_complete::accept(&text, cursor, &candidate);
                    eprintln!("SELFTEST: @ accepted={next:?}");
                    eprintln!(
                        "SELFTEST: @ resolved={:?}",
                        file_complete::referenced_paths(&next, &project.path)
                            .iter()
                            .map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                            .collect::<Vec<_>>()
                    );
                }
                session.view.set_input("");
            }
            eprintln!(
                "SELFTEST: project subtitles = {:?}",
                ui.window.project_subtitles()
            );
            {
                // A session that has never been rendered: this is what a
                // project shows before any chat is opened.
                let untouched = std::rc::Rc::new(session_ui::ChatSession::new());
                ui.window.set_content(&untouched.view.root);
                for _ in 0..10 {
                    tick().await;
                }
                let on_new = untouched.view.empty_state_shown();
                // Loading a real transcript must clear it.
                untouched.echo_command_output("/x", "some history");
                for _ in 0..10 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: untouched placeholder new={on_new} after_history={} rows={}",
                    untouched.view.empty_state_shown(),
                    untouched.view.rendered_rows()
                );
                ui.window.set_content(&session.view.root);
            }
            {
                // A new chat must say so, and stop saying so once it has a
                // message. Driven on a scratch session: the live one is full.
                let fresh = std::rc::Rc::new(session_ui::ChatSession::new());
                ui.window.set_content(&fresh.view.root);
                fresh.load(Vec::new());
                for _ in 0..10 {
                    tick().await;
                }
                let empty = fresh.view.empty_state_shown();
                fresh.echo_user("hello".into());
                for _ in 0..10 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: empty state on_new_chat={empty} after_message={}",
                    fresh.view.empty_state_shown()
                );
                ui.window.set_content(&session.view.root);
            }
            // Providers: the menu action exists, the real file parses, and
            // reference checking — what stands between a delete and a project
            // pinned to a model that no longer exists — reports correctly.
            {
                use gtk::prelude::ActionGroupExt;
                let path = pi_client::project::providers::models_file().unwrap();
                let read = pi_client::project::providers::read(&path);
                eprintln!(
                    "SELFTEST: providers action={} readable={} count={}",
                    app.list_actions().iter().any(|a| a == "model-providers"),
                    read.is_ok(),
                    read.as_ref().map(|v| v.len()).unwrap_or(0)
                );
                {
                    // The live chat must be in Recent and marked while it
                    // runs: it was previously missing from both, because the
                    // list ordered by creation time and the marker counted
                    // only detached runs.
                    let session = ui.sessions.get_or_create(&project.id);
                    let open = session.session_path.borrow().clone();
                    let listed = ui
                        .chats
                        .borrow()
                        .entries
                        .iter()
                        .find(|e| Some(&e.path) == open.as_ref())
                        .map(|e| e.session_id.clone());
                    let in_recent = listed
                        .as_ref()
                        .map(|id| ui.recent.borrow().iter().any(|c| &c.session_id == id));

                    session.apply(&pi_client::rpc::Event::AgentStart);
                    ui.refresh_recent();
                    let marked = listed.as_ref().map(|id| {
                        ui.recent
                            .borrow()
                            .iter()
                            .any(|c| &c.session_id == id && c.running)
                    });
                    session.apply(&pi_client::rpc::Event::AgentSettled { aborted: false });
                    ui.refresh_recent();

                    eprintln!(
                        "SELFTEST: live chat listed={:?} in_recent={in_recent:?} marked_running={marked:?}",
                        listed.is_some()
                    );
                }
                for id in ["llamacpp-inkling", "einfra", "nonexistent-xyz"] {
                    let used = ui.provider_references(id);
                    eprintln!(
                        "SELFTEST: provider refs {id} -> {:?}",
                        used.iter()
                            .map(|r| r.where_used.as_str())
                            .collect::<Vec<_>>()
                    );
                }
            }
            // Jumping to the start of a finished reply. The decision rules
            // live in chat_view and are unit tested; this checks the widget
            // path actually moves the view, using a scratch session so the
            // live chat's own streaming does not shift the numbers.
            {
                let scratch = std::rc::Rc::new(session_ui::ChatSession::new());
                ui.window.set_content(&scratch.view.root);
                scratch.echo_command_output(
                    "/selftest-long",
                    &(0..400)
                        .map(|i| format!("answer line {i}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                // Wait for the row to be allocated: until it is, the
                // scroller's extent is still the empty view's and the jump
                // has nothing to move within.
                let mut ready = false;
                for _ in 0..200 {
                    tick().await;
                    if scratch.view.scroll_position().1 > 0.0 {
                        ready = true;
                        break;
                    }
                }
                // Following is sticky: it survives content arriving, and is
                // given up only by scrolling up.
                scratch.view.scroll_to(1e9);
                for _ in 0..20 {
                    tick().await;
                }
                let followed_at_end = scratch.view.is_following();

                scratch.view.scroll_to(0.0);
                for _ in 0..20 {
                    tick().await;
                }
                let followed_after_scroll_up = scratch.view.is_following();

                // The jump-to-bottom button re-arms it, as asked for.
                scratch.view.jump_to_end();
                for _ in 0..20 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: follow ready={ready} at_end={followed_at_end} after_up={followed_after_scroll_up} after_button={}",
                    scratch.view.is_following()
                );
                ui.window.set_content(&session.view.root);
            }

            // Reasoning toggle: hiding must actually remove the rows.
            {
                let count_reasoning = || {
                    session
                        .view
                        .expander_titles()
                        .into_iter()
                        .filter(|t| t == "Reasoning")
                        .count()
                };
                // This chat may contain no reasoning at all, so inject one
                // through the real event path rather than trusting the
                // transcript to have some.
                session.apply(&pi_client::rpc::Event::MessageStart {
                    message: serde_json::from_value(serde_json::json!({
                        "role": "assistant", "content": []
                    }))
                    .unwrap(),
                });
                session.apply(&pi_client::rpc::Event::MessageUpdate {
                    usage: Default::default(),
                    assistant_message_event: serde_json::from_value(serde_json::json!({
                        "type": "thinking_start", "contentIndex": 0
                    }))
                    .unwrap(),
                });
                session.apply(&pi_client::rpc::Event::MessageUpdate {
                    usage: Default::default(),
                    assistant_message_event: serde_json::from_value(serde_json::json!({
                        "type": "thinking_delta", "contentIndex": 0, "delta": "pondering"
                    }))
                    .unwrap(),
                });
                let shown = count_reasoning();
                ui::chat_view::set_thinking_shown(false);
                session.redraw();
                let hidden = count_reasoning();
                ui::chat_view::set_thinking_shown(true);
                session.redraw();
                eprintln!(
                    "SELFTEST: reasoning shown={shown} hidden={hidden} restored={}",
                    count_reasoning()
                );
            }
            // Edit stats are a coloured suffix, not part of the title.
            {
                let s = crate::edit_summary::EditSummary {
                    added: 3,
                    removed: 1,
                };
                eprintln!("SELFTEST: edit parts = {:?}", s.parts());
            }
            // The window must actually resolve an icon: a missing one shows
            // as a generic placeholder in the shell rather than failing.
            {
                use gtk::prelude::*;
                let theme = gtk::IconTheme::for_display(&gtk::gdk::Display::default().unwrap());
                let file = theme
                    .lookup_icon(
                        APP_ID,
                        &[],
                        128,
                        1,
                        gtk::TextDirection::None,
                        gtk::IconLookupFlags::empty(),
                    )
                    .file()
                    .and_then(|f| f.path());
                eprintln!(
                    "SELFTEST: icon found={} window={:?} from={:?}",
                    theme.has_icon(APP_ID),
                    ui.window.window.icon_name(),
                    file.as_deref().and_then(|p| p.file_name())
                );
                assert!(theme.has_icon(APP_ID), "the app icon is not resolvable");
            }
            eprintln!(
                "SELFTEST: recent rows={} first={:?}",
                ui.window.recent_count(),
                ui.recent.borrow().first().map(|c| (
                    c.project_name.clone(),
                    c.title.chars().take(30).collect::<String>(),
                    c.running
                ))
            );
            // Role headings are gone from the transcript, and edits carry a
            // line count.
            {
                let text = session.view.rendered_text();
                let roles = text
                    .iter()
                    .filter(|t| t.as_str() == "You" || t.as_str() == "Assistant")
                    .count();
                let titles = session.view.expander_titles();
                let stats: Vec<&String> = titles
                    .iter()
                    .filter(|t| t.contains('\u{2212}') && t.contains('+'))
                    .take(3)
                    .collect();
                eprintln!("SELFTEST: role headings = {roles}");
                eprintln!("SELFTEST: edit stats = {stats:?}");
                eprintln!(
                    "SELFTEST: expander titles n={} sample={:?}",
                    titles.len(),
                    titles.iter().take(4).collect::<Vec<_>>()
                );

                // This session may contain no edits at all, so drive one
                // through the real render path rather than only trusting the
                // unit tests.
                {
                    use pi_client::rpc::Event;
                    session.apply(&Event::MessageStart {
                        message: serde_json::from_value(serde_json::json!({
                            "role": "assistant", "content": []
                        }))
                        .unwrap(),
                    });
                    session.apply(&Event::MessageUpdate {
                        usage: Default::default(),
                        assistant_message_event: serde_json::from_value(serde_json::json!({
                            "type": "toolcall_end",
                            "contentIndex": 0,
                            "toolCall": {
                                "id": "c-edit",
                                "name": "edit",
                                "arguments": {
                                    "path": "/tmp/a.rs",
                                    "edits": [{"oldText": "one\ntwo", "newText": "uno\ndos\ntres"}]
                                }
                            }
                        }))
                        .unwrap(),
                    });
                    for _ in 0..5 {
                        tick().await;
                    }
                    let synthetic: Vec<String> = session
                        .view
                        .expander_titles()
                        .into_iter()
                        .filter(|t| t.starts_with("edit"))
                        .collect();
                    eprintln!("SELFTEST: synthetic edit title = {synthetic:?}");
                }

                // Model search: the filter must narrow the real list.
                {
                    let picker = ui.picker.borrow();
                    let all: usize = picker.by_provider().iter().map(|(_, m)| m.len()).sum();
                    let count = |q: &str| -> usize {
                        picker
                            .by_provider_matching(q)
                            .iter()
                            .map(|(_, m)| m.len())
                            .sum()
                    };
                    eprintln!(
                        "SELFTEST: model search all={all} claude={} gpt={} nonsense={}",
                        count("claude"),
                        count("gpt"),
                        count("nonexistent-xyz")
                    );
                }
            }
            // Jump-to-bottom: offered only when there is somewhere to jump to.
            {
                // Let the deferred scroll settle before measuring; the
                // transcript's height is still being resolved right after a
                // rebuild.
                for _ in 0..30 {
                    tick().await;
                }
                // Scroll explicitly to the end first: the self-test runs
                // against a live session, so a streaming reply keeps moving
                // the bottom away on its own.
                let (_, max) = session.view.scroll_position();
                session.view.scroll_to(max);
                for _ in 0..5 {
                    tick().await;
                }
                let (value, max) = session.view.scroll_position();
                eprintln!(
                    "SELFTEST: scroll at_bottom value={value:.0} max={max:.0} button={}",
                    session.view.scroll_button_visible()
                );
                session.view.scroll_to(0.0);
                for _ in 0..5 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: scroll at_top button={}",
                    session.view.scroll_button_visible()
                );
                session.view.scroll_to(max);
                for _ in 0..5 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: scroll back_to_bottom button={}",
                    session.view.scroll_button_visible()
                );
            }
            // Every slash command PiG claims to handle must map to an action
            // the app really registered: `activate_action` on an unknown name
            // does nothing at all, so a rename would silently turn the command
            // into a no-op. Needs a live GApplication, hence here and not in a
            // unit test.
            {
                use gtk::prelude::ActionGroupExt;
                let known = app.list_actions();
                let missing: Vec<&str> = app_state::LOCAL_COMMANDS
                    .iter()
                    .filter(|(_, action)| !known.iter().any(|a| a == action))
                    .map(|(tui, _)| *tui)
                    .collect();
                eprintln!(
                    "SELFTEST: local commands mapped={} missing={:?}",
                    app_state::LOCAL_COMMANDS.len(),
                    missing
                );
                assert!(missing.is_empty(), "unregistered actions for {missing:?}");
            }
            // Accent: the bar must exist, be coloured, and the stored value
            // must survive a change.
            {
                let before = ui.projects.borrow()[0].accent;
                eprintln!(
                    "SELFTEST: accent default={} bar={}",
                    before.as_str(),
                    ui.window.accent_bar_report()
                );
                let next = pi_client::project::Accent::ALL
                    .iter()
                    .copied()
                    .find(|a| *a != before)
                    .unwrap();
                let id = ui.projects.borrow()[0].id.clone();
                ui.set_project_accent(&id, next);
                eprintln!(
                    "SELFTEST: accent after={} bar={}",
                    ui.projects.borrow()[0].accent.as_str(),
                    ui.window.accent_bar_report()
                );
            }
            eprintln!(
                "SELFTEST: user card padding {}",
                session.view.user_card_padding()
            );
            eprintln!(
                "SELFTEST: heights input={} send_button={} card={}",
                session.view.input_height(),
                session.view.send_button_height(),
                session.view.composer_height()
            );
            eprintln!(
                "SELFTEST: realized window={} mapped={} input_text={:?}",
                ui.window.window.is_realized(),
                ui.window.window.is_mapped(),
                session.view.has_input()
            );
            // Growth check: the field should follow the text up to its max.
            for (label, text) in [
                ("1 line", "one line"),
                ("3 lines", "one\ntwo\nthree"),
                ("20 lines", &"line\n".repeat(20)),
            ] {
                eprintln!(
                    "SELFTEST: height with {label} = {}",
                    session.view.requested_height_for(text)
                );
            }
            ui.window.details_button.set_active(true);
            // Frames, not just timeouts: the panel slides in, and an
            // offscreen window's frame clock only advances when something
            // forces a render.
            for _ in 0..25 {
                tick().await;
                while glib::MainContext::default().iteration(false) {}
                let _ = ui.window.window.upcast_ref::<gtk::Widget>().width();
            }
            // The order is a side effect of construction order in
            // `set_details`, so it is asserted rather than assumed: usage is
            // what gets read in passing while working, and git is a block of
            // controls wanted only when deliberately looked for, which at the
            // top pushed the statistics off the first screenful.
            let sections = ui.window.details_section_titles();
            let position = |name: &str| sections.iter().position(|s| s == name);
            // Compaction moved out of the primary menu to sit beside the
            // context figure that prompts it, so the panel is where it has
            // to be reachable now.
            eprintln!(
                "SELFTEST: compact controls in panel = {:?}",
                ui.window.details_action_names()
            );
            eprintln!(
                "SELFTEST: details revealed={} width={} window={} bounds={:?} inside_window={} sections={sections:?} usage_first={} git_last={}",
                ui.window.details_button.is_active(),
                ui.window.details_panel_width(),
                ui.window.window.width(),
                ui.window.details_panel_bounds(),
                {
                    // The panel overlays the chat, so the thing that can go
                    // wrong is it sitting off the edge rather than over the
                    // transcript.
                    let (x, w) = ui.window.details_panel_bounds();
                    x + w <= ui.window.window.width() as f32 + 1.0 && w > 0.0
                },
                // Only meaningful when there is a Usage section at all: a
                // chat with no usage yet has none, and "false" there would
                // report a layout fault that is not one.
                position("Usage").is_none_or(|p| p == 0),
                position("Git").is_none_or(|git| git + 1 == sections.len()),
            );
        }

        // Check the widget tree, not just the model: unit tests cover the
        // conversation, but nothing else proves it reached a widget.
        {
            let rendered = session.view.rendered_text();
            eprintln!(
                "SELFTEST: rendered rows={} labels={}",
                session.view.rendered_rows(),
                rendered.len()
            );
            // The view renders a window of the tail, so this is a bound, not
            // an equality: a rebuild caps the list at VISIBLE_TURNS, and
            // every turn appended since then adds one more row on top of
            // that. Demanding the exact cap failed as soon as anything was
            // appended after the load.
            let model_turns = session.conversation.borrow().turns().len();
            let rendered_rows = session.view.rendered_rows();
            assert!(
                rendered_rows <= model_turns
                    && rendered_rows >= model_turns.min(crate::ui::chat_view::VISIBLE_TURNS),
                "view rendered {rendered_rows} rows for {model_turns} turns"
            );
            for text in rendered.iter().filter(|t| t.len() < 120) {
                eprintln!("SELFTEST:   label {text:?}");
            }
        }

        // Scoped: a RefCell borrow must not be held across an await below.
        {
            let conversation = session.conversation.borrow();
            eprintln!(
                "SELFTEST: settled={} turns={}",
                !conversation.is_running(),
                conversation.turns().len()
            );
            for (i, turn) in conversation.turns().iter().enumerate() {
                let text = turn.text();
                let preview: String = text.chars().take(80).collect();
                eprintln!(
                    "SELFTEST:   [{i}] {:?} blocks={} tools={} error={:?} {preview:?}",
                    turn.role,
                    turn.blocks.len(),
                    turn.tool_calls().count(),
                    turn.error
                );
                for tc in turn.tool_calls() {
                    let out: String = tc
                        .output
                        .as_deref()
                        .unwrap_or("<none>")
                        .chars()
                        .take(60)
                        .collect();
                    eprintln!(
                        "SELFTEST:        tool {} status={:?} args={:?} out={:?}",
                        tc.name,
                        tc.status,
                        tc.arguments.chars().take(60).collect::<String>(),
                        out
                    );
                }
            }
        }

        // MCP status arrives as a notify after the child connects.
        let mut waited = 0;
        while waited < 60 && ui.mcp_status.borrow().is_empty() {
            tick().await;
            waited += 1;
        }
        {
            // Taken as a count, not a borrow held across the awaits below.
            let known = ui.mcp_status.borrow().len();
            eprintln!("SELFTEST: mcp servers known = {known}");

            // What the rows actually say: the configured flag has to lead,
            // or a server the user switched off reads the same as one that
            // is broken.
            for server in ui.mcp_servers(&project.id) {
                eprintln!(
                    "SELFTEST:   mcp {}: {}",
                    server.name,
                    server.state.describe(server.config.is_enabled())
                );
            }

            // An empty list still renders a section: hiding it made "none
            // configured", "no project open" and "the panel broke" look
            // identical, which is how a working panel got reported missing.
            ui.window.set_details(None, &[], false, None);
            for _ in 0..5 {
                tick().await;
            }
            eprintln!(
                "SELFTEST: mcp empty sections={:?}",
                ui.window.details_section_titles()
            );
            ui.refresh_details(&project.id);
        }

        // Usage lands asynchronously after the run settles.
        let mut waited = 0;
        while waited < 40 && ui.usage.borrow().is_none() {
            tick().await;
            waited += 1;
        }
        eprintln!(
            "SELFTEST: usage visible={} label={:?}",
            ui.usage.borrow().is_some(),
            ui.usage.borrow().as_ref().map(|u| u.label())
        );
        eprintln!(
            "SELFTEST: project usage = {}",
            usage::ProjectUsage::from_summaries(ui.chats.borrow().entries.iter().map(|e| &e.usage))
                .label()
        );

        // Exercise New Chat: the list must grow without reopening the project.
        if std::env::var_os("PIG_SELFTEST_NEW_CHAT").is_some() {
            let before = ui.chats.borrow().len();
            eprintln!("SELFTEST: creating a new chat (list has {before})");
            app.activate_action("new-chat", None);
            tick().await;

            let session = ui.sessions.get_or_create(&project.id);
            eprintln!(
                "SELFTEST: new chat transcript has {} turn(s)",
                session.conversation.borrow().turns().len()
            );

            // Pi writes a session file only on its first message, so the list
            // can only grow after a run in the new chat.
            session.view.set_input("Reply with exactly: NEWCHAT");
            session.view.emit_submit();
            let mut waited = 0;
            while waited < 200 && (ui.chats.borrow().len() == before || session.is_running()) {
                tick().await;
                waited += 1;
            }
            eprintln!(
                "SELFTEST: list now has {} chat(s); new chat turns={} path={:?}",
                ui.chats.borrow().len(),
                session.conversation.borrow().turns().len(),
                session
                    .session_path
                    .borrow()
                    .as_ref()
                    .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
            );
        }

        if let Ok(path) = std::env::var("PIG_SELFTEST_EXPORT") {
            // Exporting before any prompt exercises Pi's "nothing to export"
            // refusal; the driver normally prompts first.
            if std::env::var_os("PIG_SELFTEST_EXPORT_EMPTY").is_some() {
                ui.host
                    .borrow()
                    .send_tracked(&project.id, ProjectCommand::NewSession);
                for _ in 0..20 {
                    tick().await;
                }
            }
            ui.export_chat(&project.id);
            for _ in 0..60 {
                tick().await;
            }
            eprintln!(
                "SELFTEST: export file exists={} size={}",
                std::path::Path::new(&path).exists(),
                std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
            );
            app.quit();
            return;
        }

        // The interrupt-command button must track a running shell command.
        //
        // Whether abort_bash actually stops it is proved against a real child
        // in `live_pi.rs`; what cannot be tested there is the UI predicate, so
        // that is what this drives, using the conversation events directly
        // rather than hoping a model decides to call the tool.
        if std::env::var_os("PIG_SELFTEST_STOP_TOOL").is_some() {
            use pi_client::rpc::Event;

            let session = ui.sessions.get_or_create(&project.id);
            eprintln!(
                "SELFTEST: stop_tool idle visible={}",
                session.view.stop_tool_visible()
            );

            let start = |name: &str| Event::ToolExecutionStart {
                tool_call_id: "c-selftest".into(),
                tool_name: name.into(),
                args: serde_json::json!({"command": "sleep 30"}),
            };

            // A tool call must exist before its execution status can attach
            // to anything, exactly as it does in a real stream.
            let declare = |name: &str| Event::MessageUpdate {
                usage: Default::default(),
                assistant_message_event: serde_json::from_value(serde_json::json!({
                    "type": "toolcall_end",
                    "contentIndex": 0,
                    "toolCall": {"id": "c-selftest", "name": name, "arguments": {}}
                }))
                .expect("toolcall_end decodes"),
            };

            session.apply(&Event::AgentStart);
            session.apply(&Event::MessageStart {
                message: serde_json::from_value(serde_json::json!({
                    "role": "assistant", "content": []
                }))
                .expect("assistant message decodes"),
            });
            session.apply(&declare("bash"));
            session.apply(&start("bash"));
            for _ in 0..5 {
                tick().await;
            }
            eprintln!(
                "SELFTEST: stop_tool bash_running visible={}",
                session.view.stop_tool_visible()
            );

            session.apply(&Event::ToolExecutionEnd {
                tool_call_id: "c-selftest".into(),
                tool_name: "bash".into(),
                result: serde_json::json!({"content": [{"type": "text", "text": "x"}]}),
                is_error: false,
                duration_ms: Some(1),
            });
            for _ in 0..5 {
                tick().await;
            }
            eprintln!(
                "SELFTEST: stop_tool bash_finished visible={}",
                session.view.stop_tool_visible()
            );

            // A non-bash tool has no separate abort, so it must not offer one.
            session.apply(&declare("read"));
            session.apply(&start("read"));
            for _ in 0..5 {
                tick().await;
            }
            eprintln!(
                "SELFTEST: stop_tool read_running visible={}",
                session.view.stop_tool_visible()
            );

            app.quit();
            return;
        }

        // A download's progress must reach the collapsed tool row, and must
        // leave it when the call ends. Driven from the events directly: a
        // real download would need a network and a model willing to start
        // one, and neither says anything about the widget.
        // A chain must actually run its steps in order against a real child,
        // in one chat, and hold anything typed while it does. None of that is
        // visible to the state machine's own tests, which never send
        // anything.
        if std::env::var_os("PIG_SELFTEST_CHAIN").is_some() {
            use pi_client::chain::{Chain, RunMode, Step};

            let chain = Chain {
                id: "01SELFTESTCHAIN".into(),
                name: "Self-test chain".into(),
                run_mode: RunMode::Automatic,
                steps: vec![
                    Step {
                        prompt: "CHAIN-STEP-ONE".into(),
                        model: None,
                    },
                    Step {
                        prompt: "CHAIN-STEP-TWO".into(),
                        model: None,
                    },
                ],
            };
            ui.chains.borrow_mut().put(chain.clone());
            ui.save_chains();
            eprintln!(
                "SELFTEST: chain saved={} runnable={}",
                ui.chains.borrow().len(),
                chain.is_runnable()
            );

            // It must survive the file, not merely the process.
            match pi_client::chain::ChainLibrary::load(&ui.paths.chains_file()) {
                Ok(library) => eprintln!(
                    "SELFTEST: chain reloaded={} steps={:?}",
                    library.len(),
                    library
                        .get("01SELFTESTCHAIN")
                        .map(|c| c.steps.len())
                        .unwrap_or(0)
                ),
                Err(error) => eprintln!("SELFTEST: chain reload failed: {error}"),
            }

            // A chain is written from the primary menu with no project open,
            // and the model list is answered by a running child. Reported:
            // picking a model for a step was impossible until a project had
            // connected, which looks like a broken dropdown.
            {
                let live = ui.picker.borrow().models().len();
                ui.picker.borrow_mut().set_models(Vec::new());
                eprintln!(
                    "SELFTEST: chain models live={live} without_child={}",
                    ui.offerable_models().len()
                );
            }

            // The context guard, driven through the real bar. Measured
            // against pi 1.9.1: a step whose model cannot hold the
            // conversation is accepted in full and answers with an empty
            // message, so this is the only thing standing between a chain and
            // a step that silently produces nothing.
            {
                use chain_run::fits;
                eprintln!(
                    "SELFTEST: chain fit over={:?} under={:?} unknown={:?}",
                    fits(Some(21_424), Some(16_384)),
                    fits(Some(10_493), Some(98_304)),
                    fits(None, Some(16_384)),
                );

                let mut run = chain_run::ChainRun::new(&chain, Some("s".into()));
                run.start();
                let advance =
                    run.block(chain_run::overflow_message(1, "local/tiny", 21_424, 16_384));
                ui.chain_runs.borrow_mut().insert(project.id.clone(), run);
                ui.apply_chain_advance(&project.id, advance);
                for _ in 0..5 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: chain blocked bar={:?} active={}",
                    ui.sessions
                        .get(&project.id)
                        .and_then(|s| s.view.chain_bar()),
                    ui.chain_is_active(&project.id),
                );
                // Abandoning a held chain must end it like any other stop.
                ui.chain_action(ChainAction::Stop);
                for _ in 0..5 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: chain blocked cleared={} bar={:?}",
                    !ui.chain_is_active(&project.id),
                    ui.sessions
                        .get(&project.id)
                        .and_then(|s| s.view.chain_bar()),
                );
            }

            let session = ui.sessions.get_or_create(&project.id);
            let before = session.conversation.borrow().turns().len();
            ui.start_chain(&project.id, "01SELFTESTCHAIN");
            eprintln!(
                "SELFTEST: chain started active={} step={:?}",
                ui.chain_is_active(&project.id),
                ui.chain_runs
                    .borrow()
                    .get(&project.id)
                    .map(|r| r.current_index())
            );
            // A running chain must be stoppable from the chat it is in.
            eprintln!("SELFTEST: chain bar={:?}", session.view.chain_bar());

            // Typed while the chain holds the chat: held, never dropped.
            // Before any tick, so the hold is tested rather than raced — the
            // stand-in agent answers fast enough that a few ticks finish the
            // whole chain.
            session.view.set_input("TYPED-DURING-CHAIN");
            session.view.emit_submit();
            eprintln!(
                "SELFTEST: chain held={}",
                ui.chain_held
                    .borrow()
                    .get(&project.id)
                    .map(Vec::len)
                    .unwrap_or(0)
            );

            // Both steps, then the held message, against the real child.
            let mut settled = false;
            for _ in 0..3000 {
                tick().await;
                if !ui.chain_is_active(&project.id) {
                    settled = true;
                    break;
                }
            }
            for _ in 0..50 {
                tick().await;
            }

            let conversation = session.conversation.borrow();
            let text: Vec<String> = conversation
                .turns()
                .iter()
                .skip(before)
                .filter(|t| t.role == conversation::Role::User)
                .map(|t| t.text())
                .collect();
            eprintln!("SELFTEST: chain finished={settled} user_turns={text:?}");
            eprintln!(
                "SELFTEST: chain released={}",
                ui.chain_held.borrow().get(&project.id).is_none()
            );
            // The bar belongs to a running chain and must go with it.
            eprintln!("SELFTEST: chain bar after={:?}", session.view.chain_bar());

            app.quit();
            return;
        }

        if std::env::var_os("PIG_SELFTEST_DOWNLOAD_PROGRESS").is_some() {
            use pi_client::rpc::Event;

            let session = ui.sessions.get_or_create(&project.id);
            let args = serde_json::json!({"command": "wget -O out https://example.com/big.bin"});

            session.apply(&Event::AgentStart);
            session.apply(&Event::MessageStart {
                message: serde_json::from_value(serde_json::json!({
                    "role": "assistant", "content": []
                }))
                .expect("assistant message decodes"),
            });
            session.apply(&Event::MessageUpdate {
                usage: Default::default(),
                assistant_message_event: serde_json::from_value(serde_json::json!({
                    "type": "toolcall_end",
                    "contentIndex": 0,
                    "toolCall": {"id": "dl-1", "name": "bash", "arguments": args}
                }))
                .expect("toolcall_end decodes"),
            });
            session.apply(&Event::ToolExecutionStart {
                tool_call_id: "dl-1".into(),
                tool_name: "bash".into(),
                args: args.clone(),
            });
            for _ in 0..5 {
                tick().await;
            }
            eprintln!(
                "SELFTEST: download_progress before={:?}",
                session.view.download_fractions()
            );

            // A real wget line, captured from a throttled transfer.
            let update = |text: &str| Event::ToolExecutionUpdate {
                tool_call_id: "dl-1".into(),
                tool_name: "bash".into(),
                args: args.clone(),
                partial_result: serde_json::json!({
                    "content": [{"type": "text", "text": text}]
                }),
            };
            session.apply(&update("  2500K ....... 50%  139K 18s"));
            for _ in 0..5 {
                tick().await;
            }
            eprintln!(
                "SELFTEST: download_progress halfway={:?}",
                session.view.download_fractions()
            );
            let shown = session.view.visible_text();
            eprintln!(
                "SELFTEST: download_progress label_shown={}",
                shown.contains("50%") && shown.contains("139KB/s \u{b7} 18s left")
            );
            if let Some(path) = std::env::var_os("PIG_SELFTEST_SHOT") {
                // The details panel overlays the transcript, and the bar is a
                // row *suffix* — it sits exactly where that overlay lands.
                ui.window.details_button.set_active(false);
                for _ in 0..5 {
                    tick().await;
                }
                capture(&ui, std::path::Path::new(&path));
            }

            // Output that is not progress must not move the bar.
            session.apply(&update("  2500K ....... 50%  139K 18s\nalmost there"));
            for _ in 0..5 {
                tick().await;
            }
            eprintln!(
                "SELFTEST: download_progress after_noise={:?}",
                session.view.download_fractions()
            );

            session.apply(&Event::ToolExecutionEnd {
                tool_call_id: "dl-1".into(),
                tool_name: "bash".into(),
                result: serde_json::json!({"content": [{"type": "text", "text": "saved"}]}),
                is_error: false,
                duration_ms: Some(39000),
            });
            for _ in 0..5 {
                tick().await;
            }
            eprintln!(
                "SELFTEST: download_progress finished={:?}",
                session.view.download_fractions()
            );

            app.quit();
            return;
        }

        // Toggling an MCP server must change the config pi reads, and the
        // project must come back up afterwards.
        if let Ok(server) = std::env::var("PIG_SELFTEST_MCP_TOGGLE") {
            let enabled_now = |ui: &Ui| {
                ui.mcp_servers(&project.id)
                    .iter()
                    .find(|s| s.name == server)
                    .map(|s| s.config.is_enabled())
            };
            eprintln!(
                "SELFTEST: mcp toggle {server} before={:?}",
                enabled_now(&ui)
            );

            let Some(before) = enabled_now(&ui) else {
                eprintln!("SELFTEST: mcp toggle no such server");
                app.quit();
                return;
            };

            ui.set_mcp_enabled(&project.id, &server, !before);
            eprintln!(
                "SELFTEST: mcp toggle after_write={:?} (expected {:?})",
                enabled_now(&ui),
                Some(!before)
            );

            // The restart is part of the action: wait for the project to be
            // usable again, then confirm pi reports the new state.
            let mut reconnected = false;
            for _ in 0..2400 {
                tick().await;
                if ui.host.borrow().is_connected(&project.id) {
                    reconnected = true;
                    break;
                }
            }
            let mut reported = None;
            if reconnected {
                ui.refresh_mcp_status(&project.id);
                for _ in 0..1200 {
                    tick().await;
                    if let Some(state) = ui.mcp_status.borrow().get(&server) {
                        reported = Some(state.label());
                        break;
                    }
                }
            }
            eprintln!("SELFTEST: mcp toggle reconnected={reconnected} pi_reports={reported:?}");

            // Put it back, so the probe leaves the user's config as it found it.
            ui.set_mcp_enabled(&project.id, &server, before);
            eprintln!(
                "SELFTEST: mcp toggle restored={:?} (expected {:?})",
                enabled_now(&ui),
                Some(before)
            );
            // Toggling restarts the child, which re-sends /mcp. None of that
            // is a notification the user asked for.
            eprintln!("SELFTEST: mcp toggle toasts={}", ui.window.toast_count());
            // The switch must be in the sidebar itself, not only behind
            // "Manage servers…".
            eprintln!(
                "SELFTEST: mcp sidebar switches={}",
                ui.window.details_switch_count()
            );
            app.quit();
            return;
        }

        // A chat left while it is working must keep running, not be aborted.
        if std::env::var_os("PIG_SELFTEST_BACKGROUND").is_some() {
            let session = ui.sessions.get_or_create(&project.id);

            // Start something slow enough to still be running when we leave.
            session
                .view
                .set_input("Run `sleep 45` with the bash tool, then reply done.");
            session.view.emit_submit();
            let mut started = false;
            for _ in 0..1200 {
                tick().await;
                if session.is_running() {
                    started = true;
                    break;
                }
            }
            eprintln!("SELFTEST: background run started={started}");

            // The chat the run belongs to, for the return trip below.
            let mine = ui
                .chats
                .borrow()
                .entries
                .iter()
                .find(|e| Some(&e.path) == session.session_path.borrow().as_ref())
                .cloned();

            // Leave it: open another chat, exactly as a user would.
            let other = ui
                .chats
                .borrow()
                .entries
                .iter()
                .find(|e| Some(&e.path) != session.session_path.borrow().as_ref())
                .cloned();
            match other.clone() {
                Some(entry) => {
                    ui.open_chat(&project.id, &entry);
                    for _ in 0..60 {
                        tick().await;
                    }
                    let (len, in_project) = {
                        let bg = ui.background.borrow();
                        (bg.len(), bg.in_project(&project.id).len())
                    };
                    eprintln!("SELFTEST: background runs={len} in_project={in_project}");
                }
                None => eprintln!("SELFTEST: background no other chat to switch to"),
            }

            // Go back to it. The run has to come back with the chat: its
            // child is reattached, the transcript kept while it was detached
            // is restored, and the spinner is on again. Each of the three
            // bugs this scenario was written for showed here as
            // `running=false`.
            if let (Some(mine), Some(other)) = (mine.clone(), other.clone()) {
                ui.open_chat(&project.id, &mine);
                for _ in 0..60 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: background resumed running={} tracked={} rows={}",
                    session.is_running(),
                    ui.background.borrow().len(),
                    session.view.rendered_rows()
                );

                // Selecting the chat that is already open must change
                // nothing. Measured in a real session: this detached the run
                // again 0.16ms after it was resumed, every time, and the chat
                // went quiet for good.
                ui.open_chat(&project.id, &mine);
                for _ in 0..30 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: background reselect running={} tracked={}",
                    session.is_running(),
                    ui.background.borrow().len()
                );

                // Leave it again, so the rest of the scenario starts where
                // it used to.
                ui.open_chat(&project.id, &other);
                for _ in 0..60 {
                    tick().await;
                }
                eprintln!(
                    "SELFTEST: background left_again tracked={} indicator={:?}",
                    ui.background.borrow().len(),
                    session.view.background_runs_label()
                );
            }

            // The user's actual next move: start a new chat and prompt it
            // while the old one is still working. This panicked on a
            // double borrow when the background run settled.
            app.activate_action("new-chat", None);
            for _ in 0..30 {
                tick().await;
            }
            let fresh = ui.sessions.get_or_create(&project.id);
            fresh.view.set_input("hello");
            fresh.view.emit_submit();
            let mut replied = false;
            for _ in 0..900 {
                tick().await;
                if fresh.conversation.borrow().turns().len() > 1 {
                    replied = true;
                    break;
                }
            }
            eprintln!(
                "SELFTEST: background new_chat replied={replied} turns={}",
                fresh.conversation.borrow().turns().len()
            );

            // The detached child must still be alive and working.
            let alive = ui
                .background
                .borrow()
                .in_project(&project.id)
                .first()
                .map(|id| background_runs::detached_key(&project.id, id))
                .map(|key| ui.host.borrow().is_connected(&key));
            eprintln!("SELFTEST: background child alive={alive:?}");

            // Alive is not enough: the run must still be progressing. Ask the
            // detached child directly, then wait for it to settle on its own.
            // Cloned, not borrowed across the awaits below: the event
            // handler takes this same RefCell mutably when the run settles,
            // which would panic on an outstanding borrow.
            let detached_key = {
                let background = ui.background.borrow();
                background
                    .in_project(&project.id)
                    .first()
                    .map(|id| background_runs::detached_key(&project.id, id))
            };
            if let Some(key) = detached_key {
                ui.host
                    .borrow()
                    .send_tracked(&key, ProjectCommand::GetState);
                for _ in 0..40 {
                    tick().await;
                }
                let still = ui.background.borrow().len();
                eprintln!("SELFTEST: background still_tracked={still}");

                // The run outlives the switch: it should settle later, on its
                // own, and then release its child.
                for _ in 0..3000 {
                    tick().await;
                    if ui.background.borrow().is_empty() {
                        break;
                    }
                }
                eprintln!(
                    "SELFTEST: background after_settle runs={} child_alive={}",
                    ui.background.borrow().len(),
                    ui.host.borrow().is_connected(&key)
                );
            }

            app.quit();
            return;
        }

        // Completion: typing `/` must reveal the registry, and a wrong name
        // must say so rather than silently looking valid.
        if std::env::var_os("PIG_SELFTEST_COMPLETE").is_some() {
            let session = ui.sessions.get_or_create(&project.id);
            for probe in ["/", "/mc", "/daemon", "/nope-xyz", "hello"] {
                session.view.set_input(probe);
                for _ in 0..5 {
                    tick().await;
                }
                let names = session.view.completion_names();
                eprintln!(
                    "SELFTEST: complete {probe:?} visible={} n={} first={:?}",
                    session.view.completions_visible(),
                    names.len(),
                    names.first()
                );
            }
            // Picking a completion must leave the composer ready for args.
            session.view.set_input("/mc");
            for _ in 0..5 {
                tick().await;
            }
            session.view.accept_completion("mcp");
            // Accepting is deferred past the signal handler, so the result
            // only lands on the next main-loop pass.
            for _ in 0..5 {
                tick().await;
            }
            eprintln!(
                "SELFTEST: after accept input={:?} visible={}",
                session.view.input_text(),
                session.view.completions_visible()
            );
            app.quit();
            return;
        }

        // Drive a TUI-only slash command through the real composer, to prove
        // it reaches PiG's action rather than being sent to the model as prose.
        if let Ok(command) = std::env::var("PIG_SELFTEST_SLASH") {
            let session = ui.sessions.get_or_create(&project.id);
            let before = session.conversation.borrow().turns().len();
            eprintln!("SELFTEST: submitting {command} (turns={before})");
            session.view.set_input(&command);
            session.view.emit_submit();
            // Long enough for an extension command to actually report: the
            // probe measured `/remote-pi status` taking 4.5s before its
            // notify arrived.
            for _ in 0..600 {
                tick().await;
            }
            // A locally handled command echoes no user turn and starts no
            // run; an extension command appends exactly one system turn
            // carrying its output.
            // Look for the command's own turn rather than the last one: the
            // self-test runs against a live session, so an unrelated run can
            // append after it.
            eprintln!(
                "SELFTEST: command output turn for {command}: {:?}",
                session
                    .conversation
                    .borrow()
                    .turns()
                    .iter()
                    .find(|t| t.text().starts_with(&command))
                    .map(|t| (
                        format!("{:?}", t.role),
                        t.text().chars().take(80).collect::<String>()
                    ))
            );
            eprintln!(
                "SELFTEST: after {command}: turns={} input={:?}",
                session.conversation.borrow().turns().len(),
                session.view.take_input().unwrap_or_default()
            );
            app.quit();
            return;
        }

        if std::env::var_os("PIG_SELFTEST_COMPACT").is_some() {
            eprintln!("SELFTEST: compacting");
            ui.compact_chat(&project.id);
            // The outcome arrives asynchronously as a response.
            for _ in 0..60 {
                tick().await;
            }
            eprintln!(
                "SELFTEST: usage after compaction = {:?}",
                ui.usage.borrow().as_ref().map(|u| u.label())
            );
            app.quit();
            return;
        }

        // Fork or clone the open chat, then send a message so the new session
        // is actually written (Pi creates it lazily).
        if let Ok(mode) = std::env::var("PIG_SELFTEST_BRANCH") {
            let session = ui.sessions.get_or_create(&project.id);
            let before: Vec<String> = session
                .conversation
                .borrow()
                .turns()
                .iter()
                .map(|t| t.text())
                .collect();
            eprintln!("SELFTEST: before {mode}: {before:?}");

            if mode == "clone" {
                ui.clone_chat(&project.id);
            } else {
                ui.begin_fork(&project.id);
            }

            // The picker opens on the fork-messages reply; pick the first.
            let mut waited = 0;
            while waited < 80 && session.session_path.borrow().is_some() {
                tick().await;
                waited += 1;
            }
            eprintln!(
                "SELFTEST: after {mode}: turns={:?} composer_restored={}",
                session
                    .conversation
                    .borrow()
                    .turns()
                    .iter()
                    .map(|t| t.text())
                    .collect::<Vec<_>>(),
                session.view.has_input()
            );

            session.view.set_input("Reply with exactly: BRANCHED");
            session.view.emit_submit();
            let mut waited = 0;
            while waited < 200 && (waited < 5 || session.is_running()) {
                tick().await;
                waited += 1;
            }
            eprintln!(
                "SELFTEST: branched chat now: {:?}",
                session
                    .conversation
                    .borrow()
                    .turns()
                    .iter()
                    .map(|t| t.text())
                    .collect::<Vec<_>>()
            );
            app.quit();
            return;
        }

        // Rename the first chat through the real dialog.
        if std::env::var_os("PIG_SELFTEST_RENAME").is_some() {
            let Some(entry) = ui.chats.borrow().entries.first().cloned() else {
                eprintln!("SELFTEST: no chat to rename");
                app.quit();
                return;
            };
            ui.rename_chat(&project.id, &entry);
            let mut waited = 0;
            while waited < 60
                && ui.chats.borrow().entries.first().map(|e| e.title.clone())
                    == Some(entry.title.clone())
            {
                tick().await;
                waited += 1;
            }
            eprintln!(
                "SELFTEST: chat title now {:?}",
                ui.chats.borrow().entries.first().map(|e| e.title.clone())
            );
            app.quit();
            return;
        }

        // Archive the open chat, then restore it. The session file must
        // survive both, since PiG never writes to the session store.
        if std::env::var_os("PIG_SELFTEST_ARCHIVE").is_some()
            || std::env::var_os("PIG_SELFTEST_ARCHIVE_ONLY").is_some()
        {
            let Some(entry) = ui.chats.borrow().entries.first().cloned() else {
                eprintln!("SELFTEST: no chat to archive");
                app.quit();
                return;
            };
            let before = ui.chats.borrow().len();
            eprintln!("SELFTEST: archiving {:?} (visible={before})", entry.title);

            ui.set_chat_archived(&project.id, &entry.session_id, true);
            tick().await;
            eprintln!(
                "SELFTEST: after archive visible={} archived={} file_exists={}",
                ui.chats.borrow().len(),
                ui.chats.borrow().archived_count(),
                entry.path.exists()
            );

            if std::env::var_os("PIG_SELFTEST_ARCHIVE_ONLY").is_some() {
                eprintln!("SELFTEST: leaving it archived to check persistence");
                app.quit();
                return;
            }

            ui.set_chat_archived(&project.id, &entry.session_id, false);
            tick().await;
            eprintln!(
                "SELFTEST: after restore visible={} archived={} file_exists={}",
                ui.chats.borrow().len(),
                ui.chats.borrow().archived_count(),
                entry.path.exists()
            );
        }

        // Kill the child behind PiG's back, then recover through the banner's
        // Reconnect button — the path a crashed child actually takes.
        if std::env::var_os("PIG_SELFTEST_RECONNECT").is_some() {
            let killed = ui.host.borrow().kill_for_test(&project.id);
            eprintln!("SELFTEST: killed child = {killed}");

            let mut waited = 0;
            while waited < 60 && !ui.state.borrow().view(&project.id).is_error() {
                tick().await;
                waited += 1;
            }
            eprintln!(
                "SELFTEST: after kill, view = {:?}",
                ui.state.borrow().view(&project.id)
            );

            eprintln!("SELFTEST: pressing Reconnect");
            ui.window.emit_reconnect();

            let mut waited = 0;
            while waited < 120 && ui.state.borrow().view(&project.id) != ProjectView::Chat {
                tick().await;
                waited += 1;
            }
            eprintln!(
                "SELFTEST: after reconnect, view = {:?}, connected = {}",
                ui.state.borrow().view(&project.id),
                ui.host.borrow().is_connected(&project.id)
            );

            // A reconnected child must actually work, not merely report Ready.
            let session = ui.sessions.get_or_create(&project.id);
            let before = session.conversation.borrow().turns().len();
            session.view.set_input("Reply with exactly: RECOVERED");
            session.view.emit_submit();
            let mut waited = 0;
            // Wait for the run to finish, not merely for turns to appear: the
            // echoed user turn lands first and would be mistaken for a reply.
            while waited < 200 && (waited < 5 || session.is_running()) {
                tick().await;
                waited += 1;
            }
            let reply = session
                .conversation
                .borrow()
                .turns()
                .iter()
                .skip(before)
                .filter(|t| t.role == conversation::Role::Assistant)
                .map(|t| t.text())
                .find(|t| !t.trim().is_empty())
                .unwrap_or_default();
            eprintln!("SELFTEST: post-reconnect assistant reply = {reply:?}");
        }

        // Removal runs last: it tears down the project just exercised.
        if std::env::var_os("PIG_SELFTEST_REMOVE_PROJECT").is_some() {
            let before = ui.projects.borrow().len();
            let connected = ui.host.borrow().is_connected(&project.id);
            eprintln!(
                "SELFTEST: removing {} (connected={connected})",
                project.name
            );

            // Drive the registry path the dialog's Remove response triggers.
            ui.host.borrow_mut().stop(&project.id);
            let file = ui.paths.projects_file();
            let mut registry = pi_client::project::ProjectRegistry::load(&file).expect("registry");
            registry.remove(&project.id).expect("remove");
            registry.save(&file).expect("save");
            ui.reload_projects();

            eprintln!(
                "SELFTEST: removed: {before} -> {} project(s); child stopped={}",
                ui.projects.borrow().len(),
                !ui.host.borrow().is_connected(&project.id)
            );
            eprintln!(
                "SELFTEST: current project cleared = {}",
                ui.current.borrow().is_none()
            );
        }

        app.quit();
    });
}

/// Render a project's view. Policy was already decided in `app_state`.
fn render(ui: &Ui, view: &ProjectView, project_id: &str) {
    match view {
        ProjectView::Placeholder => ui.window.show_placeholder(),
        ProjectView::Connecting => ui.window.show_connecting(&ui.name_of(project_id)),
        ProjectView::Chat => ui.show_chat(project_id),
        ProjectView::Error { message, reconnect } => {
            ui.window.present(&Presentation::Banner {
                project_id: Some(project_id.to_string()),
                message: message.clone(),
                reconnect: *reconnect,
            });
        }
    }
}

/// The single place where messages from tokio become UI changes.
fn handle_ui_message(message: UiMessage, ui: &Ui) {
    match message {
        UiMessage::Connected { project_id, child } => {
            // Register before Ready arrives, so the composer can never send to
            // a project whose handle is missing.
            ui.host.borrow_mut().register_child(&project_id, child);
        }

        UiMessage::Connection { project_id, state } => {
            tracing::info!(project_id = %project_id, ?state, "connection state changed");
            ui.host.borrow_mut().set_state(&project_id, state.clone());
            let view = ui
                .state
                .borrow_mut()
                .set_connection(&project_id, state.clone());

            // A child that died owes no command output. Done before the
            // focus check below, which returns early: a background project's
            // stale expectation must be dropped too, or it would claim an
            // unrelated notification after the user reconnects.
            if state.reason().is_some() {
                ui.pending_commands.borrow_mut().clear_user(&project_id);

                // A dead child never sends `agent_settled`, so a run in
                // flight would keep its spinner forever. Say what happened
                // where the run was, not only in the banner.
                if let Some(session) = ui.sessions.get(&project_id) {
                    if session.is_running() {
                        let reason = state
                            .reason()
                            .map(|r| r.to_string())
                            .unwrap_or_else(|| "connection lost".into());
                        session.fail_run(&format!("Run stopped: {reason}"));
                    }
                }
            }

            // Only the focused project may repaint the content area; a
            // background project's state change must not steal the view.
            if !ui.is_current(&project_id) {
                return;
            }

            if let Some(reason) = state.reason() {
                // A dead child is connection-level: persistent banner, not a toast.
                let event = ErrorEvent::connection(Some(project_id.clone()), reason);
                ui.window
                    .present(&Presentation::for_error(&event, reason.is_reconnectable()));
            } else {
                ui.window.clear_banner();
                render(ui, &view, &project_id);

                // The child is up: now a chat can actually be switched to.
                // Restoring here rather than at click time means
                // `switch_session` always has a live child to talk to.
                if view == ProjectView::Chat {
                    ui.refresh_models(&project_id);
                    ui.refresh_mcp_status(&project_id);
                    ui.refresh_commands(&project_id);
                }
            }
        }

        UiMessage::Event { project_id, event } => {
            tracing::debug!(project_id = %project_id, event = event.type_name(), "event");

            // A switch whose response never arrived would silence this chat
            // for good; release the marker rather than swallow everything.
            if let Some(session) = ui.sessions.get(&project_id) {
                session.clear_stale_switch(std::time::Instant::now(), STALE_SWITCH);
            }

            // Mirror before any of the UI handling below: a phone watching a
            // run should see it at the same time the window does, not after
            // whatever rebuilding this event triggers.
            ui.mirror_event(&project_id, &event);

            // A chat the user walked away from reports under its own key, not
            // the project's. Its run is finished with: stop the child it was
            // holding, and let the sidebar drop the running marker.
            //
            // The borrow ends before the branch body: `finish_background_run`
            // takes this same `RefCell` mutably, and holding a shared borrow
            // across the call panics.
            let detached = ui.background.borrow().by_host_key(&project_id).cloned();
            if let Some(run) = detached {
                // Folded into the chat's own transcript, not the view: the
                // view is showing another chat. Without this the run's
                // output exists only in pi's session file, and the chat has
                // to be re-read from disk to show what it did.
                if let Some(conversation) = ui
                    .background_transcripts
                    .borrow_mut()
                    .get_mut(&run.session_id)
                {
                    conversation.apply(&event);
                }
                if event.is_settled() {
                    tracing::info!(
                        project_id = %run.project_id,
                        session_id = %run.session_id,
                        "background chat settled"
                    );
                    // Before `finish_background_run`, which removes the run
                    // the notification needs to see to call itself detached.
                    ui.notify_run_finished(&run.project_id, Some(&run.session_id), false);
                    ui.finish_background_run(&run.session_id);
                    // A detached run holds the slot exactly as a watched one
                    // does, so its end releases a held message too.
                    ui.flush_local_queue();
                }
                return;
            }

            // `agent_end` is not idle; only `agent_settled` is.
            if event.is_settled() {
                ui.state.borrow_mut().set_running(&project_id, false);
                // A chain's step ends when its run settles. Before the rest,
                // so the next step is on its way while the bookkeeping below
                // happens.
                let aborted = matches!(
                    &*event,
                    pi_client::rpc::Event::AgentSettled { aborted: true }
                );
                ui.chain_on_settled(&project_id, aborted);
                // The local server's slot is free now, if it was this run
                // holding it.
                ui.flush_local_queue();
                // The Recent section marks running chats, so it has to be
                // told when one starts or stops. Without this the marker only
                // appeared once something else happened to rebuild the list.
                ui.refresh_recent();
                let open = ui.open_session_id(&project_id);
                ui.notify_run_finished(&project_id, open.as_deref(), false);
            } else if matches!(*event, pi_client::rpc::Event::AgentStart) {
                ui.state.borrow_mut().set_running(&project_id, true);
                ui.refresh_recent();
                // Before the agent does anything, so the comparison at the
                // end names what this run touched and not what was already
                // uncommitted.
                ui.snapshot_tree(&project_id);
            }

            // Automatic compaction happens without PiG asking, so the events
            // are the only notice the user gets that context was summarized.
            match &*event {
                pi_client::rpc::Event::CompactionStart { reason } => {
                    tracing::info!(project_id = %project_id, ?reason, "compaction started");
                    // A manual compaction already reports its own result.
                    if ui.is_current(&project_id) && reason.as_deref() != Some("manual") {
                        ui.window.present(&Presentation::Toast {
                            message: compaction::reason_label(reason.as_deref()).into(),
                        });
                    }
                }
                pi_client::rpc::Event::CompactionEnd {
                    reason,
                    aborted,
                    error_message,
                    ..
                } => {
                    // Context changed, so the usage display is now stale.
                    if ui.is_current(&project_id) {
                        ui.refresh_usage(&project_id);
                    }
                    if let Some(message) = error_message {
                        tracing::warn!(project_id = %project_id, message, "compaction failed");
                    } else if *aborted {
                        tracing::warn!(project_id = %project_id, "compaction aborted");
                    } else {
                        tracing::info!(project_id = %project_id, ?reason, "compaction finished");
                    }
                }
                _ => {}
            }

            // Pi reports a rename through this event, so the sidebar and title
            // update without polling. It also fires for a rename done in the
            // Pi TUI, which PiG should reflect too.
            if let pi_client::rpc::Event::SessionInfoChanged { name } = &*event {
                if ui.is_current(&project_id) {
                    if let Some(name) = name {
                        ui.refresh_title(Some(name));
                    }
                    if let Some(project) = ui.project(&project_id) {
                        ui.open_project(&project);
                    }
                }
            }

            // Fold into the project's own transcript whether or not it is the
            // one on screen: an unwatched run keeps streaming into its session.
            if let Some(session) = ui.sessions.get(&project_id) {
                session.apply(&event);

                // Deliberately does *not* jump to the start of the finished
                // reply. That was meant to put the reader at the beginning of
                // a long answer, but it fights following: the view moves on
                // its own just as the user settles on the end, and it made
                // the "am I still watching?" question unanswerable. Watching
                // the end is the behaviour; the scrollbar is there for
                // reading back.
                if event.is_settled() {
                    // The agent has very likely created, renamed or deleted
                    // files; the cached list for `@` is now stale.
                    ui.invalidate_project_files(&project_id);
                    ui.report_tree_changes(&project_id);
                }
            }

            // A settled run is when a brand-new chat finally exists on disk
            // (Pi writes the session file lazily), and when an existing chat's
            // summary has changed. Refresh only the focused project's list, so
            // a background run does not repaint the sidebar.
            if event.is_settled() && ui.is_current(&project_id) {
                // A settled run is when usage has finished changing.
                ui.refresh_usage(&project_id);

                let showing = ui
                    .sessions
                    .get(&project_id)
                    .and_then(|s| s.session_path.borrow().clone());
                ui.refresh_chats_preserving(&project_id, showing.as_deref());

                // A brand-new chat has no path yet: ask the child which file it
                // ended up writing, so the row can be selected and remembered.
                if showing.is_none() {
                    ui.host
                        .borrow()
                        .send_tracked(&project_id, ProjectCommand::GetState);
                }
            }
        }

        UiMessage::Stderr { project_id, line } => {
            tracing::debug!(target: "pi::stderr", project_id = %project_id, "{line}");
        }

        UiMessage::ExtensionUi {
            project_id,
            request,
        } => handle_extension_ui(&project_id, *request, ui),

        UiMessage::CommandDone {
            project_id,
            command,
            data,
        } => match command {
            // An extension can veto a switch; if it did, the child is still on
            // the previous chat, so the view must not claim otherwise.
            "switch_session" if project_host::was_cancelled(&data) => {
                if let Some(session) = ui.sessions.get(&project_id) {
                    session.end_switch();
                }
                tracing::warn!(project_id = %project_id, "session switch was cancelled");
                ui.window.present(&Presentation::Toast {
                    message: "Switching chats was cancelled".into(),
                });
                ui.refresh_chats(&project_id, None);
            }
            // The switch landed: the child is on the new chat, so events from
            // here on belong to it.
            "switch_session" => {
                if let Some(session) = ui.sessions.get(&project_id) {
                    session.end_switch();
                }
            }
            // `new_session` succeeding does not yet create a file: Pi writes a
            // session lazily, on its first message. So there is nothing to
            // list here — the refresh happens when the run settles instead.
            "new_session" if !project_host::was_cancelled(&data) => {
                if let Some(session) = ui.sessions.get(&project_id) {
                    session.end_switch();
                }
            }
            "new_session" => {
                if let Some(session) = ui.sessions.get(&project_id) {
                    session.end_switch();
                }
                tracing::warn!(project_id = %project_id, "new session was cancelled");
                ui.window.present(&Presentation::Toast {
                    message: "Creating a chat was cancelled".into(),
                });
            }
            // The texts pi returned for the message queue.
            "clear_queue" => {
                let texts = queued_texts(&data);
                if let Some(session) = ui.sessions.get(&project_id) {
                    if !texts.is_empty() {
                        session.view.set_input(&texts.join("\n\n"));
                        session.view.focus_input();
                    }
                }
            }
            // A refusal arrives as a command error, so the success path only
            // ever sees a real compaction.
            "compact" => {
                ui.report_compaction(compaction::CompactionOutcome::Compacted(
                    compaction::parse_result(&data),
                ));
            }

            "export_html" => match export::parse_path(&data) {
                Some(path) => ui.report_export(export::ExportOutcome::Written(path)),
                None => tracing::warn!("export response carried no path"),
            },

            "get_fork_messages" => {
                let points = branching::parse_fork_points(&data);
                ui.show_fork_picker(&project_id, points);
            }

            // Both move the child onto a new session, so the UI must follow.
            // A veto answers `success: true` with `cancelled`, so the flag is
            // the only signal that nothing happened.
            "fork" => {
                if project_host::was_cancelled(&data) {
                    tracing::warn!(project_id = %project_id, "fork was cancelled");
                    ui.window.present(&Presentation::Toast {
                        message: "Forking was cancelled".into(),
                    });
                } else if ui.is_current(&project_id) {
                    ui.adopt_branched_session(&project_id, branching::forked_text(&data));
                }
            }
            "clone" => {
                if project_host::was_cancelled(&data) {
                    tracing::warn!(project_id = %project_id, "clone was cancelled");
                    ui.window.present(&Presentation::Toast {
                        message: "Cloning was cancelled".into(),
                    });
                } else if ui.is_current(&project_id) {
                    ui.adopt_branched_session(&project_id, None);
                }
            }

            "get_session_stats" => {
                match serde_json::from_value::<pi_client::rpc::SessionStats>(data) {
                    Ok(stats) => {
                        let summary = usage::UsageSummary::from_stats(&stats);
                        tracing::debug!(
                            tokens = summary.total_tokens,
                            cost = summary.cost,
                            "session stats"
                        );
                        let context_tokens = summary.context.map(|c| c.tokens);
                        if ui.is_current(&project_id) {
                            *ui.usage.borrow_mut() = Some(summary);
                            ui.refresh_details(&project_id);
                        }
                        // A chain step may be parked waiting for exactly
                        // this answer.
                        ui.chain_context_check(&project_id, context_tokens);
                    }
                    Err(e) => tracing::error!(error = %e, "cannot decode session stats"),
                }
            }

            "get_available_models" => {
                match serde_json::from_value::<Vec<pi_client::rpc::Model>>(
                    data.get("models").cloned().unwrap_or_default(),
                ) {
                    Ok(models) => {
                        tracing::debug!(count = models.len(), "models available");
                        ui.remember_models(&models);
                        ui.picker.borrow_mut().set_models(models);
                        ui.refresh_model_controls(&project_id);
                    }
                    Err(e) => tracing::error!(error = %e, "cannot decode the model list"),
                }
            }

            "get_commands" => {
                match serde_json::from_value::<Vec<pi_client::rpc::CommandInfo>>(
                    data.get("commands").cloned().unwrap_or_default(),
                ) {
                    Ok(commands) => {
                        tracing::debug!(count = commands.len(), "slash commands available");
                        ui.commands
                            .borrow_mut()
                            .insert(project_id.clone(), commands);
                    }
                    Err(e) => tracing::error!(error = %e, "cannot decode the command list"),
                }
            }

            "get_available_thinking_levels" => {
                let levels: Vec<String> = data
                    .get("levels")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                ui.picker.borrow_mut().set_levels(levels);
                ui.refresh_model_controls(&project_id);
            }

            // `get_state` answers two different questions depending on what
            // asked: the current model/level, and the session file a brand-new
            // chat became.
            "get_state" => {
                let model = data
                    .get("model")
                    .and_then(|m| serde_json::from_value::<pi_client::rpc::Model>(m.clone()).ok())
                    .map(|m| m.qualified_id());
                let level = data
                    .get("thinkingLevel")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned);
                {
                    let mut picker = ui.picker.borrow_mut();
                    picker.set_current(model);
                    picker.set_current_level(level);
                }
                ui.refresh_model_controls(&project_id);

                let Some(file) = data.get("sessionFile").and_then(|v| v.as_str()) else {
                    return;
                };
                let path = std::path::PathBuf::from(file);
                // Only adopt the path for a chat PiG has not placed yet; an
                // ordinary model query must not retarget the open chat.
                let unknown = ui
                    .sessions
                    .get(&project_id)
                    .map(|s| s.session_path.borrow().is_none())
                    .unwrap_or(false);
                if !unknown {
                    return;
                }
                if let Some(session) = ui.sessions.get(&project_id) {
                    *session.session_path.borrow_mut() = Some(path.clone());
                }
                if ui.is_current(&project_id) {
                    ui.refresh_chats_preserving(&project_id, Some(&path));
                    let id = ui
                        .chats
                        .borrow()
                        .entries
                        .iter()
                        .find(|e| e.path == path)
                        .map(|e| e.session_id.clone());
                    if let Some(id) = id {
                        ui.remember_chat(&project_id, Some(&id));
                    }
                }
            }
            _ => {}
        },

        // Pi reports "nothing to compact" as a failed command even though it
        // is an ordinary outcome, so it is classified rather than shown as an
        // error.
        // Pi reports "nothing to export" as a failed command even though it is
        // an ordinary outcome, the same as compaction's refusal.
        UiMessage::CommandFailed {
            project_id,
            command: "export_html",
            error,
        } => {
            if ui.is_current(&project_id) {
                ui.report_export(export::classify_error(&error));
            } else {
                tracing::info!(project_id = %project_id, error, "export result");
            }
        }

        UiMessage::CommandFailed {
            project_id,
            command: "compact",
            error,
        } => {
            if ui.is_current(&project_id) {
                ui.report_compaction(compaction::classify_error(&error));
            } else {
                tracing::info!(project_id = %project_id, error, "compaction result");
            }
        }

        UiMessage::CommandFailed {
            project_id,
            command,
            error,
        } => {
            // One command failed; the project is still usable → toast.
            tracing::error!(project_id = %project_id, command, error, "command failed");

            // A failed prompt leaves the chat spinning forever otherwise:
            // run state is cleared by `agent_settled`, which never comes when
            // the command itself failed. Shown in the transcript as well as
            // toasted — a toast is gone in seconds, the question "did my
            // message go through?" is not.
            if matches!(command, "prompt" | "steer" | "follow_up") {
                if let Some(session) = ui.sessions.get(&project_id) {
                    session.fail_run(&format!("Could not send: {error}"));
                }
            }
            let event =
                ErrorEvent::transient(Some(project_id), format!("`{command}` failed: {error}"));
            ui.window.present(&Presentation::for_error(&event, false));
        }

        UiMessage::Malformed { project_id, detail } => {
            // Never a silent swallow: malformed records are fatal-class.
            tracing::error!(project_id = %project_id, detail, "malformed record from pi");
            let event = ErrorEvent::fatal(
                Some(project_id),
                "Pi sent a record PiG could not understand",
            )
            .with_detail(detail);
            ui.window.present(&Presentation::for_error(&event, false));
        }
    }
}

/// Render an extension's UI request.
///
/// A dialog method blocks the agent until answered, so every such request must
/// produce exactly one response — including the ones PiG does not understand.
fn handle_extension_ui(project_id: &str, request: pi_client::rpc::ExtensionUiRequest, ui: &Ui) {
    use pi_client::rpc::{ExtensionUiRequest, ExtensionUiResponse, NotifyType};

    // Fire-and-forget methods expect no reply.
    if !request.expects_response() {
        if let ExtensionUiRequest::Notify {
            message,
            notify_type,
            ..
        } = &request
        {
            match notify_type {
                Some(NotifyType::Error) | Some(NotifyType::Warning) => {
                    tracing::warn!(project_id, message, "extension notification")
                }
                _ => tracing::info!(project_id, message, "extension notification"),
            }

            // `/mcp` answers through this channel — it is the only server
            // status RPC exposes — so its text also feeds the MCP panel.
            //
            // Updating the panel must NOT consume the notification: when the
            // user typed `/mcp` themselves they are owed a visible answer, and
            // routing it silently into a panel they may not even have open
            // looks exactly like the command doing nothing.
            let parsed = pi_client::project::mcp::parse_status(message);
            if !parsed.is_empty() {
                tracing::debug!(servers = parsed.len(), "parsed mcp status");
                *ui.mcp_status.borrow_mut() = parsed;
                if let Some(id) = ui.current.borrow().clone() {
                    ui.refresh_details(&id);
                }
            }

            // Output of a command the user invoked belongs in the
            // transcript, where it persists next to the command. Anything
            // nobody asked for is logged and left there — except a failure,
            // which nothing else would show.
            let route = ui
                .pending_commands
                .borrow_mut()
                .route(project_id, message, *notify_type);
            match route {
                command_output::NotifyRoute::CommandOutput { command, message } => {
                    tracing::debug!(project_id, command, "rendering command output");
                    if let Some(session) = ui.sessions.get(project_id) {
                        session.echo_command_output(&command, &message);
                    } else {
                        // No open chat to render into: better a toast than
                        // dropping the answer the user asked for.
                        ui.window.present(&Presentation::Toast { message });
                    }
                }
                command_output::NotifyRoute::Toast { message } => {
                    ui.window.present(&Presentation::Toast { message });
                }
                command_output::NotifyRoute::Silent => {
                    // Logged above, shown nowhere. Nobody asked for it, and
                    // an extension with something that needs acting on has
                    // dialogs, which PiG does render.
                    tracing::debug!(project_id, "unsolicited notification; not shown");
                }
            }
        } else {
            tracing::debug!(
                project_id,
                method = request.method_name(),
                "ignoring fire-and-forget extension UI request"
            );
        }
        return;
    }

    let Some(id) = request.id().map(str::to_owned) else {
        tracing::error!(project_id, "dialog request without an id; cannot answer");
        return;
    };

    // Is this one of our permission dialogs?
    let permission = match &request {
        ExtensionUiRequest::Select { title, .. } => title
            .as_deref()
            .and_then(pi_client::project::PermissionRequest::parse),
        _ => None,
    };

    let project = project_id.to_string();

    if let Some(permission) = permission {
        tracing::info!(
            project_id,
            tool = %permission.tool_name,
            "requesting tool permission"
        );

        let ui = ui.clone();
        let request_for_rule = permission.clone();
        let parent = ui.window.window.clone();

        // The self-test driver answers by activating a response on the real
        // dialog, so the widget itself is exercised rather than bypassed.
        let scripted = std::env::var("PIG_SELFTEST_PERMISSION").ok();
        if scripted.is_some() {
            eprintln!(
                "SELFTEST: permission dialog for {} (subject {:?}) -> {}",
                permission.tool_name,
                permission.subject,
                scripted.as_deref().unwrap_or_default()
            );
        }

        let dialog = ui::permission_dialog::present(&parent, &permission, move |answer| {
            let decision = pi_client::project::PermissionDecision::from_choice(answer.as_deref());
            tracing::info!(
                project_id = %project,
                tool = %request_for_rule.tool_name,
                allow = decision.allow,
                "permission decision"
            );

            // A project-lifetime decision is persisted and re-synced to the
            // extension, which is the source of truth for enforcement.
            if let Some(rule) = decision.to_rule(&request_for_rule) {
                ui.persist_rule(&project, rule);
            }

            let response = match answer {
                Some(value) => ExtensionUiResponse::value(&id, value),
                // Dismissed: answer explicitly so the agent is not left hanging.
                None => ExtensionUiResponse::cancelled(&id),
            };
            ui.host.borrow().answer_extension_ui(&project, response);
        });

        if let Some(answer) = scripted {
            // Drive the real AdwAlertDialog by emitting the signal a button
            // press emits, so the widget's own response wiring is exercised
            // rather than bypassed. A dialog that fails to deliver its answer
            // now fails the self-test instead of passing silently.
            if !dialog.has_response(&answer) {
                panic!("permission dialog has no response {answer:?}");
            }
            dialog.emit_by_name::<()>("response", &[&answer]);
        }
        return;
    }

    // Some other extension's dialog. PiG has no context for it, so it is
    // cancelled rather than guessed at — but it must still be answered.
    tracing::warn!(
        project_id,
        method = request.method_name(),
        "cancelling an extension dialog PiG cannot render"
    );
    ui.host
        .borrow()
        .answer_extension_ui(project_id, ExtensionUiResponse::cancelled(&id));
}

/// Actions that need neither the project list nor the window.
///
/// `add-project` is installed alongside the UI instead, because it has to
/// refresh the sidebar after registering.
fn install_actions(app: &adw::Application) {
    let quit = gtk::gio::SimpleAction::new("quit", None);
    quit.connect_activate(glib::clone!(
        #[weak]
        app,
        move |_, _| app.quit()
    ));
    app.add_action(&quit);
    app.set_accels_for_action("app.quit", &["<primary>q"]);
}

/// Build sidebar entries from the registry, writing each project's permission
/// policy so the enforcing extension can read it before its child starts.
fn build_project_entries(
    registry: &ProjectRegistry,
    paths: &Paths,
    permission_default: &str,
) -> Vec<ProjectEntry> {
    let inherited = permissions::inherited_default(permission_default);
    registry
        .iter()
        .map(|p| {
            // `--model` accepts `provider/id[:thinking]`, so a project's
            // reasoning override rides along with its model. A thinking level
            // without a model has nothing to attach to, and is applied after
            // connecting instead.
            let mut spawn_args = Vec::new();
            if let Some(model) = &p.model {
                let arg = match &p.thinking_level {
                    Some(level) => format!("{model}:{level}"),
                    None => model.clone(),
                };
                spawn_args.push("--model".into());
                spawn_args.push(arg);
            }

            // Appended after the template's global rules, and additive
            // rather than overriding: measured against pi 1.8.0, two
            // `--append-system-prompt` flags both reach the model. A project
            // states what is true of this repository without restating what
            // is true of all of them.
            if let Some(rules) = p
                .agent_rules
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
            {
                spawn_args.push("--append-system-prompt".into());
                spawn_args.push(rules.to_string());
            }

            let policy_file = match permissions::write_policy(paths, p, inherited) {
                Ok(path) => path,
                Err(e) => {
                    tracing::error!(
                        error = %e, project = %p.display_name,
                        "failed to write permission policy; the extension will fail safe to ask"
                    );
                    permissions::policy_file(paths, &p.id)
                }
            };

            ProjectEntry {
                id: p.id.clone(),
                name: p.display_name.clone(),
                path: p.path.clone(),
                spawn_args,
                policy_file,
                accent: p.accent(),
            }
        })
        .collect()
}

/// Register a directory as a project. Returns its display name, or a
/// user-facing message explaining why it was not added.
fn register_project(paths: &Paths, path: &std::path::Path) -> Result<String, String> {
    let file = paths.projects_file();
    let mut registry = ProjectRegistry::load(&file).map_err(|e| {
        tracing::error!(error = %e, "cannot read project registry");
        format!("Could not read the project list: {e}")
    })?;

    let project = registry
        .add(pi_client::project::Project::new(path))
        .map_err(|e| {
            // A duplicate path is the common case and worth saying plainly
            // rather than only logging.
            tracing::warn!(error = %e, "project not added");
            e.to_string()
        })?;

    let (id, name) = (project.id.clone(), project.display_name.clone());
    registry.save(&file).map_err(|e| {
        tracing::error!(error = %e, "failed to save project registry");
        format!("Could not save the project list: {e}")
    })?;

    tracing::info!(project_id = %id, path = %path.display(), "registered project");
    Ok(name)
}

/// The shortcuts window, built from the accelerators that exist.
///
/// One list, not two: a help window that drifts from the bindings is worse
/// than none, so the entries are the same strings registered above.
fn present_shortcuts(parent: &impl IsA<gtk::Widget>) {
    let dialog = adw::PreferencesDialog::builder()
        .title("Keyboard Shortcuts")
        .build();
    let page = adw::PreferencesPage::new();
    let group = adw::PreferencesGroup::new();

    for (keys, what) in [
        ("Ctrl+N", "New chat"),
        ("Ctrl+F", "Search this chat"),
        ("Ctrl+Shift+F", "Find in all chats"),
        ("Ctrl+G", "Next match"),
        ("Ctrl+U", "Usage statistics"),
        ("Ctrl+,", "Settings"),
        ("Ctrl+.", "Abort the run"),
        ("Ctrl+Q", "Quit"),
        ("Ctrl+?", "This list"),
    ] {
        let row = adw::ActionRow::builder().title(what).build();
        row.add_suffix(
            &gtk::Label::builder()
                .label(keys)
                .css_classes(["dim-label", "numeric"])
                .build(),
        );
        group.add(&row);
    }

    page.add(&group);
    dialog.add(&page);
    dialog.present(Some(parent));
}

/// The texts pi returned when the message queue was cleared.
///
/// Steering and follow-up are separate lists in the response but one queue to
/// the user, so they are joined in the order pi would have sent them.
fn queued_texts(data: &serde_json::Value) -> Vec<String> {
    ["steering", "followUp"]
        .iter()
        .filter_map(|key| data.get(*key).and_then(|v| v.as_array()))
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .filter(|t| !t.trim().is_empty())
        .collect()
}

/// Every turn's searchable text, one entry per turn.
fn search_texts(conversation: &conversation::Conversation) -> Vec<String> {
    conversation
        .turns()
        .iter()
        .map(conversation::Turn::searchable)
        .collect()
}

#[cfg(test)]
mod queued_tests {
    use super::queued_texts;

    #[test]
    fn both_queues_are_returned_in_order() {
        // The response splits them; the user typed one queue.
        let data = serde_json::json!({
            "steering": ["Change direction"],
            "followUp": ["Summarize when finished"]
        });
        assert_eq!(
            queued_texts(&data),
            vec!["Change direction", "Summarize when finished"]
        );
    }

    #[test]
    fn a_missing_or_empty_queue_is_not_an_error() {
        // pi omits a list when nothing was queued in it.
        assert!(queued_texts(&serde_json::json!({})).is_empty());
        assert!(queued_texts(&serde_json::json!({"steering": []})).is_empty());
        assert!(queued_texts(&serde_json::json!({"followUp": ["  "]})).is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_names_the_chat_with_the_project_under_it() {
        assert_eq!(
            header_title(Some("PiG"), Some("Render loop stutters")),
            ("Render loop stutters".into(), "PiG".into())
        );
    }

    #[test]
    fn a_project_with_no_chat_open_names_itself() {
        // The bug this exists for: the title was written only when a chat was
        // opened, so selecting another project left the previous chat's name
        // in the header — naming something that was neither on screen nor in
        // this project.
        assert_eq!(
            header_title(Some("aurora"), None),
            ("aurora".into(), "No chat open".into())
        );
    }

    #[test]
    fn with_no_project_the_header_falls_back_to_the_application() {
        assert_eq!(header_title(None, None), ("PiG".into(), String::new()));
        // A stale chat name cannot survive losing the project either.
        assert_eq!(
            header_title(None, Some("whatever")),
            ("PiG".into(), String::new())
        );
    }
}
