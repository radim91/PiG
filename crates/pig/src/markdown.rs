//! Markdown rendering for assistant text.
//!
//! Plain Rust so the parsing and escaping rules are unit tested without a
//! display server (AGENTS.md § Testing).
//!
//! Assistant replies are markdown, and showing them raw makes code, lists and
//! emphasis unreadable. GTK has no markdown widget: a `GtkLabel` understands
//! Pango markup, which covers *inline* styling only. So a document is split
//! into blocks — paragraphs, code, headings, list items, rules — and the view
//! renders each with the right widget, with inline styling inside as Pango
//! markup.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// One renderable block of a markdown document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    /// Pango markup, ready for a `GtkLabel`.
    Paragraph(String),
    /// Heading text as Pango markup, with its level (1–6).
    Heading {
        level: u8,
        markup: String,
    },
    /// Verbatim code. `language` is the fence info string, when given.
    Code {
        language: Option<String>,
        text: String,
    },
    /// A list item's Pango markup, with its bullet or number and nesting depth.
    ListItem {
        marker: String,
        markup: String,
        depth: usize,
    },
    /// Block quote content as Pango markup.
    Quote(String),
    Rule,
    /// A table: rows of cells. First row is the header.
    Table {
        header: Vec<String>,
        rows: Vec<Vec<String>>,
    },
}

