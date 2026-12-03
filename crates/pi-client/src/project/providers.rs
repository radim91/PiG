//! Reading and adding model providers in `~/.pi/agent/models.json`.
//!
//! **Measured against pi 1.6.1** — the three facts this module is built on:
//!
//! - `models.json` is read **once, when a child starts**. A provider added 4s
//!   after launch was still absent from `get_available_models` at 8s. So
//!   adding one requires restarting the project's child, exactly as the MCP
//!   enable/disable toggle does.
//! - A **malformed `models.json` does not stop pi** — it silently drops every
//!   custom provider. A broken file took the model list from 27 to the 18
//!   built-in Anthropic entries with no error anywhere. Validation before
//!   writing is therefore not optional: a bad write looks like the models
//!   vanishing for no reason.
//! - `apiKey` accepts a literal, `"$NAME"` for an environment variable, or
//!   `"!command"` for a command's output. The indirection is worth offering,
//!   since a literal key lives in a plain-text config shared with the Pi CLI.
//!
//! Writes go through `serde_json::Value`, never a typed round-trip: the fields
//! modelled here are a fraction of what pi accepts (`compat`,
//! `samplingParams`, `cost.tiers`, …), and serializing a typed struct back
//! would delete everything it does not know about.

use std::collections::BTreeMap;
use std::error::Error as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The APIs pi speaks, as offered when adding a provider.
pub const APIS: &[&str] = &[
    "openai-completions",
    "openai-responses",
    "anthropic-messages",
    "google-generative-ai",
];

/// One model inside a provider. Only the fields PiG shows are typed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
}

/// A provider as displayed. Not a complete model of the file.
#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub id: String,
    pub base_url: Option<String>,
    pub api: Option<String>,
    /// As written: a literal, `$VAR`, or `!command`.
    pub api_key: Option<String>,
    pub models: Vec<ModelEntry>,
    /// Defined in `models.json` rather than built into pi. Only these can be
    /// edited; a built-in's entry merely overrides parts of it.
    pub custom: bool,
}

impl Provider {
    /// Whether the API key is read from the environment rather than stored.
    pub fn key_from_environment(&self) -> bool {
        self.api_key.as_deref().is_some_and(|k| k.starts_with('$'))
    }
}

/// Why a provider cannot be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    EmptyId,
    /// The id is already a key in `models.json`.
    DuplicateId(String),
    /// A provider id may not contain characters that break the JSON key or
    /// the `provider/model` form PiG uses everywhere else.
    InvalidId(String),
    MissingBaseUrl,
    /// Neither `http://` nor `https://`.
    InvalidBaseUrl(String),
    MissingApi,
    UnknownApi(String),
    NoModels,
    EmptyModelId,
    DuplicateModelId(String),
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProviderError::EmptyId => write!(f, "The provider needs a name"),
            ProviderError::DuplicateId(id) => write!(f, "A provider called {id:?} already exists"),
            ProviderError::InvalidId(id) => write!(
                f,
                "{id:?} cannot be used as a provider name: no spaces or slashes"
            ),
            ProviderError::MissingBaseUrl => write!(f, "The provider needs a base URL"),
            ProviderError::InvalidBaseUrl(u) => {
                write!(f, "{u:?} is not an http:// or https:// URL")
            }
            ProviderError::MissingApi => write!(f, "Choose which API the provider speaks"),
            ProviderError::UnknownApi(a) => write!(f, "pi does not support the API {a:?}"),
            ProviderError::NoModels => write!(f, "Add at least one model"),
            ProviderError::EmptyModelId => write!(f, "Every model needs an id"),
            ProviderError::DuplicateModelId(id) => write!(f, "The model {id:?} is listed twice"),
        }
    }
}

impl std::error::Error for ProviderError {}

/// Where pi keeps its model configuration.
pub fn models_file() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| h.join(".pi").join("agent").join("models.json"))
}

