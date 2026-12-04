//! Consent before exposing the bridge to the network.
//!
//! Running the bridge on loopback needs no dialog: nothing outside this
//! machine can reach it. Binding it to the network is what this asks about,
//! because that decides who can read the transcript.

use adw::prelude::*;

/// Ask whether the bridge may listen on the local network.
///
/// `f` is called only on an explicit yes. Dismissing — with Escape, or by
/// clicking away — declines, because declining to answer must never widen
/// what is exposed.
pub fn confirm_network_access(parent: &impl IsA<gtk::Widget>, f: impl Fn() + 'static) {
    let dialog = adw::AlertDialog::builder()
        .heading("Allow access over the local network?")
        .body(
            "Anyone on this network who has the link will be able to read this \
             conversation, including any file contents the agent prints.\n\n\
             The connection is not encrypted. Do not do this on public Wi-Fi.\n\n\
             The phone can only watch: it cannot send messages or run commands.",
        )
        .build();

    dialog.add_response("cancel", "Cancel");
    dialog.add_response("allow", "Allow");
    // Marked destructive rather than suggested: the styling should say this
    // widens exposure, not recommend it.
    dialog.set_response_appearance("allow", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");

    dialog.connect_response(None, move |_, response| {
        if response == "allow" {
            f();
        }
    });

    dialog.present(Some(parent));
}
