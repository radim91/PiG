//! The project registry: `$XDG_DATA_HOME/pig/projects.toml`.
//!
//! A project is a registered directory plus metadata. PiG writes nothing into
//! the project itself (AGENTS.md § Storage).
//!
//! Entries carry a stable ULID `id` independent of `path` / `display_name`, so
//! renaming or moving a project does not orphan references to it from
//! `state.toml`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::config::{check_schema, load_toml, save_toml, ConfigError, SCHEMA_VERSION};
use crate::project::policy::PermissionPolicy;

/// The whole `projects.toml` file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectRegistry {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default, rename = "projects")]
    pub projects: Vec<Project>,
}

impl Default for ProjectRegistry {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            projects: Vec::new(),
        }
    }
}

/// One registered project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// Stable ULID, independent of path and display name.
    pub id: String,
    pub path: PathBuf,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Sidebar accent colour. Absent uses a stable default derived from `id`,
    /// so a project has a colour without one being stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<crate::project::accent::Accent>,
    /// `provider/model-id`; absent inherits `config.toml`'s `[defaults]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// Extra system-prompt rules for this project only.
    ///
    /// **Added to** `config.toml`'s global rules rather than replacing them:
    /// measured against pi 1.8.0, repeating `--append-system-prompt` applies
    /// every occurrence — asked with two rules, the reply obeyed both. So a
    /// project says what is true of *this* repository without having to
    /// restate everything true of all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_rules: Option<String>,
    /// Absent inherits `config.toml`'s `[defaults] permission_policy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_policy: Option<PermissionPolicy>,
    /// Chats hidden from the sidebar, by session id.
    ///
    /// Archiving is PiG's answer to clutter: Pi exposes no delete command, and
    /// PiG must never write to `~/.pi/agent/sessions/`, so a chat the user is
    /// done with is hidden rather than removed. The session file is untouched
    /// and still visible in the Pi TUI.
    ///
    /// Stored here rather than in `state.toml` because it is a deliberate user
    /// choice that must survive, not volatile UI state.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub archived_chats: Vec<String>,
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

impl Project {
    /// Register a directory, deriving the display name from its last component.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let display_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        Self {
            id: Ulid::new().to_string(),
            path,
            display_name,
            created_at: Some(now_rfc3339()),
            icon: None,
            accent: None,
            model: None,
            thinking_level: None,
            agent_rules: None,
            permission_policy: None,
            archived_chats: Vec::new(),
        }
    }

    /// The accent to draw, falling back to a stable per-id default.
    pub fn accent(&self) -> crate::project::accent::Accent {
        self.accent
            .unwrap_or_else(|| crate::project::accent::Accent::default_for(&self.id))
    }

    pub fn is_archived(&self, session_id: &str) -> bool {
        self.archived_chats.iter().any(|id| id == session_id)
    }

    /// Hide a chat. Idempotent, so repeated archiving cannot duplicate an id.
    pub fn archive_chat(&mut self, session_id: &str) {
        if !self.is_archived(session_id) {
            self.archived_chats.push(session_id.to_string());
        }
    }

    /// Unhide a chat. Returns whether it had been archived.
    pub fn unarchive_chat(&mut self, session_id: &str) -> bool {
        let before = self.archived_chats.len();
        self.archived_chats.retain(|id| id != session_id);
        self.archived_chats.len() != before
    }

    pub fn with_display_name(mut self, name: impl Into<String>) -> Self {
        self.display_name = name.into();
        self
    }

    /// Effective model: the project override, else the global default.
    pub fn effective_model<'a>(&'a self, default: Option<&'a str>) -> Option<&'a str> {
        self.model.as_deref().or(default)
    }

    /// Effective thinking level: the project override, else the global default.
    pub fn effective_thinking_level<'a>(&'a self, default: Option<&'a str>) -> Option<&'a str> {
        self.thinking_level.as_deref().or(default)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("{path} is already registered as project {existing_id}")]
    DuplicatePath { path: PathBuf, existing_id: String },
    #[error("no project with id {0}")]
    NoSuchProject(String),
}