/// Read the configured providers. A missing file is an empty list.
///
/// A file that cannot be parsed is an error rather than an empty list: pi
/// would silently ignore it, and reporting "no providers" would hide that.
pub fn read(path: &Path) -> std::io::Result<Vec<Provider>> {
    let doc = read_doc(path)?;
    let Some(providers) = doc.get("providers").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for (id, v) in providers {
        let models = v
            .get("models")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| {
                        Some(ModelEntry {
                            id: m.get("id")?.as_str()?.to_string(),
                            name: m.get("name").and_then(Value::as_str).map(str::to_owned),
                            context_window: m.get("contextWindow").and_then(Value::as_u64),
                            reasoning: m.get("reasoning").and_then(Value::as_bool),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        out.push(Provider {
            id: id.clone(),
            base_url: v.get("baseUrl").and_then(Value::as_str).map(str::to_owned),
            api: v.get("api").and_then(Value::as_str).map(str::to_owned),
            api_key: v.get("apiKey").and_then(Value::as_str).map(str::to_owned),
            models,
            // A built-in provider's entry only overrides fields; it has no
            // baseUrl of its own to stand on.
            custom: v.get("baseUrl").is_some(),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

fn read_doc(path: &Path) -> std::io::Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(serde_json::json!({})),
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::json!({})),
        Err(e) => Err(e),
    }
}

/// A provider about to be written.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewProvider {
    pub id: String,
    pub base_url: String,
    pub api: String,
    /// Empty means no `apiKey` field at all, which suits a local server.
    pub api_key: String,
    pub models: Vec<ModelEntry>,
}

/// Check a provider before it reaches the file.
///
/// Worth doing carefully: pi responds to a malformed `models.json` by
/// dropping every custom provider without a word, so an invalid write is
/// indistinguishable from the models disappearing on their own.
pub fn validate(new: &NewProvider, existing: &[Provider]) -> Result<(), ProviderError> {
    let id = new.id.trim();
    if id.is_empty() {
        return Err(ProviderError::EmptyId);
    }
    // `provider/model` is how a model is named throughout PiG and pi's
    // `--model` argument, so a slash in the id would be ambiguous.
    if id.contains('/') || id.contains(char::is_whitespace) {
        return Err(ProviderError::InvalidId(id.to_string()));
    }
    if existing.iter().any(|p| p.id == id) {
        return Err(ProviderError::DuplicateId(id.to_string()));
    }

    let url = new.base_url.trim();
    if url.is_empty() {
        return Err(ProviderError::MissingBaseUrl);
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(ProviderError::InvalidBaseUrl(url.to_string()));
    }

    let api = new.api.trim();
    if api.is_empty() {
        return Err(ProviderError::MissingApi);
    }
    if !APIS.contains(&api) {
        return Err(ProviderError::UnknownApi(api.to_string()));
    }

    if new.models.is_empty() {
        return Err(ProviderError::NoModels);
    }
    let mut seen = std::collections::HashSet::new();
    for model in &new.models {
        let mid = model.id.trim();
        if mid.is_empty() {
            return Err(ProviderError::EmptyModelId);
        }
        if !seen.insert(mid) {
            return Err(ProviderError::DuplicateModelId(mid.to_string()));
        }
    }
    Ok(())
}

/// Add a provider to `models.json`.
///
/// Edits the raw JSON so unknown fields elsewhere in the file survive, and
/// writes atomically (temp + rename) so a crash mid-write cannot leave pi
/// with a file it will quietly ignore.
///
/// The caller must restart the project's child afterwards: pi reads this file
/// only at startup.
pub fn add(path: &Path, new: &NewProvider) -> std::io::Result<()> {
    let invalid = |e: String| std::io::Error::new(std::io::ErrorKind::InvalidData, e);

    let existing = read(path)?;
    validate(new, &existing).map_err(|e| invalid(e.to_string()))?;

    let mut doc = read_doc(path)?;
    let root = doc
        .as_object_mut()
        .ok_or_else(|| invalid("models.json is not an object".into()))?;

    // Keep the schema line editors use for completion, if the file is new.
    root.entry("$schema")
        .or_insert_with(|| Value::String("https://pi.dev/schemas/models.schema.json".to_string()));

    let providers = root
        .entry("providers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| invalid("providers is not an object".into()))?;

    let mut entry = Map::new();
    entry.insert("baseUrl".into(), Value::String(new.base_url.trim().into()));
    entry.insert("api".into(), Value::String(new.api.trim().into()));
    if !new.api_key.trim().is_empty() {
        entry.insert("apiKey".into(), Value::String(new.api_key.trim().into()));
    }
    entry.insert(
        "models".into(),
        Value::Array(new.models.iter().map(model_value).collect()),
    );
    providers.insert(new.id.trim().to_string(), Value::Object(entry));

    write_atomically(path, &doc)
}

/// Replace a provider's editable fields, keeping everything else.
///
/// The id cannot change: it is half of every `provider/model` reference, in
/// `projects.toml`, PiG's `config.toml` and pi's `settings.json`. Renaming
/// would silently orphan all of them, so a rename is an add plus a delete the
/// user performs deliberately.
pub fn update(path: &Path, id: &str, edited: &NewProvider) -> std::io::Result<()> {
    let invalid = |e: String| std::io::Error::new(std::io::ErrorKind::InvalidData, e);

    if edited.id.trim() != id {
        return Err(invalid(
            "a provider cannot be renamed; add a new one and delete the old".into(),
        ));
    }

    // Validate against the others, so the provider being edited does not
    // count as a duplicate of itself.
    let others: Vec<Provider> = read(path)?.into_iter().filter(|p| p.id != id).collect();
    validate(edited, &others).map_err(|e| invalid(e.to_string()))?;

    let mut doc = read_doc(path)?;
    let providers = doc
        .as_object_mut()
        .ok_or_else(|| invalid("models.json is not an object".into()))?
        .get_mut("providers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid("no providers to edit".into()))?;

    let entry = providers
        .get_mut(id)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid(format!("no provider called {id:?}")))?;

    // Edited in place: fields PiG does not model — compat, modelOverrides,
    // authHeader, headers — belong to the user and must survive.
    entry.insert(
        "baseUrl".into(),
        Value::String(edited.base_url.trim().into()),
    );
    entry.insert("api".into(), Value::String(edited.api.trim().into()));
    if edited.api_key.trim().is_empty() {
        entry.remove("apiKey");
    } else {
        entry.insert("apiKey".into(), Value::String(edited.api_key.trim().into()));
    }
    // Merged, not replaced. A model entry carries fields this struct does
    // not model — `maxTokens`, `samplingParams`, `cost`, `thinkingLevelMap` —
    // and rebuilding the array from the typed view deletes them. Measured on
    // a real provider: editing it dropped `maxTokens: 16384` silently.
    let previous: Vec<Value> = entry
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    entry.insert(
        "models".into(),
        Value::Array(
            edited
                .models
                .iter()
                .map(|m| merge_model(&previous, m))
                .collect(),
        ),
    );

    write_atomically(path, &doc)
}

/// Apply an edited model over whatever was already recorded for that id.
///
/// A model the user added in this edit has no previous entry and is written
/// fresh; one that was already there keeps every field PiG does not show.
fn merge_model(previous: &[Value], edited: &ModelEntry) -> Value {
    let id = edited.id.trim();
    let Some(existing) = previous
        .iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(id))
        .and_then(Value::as_object)
    else {
        return model_value(edited);
    };

    let mut merged = existing.clone();
    merged.insert("id".into(), Value::String(id.into()));
    match edited
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        Some(name) => {
            merged.insert("name".into(), Value::String(name.into()));
        }
        None => {
            merged.remove("name");
        }
    }
    match edited.context_window {
        Some(ctx) => {
            merged.insert("contextWindow".into(), Value::Number(ctx.into()));
        }
        None => {
            merged.remove("contextWindow");
        }
    }
    match edited.reasoning {
        Some(r) => {
            merged.insert("reasoning".into(), Value::Bool(r));
        }
        None => {
            merged.remove("reasoning");
        }
    }
    Value::Object(merged)
}

/// Somewhere a provider or one of its models is still referenced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// Human-readable location, e.g. a project name or a config file.
    pub where_used: String,
    /// The `provider/model` string found there.
    pub model: String,
}

/// Find references to a provider among `provider/model` strings.
///
/// Deleting a provider that something still points at leaves that thing
/// pointing at nothing — pi then falls back silently, so the user would not
/// learn about it until a run used the wrong model. The caller supplies the
/// places to search, since this crate knows nothing about PiG's own config.
pub fn references<'a, I>(provider_id: &str, places: I) -> Vec<Reference>
where
    I: IntoIterator<Item = (&'a str, Option<&'a str>)>,
{
    let prefix = format!("{provider_id}/");
    places
        .into_iter()
        .filter_map(|(where_used, model)| {
            let model = model?;
            model.starts_with(&prefix).then(|| Reference {
                where_used: where_used.to_string(),
                model: model.to_string(),
            })
        })
        .collect()
}

/// Remove a provider.
///
/// Checking references is the caller's job — see [`references`] — because
/// what counts as a reference lives in PiG's configuration, not here.
pub fn remove(path: &Path, id: &str) -> std::io::Result<()> {
    let invalid = |e: String| std::io::Error::new(std::io::ErrorKind::InvalidData, e);

    let mut doc = read_doc(path)?;
    let providers = doc
        .as_object_mut()
        .ok_or_else(|| invalid("models.json is not an object".into()))?
        .get_mut("providers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid("no providers to remove".into()))?;

    if providers.remove(id).is_none() {
        return Err(invalid(format!("no provider called {id:?}")));
    }
    write_atomically(path, &doc)
}

fn model_value(model: &ModelEntry) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), Value::String(model.id.trim().into()));
    if let Some(name) = model
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        m.insert("name".into(), Value::String(name.into()));
    }
    if let Some(ctx) = model.context_window {
        m.insert("contextWindow".into(), Value::Number(ctx.into()));
    }
    if let Some(r) = model.reasoning {
        m.insert("reasoning".into(), Value::Bool(r));
    }
    Value::Object(m)
}

