//! Guarding against a project pinned to a model that no longer exists.
//!
//! Measured: renaming a provider in `models.json` outside PiG left three
//! projects pointing at the old id, and pi answers that by exiting at
//! startup —
//!
//! ```text
//! Error: Model "llamacpp-qwen4/qwen4:low" not found.
//! ```
//!
//! which reaches PiG only as `pi exited before answering command`. The
//! project is unusable and the message does not say why.
//!
//! GTK-free so the rule is testable without a display or a `pi` process.

/// Providers pi ships with, which never appear in `models.json`.
///
/// Measured on a real install: `pi --list-models` reports `anthropic`
/// alongside the four providers the file declares, and only those four are
/// in it. Listed here rather than derived, since the alternative —
/// `pi --list-models` — costs a process launch (650ms measured) on a path
/// that runs every time a project starts.
pub const BUILTIN_PROVIDERS: &[&str] = &["anthropic", "openai", "google", "xai", "groq"];

/// The `provider/model` ids to offer when choosing a model for a chain step.
///
/// `live` is what a connected child reported, and is authoritative when it
/// has anything in it. The rest exist because a chain is written from the
/// primary menu, which is reachable with **no project open at all** — and
/// `get_available_models` is answered by a running child, so until one
/// connects the list is empty and the editor offers a single option. That
/// looks like a broken dropdown rather than like an answer that has not
/// arrived.
///
/// `remembered` is what the last connected child reported, kept in
/// `state.toml`. It is the only source that can name pi's **built-in**
/// models: those never appear in `models.json`, so the file alone would
/// offer local providers and silently omit every Anthropic model.
///
/// `from_file` is `models.json`, which covers a fresh install where nothing
/// has connected yet and nothing is remembered.
///
/// Order is preserved and duplicates are dropped, so a model named by two
/// sources appears once, where the more trustworthy source put it.
pub fn offer_models(live: &[String], remembered: &[String], from_file: &[String]) -> Vec<String> {
    if !live.is_empty() {
        return live.to_vec();
    }
    let mut out: Vec<String> = Vec::new();
    for id in remembered.iter().chain(from_file) {
        if !out.iter().any(|existing| existing == id) {
            out.push(id.clone());
        }
    }
    out
}

/// What to spawn a project with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelChoice {
    /// The project's own model, which resolves.
    Keep(String),
    /// The project's model is gone; fall back and say so.
    Fallback {
        /// What the project asked for, for the message.
        missing: String,
        /// What will be used instead — `None` means pi's own default.
        replacement: Option<String>,
    },
}

/// Decide what a project should spawn with.
///
/// `custom_providers` is what `models.json` declares. A provider missing from
/// it is **not** automatically gone: pi has built-in providers that never
/// appear in that file — measured on this machine, `pi --list-models` reports
/// `anthropic` alongside four custom ones, and only the four are in the file.
/// Validating against it alone would replace every built-in model at startup.
///
/// `builtin_providers` is therefore passed in rather than guessed, and
/// anything in neither list is judged missing. The asymmetry is deliberate:
/// a false negative leaves today's behaviour, while a false positive
/// silently switches the model a project runs on.
pub fn resolve(
    project_model: Option<&str>,
    custom_providers: &[String],
    builtin_providers: &[&str],
    fallback: Option<&str>,
) -> ModelChoice {
    let Some(model) = project_model else {
        // Nothing pinned: pi's default, which cannot be stale.
        return ModelChoice::Keep(String::new());
    };

    let provider = model.split('/').next().unwrap_or("");

    // Known-good either way.
    if custom_providers.iter().any(|p| p == provider) || builtin_providers.contains(&provider) {
        return ModelChoice::Keep(model.to_string());
    }

    // Unknown provider. The fallback is only used when it is itself
    // resolvable, or the spawn would fail for the same reason twice.
    let replacement = fallback.filter(|f| {
        let p = f.split('/').next().unwrap_or("");
        custom_providers.iter().any(|c| c == p) || builtin_providers.contains(&p)
    });

    ModelChoice::Fallback {
        missing: model.to_string(),
        replacement: replacement.map(str::to_string),
    }
}

