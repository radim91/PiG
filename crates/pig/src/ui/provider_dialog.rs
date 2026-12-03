//! The model providers dialog.
//!
//! Lists what `~/.pi/agent/models.json` defines and adds new OpenAI-compatible
//! providers. Reached from the primary menu rather than the details panel:
//! providers are global configuration, not a property of the open project.
//!
//! Only providers defined here can be edited or removed. A built-in's entry
//! merely overrides parts of a provider pi already knows, so "removing" it
//! would mean something else entirely.
//!
//! Removal asks the caller to check references first: a project can pin a
//! model in `projects.toml`, and deleting it leaves that project pointing at
//! nothing, which pi resolves silently.

use adw::prelude::*;
use gtk::glib;

use pi_client::project::providers::{ModelEntry, NewProvider, Provider, APIS};

/// What the user asked for.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderAction {
    /// Write this provider and restart the project's child so pi re-reads the
    /// file, which it only does at startup.
    Add(Box<NewProvider>),
    /// Replace a provider's fields. The id cannot change — it is half of
    /// every `provider/model` reference elsewhere.
    Update(Box<NewProvider>),
    /// Remove a provider, after the caller has checked what still points at
    /// it.
    Remove(String),
    /// Ask whether the endpoint is reachable and the key accepted, before
    /// committing to a write and a restart.
    Test { base_url: String, api_key: String },
}

/// Show the dialog. `on_action` fires once the user confirms a new provider.
pub fn present<F>(parent: &impl IsA<gtk::Widget>, providers: &[Provider], on_action: F) -> Status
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

    page.append(&existing_section(&dialog, providers, on_action.clone()));
    let (form, status) = add_section(&dialog, providers, on_action);
    page.append(&form);

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&page)
        .build();

    let toolbar = adw::ToolbarView::builder().content(&scroller).build();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(parent));
    status
}

/// A handle for reporting a connection test back into the open dialog.
///
/// The test is asynchronous and runs off the UI thread, so the caller needs a
/// way to answer a dialog that may since have been closed. Updating a
/// detached widget is harmless, which is why no liveness check is needed.
#[derive(Clone)]
pub struct Status {
    label: gtk::Label,
    button: gtk::Button,
}

impl Status {
    /// Show that a test is running.
    pub fn testing(&self) {
        self.button.set_sensitive(false);
        self.label.set_css_classes(&["dim-label", "caption"]);
        self.label.set_label("Testing…");
        self.label.set_visible(true);
    }

    /// Show the outcome.
    pub fn result(&self, ok: bool, message: &str) {
        self.button.set_sensitive(true);
        self.label
            .set_css_classes(&[if ok { "success" } else { "error" }, "caption"]);
        self.label.set_label(message);
        self.label.set_visible(true);
    }
}

/// The providers already configured, each with its own controls.
fn existing_section<F>(dialog: &adw::Dialog, providers: &[Provider], on_action: F) -> gtk::Widget
where
    F: Fn(ProviderAction) + Clone + 'static,
{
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

        // Only a provider defined here can be changed. A built-in's entry
        // overrides parts of something pi already knows, so editing it as if
        // it were a whole provider would write nonsense.
        if provider.custom {
            let buttons = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(6)
                .valign(gtk::Align::Center)
                .build();

            let edit = gtk::Button::builder()
                .icon_name("document-edit-symbolic")
                .tooltip_text("Edit")
                .css_classes(["flat", "circular"])
                .build();
            {
                let (dialog, provider, on_action) =
                    (dialog.clone(), provider.clone(), on_action.clone());
                edit.connect_clicked(move |_| {
                    edit_dialog(&dialog, &provider, on_action.clone());
                });
            }

            let remove = gtk::Button::builder()
                .icon_name("user-trash-symbolic")
                .tooltip_text("Remove")
                .css_classes(["flat", "circular"])
                .build();
            {
                let (dialog, id, on_action) =
                    (dialog.clone(), provider.id.clone(), on_action.clone());
                remove.connect_clicked(move |_| {
                    on_action(ProviderAction::Remove(id.clone()));
                    dialog.close();
                });
            }

            buttons.append(&edit);
            buttons.append(&remove);
            row.add_suffix(&buttons);
        }

        group.add(&row);
    }
    group.upcast()
}

