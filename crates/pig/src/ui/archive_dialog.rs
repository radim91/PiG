//! The archived-chats dialog.
//!
//! Archiving is PiG's answer to a cluttered chat list. Pi exposes no delete
//! command over RPC, and PiG must never write to `~/.pi/agent/sessions/`, so an
//! archived chat is hidden rather than removed: the session file is untouched
//! and still appears in the Pi TUI. This dialog is how it comes back.

use adw::prelude::*;
use gtk::glib;

use crate::chat_list::ChatEntry;

/// Show the archived chats. `on_restore` receives the index of one to unhide.
pub fn present<F>(parent: &impl IsA<gtk::Widget>, archived: &[ChatEntry], on_restore: F)
where
    F: Fn(usize) + Clone + 'static,
{
    let dialog = adw::Dialog::builder()
        .title("Archived Chats")
        .content_width(520)
        .content_height(460)
        .build();

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();

    if archived.is_empty() {
        body.append(
            &adw::StatusPage::builder()
                .icon_name("view-conceal-symbolic")
                .title("No Archived Chats")
                .description("Archived chats are hidden from the sidebar but never deleted.")
                .build(),
        );
    } else {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();

        for (index, entry) in archived.iter().enumerate() {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&entry.title))
                .subtitle(glib::markup_escape_text(&entry.subtitle))
                .build();

            let restore = gtk::Button::builder()
                .icon_name("view-reveal-symbolic")
                .tooltip_text("Restore chat")
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build();
            let handler = on_restore.clone();
            let dialog_ref = dialog.clone();
            restore.connect_clicked(move |_| {
                handler(index);
                // The list is rebuilt by the caller, so close rather than show
                // a stale row.
                dialog_ref.close();
            });
            row.add_suffix(&restore);
            list.append(&row);
        }
        body.append(&list);

        body.append(
            &gtk::Label::builder()
                .label(
                    "Archiving only hides a chat from PiG. Its session file is \
                     untouched and still available in Pi's terminal UI.",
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
        .child(&body)
        .build();

    let toolbar = adw::ToolbarView::builder().content(&scroller).build();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(parent));
}
