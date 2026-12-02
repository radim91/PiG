//! Syntax highlighting for fenced code blocks.
//!
//! Produces Pango markup rather than widgets, so the result is testable
//! without a display and the view stays a thin consumer.
//!
//! `syntect` rather than GtkSourceView: the latter would add a system
//! dependency (`gtksourceview5`) to every package for what is a read-only
//! rendering job, and its widget brings an editor's machinery — cursor,
//! undo, its own scrolling — none of which a transcript wants.

use std::sync::OnceLock;

use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Style, Theme, ThemeSet};
use syntect::parsing::{SyntaxSet, SyntaxSetBuilder};
use syntect::util::LinesWithEndings;

struct Assets {
    syntaxes: SyntaxSet,
    dark: Theme,
    light: Theme,
}

/// Languages syntect has no grammar for, mapped onto a close relative.
///
/// A near-miss beats no colour at all: TypeScript highlighted as JavaScript
/// gets every string, comment and keyword right and only misses the type
/// annotations. Anything with no reasonable relative is left out rather than
/// mapped to something that would mis-colour it.
const ALIASES: &[(&str, &str)] = &[
    ("typescript", "js"),
    ("ts", "js"),
    ("tsx", "js"),
    ("jsx", "js"),
    ("mjs", "js"),
    ("cjs", "js"),
    ("kotlin", "java"),
    ("kt", "java"),
    ("swift", "cpp"),
    ("dart", "java"),
    ("zig", "c"),
    ("jsonc", "json"),
    ("json5", "json"),
    ("zsh", "sh"),
    ("fish", "sh"),
    ("console", "sh"),
    ("shell", "sh"),
    ("text", "txt"),
    ("plaintext", "txt"),
];

/// Grammars shipped with PiG, for languages syntect omits.
///
/// Compiled in rather than read from disk: they must work from a Flatpak
/// sandbox and from `cargo run` alike, and they are small.
const EXTRA_SYNTAXES: &[&str] = &[
    include_str!("../../../data/syntaxes/GDScript.sublime-syntax"),
    include_str!("../../../data/syntaxes/TOML.sublime-syntax"),
];

/// Loaded once: parsing the bundled syntax and theme definitions is slow
/// enough to notice, and every code block in a transcript needs them.
fn assets() -> &'static Assets {
    static ASSETS: OnceLock<Assets> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let themes = ThemeSet::load_defaults();

        let mut builder: SyntaxSetBuilder = SyntaxSet::load_defaults_newlines().into_builder();
        for source in EXTRA_SYNTAXES {
            match syntect::parsing::SyntaxDefinition::load_from_str(source, true, None) {
                Ok(def) => builder.add(def),
                // A broken grammar must not take the rest of highlighting
                // down with it.
                Err(e) => tracing::error!(error = %e, "bundled syntax failed to load"),
            }
        }

        Assets {
            syntaxes: builder.build(),
            // Solarized reads calmly next to GNOME's palette; the bundled
            // Monokai variants fight it.
            dark: themes.themes["Solarized (dark)"].clone(),
            light: themes.themes["Solarized (light)"].clone(),
        }
    })
}

/// Escape for Pango markup.
///
/// Not `glib::markup_escape_text`: this module is deliberately GTK-free so it
/// can be tested headlessly, and the rule is three characters.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Highlight `code` as `language`, returning Pango markup.
///
/// Returns `None` when the language is unknown or absent — the caller then
/// renders the code plain, which is correct rather than guessing a grammar.
/// Highlighting is skipped for very large blocks: it is quadratic enough in
/// practice to stall the UI thread, and a 200KB paste is not being read as
/// syntax anyway.
pub fn to_markup(language: Option<&str>, code: &str, dark: bool) -> Option<String> {
    const MAX_BYTES: usize = 100 * 1024;
    if code.len() > MAX_BYTES {
        return None;
    }

    let language = language?;
    let assets = assets();
    let lower = language.to_lowercase();
    let token = ALIASES
        .iter()
        .find(|(from, _)| *from == lower)
        .map(|(_, to)| *to)
        .unwrap_or(lower.as_str());
    let syntax = assets
        .syntaxes
        .find_syntax_by_token(token)
        .or_else(|| assets.syntaxes.find_syntax_by_extension(token))?;

    let theme = if dark { &assets.dark } else { &assets.light };
    let mut highlighter = HighlightLines::new(syntax, theme);

    let mut out = String::with_capacity(code.len() * 2);
    for line in LinesWithEndings::from(code) {
        let Ok(ranges) = highlighter.highlight_line(line, &assets.syntaxes) else {
            // A grammar that fails mid-file must not lose the rest of the
            // code; fall back to plain text for the whole block.
            return None;
        };
        for (style, piece) in ranges {
            out.push_str(&span(style, piece));
        }
    }
    Some(out)
}

