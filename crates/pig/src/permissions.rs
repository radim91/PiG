//! Locating and configuring the bundled permission extension.
//!
//! Pi has no built-in tool-approval system, so PiG ships its own extension and
//! loads it into every child with `-e`. The extension reads an effective policy
//! document from the path given in `PIG_POLICY_FILE`.

use std::path::{Path, PathBuf};

use pi_client::config::Paths;
use pi_client::project::{DefaultPolicy, PolicyDocument, Project};

/// Environment variable naming the policy file, read by the extension.
pub const POLICY_ENV: &str = "PIG_POLICY_FILE";

/// Filename of the bundled extension.
const EXTENSION_FILE: &str = "pig-permissions.ts";

/// Locate the bundled extension, in a location `pi` can actually read.
///
/// Inside a Flatpak this is not simply where the file was installed: `pi` runs
/// on the **host** via `flatpak-spawn`, so it cannot open `/app/share/...`,
/// which exists only inside the sandbox. The file is therefore copied into the
/// host-visible state directory and that copy's path is handed to `pi`.
///
/// Outside a sandbox, checked in order:
/// 1. `PIG_EXTENSION_PATH`, for development and unusual installs.
/// 2. Next to the running binary (`<bin>/../share/pig/`, and the binary's own
///    directory), covering the Arch layout.
/// 3. The source tree's `extension/` directory, so `cargo run` works.
pub fn extension_path_for(paths: &Paths) -> Option<PathBuf> {
    let installed = extension_path()?;

    if !pi_client::rpc::transport::in_flatpak_sandbox() {
        return Some(installed);
    }

    // Stage a host-readable copy. Rewritten on every launch so an app update
    // cannot leave a stale gate behind.
    let staged = paths.state_dir.join(EXTENSION_FILE);
    match std::fs::read(&installed).and_then(|bytes| {
        std::fs::create_dir_all(&paths.state_dir)?;
        std::fs::write(&staged, bytes)
    }) {
        Ok(()) => {
            tracing::info!(path = %staged.display(), "staged permission extension for the host");
            Some(staged)
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to stage the permission extension");
            None
        }
    }
}

/// Where the extension was installed, before any sandbox staging.
pub fn extension_path() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("PIG_EXTENSION_PATH") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
        tracing::warn!(path = %path.display(), "PIG_EXTENSION_PATH is not a file");
    }

    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(EXTENSION_FILE));
            candidates.push(dir.join("../share/pig").join(EXTENSION_FILE));
            // cargo's target/<profile>/pig -> repository root
            candidates.push(dir.join("../../extension").join(EXTENSION_FILE));
        }
    }
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../extension")
            .join(EXTENSION_FILE),
    );

    candidates
        .into_iter()
        .find(|p| p.is_file())
        .and_then(|p| p.canonicalize().ok())
}

/// Path of a project's policy file, under PiG's own state directory.
///
/// Keyed by project id, never written inside the user's repository.
///
/// Inside a Flatpak this path must also be readable by `pi` on the host, since
/// the extension runs there. `XDG_STATE_HOME` in the sandbox resolves to
/// `~/.var/app/<app-id>/.local/state`, which is a real host directory, so the
/// same path works on both sides — unlike `/app`, which does not exist outside.
pub fn policy_file(paths: &Paths, project_id: &str) -> PathBuf {
    paths
        .state_dir
        .join("policies")
        .join(format!("{project_id}.json"))
}

/// Write a project's effective policy where the extension will read it.
///
/// Inheritance from `config.toml` is resolved here, so the extension never has
/// to know about it.
pub fn write_policy(
    paths: &Paths,
    project: &Project,
    inherited: DefaultPolicy,
) -> std::io::Result<PathBuf> {
    let policy = project.permission_policy.clone().unwrap_or_default();
    let path = policy_file(paths, &project.id);
    PolicyDocument::new(&policy, inherited).write(&path)?;
    Ok(path)
}

