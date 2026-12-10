//! "Find in all chats" — which chat was it?
//!
//! Ctrl+F searches the chat on screen, which is the right tool once you know
//! which chat you want. This answers the question before that one, and that
//! question was unanswerable except by opening chats one at a time.
//!
//! A dialog rather than a panel: it is asked occasionally and answered by
//! leaving it, exactly like the usage statistics beside it in the menu.

use adw::prelude::*;
use gtk::glib;
use pi_client::session::find::FindReport;

/// One row the user can act on.
#[derive(Debug, Clone)]
pub struct Opened {
    pub path: std::path::PathBuf,
    /// What was searched for, so the chat can highlight it on arrival.
    ///
    /// Deliberately not the hit's message index: opening a result re-runs
    /// the transcript's own search, which already anchors the window,
    /// highlights every match and copes with only `VISIBLE_TURNS` being
    /// built. Two implementations of "go to that word" would be two things
    /// to keep in step, and the index is the one that would rot — a chat
    /// written to since the search would move it.
    pub query: String,
}

/// Build the dialog. `on_open` fires when a result is activated.
pub fn present(
    parent: &impl IsA<gtk::Widget>,
    query: &str,
    report: &FindReport,
    titles: impl Fn(&std::path::Path) -> String,
    on_open: impl Fn(Opened) + Clone + 'static,
) {
    let page = adw::PreferencesPage::new();

    let summary = adw::PreferencesGroup::builder()
        .title(headline(query, report))
        // Where it looked, so "nothing found" is an answer about the store
        // rather than a shrug.
        .description(searched_line(report))
        .build();
    page.add(&summary);

    for chat in &report.chats {
        let group = adw::PreferencesGroup::builder()
            .title(titles(&chat.path))
            .description(chat_line(chat.hits.len(), chat.total))
            .build();

        for hit in &chat.hits {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&hit.snippet))
                .subtitle(role_label(&hit.role))
                .activatable(true)
                .build();
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));

            let on_open = on_open.clone();
            let opened = Opened {
                path: chat.path.clone(),
                query: query.to_string(),
            };
            row.connect_activated(move |_| on_open(opened.clone()));
            group.add(&row);
        }
        page.add(&group);
    }

    let dialog = adw::PreferencesDialog::builder()
        .title("Find in All Chats")
        .build();
    dialog.add(&page);
    dialog.present(Some(parent));
}

/// The headline above the results.
///
/// States the count rather than only listing rows: "is it anywhere?" is the
/// question, and a list answers it only after being counted.
pub fn headline(query: &str, report: &FindReport) -> String {
    match report.total_hits() {
        0 => format!("No chat mentions \u{201c}{query}\u{201d}"),
        1 => format!("1 match for \u{201c}{query}\u{201d}"),
        n => format!(
            "{n} matches for \u{201c}{query}\u{201d} in {} chat{}",
            report.chats.len(),
            if report.chats.len() == 1 { "" } else { "s" }
        ),
    }
}

/// Where the search looked, and what it could not read.
///
/// An unreadable file is reported: "no results" and "I could not look" are
/// different answers, and only one of them means the text is not there.
pub fn searched_line(report: &FindReport) -> String {
    let mut line = format!(
        "Searched {} chat{}",
        report.searched,
        if report.searched == 1 { "" } else { "s" }
    );
    if report.unreadable > 0 {
        line.push_str(&format!(" \u{b7} {} could not be read", report.unreadable));
    }
    line
}

/// How many of a chat's matches are shown.
pub fn chat_line(shown: usize, total: usize) -> String {
    if total > shown {
        format!("{shown} of {total} matches")
    } else {
        format!("{total} match{}", if total == 1 { "" } else { "es" })
    }
}

fn role_label(role: &str) -> &'static str {
    match role {
        "user" => "You",
        "assistant" => "Assistant",
        _ => "System",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_client::session::find::{ChatMatches, Hit};

    fn report(chats: Vec<ChatMatches>, searched: usize, unreadable: usize) -> FindReport {
        FindReport {
            chats,
            searched,
            unreadable,
        }
    }

    fn chat(total: usize, shown: usize) -> ChatMatches {
        ChatMatches {
            path: "/tmp/a.jsonl".into(),
            hits: (0..shown)
                .map(|i| Hit {
                    message: i,
                    role: "user".into(),
                    snippet: "x".into(),
                })
                .collect(),
            total,
        }
    }

    #[test]
    fn nothing_found_says_so_and_says_where_it_looked() {
        let r = report(Vec::new(), 42, 0);
        assert_eq!(headline("pango", &r), "No chat mentions “pango”");
        assert_eq!(searched_line(&r), "Searched 42 chats");
    }

    #[test]
    fn a_file_that_could_not_be_read_is_admitted() {
        // Otherwise "not found" claims the text is absent when the search
        // simply could not see part of the store.
        let r = report(Vec::new(), 10, 2);
        assert!(
            searched_line(&r).contains("2 could not be read"),
            "{}",
            searched_line(&r)
        );
    }

    #[test]
    fn a_capped_chat_reports_how_many_it_is_hiding() {
        assert_eq!(chat_line(5, 112), "5 of 112 matches");
        assert_eq!(chat_line(3, 3), "3 matches");
        assert_eq!(chat_line(1, 1), "1 match");
    }

    #[test]
    fn the_headline_counts_matches_and_chats() {
        let r = report(vec![chat(3, 3), chat(1, 1)], 9, 0);
        assert_eq!(headline("x", &r), "4 matches for “x” in 2 chats");
        assert_eq!(
            headline("x", &report(vec![chat(1, 1)], 9, 0)),
            "1 match for “x”"
        );
    }
}
