//! Global defaults: the model and approval mode new chats start with.
//!
//! These are the `[defaults]` of `config.toml`, which a project inherits
//! unless it overrides them. Editing them here rather than only in the file
//! matters because both are answers to "what do I get when I start
//! something new" — a question the UI was previously silent about.

use adw::prelude::*;
use pi_client::project::policy::DefaultPolicy;

/// What the user chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// `provider/model-id`, or `None` to leave pi's own default alone.
    pub model: Option<String>,
    pub permission_policy: DefaultPolicy,
    pub notify_on_finish: bool,
    /// Extra instructions appended to every agent's system prompt.
    pub agent_rules: Option<String>,
}

/// The three approval modes, in the order the composer offers them.
const POLICIES: [DefaultPolicy; 3] = [
    DefaultPolicy::Ask,
    DefaultPolicy::AllowProject,
    DefaultPolicy::Deny,
];

/// Label for "leave pi's own default alone".
///
/// Offered explicitly rather than as an empty row: a blank entry reads as a
/// configuration that failed to load.
const NO_MODEL: &str = "Pi's own default";

/// Show the settings dialog.
///
/// `models` is what the connected project reported, so the list is what pi
/// will actually accept. It may be empty — no project has been opened yet —
/// in which case the current value is still offered so saving cannot silently
/// discard it.
pub fn present(
    parent: &impl IsA<gtk::Widget>,
    current: &Settings,
    models: &[String],
    on_save: impl Fn(Settings) + 'static,
) {
    let page = adw::PreferencesPage::new();

    let group = adw::PreferencesGroup::builder()
        .title("New chats")
        .description("Defaults for projects that do not override them")
        .build();

    // The current value first, so a model from a provider that is not
    // reachable right now is still selectable and cannot be lost by opening
    // this dialog and pressing Save.
    let mut choices: Vec<String> = vec![NO_MODEL.to_string()];
    if let Some(model) = &current.model {
        choices.push(model.clone());
    }
    for model in models {
        if !choices.iter().any(|c| c == model) {
            choices.push(model.clone());
        }
    }

    let model_list: Vec<&str> = choices.iter().map(String::as_str).collect();
    let model_row = adw::ComboRow::builder()
        .title("Model")
        .subtitle("Used by a new chat until the project sets its own")
        .model(&gtk::StringList::new(&model_list))
        .build();
    let selected = current
        .model
        .as_ref()
        .and_then(|m| choices.iter().position(|c| c == m))
        .unwrap_or(0);
    model_row.set_selected(selected as u32);
    group.add(&model_row);

    let policy_labels: Vec<&str> = POLICIES.iter().map(|p| p.description()).collect();
    let policy_row = adw::ComboRow::builder()
        .title("Tool approval")
        .subtitle("Which permission mode a chat starts in")
        .model(&gtk::StringList::new(&policy_labels))
        .build();
    policy_row.set_selected(
        POLICIES
            .iter()
            .position(|p| *p == current.permission_policy)
            .unwrap_or(0) as u32,
    );
    group.add(&policy_row);

    let notify_row = adw::SwitchRow::builder()
        .title("Notify when a run finishes")
        .subtitle("Only when the chat is not already on screen")
        .active(current.notify_on_finish)
        .build();
    group.add(&notify_row);
    page.add(&group);

    // Its own group: this is a block of prose, not a one-line preference,
    // and sitting under the combos it read as another of them.
    let rules_group = adw::PreferencesGroup::builder()
        .title("Agent rules")
        .description(
            "Appended to the system prompt of every project, e.g. \"Always reply in English\". \
             Takes effect the next time a project's agent starts.",
        )
        .build();

    let rules_view = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .accepts_tab(false)
        .top_margin(8)
        .bottom_margin(8)
        .left_margin(8)
        .right_margin(8)
        .build();
    rules_view
        .buffer()
        .set_text(current.agent_rules.as_deref().unwrap_or(""));

    let rules_scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(90)
        .max_content_height(220)
        .propagate_natural_height(true)
        .child(&rules_view)
        .css_classes(["card"])
        .build();
    rules_group.add(&rules_scroller);
    page.add(&rules_group);

    let dialog = adw::PreferencesDialog::builder().title("Settings").build();
    dialog.add(&page);

    // Applied on change rather than behind a Save button: these are three
    // independent preferences, not a form, and a dialog with no commit step
    // cannot be dismissed with unsaved edits.
    let apply = {
        let model_row = model_row.clone();
        let policy_row = policy_row.clone();
        let notify_row = notify_row.clone();
        let rules_view = rules_view.clone();
        let choices = choices.clone();
        move || {
            let model = choices
                .get(model_row.selected() as usize)
                .filter(|c| c.as_str() != NO_MODEL)
                .cloned();
            let buffer = rules_view.buffer();
            let (start, end) = buffer.bounds();
            let rules = buffer.text(&start, &end, false).to_string();
            let rules = rules.trim();

            on_save(Settings {
                model,
                // Blank means "no rules", not an empty instruction block.
                agent_rules: (!rules.is_empty()).then(|| rules.to_string()),
                permission_policy: POLICIES
                    .get(policy_row.selected() as usize)
                    .copied()
                    .unwrap_or(DefaultPolicy::Ask),
                notify_on_finish: notify_row.is_active(),
            });
        }
    };

    let apply = std::rc::Rc::new(apply);
    model_row.connect_selected_notify({
        let apply = apply.clone();
        move |_| apply()
    });
    policy_row.connect_selected_notify({
        let apply = apply.clone();
        move |_| apply()
    });
    notify_row.connect_active_notify({
        let apply = apply.clone();
        move |_| apply()
    });
    // Saved as it is typed, like the rest of the dialog. Cheap: a config
    // write is a few hundred bytes, and the alternative is a Save button
    // that only this one field would need.
    rules_view.buffer().connect_changed({
        let apply = apply.clone();
        move |_| apply()
    });

    dialog.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_policy_has_a_distinct_description() {
        // The combo shows descriptions, so two modes reading alike would be
        // unpickable.
        let mut seen: Vec<&str> = POLICIES.iter().map(|p| p.description()).collect();
        seen.sort_unstable();
        let before = seen.len();
        seen.dedup();
        assert_eq!(seen.len(), before, "two policies describe themselves alike");
    }

    #[test]
    fn the_composer_and_settings_offer_the_same_modes() {
        // Both edit the same field; a mode missing from one is a mode the
        // user cannot get back to.
        assert_eq!(POLICIES.len(), 3);
        assert!(POLICIES.contains(&DefaultPolicy::Ask));
        assert!(POLICIES.contains(&DefaultPolicy::AllowProject));
        assert!(POLICIES.contains(&DefaultPolicy::Deny));
    }
}
