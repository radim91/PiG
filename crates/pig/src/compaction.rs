//! Context compaction.
//!
//! Plain Rust so the outcome rules are unit tested without a display server
//! (AGENTS.md § Testing).
//!
//! Compaction summarizes older messages to free context. Pi does it
//! automatically when the context crosses a threshold, and on demand via
//! `compact`. PiG surfaces both, because the header already shows how full the
//! context is and compaction is the action that follows.
//!
//! Measured against pi 1.6.1:
//!
//! - **Pi refuses to compact a small session**, answering `success: false` with
//!   `"Nothing to compact (session too small)"` — even after several turns and
//!   21k tokens, because the threshold is a proportion of the context window
//!   (0.4% of a 1M window). That is a normal outcome, not a failure, and must
//!   not be reported as an error.
//! - A refusal still emits `compaction_start` and `compaction_end`, with the
//!   reason carried in `compaction_end.errorMessage`. So the events alone do
//!   not indicate success.

use pi_client::rpc::Usage;

/// What a `compact` command produced.
#[derive(Debug, Clone, PartialEq)]
pub enum CompactionOutcome {
    /// Context was summarized.
    Compacted(CompactionResult),
    /// There was not enough to compact. Informational, not an error.
    NothingToCompact,
    /// Compaction was attempted and failed.
    Failed(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompactionResult {
    pub summary: String,
    pub tokens_before: Option<u64>,
    /// A heuristic estimate over the rebuilt context, not a provider count.
    pub estimated_tokens_after: Option<u64>,
    /// Cost of generating the summary. Absent for custom compaction handlers.
    pub usage: Option<Usage>,
}

impl CompactionResult {
    /// Tokens freed, when both ends are known.
    pub fn tokens_saved(&self) -> Option<u64> {
        let before = self.tokens_before?;
        let after = self.estimated_tokens_after?;
        before.checked_sub(after)
    }

    /// A one-line result for a toast.
    pub fn label(&self) -> String {
        match (self.tokens_saved(), self.estimated_tokens_after) {
            (Some(saved), Some(after)) => format!(
                "Compacted: freed ~{} tokens, {} remaining",
                crate::usage::format_count(saved),
                crate::usage::format_count(after)
            ),
            // Estimates are optional; say what is known rather than nothing.
            _ => "Context compacted".to_string(),
        }
    }
}

/// Classify a failed `compact` response.
///
/// Pi's "session too small" refusal arrives as a command error, but it means
/// the user simply has nothing to compact yet.
pub fn classify_error(message: &str) -> CompactionOutcome {
    if message.to_ascii_lowercase().contains("nothing to compact") {
        CompactionOutcome::NothingToCompact
    } else {
        CompactionOutcome::Failed(message.to_string())
    }
}

/// Decode a successful `compact` response.
pub fn parse_result(data: &serde_json::Value) -> CompactionResult {
    CompactionResult {
        summary: data
            .get("summary")
            .and_then(|s| s.as_str())
            .unwrap_or_default()
            .to_string(),
        tokens_before: data.get("tokensBefore").and_then(|v| v.as_u64()),
        estimated_tokens_after: data.get("estimatedTokensAfter").and_then(|v| v.as_u64()),
        usage: data
            .get("usage")
            .and_then(|u| serde_json::from_value(u.clone()).ok()),
    }
}

/// Human label for a `compaction_start` / `compaction_end` reason.
pub fn reason_label(reason: Option<&str>) -> &'static str {
    match reason {
        Some("manual") => "Compacting context",
        Some("threshold") => "Context is full; compacting",
        Some("overflow") => "Context overflowed; compacting",
        _ => "Compacting",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Captured from a real refusal: Pi reports this as a command error even
    /// though nothing is wrong.
    #[test]
    fn a_session_too_small_is_not_an_error() {
        assert_eq!(
            classify_error("Nothing to compact (session too small)"),
            CompactionOutcome::NothingToCompact
        );
        // Matched case-insensitively, since the wording is prose.
        assert_eq!(
            classify_error("nothing to compact"),
            CompactionOutcome::NothingToCompact
        );
    }

    #[test]
    fn other_failures_stay_failures() {
        match classify_error("Provider overloaded") {
            CompactionOutcome::Failed(m) => assert_eq!(m, "Provider overloaded"),
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Shape from the documented successful response.
    #[test]
    fn parses_a_successful_compaction() {
        let result = parse_result(&json!({
            "summary": "User discussed X, Y, Z...",
            "firstKeptEntryId": "abc123",
            "tokensBefore": 150000,
            "estimatedTokensAfter": 32000,
            "usage": {"input":32000,"output":1200,"cacheRead":0,"cacheWrite":0,
                      "totalTokens":33200,
                      "cost":{"input":0.01,"output":0.02,"cacheRead":0,"cacheWrite":0,"total":0.03}}
        }));
        assert_eq!(result.tokens_before, Some(150_000));
        assert_eq!(result.estimated_tokens_after, Some(32_000));
        assert_eq!(result.tokens_saved(), Some(118_000));
        assert_eq!(result.usage.unwrap().total_tokens, 33_200);
        assert!(result.summary.starts_with("User discussed"));
    }

    /// `usage` may be omitted by a custom compaction handler.
    #[test]
    fn a_result_without_usage_still_parses() {
        let result =
            parse_result(&json!({"summary":"s","tokensBefore":10,"estimatedTokensAfter":4}));
        assert!(result.usage.is_none());
        assert_eq!(result.tokens_saved(), Some(6));
    }

    #[test]
    fn a_result_without_estimates_reports_what_it_knows() {
        let result = parse_result(&json!({"summary":"s"}));
        assert_eq!(result.tokens_saved(), None);
        assert_eq!(result.label(), "Context compacted");
    }

    /// `estimatedTokensAfter` is a heuristic, so it can exceed `tokensBefore`;
    /// that must not underflow.
    #[test]
    fn an_estimate_larger_than_before_does_not_underflow() {
        let result = CompactionResult {
            tokens_before: Some(100),
            estimated_tokens_after: Some(500),
            ..Default::default()
        };
        assert_eq!(result.tokens_saved(), None);
        assert_eq!(result.label(), "Context compacted");
    }

    #[test]
    fn label_reports_savings_in_compact_units() {
        let result = CompactionResult {
            tokens_before: Some(150_000),
            estimated_tokens_after: Some(32_000),
            ..Default::default()
        };
        let label = result.label();
        assert!(label.contains("118k"), "{label}");
        assert!(label.contains("32.0k"), "{label}");
    }

    #[test]
    fn reasons_are_labelled_for_each_documented_value() {
        assert_eq!(reason_label(Some("manual")), "Compacting context");
        assert_eq!(
            reason_label(Some("threshold")),
            "Context is full; compacting"
        );
        assert_eq!(
            reason_label(Some("overflow")),
            "Context overflowed; compacting"
        );
        // An unknown or absent reason still renders something sensible.
        assert_eq!(reason_label(None), "Compacting");
        assert_eq!(reason_label(Some("future")), "Compacting");
    }
}
