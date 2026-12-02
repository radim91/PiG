//! Line counts for a file-changing tool call.
//!
//! A collapsed `edit` or `write` row says only that a file was touched. The
//! first thing anyone wants is the size of the change, so the header carries
//! `+added −removed` without having to expand the arguments.
//!
//! Computed from the tool's own arguments rather than from disk: the file has
//! usually changed again by the time a transcript is read, and a historical
//! session has no file to inspect at all.
//!
//! Argument shapes are taken from real sessions (pi 1.6.1):
//! - `edit`  — `{ path, edits: [{ oldText, newText }, …] }`
//! - `write` — `{ path, content }`

use serde_json::Value;

/// How many lines a change adds and removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EditSummary {
    pub added: usize,
    pub removed: usize,
}

impl EditSummary {
    /// `+3 −1`, or `None` when nothing changed.
    ///
    /// A minus sign (U+2212), not a hyphen: this sits next to a plus in a
    /// label, where a hyphen reads as punctuation.
    pub fn label(&self) -> Option<String> {
        if self.added == 0 && self.removed == 0 {
            return None;
        }
        Some(format!("+{} \u{2212}{}", self.added, self.removed))
    }

    /// The two halves, for rendering each in its own colour.
    ///
    /// Returned separately rather than as one string because additions and
    /// removals are drawn green and red: a single label cannot carry two
    /// colours without markup, and markup in a widget title is escaped.
    ///
    /// A side with no lines is omitted — "+3" alone is clearer than
    /// "+3 −0", which invites reading the zero as significant.
    pub fn parts(&self) -> Option<(Option<String>, Option<String>)> {
        if self.added == 0 && self.removed == 0 {
            return None;
        }
        Some((
            (self.added > 0).then(|| format!("+{}", self.added)),
            (self.removed > 0).then(|| format!("\u{2212}{}", self.removed)),
        ))
    }
}

/// Lines in a replacement block.
///
/// Empty text is zero lines, not one: an edit that deletes a block entirely
/// has an empty `newText`, and counting that as a line would report every
/// deletion as also adding one.
fn line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count()
    }
}

/// Summarize a file-changing tool call, or `None` if it is not one.
///
/// Deliberately a line *count*, not a real diff: `edit` reports the exact
/// blocks it replaced, so counting them is accurate and needs no diff
/// algorithm. Within one replacement the common lines are not detected, so a
/// one-line change inside a five-line block counts as five added and five
/// removed — the same way `git diff` reports a rewritten hunk.
pub fn summarize(tool: &str, arguments: &str) -> Option<EditSummary> {
    let args: Value = serde_json::from_str(arguments).ok()?;

    match tool {
        "edit" => {
            let edits = args.get("edits")?.as_array()?;
            let mut summary = EditSummary::default();
            for edit in edits {
                let old = edit.get("oldText").and_then(Value::as_str).unwrap_or("");
                let new = edit.get("newText").and_then(Value::as_str).unwrap_or("");
                summary.removed += line_count(old);
                summary.added += line_count(new);
            }
            Some(summary)
        }
        // A write replaces the whole file. What it removed is unknowable from
        // the call alone — the previous contents are not in it — so only the
        // additions are reported rather than guessing at zero.
        "write" => {
            let content = args.get("content").and_then(Value::as_str)?;
            Some(EditSummary {
                added: line_count(content),
                removed: 0,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_counts_both_sides_of_every_replacement() {
        let args = r#"{"path":"a.rs","edits":[
            {"oldText":"one\ntwo","newText":"uno\ndos\ntres"},
            {"oldText":"x","newText":"y"}
        ]}"#;
        assert_eq!(
            summarize("edit", args),
            Some(EditSummary {
                added: 4,
                removed: 3
            })
        );
    }

    #[test]
    fn a_deletion_adds_nothing() {
        // Empty newText must not count as a line, or every deletion would
        // claim to have added one.
        let args = r#"{"path":"a.rs","edits":[{"oldText":"gone\naway","newText":""}]}"#;
        assert_eq!(
            summarize("edit", args),
            Some(EditSummary {
                added: 0,
                removed: 2
            })
        );
    }

    #[test]
    fn a_write_counts_its_content_as_added() {
        let args = r#"{"path":"a.rs","content":"one\ntwo\nthree"}"#;
        assert_eq!(
            summarize("write", args),
            Some(EditSummary {
                added: 3,
                removed: 0
            })
        );
    }

    #[test]
    fn a_trailing_newline_does_not_add_a_line() {
        let args = r#"{"path":"a.rs","content":"one\ntwo\n"}"#;
        assert_eq!(summarize("write", args).unwrap().added, 2);
    }

    #[test]
    fn other_tools_have_no_summary() {
        assert_eq!(summarize("bash", r#"{"command":"ls"}"#), None);
        assert_eq!(summarize("read", r#"{"path":"a.rs"}"#), None);
    }

    #[test]
    fn malformed_or_partial_arguments_are_not_an_error() {
        // Arguments stream in, so a tool call is routinely rendered while its
        // JSON is still incomplete. That must not panic or show a wrong count.
        assert_eq!(summarize("edit", "{\"edits\":[{\"oldT"), None);
        assert_eq!(summarize("edit", ""), None);
        assert_eq!(summarize("write", r#"{"path":"a.rs"}"#), None);
    }

    #[test]
    fn an_empty_edit_list_has_no_label() {
        let summary = summarize("edit", r#"{"path":"a.rs","edits":[]}"#).unwrap();
        assert_eq!(summary, EditSummary::default());
        assert_eq!(summary.label(), None);
    }

    #[test]
    fn parts_are_split_for_separate_colouring() {
        let s = EditSummary {
            added: 3,
            removed: 1,
        };
        assert_eq!(
            s.parts(),
            Some((Some("+3".into()), Some("\u{2212}1".into())))
        );
    }

    #[test]
    fn a_side_with_no_lines_is_omitted() {
        // "+3 −0" reads as though the zero means something.
        let added_only = EditSummary {
            added: 3,
            removed: 0,
        };
        assert_eq!(added_only.parts(), Some((Some("+3".into()), None)));

        let removed_only = EditSummary {
            added: 0,
            removed: 2,
        };
        assert_eq!(removed_only.parts(), Some((None, Some("\u{2212}2".into()))));
    }

    #[test]
    fn no_change_has_no_parts() {
        assert_eq!(EditSummary::default().parts(), None);
    }

    #[test]
    fn label_reads_as_a_diff_stat() {
        assert_eq!(
            EditSummary {
                added: 3,
                removed: 1
            }
            .label()
            .as_deref(),
            Some("+3 \u{2212}1")
        );
    }

    /// Shape taken verbatim from a real session file.
    #[test]
    fn a_real_edit_call_is_summarized() {
        let args = r#"{"path":"/home/radim/dev/PiG/crates/pig/src/ui/window.rs","edits":[{"oldText":"/// Horizontal padding a sidebar row applies before its prefix widget.\n///\n/// Cancelled for the accent bar so it meets the sidebar edge; named rather\n/// than inlined so the two margins that depend on it stay in step.\nconst ROW_PADDING: i32 = 21;","newText":"/// How far the accent bar is pulled back.\n///\n/// Shorter.\nconst ROW_PADDING: i32 = 14;"}]}"#;
        assert_eq!(
            summarize("edit", args),
            Some(EditSummary {
                added: 4,
                removed: 5
            })
        );
    }
}