/// Parse `config.toml`'s `[defaults] permission_policy`.
///
/// An unrecognized value falls back to `ask` rather than failing the launch:
/// the safe reading of a typo is to keep asking.
pub fn inherited_default(configured: &str) -> DefaultPolicy {
    DefaultPolicy::parse(configured).unwrap_or_else(|| {
        tracing::warn!(
            value = configured,
            "unrecognized permission_policy; falling back to `ask`"
        );
        DefaultPolicy::Ask
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_client::project::{PermissionPolicy, Rule, Verdict};

    #[test]
    fn policy_file_lives_under_state_not_the_project() {
        let paths = Paths::rooted_at("/base");
        let path = policy_file(&paths, "01ABC");
        assert!(path.starts_with("/base/state/pig"), "{}", path.display());
        assert!(path.ends_with("01ABC.json"));
    }

    #[test]
    fn unknown_default_falls_back_to_ask() {
        assert_eq!(inherited_default("deny"), DefaultPolicy::Deny);
        assert_eq!(
            inherited_default("allow_project"),
            DefaultPolicy::AllowProject
        );
        assert_eq!(inherited_default("nonsense"), DefaultPolicy::Ask);
    }

    #[test]
    fn written_policy_resolves_inheritance_and_lists_read_only_tools() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::rooted_at(dir.path());
        let project = Project::new("/home/u/proj");

        let path = write_policy(&paths, &project, DefaultPolicy::Deny).unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();

        // The project sets no default, so the inherited one must be baked in.
        assert_eq!(doc["default"], "deny");
        assert_eq!(doc["version"], 1);
        let tools = doc["readOnlyTools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t == "read"));
        assert!(!tools.iter().any(|t| t == "bash"));
    }

    #[test]
    fn project_override_wins_over_inherited_default() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::rooted_at(dir.path());
        let mut project = Project::new("/home/u/proj");
        project.permission_policy = Some(PermissionPolicy {
            default: Some(DefaultPolicy::AllowProject),
            rules: vec![Rule {
                tool: Some("bash".into()),
                pattern: Some("rm *".into()),
                verdict: Verdict::Deny,
            }],
        });

        let path = write_policy(&paths, &project, DefaultPolicy::Ask).unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();

        assert_eq!(doc["default"], "allow_project");
        assert_eq!(doc["rules"][0]["tool"], "bash");
        assert_eq!(doc["rules"][0]["verdict"], "deny");
    }

    #[test]
    fn writing_leaves_no_temp_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::rooted_at(dir.path());
        let project = Project::new("/home/u/proj");
        let path = write_policy(&paths, &project, DefaultPolicy::Ask).unwrap();
        assert!(path.exists());
        assert!(!path.with_extension("json.tmp").exists());
    }

    /// The extension must be findable from a dev build; otherwise every child
    /// would run without a permission gate.
    #[test]
    fn bundled_extension_is_locatable_in_the_source_tree() {
        let path = extension_path().expect("extension must be found in the repo");
        assert!(path.ends_with(EXTENSION_FILE), "{}", path.display());
    }

    /// Outside a sandbox the installed path is used directly; no staging copy.
    #[test]
    fn extension_path_is_unstaged_outside_a_sandbox() {
        if pi_client::rpc::transport::in_flatpak_sandbox() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::rooted_at(dir.path());
        assert_eq!(extension_path_for(&paths), extension_path());
        assert!(
            !paths.state_dir.join(EXTENSION_FILE).exists(),
            "must not stage a copy when pi can read the original"
        );
    }

    /// The policy must be somewhere `pi` can read it. In a Flatpak that rules
    /// out `/app`, since the agent runs on the host.
    #[test]
    fn policy_path_is_not_inside_the_sandbox_only_tree() {
        let paths = Paths::rooted_at("/base");
        let path = policy_file(&paths, "01ABC");
        assert!(!path.starts_with("/app"), "{}", path.display());
    }
}
