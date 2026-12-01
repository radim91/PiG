//! The chat-rename dialog.
//!
//! A chat with no explicit name is titled by its first user message, which goes
//! stale as a conversation moves on. `set_session_name` fixes that; Pi persists
//! the name as a `session_info` entry, so it shows in the Pi TUI too.

use adw::prelude::*;

use pi_client::session::{validate_session_name, MAX_SESSION_NAME_CHARS};

const RESPONSE_RENAME: &str = "rename";

/// Ask for a new chat name.
///
/// `respond` is called only with a name that already passed validation, so the
/// caller never has to handle Pi's `"Session name cannot be empty"` rejection.
pub fn present<F>(
    parent: &impl IsA<gtk::Widget>,
    current_title: &str,
    respond: F,
) -> adw::AlertDialog
where
    F: Fn(String) + 'static,
{
    let dialog = adw::AlertDialog::new(Some("Rename chat"), None::<&str>);

    let entry = adw::EntryRow::builder().title("Name").build();
    entry.set_text(current_title);
    entry.set_activates_default(true);

    let error = gtk::Label::builder()
        .xalign(0.0)
        .visible(false)
        .wrap(true)
        .css_classes(["error", "caption"])
        .build();

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.append(&entry);

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .build();
    body.append(&list);
    body.append(&error);
    dialog.set_extra_child(Some(&body));

    dialog.add_response("cancel", "_Cancel");
    dialog.add_response(RESPONSE_RENAME, "_Rename");
    dialog.set_response_appearance(RESPONSE_RENAME, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(RESPONSE_RENAME));
    dialog.set_close_response("cancel");

    // Validate as the user types, so Rename is never offered for a name Pi
    // would reject.
    {
        let dialog = dialog.clone();
        let error = error.clone();
        let update = move |entry: &adw::EntryRow| match validate_session_name(&entry.text()) {
            Ok(_) => {
                entry.remove_css_class("error");
                error.set_visible(false);
                dialog.set_response_enabled(RESPONSE_RENAME, true);
            }
            Err(e) => {
                entry.add_css_class("error");
                error.set_text(&e.to_string());
                error.set_visible(true);
                dialog.set_response_enabled(RESPONSE_RENAME, false);
            }
        };
        update(&entry);
        entry.connect_changed(move |entry| update(entry));
    }

    let responded = std::cell::Cell::new(false);
    let entry_ref = entry.clone();
    dialog.connect_response(None, move |dialog, response| {
        if response != RESPONSE_RENAME || responded.replace(true) {
            return;
        }
        // Validated again rather than trusting the button state: a response can
        // be emitted directly, and an invalid name must never reach Pi.
        if let Ok(name) = validate_session_name(&entry_ref.text()) {
            respond(name);
        }
        dialog.set_visible(false);
    });

    // Kept on the dialog so a caller can reach the entry without threading a
    // second value through; used by the self-test driver.
    unsafe { dialog.set_data(ENTRY_KEY, entry.clone()) };

    dialog.present(Some(parent));
    entry.grab_focus();
    dialog
}

const ENTRY_KEY: &str = "pig-rename-entry";

/// Type into a rename dialog's entry, as a user would.
pub fn set_text(dialog: &adw::AlertDialog, text: &str) {
    let entry = unsafe { dialog.data::<adw::EntryRow>(ENTRY_KEY) };
    if let Some(entry) = entry {
        unsafe { entry.as_ref() }.set_text(text);
    }
}

/// A hint for the entry, naming the limit PiG enforces.
pub fn length_hint() -> String {
    format!("Up to {MAX_SESSION_NAME_CHARS} characters")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_names_the_enforced_limit() {
        assert!(length_hint().contains(&MAX_SESSION_NAME_CHARS.to_string()));
    }

    #[test]
    fn the_dialog_only_accepts_names_pi_would_accept() {
        // The dialog's gate is exactly the shared validator, so anything it
        // lets through is something set_session_name will accept.
        assert!(validate_session_name("  Valid  ").is_ok());
        assert!(validate_session_name("   ").is_err());
        assert!(validate_session_name(&"x".repeat(MAX_SESSION_NAME_CHARS + 1)).is_err());
    }
}