/// A sheet for changing one provider.
///
/// The id is shown but not editable: it is half of every `provider/model`
/// reference in projects.toml, PiG's defaults and pi's settings, so a rename
/// would orphan all of them silently.
fn edit_dialog<F>(parent: &adw::Dialog, provider: &Provider, on_action: F)
where
    F: Fn(ProviderAction) + Clone + 'static,
{
    let sheet = adw::Dialog::builder()
        .title(format!("Edit {}", provider.id))
        .content_width(560)
        .build();

    let group = adw::PreferencesGroup::builder().build();

    let id_row = adw::ActionRow::builder()
        .title("Name")
        .subtitle(glib::markup_escape_text(&provider.id))
        .build();
    id_row.set_sensitive(false);

    let base_url = adw::EntryRow::builder()
        .title("Base URL")
        .text(provider.base_url.clone().unwrap_or_default())
        .build();

    let api = adw::ComboRow::builder()
        .title("API")
        .model(&gtk::StringList::new(APIS))
        .build();
    if let Some(current) = provider.api.as_deref() {
        if let Some(i) = APIS.iter().position(|a| *a == current) {
            api.set_selected(i as u32);
        }
    }

    // Pre-selected from what is already there, so an edit that does not touch
    // the key leaves it exactly as it was.
    let key_kind = adw::ComboRow::builder()
        .title("API key")
        .model(&gtk::StringList::new(&[
            "None (local server)",
            "From an environment variable",
            "Stored in models.json",
        ]))
        .build();
    let key_value = adw::EntryRow::builder().title("Variable name").build();
    match provider.api_key.as_deref() {
        None | Some("") => {
            key_kind.set_selected(0);
            key_value.set_visible(false);
        }
        Some(key) if key.starts_with('$') => {
            key_kind.set_selected(1);
            key_value.set_text(key.trim_start_matches('$'));
        }
        Some(key) => {
            key_kind.set_selected(2);
            key_value.set_title("Key");
            key_value.set_text(key);
        }
    }
    {
        let key_value = key_value.clone();
        key_kind.connect_selected_notify(move |row| match row.selected() {
            0 => key_value.set_visible(false),
            1 => {
                key_value.set_title("Variable name");
                key_value.set_visible(true);
            }
            _ => {
                key_value.set_title("Key");
                key_value.set_visible(true);
            }
        });
    }

    let models = adw::EntryRow::builder()
        .title("Model ids")
        .text(
            provider
                .models
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        )
        .build();

    group.add(&id_row);
    group.add(&base_url);
    group.add(&api);
    group.add(&key_kind);
    group.add(&key_value);
    group.add(&models);

    let error = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .css_classes(["error", "caption"])
        .build();

    let save = gtk::Button::builder()
        .label("Save")
        .halign(gtk::Align::End)
        .margin_top(6)
        .css_classes(["suggested-action"])
        .build();
    {
        let (sheet, parent, id) = (sheet.clone(), parent.clone(), provider.id.clone());
        let (base_url, api, key_kind, key_value, models, error) = (
            base_url.clone(),
            api.clone(),
            key_kind.clone(),
            key_value.clone(),
            models.clone(),
            error.clone(),
        );
        save.connect_clicked(move |_| {
            let edited = NewProvider {
                id: id.clone(),
                base_url: base_url.text().trim().to_string(),
                api: APIS
                    .get(api.selected() as usize)
                    .copied()
                    .unwrap_or_default()
                    .to_string(),
                api_key: compose_key(key_kind.selected(), &key_value.text()),
                models: parse_models(&models.text()),
            };
            // Validated against nothing: the id is unchanged, so the only
            // rules that can fail here are the shape ones.
            if let Err(e) = pi_client::project::providers::validate(&edited, &[]) {
                error.set_label(&e.to_string());
                error.set_visible(true);
                return;
            }
            on_action(ProviderAction::Update(Box::new(edited)));
            sheet.close();
            parent.close();
        });
    }

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(0)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    body.append(&group);
    body.append(&error);
    body.append(&save);

    let toolbar = adw::ToolbarView::builder().content(&body).build();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    sheet.set_child(Some(&toolbar));
    sheet.present(Some(parent));
}

fn detail_row(text: &str) -> adw::ActionRow {
    adw::ActionRow::builder()
        .title(glib::markup_escape_text(text))
        .css_classes(["dim-label"])
        .build()
}

/// The form for adding one.
fn add_section<F>(
    dialog: &adw::Dialog,
    existing: &[Provider],
    on_action: F,
) -> (gtk::Widget, Status)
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

    // Testing before writing matters because the write is followed by a
    // child restart: without it a typo in the URL only shows up at the next
    // prompt, after the connection has already been torn down and rebuilt.
    let test = gtk::Button::builder()
        .label("Test Connection")
        .css_classes(["flat"])
        .build();

    let add = gtk::Button::builder()
        .label("Add Provider")
        .css_classes(["suggested-action"])
        .build();

    let status = Status {
        label: gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .hexpand(true)
            .visible(false)
            .build(),
        button: test.clone(),
    };

    {
        let (base_url, key_kind, key_value, on_action) = (
            base_url.clone(),
            key_kind.clone(),
            key_value.clone(),
            on_action.clone(),
        );
        let status = status.clone();
        test.connect_clicked(move |_| {
            status.testing();
            on_action(ProviderAction::Test {
                base_url: base_url.text().trim().to_string(),
                api_key: compose_key(key_kind.selected(), &key_value.text()),
            });
        });
    }

    let actions = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .margin_top(6)
        .build();
    actions.append(&status.label);
    actions.append(&test);
    actions.append(&add);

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
            let api_key = compose_key(key_kind.selected(), &key_value.text());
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
    body.append(&actions);
    (body.upcast(), status)
}

/// Turn the key-kind choice and its field into an `apiKey` value.
///
/// Kept separate so the exact spelling — including the `$` a user may or may
/// not type themselves — can be tested without a dialog.
pub fn compose_key(kind: u32, value: &str) -> String {
    match kind {
        0 => String::new(),
        1 => {
            let name = value.trim().trim_start_matches('$');
            if name.is_empty() {
                String::new()
            } else {
                format!("${name}")
            }
        }
        _ => value.trim().to_string(),
    }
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

    #[test]
    fn a_variable_key_gets_exactly_one_dollar() {
        // The user may or may not type the $ themselves.
        assert_eq!(compose_key(1, "MY_KEY"), "$MY_KEY");
        assert_eq!(compose_key(1, "$MY_KEY"), "$MY_KEY");
        assert_eq!(compose_key(1, "  MY_KEY  "), "$MY_KEY");
    }

    #[test]
    fn no_key_and_an_empty_variable_both_mean_no_key() {
        // A lone "$" would be written to the file and resolve to nothing.
        assert_eq!(compose_key(0, "ignored"), "");
        assert_eq!(compose_key(1, ""), "");
        assert_eq!(compose_key(1, "$"), "");
    }

    #[test]
    fn a_literal_key_is_passed_through() {
        assert_eq!(compose_key(2, " sk-abc "), "sk-abc");
    }
}
