//! Access control for the phone bridge.
//!
//! The bridge exposes a transcript, which means it exposes whatever the agent
//! printed out of the user's repositories. Everything here is written on the
//! assumption that the token is the only thing between a stranger on the same
//! network and that content.

use std::time::{Duration, Instant};

/// Bytes of entropy in a token.
///
/// 192 bits. The token lives in a QR code, so length costs nothing a user has
/// to type, and there is no reason to economize.
const TOKEN_BYTES: usize = 24;

/// How many failed attempts before refusing to answer at all.
const MAX_FAILURES: u32 = 10;

/// How long a lockout lasts.
const LOCKOUT: Duration = Duration::from_secs(60);

/// A bridge access token.
///
/// Compared in constant time, and deliberately not `Display`: a token that
/// can be formatted ends up in a log, and this one grants read access to
/// every transcript the bridge serves.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    /// Generate a fresh token from the OS random source.
    pub fn generate() -> Self {
        use rand::RngCore;
        let mut bytes = [0u8; TOKEN_BYTES];
        rand::rng().fill_bytes(&mut bytes);
        Self(base64_url(&bytes))
    }

    /// The token as a string, for building the QR URL.
    ///
    /// Named to make the call site read as a deliberate disclosure rather
    /// than an incidental conversion.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether `candidate` is this token.
    ///
    /// Constant time in the length of the token: a byte-by-byte comparison
    /// that returns early leaks how much of a guess was right, which over a
    /// LAN is enough to recover the token one byte at a time.
    pub fn matches(&self, candidate: &str) -> bool {
        let expected = self.0.as_bytes();
        let got = candidate.as_bytes();
        // Lengths are public: both are fixed by construction, and branching
        // on them leaks nothing a caller cannot already see.
        if expected.len() != got.len() {
            return false;
        }
        let mut diff = 0u8;
        for (a, b) in expected.iter().zip(got) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the value: this gets hit by `#[derive(Debug)]` on anything
        // holding a token, including structures that get logged.
        f.write_str("Token(<redacted>)")
    }
}

fn base64_url(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Rejects repeated wrong guesses.
///
/// A LAN attacker can try tokens as fast as the server answers; this makes
/// that pointless without locking out the legitimate phone for long.
#[derive(Debug)]
pub struct Throttle {
    failures: u32,
    locked_until: Option<Instant>,
}

impl Default for Throttle {
    fn default() -> Self {
        Self::new()
    }
}

impl Throttle {
    pub fn new() -> Self {
        Self {
            failures: 0,
            locked_until: None,
        }
    }

    /// Whether requests are currently being refused outright.
    pub fn locked(&self, now: Instant) -> bool {
        self.locked_until.is_some_and(|until| now < until)
    }

    /// Record a rejected token.
    pub fn record_failure(&mut self, now: Instant) {
        self.failures += 1;
        if self.failures >= MAX_FAILURES {
            self.locked_until = Some(now + LOCKOUT);
            self.failures = 0;
        }
    }

    /// Record an accepted token, clearing the count.
    ///
    /// A phone that reconnects repeatedly — which happens whenever it sleeps
    /// — must not accumulate its way into a lockout.
    pub fn record_success(&mut self) {
        self.failures = 0;
        self.locked_until = None;
    }
}

/// Why a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// No token presented.
    Missing,
    /// Token presented but wrong.
    Wrong,
    /// Too many wrong guesses recently.
    Throttled,
}

/// Decide whether a request carrying `presented` may proceed.
pub fn authorize(
    token: &Token,
    presented: Option<&str>,
    throttle: &mut Throttle,
    now: Instant,
) -> Result<(), Denied> {
    if throttle.locked(now) {
        return Err(Denied::Throttled);
    }
    let Some(presented) = presented else {
        // Not counted as a failure: a browser's first request to any URL
        // legitimately arrives without credentials.
        return Err(Denied::Missing);
    };
    if token.matches(presented) {
        throttle.record_success();
        Ok(())
    } else {
        throttle.record_failure(now);
        Err(Denied::Wrong)
    }
}

/// Extract the bridge token from a `Cookie` header value.
///
/// Needed because `EventSource` cannot set headers, and `EventSource` is
/// what has to carry the stream: `fetch` + `response.body.getReader()` is
/// the Streams API, which browsers expose only in a secure context — so over
/// plain HTTP on a LAN address `response.body` is undefined and the page
/// hangs on "Connecting…".
///
/// A cookie rather than a query parameter: a cookie is not in the URL, so it
/// stays out of browser history and out of `Referer`, which is the same
/// property the fragment was chosen for.
pub fn cookie_token(header: Option<&str>) -> Option<&str> {
    header?.split(';').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name.trim() == COOKIE_NAME).then(|| value.trim())
    })
}