/// Parse markdown into renderable blocks.
///
/// Unterminated emphasis, stray angle brackets and half-written code fences are
/// all normal while a reply streams, so parsing never fails: anything that is
/// not valid markdown simply renders as text.
pub fn parse(text: &str) -> Vec<MdBlock> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);

    let mut blocks = Vec::new();
    let mut inline = String::new();
    let mut code = String::new();
    let mut code_language: Option<String> = None;

    // Nesting state for lists; each entry is the next ordinal, or None for a
    // bullet list.
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut heading_level: Option<u8> = None;
    let mut in_code = false;
    let mut in_quote = false;
    let mut in_item = false;

    // Table state
    let mut in_table = false;
    let mut in_table_head = false;
    let mut current_row: Vec<String> = Vec::new();
    let mut current_cell = String::new();
    let mut table_header: Vec<String> = Vec::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();

    let flush_inline = |inline: &mut String, blocks: &mut Vec<MdBlock>, quote: bool| {
        let trimmed = inline.trim();
        if !trimmed.is_empty() {
            blocks.push(if quote {
                MdBlock::Quote(trimmed.to_string())
            } else {
                MdBlock::Paragraph(trimmed.to_string())
            });
        }
        inline.clear();
    };

    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                flush_inline(&mut inline, &mut blocks, in_quote);
                in_code = true;
                code.clear();
                code_language = match kind {
                    CodeBlockKind::Fenced(info) => {
                        let lang = info.split_whitespace().next().unwrap_or("").to_string();
                        (!lang.is_empty()).then_some(lang)
                    }
                    CodeBlockKind::Indented => None,
                };
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code = false;
                blocks.push(MdBlock::Code {
                    language: code_language.take(),
                    text: code.trim_end_matches('\n').to_string(),
                });
                code.clear();
            }

            Event::Start(Tag::Heading { level, .. }) => {
                flush_inline(&mut inline, &mut blocks, in_quote);
                heading_level = Some(match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                });
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(level) = heading_level.take() {
                    let markup = inline.trim().to_string();
                    if !markup.is_empty() {
                        blocks.push(MdBlock::Heading { level, markup });
                    }
                    inline.clear();
                }
            }

            Event::Start(Tag::List(first)) => {
                // A nested list interrupts its parent item, whose text is
                // already buffered. Emit that item now, or it would be lost
                // when the item ends with an empty buffer.
                if in_item {
                    emit_item(&mut inline, &mut blocks, &mut lists);
                } else {
                    flush_inline(&mut inline, &mut blocks, in_quote);
                }
                lists.push(first);
            }
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                flush_inline(&mut inline, &mut blocks, in_quote);
                in_item = true;
            }
            Event::End(TagEnd::Item) => {
                in_item = false;
                emit_item(&mut inline, &mut blocks, &mut lists);
            }

            Event::Start(Tag::BlockQuote(_)) => {
                flush_inline(&mut inline, &mut blocks, in_quote);
                in_quote = true;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                flush_inline(&mut inline, &mut blocks, true);
                in_quote = false;
            }

            Event::Start(Tag::Paragraph) => {
                if !in_item {
                    flush_inline(&mut inline, &mut blocks, in_quote);
                }
            }
            Event::End(TagEnd::Paragraph) => {
                // Inside a list item the text belongs to the item, not a
                // paragraph of its own.
                if !in_item {
                    flush_inline(&mut inline, &mut blocks, in_quote);
                }
            }

            Event::Start(Tag::Emphasis) => {
                push_inline(&mut inline, &mut current_cell, in_table, "<i>")
            }
            Event::End(TagEnd::Emphasis) => {
                push_inline(&mut inline, &mut current_cell, in_table, "</i>")
            }
            Event::Start(Tag::Strong) => {
                push_inline(&mut inline, &mut current_cell, in_table, "<b>")
            }
            Event::End(TagEnd::Strong) => {
                push_inline(&mut inline, &mut current_cell, in_table, "</b>")
            }
            Event::Start(Tag::Strikethrough) => {
                push_inline(&mut inline, &mut current_cell, in_table, "<s>")
            }
            Event::End(TagEnd::Strikethrough) => {
                push_inline(&mut inline, &mut current_cell, in_table, "</s>")
            }

            Event::Start(Tag::Link { dest_url, .. }) => {
                let open = format!("<a href=\"{}\">", escape(&dest_url));
                push_inline(&mut inline, &mut current_cell, in_table, &open);
            }
            Event::End(TagEnd::Link) => {
                push_inline(&mut inline, &mut current_cell, in_table, "</a>")
            }

            Event::Code(text) => {
                // An inline code span belongs to whatever block is open — a
                // table cell as much as a paragraph. Routing it only to
                // `inline` is what pushed a table's first column out as a
                // paragraph *below* the table: those cells are usually code
                // spans, while the plain-text column stayed in place.
                let span = format!("<tt>{}</tt>", escape(&text));
                push_inline(&mut inline, &mut current_cell, in_table, &span);
            }
            Event::Text(text) => {
                if in_code {
                    code.push_str(&text);
                } else {
                    let escaped = escape(&text);
                    push_inline(&mut inline, &mut current_cell, in_table, &escaped);
                }
            }
            Event::SoftBreak => push_inline(&mut inline, &mut current_cell, in_table, " "),
            Event::HardBreak => push_inline(&mut inline, &mut current_cell, in_table, "\n"),
            Event::Rule => {
                flush_inline(&mut inline, &mut blocks, in_quote);
                blocks.push(MdBlock::Rule);
            }

            // Table events
            Event::Start(Tag::Table(_)) => {
                flush_inline(&mut inline, &mut blocks, in_quote);
                in_table = true;
                table_header.clear();
                table_rows.clear();
            }
            Event::End(TagEnd::Table) => {
                if !table_header.is_empty() || !table_rows.is_empty() {
                    blocks.push(MdBlock::Table {
                        header: table_header.clone(),
                        rows: table_rows.clone(),
                    });
                }
                in_table = false;
                table_header.clear();
                table_rows.clear();
            }
            Event::Start(Tag::TableHead) => {
                in_table_head = true;
                current_row.clear();
            }
            Event::End(TagEnd::TableHead) => {
                table_header = current_row.clone();
                in_table_head = false;
            }
            Event::Start(Tag::TableRow) => {
                current_row.clear();
            }
            Event::End(TagEnd::TableRow) => {
                if !in_table_head {
                    table_rows.push(current_row.clone());
                }
            }
            Event::Start(Tag::TableCell) => {
                current_cell.clear();
            }
            Event::End(TagEnd::TableCell) => {
                current_row.push(current_cell.trim().to_string());
            }

            // Raw HTML is shown as text: the agent's output is not trusted
            // markup, and Pango would reject most of it anyway.
            Event::Html(html) | Event::InlineHtml(html) => {
                let escaped = escape(&html);
                push_inline(&mut inline, &mut current_cell, in_table, &escaped);
            }
            _ => {}
        }
    }

    // A reply that is still streaming ends mid-block; show what there is.
    if in_code && !code.is_empty() {
        blocks.push(MdBlock::Code {
            language: code_language.take(),
            text: code.trim_end_matches('\n').to_string(),
        });
    } else {
        flush_inline(&mut inline, &mut blocks, in_quote);
    }

    blocks
}

