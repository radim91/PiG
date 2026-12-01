//! Native rendering of the bundled extension's permission dialogs.
//!
//! The protocol carries permission requests as a generic `select` whose title
//! is free text, so PiG parses that back into a [`PermissionRequest`] and shows
//! real tool/argument context instead of a raw encoded string.

use adw::prelude::*;
use gtk::glib;

use pi_client::project::{choice, PermissionRequest};

/// Show the permission dialog, invoking `respond` with the chosen option.
///
/// `respond` is always called exactly once: dismissing the dialog answers
/// `None`, which the caller must treat as a denial. Leaving it unanswered would
/// hang the agent, because the extension blocks on this reply.
///
/// Returns the dialog so a caller can drive it (the self-test activates a
/// response on it, exercising the real widget rather than bypassing it).
pub fn present<F>(
    parent: &impl IsA<gtk::Widget>,
    request: &PermissionRequest,
    respond: F,
) -> adw::AlertDialog
where
    F: Fn(Option<String>) + 'static,
{
    let dialog = adw::AlertDialog::new(Some("Allow this tool call?"), None::<&str>);

    dialog.set_extra_child(Some(&body(request)));

    // Order matters: the first response is the default, the last is the
    // "cancel" the dialog maps Escape to.
    dialog.add_response(choice::ALLOW_ONCE, "Allow _once");
    dialog.add_response(choice::ALLOW_SESSION, "Allow for _session");
    dialog.add_response(choice::ALLOW_PROJECT, "Allow for _project");
    dialog.add_response(choice::DENY, "_Deny");

    dialog.set_response_appearance(choice::ALLOW_ONCE, adw::ResponseAppearance::Suggested);
    dialog.set_response_appearance(choice::DENY, adw::ResponseAppearance::Destructive);

    // Escape and closing both land on Deny: refusing to answer is never
    // consent.
    dialog.set_default_response(Some(choice::ALLOW_ONCE));
    dialog.set_close_response(choice::DENY);

    let responded = std::cell::Cell::new(false);
    dialog.connect_response(None, move |dialog, response| {
        if responded.replace(true) {
            return;
        }
        let answer = (!response.is_empty()).then(|| response.to_string());
        respond(answer);
        dialog.set_visible(false);
    });

    dialog.present(Some(parent));
    dialog
}

/// Tool name, matched subject, and full arguments.
fn body(request: &PermissionRequest) -> gtk::Widget {
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .build();

    let heading = gtk::Label::builder()
        .label(glib::markup_escape_text(&request.tool_name))
        .xalign(0.0)
        .css_classes(["heading"])
        .build();
    container.append(&heading);

    if let Some(subject) = request.subject.as_deref().filter(|s| !s.is_empty()) {
        let label = gtk::Label::builder()
            .label(glib::markup_escape_text(subject))
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .css_classes(["monospace"])
            .build();
        container.append(&label);
    }

    // Full arguments, collapsed: the subject is usually enough, but the user
    // must be able to see exactly what was requested before approving it.
    let args = gtk::Label::builder()
        .label(glib::markup_escape_text(&request.pretty_input()))
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(true)
        .css_classes(["monospace", "caption", "dim-label"])
        .build();

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(220)
        .propagate_natural_height(true)
        .child(&args)
        .build();

    let expander = adw::ExpanderRow::builder().title("Arguments").build();
    let wrapper = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .build();
    wrapper.append(&scroller);
    expander.add_row(&wrapper);

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.append(&expander);
    container.append(&list);

    container.upcast()
}
