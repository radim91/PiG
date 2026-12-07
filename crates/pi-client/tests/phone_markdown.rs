//! The phone page's markdown renderer, driven through `node`.
//!
//! The renderer lives in `phone.html` because the page must work with no
//! internet and must not tell a third party when the user reads their chats
//! (AGENTS.md § Phone bridge). That puts it outside Rust's test tooling, so
//! the function is extracted from the page and run under `node` — which is
//! installed wherever `pi` is, since `pi` is a Node program.
//!
//! Skipped, loudly, when `node` is missing: a renderer that silently stops
//! being tested is how the escaping below rots.

use std::io::Write;
use std::process::Command;

const PAGE: &str = include_str!("../src/bridge/phone.html");

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Run `renderMarkdown` from the page against `input`.
fn render(input: &str) -> String {
    // Everything between the escaping helper and the next unrelated function:
    // the renderer is self-contained by construction, so if this slice stops
    // compiling under node the page is broken too.
    let start = PAGE
        .find("function escapeHtml")
        .expect("phone.html defines escapeHtml");
    let end = PAGE
        .find("function note(text, warn)")
        .expect("phone.html defines note()");
    let source = &PAGE[start..end];

    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("render.js");
    let mut file = std::fs::File::create(&script).expect("write script");
    write!(
        file,
        "{source}\nconst input = JSON.parse(process.argv[2]);\
         \nprocess.stdout.write(renderMarkdown(input));\n"
    )
    .expect("write script body");

    let out = Command::new("node")
        .arg(&script)
        .arg(serde_json::to_string(input).expect("encode input"))
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "node failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf-8 output")
}

macro_rules! require_node {
    () => {
        if !node_available() {
            eprintln!("skipping: `node` is not installed");
            return;
        }
    };
}

#[test]
fn the_page_carries_its_own_renderer() {
    // No CDN, no script tag pointing anywhere: the phone reaches this page
    // over the LAN with no internet guaranteed, and a fetched script would
    // tell a third party when and from where the chats are read.
    assert!(PAGE.contains("function renderMarkdown"));
    assert!(
        !PAGE.contains("src=\"http"),
        "the page must not load anything from the network"
    );
}

#[test]
fn structure_becomes_structure() {
    require_node!();
    let html = render(
        "# Title\n\nA paragraph with **bold**, *em* and `code`.\n\n\
         - one\n- two\n\n1. first\n2. second\n\n> quoted\n\n---\n",
    );
    for expected in [
        "<h1>Title</h1>",
        "<strong>bold</strong>",
        "<em>em</em>",
        "<code>code</code>",
        "<ul><li>one</li><li>two</li></ul>",
        "<ol><li>first</li><li>second</li></ol>",
        "<blockquote>",
        "<hr>",
    ] {
        assert!(html.contains(expected), "missing {expected} in {html}");
    }
    // The source markers themselves must be gone; seeing them is the bug this
    // renderer exists for.
    assert!(!html.contains("**bold**"));
    assert!(!html.contains("# Title"));
}

#[test]
fn a_fenced_block_keeps_its_text_and_names_its_language() {
    require_node!();
    let html = render("```rust\nfn main() {\n    let x = 1 < 2;\n}\n```\n");
    assert!(html.contains("<pre>"), "{html}");
    assert!(html.contains("class=\"lang\">rust<"), "{html}");
    // Indentation and the comparison survive, the latter escaped.
    assert!(html.contains("    let x = 1 &lt; 2;"), "{html}");
}

#[test]
fn markup_inside_a_code_span_is_not_emphasis() {
    require_node!();
    let html = render("Use `a ** b` and `__init__` verbatim.");
    assert!(html.contains("<code>a ** b</code>"), "{html}");
    assert!(html.contains("<code>__init__</code>"), "{html}");
    assert!(!html.contains("<strong>"), "{html}");
}

#[test]
fn model_output_cannot_inject_html() {
    require_node!();
    // The whole reason escaping happens before any markup is produced.
    let html = render("<script>alert(1)</script> and <img src=x onerror=alert(2)>");
    assert!(!html.contains("<script>"), "{html}");
    assert!(!html.contains("<img"), "{html}");
    assert!(html.contains("&lt;script&gt;"), "{html}");
}

#[test]
fn only_safe_link_schemes_become_links() {
    require_node!();
    let html = render("[ok](https://example.com) [no](javascript:alert(1))");
    assert!(html.contains("<a href=\"https://example.com\""), "{html}");
    assert!(!html.contains("javascript:alert(1)\""), "{html}");
    assert!(!html.contains("<a href=\"javascript"), "{html}");
}

#[test]
fn an_unclosed_fence_still_renders_as_code() {
    require_node!();
    // The normal state of a streaming reply: the closing fence has not
    // arrived yet, and the half-written block must not vanish.
    let html = render("Here:\n\n```python\nprint(1)\n");
    assert!(html.contains("<pre>"), "{html}");
    assert!(html.contains("print(1)"), "{html}");
}

#[test]
fn a_table_needs_its_separator_row() {
    require_node!();
    let table = render("| a | b |\n|---|---|\n| 1 | 2 |\n");
    assert!(table.contains("<table>"), "{table}");
    assert!(table.contains("<th>a</th>"), "{table}");
    assert!(table.contains("<td>2</td>"), "{table}");

    // Pipes in ordinary prose are ordinary prose.
    let prose = render("a | b is a choice\n");
    assert!(!prose.contains("<table>"), "{prose}");
}

#[test]
fn plain_prose_keeps_its_line_breaks() {
    require_node!();
    // A reply that is not markdown at all must still read as it was written,
    // which is what `pre-wrap` used to do for everything.
    let html = render("line one\nline two\n");
    assert!(html.contains("line one<br>line two"), "{html}");
}