/// Route inline markup to the buffer that the currently open block owns.
///
/// A table cell and a paragraph both collect inline markup, so every inline
/// event has to pick one. Routing only `Text` was not enough: a table cell
/// commonly holds a code span, an emphasis or a link, and anything that went
/// to the paragraph buffer instead ended up rendered after the table.
fn push_inline(inline: &mut String, cell: &mut String, in_table: bool, text: &str) {
    if in_table {
        cell.push_str(text);
    } else {
        inline.push_str(text);
    }
}

/// Emit the buffered text as a list item, advancing the ordinal.
///
/// Shared by `End(Item)` and by a nested list's start, which interrupts its
/// parent item before that item ends.
fn emit_item(inline: &mut String, blocks: &mut Vec<MdBlock>, lists: &mut [Option<u64>]) {
    let markup = inline.trim().to_string();
    inline.clear();
    if markup.is_empty() {
        return;
    }
    let depth = lists.len().saturating_sub(1);
    let marker = match lists.last_mut() {
        Some(Some(n)) => {
            let marker = format!("{n}.");
            *n += 1;
            marker
        }
        _ => "•".to_string(),
    };
    blocks.push(MdBlock::ListItem {
        marker,
        markup,
        depth,
    });
}

/// Escape text for Pango markup.
///
/// Pango fails to parse a label whose markup is malformed, which would blank
/// the message, so every piece of model output is escaped before insertion.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// Whether a document needs block rendering at all.
///
/// A plain one-paragraph reply is the common case and can skip the extra
/// widgets entirely.
pub fn is_plain(blocks: &[MdBlock]) -> bool {
    matches!(blocks, [MdBlock::Paragraph(_)] | [])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paragraphs(text: &str) -> Vec<String> {
        parse(text)
            .into_iter()
            .filter_map(|b| match b {
                MdBlock::Paragraph(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn plain_text_is_one_paragraph() {
        let blocks = parse("Just a sentence.");
        assert_eq!(blocks, vec![MdBlock::Paragraph("Just a sentence.".into())]);
        assert!(is_plain(&blocks));
    }

    #[test]
    fn inline_styles_become_pango_markup() {
        assert_eq!(
            paragraphs("**bold** and *italic* and `code`"),
            vec!["<b>bold</b> and <i>italic</i> and <tt>code</tt>"]
        );
    }

    /// Pango refuses to parse malformed markup and the label renders empty, so
    /// model output must always be escaped.
    #[test]
    fn markup_characters_in_text_are_escaped() {
        assert_eq!(
            paragraphs("use <Vec<T>> & \"quotes\""),
            vec!["use &lt;Vec&lt;T&gt;&gt; &amp; &quot;quotes&quot;"]
        );
    }

    #[test]
    fn code_spans_escape_their_contents() {
        assert_eq!(
            paragraphs("call `foo<&bar>` now"),
            vec!["call <tt>foo&lt;&amp;bar&gt;</tt> now"]
        );
    }

    #[test]
    fn fenced_code_keeps_its_language_and_text_verbatim() {
        let blocks = parse("before\n\n```rust\nfn main() {\n    let x = 1 < 2;\n}\n```\n\nafter");
        assert_eq!(
            blocks,
            vec![
                MdBlock::Paragraph("before".into()),
                MdBlock::Code {
                    language: Some("rust".into()),
                    // Code is verbatim: escaping happens at render time.
                    text: "fn main() {\n    let x = 1 < 2;\n}".into(),
                },
                MdBlock::Paragraph("after".into()),
            ]
        );
    }

    #[test]
    fn code_without_a_language_still_parses() {
        assert_eq!(
            parse("```\nplain\n```"),
            vec![MdBlock::Code {
                language: None,
                text: "plain".into()
            }]
        );
    }

    /// Replies arrive incrementally, so a half-written fence is normal.
    #[test]
    fn an_unterminated_code_fence_still_renders() {
        let blocks = parse("Here:\n\n```rust\nfn main() {");
        assert_eq!(
            blocks,
            vec![
                MdBlock::Paragraph("Here:".into()),
                MdBlock::Code {
                    language: Some("rust".into()),
                    text: "fn main() {".into()
                },
            ]
        );
    }

    #[test]
    fn unterminated_emphasis_renders_as_text() {
        // Must not produce unbalanced Pango tags.
        let out = paragraphs("this is **unfinished");
        assert_eq!(out, vec!["this is **unfinished"]);
    }

    #[test]
    fn headings_carry_their_level() {
        assert_eq!(
            parse("# Title\n\n## Sub"),
            vec![
                MdBlock::Heading {
                    level: 1,
                    markup: "Title".into()
                },
                MdBlock::Heading {
                    level: 2,
                    markup: "Sub".into()
                },
            ]
        );
    }

    #[test]
    fn bullet_lists_get_markers() {
        assert_eq!(
            parse("- one\n- two"),
            vec![
                MdBlock::ListItem {
                    marker: "•".into(),
                    markup: "one".into(),
                    depth: 0
                },
                MdBlock::ListItem {
                    marker: "•".into(),
                    markup: "two".into(),
                    depth: 0
                },
            ]
        );
    }

    #[test]
    fn ordered_lists_number_their_items() {
        let markers: Vec<String> = parse("1. a\n2. b\n3. c")
            .into_iter()
            .filter_map(|b| match b {
                MdBlock::ListItem { marker, .. } => Some(marker),
                _ => None,
            })
            .collect();
        assert_eq!(markers, vec!["1.", "2.", "3."]);
    }

    #[test]
    fn ordered_lists_respect_their_start() {
        let markers: Vec<String> = parse("5. five\n6. six")
            .into_iter()
            .filter_map(|b| match b {
                MdBlock::ListItem { marker, .. } => Some(marker),
                _ => None,
            })
            .collect();
        assert_eq!(markers, vec!["5.", "6."]);
    }

    #[test]
    fn nested_lists_report_their_depth() {
        let depths: Vec<usize> = parse("- outer\n  - inner")
            .into_iter()
            .filter_map(|b| match b {
                MdBlock::ListItem { depth, .. } => Some(depth),
                _ => None,
            })
            .collect();
        assert_eq!(depths, vec![0, 1]);
    }

    #[test]
    fn block_quotes_are_distinguished_from_paragraphs() {
        assert_eq!(parse("> quoted"), vec![MdBlock::Quote("quoted".into())]);
    }

    #[test]
    fn horizontal_rules_are_blocks() {
        let blocks = parse("a\n\n---\n\nb");
        assert_eq!(blocks[1], MdBlock::Rule);
    }

    #[test]
    fn links_become_pango_anchors_with_escaped_urls() {
        assert_eq!(
            paragraphs("see [docs](https://example.com/a?b=1&c=2)"),
            vec!["see <a href=\"https://example.com/a?b=1&amp;c=2\">docs</a>"]
        );
    }

    /// The agent's output is not trusted markup; raw HTML must not reach Pango.
    #[test]
    fn raw_html_is_shown_as_text() {
        let out = paragraphs("<script>alert(1)</script>");
        assert!(out[0].contains("&lt;script&gt;"), "{out:?}");
        assert!(!out[0].contains("<script>"), "{out:?}");
    }

    #[test]
    fn soft_breaks_join_lines_within_a_paragraph() {
        assert_eq!(paragraphs("one\ntwo"), vec!["one two"]);
    }

    #[test]
    fn empty_input_yields_no_blocks() {
        assert!(parse("").is_empty());
        assert!(parse("   \n\n  ").is_empty());
        assert!(is_plain(&parse("")));
    }

    #[test]
    fn a_document_with_structure_is_not_plain() {
        assert!(!is_plain(&parse("# Heading")));
        assert!(!is_plain(&parse("- item")));
        assert!(!is_plain(&parse("```\ncode\n```")));
        assert!(!is_plain(&parse("one\n\ntwo")));
    }

    /// Everything produced for a label must be parseable by Pango, or the
    /// message renders blank.
    #[test]
    fn generated_markup_is_balanced() {
        let samples = [
            "**bold** *it* `c` ~~s~~",
            "[a](http://x) and **[b](http://y)**",
            "mixed <tags> & **bold**",
        ];
        for sample in samples {
            for block in parse(sample) {
                let markup = match block {
                    MdBlock::Paragraph(m) | MdBlock::Quote(m) => m,
                    MdBlock::Heading { markup, .. } | MdBlock::ListItem { markup, .. } => markup,
                    _ => continue,
                };
                let opens = markup.matches('<').count();
                let closes = markup.matches('>').count();
                assert_eq!(opens, closes, "unbalanced angle brackets in {markup:?}");
            }
        }
    }

    #[test]
    fn tables_parse_into_blocks() {
        let markdown = r#"| Name | Age |
| ---- | --- |
| Alice | 30 |
| Bob | 25 |"#;

        let blocks = parse(markdown);
        assert_eq!(blocks.len(), 1);

        match &blocks[0] {
            MdBlock::Table { header, rows } => {
                assert_eq!(header, &vec!["Name".to_string(), "Age".to_string()]);
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0], vec!["Alice".to_string(), "30".to_string()]);
                assert_eq!(rows[1], vec!["Bob".to_string(), "25".to_string()]);
            }
            _ => panic!("expected Table block"),
        }
    }

    /// Regression: the reported table had a first column of inline code spans
    /// and a second of plain prose, and the code column rendered *below* the
    /// table as a paragraph. `Event::Code` wrote to the paragraph buffer
    /// unconditionally, so every cell holding a code span left its column
    /// empty and its text stranded after the table.
    #[test]
    fn a_code_span_stays_inside_its_table_cell() {
        let markdown = r#"| File | What differs |
| ---- | --- |
| `~/.pi/agent/mcp.json` | Only JSON key order |
| `~/.pi/agent/models.json` | A display name |"#;

        let blocks = parse(markdown);

        // The whole document is one table; nothing may leak out after it.
        assert_eq!(
            blocks.len(),
            1,
            "no block may follow the table: {blocks:#?}"
        );

        match &blocks[0] {
            MdBlock::Table { header, rows } => {
                assert_eq!(header.len(), 2);
                assert_eq!(
                    rows[0][0], "<tt>~/.pi/agent/mcp.json</tt>",
                    "first column must carry the code span, got {:?}",
                    rows[0][0]
                );
                assert_eq!(rows[0][1], "Only JSON key order");
                assert_eq!(rows[1][0], "<tt>~/.pi/agent/models.json</tt>");
            }
            _ => panic!("expected Table block, got {blocks:#?}"),
        }
    }

    /// Emphasis, links and strikethrough live inside cells too.
    #[test]
    fn other_inline_styles_stay_inside_the_cell() {
        let markdown = r#"| A | B |
| --- | --- |
| **bold** | [link](http://x) |
| ~~gone~~ | *it* |"#;

        let blocks = parse(markdown);
        assert_eq!(blocks.len(), 1, "nothing may leak out: {blocks:#?}");

        match &blocks[0] {
            MdBlock::Table { rows, .. } => {
                assert_eq!(rows[0][0], "<b>bold</b>");
                assert_eq!(rows[0][1], "<a href=\"http://x\">link</a>");
                assert_eq!(rows[1][0], "<s>gone</s>");
                assert_eq!(rows[1][1], "<i>it</i>");
            }
            _ => panic!("expected Table block"),
        }
    }
}
