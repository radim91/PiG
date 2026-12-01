//! The fork-point picker.
//!
//! Forking rewinds to just *before* a chosen user message and continues in a
//! new session, so this lists the messages the chat can be rewound to. The text
//! of the chosen one comes back in the `fork` response and is restored to the
//! composer, ready to edit and resend.

use adw::prelude::*;
use gtk::glib;

use crate::branching::ForkPoint;

/// Show the fork points. `on_pick` receives the chosen entry id.
pub fn present<F>(parent: &impl IsA<gtk::Widget>, points: &[ForkPoint], on_pick: F) -> adw::Dialog
where
    F: Fn(String) + Clone + 'static,
{
    let dialog = adw::Dialog::builder()
        .title("Fork chat")
        .content_width(560)
        .content_height(480)
        .build();

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();

    if points.is_empty() {
        body.append(
            &adw::StatusPage::builder()
                .icon_name("edit-undo-symbolic")
                .title("Nothing to Fork From")
                .description("Send a message first; forking rewinds to one of your messages.")
                .build(),
        );
    } else {
        body.append(
            &gtk::Label::builder()
                .label(
                    "Forking rewinds to just before the message you pick and \
                     continues in a new chat. This chat is left unchanged.",
                )
                .xalign(0.0)
                .wrap(true)
                .css_classes(["dim-label", "caption"])
                .build(),
        );

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();

        for point in points {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&point.label()))
                .activatable(true)
                .build();
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));

            let handler = on_pick.clone();
            let entry_id = point.entry_id.clone();
            let dialog_ref = dialog.clone();
            row.connect_activated(move |_| {
                handler(entry_id.clone());
                dialog_ref.close();
            });
            list.append(&row);
        }
        body.append(&list);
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
    dialog
}
