//! The model providers dialog.
//!
//! Lists what `~/.pi/agent/models.json` defines and adds new OpenAI-compatible
//! providers. Reached from the primary menu rather than the details panel:
//! providers are global configuration, not a property of the open project.
//!
//! Editing and removing are deliberately absent for now. Removal in
//! particular needs care — a project can pin a model in `projects.toml`, and
//! deleting it out from under one leaves that project pointing at nothing.

use adw::prelude::*;
use gtk::glib;

use pi_client::project::providers::{ModelEntry, NewProvider, Provider, APIS};

/// What the user asked for.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderAction {
    /// Write this provider and restart the project's child so pi re-reads the
    /// file, which it only does at startup.
    Add(Box<NewProvider>),
}

/// Show the dialog. `on_action` fires once the user confirms a new provider.
pub fn present<F>(parent: &impl IsA<gtk::Widget>, providers: &[Provider], on_action: F)
where
    F: Fn(ProviderAction) + Clone + 'static,
{
    let dialog = adw::Dialog::builder()
        .title("Model Providers")
        .content_width(620)
        .content_height(640)
        .build();

    let page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();

    page.append(&existing_section(providers));
    page.append(&add_section(&dialog, providers, on_action));

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&page)
        .build();

    let toolbar = adw::ToolbarView::builder().content(&scroller).build();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(parent));
}

/// The providers already configured, read-only.
fn existing_section(providers: &[Provider]) -> gtk::Widget {
    let group = adw::PreferencesGroup::builder()
        .title("Configured")
        .description("Defined in ~/.pi/agent/models.json, shared with the Pi terminal")
        .build();

    if providers.is_empty() {
        let row = adw::ActionRow::builder()
            .title("No providers yet")
            .subtitle("Only the models built into Pi are available")
            .build();
        group.add(&row);
        return group.upcast();
    }

    for provider in providers {
        let models = provider.models.len();
        let row = adw::ExpanderRow::builder()
            .title(glib::markup_escape_text(&provider.id))
            .subtitle(glib::markup_escape_text(&format!(
                "{} · {model_word}",
                provider.base_url.as_deref().unwrap_or("built-in override"),
                model_word = if models == 1 {
                    "1 model".to_string()
                } else {
                    format!("{models} models")
                }
            )))
            .build();

        // Where the key comes from is the thing people get wrong, so it is
        // stated rather than left to be inferred from the raw value.
        if let Some(key) = &provider.api_key {
            let detail = if provider.key_from_environment() {
                format!("API key from the environment variable {key}")
            } else if let Some(command) = key.strip_prefix('!') {
                format!("API key from the command {command}")
            } else {
                "API key stored in models.json".to_string()
            };
            row.add_row(&detail_row(&detail));
        }

        for model in &provider.models {
            let label = match (&model.name, model.context_window) {
                (Some(name), Some(ctx)) => format!("{name} — {ctx} tokens"),
                (Some(name), None) => name.clone(),
                (None, Some(ctx)) => format!("{} — {ctx} tokens", model.id),
                (None, None) => model.id.clone(),
            };
            row.add_row(&detail_row(&format!("{} · {label}", model.id)));
        }

        group.add(&row);
    }
    group.upcast()
}

fn detail_row(text: &str) -> adw::ActionRow {
    adw::ActionRow::builder()
        .title(glib::markup_escape_text(text))
        .css_classes(["dim-label"])
        .build()
}