fn write_atomically(path: &Path, doc: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = serde_json::to_string_pretty(doc)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    text.push('\n');

    // Same directory, so the rename is atomic rather than a cross-device copy.
    let temp = path.with_extension("json.pig-tmp");
    std::fs::write(&temp, text)?;
    match std::fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&temp);
            Err(e)
        }
    }
}

/// Copy `models.json` beside itself before the first write.
///
/// A mistake here costs the user every custom provider, and pi gives no
/// warning when it ignores a file it cannot read.
pub fn back_up(path: &Path) -> std::io::Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let backup = path.with_extension("json.pig-backup");
    std::fs::copy(path, &backup)?;
    Ok(Some(backup))
}

/// What a connection test found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reachability {
    /// The endpoint answered and accepted the credentials.
    Ok { models: usize },
    /// It answered, but refused the key (401/403).
    Unauthorized,
    /// It answered with something else.
    HttpError { status: u16 },
    /// Nothing answered: wrong host, wrong port, server down.
    Unreachable { detail: String },
}

impl Reachability {
    /// A sentence to put next to the form.
    pub fn message(&self) -> String {
        match self {
            Reachability::Ok { models } if *models > 0 => {
                format!("Connected — the endpoint lists {models} models")
            }
            Reachability::Ok { .. } => {
                // A 200 with no list still proves the endpoint and key work;
                // plenty of servers do not implement /models usefully.
                "Connected — the endpoint answered".to_string()
            }
            Reachability::Unauthorized => "The endpoint rejected the API key".to_string(),
            Reachability::HttpError { status } => {
                format!("The endpoint answered with HTTP {status}")
            }
            Reachability::Unreachable { detail } => {
                format!("Could not reach the endpoint: {detail}")
            }
        }
    }

