//! Finding text in a conversation.
//!
//! Cannot search the widgets: only `VISIBLE_TURNS` are ever built, so an
//! 887-turn chat has 847 turns that exist in the model and nowhere on screen.
//! The search therefore runs over `Conversation` and the result is a *turn
//! index*, which the view turns into a window position rather than a scroll
//! offset.
//!
//! GTK-free so the matching rules are testable without a display.

/// One turn that matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// Index into `Conversation::turns`.
    pub turn: usize,
    /// Character offset of the match within that turn's text.
    ///
    /// Characters, not bytes: the transcript is full of emoji and Czech, and
    /// a byte offset would highlight mid-character.
    pub offset: usize,
    /// The matched text as it appears in the transcript.
    pub text: String,
}

/// What the search bar is asking for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub needle: String,
    pub case_sensitive: bool,
}

impl Query {
    pub fn new(needle: impl Into<String>, case_sensitive: bool) -> Self {
        Self {
            needle: needle.into(),
            case_sensitive,
        }
    }

    /// A query that cannot match anything is not worth running.
    pub fn is_empty(&self) -> bool {
        self.needle.trim().is_empty()
    }
}

/// Every match in `texts`, in transcript order.
///
/// `texts` is one entry per turn, which is what the caller has. Returned in
/// order rather than by relevance: a transcript has a chronology and a reader
/// looking for a passage is trying to place it in time.
pub fn find(texts: &[String], query: &Query) -> Vec<Match> {
    if query.is_empty() {
        return Vec::new();
    }
    // A cap, not a limit on the UI: an unbounded list is only ever walked in
    // one direction, and a folder-wide match count is not useful in a chat.
    const MAX: usize = 500;

    let mut out = Vec::new();
    for (turn, text) in texts.iter().enumerate() {
        for offset in occurrences(text, &query.needle, query.case_sensitive) {
            let matched: String = text
                .chars()
                .skip(offset)
                .take(query.needle.chars().count())
                .collect();
            out.push(Match {
                turn,
                offset,
                text: matched,
            });
            if out.len() >= MAX {
                return out;
            }
        }
    }
    out
}

/// Character ranges `(start, end)` of every occurrence, for highlighting.
///
/// Separate from `Match` because a rendered label has no turn index, and
/// because highlighting wants the span rather than the text it matched.
pub fn ranges_in(text: &str, needle: &str, case_sensitive: bool) -> Vec<(usize, usize)> {
    let len = needle.chars().count();
    occurrences(text, needle, case_sensitive)
        .into_iter()
        .map(|start| (start, start + len))
        .collect()
}

/// Byte ranges of every occurrence, for Pango attributes.
///
/// Pango's attribute indices are **byte** offsets into UTF-8, not character
/// offsets. Measured on "příliš žluťoučký": the needle starts at character 7
/// and byte 10, so a character offset shifts the highlight three characters
/// along — exactly the "it is a few characters early" that was reported.
pub fn byte_ranges_in(text: &str, needle: &str, case_sensitive: bool) -> Vec<(usize, usize)> {
    let char_len = needle.chars().count();
    occurrences(text, needle, case_sensitive)
        .into_iter()
        .filter_map(|start| {
            let bytes = |n: usize| {
                text.char_indices()
                    .nth(n)
                    .map(|(b, _)| b)
                    .unwrap_or(text.len())
            };
            let begin = bytes(start);
            let end = bytes(start + char_len);
            (begin < end).then_some((begin, end))
        })
        .collect()
}

/// Which occurrence is being stepped to.
pub type Current = Option<(usize, usize)>;

/// Whether `span` in `turn` is the one the search is currently on.
///
/// Drives the colour: an ordinary match and the current one are drawn
/// differently, because stepping between two matches already on screen
/// otherwise changes nothing visible and the control looks broken.
pub fn is_current(turn: usize, span: &Span, current: Current) -> bool {
    current.is_some_and(|(t, offset)| t == turn && offset == span.start_char)
}

/// One occurrence, in both coordinate systems.
///
/// `start_char` identifies which occurrence this is (so the current one can
/// be drawn differently); the byte pair is what a Pango attribute takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start_char: usize,
    pub start_byte: usize,
    pub end_byte: usize,
}

