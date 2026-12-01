//! PiG — a native GNOME/GTK front end for the Pi coding agent.
//!
//! PiG never reimplements the agent: it drives real `pi` processes over RPC mode
//! and renders real Pi sessions.

mod app_state;
mod logging;
mod project_host;
mod runtime;
mod ui;

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use pi_client::config::{Config, Paths, State};
use pi_client::project::{ConnectionState, ErrorEvent, ProjectRegistry};

use crate::app_state::{AppState, Presentation, ProjectView};
use crate::project_host::{ProjectHost, UiMessage};
use crate::runtime::RuntimeHandle;
use crate::ui::MainWindow;

const APP_ID: &str = "dev.radim91.PiG";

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

    let app = adw::Application::builder().application_id(APP_ID).build();

    app.connect_activate(move |app| {
        activate(app, &paths, &config, &runtime, config_error.as_deref());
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
) {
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
    let spawn_template = pi_client::rpc::transport::SpawnConfig::new(".")
        .with_binary(
            config
                .defaults
                .pi_binary
                .clone()
                .unwrap_or_else(|| "pi".to_string()),
        )
        .with_argv_prefix(pi_client::rpc::transport::host_argv_prefix());
    tracing::info!(
        command = %spawn_template.display_command(),
        flatpak = pi_client::rpc::transport::in_flatpak_sandbox(),
        "resolved pi launch command"
    );

    let window = Rc::new(MainWindow::new(app, &state));

    // The child supervisor lives on the UI thread; every child it owns runs on
    // the tokio runtime and reports back over `rx`.
    let (host, rx) = ProjectHost::new(runtime.clone(), spawn_template);
    let host = Rc::new(RefCell::new(host));
    let app_state = Rc::new(RefCell::new(AppState::new()));

    // Sidebar rows, in registry order. Row index maps to project index.
    let projects: Vec<(String, String, std::path::PathBuf)> = registry
        .iter()
        .map(|p| (p.id.clone(), p.display_name.clone(), p.path.clone()))
        .collect();

    for (_, display_name, path) in &projects {
        let row = ui::window::project_row(display_name, &path.to_string_lossy());
        window.sidebar_list.append(&row);
    }
    tracing::info!(projects = registry.len(), "loaded project registry");

    if registry.is_empty() {
        window.show_placeholder();
    }

    // Opening a project lazily starts its child (never eagerly at launch).
    window.sidebar_list.connect_row_activated(glib::clone!(
        #[strong]
        host,
        #[strong]
        app_state,
        #[strong]
        window,
        #[strong]
        projects,
        move |_, row| {
            let Some((id, name, path)) = projects.get(row.index() as usize) else {
                return;
            };
            window.clear_banner();

            if app_state.borrow().should_spawn_on_open(id) {
                host.borrow_mut().ensure_started(id, path.clone());
                let view = app_state
                    .borrow_mut()
                    .set_connection(id, ConnectionState::Connecting);
                render(&window, &view, name);
            } else {
                let view = app_state.borrow().view(id);
                render(&window, &view, name);
            }
        }
    ));

    // Single subscriber for everything crossing from tokio: the only place that
    // turns `pi-client` messages into widgets (AGENTS.md § Error handling).
    runtime::attach_to_main_context(
        rx,
        glib::clone!(
            #[strong]
            host,
            #[strong]
            app_state,
            #[strong]
            window,
            #[strong]
            projects,
            move |message| {
                handle_ui_message(message, &host, &app_state, &window, &projects);
            }
        ),
    );

    // A config that failed to load is a user-visible error, never a silent
    // swallow: it reaches the same presentation path as any other error.
    if let Some(err) = config_error {
        window.present(&app_state::Presentation::Toast {
            message: format!("Using default settings: {err}"),
        });
    }

    install_actions(app, paths, &window);

    // Persist volatile UI state on close rather than on every resize.
    {
        let paths = paths.clone();
        let state_file = paths.state_file();
        window.window.connect_close_request(glib::clone!(
            #[strong(rename_to = win)]
            window.window,
            move |_| {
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
        host,
        move |_| host.borrow_mut().shutdown_all()
    ));

    window.present_window();
}

/// Render a project's view. Policy was already decided in `app_state`.
fn render(window: &MainWindow, view: &ProjectView, project_name: &str) {
    match view {
        ProjectView::Placeholder => window.show_placeholder(),
        ProjectView::Connecting => window.show_connecting(project_name),
        ProjectView::Chat => window.show_placeholder(),
        ProjectView::Error { message, reconnect } => {
            window.present(&Presentation::Banner {
                project_id: None,
                message: message.clone(),
                reconnect: *reconnect,
            });
        }
    }
}

/// The single place where messages from tokio become UI changes.
fn handle_ui_message(
    message: UiMessage,
    host: &Rc<RefCell<ProjectHost>>,
    app_state: &Rc<RefCell<AppState>>,
    window: &Rc<MainWindow>,
    projects: &[(String, String, std::path::PathBuf)],
) {
    let name_of = |id: &str| {
        projects
            .iter()
            .find(|(pid, _, _)| pid == id)
            .map(|(_, name, _)| name.clone())
            .unwrap_or_else(|| id.to_string())
    };

    match message {
        UiMessage::Connection { project_id, state } => {
            tracing::info!(project_id = %project_id, ?state, "connection state changed");
            host.borrow_mut().set_state(&project_id, state.clone());
            let view = app_state
                .borrow_mut()
                .set_connection(&project_id, state.clone());

            if let Some(reason) = state.reason() {
                // A dead child is connection-level: persistent banner, not a toast.
                let event = ErrorEvent::connection(Some(project_id.clone()), reason);
                window.present(&Presentation::for_error(&event, reason.is_reconnectable()));
            } else {
                window.clear_banner();
                render(window, &view, &name_of(&project_id));
            }
        }
        UiMessage::Event { project_id, event } => {
            // `agent_end` is not idle; only `agent_settled` is.
            if event.is_settled() {
                app_state.borrow_mut().set_running(&project_id, false);
            } else if matches!(*event, pi_client::rpc::Event::AgentStart) {
                app_state.borrow_mut().set_running(&project_id, true);
            }
            tracing::debug!(project_id = %project_id, event = event.type_name(), "event");
        }
        UiMessage::Stderr { project_id, line } => {
            tracing::debug!(target: "pi::stderr", project_id = %project_id, "{line}");
        }
        UiMessage::Malformed { project_id, detail } => {
            // Never a silent swallow: malformed records are fatal-class.
            tracing::error!(project_id = %project_id, detail, "malformed record from pi");
            let event = ErrorEvent::fatal(
                Some(project_id),
                "Pi sent a record PiG could not understand",
            )
            .with_detail(detail);
            window.present(&Presentation::for_error(&event, false));
        }
    }
}

fn install_actions(app: &adw::Application, paths: &Paths, window: &MainWindow) {
    let add_project = gtk::gio::SimpleAction::new("add-project", None);
    add_project.connect_activate(glib::clone!(
        #[strong(rename_to = parent)]
        window.window,
        #[strong]
        paths,
        move |_, _| {
            let dialog = gtk::FileDialog::builder()
                .title("Add Project")
                .modal(true)
                .build();
            let paths = paths.clone();
            dialog.select_folder(Some(&parent), gtk::gio::Cancellable::NONE, move |result| {
                match result {
                    Ok(file) => {
                        if let Some(path) = file.path() {
                            register_project(&paths, &path);
                        }
                    }
                    Err(e) => tracing::debug!(error = %e, "folder selection dismissed"),
                }
            });
        }
    ));
    app.add_action(&add_project);

    let quit = gtk::gio::SimpleAction::new("quit", None);
    quit.connect_activate(glib::clone!(
        #[weak]
        app,
        move |_, _| app.quit()
    ));
    app.add_action(&quit);
    app.set_accels_for_action("app.quit", &["<primary>q"]);
}

fn register_project(paths: &Paths, path: &std::path::Path) {
    let file = paths.projects_file();
    let mut registry = match ProjectRegistry::load(&file) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "cannot read project registry");
            return;
        }
    };

    match registry.add(pi_client::project::Project::new(path)) {
        Ok(project) => {
            let id = project.id.clone();
            if let Err(e) = registry.save(&file) {
                tracing::error!(error = %e, "failed to save project registry");
            } else {
                tracing::info!(project_id = %id, path = %path.display(), "registered project");
            }
        }
        Err(e) => tracing::warn!(error = %e, "project not added"),
    }
}
