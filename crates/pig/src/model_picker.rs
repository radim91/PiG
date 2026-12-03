//! Model and thinking-level selection state.
//!
//! Plain Rust so the ordering, grouping and validation rules are unit tested
//! without a display server (AGENTS.md § Testing).
//!
//! Two measured behaviours of pi 1.6.1 shape this module:
//!
//! - **Thinking levels depend on the active model.** `get_available_thinking_levels`
//!   answers for whatever model is current *at the time it is handled*, so a
//!   `set_model` must be awaited before asking. Firing both at once returns the
//!   previous model's levels: command handling is asynchronous and responses are
//!   not ordered. [`ModelPicker`] therefore never holds levels that belong to a
//!   different model than the one it is showing.
//! - **`set_thinking_level` accepts anything.** An unknown level answers
//!   `success: true` and silently sets `off`. So a level is validated against the
//!   available list here, before being sent.

use pi_client::rpc::Model;

/// Available models and the current selection for one project.
#[derive(Debug, Clone, Default)]
pub struct ModelPicker {
    models: Vec<Model>,
    /// `provider/id` of the active model.
    current: Option<String>,
    /// Levels the **current** model supports. Empty until known.
    levels: Vec<String>,
    current_level: Option<String>,
}

impl ModelPicker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the model list, keeping it in a stable display order.
    pub fn set_models(&mut self, mut models: Vec<Model>) {
        models.sort_by(|a, b| {
            a.provider
                .cmp(&b.provider)
                .then_with(|| a.label().cmp(b.label()))
        });
        self.models = models;
    }

    pub fn models(&self) -> &[Model] {
        &self.models
    }

    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    /// Models grouped by provider, in display order.
    pub fn by_provider(&self) -> Vec<(&str, Vec<&Model>)> {
        self.by_provider_matching("")
    }

    /// As [`Self::by_provider`], keeping only models matching `query`.
    ///
    /// Matched case-insensitively against the provider *and* the label, so
    /// "anthropic" finds a whole provider and "sonnet" finds a model across
    /// providers. Every whitespace-separated term must match somewhere, which
    /// makes "claude son" narrow rather than widen.
    ///
    /// A provider with no surviving models is dropped, so filtering never
    /// leaves a bare heading behind.
    pub fn by_provider_matching(&self, query: &str) -> Vec<(&str, Vec<&Model>)> {
        let terms: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();

        let mut groups: Vec<(&str, Vec<&Model>)> = Vec::new();
        for model in &self.models {
            if !terms.is_empty() {
                let haystack = format!("{} {}", model.provider, model.label()).to_lowercase();
                if !terms.iter().all(|t| haystack.contains(t.as_str())) {
                    continue;
                }
            }
            match groups.last_mut() {
                Some((provider, list)) if *provider == model.provider => list.push(model),
                _ => groups.push((model.provider.as_str(), vec![model])),
            }
        }
        groups
    }

    /// Record the active model. Clears the level list, which belonged to the
    /// previous model and must be re-fetched.
    pub fn set_current(&mut self, qualified_id: Option<String>) {
        if self.current != qualified_id {
            self.levels.clear();
            self.current_level = None;
        }
        self.current = qualified_id;
    }

    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// The active model's full definition, if it is in the list.
    pub fn current_model(&self) -> Option<&Model> {
        let current = self.current.as_deref()?;
        self.models.iter().find(|m| m.qualified_id() == current)
    }

    /// Short label for the header button.
    pub fn current_label(&self) -> String {
        if let Some(model) = self.current_model() {
            return model.label().to_string();
        }
        match self.current.as_deref() {
            // Not in the list (a scoped or withdrawn model): show the bare id
            // rather than claiming nothing is selected.
            Some(id) => id.rsplit('/').next().unwrap_or(id).to_string(),
            None => "Model".to_string(),
        }
    }

    pub fn set_levels(&mut self, levels: Vec<String>) {
        self.levels = levels;
    }

    pub fn levels(&self) -> &[String] {
        &self.levels
    }

    pub fn set_current_level(&mut self, level: Option<String>) {
        self.current_level = level;
    }

    pub fn current_level(&self) -> Option<&str> {
        self.current_level.as_deref()
    }

    /// Whether the thinking control should be offered at all.
    ///
    /// A model with only `off` has no reasoning to configure.
    pub fn supports_thinking(&self) -> bool {
        self.levels.iter().any(|l| l != "off")
    }

    /// Validate a level against the current model before sending it.
    ///
    /// Necessary because `set_thinking_level` answers `success: true` for an
    /// unknown level and silently falls back to `off` — so an unchecked send
    /// would turn reasoning off while reporting success.
    pub fn accepts_level(&self, level: &str) -> bool {
        self.levels.iter().any(|l| l == level)
    }

    /// Whether a provider's section should open when the menu is shown.
    ///
    /// Collapsed by default: with several providers the flat list ran to
    /// dozens of rows, and most of them belong to providers the user is not
    /// switching to. Three cases open anyway, because collapsing them hides
    /// the thing the menu was opened for:
    ///
    /// - the provider holding the current model, so it is visible and marked;
    /// - a lone provider, where collapsing adds a click and saves nothing;
    /// - any provider while a search is active, since the user has already
    ///   narrowed the list and expects to see what matched.
    pub fn section_expanded(
        provider: &str,
        current: Option<&str>,
        provider_count: usize,
        searching: bool,
    ) -> bool {
        if searching || provider_count <= 1 {
            return true;
        }
        current
            .and_then(|c| c.split_once('/'))
            .is_some_and(|(p, _)| p == provider)
    }

    /// Human label for a thinking level.
    pub fn level_label(level: &str) -> &str {
        match level {
            "off" => "Off",
            "minimal" => "Minimal",
            "low" => "Low",
            "medium" => "Medium",
            "high" => "High",
            "xhigh" => "Extra high",
            "max" => "Maximum",
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(provider: &str, id: &str, name: &str) -> Model {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": name, "provider": provider, "reasoning": true
        }))
        .unwrap()
    }

    fn picker() -> ModelPicker {
        let mut p = ModelPicker::new();
        p.set_models(vec![
            model("openai", "gpt-5", "GPT-5"),
            model("anthropic", "claude-sonnet-5", "Claude Sonnet 5"),
            model("anthropic", "claude-haiku-4-5", "Claude Haiku 4.5"),
        ]);
        p
    }

    #[test]
    fn models_sort_by_provider_then_label() {
        let p = picker();
        let ids: Vec<String> = p.models().iter().map(|m| m.qualified_id()).collect();
        assert_eq!(
            ids,
            vec![
                "anthropic/claude-haiku-4-5",
                "anthropic/claude-sonnet-5",
                "openai/gpt-5"
            ]
        );
    }

    #[test]
    fn an_empty_query_keeps_every_model() {
        let p = picker();
        assert_eq!(p.by_provider_matching(""), p.by_provider());
        assert_eq!(p.by_provider_matching("   "), p.by_provider());
    }

    #[test]
    fn a_query_matches_the_label_across_providers() {
        let p = picker();
        let groups = p.by_provider_matching("claude");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, "anthropic");
        assert_eq!(groups[0].1.len(), 2);
    }

    #[test]
    fn a_query_matches_the_provider_too() {
        let p = picker();
        let groups = p.by_provider_matching("openai");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].1[0].qualified_id(), "openai/gpt-5");
    }

    #[test]
    fn matching_ignores_case() {
        let p = picker();
        assert_eq!(p.by_provider_matching("SONNET").len(), 1);
        assert_eq!(p.by_provider_matching("sOnNeT")[0].1.len(), 1);
    }

    #[test]
    fn every_term_must_match() {
        // Terms narrow rather than widen: "claude haiku" must not also match
        // the sonnet entry just because it matches "claude".
        let p = picker();
        let groups = p.by_provider_matching("claude haiku");
        assert_eq!(groups[0].1.len(), 1);
        assert_eq!(groups[0].1[0].qualified_id(), "anthropic/claude-haiku-4-5");
    }

    #[test]
    fn a_query_matching_nothing_leaves_no_empty_headings() {
        let p = picker();
        assert!(p.by_provider_matching("nonexistent-xyz").is_empty());
    }

    #[test]
    fn grouping_follows_sorted_order() {
        let p = picker();
        let groups = p.by_provider();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, "anthropic");
        assert_eq!(groups[0].1.len(), 2);
        assert_eq!(groups[1].0, "openai");
    }

    /// The core invariant: levels belong to one model, so changing the model
    /// must discard them rather than show the previous model's options.
    #[test]
    fn changing_the_model_clears_stale_levels() {
        let mut p = picker();
        p.set_current(Some("anthropic/claude-sonnet-5".into()));
        p.set_levels(vec!["off".into(), "high".into()]);
        p.set_current_level(Some("high".into()));
        assert!(p.supports_thinking());

        p.set_current(Some("openai/gpt-5".into()));
        assert!(
            p.levels().is_empty(),
            "levels must not survive a model change"
        );
        assert_eq!(p.current_level(), None);
        assert!(!p.supports_thinking());
    }

    #[test]
    fn reselecting_the_same_model_keeps_levels() {
        let mut p = picker();
        p.set_current(Some("anthropic/claude-sonnet-5".into()));
        p.set_levels(vec!["off".into(), "high".into()]);
        p.set_current(Some("anthropic/claude-sonnet-5".into()));
        assert_eq!(p.levels().len(), 2);
    }

    /// `set_thinking_level` answers success for nonsense and silently sets
    /// `off`, so PiG must refuse to send an unsupported level.
    #[test]
    fn rejects_levels_the_model_does_not_offer() {
        let mut p = picker();
        p.set_levels(vec!["off".into(), "low".into(), "high".into()]);
        assert!(p.accepts_level("high"));
        assert!(!p.accepts_level("max"));
        assert!(!p.accepts_level("bogus"));
    }

    #[test]
    fn a_model_with_only_off_offers_no_thinking_control() {
        let mut p = picker();
        p.set_levels(vec!["off".into()]);
        assert!(!p.supports_thinking());
        assert!(p.accepts_level("off"));
    }

    #[test]
    fn current_label_uses_the_display_name() {
        let mut p = picker();
        p.set_current(Some("anthropic/claude-sonnet-5".into()));
        assert_eq!(p.current_label(), "Claude Sonnet 5");
    }

    #[test]
    fn current_label_falls_back_for_a_model_not_in_the_list() {
        let mut p = picker();
        // A scoped or withdrawn model still has to render something useful.
        p.set_current(Some("someprovider/some-model".into()));
        assert_eq!(p.current_label(), "some-model");
    }

    #[test]
    fn current_label_without_a_selection() {
        assert_eq!(ModelPicker::new().current_label(), "Model");
    }

    #[test]
    fn current_model_resolves_against_the_list() {
        let mut p = picker();
        p.set_current(Some("openai/gpt-5".into()));
        assert_eq!(p.current_model().unwrap().label(), "GPT-5");
        p.set_current(Some("nope/nope".into()));
        assert!(p.current_model().is_none());
    }

    #[test]
    fn the_current_models_provider_is_expanded() {
        // Collapsing it would hide the selection the menu exists to show.
        assert!(ModelPicker::section_expanded(
            "anthropic",
            Some("anthropic/claude-sonnet-5"),
            3,
            false
        ));
        assert!(!ModelPicker::section_expanded(
            "openai",
            Some("anthropic/claude-sonnet-5"),
            3,
            false
        ));
    }

    #[test]
    fn a_lone_provider_is_always_expanded() {
        // Collapsing the only group adds a click and saves no space.
        assert!(ModelPicker::section_expanded("anthropic", None, 1, false));
    }

    #[test]
    fn searching_expands_everything() {
        // The user already narrowed the list; hiding the matches defeats it.
        assert!(ModelPicker::section_expanded("openai", None, 5, true));
        assert!(ModelPicker::section_expanded(
            "openai",
            Some("anthropic/x"),
            5,
            true
        ));
    }

    #[test]
    fn other_providers_start_collapsed() {
        assert!(!ModelPicker::section_expanded("openai", None, 5, false));
        assert!(!ModelPicker::section_expanded(
            "llamacpp-qwen",
            None,
            5,
            false
        ));
    }

    #[test]
    fn level_labels_are_human_readable_and_total() {
        assert_eq!(ModelPicker::level_label("off"), "Off");
        assert_eq!(ModelPicker::level_label("xhigh"), "Extra high");
        // An unknown level from a newer pi still renders as itself.
        assert_eq!(ModelPicker::level_label("ludicrous"), "ludicrous");
    }
}