/// Every occurrence of `needle`, with both kinds of offset.
pub fn spans_in(text: &str, needle: &str, case_sensitive: bool) -> Vec<Span> {
    let char_len = needle.chars().count();
    occurrences(text, needle, case_sensitive)
        .into_iter()
        .filter_map(|start| {
            let byte_at = |n: usize| {
                text.char_indices()
                    .nth(n)
                    .map(|(b, _)| b)
                    .unwrap_or(text.len())
            };
            let (start_byte, end_byte) = (byte_at(start), byte_at(start + char_len));
            (start_byte < end_byte).then_some(Span {
                start_char: start,
                start_byte,
                end_byte,
            })
        })
        .collect()
}

/// Character offsets where `needle` occurs in `text`.
///
/// Built by lowering each character individually and recording where it came
/// from. Lowercasing a whole string first and searching in that is wrong:
/// some characters change length (`İ` becomes two), so an offset in the
/// lowered string does not map back to the original, and the highlight lands
/// off by one in exactly the text this application is full of.
fn occurrences(text: &str, needle: &str, case_sensitive: bool) -> Vec<usize> {
    let lowered: Vec<char> = if case_sensitive {
        text.chars().collect()
    } else {
        text.chars().flat_map(|c| c.to_lowercase()).collect()
    };
    // Where each lowered character came from, so a position can be reported
    // in the original.
    let origin: Vec<usize> = if case_sensitive {
        (0..text.chars().count()).collect()
    } else {
        let mut origin = Vec::with_capacity(lowered.len());
        for (index, c) in text.chars().enumerate() {
            for _ in c.to_lowercase() {
                origin.push(index);
            }
        }
        origin
    };

    let pattern: Vec<char> = if case_sensitive {
        needle.chars().collect()
    } else {
        needle.chars().flat_map(|c| c.to_lowercase()).collect()
    };
    if pattern.is_empty() || pattern.len() > lowered.len() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for start in 0..=(lowered.len() - pattern.len()) {
        if lowered[start..start + pattern.len()] == pattern[..] {
            out.push(origin[start]);
        }
    }
    out
}