impl ProjectRegistry {
    /// Load, or return an empty registry when the file does not exist yet.
    pub fn load(path: &Path) -> Result<Self, RegistryError> {
        let Some(registry) = load_toml::<Self>(path)? else {
            return Ok(Self::default());
        };
        check_schema(path, registry.schema_version)?;
        Ok(registry)
    }

    pub fn save(&self, path: &Path) -> Result<(), RegistryError> {
        save_toml(path, self)?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Project> {
        self.projects.iter_mut().find(|p| p.id == id)
    }

    pub fn by_path(&self, path: &Path) -> Option<&Project> {
        self.projects.iter().find(|p| p.path == path)
    }

    /// Register a project. A path may only be registered once.
    pub fn add(&mut self, project: Project) -> Result<&Project, RegistryError> {
        if let Some(existing) = self.by_path(&project.path) {
            return Err(RegistryError::DuplicatePath {
                path: project.path,
                existing_id: existing.id.clone(),
            });
        }
        self.projects.push(project);
        Ok(self.projects.last().expect("just pushed"))
    }

    /// Remove a project by id. Returns the removed entry.
    pub fn remove(&mut self, id: &str) -> Result<Project, RegistryError> {
        let idx = self
            .projects
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| RegistryError::NoSuchProject(id.to_string()))?;
        Ok(self.projects.remove(idx))
    }

    pub fn is_empty(&self) -> bool {
        self.projects.is_empty()
    }

    pub fn len(&self) -> usize {
        self.projects.len()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Project> {
        self.projects.iter()
    }
}

fn now_rfc3339() -> String {
    use time::format_description::well_known::Rfc3339;
    time::OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::policy::{DefaultPolicy, Rule};

    #[test]
    fn new_project_derives_name_and_ulid() {
        let p = Project::new("/home/radim/dev/PiG");
        assert_eq!(p.display_name, "PiG");
        assert_eq!(p.id.len(), 26, "ULIDs are 26 chars");
        assert!(Ulid::from_string(&p.id).is_ok());
        assert!(p.created_at.is_some());
    }

    #[test]
    fn missing_registry_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let r = ProjectRegistry::load(&dir.path().join("projects.toml")).unwrap();
        assert!(r.is_empty());
        assert_eq!(r.schema_version, SCHEMA_VERSION);
    }

    #[test]
    fn duplicate_path_is_rejected() {
        let mut r = ProjectRegistry::default();
        r.add(Project::new("/a/b")).unwrap();
        let err = r.add(Project::new("/a/b")).unwrap_err();
        assert!(matches!(err, RegistryError::DuplicatePath { .. }));
        assert_eq!(r.len(), 1);
    }

    #[test]
    fn remove_by_id() {
        let mut r = ProjectRegistry::default();
        let id = {
            let p = Project::new("/a/b");
            let id = p.id.clone();
            r.add(p).unwrap();
            id
        };
        assert_eq!(r.remove(&id).unwrap().path, PathBuf::from("/a/b"));
        assert!(r.is_empty());
        assert!(matches!(
            r.remove(&id).unwrap_err(),
            RegistryError::NoSuchProject(_)
        ));
    }

    #[test]
    fn round_trips_with_policy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.toml");

        let mut project = Project::new("/home/radim/dev/PiG");
        project.model = Some("anthropic/claude-sonnet-4-5".into());
        project.permission_policy = Some(PermissionPolicy {
            default: Some(DefaultPolicy::Ask),
            rules: vec![
                Rule::allow("bash", Some("git *".into())),
                Rule::deny("bash", Some("rm -rf *".into())),
            ],
        });

        let mut registry = ProjectRegistry::default();
        registry.add(project).unwrap();
        registry.save(&path).unwrap();

