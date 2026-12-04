//! Desktop notifications for runs that finish while nobody is looking.
//!
//! The decision of *whether* to notify is kept here as a plain function so it
//! can be tested without a display; sending the notification is the caller's
//! job.
//!
//! The rule that matters: a notification is for something the user is not
//! already watching. Firing one for a reply they are reading as it arrives is
//! noise, and noise is what makes people turn notifications off.

/// What finished, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFinished {
    pub project: String,
    /// Chat title, when one is known.
    pub chat: Option<String>,
    /// The run was aborted rather than completing.
    pub aborted: bool,
    /// It was running detached, after the user left the chat.
    pub background: bool,
}

/// A notification to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub title: String,
    pub body: String,
    /// Project to focus when the notification is clicked.
    pub project_id: String,
}

/// Whether and what to notify for a finished run.
///
/// Returns `None` when the user is already looking at the thing that
/// finished. Two separate conditions have to hold for that: the window is
/// focused *and* the run that ended is the one on screen. A background run
/// finishing is worth saying even with the window focused, because its chat
/// is by definition not the one being watched.
pub fn on_run_finished(
    finished: &RunFinished,
    project_id: &str,
    window_focused: bool,
    is_current_project: bool,
) -> Option<Notification> {
    if window_focused && is_current_project && !finished.background {
        return None;
    }

    let what = match finished.chat.as_deref() {
        Some(chat) if !chat.trim().is_empty() => {
            format!("{} · {}", finished.project, truncate(chat, 60))
        }
        _ => finished.project.clone(),
    };

    // Abort is reported too: the user asked for it, but if they asked and
    // then walked away, "it stopped" is the answer they were waiting for.
    let title = if finished.aborted {
        "Run stopped"
    } else {
        "Run finished"
    };

    Some(Notification {
        title: title.to_string(),
        body: what,
        project_id: project_id.to_string(),
    })
}

/// Cut a title to something a notification can show.
///
/// On a word boundary where there is one nearby, since a chat title is the
/// first line of a message and cutting mid-word reads as corruption.
fn truncate(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    let trimmed = match cut.rsplit_once(' ') {
        Some((head, _)) if head.chars().count() >= max / 2 => head,
        _ => cut.as_str(),
    };
    format!("{}…", trimmed.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished() -> RunFinished {
        RunFinished {
            project: "PiG".into(),
            chat: Some("fix the scrolling".into()),
            aborted: false,
            background: false,
        }
    }

    #[test]
    fn a_watched_run_finishing_is_not_announced() {
        // The reply is on screen as it arrives; a popup over it is noise.
        assert_eq!(on_run_finished(&finished(), "p1", true, true), None);
    }

    #[test]
    fn an_unfocused_window_is_notified() {
        let got = on_run_finished(&finished(), "p1", false, true).expect("notification");
        assert_eq!(got.title, "Run finished");
        assert!(got.body.contains("PiG"));
        assert!(got.body.contains("fix the scrolling"));
        assert_eq!(got.project_id, "p1");
    }

    #[test]
    fn another_project_finishing_is_notified_even_when_focused() {
        // Focused on project A, project B finishes: still worth saying.
        assert!(on_run_finished(&finished(), "p2", true, false).is_some());
    }

    #[test]
    fn a_background_run_is_notified_even_in_the_current_project() {
        // It is detached precisely because the user left that chat, so they
        // are not watching it however focused the window is.
        let background = RunFinished {
            background: true,
            ..finished()
        };
        assert!(on_run_finished(&background, "p1", true, true).is_some());
    }

    #[test]
    fn an_aborted_run_says_so() {
        let aborted = RunFinished {
            aborted: true,
            ..finished()
        };
        let got = on_run_finished(&aborted, "p1", false, true).unwrap();
        assert_eq!(got.title, "Run stopped");
    }

    #[test]
    fn a_chatless_run_names_the_project_alone() {
        // A brand-new chat has no title yet; "PiG · " would read as broken.
        let untitled = RunFinished {
            chat: None,
            ..finished()
        };
        assert_eq!(
            on_run_finished(&untitled, "p1", false, true).unwrap().body,
            "PiG"
        );

        let blank = RunFinished {
            chat: Some("   ".into()),
            ..finished()
        };
        assert_eq!(
            on_run_finished(&blank, "p1", false, true).unwrap().body,
            "PiG"
        );
    }

    #[test]
    fn a_long_title_is_cut_on_a_word_boundary() {
        let long = RunFinished {
            chat: Some(
                "please look at the scrolling behaviour in the transcript and fix it".into(),
            ),
            ..finished()
        };
        let body = on_run_finished(&long, "p1", false, true).unwrap().body;
        assert!(body.ends_with('…'), "{body}");
        assert!(!body.contains("  "), "{body}");
        // Cut on a space, not mid-word.
        let cut = body.trim_end_matches('…');
        assert!(!cut.ends_with(' '), "{body}");
    }

    #[test]
    fn a_title_without_spaces_is_still_cut() {
        // No word boundary to find: better a hard cut than an unbounded body.
        let long = RunFinished {
            chat: Some("x".repeat(200)),
            ..finished()
        };
        let body = on_run_finished(&long, "p1", false, true).unwrap().body;
        assert!(body.chars().count() < 80, "{body}");
    }
}
