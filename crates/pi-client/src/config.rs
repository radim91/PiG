//! XDG paths and the `config.toml` / `state.toml` files.
//!
//! All PiG state is user-global under XDG and never inside a user repository
//! (AGENTS.md § Storage):
//!
//! - `$XDG_CONFIG_HOME/pig/config.toml` — settings and global defaults
//! - `$XDG_DATA_HOME/pig/projects.toml` — project registry (see `project`)
//! - `$XDG_STATE_HOME/pig/` — `pig.log` and `state.toml` (volatile UI state)
//!
//! Every file carries a top-level `schema_version` for future migrations.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Schema version written by this build.
pub const SCHEMA_VERSION: u32 = 1;

const APP_DIR: &str = "pig";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not determine XDG base directories for the current user")]
    NoHome,
    #[error("i/o error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("malformed TOML in {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("could not serialize {path}: {source}")]
    Serialize {
        path: PathBuf,
        #[source]
        source: toml::ser::Error,
    },
    #[error("{path} has schema_version {found}, this build supports up to {supported}")]
    UnsupportedSchema {
        path: PathBuf,
        found: u32,
        supported: u32,
    },
}

/// Resolved XDG locations for PiG's own files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl Paths {
    /// Resolve from the environment, honouring `XDG_*` overrides.
    pub fn from_env() -> Result<Self, ConfigError> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or(ConfigError::NoHome)?;

        let xdg = |var: &str, default: &str| -> PathBuf {
            match std::env::var_os(var) {
                Some(v) if !v.is_empty() => PathBuf::from(v),
                _ => home.join(default),
            }
        };

        Ok(Self {
            config_dir: xdg("XDG_CONFIG_HOME", ".config").join(APP_DIR),
            data_dir: xdg("XDG_DATA_HOME", ".local/share").join(APP_DIR),
            state_dir: xdg("XDG_STATE_HOME", ".local/state").join(APP_DIR),
        })
    }

    /// Root all three directories under one base. Used by tests.
    pub fn rooted_at(base: impl AsRef<Path>) -> Self {
        let base = base.as_ref();
        Self {
            config_dir: base.join("config").join(APP_DIR),
            data_dir: base.join("data").join(APP_DIR),
            state_dir: base.join("state").join(APP_DIR),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn projects_file(&self) -> PathBuf {
        self.data_dir.join("projects.toml")
    }

    /// Prompt chains. User data like the registry, never inside a project.
    pub fn chains_file(&self) -> PathBuf {
        self.data_dir.join("chains.toml")
    }

    pub fn state_file(&self) -> PathBuf {
        self.state_dir.join("state.toml")
    }

    pub fn log_file(&self) -> PathBuf {
        self.state_dir.join("pig.log")
    }

    /// Create every directory PiG writes into.
    pub fn ensure_dirs(&self) -> Result<(), ConfigError> {
        for dir in [&self.config_dir, &self.data_dir, &self.state_dir] {
            std::fs::create_dir_all(dir).map_err(|source| ConfigError::Io {
                path: dir.clone(),
                source,
            })?;
        }
        Ok(())
    }
}

/// Where Pi itself stores sessions. PiG reads these, never writes them.
pub fn pi_sessions_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| h.join(".pi").join("agent").join("sessions"))
}

/// `$XDG_CONFIG_HOME/pig/config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub defaults: Defaults,
    #[serde(default)]
    pub logging: Logging,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            defaults: Defaults::default(),
            logging: Logging::default(),
        }
    }
}

