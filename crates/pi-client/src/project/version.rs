//! Which `pi` PiG was measured against, and what to say about any other one.
//!
//! Nearly every non-obvious decision in this codebase is justified by a
//! measurement of a specific `pi` release: `switch_session` aborting the run
//! in progress, `prompt` answering `disposition: "handled"` for extension
//! commands, `set_thinking_level` answering `success: true` for a level it
//! then ignores, `@file` being expanded by the CLI and not by the protocol.
//! None of that is specified anywhere — it is observed behaviour, and
//! observed behaviour changes.
//!
//! So the version is checked rather than assumed. A newer `pi` is not an
//! error and is not blocked: it will usually work, and refusing to start
//! would be worse than the risk. It is *said*, once, so a user whose chats
//! start behaving oddly has somewhere to look.

use std::io;

/// The release every "measured against pi x.y.z" note in this codebase refers
/// to. Bump together with re-vendoring `docs/pi-rpc/` and re-capturing the
/// transcript fixtures.
pub const TESTED: Version = Version {
    major: 1,
    minor: 6,
    patch: 1,
};

/// The first release known to break something, when one is known.
///
/// A major bump is assumed to break the protocol until measured otherwise:
/// the RPC surface carries no version negotiation of its own.
pub const BREAKING_MAJOR: u64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl Version {
    /// Parse `1.8.0`, tolerating a `v` prefix and trailing build metadata.
    ///
    /// Measured: `pi --version` prints a bare `1.8.0` and nothing else. The
    /// tolerance is for a future that decorates it, not for a format in use.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        // Stop at the first character that cannot be part of `x.y.z`.
        let core: String = text
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        // A release that prints only `2` or `2.1` is still comparable.
        let minor = parts.next().unwrap_or("0").parse().unwrap_or(0);
        let patch = parts.next().unwrap_or("0").parse().unwrap_or(0);
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

/// How a detected `pi` relates to the one PiG was measured against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Support {
    /// Exactly what every measurement in this codebase was taken against.
    Tested,
    /// Newer, same major: expected to work, not verified.
    Newer(Version),
    /// A major bump: the protocol may have changed under PiG entirely.
    Untested(Version),
    /// Older than the measurements. Commands PiG relies on may not exist.
    TooOld(Version),
    /// `pi --version` could not be run or its output made no sense.
    Unknown(String),
}

impl Support {
    /// A sentence for the user, or `None` when there is nothing worth saying.
    ///
    /// `Tested` deliberately says nothing: a notification that everything is
    /// normal is the kind of noise that teaches people to dismiss them.
    pub fn message(&self) -> Option<String> {
        match self {
            Support::Tested => None,
            Support::Newer(v) => Some(format!(
                "pi {v} is newer than the {TESTED} PiG was tested against. \
                 If chats behave oddly, that is the first thing to suspect."
            )),
            Support::Untested(v) => Some(format!(
                "pi {v} is a major version ahead of the {TESTED} PiG was tested \
                 against. The protocol may have changed; expect problems."
            )),
            Support::TooOld(v) => Some(format!(
                "pi {v} is older than the {TESTED} PiG needs. Some commands it \
                 relies on may not exist in this version."
            )),
            Support::Unknown(reason) => {
                Some(format!("Could not determine the pi version: {reason}"))
            }
        }
    }

    /// Whether this warrants telling the user at all.
    pub fn is_noteworthy(&self) -> bool {
        self.message().is_some()
    }
}

/// Classify a version string as printed by `pi --version`.
pub fn classify(output: &str) -> Support {
    let Some(found) = Version::parse(output) else {
        return Support::Unknown(format!("unexpected output {:?}", output.trim()));
    };
    if found == TESTED {
        return Support::Tested;
    }
    if found.major >= BREAKING_MAJOR {
        return Support::Untested(found);
    }
    if found < TESTED {
        return Support::TooOld(found);
    }
    Support::Newer(found)
}

/// Run `pi --version` and classify the result.
///
/// Takes the same argv prefix as a spawn, so inside a Flatpak sandbox it asks
/// the `pi` on the *host* — the one that will actually be run — rather than
/// looking for one that is not there.
pub async fn detect(binary: &str, argv_prefix: &[String]) -> Support {
    let mut argv: Vec<String> = argv_prefix.to_vec();
    argv.push(binary.to_string());
    argv.push("--version".to_string());

    let (program, args) = argv.split_first().expect("argv is never empty");
    let output = tokio::process::Command::new(program)
        .args(args)
        .output()
        .await;

    match output {
        Ok(out) if out.status.success() => classify(&String::from_utf8_lossy(&out.stdout)),
        Ok(out) => Support::Unknown(format!(
            "`{} --version` exited with {}",
            binary,
            out.status.code().unwrap_or(-1)
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Support::Unknown(format!("`{binary}` was not found"))
        }
        Err(e) => Support::Unknown(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_real_output_format_parses() {
        // Measured: `pi --version` prints exactly this, with a newline.
        assert_eq!(
            Version::parse("1.8.0\n"),
            Some(Version {
                major: 1,
                minor: 8,
                patch: 0
            })
        );
    }

    #[test]
    fn decorated_and_short_versions_still_compare() {
        assert_eq!(Version::parse("v2.0.1"), Version::parse("2.0.1"));
        assert_eq!(Version::parse("2.1-beta.3"), Version::parse("2.1.0"));
        assert_eq!(Version::parse("3"), Version::parse("3.0.0"));
    }

    #[test]
    fn nonsense_is_unknown_rather_than_assumed_fine() {
        // The dangerous failure is treating an unreadable version as tested:
        // everything would then look verified when nothing was checked.
        assert!(matches!(classify("not a version"), Support::Unknown(_)));
        assert!(matches!(classify(""), Support::Unknown(_)));
        assert!(classify("not a version").is_noteworthy());
    }

    #[test]
    fn the_tested_version_says_nothing() {
        assert_eq!(classify("1.6.1"), Support::Tested);
        assert!(!classify("1.6.1").is_noteworthy());
    }

    #[test]
    fn newer_older_and_major_bumps_are_distinguished() {
        // The real case right now: 1.8.0 installed, 1.6.1 measured.
        assert_eq!(
            classify("1.8.0"),
            Support::Newer(Version::parse("1.8.0").unwrap())
        );
        assert_eq!(
            classify("1.5.9"),
            Support::TooOld(Version::parse("1.5.9").unwrap())
        );
        assert_eq!(
            classify("2.0.0"),
            Support::Untested(Version::parse("2.0.0").unwrap())
        );
        // A patch below the tested one is still too old: the measurements
        // were taken at 1.6.1, not at 1.6.x.
        assert_eq!(
            classify("1.6.0"),
            Support::TooOld(Version::parse("1.6.0").unwrap())
        );
    }

    #[tokio::test]
    async fn a_missing_binary_is_reported_not_swallowed() {
        let support = detect("definitely-not-a-real-binary-xyz", &[]).await;
        assert!(matches!(support, Support::Unknown(_)));
        assert!(support.message().unwrap().contains("not found"));
    }
}
