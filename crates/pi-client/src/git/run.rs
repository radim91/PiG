//! Running `git` for one repository.
//!
//! Every call is a child process with the repository as its cwd, so the
//! user's own configuration applies — credentials, SSH agent, signing keys,
//! hooks, `includeIf` — exactly as it would in their terminal.
//!
//! Network operations are not time-bounded here. A fetch over a slow link is
//! not a failure, and a timeout that fires on a working clone would be worse
//! than waiting; the UI keeps them cancellable instead.

use std::path::{Path, PathBuf};
use tokio::process::Command;

/// What went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitError {
    /// The directory is not inside a git repository.
    NotARepository,
    /// `git` itself could not be run.
    Unavailable(String),
    /// git ran and refused, with whatever it said on stderr.
    ///
    /// Carried verbatim: git's own messages name the file, the branch or the
    /// hook that objected, and any paraphrase loses that.
    Failed { command: String, message: String },
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitError::NotARepository => write!(f, "not a git repository"),
            GitError::Unavailable(e) => write!(f, "could not run git: {e}"),
            GitError::Failed { command, message } => {
                if message.trim().is_empty() {
                    write!(f, "`git {command}` failed")
                } else {
                    write!(f, "{}", message.trim())
                }
            }
        }
    }
}

impl std::error::Error for GitError {}

/// Run `git` in `repo` and return its stdout.
pub async fn run(repo: &Path, args: &[&str]) -> Result<String, GitError> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        // Never prompt: a terminal prompt from a GUI child hangs forever with
        // nobody to answer it. A credential helper that needs input fails
        // instead, which the UI can report.
        .env("GIT_TERMINAL_PROMPT", "0")
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| GitError::Unavailable(e.to_string()))?;

    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }

    let message = String::from_utf8_lossy(&output.stderr).into_owned();
    if message.contains("not a git repository") {
        return Err(GitError::NotARepository);
    }
    Err(GitError::Failed {
        command: args.join(" "),
        message,
    })
}

/// The repository root containing `dir`, if any.
///
/// Resolved rather than assumed: a registered project may be a subdirectory
/// of its repository, and staging a path relative to the wrong root silently
/// stages nothing.
pub async fn repo_root(dir: &Path) -> Option<PathBuf> {
    let out = run(dir, &["rev-parse", "--show-toplevel"]).await.ok()?;
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

/// Current status.
pub async fn status(repo: &Path) -> Result<super::status::Status, GitError> {
    let out = run(repo, &["status", "--porcelain=v2", "--branch"]).await?;
    Ok(super::status::parse(&out))
}

/// Stage paths.
pub async fn stage(repo: &Path, paths: &[String]) -> Result<(), GitError> {
    if paths.is_empty() {
        return Ok(());
    }
    // `--` so a path that looks like an option is still treated as a path.
    let mut args = vec!["add", "--"];
    args.extend(paths.iter().map(String::as_str));
    run(repo, &args).await.map(|_| ())
}

/// Unstage paths, leaving the working tree alone.
pub async fn unstage(repo: &Path, paths: &[String]) -> Result<(), GitError> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut args = vec!["restore", "--staged", "--"];
    args.extend(paths.iter().map(String::as_str));
    run(repo, &args).await.map(|_| ())
}