/// Global defaults that project entries inherit unless they override them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Defaults {
    /// `provider/model-id`, e.g. `anthropic/claude-sonnet-4-5`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// Fallback verdict when a project has no policy override.
    #[serde(default = "default_permission_policy")]
    pub permission_policy: String,
    /// Extra instructions appended to every agent's system prompt.
    ///
    /// Passed as `--append-system-prompt`. Verified against pi 1.6.1 in RPC
    /// mode: asked a question in English with "always reply in Czech"
    /// appended, the model answered in Czech — so this reaches the model
    /// rather than being a CLI-only flag.
    ///
    /// Appended, never replacing: `--system-prompt` would discard pi's own
    /// coding-assistant prompt, and with it the tool instructions the agent
    /// needs to work at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_rules: Option<String>,
    /// Notify on the desktop when a run finishes while it is not being
    /// watched. On by default: the point of the feature is to be told
    /// without having asked.
    #[serde(default = "default_true")]
    pub notify_on_finish: bool,
    /// Explicit `pi` binary path for non-standard installs. Config-file only in
    /// v1 — deliberately not exposed in the preferences UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_binary: Option<String>,
    /// Hide a chat from the sidebar once it has gone untouched this long.
    ///
    /// Archiving only, never deleting: the session file stays where Pi put it
    /// and the chat is still listed in the archive dialog and in the Pi TUI.
    /// `0` turns it off.
    #[serde(default = "default_archive_after_days")]
    pub archive_after_days: u32,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            model: None,
            thinking_level: None,
            permission_policy: default_permission_policy(),
            agent_rules: None,
            notify_on_finish: true,
            pi_binary: None,
            archive_after_days: default_archive_after_days(),
        }
    }
}

fn default_archive_after_days() -> u32 {
    10
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Logging {
    /// A `tracing` filter directive, e.g. `pig=debug,pi_client=trace`.
    #[serde(default = "default_log_level")]
    pub level: String,
}

impl Default for Logging {
    fn default() -> Self {
        Self {
            level: default_log_level(),
        }
    }
}

/// `$XDG_STATE_HOME/pig/state.toml`: volatile, UI-owned, churns constantly.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub window: WindowState,
    /// Keyed by project id (ULID), not path, so renames do not orphan entries.
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectState>,
    /// `provider/model` ids the last connected child reported.
    ///
    /// Volatile and advisory, which is why it lives here rather than in
    /// configuration: it exists so the chain editor can offer a model list
    /// before any project is connected. `get_available_models` is answered by
    /// a running child, so with no child the list is empty and the editor
    /// silently offers one option — which reads as broken rather than as
    /// not-yet-known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    #[serde(default = "default_width")]
    pub width: i32,
    #[serde(default = "default_height")]
    pub height: i32,
    #[serde(default)]
    pub maximized: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: default_width(),
            height: default_height(),
            maximized: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_chat_id: Option<String>,
    #[serde(default)]
    pub sidebar_scroll: f64,
    /// Where the transcript was scrolled to, per chat.
    ///
    /// A long chat is read, not skimmed: reopening at the end loses the place
    /// the reader had found, and search is a way to find it again only if
    /// they remember the words.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub chat_scroll: std::collections::BTreeMap<String, f64>,
    /// Half-written messages, per chat.
    ///
    /// Switching chats is constant once background runs work, and an
    /// unfinished message was the last thing PiG dropped without saying so.
    /// Volatile and UI-owned, so it belongs here rather than in the
    /// registry: it changes on every chat switch, like the scroll position
    /// beside it.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub drafts: std::collections::BTreeMap<String, String>,
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}
fn default_true() -> bool {
    true
}

fn default_permission_policy() -> String {
    "ask".to_string()
}
fn default_log_level() -> String {
    "info".to_string()
}
fn default_width() -> i32 {
    1200
}
fn default_height() -> i32 {
    800
}

impl Config {
    /// Load, or return defaults when the file does not exist yet.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let Some(config) = load_toml::<Self>(path)? else {
            return Ok(Self::default());
        };
        check_schema(path, config.schema_version)?;
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        save_toml(path, self)
    }
}

impl State {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let Some(state) = load_toml::<Self>(path)? else {
            return Ok(Self {
                schema_version: SCHEMA_VERSION,
                ..Default::default()
            });
        };
        check_schema(path, state.schema_version)?;
        Ok(state)
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        save_toml(path, self)
    }
}

pub(crate) fn check_schema(path: &Path, found: u32) -> Result<(), ConfigError> {
    if found > SCHEMA_VERSION {
        return Err(ConfigError::UnsupportedSchema {
            path: path.to_path_buf(),
            found,
            supported: SCHEMA_VERSION,
        });
    }
    Ok(())
}