/// Turn index to show when a match is picked.
///
/// The match must be *on screen*, not merely rendered: the window is built
/// around this index, so it becomes the anchor rather than being scrolled to.
pub fn window_anchor(turn: usize, visible: usize, total: usize) -> usize {
    if total <= visible {
        return 0;
    }
    // Centred where possible, so surrounding context is visible; clamped at
    // both ends so the window never runs past the transcript.
    let half = visible / 2;
    let start = turn.saturating_sub(half);
    start.min(total - visible)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts() -> Vec<String> {
        vec![
            "the parser handles U+2028".into(),
            "nothing here".into(),
            "the PARSER again".into(),
            "unrelated".into(),
        ]
    }

    #[test]
    fn matches_are_found_in_transcript_order() {
        let found = find(&texts(), &Query::new("parser", false));
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].turn, 0);
        assert_eq!(found[1].turn, 2);
    }

    #[test]
    fn case_insensitive_by_default_but_the_match_keeps_its_own_case() {
        // Highlighting "PARSER" when the user typed "parser" would look like
        // the search rewrote the text.
        let found = find(&texts(), &Query::new("parser", false));
        assert_eq!(found[0].text, "parser");
        assert_eq!(found[1].text, "PARSER");
    }

    #[test]
    fn case_sensitive_search_respects_case() {
        let found = find(&texts(), &Query::new("PARSER", true));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].turn, 2);
    }

    #[test]
    fn an_empty_query_matches_nothing() {
        // Otherwise opening the bar highlights the whole transcript.
        for needle in ["", "   ", "\t"] {
            assert!(find(&texts(), &Query::new(needle, false)).is_empty());
        }
    }

    #[test]
    fn several_matches_in_one_turn_are_all_reported() {
        let texts = vec!["aaa".to_string()];
        let found = find(&texts, &Query::new("a", false));
        assert_eq!(found.len(), 3);
        assert_eq!(
            found.iter().map(|m| m.offset).collect::<Vec<_>>(),
            [0, 1, 2]
        );
    }

    #[test]
    fn offsets_are_in_characters_so_multibyte_text_does_not_break() {
        // Czech and emoji are everywhere in this application; a byte offset
        // would highlight mid-character.
        let texts = vec!["příliš žluťoučký kůň".to_string()];
        let found = find(&texts, &Query::new("žluť", false));
        assert_eq!(found.len(), 1);
        // "příliš " is 7 characters.
        assert_eq!(found[0].offset, 7);
        assert_eq!(found[0].text, "žluť");
    }

    #[test]
    fn lowercasing_that_changes_length_does_not_shift_the_match() {
        // Turkish İ lowercases to two characters; the offset must still land
        // on the original text.
        let texts = vec!["İstanbul cat".to_string()];
        let found = find(&texts, &Query::new("cat", false));
        assert_eq!(found.len(), 1);
        let offset = found[0].offset;
        let at: String = texts[0].chars().skip(offset).take(3).collect();
        assert_eq!(at, "cat", "offset {offset} landed on {at:?}");
    }

    #[test]
    fn a_query_longer_than_the_turn_matches_nothing() {
        let texts = vec!["short".to_string()];
        assert!(find(&texts, &Query::new("much longer than that", false)).is_empty());
    }

    #[test]
    fn the_match_count_is_bounded() {
        // An unbounded list is only ever walked in one direction.
        let texts = vec!["a".repeat(2000)];
        assert_eq!(find(&texts, &Query::new("a", false)).len(), 500);
    }

    #[test]
    fn the_current_match_is_identified_by_turn_and_offset() {
        let spans = spans_in("a cat and a cat", "cat", false);
        assert_eq!(spans.len(), 2);
        // First occurrence current.
        assert!(is_current(2, &spans[0], Some((2, 2))));
        assert!(!is_current(2, &spans[1], Some((2, 2))));
        // A different turn does not mark it, even at the same offset.
        assert!(!is_current(3, &spans[0], Some((2, 2))));
        // Nothing current while the bar is closed.
        assert!(!is_current(2, &spans[0], None));
    }

    #[test]
    fn ranges_are_spans_in_characters() {
        // What the highlight is drawn from: a start and an end per
        // occurrence, positioned in the label's own text.
        assert_eq!(
            ranges_in("a cat and a cat", "cat", false),
            vec![(2, 5), (12, 15)]
        );
        assert!(ranges_in("nothing here", "cat", false).is_empty());
        // Multibyte text must not shift the span.
        assert_eq!(ranges_in("příliš žluťoučký", "žluť", false), vec![(7, 11)]);

        // Pango wants bytes: the same match is 10..16 there, and using the
        // character range shifted the highlight three characters along.
        assert_eq!(
            byte_ranges_in("příliš žluťoučký", "žluť", false),
            vec![(10, 16)]
        );
        // The range must select the needle itself, whatever the text.
        for text in ["a cat", "příliš žluťoučký", "😀 cat 😀"] {
            for (begin, end) in byte_ranges_in(text, "cat", false) {
                assert_eq!(&text[begin..end], "cat", "{text}");
            }
        }
    }

    #[test]
    fn a_match_below_the_window_moves_the_window_to_it() {
        // The point of the whole feature: turn 600 of 887 is not rendered,
        // so it has to become the anchor.
        let anchor = window_anchor(600, 40, 887);
        assert!(anchor <= 600, "anchor {anchor} must not be past the match");
        assert!(
            anchor + 40 > 600,
            "the match at 600 must be inside {anchor}..{}",
            anchor + 40
        );
    }

    #[test]
    fn a_short_transcript_needs_no_moving() {
        assert_eq!(window_anchor(3, 40, 10), 0);
        assert_eq!(window_anchor(0, 40, 40), 0);
    }

    #[test]
    fn a_match_at_the_very_end_does_not_run_past_the_transcript() {
        let anchor = window_anchor(886, 40, 887);
        assert_eq!(anchor, 887 - 40);
    }

    #[test]
    fn a_match_at_the_very_start_is_flush_with_it() {
        assert_eq!(window_anchor(0, 40, 887), 0);
    }
}
