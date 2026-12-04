//! The git section of the details panel.
//!
//! Only presentation and intent: every decision about what is safe to do
//! lives in `git_actions.rs`, which is testable without a display.

use adw::prelude::*;
use pi_client::git::status::{Change, Status};

/// What the panel is showing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GitUi {
    /// The project is not in a repository.
    #[default]
    NotARepository,
    /// A repository, with its current state.
    Repo(Box<Status>),
    /// A git command failed.
    Failed(String),
    /// A command is running; controls are disabled meanwhile.
    Busy(String),
}

/// Something the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitAction {
    Stage(String),
    Unstage(String),
    StageAll,
    Commit(String),
    Fetch,
    Pull,
    Push,
}

/// Build the git section, or `None` when there is nothing to show.
pub fn section(
    state: &GitUi,
    on_action: impl Fn(GitAction) + 'static + Clone,
) -> Option<gtk::Widget> {
    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .build();

    let status = match state {
        // Silent rather than an empty section: most of a user's directories
        // are not repositories, and a permanent "no git here" is noise.
        GitUi::NotARepository => return None,

        GitUi::Failed(message) => {
            body.append(&caption(message, &["error"]));
            return Some(crate::ui::window::details_section("Git", body.upcast()));
        }

        GitUi::Busy(what) => {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .build();
            let spinner = adw::Spinner::new();
            spinner.set_size_request(16, 16);
            row.append(&spinner);
            row.append(&caption(what, &["dim-label"]));
            body.append(&row);
            return Some(crate::ui::window::details_section("Git", body.upcast()));
        }

        GitUi::Repo(status) => status,
    };

    body.append(&branch_row(status, on_action.clone()));

    if status.is_clean() {
        body.append(&caption("No local changes.", &["dim-label"]));
        return Some(crate::ui::window::details_section("Git", body.upcast()));
    }

    body.append(&changes_button(status, on_action.clone()));
    body.append(&commit_box(status, on_action));

    Some(crate::ui::window::details_section("Git", body.upcast()))
}

fn branch_row(status: &Status, on_action: impl Fn(GitAction) + 'static + Clone) -> gtk::Widget {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .build();

    let name = status.branch.name.as_deref().unwrap_or("detached HEAD");
    let label = gtk::Label::builder()
        .label(name)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .css_classes(["heading"])
        .build();
    row.append(&label);

    // Ahead/behind beside the branch, where the push and pull buttons are:
    // the counts are the reason to press either.
    let tracking = crate::git_actions::tracking_label(status);
    if !tracking.is_empty() {
        row.append(&caption(&tracking, &["dim-label", "numeric"]));
    }

    for (icon, tooltip, action) in [
        ("folder-download-symbolic", "Fetch", GitAction::Fetch),
        ("go-down-symbolic", "Pull (rebase)", GitAction::Pull),
        ("go-up-symbolic", "Push", GitAction::Push),
    ] {
        let button = gtk::Button::builder()
            .icon_name(icon)
            .tooltip_text(tooltip)
            .css_classes(["flat", "circular"])
            .build();
        // A detached HEAD has nothing to push, and git would refuse anyway —
        // better to say so by disabling than to offer a button that errors.
        button.set_sensitive(crate::git_actions::is_enabled(&action, status));
        let handler = on_action.clone();
        let action = action.clone();
        button.connect_clicked(move |_| handler(action.clone()));
        row.append(&button);
    }

    row.upcast()
}

/// A button summarising the changes, opening the list in a popover.
///
/// The list is not inline: it is as long as the working tree is dirty, and
/// the panel is a fixed-width sidebar shared with usage, MCP and the bridge.
/// A hundred changed files would push everything else off the screen, while
/// the number alone answers the question most of the time.
fn changes_button(status: &Status, on_action: impl Fn(GitAction) + 'static + Clone) -> gtk::Widget {
    let staged = status.staged_count();
    let total = status.entries.len();

    let label = gtk::Label::builder()
        .label(crate::git_actions::changes_summary(total, staged))
        .xalign(0.0)
        .hexpand(true)
        .build();

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .build();
    content.append(&label);
    content.append(&gtk::Image::from_icon_name("pan-down-symbolic"));

    let button = gtk::MenuButton::builder().child(&content).build();

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(420)
        .propagate_natural_height(true)
        .width_request(420)
        .child(&file_list(status, on_action))
        .build();

    let popover = gtk::Popover::builder().child(&scroller).build();
    // Wider than the sidebar it hangs off: paths are long, and the point of
    // moving the list out of the panel was to stop ellipsising them.
    button.set_popover(Some(&popover));

    button.upcast()
}

