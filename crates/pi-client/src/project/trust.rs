//! Project trust.
//!
//! Pi requires a trust decision before loading a project's own `.pi` resources
//! — settings, `mcp.json`, extensions, skills, prompts, themes and
//! system-prompt files — because those are executable or prompt-bearing content
//! supplied by the folder.
//!
//! **Measured constraint (pi 1.6.1).** The `project_trust` extension hook does
//! fire in RPC mode, but `ctx.hasUI` is `false` at that point and
//! `ctx.ui.confirm` returns `false` without emitting any
//! `extension_ui_request`; the UI subprotocol is not up that early (by
//! `session_start` the same context reports `hasUI: true`). Upstream documents
//! the consequence directly: *"Print, JSON, and RPC modes cannot show the
//! built-in trust prompt."*
//!
//! So a trust dialog cannot be raised from inside the child at all. PiG instead
//! decides **before spawning**, where it can ask in its own UI, and passes the
//! answer as `--approve` / `--no-approve`. A remembered decision is written to
//! Pi's own `trust.json`, so the Pi TUI honours it too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Resources whose presence makes Pi require a trust decision.
///
/// From upstream's security documentation. A bare `.pi` directory does **not**
/// require trust, so the check is for these specific entries rather than for
/// `.pi` itself.
pub const PROTECTED_PATHS: &[&str] = &[
    ".pi/settings.json",
    ".pi/mcp.json",
    ".pi/extensions",
    ".pi/skills",
    ".pi/prompts",
    ".pi/themes",
    ".pi/SYSTEM.md",
    ".pi/APPEND_SYSTEM.md",
];

/// What the user decided about a project's own resources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustDecision {
    /// Load the project's `.pi` resources: `--approve`.
    Trust,
    /// Ignore them: `--no-approve`.
    Deny,
}

impl TrustDecision {
    /// The CLI flag that carries this decision to a child.
    ///
    /// Passed explicitly on every spawn rather than relying on `trust.json`,
    /// so PiG's answer does not depend on Pi's own saved state drifting.
    pub fn flag(self) -> &'static str {
        match self {
            TrustDecision::Trust => "--approve",
            TrustDecision::Deny => "--no-approve",
        }
    }

    pub fn is_trusted(self) -> bool {
        matches!(self, TrustDecision::Trust)
    }
}

/// Which protected resources a project actually contains.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProtectedResources {
    /// Paths found, relative to the project root.
    pub found: Vec<String>,
}

impl ProtectedResources {
    /// Scan a project directory.
    ///
    /// Note `.agents/skills` is deliberately not included: Pi also honours it
    /// from *ancestor* directories, which PiG cannot reproduce faithfully, and
    /// guessing wrong would mean prompting about a resource that is not there.
    /// A project with only that will still be handled by Pi's own resolution.
    pub fn scan(project_path: &Path) -> Self {
        let found = PROTECTED_PATHS
            .iter()
            .filter(|rel| project_path.join(rel).exists())
            .map(|rel| (*rel).to_string())
            .collect();
        Self { found }
    }

    /// Whether a trust decision is needed at all.
    pub fn is_empty(&self) -> bool {
        self.found.is_empty()
    }

    /// Human summary for the dialog.
    pub fn summary(&self) -> String {
        self.found.join("\n")
    }
}

/// Pi's saved trust decisions: canonical directory path → trusted.
///
/// PiG reads this so an existing decision made in the Pi TUI is honoured
/// without asking again, and writes it when the user says "remember", so the
/// decision works in both directions.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct TrustStore {
    pub entries: BTreeMap<String, bool>,
}

/// Path of Pi's trust store.
pub fn trust_store_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| h.join(".pi").join("agent").join("trust.json"))
}

impl TrustStore {
    /// Read the store. A missing file is empty, not an error.
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        serde_json::from_str(&text)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Write atomically, so Pi never reads a half-written store.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// The decision that applies to a directory.
    ///
    /// Pi resolves the **closest** saved decision, so a decision on an ancestor
    /// applies to its descendants unless a nearer one overrides it.
    pub fn decision_for(&self, path: &Path) -> Option<TrustDecision> {
        let path = normalize(path);
        let mut best: Option<(usize, bool)> = None;
        for (dir, trusted) in &self.entries {
            let dir_path = PathBuf::from(dir);
            if path.starts_with(&dir_path) {
                let depth = dir_path.components().count();
                if best.is_none_or(|(d, _)| depth > d) {
                    best = Some((depth, *trusted));
                }
            }
        }
        best.map(|(_, trusted)| {
            if trusted {
                TrustDecision::Trust
            } else {
                TrustDecision::Deny
            }
        })
    }