    pub fn is_ok(&self) -> bool {
        matches!(self, Reachability::Ok { .. })
    }
}

/// Resolve an `apiKey` field the way pi does.
///
/// `$NAME` reads the environment and `!command` is a command to run; only the
/// first is resolved here, because running a command to fill in a form the
/// user has not submitted yet is a side effect they did not ask for. An
/// unresolved `!command` tests as having no key, which is honest: the test
/// then only proves the endpoint is reachable.
pub fn resolve_key(api_key: &str) -> Option<String> {
    let key = api_key.trim();
    if key.is_empty() || key.starts_with('!') {
        return None;
    }
    match key.strip_prefix('$') {
        Some(var) => std::env::var(var).ok(),
        None => Some(key.to_string()),
    }
}

/// The URL a connection test queries.
///
/// `/models` is the OpenAI-compatible discovery endpoint, and the one that
/// tells apart "wrong URL" from "wrong key" without spending tokens.
pub fn probe_url(base_url: &str) -> String {
    format!("{}/models", base_url.trim().trim_end_matches('/'))
}

/// Ask an endpoint whether it is there and whether it accepts the key.
///
/// Deliberately not a chat request: this must not cost anything or depend on
/// a model id the user may have typed wrong.
pub async fn test_connection(base_url: &str, api_key: &str) -> Reachability {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return Reachability::Unreachable {
                detail: e.to_string(),
            }
        }
    };

    let mut request = client.get(probe_url(base_url));
    if let Some(key) = resolve_key(api_key) {
        request = request.bearer_auth(key);
    }

    let response = match request.send().await {
        Ok(r) => r,
        Err(e) => {
            // Walk to the innermost cause. reqwest's own message is a
            // category ("client error (Connect)"), while the useful part —
            // "connection refused", "dns error" — is further down the chain.
            let mut detail = e.to_string();
            let mut cause: Option<&(dyn std::error::Error + 'static)> = e.source();
            while let Some(c) = cause {
                detail = c.to_string();
                cause = c.source();
            }
            return Reachability::Unreachable { detail };
        }
    };

    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Reachability::Unauthorized;
    }
    if !status.is_success() {
        return Reachability::HttpError {
            status: status.as_u16(),
        };
    }

    let models = response
        .json::<Value>()
        .await
        .ok()
        .and_then(|v| v.get("data").and_then(Value::as_array).map(Vec::len))
        .unwrap_or(0);
    Reachability::Ok { models }
}

