//! Prompt chains: `$XDG_DATA_HOME/pig/chains.toml`.
//!
//! A chain is a prepared sequence of prompts that run one after another in a
//! **single session**, each step optionally on its own model. The user writes
//! the chain while idle and runs it later; each step sees the previous steps'
//! output because they share the conversation, so "based on step 1" needs no
//! plumbing.
//!
//! Measured against pi 1.9.1 before any of this was built: a `set_model`
//! between two prompts of one session switches the model and the conversation
//! carries across it — step 2 on `anthropic/claude-haiku-4-5` recalled a code
//! word given to step 1 on a local `llamacpp-qwen4-35b`. That is the whole
//! mechanism; the rest is bookkeeping.
//!
//! A chain is a **recipe**, not a chat. It is user-global data like the
//! project registry, never written into a project, and running one posts into
//! an ordinary session rather than creating a chat type of its own.
//!
//! This module is deliberately GTK-free and knows nothing about running a
//! chain: it is the document and its rules. The runner lives in `pig`.

use serde::{Deserialize, Serialize};
use std::path::Path;
use ulid::Ulid;

use crate::config::{check_schema, load_toml, save_toml, ConfigError, SCHEMA_VERSION};

/// The whole `chains.toml` file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChainLibrary {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default, rename = "chains")]
    pub chains: Vec<Chain>,
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

impl Default for ChainLibrary {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            chains: Vec::new(),
        }
    }
}

/// One prepared sequence of prompts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chain {
    /// Stable ULID, independent of the name, so renaming orphans nothing.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub run_mode: RunMode,
    #[serde(default, rename = "steps")]
    pub steps: Vec<Step>,
}

/// One step: a prompt, and the model to run it on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub prompt: String,
    /// `provider/model`, or `None` to run on whatever the chat is already on.
    ///
    /// Optional rather than required because "continue on the current model"
    /// is a real intention, and forcing a choice would make every chain break
    /// the moment it is run against a machine with different providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Whether the runner pauses between steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// Run every step without stopping. The default: a chain exists to be
    /// started and left alone.
    #[default]
    Automatic,
    /// Stop after each step so the output can be read before the next model
    /// spends anything.
    Review,
}

impl RunMode {
    pub fn label(&self) -> &'static str {
        match self {
            RunMode::Automatic => "Run every step",
            RunMode::Review => "Pause after each step",
        }
    }
}

/// What is wrong with a chain, in the words the user needs to fix it.
///
/// Structural only. Whether a step's model actually resolves is a question
/// about the machine the chain is run on, not about the chain, and is checked
/// by the runner at run time against the live model list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainProblem {
    NoName,
    NoSteps,
    /// A step with nothing to send. Carries the 1-based step number, which is
    /// what the editor shows.
    EmptyStep(usize),
}

impl std::fmt::Display for ChainProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChainProblem::NoName => write!(f, "The chain needs a name"),
            ChainProblem::NoSteps => write!(f, "The chain has no steps"),
            ChainProblem::EmptyStep(n) => write!(f, "Step {n} has no prompt"),
        }
    }
}