/// Message for the user when a model was replaced.
pub fn explain(missing: &str, replacement: Option<&str>) -> String {
    match replacement {
        Some(r) => format!("Model {missing} is no longer available; using {r} instead."),
        None => format!("Model {missing} is no longer available; using Pi's default."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILTIN: &[&str] = &["anthropic", "openai", "google"];

    fn custom() -> Vec<String> {
        vec!["einfra".into(), "llamacpp-qwen4-35b".into()]
    }

    #[test]
    fn a_connected_child_decides_the_offered_list() {
        let live = vec!["anthropic/haiku".to_string(), "local/qwen".to_string()];
        assert_eq!(
            offer_models(&live, &["stale/model".into()], &["other/model".into()]),
            live,
            "a live list is authoritative and nothing is merged into it"
        );
    }

    /// The case this exists for: the chain editor opened with no project
    /// connected. Without a fallback the dropdown offers one option and
    /// reads as broken rather than as not-yet-known.
    #[test]
    fn with_no_child_the_remembered_list_is_offered() {
        let remembered = vec!["anthropic/haiku".to_string(), "local/qwen".to_string()];
        assert_eq!(offer_models(&[], &remembered, &[]), remembered);
    }

    /// `models.json` never contains pi's built-in providers, so the file
    /// alone would offer the local models and silently omit every Anthropic
    /// one. The remembered list is what can name them.
    #[test]
    fn the_file_fills_in_what_was_never_remembered() {
        let remembered = vec!["anthropic/haiku".to_string()];
        let from_file = vec!["local/qwen".to_string(), "anthropic/haiku".to_string()];
        assert_eq!(
            offer_models(&[], &remembered, &from_file),
            vec!["anthropic/haiku", "local/qwen"],
            "remembered first, file adds what it does not have, no duplicates"
        );
    }

    /// A fresh install: nothing connected yet and nothing remembered.
    #[test]
    fn the_file_alone_is_better_than_nothing() {
        let from_file = vec!["local/qwen".to_string()];
        assert_eq!(offer_models(&[], &[], &from_file), from_file);
    }

    /// Unreadable or absent sources offer nothing rather than a wrong
    /// something; the editor still shows "Keep the current model".
    #[test]
    fn no_sources_offer_nothing() {
        assert!(offer_models(&[], &[], &[]).is_empty());
    }

    #[test]
    fn a_model_from_a_declared_provider_is_kept() {
        assert_eq!(
            resolve(Some("einfra/deepseek-v4.1-flash"), &custom(), BUILTIN, None),
            ModelChoice::Keep("einfra/deepseek-v4.1-flash".into())
        );
    }

    #[test]
    fn a_builtin_provider_is_kept_even_though_models_json_never_mentions_it() {
        // The trap: models.json lists only custom providers, so validating
        // against it alone would replace every anthropic model on startup.
        assert_eq!(
            resolve(Some("anthropic/claude-fable-5"), &custom(), BUILTIN, None),
            ModelChoice::Keep("anthropic/claude-fable-5".into())
        );
    }

    #[test]
    fn a_renamed_provider_falls_back() {
        // The measured case: llamacpp-qwen4 became llamacpp-qwen4-35b, and
        // pi exited at startup rather than reporting it usefully.
        let got = resolve(
            Some("llamacpp-qwen4/qwen4"),
            &custom(),
            BUILTIN,
            Some("anthropic/claude-fable-5"),
        );
        assert_eq!(
            got,
            ModelChoice::Fallback {
                missing: "llamacpp-qwen4/qwen4".into(),
                replacement: Some("anthropic/claude-fable-5".into()),
            }
        );
    }

    #[test]
    fn a_fallback_that_is_itself_missing_is_not_used() {
        // Otherwise the spawn fails for the same reason twice, and the
        // message names a model that does not exist either.
        let got = resolve(
            Some("gone/model"),
            &custom(),
            BUILTIN,
            Some("alsogone/model"),
        );
        assert_eq!(
            got,
            ModelChoice::Fallback {
                missing: "gone/model".into(),
                replacement: None,
            }
        );
    }

    #[test]
    fn no_configured_model_is_left_alone() {
        // pi's own default cannot be stale, so there is nothing to check.
        assert_eq!(
            resolve(None, &custom(), BUILTIN, None),
            ModelChoice::Keep(String::new())
        );
    }

    #[test]
    fn a_thinking_suffix_does_not_confuse_the_provider() {
        // The spawn argument is `provider/id:level`; splitting on `/` has to
        // survive the suffix.
        assert!(matches!(
            resolve(
                Some("einfra/deepseek-v4.1-flash:low"),
                &custom(),
                BUILTIN,
                None
            ),
            ModelChoice::Keep(_)
        ));
    }

    #[test]
    fn the_message_names_both_models() {
        // A replacement the user did not ask for has to say what happened,
        // or the next run is silently on a different model.
        let m = explain("llamacpp-qwen4/qwen4", Some("anthropic/claude-fable-5"));
        assert!(m.contains("llamacpp-qwen4/qwen4"), "{m}");
        assert!(m.contains("anthropic/claude-fable-5"), "{m}");

        let m = explain("gone/model", None);
        assert!(m.contains("gone/model"), "{m}");
        assert!(m.contains("default"), "{m}");
    }
}