/// Name of the cookie the phone page sets from the URL fragment.
pub const COOKIE_NAME: &str = "pig_bridge";

/// Extract a bearer token from an `Authorization` header value.
///
/// The header, not the query string: a token in a URL reaches the browser
/// history, the `Referer` of anything the page links to, and every proxy log
/// on the way.
pub fn bearer(header: Option<&str>) -> Option<&str> {
    let value = header?.trim();
    let (scheme, rest) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let rest = rest.trim();
    if rest.is_empty() {
        None
    } else {
        Some(rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_matches_only_itself() {
        let token = Token::generate();
        let same = token.expose().to_string();
        assert!(token.matches(&same));
        assert!(!token.matches("wrong"));
        assert!(!token.matches(""));
        // A prefix of the real token must not pass.
        assert!(!token.matches(&same[..same.len() - 1]));
    }

    #[test]
    fn tokens_are_unpredictable_and_url_safe() {
        let a = Token::generate();
        let b = Token::generate();
        assert_ne!(a.expose(), b.expose());
        // Goes into a URL and a QR code: anything needing escaping there is
        // a bug waiting to happen.
        assert!(
            a.expose()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "{}",
            a.expose()
        );
        assert!(a.expose().len() >= 32, "{}", a.expose());
    }

    #[test]
    fn a_token_is_never_printed() {
        // It gets caught by `derive(Debug)` on anything holding it, and
        // structures like that do get logged.
        let token = Token::generate();
        let shown = format!("{token:?}");
        assert!(!shown.contains(token.expose()), "{shown}");
        assert_eq!(shown, "Token(<redacted>)");
    }

    #[test]
    fn a_missing_token_is_refused_without_counting_as_a_guess() {
        // A browser's first request legitimately has no credentials; those
        // must not fill the lockout counter.
        let token = Token::generate();
        let mut throttle = Throttle::new();
        let now = Instant::now();
        for _ in 0..50 {
            assert_eq!(
                authorize(&token, None, &mut throttle, now),
                Err(Denied::Missing)
            );
        }
        assert!(!throttle.locked(now));
        assert_eq!(
            authorize(&token, Some(token.expose()), &mut throttle, now),
            Ok(())
        );
    }

    #[test]
    fn repeated_wrong_guesses_lock_out() {
        let token = Token::generate();
        let mut throttle = Throttle::new();
        let now = Instant::now();
        for _ in 0..MAX_FAILURES {
            assert_eq!(
                authorize(&token, Some("nope"), &mut throttle, now),
                Err(Denied::Wrong)
            );
        }
        // Even the right token is refused while locked out.
        assert_eq!(
            authorize(&token, Some(token.expose()), &mut throttle, now),
            Err(Denied::Throttled)
        );
        // And it clears on its own.
        let later = now + LOCKOUT + Duration::from_secs(1);
        assert_eq!(
            authorize(&token, Some(token.expose()), &mut throttle, later),
            Ok(())
        );
    }

    #[test]
    fn a_reconnecting_phone_does_not_accumulate_into_a_lockout() {
        // Phones sleep and reconnect constantly; an occasional stale token
        // between successes must not add up.
        let token = Token::generate();
        let mut throttle = Throttle::new();
        let now = Instant::now();
        for _ in 0..30 {
            let _ = authorize(&token, Some("stale"), &mut throttle, now);
            assert_eq!(
                authorize(&token, Some(token.expose()), &mut throttle, now),
                Ok(())
            );
        }
        assert!(!throttle.locked(now));
    }

    #[test]
    fn the_token_is_recoverable_from_a_cookie() {
        // EventSource cannot set headers, and it is what must carry the
        // stream over plain HTTP.
        assert_eq!(cookie_token(Some("pig_bridge=abc")), Some("abc"));
        assert_eq!(cookie_token(Some("other=1; pig_bridge=abc")), Some("abc"));
        assert_eq!(cookie_token(Some("pig_bridge=abc; other=1")), Some("abc"));
        assert_eq!(cookie_token(Some(" pig_bridge = abc ")), Some("abc"));
        assert_eq!(cookie_token(Some("other=1")), None);
        assert_eq!(cookie_token(None), None);
        // A cookie whose name merely ends the same way must not match.
        assert_eq!(cookie_token(Some("not_pig_bridge=abc")), None);
    }

    #[test]
    fn bearer_is_parsed_case_insensitively() {
        assert_eq!(bearer(Some("Bearer abc")), Some("abc"));
        assert_eq!(bearer(Some("bearer abc")), Some("abc"));
        assert_eq!(bearer(Some("BEARER  abc ")), Some("abc"));
        assert_eq!(bearer(None), None);
        assert_eq!(bearer(Some("abc")), None);
        assert_eq!(bearer(Some("Basic abc")), None);
        assert_eq!(bearer(Some("Bearer ")), None);
    }
}