fn file_list(status: &Status, on_action: impl Fn(GitAction) + 'static + Clone) -> gtk::Widget {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();

    for entry in &status.entries {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&entry.path))
            .subtitle(crate::git_actions::describe(entry))
            .build();

        // The status letter as a prefix, in the same place for every row, so
        // the column can be read down rather than hunted for.
        let badge = gtk::Label::builder()
            .label(entry.primary().badge().to_string())
            .width_chars(1)
            .css_classes(["monospace", badge_class(entry.primary())])
            .build();
        row.add_prefix(&badge);

        let toggle = gtk::Button::builder()
            .icon_name(if entry.is_staged() {
                "list-remove-symbolic"
            } else {
                "list-add-symbolic"
            })
            .tooltip_text(if entry.is_staged() {
                "Unstage"
            } else {
                "Stage"
            })
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();

        let handler = on_action.clone();
        let path = entry.path.clone();
        let staged = entry.is_staged();
        toggle.connect_clicked(move |_| {
            handler(if staged {
                GitAction::Unstage(path.clone())
            } else {
                GitAction::Stage(path.clone())
            })
        });
        row.add_suffix(&toggle);
        list.append(&row);
    }

    list.upcast()
}

fn commit_box(status: &Status, on_action: impl Fn(GitAction) + 'static + Clone) -> gtk::Widget {
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();

    let message = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .accepts_tab(false)
        .top_margin(6)
        .bottom_margin(6)
        .left_margin(8)
        .right_margin(8)
        .build();

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(64)
        .max_content_height(160)
        .propagate_natural_height(true)
        .child(&message)
        .css_classes(["card"])
        .build();
    container.append(&scroller);

    let buttons = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .halign(gtk::Align::End)
        .build();

    let stage_all = gtk::Button::builder().label("Stage all").build();
    stage_all.set_sensitive(crate::git_actions::is_enabled(&GitAction::StageAll, status));
    {
        let handler = on_action.clone();
        stage_all.connect_clicked(move |_| handler(GitAction::StageAll));
    }
    buttons.append(&stage_all);

    let commit = gtk::Button::builder()
        .label("Commit")
        .css_classes(["suggested-action"])
        .build();

    // Enabled only once there is something to commit *and* something to say.
    // git would refuse either way; refusing here says why without a round
    // trip that reads as a failure.
    let refresh_commit = {
        let commit = commit.clone();
        let message = message.clone();
        let staged = status.staged_count();
        let conflicts = status.has_conflicts();
        move || {
            let buffer = message.buffer();
            let (start, end) = buffer.bounds();
            let text = buffer.text(&start, &end, false);
            commit.set_sensitive(crate::git_actions::can_commit(
                staged,
                conflicts,
                text.trim(),
            ));
            commit.set_tooltip_text(crate::git_actions::commit_blocker(
                staged,
                conflicts,
                text.trim(),
            ));
        }
    };
    refresh_commit();
    message.buffer().connect_changed({
        let refresh = refresh_commit.clone();
        move |_| refresh()
    });

    {
        let handler = on_action.clone();
        let message = message.clone();
        commit.connect_clicked(move |_| {
            let buffer = message.buffer();
            let (start, end) = buffer.bounds();
            let text = buffer.text(&start, &end, false).to_string();
            handler(GitAction::Commit(text));
            // Cleared here rather than on the response: the commit either
            // happens or reports why, and a message left behind after a
            // successful commit is the next commit's accidental text.
            buffer.set_text("");
        });
    }
    buttons.append(&commit);

    container.append(&buttons);
    container.upcast()
}

fn badge_class(change: Change) -> &'static str {
    match change {
        Change::Added | Change::Untracked => "success",
        Change::Deleted | Change::Conflicted => "error",
        Change::Modified | Change::Renamed => "accent",
        Change::Other(_) => "dim-label",
    }
}

fn caption(text: &str, classes: &[&str]) -> gtk::Widget {
    let mut css: Vec<&str> = classes.to_vec();
    css.push("caption");
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .selectable(true)
        .css_classes(css)
        .build()
        .upcast()
}

use gtk::glib;