/// One styled run as a Pango `<span>`.
fn span(style: Style, text: &str) -> String {
    let escaped = escape(text);
    if escaped.is_empty() {
        return escaped;
    }

    let c = style.foreground;
    let mut open = format!("<span foreground=\"#{:02x}{:02x}{:02x}\"", c.r, c.g, c.b);
    if style.font_style.contains(FontStyle::BOLD) {
        open.push_str(" weight=\"bold\"");
    }
    if style.font_style.contains(FontStyle::ITALIC) {
        open.push_str(" style=\"italic\"");
    }
    if style.font_style.contains(FontStyle::UNDERLINE) {
        open.push_str(" underline=\"single\"");
    }
    open.push('>');

    format!("{open}{escaped}</span>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_language_is_highlighted() {
        let out = to_markup(Some("rust"), "fn main() {}", true).expect("rust is known");
        assert!(out.contains("<span foreground=\"#"), "{out}");
        assert!(out.contains("fn"), "{out}");
    }

    #[test]
    fn an_unknown_language_is_left_plain() {
        // Guessing a grammar would mis-colour the code; plain is honest.
        assert_eq!(to_markup(Some("not-a-language"), "x = 1", true), None);
        assert_eq!(to_markup(None, "x = 1", true), None);
    }

    #[test]
    fn markup_special_characters_are_escaped() {
        // A stray `<` would otherwise make Pango reject the whole block.
        let out = to_markup(Some("rust"), "let a = b < c && d > e;", true).unwrap();
        assert!(out.contains("&lt;"), "{out}");
        assert!(out.contains("&gt;"), "{out}");
        assert!(out.contains("&amp;"), "{out}");
        // And no raw ones outside the tags we emitted.
        let stripped = out.replace("<span", "").replace("</span>", "");
        assert!(!stripped.contains(" < "), "{stripped}");
    }

    #[test]
    fn every_line_survives() {
        let code = "fn a() {}\nfn b() {}\nfn c() {}";
        let out = to_markup(Some("rust"), code, true).unwrap();
        // Compare on the text, not the markup: highlighting splits a line
        // into many spans, so `a(` never appears contiguously.
        let text = out
            .split('>')
            .filter_map(|p| p.split('<').next())
            .collect::<String>();
        assert_eq!(text.replace("&amp;", "&"), code, "text was altered");
    }

    #[test]
    fn a_huge_block_is_not_highlighted() {
        // Highlighting runs on the UI thread; a giant paste must not stall it.
        let code = "fn main() {}\n".repeat(20_000);
        assert!(code.len() > 100 * 1024);
        assert_eq!(to_markup(Some("rust"), &code, true), None);
    }

    #[test]
    fn language_aliases_and_extensions_both_resolve() {
        assert!(to_markup(Some("py"), "x = 1", true).is_some());
        assert!(to_markup(Some("python"), "x = 1", true).is_some());
        assert!(to_markup(Some("sh"), "echo hi", true).is_some());
    }

    /// Text must survive highlighting byte for byte.
    fn text_of(markup: &str) -> String {
        markup
            .split('>')
            .filter_map(|p| p.split('<').next())
            .collect::<String>()
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
    }

    #[test]
    fn gdscript_is_highlighted_by_the_bundled_grammar() {
        // syntect ships no GDScript grammar; PiG bundles one.
        let code = "extends Node2D\n\n@export var speed := 300.0\n\nfunc _ready() -> void:\n\tprint(\"hi\")  # comment\n";
        let out = to_markup(Some("gdscript"), code, true).expect("gdscript must be known");
        assert_eq!(text_of(&out), code, "text was altered");
        assert!(out.contains("<span foreground=\"#"), "no colour emitted");
        // The extension spelling resolves to the same grammar.
        assert!(to_markup(Some("gd"), code, true).is_some());
    }

    #[test]
    fn toml_is_highlighted_by_the_bundled_grammar() {
        let code = "[defaults]\nmodel = \"anthropic/claude\"\nenabled = true\n";
        let out = to_markup(Some("toml"), code, true).expect("toml must be known");
        assert_eq!(text_of(&out), code);
    }

    #[test]
    fn aliases_cover_languages_syntect_lacks() {
        // A near relative beats no colour: TypeScript as JavaScript gets
        // strings, comments and keywords right.
        for lang in ["typescript", "ts", "tsx", "kotlin", "swift", "zsh", "jsonc"] {
            assert!(
                to_markup(Some(lang), "let x = 1", true).is_some(),
                "{lang} should resolve through an alias"
            );
        }
    }

    #[test]
    fn language_matching_ignores_case() {
        assert!(to_markup(Some("Rust"), "fn f() {}", true).is_some());
        assert!(to_markup(Some("GDScript"), "var x = 1", true).is_some());
    }

    /// Report coverage over the languages likely to appear in a transcript.
    ///
    /// Not an assertion over the whole list — syntect's bundled set is what
    /// it is — but it fails on the ones PiG explicitly promises, so a broken
    /// bundled grammar or alias table is caught.
    #[test]
    fn common_languages_are_covered() {
        let must = [
            "rust",
            "python",
            "go",
            "java",
            "json",
            "yaml",
            "toml",
            "html",
            "css",
            "sql",
            "bash",
            "sh",
            "c",
            "cpp",
            "javascript",
            "typescript",
            "gdscript",
            "ruby",
            "php",
            "lua",
            "xml",
            "markdown",
            "diff",
            "makefile",
            "kotlin",
            "swift",
        ];
        let missing: Vec<&str> = must
            .iter()
            .copied()
            .filter(|l| to_markup(Some(l), "x = 1", true).is_none())
            .collect();
        assert!(missing.is_empty(), "no highlighting for {missing:?}");
    }

    #[test]
    fn both_themes_produce_markup() {
        assert!(to_markup(Some("rust"), "fn f() {}", true).is_some());
        assert!(to_markup(Some("rust"), "fn f() {}", false).is_some());
    }
}
