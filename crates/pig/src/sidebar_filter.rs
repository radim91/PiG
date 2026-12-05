//! Filtering the sidebar.
//!
//! A filter over data that is already in memory, not new state: the sidebar
//! already carries a project's name and path and a chat's title and subtitle,
//! and scanning eight projects and dozens of chats by eye is the only way
//! through them today.
//!
//! GTK-free so the matching is testable without a display.

/// What a row can be matched on.
///
/// Several fields rather than a display string: a chat is findable by its
/// model or its timestamp as well as its title, and building one concatenated
/// string first would make `abc` match across a field boundary.
pub trait Searchable {
    fn fields(&self) -> Vec<&str>;
}

/// Whether `row` matches `query`.
///
/// Case-insensitive and substring: a filter is used to narrow a list that is
/// already on screen, so it should behave like the eye does. An empty query
/// matches everything, which is what makes clearing the field restore the
/// list rather than emptying it.
pub fn matches<T: Searchable>(query: &str, row: &T) -> bool {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    row.fields()
        .iter()
        .any(|field| field.to_lowercase().contains(&needle))
}

/// Indices of the rows that match, in order.
pub fn visible_indices<T: Searchable>(query: &str, rows: &[T]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| matches(query, *row))
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Row(Vec<String>);

    impl Searchable for Row {
        fn fields(&self) -> Vec<&str> {
            self.0.iter().map(String::as_str).collect()
        }
    }

    fn rows() -> Vec<Row> {
        vec![
            Row(vec!["PiG".into(), "~/dev/PiG".into()]),
            Row(vec!["llm-watcher".into(), "~/dev/llm-watcher".into()]),
            Row(vec!["Poznámky".into(), "~/Dokumenty/Poznámky".into()]),
        ]
    }

    #[test]
    fn an_empty_query_keeps_everything() {
        // Clearing the field has to restore the list, not empty it.
        assert_eq!(visible_indices("", &rows()).len(), 3);
        assert_eq!(visible_indices("   ", &rows()).len(), 3);
    }

    #[test]
    fn matching_is_case_insensitive_and_substring() {
        assert_eq!(visible_indices("pig", &rows()), vec![0]);
        assert_eq!(visible_indices("PIG", &rows()), vec![0]);
        // A fragment from the middle of a name.
        assert_eq!(visible_indices("watch", &rows()), vec![1]);
    }

    #[test]
    fn any_field_can_match_not_just_the_title() {
        // The path is what distinguishes two checkouts of the same name.
        assert_eq!(visible_indices("dokumenty", &rows()), vec![2]);
    }

    #[test]
    fn czech_text_matches_including_its_diacritics() {
        assert_eq!(visible_indices("poznám", &rows()), vec![2]);
        // Without diacritics is a different string, and deliberately not
        // folded: guessing would match names the user did not type.
        assert!(visible_indices("poznam", &rows()).is_empty());
    }

    #[test]
    fn fields_are_not_concatenated() {
        // Joining fields first makes `abc` match across a boundary, which
        // would surface rows containing neither "abcde" nor "fg".
        let row = Row(vec!["abcde".into(), "fg".into()]);
        assert!(!matches("def", &row));
    }

    #[test]
    fn nothing_matching_gives_an_empty_list() {
        assert!(visible_indices("zzz", &rows()).is_empty());
    }

    #[test]
    fn order_is_preserved() {
        // The sidebar's existing order is meaningful (recent, then projects);
        // a filter must not reorder it.
        assert_eq!(visible_indices("e", &rows()), vec![0, 1, 2]);
    }
}
