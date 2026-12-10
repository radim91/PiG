//! Folding a pasted wall of text down to something a transcript can show.
//!
//! A user message is echoed verbatim, so pasting a file into the composer
//! buried the conversation under it — scrolling past thousands of lines to
//! reach the reply. The model still receives the whole thing; only the
//! rendering is folded.
//!
//! GTK-free so the rules are testable without a display.

/// Longest message shown in full, in characters.
///
/// Chosen against the composer, which grows to `COMPOSER_MAX_LINES` (8) before
/// it scrolls — so a message the user could see all of while typing is a
/// message the transcript shows whole. At a typical wrapped width that is a
/// few hundred characters; the limit is set above it so ordinary prose is
/// never folded, and only a paste is.
pub const MAX_INLINE_CHARS: usize = 1200;

/// Lines shown before folding, whatever the character count.
///
/// A narrow column of many short lines — a stack trace, a CSV — stays under
/// the character limit while still being unreadable in a transcript.
pub const MAX_INLINE_LINES: usize = 20;

/// How much of a folded message is shown as a preview.
const PREVIEW_CHARS: usize = 400;

/// A message that was folded for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folded {
    /// The opening of the message, shown above the summary.
    pub preview: String,
    /// What was left out, e.g. "+4,812 more characters".
    pub summary: String,
    /// The whole text, for the expander and for copying.
    pub full: String,
}

/// Whether `text` is long enough to be handled as a block rather than as
/// ordinary text.
///
/// One rule, two uses: the transcript folds at it, and the composer stages a
/// paste as an attachment at it. Keeping them equal means what is staged in
/// the composer is exactly what would have been folded in the transcript.
pub fn is_long(text: &str) -> bool {
    text.chars().count() > MAX_INLINE_CHARS || text.lines().count() > MAX_INLINE_LINES
}

/// Fold `text` if it is too long to show in a transcript.
///
/// `None` means show it as it is.
pub fn fold(text: &str) -> Option<Folded> {
    if !is_long(text) {
        return None;
    }
    let chars = text.chars().count();
    let lines = text.lines().count();

    let preview: String = text.chars().take(PREVIEW_CHARS).collect();
    // Cut at a line boundary when there is one in reach: half a line of a
    // stack trace reads as corruption, whereas a whole one reads as a sample.
    let preview = match preview.rsplit_once('\n') {
        Some((head, _)) if head.chars().count() >= PREVIEW_CHARS / 2 => head.to_string(),
        _ => preview,
    };

    let shown = preview.chars().count();
    Some(Folded {
        summary: summarize(chars.saturating_sub(shown), lines, text.len()),
        preview,
        full: text.to_string(),
    })
}

/// Describe what was hidden.
///
/// Characters and lines, plus bytes when they differ from the character count
/// — "12 KB" is what a user recognises a pasted file by, but saying it for
/// plain ASCII adds a number without adding information.
fn summarize(hidden_chars: usize, total_lines: usize, total_bytes: usize) -> String {
    let mut parts = vec![format!(
        "{} more {}",
        thousands(hidden_chars),
        if hidden_chars == 1 {
            "character"
        } else {
            "characters"
        }
    )];

    if total_lines > 1 {
        parts.push(format!("{} lines", thousands(total_lines)));
    }
    if total_bytes >= 1024 {
        parts.push(human_bytes(total_bytes));
    }

    parts.join(" · ")
}

fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            // A thin space, not a comma: a comma reads as part of a number in
            // some locales and as a separator in others.
            out.push('\u{202f}');
        }
        out.push(c);
    }
    out
}