impl Chain {
    /// A new chain with one empty step, as the editor opens it.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Ulid::new().to_string(),
            name: name.into(),
            run_mode: RunMode::default(),
            steps: vec![Step {
                prompt: String::new(),
                model: None,
            }],
        }
    }

    /// Everything structurally wrong with this chain, in reading order.
    ///
    /// All problems at once rather than the first: fixing one at a time and
    /// being told about the next is how a three-field form becomes three
    /// round trips.
    pub fn problems(&self) -> Vec<ChainProblem> {
        let mut problems = Vec::new();
        if self.name.trim().is_empty() {
            problems.push(ChainProblem::NoName);
        }
        if self.steps.is_empty() {
            problems.push(ChainProblem::NoSteps);
        }
        for (index, step) in self.steps.iter().enumerate() {
            if step.prompt.trim().is_empty() {
                problems.push(ChainProblem::EmptyStep(index + 1));
            }
        }
        problems
    }

    pub fn is_runnable(&self) -> bool {
        self.problems().is_empty()
    }

    /// Every distinct model the chain names, in step order.
    ///
    /// The runner checks these against the live list **before** step 1: a
    /// model that has gone missing should stop the chain at the start, naming
    /// the step, rather than three steps in after the earlier ones have been
    /// paid for.
    pub fn models(&self) -> Vec<&str> {
        let mut seen: Vec<&str> = Vec::new();
        for model in self.steps.iter().filter_map(|s| s.model.as_deref()) {
            if !seen.contains(&model) {
                seen.push(model);
            }
        }
        seen
    }

    /// A one-line description for the library list.
    pub fn summary(&self) -> String {
        let steps = match self.steps.len() {
            1 => "1 step".to_string(),
            n => format!("{n} steps"),
        };
        match self.models().len() {
            0 => steps,
            1 => format!("{steps} \u{b7} 1 model"),
            n => format!("{steps} \u{b7} {n} models"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ChainError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("no chain with id {0}")]
    NoSuchChain(String),
}

impl ChainLibrary {
    /// Load, or return an empty library when the file does not exist yet.
    ///
    /// A missing file is not an error: it is what every machine has before
    /// the first chain is written.
    pub fn load(path: &Path) -> Result<Self, ChainError> {
        let Some(library) = load_toml::<Self>(path)? else {
            return Ok(Self::default());
        };
        check_schema(path, library.schema_version)?;
        Ok(library)
    }

    pub fn save(&self, path: &Path) -> Result<(), ChainError> {
        save_toml(path, self)?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&Chain> {
        self.chains.iter().find(|c| c.id == id)
    }

    pub fn is_empty(&self) -> bool {
        self.chains.is_empty()
    }

    pub fn len(&self) -> usize {
        self.chains.len()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Chain> {
        self.chains.iter()
    }

    /// Add a new chain, or replace the existing one with the same id.
    ///
    /// One entry point for both, because the editor cannot tell the two apart
    /// and a separate `add` would differ only in failing when it guessed
    /// wrong.
    pub fn put(&mut self, chain: Chain) {
        match self.chains.iter_mut().find(|c| c.id == chain.id) {
            Some(existing) => *existing = chain,
            None => self.chains.push(chain),
        }
    }

    pub fn remove(&mut self, id: &str) -> Result<Chain, ChainError> {
        let index = self
            .chains
            .iter()
            .position(|c| c.id == id)
            .ok_or_else(|| ChainError::NoSuchChain(id.to_string()))?;
        Ok(self.chains.remove(index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain_with(steps: Vec<Step>) -> Chain {
        Chain {
            id: "01TEST".into(),
            name: "Build a game".into(),
            run_mode: RunMode::Automatic,
            steps,
        }
    }

    fn step(prompt: &str, model: Option<&str>) -> Step {
        Step {
            prompt: prompt.into(),
            model: model.map(str::to_string),
        }
    }

    #[test]
    fn a_new_chain_starts_with_one_empty_step() {
        let chain = Chain::new("Untitled");
        assert_eq!(chain.steps.len(), 1);
        assert_eq!(chain.run_mode, RunMode::Automatic);
        assert!(!chain.id.is_empty());
    }

    #[test]
    fn two_new_chains_do_not_share_an_id() {
        assert_ne!(Chain::new("a").id, Chain::new("b").id);
    }

    /// Every problem at once: fixing one and being told about the next is how
    /// a short form becomes several round trips.
    #[test]
    fn problems_are_reported_together() {
        let chain = Chain {
            name: "  ".into(),
            ..chain_with(vec![step("ok", None), step("   ", None)])
        };
        assert_eq!(
            chain.problems(),
            vec![ChainProblem::NoName, ChainProblem::EmptyStep(2)]
        );
        assert!(!chain.is_runnable());
    }

    /// Step numbers are 1-based, because that is what the editor shows.
    #[test]
    fn an_empty_step_is_named_by_its_position() {
        let chain = chain_with(vec![step("", None)]);
        assert_eq!(chain.problems()[0].to_string(), "Step 1 has no prompt");
    }

    #[test]
    fn a_chain_with_no_steps_says_so() {
        assert_eq!(
            chain_with(Vec::new()).problems(),
            vec![ChainProblem::NoSteps]
        );
    }

    #[test]
    fn a_complete_chain_has_no_problems() {
        let chain = chain_with(vec![
            step("research", Some("local/qwen")),
            step("design", None),
        ]);
        assert!(chain.is_runnable());
    }

    /// A step may leave the model alone: "carry on with whatever this chat is
    /// using" is a real intention, and requiring a model would break every
    /// chain run on a machine with different providers.
    #[test]
    fn a_step_without_a_model_is_valid() {
        let chain = chain_with(vec![step("carry on", None)]);
        assert!(chain.is_runnable());
        assert!(chain.models().is_empty());
    }

    #[test]
    fn models_are_listed_once_each_in_step_order() {
        let chain = chain_with(vec![
            step("a", Some("local/qwen")),
            step("b", Some("anthropic/haiku")),
            step("c", Some("local/qwen")),
            step("d", None),
        ]);
        assert_eq!(chain.models(), vec!["local/qwen", "anthropic/haiku"]);
    }

    #[test]
    fn the_summary_counts_steps_and_models() {
        assert_eq!(
            chain_with(vec![step("a", Some("x/y"))]).summary(),
            "1 step \u{b7} 1 model"
        );
        assert_eq!(
            chain_with(vec![step("a", Some("x/y")), step("b", Some("p/q"))]).summary(),
            "2 steps \u{b7} 2 models"
        );
        assert_eq!(chain_with(vec![step("a", None)]).summary(), "1 step");
    }

    #[test]
    fn put_adds_then_replaces_by_id() {
        let mut library = ChainLibrary::default();
        library.put(chain_with(vec![step("a", None)]));
        assert_eq!(library.len(), 1);

        let mut edited = chain_with(vec![step("b", None)]);
        edited.name = "Renamed".into();
        library.put(edited);
        assert_eq!(library.len(), 1, "same id must replace, not duplicate");
        assert_eq!(library.get("01TEST").unwrap().name, "Renamed");
    }

    #[test]
    fn removing_something_absent_is_an_error() {
        let mut library = ChainLibrary::default();
        assert!(library.remove("nope").is_err());
    }

    /// A missing file is what every machine has before the first chain is
    /// written, so it is an empty library rather than a failure.
    #[test]
    fn a_missing_file_loads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let library = ChainLibrary::load(&dir.path().join("chains.toml")).unwrap();
        assert!(library.is_empty());
    }

    #[test]
    fn a_library_round_trips_through_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chains.toml");

        let mut library = ChainLibrary::default();
        library.put(chain_with(vec![
            step("Analyse the market", Some("llamacpp-qwen4-35b/qwen4-35b")),
            step(
                "Design it, based on step 1",
                Some("anthropic/claude-opus-4-5"),
            ),
            step("Carry on", None),
        ]));
        library.save(&path).unwrap();

        let loaded = ChainLibrary::load(&path).unwrap();
        assert_eq!(loaded, library);

        // The optional model is omitted rather than written as an empty
        // string, so a hand-edited file stays readable.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("schema_version"), "{text}");
        assert!(!text.contains("model = \"\""), "{text}");
    }

    #[test]
    fn run_mode_round_trips_as_snake_case() {
        let mut chain = chain_with(vec![step("a", None)]);
        chain.run_mode = RunMode::Review;
        let text = toml::to_string_pretty(&ChainLibrary {
            schema_version: SCHEMA_VERSION,
            chains: vec![chain],
        })
        .unwrap();
        assert!(text.contains("run_mode = \"review\""), "{text}");
    }
}