/// Providers grouped by id, for a quick lookup.
pub fn by_id(providers: &[Provider]) -> BTreeMap<&str, &Provider> {
    providers.iter().map(|p| (p.id.as_str(), p)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str) -> ModelEntry {
        ModelEntry {
            id: id.into(),
            name: None,
            context_window: None,
            reasoning: None,
        }
    }

    fn valid() -> NewProvider {
        NewProvider {
            id: "local".into(),
            base_url: "http://127.0.0.1:8080/v1".into(),
            api: "openai-completions".into(),
            api_key: String::new(),
            models: vec![model("m1")],
        }
    }

    fn write(dir: &std::path::Path, json: &str) -> PathBuf {
        let p = dir.join("models.json");
        std::fs::write(&p, json).unwrap();
        p
    }

    #[test]
    fn reads_providers_and_their_models() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            r#"{"providers":{"local":{"baseUrl":"http://x/v1","api":"openai-completions",
               "apiKey":"$KEY","models":[{"id":"a","name":"A","contextWindow":4096}]}}}"#,
        );
        let got = read(&p).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "local");
        assert_eq!(got[0].api.as_deref(), Some("openai-completions"));
        assert_eq!(got[0].models[0].context_window, Some(4096));
        assert!(got[0].key_from_environment());
        assert!(got[0].custom);
    }

    #[test]
    fn a_missing_file_is_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read(&dir.path().join("nope.json")).unwrap().is_empty());
    }

    #[test]
    fn a_malformed_file_is_an_error_not_an_empty_list() {
        // pi silently drops every custom provider for a file it cannot parse,
        // so reporting "no providers" here would hide exactly that failure.
        let dir = tempfile::tempdir().unwrap();
        let p = write(dir.path(), "{not json");
        assert!(read(&p).is_err());
    }

    #[test]
    fn an_override_of_a_built_in_is_not_custom() {
        // An entry without baseUrl only adjusts a provider pi already knows.
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            r#"{"providers":{"anthropic":{"models":[{"id":"x"}]}}}"#,
        );
        assert!(!read(&p).unwrap()[0].custom);
    }

    #[test]
    fn adding_preserves_unknown_fields() {
        // The typed view covers a fraction of what pi accepts; a typed
        // round-trip would delete the rest.
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            r#"{"providers":{"keep":{"baseUrl":"http://y/v1","api":"openai-completions",
               "compat":{"toolCalls":false},"models":[{"id":"k",
               "samplingParams":{"temperature":0.1},"cost":{"input":1,"output":2,
               "cacheRead":0,"cacheWrite":0}}]}},"somethingElse":42}"#,
        );
        add(&p, &valid()).unwrap();

        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(doc["somethingElse"], 42);
        assert_eq!(doc["providers"]["keep"]["compat"]["toolCalls"], false);
        assert_eq!(
            doc["providers"]["keep"]["models"][0]["samplingParams"]["temperature"],
            0.1
        );
        assert_eq!(doc["providers"]["keep"]["models"][0]["cost"]["input"], 1);
        // And the new one landed.
        assert_eq!(doc["providers"]["local"]["api"], "openai-completions");
    }

    #[test]
    fn an_absent_key_writes_no_field() {
        // A local llama.cpp server needs none, and an empty string is not the
        // same as "no key" to pi.
        let dir = tempfile::tempdir().unwrap();
        let p = write(dir.path(), "{}");
        add(&p, &valid()).unwrap();
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert!(doc["providers"]["local"].get("apiKey").is_none());
    }

    #[test]
    fn an_environment_key_is_written_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(dir.path(), "{}");
        let mut new = valid();
        new.api_key = "$MY_KEY".into();
        add(&p, &new).unwrap();
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(doc["providers"]["local"]["apiKey"], "$MY_KEY");
    }

    #[test]
    fn a_new_file_gets_the_schema_line() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("models.json");
        add(&p, &valid()).unwrap();
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert!(doc["$schema"].as_str().unwrap().contains("models.schema"));
    }

    #[test]
    fn validation_rejects_what_pi_would_choke_on() {
        let existing = vec![Provider {
            id: "taken".into(),
            base_url: Some("http://x".into()),
            api: None,
            api_key: None,
            models: vec![],
            custom: true,
        }];

        let cases: Vec<(NewProvider, ProviderError)> = vec![
            (
                NewProvider {
                    id: " ".into(),
                    ..valid()
                },
                ProviderError::EmptyId,
            ),
            (
                NewProvider {
                    id: "taken".into(),
                    ..valid()
                },
                ProviderError::DuplicateId("taken".into()),
            ),
            (
                NewProvider {
                    id: "a/b".into(),
                    ..valid()
                },
                ProviderError::InvalidId("a/b".into()),
            ),
            (
                NewProvider {
                    id: "a b".into(),
                    ..valid()
                },
                ProviderError::InvalidId("a b".into()),
            ),
            (
                NewProvider {
                    base_url: String::new(),
                    ..valid()
                },
                ProviderError::MissingBaseUrl,
            ),
            (
                NewProvider {
                    base_url: "ftp://x".into(),
                    ..valid()
                },
                ProviderError::InvalidBaseUrl("ftp://x".into()),
            ),
            (
                NewProvider {
                    api: String::new(),
                    ..valid()
                },
                ProviderError::MissingApi,
            ),
            (
                NewProvider {
                    api: "telepathy".into(),
                    ..valid()
                },
                ProviderError::UnknownApi("telepathy".into()),
            ),
            (
                NewProvider {
                    models: vec![],
                    ..valid()
                },
                ProviderError::NoModels,
            ),
            (
                NewProvider {
                    models: vec![model(" ")],
                    ..valid()
                },
                ProviderError::EmptyModelId,
            ),
            (
                NewProvider {
                    models: vec![model("dup"), model("dup")],
                    ..valid()
                },
                ProviderError::DuplicateModelId("dup".into()),
            ),
        ];

        for (candidate, expected) in cases {
            assert_eq!(validate(&candidate, &existing), Err(expected));
        }
        assert_eq!(validate(&valid(), &existing), Ok(()));
    }

    #[test]
    fn an_invalid_provider_never_reaches_the_file() {
        // The file pi reads must not be touched by a rejected write.
        let dir = tempfile::tempdir().unwrap();
        let original = r#"{"providers":{"local":{"baseUrl":"http://x","api":"openai-completions","models":[{"id":"a"}]}}}"#;
        let p = write(dir.path(), original);

        let mut bad = valid();
        bad.id = "local".into(); // duplicate
        assert!(add(&p, &bad).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), original);
    }

    #[test]
    fn writing_leaves_no_temp_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(dir.path(), "{}");
        add(&p, &valid()).unwrap();
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "models.json")
            .collect();
        assert!(leftovers.is_empty(), "left behind {leftovers:?}");
    }

    #[test]
    fn probe_url_is_the_models_endpoint() {
        assert_eq!(probe_url("http://x/v1"), "http://x/v1/models");
        // A trailing slash is easy to paste and must not double up.
        assert_eq!(probe_url("http://x/v1/"), "http://x/v1/models");
        assert_eq!(probe_url("  http://x/v1  "), "http://x/v1/models");
    }

    #[test]
    fn a_key_resolves_the_way_pi_reads_it() {
        // SAFETY: single-threaded within this test.
        unsafe { std::env::set_var("PIG_TEST_KEY", "from-env") };

        assert_eq!(resolve_key("literal").as_deref(), Some("literal"));
        assert_eq!(resolve_key("$PIG_TEST_KEY").as_deref(), Some("from-env"));
        assert_eq!(resolve_key("$PIG_TEST_MISSING"), None);
        assert_eq!(resolve_key(""), None);
        assert_eq!(resolve_key("   "), None);

        // A command is not run to fill in a form that has not been submitted.
        assert_eq!(resolve_key("!pass show key"), None);

        unsafe { std::env::remove_var("PIG_TEST_KEY") };
    }

    #[test]
    fn every_outcome_says_something_useful() {
        assert!(Reachability::Ok { models: 3 }
            .message()
            .contains("3 models"));
        // A 200 with no list still proves the endpoint works.
        assert!(Reachability::Ok { models: 0 }.is_ok());
        assert!(!Reachability::Ok { models: 0 }.message().contains('0'));

        assert!(!Reachability::Unauthorized.is_ok());
        assert!(Reachability::Unauthorized.message().contains("key"));
        assert!(Reachability::HttpError { status: 500 }
            .message()
            .contains("500"));
        assert!(Reachability::Unreachable {
            detail: "refused".into()
        }
        .message()
        .contains("refused"));
    }

    #[tokio::test]
    async fn an_endpoint_that_is_not_there_is_unreachable() {
        // Nothing listens here; this must report a reachability problem
        // rather than hanging or claiming success.
        let got = test_connection("http://127.0.0.1:1/v1", "").await;
        assert!(
            matches!(got, Reachability::Unreachable { .. }),
            "got {got:?}"
        );
    }

    #[test]
    fn editing_keeps_fields_pig_does_not_model() {
        // compat, headers and modelOverrides belong to the user; an edit of
        // the base URL must not take them with it.
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            r#"{"providers":{"local":{"baseUrl":"http://old/v1","api":"openai-completions",
               "apiKey":"$OLD","compat":{"toolCalls":false},"authHeader":true,
               "headers":{"X-Tag":"pig"},"models":[{"id":"a"}]}}}"#,
        );

        let edited = NewProvider {
            id: "local".into(),
            base_url: "http://new/v1".into(),
            api: "openai-responses".into(),
            api_key: "$NEW".into(),
            models: vec![model("b"), model("c")],
        };
        update(&p, "local", &edited).unwrap();

        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let entry = &doc["providers"]["local"];
        assert_eq!(entry["baseUrl"], "http://new/v1");
        assert_eq!(entry["api"], "openai-responses");
        assert_eq!(entry["apiKey"], "$NEW");
        assert_eq!(entry["models"].as_array().unwrap().len(), 2);
        // Untouched:
        assert_eq!(entry["compat"]["toolCalls"], false);
        assert_eq!(entry["authHeader"], true);
        assert_eq!(entry["headers"]["X-Tag"], "pig");
    }

    #[test]
    fn editing_keeps_model_fields_pig_does_not_model() {
        // maxTokens, cost and samplingParams belong to the user. Measured on
        // a real provider before this merge existed: an edit that changed
        // nothing about a model still dropped maxTokens.
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            r#"{"providers":{"local":{"baseUrl":"http://x/v1","api":"openai-completions",
               "models":[{"id":"a","maxTokens":16384,"contextWindow":4096,
               "samplingParams":{"temperature":0.1},
               "cost":{"input":1,"output":2,"cacheRead":0,"cacheWrite":0}}]}}}"#,
        );

        let edited = NewProvider {
            id: "local".into(),
            base_url: "http://x/v1".into(),
            api: "openai-completions".into(),
            api_key: String::new(),
            models: vec![ModelEntry {
                id: "a".into(),
                name: Some("Renamed".into()),
                context_window: Some(8192),
                reasoning: None,
            }],
        };
        update(&p, "local", &edited).unwrap();

        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let m = &doc["providers"]["local"]["models"][0];
        // Changed:
        assert_eq!(m["name"], "Renamed");
        assert_eq!(m["contextWindow"], 8192);
        // Kept:
        assert_eq!(m["maxTokens"], 16384);
        assert_eq!(m["samplingParams"]["temperature"], 0.1);
        assert_eq!(m["cost"]["input"], 1);
    }

    #[test]
    fn a_model_added_by_an_edit_is_written_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            r#"{"providers":{"local":{"baseUrl":"http://x/v1","api":"openai-completions",
               "models":[{"id":"a","maxTokens":99}]}}}"#,
        );
        let mut edited = valid();
        edited.id = "local".into();
        edited.models = vec![model("a"), model("b")];
        update(&p, "local", &edited).unwrap();

        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let models = doc["providers"]["local"]["models"].as_array().unwrap();
        assert_eq!(models.len(), 2);
        // The old one keeps its extras, the new one has only what was given.
        assert_eq!(models[0]["maxTokens"], 99);
        assert!(models[1].get("maxTokens").is_none());
    }

    #[test]
    fn a_model_dropped_by_an_edit_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            r#"{"providers":{"local":{"baseUrl":"http://x/v1","api":"openai-completions",
               "models":[{"id":"a"},{"id":"b"}]}}}"#,
        );
        let mut edited = valid();
        edited.id = "local".into();
        edited.models = vec![model("a")];
        update(&p, "local", &edited).unwrap();

        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let models = doc["providers"]["local"]["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "a");
    }

    #[test]
    fn clearing_the_key_removes_the_field() {
        // An empty apiKey is not the same as no apiKey to pi.
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            r#"{"providers":{"local":{"baseUrl":"http://x/v1","api":"openai-completions",
               "apiKey":"$OLD","models":[{"id":"a"}]}}}"#,
        );
        let edited = NewProvider {
            id: "local".into(),
            base_url: "http://x/v1".into(),
            api: "openai-completions".into(),
            api_key: String::new(),
            models: vec![model("a")],
        };
        update(&p, "local", &edited).unwrap();

        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert!(doc["providers"]["local"].get("apiKey").is_none());
    }

    #[test]
    fn an_edit_may_not_rename() {
        // The id is half of every provider/model reference elsewhere.
        let dir = tempfile::tempdir().unwrap();
        let original = r#"{"providers":{"local":{"baseUrl":"http://x/v1","api":"openai-completions","models":[{"id":"a"}]}}}"#;
        let p = write(dir.path(), original);

        let mut renamed = valid();
        renamed.id = "elsewhere".into();
        assert!(update(&p, "local", &renamed).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), original);
    }

    #[test]
    fn an_edit_does_not_collide_with_itself() {
        // Validation must not treat the provider being edited as a duplicate.
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            r#"{"providers":{"local":{"baseUrl":"http://x/v1","api":"openai-completions","models":[{"id":"a"}]}}}"#,
        );
        let mut edited = valid();
        edited.id = "local".into();
        assert!(update(&p, "local", &edited).is_ok());
    }

    #[test]
    fn an_invalid_edit_never_reaches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let original = r#"{"providers":{"local":{"baseUrl":"http://x/v1","api":"openai-completions","models":[{"id":"a"}]}}}"#;
        let p = write(dir.path(), original);

        let mut bad = valid();
        bad.id = "local".into();
        bad.models.clear();
        assert!(update(&p, "local", &bad).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), original);
    }

    #[test]
    fn removing_takes_only_the_named_provider() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            r#"{"providers":{"gone":{"baseUrl":"http://a/v1","api":"openai-completions","models":[{"id":"x"}]},
               "kept":{"baseUrl":"http://b/v1","api":"openai-completions","models":[{"id":"y"}]}},
               "somethingElse":7}"#,
        );
        remove(&p, "gone").unwrap();

        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert!(doc["providers"].get("gone").is_none());
        assert_eq!(doc["providers"]["kept"]["baseUrl"], "http://b/v1");
        assert_eq!(doc["somethingElse"], 7);
    }

    #[test]
    fn removing_something_absent_is_an_error() {
        // Silently succeeding would tell the user something was deleted when
        // whatever they meant is still there, perhaps under another name.
        let dir = tempfile::tempdir().unwrap();
        let p = write(dir.path(), r#"{"providers":{}}"#);
        assert!(remove(&p, "nope").is_err());
    }

    #[test]
    fn references_find_every_place_a_provider_is_pinned() {
        let places = vec![
            ("project PiG", Some("anthropic/claude")),
            ("project games", Some("doomed/model-a")),
            ("PiG defaults", Some("doomed/model-b")),
            ("pi settings", None),
            // A provider whose name merely starts the same must not match.
            ("project other", Some("doomed-too/model-c")),
        ];
        let found = references("doomed", places);
        assert_eq!(
            found
                .iter()
                .map(|r| r.where_used.as_str())
                .collect::<Vec<_>>(),
            vec!["project games", "PiG defaults"]
        );
        assert_eq!(found[0].model, "doomed/model-a");
    }

    #[test]
    fn an_unreferenced_provider_reports_nothing() {
        let places = vec![("project PiG", Some("anthropic/claude"))];
        assert!(references("local", places).is_empty());
    }

    #[test]
    fn a_backup_is_made_only_when_there_is_something_to_back_up() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("models.json");
        assert_eq!(back_up(&missing).unwrap(), None);

        let p = write(dir.path(), r#"{"providers":{}}"#);
        let backup = back_up(&p).unwrap().expect("a backup");
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            r#"{"providers":{}}"#
        );
    }

    #[test]
    fn the_written_provider_reads_back_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(dir.path(), "{}");
        let mut new = valid();
        new.api_key = "$K".into();
        new.models = vec![ModelEntry {
            id: "m1".into(),
            name: Some("Model One".into()),
            context_window: Some(32768),
            reasoning: Some(true),
        }];
        add(&p, &new).unwrap();

        let got = read(&p).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].base_url.as_deref(), Some("http://127.0.0.1:8080/v1"));
        assert_eq!(got[0].models[0].name.as_deref(), Some("Model One"));
        assert_eq!(got[0].models[0].context_window, Some(32768));
        assert_eq!(got[0].models[0].reasoning, Some(true));
    }
}
