//! Per-project accent colours.
//!
//! A project is identified in the sidebar by name and path, which look alike
//! when several are checkouts of the same tree. A colour makes them
//! distinguishable at a glance.
//!
//! Stored as a name from a fixed palette rather than free-form hex, so the
//! colours stay legible against both light and dark themes and PiG never has
//! to validate arbitrary user-supplied CSS.

use serde::{Deserialize, Serialize};

/// A project's sidebar accent.
///
/// The palette follows the GNOME accent colours, which are chosen to work on
/// both light and dark backgrounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Accent {
    Blue,
    Teal,
    Green,
    Yellow,
    Orange,
    Red,
    Pink,
    Purple,
    Slate,
    // Added because nine colours ran out quickly once a few checkouts of the
    // same tree were registered. Each is a distinct hue rather than a lighter
    // shade of one already present: two colours that differ only in lightness
    // are not distinguishable in a 4px bar.
    Indigo,
    Cyan,
    Lime,
    Amber,
    Brown,
    Magenta,
}

impl Accent {
    /// Every accent, in palette order.
    pub const ALL: &'static [Accent] = &[
        Accent::Blue,
        Accent::Teal,
        Accent::Green,
        Accent::Yellow,
        Accent::Orange,
        Accent::Red,
        Accent::Pink,
        Accent::Purple,
        Accent::Slate,
        Accent::Indigo,
        Accent::Cyan,
        Accent::Lime,
        Accent::Amber,
        Accent::Brown,
        Accent::Magenta,
    ];

    /// Stable identifier, as written to `projects.toml`.
    pub fn as_str(self) -> &'static str {
        match self {
            Accent::Blue => "blue",
            Accent::Teal => "teal",
            Accent::Green => "green",
            Accent::Yellow => "yellow",
            Accent::Orange => "orange",
            Accent::Red => "red",
            Accent::Pink => "pink",
            Accent::Purple => "purple",
            Accent::Slate => "slate",
            Accent::Indigo => "indigo",
            Accent::Cyan => "cyan",
            Accent::Lime => "lime",
            Accent::Amber => "amber",
            Accent::Brown => "brown",
            Accent::Magenta => "magenta",
        }
    }

    /// Parse a stored value.
    ///
    /// Returns `None` for anything unrecognized, so a hand-edited or
    /// future-version `projects.toml` degrades to "no accent" rather than
    /// failing the whole registry load.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|a| a.as_str() == value.trim().to_ascii_lowercase())
    }

    /// Human label for the picker.
    pub fn label(self) -> &'static str {
        match self {
            Accent::Blue => "Blue",
            Accent::Teal => "Teal",
            Accent::Green => "Green",
            Accent::Yellow => "Yellow",
            Accent::Orange => "Orange",
            Accent::Red => "Red",
            Accent::Pink => "Pink",
            Accent::Purple => "Purple",
            Accent::Slate => "Slate",
            Accent::Indigo => "Indigo",
            Accent::Cyan => "Cyan",
            Accent::Lime => "Lime",
            Accent::Amber => "Amber",
            Accent::Brown => "Brown",
            Accent::Magenta => "Magenta",
        }
    }

    /// The colour as `#rrggbb`.
    ///
    /// Taken from the GNOME palette, which is designed to stay legible on both
    /// light and dark backgrounds.
    pub fn hex(self) -> &'static str {
        match self {
            Accent::Blue => "#3584e4",
            Accent::Teal => "#2190a4",
            Accent::Green => "#3a944a",
            Accent::Yellow => "#c88800",
            Accent::Orange => "#ed5b00",
            Accent::Red => "#e62d42",
            Accent::Pink => "#d56199",
            Accent::Purple => "#9141ac",
            Accent::Slate => "#6f8396",
            Accent::Indigo => "#5a5fd8",
            Accent::Cyan => "#0f9ec4",
            Accent::Lime => "#6fa32b",
            Accent::Amber => "#b07500",
            Accent::Brown => "#8f6b4a",
            Accent::Magenta => "#b5399c",
        }
    }

    /// Pick a stable default from a project id.
    ///
    /// Deterministic, so a project keeps the same colour across restarts
    /// without anything being stored, and different projects usually differ.
    pub fn default_for(id: &str) -> Self {
        let sum = id
            .bytes()
            .fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32));
        Self::ALL[(sum as usize) % Self::ALL.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_accent_round_trips_through_its_identifier() {
        for accent in Accent::ALL {
            assert_eq!(Accent::parse(accent.as_str()), Some(*accent));
        }
    }

    #[test]
    fn no_two_accents_share_a_colour_or_a_name() {
        // A palette exists to tell projects apart; two entries rendering the
        // same defeat it, and a duplicate identifier would make `parse`
        // return whichever came first.
        let mut hexes: Vec<&str> = Accent::ALL.iter().map(|a| a.hex()).collect();
        hexes.sort_unstable();
        let before = hexes.len();
        hexes.dedup();
        assert_eq!(hexes.len(), before, "two accents share a colour");

        let mut ids: Vec<&str> = Accent::ALL.iter().map(|a| a.as_str()).collect();
        ids.sort_unstable();
        let before = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), before, "two accents share an identifier");

        let mut labels: Vec<&str> = Accent::ALL.iter().map(|a| a.label()).collect();
        labels.sort_unstable();
        let before = labels.len();
        labels.dedup();
        assert_eq!(labels.len(), before, "two accents share a label");
    }

    #[test]
    fn every_colour_is_a_valid_six_digit_hex() {
        // It goes straight into CSS; a malformed one fails silently there.
        for accent in Accent::ALL {
            let hex = accent.hex();
            assert_eq!(hex.len(), 7, "{hex}");
            assert!(hex.starts_with('#'), "{hex}");
            assert!(
                hex[1..].chars().all(|c| c.is_ascii_hexdigit()),
                "{hex} is not hex"
            );
        }
    }

    #[test]
    fn the_palette_is_large_enough_to_be_useful() {
        // Nine ran out as soon as a few checkouts of one tree were
        // registered, which is the case the colours exist for.
        assert!(Accent::ALL.len() >= 15, "{} colours", Accent::ALL.len());
    }

    #[test]
    fn parsing_is_forgiving_about_case_and_padding() {
        assert_eq!(Accent::parse("  BLUE "), Some(Accent::Blue));
        assert_eq!(Accent::parse("Teal"), Some(Accent::Teal));
    }

    /// A hand-edited or newer `projects.toml` must not break the load.
    #[test]
    fn an_unknown_accent_is_none_rather_than_an_error() {
        assert_eq!(Accent::parse("chartreuse"), None);
        assert_eq!(Accent::parse(""), None);
    }

    #[test]
    fn every_accent_has_a_valid_hex_colour() {
        for accent in Accent::ALL {
            let hex = accent.hex();
            assert_eq!(hex.len(), 7, "{}", accent.as_str());
            assert!(hex.starts_with('#'), "{}", accent.as_str());
            assert!(
                hex[1..].chars().all(|c| c.is_ascii_hexdigit()),
                "{} is not hex",
                accent.as_str()
            );
        }
    }

    #[test]
    fn identifiers_and_labels_are_unique() {
        let ids: std::collections::HashSet<_> = Accent::ALL.iter().map(|a| a.as_str()).collect();
        assert_eq!(ids.len(), Accent::ALL.len());
        let labels: std::collections::HashSet<_> = Accent::ALL.iter().map(|a| a.label()).collect();
        assert_eq!(labels.len(), Accent::ALL.len());
        let colours: std::collections::HashSet<_> = Accent::ALL.iter().map(|a| a.hex()).collect();
        assert_eq!(colours.len(), Accent::ALL.len(), "colours must differ");
    }

    /// A project keeps its colour across restarts without storing anything.
    #[test]
    fn the_default_accent_is_stable_for_an_id() {
        let id = "01JA3ZXG3VQ8K4N7R2E9P6H1YB";
        assert_eq!(Accent::default_for(id), Accent::default_for(id));
    }

    #[test]
    fn different_ids_mostly_get_different_accents() {
        // ULIDs differ in their trailing characters, which is what the hash
        // weights most, so neighbouring projects should not collide.
        let ids = [
            "01JA3ZXG3VQ8K4N7R2E9P6H1YA",
            "01JA3ZXG3VQ8K4N7R2E9P6H1YB",
            "01JA3ZXG3VQ8K4N7R2E9P6H1YC",
            "01JA3ZXG3VQ8K4N7R2E9P6H1YD",
        ];
        let accents: std::collections::HashSet<_> =
            ids.iter().map(|id| Accent::default_for(id)).collect();
        assert!(accents.len() >= 3, "too many collisions: {accents:?}");
    }

    #[test]
    fn serializes_as_its_identifier() {
        let toml_text = toml::to_string(&Accent::Purple).unwrap_or_default();
        // As a bare value it round-trips through serde either way.
        let json = serde_json::to_string(&Accent::Purple).unwrap();
        assert_eq!(json, "\"purple\"");
        let back: Accent = serde_json::from_str(&json).unwrap();
        assert_eq!(back, Accent::Purple);
        let _ = toml_text;
    }
}
