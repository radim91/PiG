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
    /// Projects list, the root of the sidebar's navigation stack.
    pub sidebar_list: gtk::ListBox,
    /// Chats of the project currently drilled into.
    pub chat_list: gtk::ListBox,
    /// Sidebar drill-down: projects → chats.
    pub sidebar_nav: adw::NavigationView,
    /// Recent chats across projects, shown above the drill-down.
    recent_list: gtk::ListBox,
    recent_box: gtk::Box,
    chats_page: adw::NavigationPage,
    sidebar_filter: gtk::SearchEntry,
    chats_title: adw::WindowTitle,
    /// Colour swatch beside the chat page's project name.
    chats_accent: gtk::Box,
    archive_button: gtk::Button,
    pub content: adw::Bin,
    pub content_title: adw::WindowTitle,
    /// Contents of the details panel, rebuilt as statistics change.
    details_content: gtk::Box,
    pub details_button: gtk::ToggleButton,
    /// Handler for the MCP switches, set once and reused as the panel is
    /// rebuilt. `set_details` is called from several places that have no
    /// business knowing about the toggle, so it is not a parameter.
    /// How many toasts have been shown, for the self-test.
    toast_count: std::cell::Cell<u32>,
    /// The primary menu's model, for the self-test.
    primary_menu: gtk::gio::Menu,
    /// Handler for the reasoning switch in the details panel.
    #[allow(clippy::type_complexity)]
    on_thinking_toggled: std::rc::Rc<std::cell::RefCell<Option<std::rc::Rc<dyn Fn(bool)>>>>,
    #[allow(clippy::type_complexity)]
    on_mcp_toggled: std::rc::Rc<std::cell::RefCell<Option<std::rc::Rc<dyn Fn(String, bool)>>>>,
}

impl MainWindow {
    /// Build the window and restore persisted geometry.
    pub fn new(app: &adw::Application, state: &State) -> Self {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("PiG")
            // Without this the window has no icon in the shell, the task
            // switcher or the about dialog: GTK falls back to a generic one
            // unless the id is named explicitly.
            .icon_name(crate::APP_ID)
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

        // Filter over the list already on screen: eight projects and dozens
        // of chats, with scanning by eye as the only way through them.
        let sidebar_filter = gtk::SearchEntry::builder()
            .placeholder_text("Filter projects and chats")
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(12)
            .build();
        sidebar_toolbar.add_top_bar(&sidebar_filter);

        let projects_page = adw::NavigationPage::builder()
            .title("Projects")
            .tag("projects")
            .child(&sidebar_toolbar)
            .build();

        // ---- sidebar: chats of the selected project ----
        let chat_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .css_classes(["navigation-sidebar"])
            .build();

        let chat_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&chat_list)
            .build();

        let chats_title = adw::WindowTitle::new("Chats", "");

        // The project's colour beside its name, matching the bar on its row
        // in the list above: having drilled in, the row that carried the
        // colour is no longer on screen, so the only thing identifying which
        // project this is was its name — the very thing the colours exist to
        // disambiguate.
        let chats_accent = gtk::Box::builder()
            .width_request(4)
            .height_request(22)
            .valign(gtk::Align::Center)
            .build();
        let chats_title_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .halign(gtk::Align::Center)
            .build();
        chats_title_box.append(&chats_accent);
        chats_title_box.append(&chats_title);

        let chats_header = adw::HeaderBar::builder()
            .title_widget(&chats_title_box)
            .build();
        chats_header.pack_end(
            &gtk::Button::builder()
                .icon_name("document-new-symbolic")
                .tooltip_text("New Chat")
                .action_name("app.new-chat")
                .build(),
        );

        // Only shown once something has been archived; otherwise it is a
        // control that always opens an empty list.
        let archive_button = gtk::Button::builder()
            .icon_name("view-conceal-symbolic")
            .tooltip_text("Archived chats")
            .action_name("app.archived-chats")
            .visible(false)
            .build();
        chats_header.pack_start(&archive_button);

        let chats_toolbar = adw::ToolbarView::builder().content(&chat_scroll).build();
        chats_toolbar.add_top_bar(&chats_header);

        let chats_page = adw::NavigationPage::builder()
            .title("Chats")
            .tag("chats")
            .child(&chats_toolbar)
            .build();

        let sidebar_nav = adw::NavigationView::new();
        sidebar_nav.add(&projects_page);