pub(crate) fn load_toml<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            })
        }
    };
    toml::from_str(&text)
        .map(Some)
        .map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })
}

/// Write atomically: render to a sibling temp file, then rename. Prevents a
/// crash mid-write from truncating the user's registry or settings.
pub(crate) fn save_toml<T: Serialize>(path: &Path, value: &T) -> Result<(), ConfigError> {
    let text = toml::to_string_pretty(value).map_err(|source| ConfigError::Serialize {
        path: path.to_path_buf(),
        source,
    })?;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text.as_bytes()).map_err(|source| ConfigError::Io {
        path: tmp.clone(),
        source,
    })?;
    std::fs::rename(&tmp, path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_respect_xdg_layout() {
        let p = Paths::rooted_at("/base");
        assert_eq!(
            p.config_file(),
            PathBuf::from("/base/config/pig/config.toml")
        );
        assert_eq!(
            p.projects_file(),
            PathBuf::from("/base/data/pig/projects.toml")
        );
        assert_eq!(p.state_file(), PathBuf::from("/base/state/pig/state.toml"));
        assert_eq!(p.log_file(), PathBuf::from("/base/state/pig/pig.log"));
    }

    #[test]
    fn missing_config_yields_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(&dir.path().join("config.toml")).unwrap();
        assert_eq!(cfg.schema_version, SCHEMA_VERSION);
        assert_eq!(cfg.defaults.permission_policy, "ask");
        assert_eq!(cfg.logging.level, "info");
        assert!(cfg.defaults.pi_binary.is_none());
    }

    #[test]
    fn round_trips_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pig").join("config.toml");
        let mut cfg = Config::default();
        cfg.defaults.model = Some("anthropic/claude-sonnet-4-5".into());
        cfg.defaults.thinking_level = Some("medium".into());
        cfg.logging.level = "pig=debug,pi_client=trace".into();
        cfg.save(&path).unwrap();

        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded, cfg);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("schema_version = 1"), "{text}");
    }

    #[test]
    fn parses_documented_config_layout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
schema_version = 1

[defaults]
model = "anthropic/claude-sonnet-4-5"
thinking_level = "medium"
permission_policy = "ask"

[logging]
level = "info"
"#,
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(
            cfg.defaults.model.as_deref(),
            Some("anthropic/claude-sonnet-4-5")
        );
        assert_eq!(cfg.defaults.thinking_level.as_deref(), Some("medium"));
    }

    #[test]
    fn newer_schema_is_rejected_loudly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "schema_version = 99\n").unwrap();
        match Config::load(&path) {
            Err(ConfigError::UnsupportedSchema {
                found, supported, ..
            }) => {
                assert_eq!(found, 99);
                assert_eq!(supported, SCHEMA_VERSION);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn malformed_toml_names_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "this is not = = toml").unwrap();
        let err = Config::load(&path).unwrap_err();
        assert!(err.to_string().contains("config.toml"), "{err}");
    }

    #[test]
    fn state_round_trips_with_project_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.toml");
        let mut state = State {
            schema_version: SCHEMA_VERSION,
            window: WindowState {
                width: 1400,
                height: 900,
                maximized: true,
            },
            projects: BTreeMap::new(),
            known_models: vec!["anthropic/haiku".into()],
        };
        state.projects.insert(
            "01JA3ZXG3VQ8K4N7R2E9P6H1YB".into(),
            ProjectState {
                last_chat_id: Some("abc".into()),
                sidebar_scroll: 12.5,
                chat_scroll: Default::default(),
                drafts: Default::default(),
            },
        );
        state.save(&path).unwrap();
        assert_eq!(State::load(&path).unwrap(), state);
    }

    #[test]
    fn save_is_atomic_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        Config::default().save(&path).unwrap();
        assert!(path.exists());
        assert!(!path.with_extension("toml.tmp").exists());
    }

    #[test]
    fn ensure_dirs_creates_all_three() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::rooted_at(dir.path());
        paths.ensure_dirs().unwrap();
        assert!(paths.config_dir.is_dir());
        assert!(paths.data_dir.is_dir());
        assert!(paths.state_dir.is_dir());
    }
}