fn human_bytes(bytes: usize) -> String {
    const KB: usize = 1024;
    const MB: usize = KB * 1024;
    if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else {
        format!("{} KB", bytes / KB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_messages_are_not_folded() {
        // The thing that must never happen: folding what someone typed.
        assert!(fold("").is_none());
        assert!(fold("fix the scrolling bug").is_none());
        assert!(fold(&"word ".repeat(100)).is_none());
        // A paragraph of real prose.
        assert!(fold(&"x".repeat(MAX_INLINE_CHARS)).is_none());
    }

    #[test]
    fn a_long_paste_is_folded() {
        let text = "x".repeat(MAX_INLINE_CHARS + 1);
        let folded = fold(&text).expect("folded");
        assert!(folded.preview.chars().count() <= PREVIEW_CHARS);
        assert_eq!(folded.full, text, "the full text must survive");
        assert!(
            folded.summary.contains("more characters"),
            "{}",
            folded.summary
        );
    }

    #[test]
    fn many_short_lines_are_folded_too() {
        // A stack trace stays under the character limit while being just as
        // unreadable in a transcript.
        let text = (0..MAX_INLINE_LINES + 5)
            .map(|i| format!("line {i}\n"))
            .collect::<String>();
        assert!(text.chars().count() < MAX_INLINE_CHARS);
        let folded = fold(&text).expect("folded by line count");
        assert!(folded.summary.contains("lines"), "{}", folded.summary);
    }

    #[test]
    fn the_preview_cuts_on_a_line_boundary() {
        // Half a line of a stack trace reads as corruption.
        let line = format!("{}\n", "a".repeat(50));
        let text = line.repeat(60);
        let folded = fold(&text).unwrap();
        assert!(
            !folded.preview.is_empty() && folded.preview.ends_with('a'),
            "{:?}",
            folded.preview
        );
        // Every shown line is whole.
        assert!(
            folded.preview.lines().all(|l| l.len() == 50),
            "{:?}",
            folded.preview
        );
    }

    #[test]
    fn a_single_long_line_still_previews() {
        // No newline to cut at: a hard cut beats showing nothing.
        let text = "y".repeat(5000);
        let folded = fold(&text).unwrap();
        assert_eq!(folded.preview.chars().count(), PREVIEW_CHARS);
    }

    #[test]
    fn the_summary_counts_what_is_hidden_not_the_whole() {
        // "4,812 more characters" is the useful number; repeating the total
        // would make the preview look like it was not counted.
        let text = "z".repeat(2000);
        let folded = fold(&text).unwrap();
        let hidden = 2000 - folded.preview.chars().count();
        assert!(
            folded.summary.contains(&thousands(hidden)),
            "{} should mention {hidden}",
            folded.summary
        );
    }

    #[test]
    fn size_is_reported_for_a_real_paste() {
        let text = "q".repeat(20 * 1024);
        let folded = fold(&text).unwrap();
        assert!(folded.summary.contains("KB"), "{}", folded.summary);
    }

    #[test]
    fn bytes_are_not_mentioned_for_small_text() {
        // A number that adds no information is noise.
        let text = (0..MAX_INLINE_LINES + 2)
            .map(|_| "ab\n")
            .collect::<String>();
        let folded = fold(&text).unwrap();
        assert!(!folded.summary.contains("KB"), "{}", folded.summary);
    }

    #[test]
    fn multibyte_text_is_counted_in_characters_not_bytes() {
        // Czech and emoji must not be folded early, nor split mid-character.
        let text = "á".repeat(MAX_INLINE_CHARS);
        assert!(
            fold(&text).is_none(),
            "{} bytes is still under the limit",
            text.len()
        );

        let long = "😀".repeat(MAX_INLINE_CHARS + 10);
        let folded = fold(&long).unwrap();
        assert!(folded.preview.chars().all(|c| c == '😀'));
    }

    #[test]
    fn thousands_separates_groups_of_three() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1\u{202f}000");
        assert_eq!(thousands(1234567), "1\u{202f}234\u{202f}567");
    }

    #[test]
    fn human_bytes_switches_unit_at_a_megabyte() {
        assert_eq!(human_bytes(2048), "2 KB");
        assert_eq!(human_bytes(1024 * 1024), "1.0 MB");
    }

    #[test]
    fn the_composer_and_the_transcript_agree_on_what_is_long() {
        // The composer stages a paste as an attachment at exactly the point
        // the transcript would have folded it; two thresholds that drift
        // would stage text that then renders in full, or the reverse.
        let short = "a".repeat(MAX_INLINE_CHARS);
        assert!(!is_long(&short));
        assert!(fold(&short).is_none());

        let long = "a".repeat(MAX_INLINE_CHARS + 1);
        assert!(is_long(&long));
        assert!(fold(&long).is_some());

        let many_lines = "x\n".repeat(MAX_INLINE_LINES + 1);
        assert!(is_long(&many_lines));
        assert!(fold(&many_lines).is_some());
    }
}