/// Commit what is staged.
///
/// The message goes through a file rather than `-m`, so a multi-line message
/// survives and nothing has to be escaped.
pub async fn commit(repo: &Path, message: &str) -> Result<String, GitError> {
    // Inside the repository's own `.git`, not a shared temp directory: two
    // commits in flight at once would otherwise overwrite each other's
    // message, and the file would sit world-readable meanwhile. Measured —
    // concurrent tests sharing one pid-named temp file failed erratically.
    let dir = repo.join(".git");
    let file = dir.join(format!(
        "PIG_COMMIT_EDITMSG.{}.{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&file, message).map_err(|e| GitError::Unavailable(e.to_string()))?;

    let result = run(
        repo,
        &[
            "commit",
            "--file",
            &file.to_string_lossy(),
            "--cleanup=strip",
        ],
    )
    .await;

    // Removed whatever happened: it is the user's commit message sitting in
    // a world-readable temp directory.
    let _ = std::fs::remove_file(&file);
    result
}

/// Fetch from the default remote.
pub async fn fetch(repo: &Path) -> Result<String, GitError> {
    run(repo, &["fetch", "--prune"]).await
}

/// Pull with rebase.
///
/// `--rebase` rather than a merge: a merge commit created by a button the
/// user pressed without being asked how to integrate is a decision made for
/// them, and one that is awkward to undo.
pub async fn pull(repo: &Path) -> Result<String, GitError> {
    run(repo, &["pull", "--rebase"]).await
}

/// Push the current branch.
///
/// `--set-upstream` for a branch that has none; without it git refuses a
/// first push with advice the user would have to read and act on manually.
pub async fn push(repo: &Path, branch: &str, has_upstream: bool) -> Result<String, GitError> {
    if has_upstream {
        run(repo, &["push"]).await
    } else {
        run(repo, &["push", "--set-upstream", "origin", branch]).await
    }
}

/// Diff for one path, staged or not.
pub async fn diff(repo: &Path, path: &str, staged: bool) -> Result<String, GitError> {
    let mut args = vec!["diff"];
    if staged {
        args.push("--staged");
    }
    args.push("--");
    args.push(path);
    run(repo, &args).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway repository with one commit.
    async fn sandbox() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp dir");
        let p = dir.path();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "Test"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            run(p, &args).await.expect("git setup");
        }
        std::fs::write(p.join("a.txt"), "one\n").unwrap();
        run(p, &["add", "a.txt"]).await.unwrap();
        run(p, &["commit", "-qm", "init"]).await.unwrap();
        dir
    }

    #[tokio::test]
    async fn a_fresh_repository_is_clean() {
        let dir = sandbox().await;
        let s = status(dir.path()).await.expect("status");
        assert!(s.is_clean(), "{:?}", s.entries);
        assert!(s.branch.name.is_some());
        // No remote has been added, so there is nothing to push to.
        assert_eq!(s.branch.upstream, None);
    }

    #[tokio::test]
    async fn staging_and_unstaging_move_a_file_between_sides() {
        let dir = sandbox().await;
        std::fs::write(dir.path().join("b.txt"), "new\n").unwrap();

        let s = status(dir.path()).await.unwrap();
        assert_eq!(s.staged_count(), 0, "untracked is not staged");

        stage(dir.path(), &["b.txt".to_string()]).await.unwrap();
        let s = status(dir.path()).await.unwrap();
        assert_eq!(s.staged_count(), 1);

        unstage(dir.path(), &["b.txt".to_string()]).await.unwrap();
        let s = status(dir.path()).await.unwrap();
        assert_eq!(s.staged_count(), 0, "unstaging must not delete the file");
        assert!(dir.path().join("b.txt").exists(), "the file must survive");
    }

    #[tokio::test]
    async fn a_commit_records_the_staged_change() {
        let dir = sandbox().await;
        std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
        stage(dir.path(), &["a.txt".to_string()]).await.unwrap();

        commit(dir.path(), "second commit").await.expect("commit");

        let s = status(dir.path()).await.unwrap();
        assert!(s.is_clean(), "{:?}", s.entries);
        let log = run(dir.path(), &["log", "--format=%s"]).await.unwrap();
        assert_eq!(log.lines().next(), Some("second commit"));
    }

    #[tokio::test]
    async fn a_multi_line_commit_message_survives() {
        // Via a file, so a subject plus body does not have to be escaped.
        let dir = sandbox().await;
        std::fs::write(dir.path().join("a.txt"), "three\n").unwrap();
        stage(dir.path(), &["a.txt".to_string()]).await.unwrap();

        commit(dir.path(), "subject line\n\nbody paragraph\nsecond line")
            .await
            .expect("commit");

        let body = run(dir.path(), &["log", "-1", "--format=%B"])
            .await
            .unwrap();
        assert!(body.contains("subject line"), "{body}");
        assert!(body.contains("body paragraph"), "{body}");
        assert!(body.contains("second line"), "{body}");
    }

    #[tokio::test]
    async fn committing_nothing_fails_rather_than_making_an_empty_commit() {
        let dir = sandbox().await;
        let result = commit(dir.path(), "nothing to say").await;
        assert!(result.is_err(), "an empty commit must be refused");
    }

    #[tokio::test]
    async fn the_commit_message_file_is_not_left_behind() {
        // It is the user's prose, and a stale one would be picked up by a
        // later commit if the naming ever collided.
        let dir = sandbox().await;
        let _ = commit(dir.path(), "whatever").await;
        let leftovers: Vec<_> = std::fs::read_dir(dir.path().join(".git"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("PIG_COMMIT_EDITMSG")
            })
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[tokio::test]
    async fn a_path_with_a_space_can_be_staged() {
        let dir = sandbox().await;
        std::fs::write(dir.path().join("two words.txt"), "x\n").unwrap();
        stage(dir.path(), &["two words.txt".to_string()])
            .await
            .unwrap();
        let s = status(dir.path()).await.unwrap();
        assert_eq!(s.staged_count(), 1, "{:?}", s.entries);
    }

    #[tokio::test]
    async fn a_directory_outside_a_repository_is_reported_as_such() {
        let dir = tempfile::tempdir().unwrap();
        // `status` on a non-repository must be a clean "no", not a panic.
        assert!(matches!(
            status(dir.path()).await,
            Err(GitError::NotARepository)
        ));
        assert_eq!(repo_root(dir.path()).await, None);
    }

    #[tokio::test]
    async fn the_repository_root_is_resolved_from_a_subdirectory() {
        // A project may be registered below its repository root; staging a
        // relative path against the wrong root stages nothing.
        let dir = sandbox().await;
        let sub = dir.path().join("nested/deeper");
        std::fs::create_dir_all(&sub).unwrap();
        let root = repo_root(&sub).await.expect("root");
        assert_eq!(
            root.canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
    }

    #[tokio::test]
    async fn a_failure_carries_what_git_said() {
        // git names the branch or file that objected; a paraphrase loses it.
        let dir = sandbox().await;
        let err = run(dir.path(), &["checkout", "no-such-branch"])
            .await
            .expect_err("should fail");
        match err {
            GitError::Failed { message, .. } => {
                assert!(message.contains("no-such-branch"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn pushing_without_a_remote_fails_visibly() {
        // Rather than appearing to succeed, which would be the worst
        // outcome for a button labelled Push.
        let dir = sandbox().await;
        let result = push(dir.path(), "main", false).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn a_staged_diff_shows_the_staged_side() {
        let dir = sandbox().await;
        std::fs::write(dir.path().join("a.txt"), "changed\n").unwrap();
        stage(dir.path(), &["a.txt".to_string()]).await.unwrap();

        let staged = diff(dir.path(), "a.txt", true).await.unwrap();
        assert!(staged.contains("+changed"), "{staged}");
        // Nothing differs between index and working tree now.
        let unstaged = diff(dir.path(), "a.txt", false).await.unwrap();
        assert!(unstaged.trim().is_empty(), "{unstaged}");
    }
}