        let loaded = ProjectRegistry::load(&path).unwrap();
        assert_eq!(loaded, registry);
    }

    #[test]
    fn parses_documented_projects_layout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.toml");
        std::fs::write(
            &path,
            r#"
schema_version = 1

[[projects]]
id = "01JA3ZXG3VQ8K4N7R2E9P6H1YB"
path = "/home/radim/dev/PiG"
display_name = "PiG"
created_at = "2025-01-15T10:00:00Z"

[projects.permission_policy]
default = "ask"

[[projects.permission_policy.rules]]
tool = "bash"
pattern = "git *"
verdict = "allow"

[[projects.permission_policy.rules]]
verdict = "allow"
"#,
        )
        .unwrap();

        let r = ProjectRegistry::load(&path).unwrap();
        let p = r.get("01JA3ZXG3VQ8K4N7R2E9P6H1YB").unwrap();
        assert_eq!(p.display_name, "PiG");
        assert_eq!(p.path, PathBuf::from("/home/radim/dev/PiG"));
        let policy = p.permission_policy.as_ref().unwrap();
        assert_eq!(policy.default, Some(DefaultPolicy::Ask));
        assert_eq!(policy.rules.len(), 2);
        assert_eq!(policy.rules[1], Rule::allow_all());
    }

    #[test]
    fn archiving_is_idempotent_and_reversible() {
        let mut p = Project::new("/a/b");
        assert!(!p.is_archived("sess-1"));

        p.archive_chat("sess-1");
        p.archive_chat("sess-1");
        assert!(p.is_archived("sess-1"));
        assert_eq!(p.archived_chats.len(), 1, "must not duplicate an id");

        assert!(p.unarchive_chat("sess-1"));
        assert!(!p.is_archived("sess-1"));
        // Unarchiving something that was not archived is harmless.
        assert!(!p.unarchive_chat("sess-1"));
    }

    #[test]
    fn archiving_one_chat_does_not_affect_others() {
        let mut p = Project::new("/a/b");
        p.archive_chat("a");
        p.archive_chat("b");
        p.unarchive_chat("a");
        assert!(!p.is_archived("a"));
        assert!(p.is_archived("b"));
    }

    #[test]
    fn archived_chats_round_trip_through_the_registry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.toml");

        let mut project = Project::new("/a/b");
        project.archive_chat("sess-1");
        project.archive_chat("sess-2");
        let mut registry = ProjectRegistry::default();
        registry.add(project).unwrap();
        registry.save(&path).unwrap();

        let loaded = ProjectRegistry::load(&path).unwrap();
        assert_eq!(loaded, registry);
        assert!(loaded.projects[0].is_archived("sess-2"));
    }

    #[test]
    fn a_project_with_no_archived_chats_writes_no_key() {
        let mut r = ProjectRegistry::default();
        r.add(Project::new("/a/b")).unwrap();
        let text = toml::to_string_pretty(&r).unwrap();
        assert!(!text.contains("archived_chats"), "{text}");
    }

    #[test]
    fn unset_fields_inherit_defaults() {
        let p = Project::new("/a/b");
        assert_eq!(
            p.effective_model(Some("anthropic/claude-sonnet-4-5")),
            Some("anthropic/claude-sonnet-4-5")
        );
        let mut p2 = p.clone();
        p2.model = Some("openai/gpt-4o".into());
        assert_eq!(
            p2.effective_model(Some("anthropic/claude-sonnet-4-5")),
            Some("openai/gpt-4o")
        );
        assert_eq!(p.effective_thinking_level(Some("medium")), Some("medium"));
    }

    #[test]
    fn newer_schema_version_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.toml");
        std::fs::write(&path, "schema_version = 42\n").unwrap();
        assert!(matches!(
            ProjectRegistry::load(&path),
            Err(RegistryError::Config(ConfigError::UnsupportedSchema { .. }))
        ));
    }

    #[test]
    fn empty_policy_is_omitted_from_output() {
        let mut r = ProjectRegistry::default();
        r.add(Project::new("/a/b")).unwrap();
        let text = toml::to_string_pretty(&r).unwrap();
        assert!(!text.contains("permission_policy"), "{text}");
        assert!(!text.contains("icon"), "{text}");
    }
}