        // Recent chats, across every project.
        //
        // Above the navigation view rather than inside a page, so it is there
        // on both the project list and a project's chats: the drill-down
        // otherwise hides a run happening in a project the user is not
        // looking at. Collapsed to nothing until there is something to show.
        let recent_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["navigation-sidebar"])
            .build();
        let recent_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .visible(false)
            .build();
        recent_box.append(
            &gtk::Label::builder()
                .label("Recent")
                .xalign(0.0)
                .margin_top(10)
                .margin_start(16)
                .margin_bottom(2)
                .css_classes(["heading", "dim-label", "caption"])
                .build(),
        );
        recent_box.append(&recent_list);
        recent_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let sidebar_body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        sidebar_body.append(&recent_box);
        sidebar_nav.set_vexpand(true);
        sidebar_body.append(&sidebar_nav);

        let sidebar_page = adw::NavigationPage::builder()
            .title("Projects")
            .child(&sidebar_body)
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

        let content_title = adw::WindowTitle::new("PiG", "");
        let content_header = adw::HeaderBar::builder()
            .title_widget(&content_title)
            .build();

        // Toggles the details panel. Model and reasoning controls now live
        // under the composer, and statistics in the panel, so the header
        // carries only navigation.
        let details_button = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-right-symbolic")
            .tooltip_text("Show details")
            .build();

        // Primary menu: app-level actions that do not belong on the composer.
        //
        // Grouped by **scope**, in sections rather than submenus. The list
        // was fifteen flat items mixing three scopes — actions on the open
        // chat, on the project, and on the application — and in the GNOME
        // pattern the primary menu is app-level, with actions on a document
        // belonging to the document. So the chat's own actions moved to the
        // chat row's menu and compaction moved beside the context figure it
        // responds to, leaving the scopes here consistent.
        //
        // Submenus were rejected: they would hide exactly the four items a
        // new user most needs to find, to save four lines.
        let menu = gtk::gio::Menu::new();

        // Do something now.
        let section = gtk::gio::Menu::new();
        section.append(Some("New Chat"), Some("app.new-chat"));
        menu.append_section(None, &section);

        // Look across everything, rather than at this chat.
        let section = gtk::gio::Menu::new();
        section.append(Some("Find in All Chats…"), Some("app.find-all"));
        section.append(Some("Prompt Chains…"), Some("app.chains"));
        section.append(Some("Usage Statistics…"), Some("app.statistics"));
        menu.append_section(None, &section);

        // Configure.
        let section = gtk::gio::Menu::new();
        section.append(Some("Project Rules…"), Some("app.project-rules"));
        section.append(Some("Model Providers…"), Some("app.model-providers"));
        section.append(Some("MCP Servers…"), Some("app.mcp-servers"));
        section.append(Some("Settings…"), Some("app.settings"));
        menu.append_section(None, &section);

        // About the application. The shortcuts window existed and was bound
        // to Ctrl+?, but nothing in the UI revealed it — a help panel nobody
        // can find is close to not having one.
        let section = gtk::gio::Menu::new();
        section.append(Some("Keyboard Shortcuts"), Some("app.shortcuts"));
        section.append(Some("About PiG"), Some("app.about"));
        section.append(Some("Quit"), Some("app.quit"));
        menu.append_section(None, &section);
        let menu_button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Main Menu")
            .menu_model(&menu)
            .build();

        content_header.pack_end(&menu_button);
        content_header.pack_end(&details_button);

        // ---- details panel: statistics and anything that is context rather
        // than conversation. Collapsed by default so the chat gets the width.
        let details_content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();

        let details_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .width_request(280)
            .child(&details_content)
            // Opaque, explicitly: it now sits *over* the transcript, and a
            // panel that lets the conversation show through is unreadable
            // against exactly the text it covers.
            .css_classes(["background"])
            .build();

        // The panel **overlays** the transcript rather than taking width from
        // it. As a sibling it stole ~309px, so opening it re-wrapped every
        // built row — and because the reveal is animated, that whole layout
        // pass ran once per frame of the transition, on the UI thread, while
        // a local model was streaming deltas into the same thread. An overlay
        // leaves the chat's width alone, so there is nothing to re-wrap.
        //
        // `collapsed` is pinned on: in `AdwOverlaySplitView` that is what
        // makes the sidebar an overlay instead of a pane, and here it is a
        // property of the design rather than of the window's width.
        let details_split = adw::OverlaySplitView::builder()
            .sidebar_position(gtk::PackType::End)
            .collapsed(true)
            .show_sidebar(false)
            .sidebar_width_fraction(0.33)
            .max_sidebar_width(360.0)
            .content(&toasts)
            .sidebar(&details_scroller)
            .build();

        details_button
            .bind_property("active", &details_split, "show-sidebar")
            .bidirectional()
            .sync_create()
            .build();

        toasts.set_hexpand(true);

        let content_toolbar = adw::ToolbarView::builder().content(&details_split).build();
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

        // Without a breakpoint the split view keeps both panes at any width,
        // so on a narrow window the sidebar takes a third of it and the
        // composer is squeezed. Below 700px it collapses to one pane at a
        // time, which is also the adaptive behaviour the HIG expects.
        let breakpoint = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            700.0,
            adw::LengthUnit::Px,
        ));
        breakpoint.add_setter(&split_view, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(breakpoint);

        window.set_content(Some(&split_view));

        Self {
            window,
            toasts,
            banner,
            sidebar_list,
            chat_list,
            sidebar_nav,
            recent_list,
            recent_box,
            chats_page,
            sidebar_filter,
            chats_title,
            chats_accent,
            archive_button,
            content,
            content_title,
            details_content,
            toast_count: std::cell::Cell::new(0),
            primary_menu: menu,
            on_thinking_toggled: std::rc::Rc::new(std::cell::RefCell::new(None)),
            on_mcp_toggled: std::rc::Rc::new(std::cell::RefCell::new(None)),
            details_button,
        }
    }

    /// Allocated width of the details panel, for the self-test.
    pub fn details_panel_width(&self) -> i32 {
        self.details_content
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.width())
            .unwrap_or(0)
    }

    /// Where the panel sits in the window, for the self-test: `(x, width)`.
    pub fn details_panel_bounds(&self) -> (f32, f32) {
        let Some(panel) = self.details_content.parent().and_then(|p| p.parent()) else {
            return (0.0, 0.0);
        };
        match panel.compute_bounds(&self.window) {
            Some(r) => (r.x(), r.width()),
            None => (0.0, 0.0),
        }
    }

    /// Section headings currently in the details panel, for the self-test.
    /// Every action the details panel's buttons name, for the self-test.
    ///
    /// Compaction moved here from the primary menu, and a button whose
    /// action does not exist looks identical to one that works.
    pub fn details_action_names(&self) -> Vec<String> {
        fn walk(w: &gtk::Widget, out: &mut Vec<String>) {
            if let Some(name) = w
                .downcast_ref::<gtk::Button>()
                .and_then(|b| b.action_name())
            {
                out.push(name.to_string());
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                walk(&child, out);
                c = child.next_sibling();
            }
        }
        let mut out = Vec::new();
        walk(self.details_content.clone().upcast_ref(), &mut out);
        out
    }

    pub fn details_section_titles(&self) -> Vec<String> {
        fn walk(w: &gtk::Widget, out: &mut Vec<String>) {
            if w.is::<gtk::Popover>() {
                return;
            }
            if let Some(label) = w.downcast_ref::<gtk::Label>() {
                if label.css_classes().iter().any(|c| c == "heading") {
                    out.push(label.text().to_string());
                }
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                walk(&child, out);
                c = child.next_sibling();
            }
        }
        let mut out = Vec::new();
        walk(self.details_content.upcast_ref(), &mut out);
        out
    }

    /// Replace the details panel contents.
    ///
    /// Everything here is context rather than conversation: token usage now,
    /// and MCP servers or plugin state as those grow.
    /// Toasts shown so far, for the self-test.
    pub fn toast_count(&self) -> u32 {
        self.toast_count.get()
    }

    /// How many switches the details panel is showing, for the self-test.
    pub fn details_switch_count(&self) -> usize {
        fn walk(widget: &gtk::Widget) -> usize {
            let mut n = usize::from(widget.is::<gtk::Switch>());
            let mut child = widget.first_child();
            while let Some(c) = child {
                n += walk(&c);
                child = c.next_sibling();
            }
            n
        }
        walk(self.details_content.upcast_ref())
    }

    /// Run `f` when a server's switch in the details panel is flipped.
    ///
    /// Stored rather than passed to `set_details`, which is called from
    /// several places that have no business knowing about the toggle.
    /// Run `f` when the reasoning switch is flipped.
    pub fn connect_thinking_toggled<F: Fn(bool) + 'static>(&self, f: F) {
        *self.on_thinking_toggled.borrow_mut() = Some(std::rc::Rc::new(f));
    }

    pub fn connect_mcp_toggled<F: Fn(String, bool) + 'static>(&self, f: F) {
        *self.on_mcp_toggled.borrow_mut() = Some(std::rc::Rc::new(f));
    }

    pub fn set_details(
        &self,
        usage: Option<&crate::usage::UsageSummary>,
        mcp: &[pi_client::project::McpServer],
        // Whether a project is open at all, so an empty list can say which
        // kind of empty it is.
        has_project: bool,
        bridge: Option<gtk::Widget>,
    ) {
        while let Some(child) = self.details_content.first_child() {
            self.details_content.remove(&child);
        }

        match usage.filter(|u| !u.is_empty()) {
            Some(summary) => {
                self.details_content.append(&details_section("Usage", {
                    let body = gtk::Box::builder()
                        .orientation(gtk::Orientation::Vertical)
                        .spacing(4)
                        .build();
                    body.append(
                        &gtk::Label::builder()
                            .label(summary.detail())
                            .xalign(0.0)
                            .wrap(true)
                            .selectable(true)
                            .css_classes(["caption"])
                            .build(),
                    );
                    // A nearly-full context is worth flagging; Pi compacts
                    // automatically, so this is informational, not an error.
                    if summary.context.is_some_and(|c| c.is_high()) {
                        body.append(
                            &gtk::Label::builder()
                                .label("Context is nearly full; Pi will compact soon.")
                                .xalign(0.0)
                                .wrap(true)
                                .css_classes(["warning", "caption"])
                                .build(),
                        );
                    }

                    // The action follows the number. Compaction is what one
                    // does *because* the context is full, and this is where
                    // that is learned — it used to be in the primary menu,
                    // several clicks away from the percentage that prompts it.
                    let controls = gtk::Box::builder()
                        .orientation(gtk::Orientation::Horizontal)
                        .spacing(6)
                        .margin_top(6)
                        .build();
                    controls.append(
                        &gtk::Button::builder()
                            .label("Compact now")
                            .action_name("app.compact")
                            .css_classes(["flat"])
                            .build(),
                    );
                    controls.append(
                        &gtk::ToggleButton::builder()
                            .label("Compact automatically")
                            .action_name("app.auto-compaction")
                            .tooltip_text(
                                "Let Pi compact this chat on its own when the context fills",
                            )
                            .css_classes(["flat"])
                            .build(),
                    );
                    body.append(&controls);

                    body.upcast()
                }));
            }
            None => self.details_content.append(
                &gtk::Label::builder()
                    .label("No usage yet \u{2014} send a message first.")
                    .xalign(0.0)
                    .wrap(true)
                    .css_classes(["dim-label", "caption"])
                    .build(),
            ),
        }

        {
            let list = gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .css_classes(["boxed-list"])
                .build();
            for server in mcp {
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&server.name))
                    // The configured flag leads, the live state only adds
                    // what the flag does not say: "Disabled" beside a switch
                    // could mean "you turned this off" or "this is broken",
                    // and the two need different actions.
                    .subtitle(glib::markup_escape_text(
                        &server.state.describe(server.config.is_enabled()),
                    ))
                    .build();

                // Toggling is the thing people come here to do, so it sits in
                // the sidebar rather than behind "Manage servers…". Reflects
                // the config file's `enabled` flag, not the live connection:
                // the two differ until the child restarts.
                let toggle = gtk::Switch::builder()
                    .active(server.config.is_enabled())
                    .valign(gtk::Align::Center)
                    .tooltip_text(
                        "Enable or disable this server.\n\
                         Edits mcp.json (shared with the Pi terminal) and \
                         restarts this project's connection.",
                    )
                    .build();
                {
                    let name = server.name.clone();
                    let handler = self.on_mcp_toggled.clone();
                    toggle.connect_state_set(move |_, enabled| {
                        if let Some(f) = handler.borrow().clone() {
                            f(name.clone(), enabled);
                        }
                        glib::Propagation::Proceed
                    });
                }
                row.add_suffix(&toggle);
                list.append(&row);
            }
            // The section is shown even when the list is empty. Hiding it
            // made "no servers configured", "no project open" and "the panel
            // has stopped working" look identical — which is how a panel that
            // was working got reported as missing.
            let body: gtk::Widget = if mcp.is_empty() {
                let empty = gtk::ListBox::builder()
                    .selection_mode(gtk::SelectionMode::None)
                    .css_classes(["boxed-list"])
                    .build();
                empty.append(
                    &adw::ActionRow::builder()
                        .title(if has_project {
                            "No MCP servers configured"
                        } else {
                            "Open a project to see its MCP servers"
                        })
                        .subtitle(if has_project {
                            "Add them to ~/.pi/agent/mcp.json or the project's .pi/mcp.json"
                        } else {
                            "Servers are listed per project, including its own .pi/mcp.json"
                        })
                        .build(),
                );
                empty.upcast()
            } else {
                list.upcast()
            };
            self.details_content
                .append(&details_section("MCP Servers", body));

            if !mcp.is_empty() {
                self.details_content.append(
                    &gtk::Button::builder()
                        .label("Manage servers\u{2026}")
                        .action_name("app.mcp-servers")
                        .css_classes(["flat"])
                        .build(),
                );
            }
        }

        // Reasoning blocks dominate a transcript and most of the time are not
        // what is being read, so whether they appear at all is a setting
        // rather than a per-block choice.
        {
            let list = gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .css_classes(["boxed-list"])
                .build();
            let row = adw::ActionRow::builder()
                .title("Show reasoning")
                .subtitle("Thinking blocks in the transcript")
                .build();
            let toggle = gtk::Switch::builder()
                .active(crate::ui::chat_view::thinking_shown())
                .valign(gtk::Align::Center)
                .build();
            let handler = self.on_thinking_toggled.clone();
            toggle.connect_state_set(move |_, shown| {
                if let Some(f) = handler.borrow().clone() {
                    f(shown);
                }
                glib::Propagation::Proceed
            });
            row.add_suffix(&toggle);
            list.append(&row);
            self.details_content
                .append(&details_section("View", list.upcast()));
        }

        // Above usage: it is a control, and controls are what the panel is
        // opened for; statistics are read on the way past.

        // Usage first: it is what gets read in passing while working. The
        // bridge is set up once and then ignored, so it goes last.
        //
        // Git is deliberately **not** here. Managing a repository is a task
        // of its own — Builder and gitg exist for it — and the panel is
        // context rather than controls. What the agent changed during a run
        // is reported in the transcript instead, where it belongs: it is an
        // event, not a standing piece of state.
        if let Some(bridge) = bridge {
            self.details_content.append(&bridge);
        }
    }

    /// Run `f` when the banner's Reconnect button is pressed.
    ///
    /// Must be connected: the banner is shown for a dead child, and a button
    /// that does nothing is worse than no button at all.
    pub fn connect_reconnect<F: Fn() + 'static>(&self, f: F) {
        self.banner.connect_button_clicked(move |_| f());
    }

    /// Trigger Reconnect as a button press would. Used by the self-test.
    pub fn emit_reconnect(&self) {
        self.banner.emit_by_name::<()>("button-clicked", &[]);
    }

    /// The accent bar's class and width on the first project row, for layout
    /// checks (this session has no screenshot tooling).
    pub fn accent_bar_report(&self) -> String {
        let Some(row) = self.sidebar_list.row_at_index(0) else {
            return "no project rows".into();
        };
        // Breadth-first, and skipping popovers: the colour picker's swatches
        // carry the same classes but are never realized, so a depth-first walk
        // finds one of those instead of the row's own bar.
        let mut queue = std::collections::VecDeque::from([row.upcast::<gtk::Widget>()]);
        while let Some(widget) = queue.pop_front() {
            if widget.is::<gtk::Popover>() || widget.is::<gtk::MenuButton>() {
                continue;
            }
            if let Some(class) = widget
                .css_classes()
                .iter()
                .find(|c| c.starts_with("pig-accent-"))
            {
                let at = |w: Option<gtk::Widget>| {
                    w.and_then(|w| w.compute_bounds(&self.sidebar_list))
                        .map(|b| b.x())
                        .unwrap_or(-1.0)
                };
                return format!(
                    "{class} width={} height={} bar_x={:.0} icon_x={:.0}",
                    widget.width(),
                    widget.height(),
                    at(Some(widget.clone())),
                    at(widget.next_sibling())
                );
            }
            let mut child = widget.first_child();
            while let Some(c) = child {
                queue.push_back(c.clone());
                child = c.next_sibling();
            }
        }
        "no accent bar found".into()
    }

    /// Show the archived-chats button only when there is something archived.
    pub fn set_archive_visible(&self, visible: bool) {
        self.archive_button.set_visible(visible);
    }

    /// Colour the swatch beside the chat page's project name.
    ///
    /// The previous accent class is removed first: they are additive, so
    /// switching projects would otherwise leave the swatch painted by
    /// whichever colour was applied first.
    pub fn set_chats_accent(&self, accent: pi_client::project::Accent) {
        for class in self.chats_accent.css_classes() {
            if class.starts_with("pig-accent-") {
                self.chats_accent.remove_css_class(&class);
            }
        }
        self.chats_accent.add_css_class(&accent_css_class(accent));
        self.chats_accent.add_css_class("pig-accent-swatch");
    }

    /// Whether `fields` survive the current filter.
    ///
    /// Rows are hidden rather than removed: row indices are how the callbacks
    /// map a click back to its project or chat, and a filtered list would
    /// shift every index past the first hidden row.
    fn passes_filter(&self, fields: &[&str]) -> bool {
        struct Fields(Vec<String>);
        impl crate::sidebar_filter::Searchable for Fields {
            fn fields(&self) -> Vec<&str> {
                self.0.iter().map(String::as_str).collect()
            }
        }
        crate::sidebar_filter::matches(
            &self.sidebar_filter.text(),
            &Fields(fields.iter().map(|f| f.to_string()).collect()),
        )
    }

    /// Whether the sidebar carries a filter entry at all.
    pub fn has_sidebar_filter(&self) -> bool {
        self.sidebar_filter.is_visible()
    }

    /// Type into the sidebar filter, for the self-test.
    pub fn set_sidebar_filter(&self, text: &str) {
        self.sidebar_filter.set_text(text);
    }

    /// How many sidebar rows are currently visible.
    pub fn visible_project_rows(&self) -> usize {
        let mut n = 0;
        let mut child = self.sidebar_list.first_child();
        while let Some(row) = child {
            if row.is_visible() {
                n += 1;
            }
            child = row.next_sibling();
        }
        n
    }

    /// The current sidebar filter text.
    pub fn sidebar_filter_text(&self) -> String {
        self.sidebar_filter.text().to_string()
    }

    /// Run `f` when the sidebar filter changes.
    pub fn connect_sidebar_filter<F: Fn(String) + 'static>(&self, f: F) {
        self.sidebar_filter
            .connect_search_changed(move |entry| f(entry.text().to_string()));
    }

    /// Accent classes on the chat header's swatch, for the self-test.
    pub fn chats_accent_report(&self) -> String {
        let classes: Vec<String> = self
            .chats_accent
            .css_classes()
            .iter()
            .filter(|c| c.starts_with("pig-accent-") && *c != "pig-accent-swatch")
            .map(|c| c.to_string())
            .collect();
        classes.join(",")
    }

    /// Drill into a project's chat list.
    pub fn show_chats(
        &self,
        project_name: &str,
        subtitle: &str,
        accent: pi_client::project::Accent,
    ) {
        self.chats_title.set_title(project_name);
        self.chats_title.set_subtitle(subtitle);
        self.set_chats_accent(accent);
        if self.sidebar_nav.find_page("chats").is_none() {
            self.sidebar_nav.add(&self.chats_page);
        }
        self.sidebar_nav.push_by_tag("chats");
    }

    /// Title shown above the chat area.
    /// Title and subtitle currently shown, for the self-test.
    pub fn content_title_pair(&self) -> (String, String) {
        (
            self.content_title.title().to_string(),
            self.content_title.subtitle().to_string(),
        )
    }

    pub fn set_content_title(&self, title: &str, subtitle: &str) {
        self.content_title.set_title(title);
        self.content_title.set_subtitle(subtitle);
    }

    /// Replace the project list rows.
    ///
    /// `on_remove` receives the row index of a project the user asked to
    /// remove; the caller maps that back to a project.
    pub fn populate_projects<R, A>(&self, projects: &[ProjectRow], on_remove: R, on_accent: A)
    where
        R: Fn(usize) + Clone + 'static,
        A: Fn(usize, pi_client::project::Accent) + Clone + 'static,
    {
        while let Some(child) = self.sidebar_list.first_child() {
            self.sidebar_list.remove(&child);
        }
        for (index, project) in projects.iter().enumerate() {
            let row = project_row(&project.name, &project.path, project.accent);
            row.set_visible(self.passes_filter(&[&project.name, &project.path]));

            let accent_button = gtk::MenuButton::builder()
                .icon_name("preferences-color-symbolic")
                .tooltip_text("Project colour")
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build();
            accent_button.set_popover(Some(&accent_popover(
                project.accent,
                index,
                on_accent.clone(),
            )));
            row.add_suffix(&accent_button);

            let remove = gtk::Button::builder()
                .icon_name("user-trash-symbolic")
                .tooltip_text("Remove project")
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build();
            let handler = on_remove.clone();
            remove.connect_clicked(move |_| handler(index));
            row.add_suffix(&remove);

            self.sidebar_list.append(&row);
        }
    }

    /// Replace the recent-chats section. Hidden when empty.
    pub fn populate_recent<F>(&self, recent: &[crate::recent::RecentChat], on_open: F)
    where
        F: Fn(usize) + Clone + 'static,
    {
        while let Some(child) = self.recent_list.first_child() {
            self.recent_list.remove(&child);
        }
        self.recent_box.set_visible(!recent.is_empty());

        for (index, chat) in recent.iter().enumerate() {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&chat.title))
                .subtitle(glib::markup_escape_text(&chat.project_name))
                .activatable(true)
                .build();
            row.set_visible(self.passes_filter(&[&chat.title, &chat.project_name]));

            if chat.running {
                let spinner = adw::Spinner::new();
                spinner.set_size_request(14, 14);
                spinner.set_valign(gtk::Align::Center);
                spinner.set_tooltip_text(Some("Still running"));
                row.add_prefix(&spinner);
            }

            let handler = on_open.clone();
            row.connect_activated(move |_| handler(index));
            self.recent_list.append(&row);
        }
    }

    /// Recent rows currently shown, for the self-test.
    pub fn recent_count(&self) -> usize {
        let mut n = 0;
        let mut child = self.recent_list.first_child();
        while let Some(c) = child {
            n += 1;
            child = c.next_sibling();
        }
        n
    }

    /// Replace the chat list rows.
    ///
    /// `on_archive` and `on_rename` receive the row index of the chat acted on.
    /// `open` is the session id of the chat the project's child is currently
    /// on, which decides whether the row offers the actions that only work
    /// there — see `chat_row_menu`.
    pub fn populate_chats<A, R>(
        &self,
        entries: &[crate::chat_list::ChatEntry],
        running: &[&str],
        open: Option<&str>,
        on_archive: A,
        on_rename: R,
    ) where
        A: Fn(usize) + Clone + 'static,
        R: Fn(usize) + Clone + 'static,
    {
        while let Some(child) = self.chat_list.first_child() {
            self.chat_list.remove(&child);
        }
        for (index, entry) in entries.iter().enumerate() {
            let row = chat_row(&entry.title, &entry.subtitle);
            row.set_visible(self.passes_filter(&[&entry.title, &entry.subtitle]));

            // A chat still working after the user moved on. Without this the
            // only sign of a background run is the chat list quietly changing
            // later.
            if running.contains(&entry.session_id.as_str()) {
                let spinner = adw::Spinner::new();
                spinner.set_size_request(16, 16);
                spinner.set_valign(gtk::Align::Center);
                spinner.set_tooltip_text(Some("Still running"));
                row.add_prefix(&spinner);
            }

            // One menu rather than a row of icons. Rename and Archive were
            // suffix buttons; fork, duplicate and export were in the primary
            // menu and acted on whichever chat happened to be open. Both are
            // actions on *a chat*, so they belong to the chat's own row — and
            // five icons per row would be unreadable.
            //
            // Per-row actions cannot be application actions, since each needs
            // its own index, so the row carries an action group of its own.
            let actions = gtk::gio::SimpleActionGroup::new();

            // A chat with no explicit name is titled by its first message,
            // which goes stale as the conversation moves on.
            let rename = gtk::gio::SimpleAction::new("rename", None);
            let handler = on_rename.clone();
            rename.connect_activate(move |_, _| handler(index));
            actions.add_action(&rename);

            // Archive, not delete: Pi exposes no delete command and PiG must
            // never write to the session store.
            let archive = gtk::gio::SimpleAction::new("archive", None);
            let handler = on_archive.clone();
            archive.connect_activate(move |_, _| handler(index));
            actions.add_action(&archive);

            row.insert_action_group("chat", Some(&actions));

            let is_open = open.is_some_and(|id| id == entry.session_id);
            let menu_button = gtk::MenuButton::builder()
                .icon_name("view-more-symbolic")
                .tooltip_text("Chat actions")
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .menu_model(&chat_row_menu(is_open))
                .build();
            row.add_suffix(&menu_button);

            self.chat_list.append(&row);
        }
    }

    /// Apply a presentation decision made by [`crate::app_state`].
    ///
    /// This function deliberately contains no policy: severity was already
    /// mapped to a presentation in plain, unit-tested Rust.
    pub fn present(&self, presentation: &Presentation) {
        match presentation {
            Presentation::Toast { message } => {
                self.toast_count.set(self.toast_count.get() + 1);
                tracing::debug!(message, "toast");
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

    /// Show the "no project selected" placeholder.
    pub fn show_placeholder(&self) {
        self.content.set_child(Some(&placeholder()));
    }

    /// Show the empty state for a registry with nothing in it.
    pub fn show_welcome(&self) {
        self.content.set_child(Some(&placeholder_for(false)));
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
    placeholder_for(true)
}

/// The empty state, worded for the situation it is actually in.
///
/// With no project registered there is nothing to choose in the sidebar, and
/// telling a first-time user to pick one from an empty list is the kind of
/// instruction that reads as a bug. This is the first screen anyone meets.
fn placeholder_for(has_projects: bool) -> adw::StatusPage {
    if !has_projects {
        return adw::StatusPage::builder()
            .icon_name(crate::APP_ID)
            .title("No Projects Yet")
            .description(
                "Add a project with + in the sidebar. A project is any directory \
                 you want the agent to work in.",
            )
            .build();
    }
    adw::StatusPage::builder()
        // The app's own icon, not `application-x-executable-symbolic`: that
        // is the generic cog GTK shows for a binary it knows nothing about,
        // and it is the first thing seen at startup, before a project is
        // picked.
        .icon_name(crate::APP_ID)
        .title("No Chat Selected")
        .description("Choose a project in the sidebar, or add one to get started.")
        .build()
}

/// A titled section of the details panel.
pub(crate) fn details_section(title: &str, body: gtk::Widget) -> gtk::Widget {
    let section = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();
    section.append(
        &gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .css_classes(["heading"])
            .build(),
    );
    section.append(&body);
    section.upcast()
}

/// A sidebar row for one project.
impl MainWindow {
    /// The path shown under each project row, for the self-test.
    pub fn project_subtitles(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut i = 0;
        while let Some(row) = self.sidebar_list.row_at_index(i) {
            if let Some(row) = row.downcast_ref::<adw::ActionRow>() {
                out.push(row.subtitle().unwrap_or_default().to_string());
            }
            i += 1;
        }
        out
    }
}

/// Abbreviate a path under the user's home to `~`.
///
/// Sidebar rows are narrow and almost every project lives under `$HOME`, so
/// the prefix is the one part that is both long and identical on every row —
/// it pushes the part that actually distinguishes them out of view.
///
/// Only a whole path component is replaced: `/home/radimir` must not become
/// `~ir` just because it starts with `/home/radim`.
fn abbreviate_home(path: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|h| !h.is_empty()) else {
        return path.to_string();
    };
    let home = home.trim_end_matches('/');
    if path == home {
        return "~".to_string();
    }
    match path.strip_prefix(home) {
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

pub fn project_row(
    display_name: &str,
    path: &str,
    accent: pi_client::project::Accent,
) -> adw::ActionRow {
    let home = std::env::var("HOME").ok();
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(display_name))
        .subtitle(glib::markup_escape_text(&abbreviate_home(
            path,
            home.as_deref(),
        )))
        .activatable(true)
        .build();

    // A colour bar down the leading edge: several projects are often checkouts
    // of the same tree, where name and path look alike at a glance.
    //
    // An explicit height, because a prefix widget in an AdwActionRow is
    // centred rather than filled, so `valign(Fill)` leaves it zero-height.
    let bar = gtk::Box::builder()
        .width_request(4)
        .height_request(28)
        .valign(gtk::Align::Center)
        .css_classes([accent_css_class(accent), "pig-accent-bar".into()])
        .build();

    // Both go in one prefix box rather than two `add_prefix` calls: successive
    // prefixes are prepended, which put the icon to the left of the bar. A
    // single container makes the order explicit.
    let prefix = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(10)
        .build();
    prefix.append(&bar);
    prefix.append(&gtk::Image::from_icon_name("folder-symbolic"));
    row.add_prefix(&prefix);
    row
}

/// What the sidebar needs to draw one project row.
#[derive(Debug, Clone)]
pub struct ProjectRow {
    pub name: String,
    pub path: String,
    pub accent: pi_client::project::Accent,
}

/// A grid of colour swatches, with the current one marked.
fn accent_popover<F>(
    current: pi_client::project::Accent,
    index: usize,
    on_accent: F,
) -> gtk::Popover
where
    F: Fn(usize, pi_client::project::Accent) + Clone + 'static,
{
    let popover = gtk::Popover::new();
    let grid = gtk::Grid::builder()
        .row_spacing(6)
        .column_spacing(6)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(10)
        .margin_end(10)
        .build();

    for (position, accent) in pi_client::project::Accent::ALL.iter().enumerate() {
        let swatch = gtk::Box::builder()
            .width_request(24)
            .height_request(24)
            .css_classes([accent_css_class(*accent)])
            .build();

        let button = gtk::Button::builder()
            .child(&swatch)
            .tooltip_text(accent.label())
            .css_classes(if *accent == current {
                vec!["flat", "suggested-action"]
            } else {
                vec!["flat"]
            })
            .build();

        let handler = on_accent.clone();
        let accent = *accent;
        let popover_ref = popover.clone();
        button.connect_clicked(move |_| {
            handler(index, accent);
            popover_ref.popdown();
        });

        // Five per row: at three the enlarged palette was a tall narrow
        // column that overflowed the popover rather than a grid to scan.
        grid.attach(
            &button,
            (position % ACCENT_COLUMNS) as i32,
            (position / ACCENT_COLUMNS) as i32,
            1,
            1,
        );
    }

    popover.set_child(Some(&grid));
    popover
}

/// How far the accent bar is pulled back toward the sidebar's leading edge.
///
/// A sidebar row in a `navigation-sidebar` list plus AdwActionRow's own prefix
/// padding puts the bar ~26px in; this negative pull leaves it at bar_x=12
/// (verify with `PIG_SELFTEST=1`'s `accent bar=` line). Named rather than
/// inlined so the two margins that depend on it stay in step.
const ROW_PADDING: i32 = 14;

/// Swatches per row in the accent picker.
const ACCENT_COLUMNS: usize = 5;

/// CSS class name for an accent, matching the provider installed at startup.
pub fn accent_css_class(accent: pi_client::project::Accent) -> String {
    format!("pig-accent-{}", accent.as_str())
}

/// Install the accent colours as a stylesheet.
///
/// Generated from the palette rather than written by hand, so a new accent
/// cannot be added without its colour appearing here too.
/// Make the app icon findable when running from a source checkout.
///
/// GTK resolves `icon_name` through the icon theme, which only knows about
/// installed files. A packaged PiG is fine; `cargo run` would otherwise show a
/// generic icon, so the repository's `data/icons` is added as a search path
/// when it is there. Harmless when it is not.
pub fn install_icon_path(display: &gtk::gdk::Display) {
    let theme = gtk::IconTheme::for_display(display);
    for dir in [
        // Running from the workspace root, the usual case for `cargo run`.
        std::path::PathBuf::from("data/icons"),
        // Next to the binary, for a build run from elsewhere.
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("../../../data/icons")))
            .unwrap_or_default(),
    ] {
        if dir.join(format!("{}.svg", crate::APP_ID)).is_file() {
            tracing::debug!(path = %dir.display(), "using the icon from the source tree");
            theme.add_search_path(dir);
            return;
        }
    }
}

pub fn install_accent_styles(display: &gtk::gdk::Display) {
    use std::fmt::Write as _;

    let mut css = String::new();
    for accent in pi_client::project::Accent::ALL {
        let _ = writeln!(
            css,
            ".pig-accent-{} {{ background: {}; border-radius: 3px; }}",
            accent.as_str(),
            accent.hex()
        );
    }

    // The bar should sit close to the sidebar's leading edge, but a row in
    // a `navigation-sidebar` list carries its own horizontal padding and
    // AdwActionRow adds more around the prefix, which left the bar ~26px in.
    //
    // A negative leading margin pulls it back out. The matching positive
    // trailing margin is what keeps it 4px wide: a negative margin on its own
    // stretches the box across the reclaimed space rather than moving it,
    // which measured 25px instead of 4. Only the bar is affected; the rest of
    // the row keeps its padding.
    let _ = writeln!(
        css,
        ".pig-accent-bar {{ margin-left: -{ROW_PADDING}px; margin-right: {ROW_PADDING}px; }}"
    );

    // The swatch in the chat page's header needs no such pull: it sits in a
    // centred title box, not in a padded list row.
    let _ = writeln!(css, ".pig-accent-swatch {{ border-radius: 2px; }}");

    // The composer's text area, distinguished from the controls row beneath
    // it: at the same flat background the two read as one block of chrome,
    // and users aimed at the wrong one.
    css.push_str(
        ".pig-composer-input { \
           background: alpha(currentColor, 0.04); \
           border-radius: 12px; \
           margin: 6px; \
         }\n\
         .pig-composer-input:focus-within { \
           background: alpha(currentColor, 0.07); \
         }\n",
    );

    // A staged image's thumbnail. Rounded and clipped so it reads as part
    // of the chip rather than a picture dropped on top of one.
    css.push_str(
        ".pig-thumbnail { \
           border-radius: 6px; \
           overflow: hidden; \
         }\n",
    );

    let provider = gtk::CssProvider::new();
    provider.load_from_string(&css);
    gtk::style_context_add_provider_for_display(
        display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

/// A sidebar row for one chat (session) inside a project.
impl MainWindow {
    /// Every action the primary menu names, for the self-test.
    pub fn menu_action_names(&self) -> Vec<String> {
        fn walk(model: &gtk::gio::MenuModel, out: &mut Vec<String>) {
            use gtk::prelude::*;
            for index in 0..model.n_items() {
                if let Some(action) = model
                    .item_attribute_value(index, "action", None)
                    .and_then(|v| v.str().map(str::to_string))
                {
                    out.push(action);
                }
                // Sections and submenus both hold items of their own, and a
                // dead entry inside one is no less dead.
                for link in [gtk::gio::MENU_LINK_SECTION, gtk::gio::MENU_LINK_SUBMENU] {
                    if let Some(child) = model.item_link(index, link) {
                        walk(&child, out);
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(self.primary_menu.upcast_ref(), &mut out);
        out
    }

    /// How many sections the primary menu is divided into, for the self-test.
    pub fn menu_section_count(&self) -> i32 {
        use gtk::prelude::*;
        self.primary_menu.n_items()
    }
}

/// The menu on a chat row.
///
/// Rename and Archive work on any chat, because they are PiG's own
/// bookkeeping. Fork, Duplicate and Export are **only** offered on the chat
/// the project's child is currently on: all three act on the child's active
/// session, so on another row they would silently operate on the wrong
/// conversation. Opening the row's chat first and then acting would be the
/// alternative, and it is rejected — switching a chat ends any run in
/// progress, which is far too much to do behind a menu item.
///
/// Archive sits in its own section: it is the one that removes the row.
fn chat_row_menu(is_open: bool) -> gtk::gio::Menu {
    let menu = gtk::gio::Menu::new();

    let section = gtk::gio::Menu::new();
    section.append(Some("Rename\u{2026}"), Some("chat.rename"));
    if is_open {
        section.append(Some("Fork\u{2026}"), Some("app.fork-chat"));
        section.append(Some("Duplicate"), Some("app.clone-chat"));
        section.append(Some("Export\u{2026}"), Some("app.export-chat"));
    }
    menu.append_section(None, &section);

    let section = gtk::gio::Menu::new();
    section.append(Some("Archive"), Some("chat.archive"));
    menu.append_section(None, &section);

    menu
}

pub fn chat_row(title: &str, subtitle: &str) -> adw::ActionRow {
    adw::ActionRow::builder()
        .title(glib::markup_escape_text(title))
        .subtitle(glib::markup_escape_text(subtitle))
        .activatable(true)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_under_home_is_abbreviated() {
        assert_eq!(
            abbreviate_home("/home/radim/dev/PiG", Some("/home/radim")),
            "~/dev/PiG"
        );
    }

    #[test]
    fn home_itself_is_just_a_tilde() {
        assert_eq!(abbreviate_home("/home/radim", Some("/home/radim")), "~");
        // A trailing slash on HOME is legal and must not leave "~/".
        assert_eq!(abbreviate_home("/home/radim", Some("/home/radim/")), "~");
    }

    #[test]
    fn only_a_whole_component_matches() {
        // "/home/radimir" starts with "/home/radim" but is a different user.
        assert_eq!(
            abbreviate_home("/home/radimir/dev", Some("/home/radim")),
            "/home/radimir/dev"
        );
    }

    #[test]
    fn a_path_outside_home_is_left_alone() {
        assert_eq!(
            abbreviate_home("/srv/work/thing", Some("/home/radim")),
            "/srv/work/thing"
        );
    }

    #[test]
    fn no_home_means_no_abbreviation() {
        // An unset or empty HOME must not turn an absolute path into "~…".
        assert_eq!(abbreviate_home("/home/radim/x", None), "/home/radim/x");
        assert_eq!(abbreviate_home("/home/radim/x", Some("")), "/home/radim/x");
    }
}
