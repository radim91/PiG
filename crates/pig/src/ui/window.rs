//! The main window: an adaptive sidebar (projects → chats) beside a chat view.

use adw::prelude::*;
use gtk::glib;

use pi_client::config::State;

use crate::app_state::Presentation;

/// Widgets the rest of the app needs to reach after construction.
pub struct MainWindow {
    pub window: adw::ApplicationWindow,
    pub toasts: adw::ToastOverlay,
    pub banner: adw::Banner,
    pub sidebar_list: gtk::ListBox,
    pub content: adw::Bin,
    pub split_view: adw::NavigationSplitView,
}

impl MainWindow {
    /// Build the window and restore persisted geometry.
    pub fn new(app: &adw::Application, state: &State) -> Self {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("PiG")
            .default_width(state.window.width)
            .default_height(state.window.height)
            .build();
        if state.window.maximized {
            window.maximize();
        }

        // ---- sidebar: projects, each expanding to its chats ----
        let sidebar_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .css_classes(["navigation-sidebar"])
            .build();

        let sidebar_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&sidebar_list)
            .build();

        let add_button = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Add Project")
            .action_name("app.add-project")
            .build();

        let sidebar_header = adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new("Projects", ""))
            .build();
        sidebar_header.pack_start(&add_button);

        let sidebar_toolbar = adw::ToolbarView::builder().content(&sidebar_scroll).build();
        sidebar_toolbar.add_top_bar(&sidebar_header);

        let sidebar_page = adw::NavigationPage::builder()
            .title("Projects")
            .child(&sidebar_toolbar)
            .build();

        // ---- content: banner + chat area, wrapped in a toast overlay ----
        // Banner = connection-level errors (child died); toast = transient;
        // dialogs are presented separately. See AGENTS.md § Error handling.
        let banner = adw::Banner::builder()
            .button_label("Reconnect")
            .revealed(false)
            .build();

        let content = adw::Bin::builder()
            .vexpand(true)
            .child(&placeholder())
            .build();

        let content_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content_box.append(&banner);
        content_box.append(&content);

        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&content_box));

        let content_header = adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new("PiG", ""))
            .build();

        let content_toolbar = adw::ToolbarView::builder().content(&toasts).build();
        content_toolbar.add_top_bar(&content_header);

        let content_page = adw::NavigationPage::builder()
            .title("Chat")
            .child(&content_toolbar)
            .build();

        let split_view = adw::NavigationSplitView::builder()
            .sidebar(&sidebar_page)
            .content(&content_page)
            .min_sidebar_width(220.0)
            .max_sidebar_width(360.0)
            .build();

        window.set_content(Some(&split_view));

        Self {
            window,
            toasts,
            banner,
            sidebar_list,
            content,
            split_view,
        }
    }

    /// Apply a presentation decision made by [`crate::app_state`].
    ///
    /// This function deliberately contains no policy: severity was already
    /// mapped to a presentation in plain, unit-tested Rust.
    pub fn present(&self, presentation: &Presentation) {
        match presentation {
            Presentation::Toast { message } => {
                self.toasts.add_toast(adw::Toast::new(message));
            }
            Presentation::Banner {
                message, reconnect, ..
            } => {
                self.banner.set_title(message);
                self.banner
                    .set_button_label(reconnect.then_some("Reconnect"));
                self.banner.set_revealed(true);
            }
            Presentation::Dialog { message, detail } => {
                let dialog = adw::AlertDialog::new(Some(message), detail.as_deref());
                dialog.add_response("close", "Close");
                dialog.set_default_response(Some("close"));
                dialog.present(Some(&self.window));
            }
        }
    }

    pub fn clear_banner(&self) {
        self.banner.set_revealed(false);
    }

    /// Current geometry, for persisting into `state.toml`.
    pub fn geometry(&self) -> (i32, i32, bool) {
        (
            self.window.width(),
            self.window.height(),
            self.window.is_maximized(),
        )
    }

    /// Show the "no project selected" placeholder.
    pub fn show_placeholder(&self) {
        self.content.set_child(Some(&placeholder()));
    }

    /// Show a spinner while a project's child spawns and handshakes.
    pub fn show_connecting(&self, project_name: &str) {
        let spinner = adw::Spinner::new();
        spinner.set_size_request(32, 32);

        let status = adw::StatusPage::builder()
            .title("Connecting…")
            .description(format!("Starting Pi for {project_name}"))
            .child(&spinner)
            .build();
        self.content.set_child(Some(&status));
    }

    /// Replace the content area with an arbitrary widget.
    pub fn set_content(&self, child: &impl IsA<gtk::Widget>) {
        self.content.set_child(Some(child));
    }

    pub fn present_window(&self) {
        self.window.present();
    }
}

fn placeholder() -> adw::StatusPage {
    adw::StatusPage::builder()
        .icon_name("application-x-executable-symbolic")
        .title("No Chat Selected")
        .description("Choose a project in the sidebar, or add one to get started.")
        .build()
}

/// A sidebar row for one project.
pub fn project_row(display_name: &str, path: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(display_name))
        .subtitle(glib::markup_escape_text(path))
        .activatable(true)
        .build();
    row.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));
    row
}

/// A sidebar row for one chat (session) inside a project.
pub fn chat_row(title: &str, subtitle: &str) -> adw::ActionRow {
    adw::ActionRow::builder()
        .title(glib::markup_escape_text(title))
        .subtitle(glib::markup_escape_text(subtitle))
        .activatable(true)
        .build()
}
