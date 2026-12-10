//! Rules for one project's agent.
//!
//! The global rules in Settings say what is true of every project ("answer in
//! English"). These say what is true of *this* repository — its conventions,
//! what not to touch, which commands to prefer — and they are **added to**
//! the global ones rather than replacing them, so a project does not have to
//! restate everything.
//!
//! That additive behaviour is a measurement, not an assumption: against pi
//! 1.8.0, two `--append-system-prompt` flags both reach the model (asked with
//! one rule demanding "ALPHA" and another demanding "BETA", the reply
//! contained both).

use adw::prelude::*;

/// Show the editor for `project`'s rules, calling `on_save` with the new
/// value — `None` when the box is left empty, which means "no project rules"
/// rather than an empty instruction block.
pub fn present(
    parent: &impl IsA<gtk::Widget>,
    project_name: &str,
    current: Option<&str>,
    global: Option<&str>,
    on_save: impl Fn(Option<String>) + 'static,
) {
    let page = adw::PreferencesPage::new();

    let group = adw::PreferencesGroup::builder()
        .title(format!("Rules for {project_name}"))
        .description(
            "Added to the system prompt for this project only, on top of the global \
             agent rules. Takes effect the next time this project's agent starts.",
        )
        .build();

    let view = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .accepts_tab(false)
        .top_margin(8)
        .bottom_margin(8)
        .left_margin(8)
        .right_margin(8)
        .build();
    view.buffer().set_text(current.unwrap_or(""));

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(140)
        .max_content_height(320)
        .propagate_natural_height(true)
        .child(&view)
        .css_classes(["card"])
        .build();
    group.add(&scroller);
    page.add(&group);

    // What is already in force, shown rather than described: "on top of the
    // global rules" means nothing if the reader cannot see what those are,
    // and the two together are what the model will actually be told.
    let inherited = adw::PreferencesGroup::builder()
        .title("Global rules, also applied")
        .build();
    inherited.add(
        &gtk::Label::builder()
            .label(match global {
                Some(rules) if !rules.trim().is_empty() => rules.trim().to_string(),
                _ => "None set. Add them in Settings.".to_string(),
            })
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(8)
            .margin_end(8)
            .css_classes(["dim-label", "caption"])
            .build(),
    );
    page.add(&inherited);

    let dialog = adw::PreferencesDialog::builder()
        .title("Project Rules")
        .build();
    dialog.add(&page);

    // Saved on close, not on every keystroke: this is prose being composed,
    // and writing `projects.toml` per character would be a file write per
    // letter. Unlike Settings there is exactly one field, so there is no
    // half-applied state to worry about.
    dialog.connect_closed(move |_| {
        let buffer = view.buffer();
        let (start, end) = buffer.bounds();
        let text = buffer.text(&start, &end, false).to_string();
        on_save(rules_value(&text));
    });

    dialog.present(Some(parent));
}

/// What to store for the text in the box.
///
/// Blank means *no rules*, not an empty instruction block: an empty
/// `--append-system-prompt` would spend tokens saying nothing and would make
/// "has this project got rules?" unanswerable from the registry.
pub fn rules_value(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_means_no_rules_rather_than_empty_rules() {
        assert_eq!(rules_value(""), None);
        assert_eq!(rules_value("   \n\t "), None);
    }

    #[test]
    fn surrounding_whitespace_is_not_part_of_the_rules() {
        // The box is a text view; a trailing newline from pressing Enter is
        // not an instruction.
        assert_eq!(
            rules_value("\n  Prefer ripgrep over grep.\n\n"),
            Some("Prefer ripgrep over grep.".to_string())
        );
    }
}
