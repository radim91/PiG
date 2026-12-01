//! The project-trust dialog.
//!
//! Shown by PiG *before* spawning a child, because the `project_trust` hook
//! fires inside the child with `hasUI: false` and RPC mode cannot show the
//! built-in prompt (see `pi_client::project::trust`).

use adw::prelude::*;
use gtk::glib;

use pi_client::project::trust::{ProtectedResources, TrustDecision};

const RESPONSE_TRUST: &str = "trust";
const RESPONSE_DENY: &str = "deny";

/// Ask whether to load a project's own `.pi` resources.
///
/// `respond` is called exactly once with the decision and whether to remember
/// it. Dismissing the dialog denies: declining to answer must not grant a
/// project permission to load executable content.
pub fn present<F>(
    parent: &impl IsA<gtk::Widget>,
    project_name: &str,
    project_path: &std::path::Path,
    resources: &ProtectedResources,
    respond: F,
) -> adw::AlertDialog
where
    F: Fn(TrustDecision, bool) + 'static,
{
    let dialog = adw::AlertDialog::new(
        Some("Trust this project?"),
        Some(&format!(
            "{project_name} supplies its own Pi configuration. Loading it runs \
             code and instructions from the folder."
        )),
    );

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .build();

    body.append(
        &gtk::Label::builder()
            .label(glib::markup_escape_text(&project_path.to_string_lossy()))
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .css_classes(["monospace", "caption", "dim-label"])
            .build(),
    );

    // Name exactly what would load, so the decision is informed rather than a
    // blanket yes/no about an opaque folder.
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    for found in &resources.found {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(found))
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("text-x-generic-symbolic"));
        list.append(&row);
    }
    body.append(&list);

    let remember = gtk::CheckButton::builder()
        .label("Remember this decision")
        .active(true)
        .build();
    body.append(&remember);

    dialog.set_extra_child(Some(&body));

    dialog.add_response(RESPONSE_DENY, "_Don't Load");
    dialog.add_response(RESPONSE_TRUST, "_Trust Project");
    dialog.set_response_appearance(RESPONSE_TRUST, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(RESPONSE_DENY));
    // Escape and closing both deny: not answering is not consent.
    dialog.set_close_response(RESPONSE_DENY);

    let responded = std::cell::Cell::new(false);
    dialog.connect_response(None, move |dialog, response| {
        if responded.replace(true) {
            return;
        }
        let decision = if response == RESPONSE_TRUST {
            TrustDecision::Trust
        } else {
            TrustDecision::Deny
        };
        respond(decision, remember.is_active());
        dialog.set_visible(false);
    });

    dialog.present(Some(parent));
    dialog
}