    /// Record a decision for a directory.
    pub fn set(&mut self, path: &Path, decision: TrustDecision) {
        self.entries.insert(
            normalize(path).to_string_lossy().into_owned(),
            decision.is_trusted(),
        );
    }
}

/// Canonicalize when possible; fall back to the path as given so a project that
/// has moved still produces a usable key.
fn normalize(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_with(entries: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for entry in entries {
            let path = dir.path().join(entry);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if entry.ends_with(".json") || entry.ends_with(".md") {
                std::fs::write(&path, "{}").unwrap();
            } else {
                std::fs::create_dir_all(&path).unwrap();
            }
        }
        dir
    }

    #[test]
    fn a_project_without_dot_pi_needs_no_decision() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ProtectedResources::scan(dir.path()).is_empty());
    }

    /// A bare `.pi` directory does not require trust, per upstream.
    #[test]
    fn a_bare_dot_pi_directory_needs_no_decision() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".pi")).unwrap();
        assert!(ProtectedResources::scan(dir.path()).is_empty());
    }

    #[test]
    fn protected_files_and_directories_are_detected() {
        let dir = project_with(&[".pi/mcp.json", ".pi/extensions", ".pi/SYSTEM.md"]);
        let found = ProtectedResources::scan(dir.path());
        assert!(!found.is_empty());
        assert_eq!(found.found.len(), 3);
        assert!(found.found.contains(&".pi/mcp.json".to_string()));
        assert!(found.found.contains(&".pi/extensions".to_string()));
        assert!(found.summary().contains(".pi/SYSTEM.md"));
    }

    #[test]
    fn decisions_map_to_the_cli_flags() {
        assert_eq!(TrustDecision::Trust.flag(), "--approve");
        assert_eq!(TrustDecision::Deny.flag(), "--no-approve");
        assert!(TrustDecision::Trust.is_trusted());
        assert!(!TrustDecision::Deny.is_trusted());
    }

    #[test]
    fn missing_trust_store_is_empty_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::load(&dir.path().join("trust.json")).unwrap();
        assert!(store.entries.is_empty());
    }

    /// The real file written by pi with `remember: true`, captured verbatim.
    #[test]
    fn reads_pis_own_trust_store_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trust.json");
        std::fs::write(&path, "{\n  \"/tmp/trustprobe\": true\n}").unwrap();
        let store = TrustStore::load(&path).unwrap();
        assert_eq!(
            store.decision_for(Path::new("/tmp/trustprobe")),
            Some(TrustDecision::Trust)
        );
    }

    #[test]
    fn round_trips_a_decision_through_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trust.json");
        let project = tempfile::tempdir().unwrap();

        let mut store = TrustStore::default();
        store.set(project.path(), TrustDecision::Trust);
        store.save(&path).unwrap();

        let loaded = TrustStore::load(&path).unwrap();
        assert_eq!(
            loaded.decision_for(project.path()),
            Some(TrustDecision::Trust)
        );
        // Written in pi's own shape: a flat path -> bool map.
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(json.is_object());
        assert_eq!(
            json.as_object().unwrap().values().next(),
            Some(&true.into())
        );
    }

    #[test]
    fn saving_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trust.json");
        TrustStore::default().save(&path).unwrap();
        assert!(path.exists());
        assert!(!path.with_extension("json.tmp").exists());
    }

    #[test]
    fn unknown_directory_has_no_decision() {
        let store = TrustStore::default();
        assert_eq!(store.decision_for(Path::new("/nowhere")), None);
    }

    /// Pi applies the closest saved decision, so a nearer entry must win over
    /// an ancestor's.
    #[test]
    fn the_closest_decision_wins() {
        let mut store = TrustStore::default();
        store.entries.insert("/home/u/work".into(), true);
        store.entries.insert("/home/u/work/secret".into(), false);

        assert_eq!(
            store.decision_for(Path::new("/home/u/work/project")),
            Some(TrustDecision::Trust)
        );
        assert_eq!(
            store.decision_for(Path::new("/home/u/work/secret/thing")),
            Some(TrustDecision::Deny)
        );
    }

    #[test]
    fn a_sibling_directory_is_not_covered() {
        let mut store = TrustStore::default();
        store.entries.insert("/home/u/work".into(), true);
        // `/home/u/workshop` must not match `/home/u/work` as a prefix.
        assert_eq!(store.decision_for(Path::new("/home/u/workshop")), None);
    }

    #[test]
    fn malformed_store_is_reported_not_silently_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trust.json");
        std::fs::write(&path, "not json").unwrap();
        assert!(TrustStore::load(&path).is_err());
    }
}
