//! The MCP servers dialog.
//!
//! Read-mostly by necessity: enabling, disabling and exposure changes are
//! TUI-only (see `docs/mcp-feasibility.md`), so this lists configured servers
//! with whatever live state is known and offers only the actions RPC exposes —
//! Reconnect, Sign in, Sign out.

use adw::prelude::*;
use gtk::glib;

use pi_client::project::mcp::{ConfigScope, McpServer, ServerState};

/// What the user asked PiG to do with a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpAction {
    Reconnect(String),
    Login(String),
    Logout(String),
}

impl McpAction {
    /// The `/mcp` subcommand this maps to. These three are the only verbs
    /// reachable outside the TUI.
    pub fn command(&self) -> String {
        match self {
            McpAction::Reconnect(name) => format!("/mcp reconnect {name}"),
            McpAction::Login(name) => format!("/mcp login {name}"),
            McpAction::Logout(name) => format!("/mcp logout {name}"),
        }
    }
}

/// Show the dialog. `on_action` fires for each button press.
pub fn present<F>(parent: &impl IsA<gtk::Widget>, servers: &[McpServer], on_action: F)
where
    F: Fn(McpAction) + Clone + 'static,
{
    let dialog = adw::Dialog::builder()
        .title("MCP Servers")
        .content_width(560)
        .content_height(520)
        .build();

    let list = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();

    if servers.is_empty() {
        list.append(
            &adw::StatusPage::builder()
                .icon_name("network-server-symbolic")
                .title("No MCP Servers")
                .description("Add servers with `pi mcp add`, or edit ~/.pi/agent/mcp.json.")
                .build(),
        );
    } else {
        // Servers needing attention first, matching what `/mcp` itself does.
        let mut ordered: Vec<&McpServer> = servers.iter().collect();
        ordered.sort_by_key(|s| (!s.state.needs_attention(), s.name.clone()));

        let group = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        for server in ordered {
            group.append(&server_row(server, on_action.clone()));
        }
        list.append(&group);

        list.append(
            &gtk::Label::builder()
                .label(
                    "Enabling, disabling and exposure are only available in \
                     Pi's terminal UI (`/mcp`).",
                )
                .xalign(0.0)
                .wrap(true)
                .css_classes(["dim-label", "caption"])
                .build(),
        );
    }

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();

    let toolbar = adw::ToolbarView::builder().content(&scroller).build();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(parent));
}

fn server_row<F>(server: &McpServer, on_action: F) -> adw::ExpanderRow
where
    F: Fn(McpAction) + Clone + 'static,
{
    let row = adw::ExpanderRow::builder()
        .title(glib::markup_escape_text(&server.name))
        .subtitle(glib::markup_escape_text(&subtitle(server)))
        .build();

    row.add_prefix(&gtk::Image::from_icon_name(state_icon(&server.state)));

    // Transport and scope, for identifying which entry this is.
    let detail = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .build();

    detail.append(
        &gtk::Label::builder()
            .label(glib::markup_escape_text(&server.config.transport()))
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .css_classes(["monospace", "caption"])
            .build(),
    );

    if let Some(description) = &server.config.description {
        detail.append(
            &gtk::Label::builder()
                .label(glib::markup_escape_text(description))
                .xalign(0.0)
                .wrap(true)
                .css_classes(["caption", "dim-label"])
                .build(),
        );
    }

    if let ServerState::Failed { error } = &server.state {
        if !error.is_empty() {
            detail.append(
                &gtk::Label::builder()
                    .label(glib::markup_escape_text(error))
                    .xalign(0.0)
                    .wrap(true)
                    .wrap_mode(gtk::pango::WrapMode::WordChar)
                    .selectable(true)
                    .css_classes(["monospace", "caption", "error"])
                    .build(),
            );
        }
    }

    // Only the actions RPC actually exposes.
    if server.state.is_reconnectable() {
        let actions = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .halign(gtk::Align::Start)
            .build();

        let name = server.name.clone();
        let reconnect = gtk::Button::with_label("Reconnect");
        let handler = on_action.clone();
        reconnect.connect_clicked(move |_| handler(McpAction::Reconnect(name.clone())));
        actions.append(&reconnect);

        // Sign-in only applies to HTTP servers using OAuth.
        if server.config.url.is_some() {
            let name = server.name.clone();
            let login = gtk::Button::with_label("Sign in");
            let handler = on_action.clone();
            login.connect_clicked(move |_| handler(McpAction::Login(name.clone())));
            actions.append(&login);

            let name = server.name.clone();
            let logout = gtk::Button::with_label("Sign out");
            let handler = on_action.clone();
            logout.connect_clicked(move |_| handler(McpAction::Logout(name.clone())));
            actions.append(&logout);
        }

        detail.append(&actions);
    }

    row.add_row(&detail);
    row
}

fn subtitle(server: &McpServer) -> String {
    let scope = match server.scope {
        ConfigScope::User => "user",
        ConfigScope::Project => "project",
    };
    format!("{} · {scope}", server.state.label())
}

fn state_icon(state: &ServerState) -> &'static str {
    match state {
        ServerState::Connected { .. } => "emblem-ok-symbolic",
        ServerState::Failed { .. } => "dialog-error-symbolic",
        ServerState::NeedsAuth => "dialog-password-symbolic",
        ServerState::Disabled => "media-playback-pause-symbolic",
        ServerState::Unknown => "dialog-question-symbolic",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_map_to_the_three_reachable_verbs() {
        assert_eq!(
            McpAction::Reconnect("docs".into()).command(),
            "/mcp reconnect docs"
        );
        assert_eq!(McpAction::Login("docs".into()).command(), "/mcp login docs");
        assert_eq!(
            McpAction::Logout("docs".into()).command(),
            "/mcp logout docs"
        );
    }
}