/// The form for adding one.
fn add_section<F>(dialog: &adw::Dialog, existing: &[Provider], on_action: F) -> gtk::Widget
where
    F: Fn(ProviderAction) + Clone + 'static,
{
    let group = adw::PreferencesGroup::builder()
        .title("Add a provider")
        .description("Any OpenAI-compatible endpoint — a local llama.cpp server, or a hosted API.")
        .build();

    let id = adw::EntryRow::builder().title("Name").build();
    let base_url = adw::EntryRow::builder()
        .title("Base URL")
        .text("http://127.0.0.1:8080/v1")
        .build();

    let api = adw::ComboRow::builder()
        .title("API")
        .model(&gtk::StringList::new(APIS))
        .build();

    // Environment variable first: a literal key would sit in a plain-text
    // file that the Pi CLI also reads. "None" is the common case for a local
    // server, which needs no key at all.
    let key_kind = adw::ComboRow::builder()
        .title("API key")
        .model(&gtk::StringList::new(&[
            "None (local server)",
            "From an environment variable",
            "Stored in models.json",
        ]))
        .build();
    let key_value = adw::EntryRow::builder().title("Variable name").build();
    key_value.set_visible(false);

    let models = adw::EntryRow::builder().title("Model ids").text("").build();
    let models_hint = adw::ActionRow::builder()
        .title("One per line, or separated by commas")
        .css_classes(["dim-label"])
        .build();

    {
        let key_value = key_value.clone();
        key_kind.connect_selected_notify(move |row| {
            match row.selected() {
                0 => key_value.set_visible(false),
                1 => {
                    key_value.set_title("Variable name");
                    key_value.set_visible(true);
                }
                _ => {
                    key_value.set_title("Key");
                    key_value.set_visible(true);
                }
            };
        });
    }

    group.add(&id);
    group.add(&base_url);
    group.add(&api);
    group.add(&key_kind);
    group.add(&key_value);
    group.add(&models);
    group.add(&models_hint);

    // Says what will happen before it happens: the child restarts, which
    // interrupts whatever the agent is doing.
    let note = gtk::Label::builder()
        .label(
            "Pi reads models.json only when it starts, so this project's \
             connection restarts and a running task is interrupted.",
        )
        .xalign(0.0)
        .wrap(true)
        .margin_top(6)
        .css_classes(["dim-label", "caption"])
        .build();

    let error = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .css_classes(["error", "caption"])
        .build();

    let add = gtk::Button::builder()
        .label("Add Provider")
        .halign(gtk::Align::End)
        .margin_top(6)
        .css_classes(["suggested-action"])
        .build();

    {
        let existing = existing.to_vec();
        let dialog = dialog.clone();
        let (id, base_url, api, key_kind, key_value, models, error) = (
            id.clone(),
            base_url.clone(),
            api.clone(),
            key_kind.clone(),
            key_value.clone(),
            models.clone(),
            error.clone(),
        );
        add.connect_clicked(move |_| {
            let api_key = match key_kind.selected() {
                0 => String::new(),
                1 => format!("${}", key_value.text().trim().trim_start_matches('$')),
                _ => key_value.text().trim().to_string(),
            };
            let candidate = NewProvider {
                id: id.text().trim().to_string(),
                base_url: base_url.text().trim().to_string(),
                api: APIS
                    .get(api.selected() as usize)
                    .copied()
                    .unwrap_or_default()
                    .to_string(),
                api_key,
                models: parse_models(&models.text()),
            };

            // Validated here as well as before the write: showing the reason
            // in the form beats a toast after the dialog has closed.
            if let Err(e) = pi_client::project::providers::validate(&candidate, &existing) {
                error.set_label(&e.to_string());
                error.set_visible(true);
                return;
            }
            error.set_visible(false);
            on_action(ProviderAction::Add(Box::new(candidate)));
            dialog.close();
        });
    }

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(0)
        .build();
    body.append(&group);
    body.append(&note);
    body.append(&error);
    body.append(&add);
    body.upcast()
}

/// Split the model-ids field into entries.
///
/// Accepts newlines or commas because both are natural to type, and an
/// `EntryRow` is single-line: pasting a comma-separated list is how this will
/// usually be filled in.
pub fn parse_models(text: &str) -> Vec<ModelEntry> {
    text.split(['\n', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|id| ModelEntry {
            id: id.to_string(),
            name: None,
            context_window: None,
            reasoning: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_split_on_commas_and_newlines() {
        let got = parse_models("a, b\nc");
        assert_eq!(
            got.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
    }

    #[test]
    fn blank_entries_are_dropped() {
        // Trailing separators are normal when typing a list.
        assert!(parse_models("  ").is_empty());
        assert_eq!(parse_models("a,,b,").len(), 2);
    }

    #[test]
    fn surrounding_whitespace_is_trimmed() {
        assert_eq!(parse_models("  spaced  ")[0].id, "spaced");
    }
}
