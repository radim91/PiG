//! The About dialog, and the one place the `pi` version is reported.
//!
//! The version check used to raise a toast at startup. That is the wrong
//! place for it twice over: it fires on every launch whether or not anything
//! is wrong with the run about to happen, and a toast is gone in seconds,
//! which is exactly when it is not yet needed. What a user wants is to be
//! able to *look it up* at the moment chats start behaving oddly — and the
//! place anyone looks for "what am I running" is About.

use adw::prelude::*;

use pi_client::project::version::{Support, TESTED};

/// Author shown in the dialog and in the AppStream metadata.
///
/// The handle, not just the given name: "Radim" names nobody findable, and
/// the one thing a user who wants to report something or read the source
/// needs is the account the repository lives under.
const DEVELOPER: &str = "Radim (radim91)";

/// Build and present the About dialog.
///
/// `support` is `None` while the check is still in flight — it runs a process,
/// so a dialog opened in the first moments after launch has to say "checking"
/// rather than claim pi is missing.
pub fn present(parent: &impl IsA<gtk::Widget>, support: Option<&Support>) {
    let about = adw::AboutDialog::builder()
        .application_name("PiG")
        .application_icon(crate::APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .developer_name(DEVELOPER)
        .developers(vec![format!("{DEVELOPER} https://github.com/radim91")])
        .copyright("© 2026 Radim (radim91)")
        .license_type(gtk::License::Gpl30)
        .website("https://github.com/radim91/PiG")
        .issue_url("https://github.com/radim91/PiG/issues")
        .comments(comments(support))
        .build();

    // Not `add_other_app`: that row means "another application by the same
    // developer", renders with a launch arrow, and would offer to start
    // something. Pi is a dependency the user installed, and which one is
    // present is a property of their machine rather than of this build —
    // so it is stated, not offered.
    about.set_debug_info(&debug_info(support));
    about.set_debug_info_filename("pig-debug-info.txt");

    about.present(Some(parent));
}

/// What the dialog's Details page says.
///
/// A version worth warning about goes **first**. Everything else there is
/// background a reader can take or leave; this is the line someone came
/// looking for, and burying it under a paragraph of description is how a
/// warning ends up unread for the second time.
pub fn comments(support: Option<&Support>) -> String {
    const DESCRIPTION: &str = "A native GNOME front end for the Pi coding agent. \
         PiG drives real pi processes and renders real Pi sessions, so chats \
         started in the Pi terminal UI appear here and stay resumable in both \
         directions.";

    let agent = format!("{}\n{}", agent_line(support), agent_detail(support));
    if support.is_some_and(Support::is_noteworthy) {
        format!("{agent}\n\n{DESCRIPTION}")
    } else {
        format!("{DESCRIPTION}\n\n{agent}")
    }
}

/// Headline for the agent row: what is installed, or that nothing is.
fn agent_line(support: Option<&Support>) -> String {
    match support {
        None => "Pi — checking…".to_string(),
        Some(Support::Tested) => format!("Pi {TESTED}"),
        Some(Support::Newer(v) | Support::Untested(v) | Support::TooOld(v)) => format!("Pi {v}"),
        Some(Support::Unknown(_)) => "Pi — not found".to_string(),
    }
}

/// The sentence underneath it.
///
/// A version that matches still says which one was tested: "it works" is not
/// the interesting part, "this is the one the behaviour was measured against"
/// is, and that is what makes the warning readable when it does appear.
pub fn agent_detail(support: Option<&Support>) -> String {
    match support {
        None => "Looking for the pi binary…".to_string(),
        Some(Support::Tested) => format!("Tested against pi {TESTED}."),
        Some(other) => other
            .message()
            .unwrap_or_else(|| format!("Tested against pi {TESTED}.")),
    }
}

/// Everything a bug report wants, in one copyable block.
fn debug_info(support: Option<&Support>) -> String {
    format!(
        "PiG {pig}\n\
         pi: {agent}\n\
         pi tested against: {TESTED}\n\
         flatpak: {flatpak}\n\
         GTK: {gtk_major}.{gtk_minor}.{gtk_micro}\n\
         libadwaita: {adw_major}.{adw_minor}.{adw_micro}",
        pig = env!("CARGO_PKG_VERSION"),
        agent = agent_detail(support),
        flatpak = pi_client::rpc::transport::in_flatpak_sandbox(),
        gtk_major = gtk::major_version(),
        gtk_minor = gtk::minor_version(),
        gtk_micro = gtk::micro_version(),
        adw_major = adw::major_version(),
        adw_minor = adw::minor_version(),
        adw_micro = adw::micro_version(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_client::project::version::Version;

    #[test]
    fn a_matching_version_still_names_the_tested_one() {
        // "Everything is fine" is not the useful part; knowing which release
        // the behaviour was measured against is, because that is what makes
        // the warning mean something when it does appear.
        let line = agent_detail(Some(&Support::Tested));
        assert!(line.contains(&TESTED.to_string()), "{line}");
    }

    #[test]
    fn a_mismatch_shows_the_warning_that_used_to_be_a_toast() {
        let newer = Support::Newer(Version::parse("9.9.9").unwrap());
        let line = agent_detail(Some(&newer));
        assert!(line.contains("9.9.9"), "{line}");
        assert!(line.contains(&TESTED.to_string()), "{line}");
    }

    #[test]
    fn a_check_still_running_says_so_rather_than_claiming_pi_is_missing() {
        // The check spawns a process; a dialog opened immediately after
        // launch must not report an absent binary just because nothing has
        // answered yet.
        let line = agent_detail(None);
        assert!(!line.contains("not found"), "{line}");
        assert!(agent_line(None).contains("checking"));
    }

    #[test]
    fn a_version_worth_warning_about_is_the_first_thing_on_the_page() {
        // The toast this replaced was at least impossible to miss. Putting
        // the warning under a paragraph of description would lose that twice
        // over.
        let newer = Support::Newer(Version::parse("9.9.9").unwrap());
        let text = comments(Some(&newer));
        assert!(text.starts_with("Pi 9.9.9"), "{text}");

        // Nothing wrong: the description leads, the version is a footnote.
        let fine = comments(Some(&Support::Tested));
        assert!(fine.starts_with("A native GNOME front end"), "{fine}");
        assert!(fine.contains(&TESTED.to_string()));
    }

    #[test]
    fn a_missing_binary_is_named_in_the_headline() {
        let missing = Support::Unknown("`pi` was not found".into());
        assert!(agent_line(Some(&missing)).contains("not found"));
        assert!(agent_detail(Some(&missing)).contains("not found"));
    }
}
