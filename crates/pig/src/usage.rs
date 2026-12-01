//! Token usage and cost presentation.
//!
//! Plain Rust so the formatting and aggregation rules are unit tested without a
//! display server (AGENTS.md § Testing).
//!
//! Two sources, deliberately kept apart:
//!
//! - **Per chat**: `get_session_stats` on the running child, which is
//!   authoritative for the open chat and is the only source of
//!   `contextUsage` — the live context-window estimate.
//! - **Per project**: summed from the session files on disk, because most of a
//!   project's chats have no child running and never will.

use pi_client::rpc::{ContextUsage, SessionStats, Usage};

/// What the chat footer shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageSummary {
    /// Total tokens across the session.
    pub total_tokens: u64,
    pub cost: f64,
    /// Live context-window usage, when Pi reports it.
    pub context: Option<ContextLoad>,
    pub user_messages: u64,
    pub assistant_messages: u64,
    pub tool_calls: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContextLoad {
    pub tokens: u64,
    pub window: u64,
    pub percent: f64,
}

impl ContextLoad {
    /// Whether the context is full enough to warn about.
    ///
    /// Pi compacts automatically, so this is informational, not an error.
    pub fn is_high(&self) -> bool {
        self.percent >= 80.0
    }
}

impl UsageSummary {
    /// Build from a `get_session_stats` response.
    pub fn from_stats(stats: &SessionStats) -> Self {
        Self {
            total_tokens: stats.tokens.total,
            cost: stats.cost,
            context: stats.context_usage.as_ref().and_then(context_load),
            user_messages: stats.user_messages,
            assistant_messages: stats.assistant_messages,
            tool_calls: stats.tool_calls,
        }
    }

    /// Whether there is anything worth displaying yet.
    pub fn is_empty(&self) -> bool {
        self.total_tokens == 0 && self.cost == 0.0
    }

    /// One-line footer label.
    pub fn label(&self) -> String {
        let mut parts = vec![format!("{} tokens", format_count(self.total_tokens))];
        if self.cost > 0.0 {
            parts.push(format_cost(self.cost));
        }
        if let Some(ctx) = self.context {
            parts.push(format!("{}% context", format_percent(ctx.percent)));
        }
        parts.join(" · ")
    }

    /// Multi-line detail for the tooltip / popover.
    pub fn detail(&self) -> String {
        let mut lines = vec![
            format!("Tokens: {}", format_count(self.total_tokens)),
            format!("Cost: {}", format_cost(self.cost)),
            format!(
                "Messages: {} user, {} assistant",
                self.user_messages, self.assistant_messages
            ),
        ];
        if self.tool_calls > 0 {
            lines.push(format!("Tool calls: {}", self.tool_calls));
        }
        if let Some(ctx) = self.context {
            lines.push(format!(
                "Context: {} of {} ({}%)",
                format_count(ctx.tokens),
                format_count(ctx.window),
                format_percent(ctx.percent)
            ));
        }
        lines.join("\n")
    }
}

/// `contextUsage` is reported with `tokens` and `percent` as `null` right after
/// compaction, until a fresh assistant response supplies real usage. Treat that
/// as "unknown" rather than zero, which would claim the context is empty.
fn context_load(usage: &ContextUsage) -> Option<ContextLoad> {
    let tokens = usage.tokens?;
    let window = usage.context_window?;
    if window == 0 {
        return None;
    }
    let percent = usage
        .percent
        .unwrap_or_else(|| (tokens as f64 / window as f64) * 100.0);
    Some(ContextLoad {
        tokens,
        window,
        percent,
    })
}

/// Project-wide totals, summed from the session files on disk.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectUsage {
    pub chats: usize,
    pub total_tokens: u64,
    pub cost: f64,
}

impl ProjectUsage {
    /// Sum every chat in a project from their per-chat usage.
    pub fn from_summaries<'a>(usages: impl IntoIterator<Item = &'a Usage>) -> Self {
        let mut out = Self::default();
        for usage in usages {
            out.chats += 1;
            out.total_tokens += usage.total_tokens;
            out.cost += usage.cost.total;
        }
        out
    }

    pub fn label(&self) -> String {
        format!(
            "{} chat{} · {} tokens · {}",
            self.chats,
            if self.chats == 1 { "" } else { "s" },
            format_count(self.total_tokens),
            format_cost(self.cost)
        )
    }
}

/// Sum usage values, for totals built from message-level usage.
pub fn sum_usage<'a>(items: impl IntoIterator<Item = &'a Usage>) -> Usage {
    let mut total = Usage::default();
    for u in items {
        total.input += u.input;
        total.output += u.output;
        total.cache_read += u.cache_read;
        total.cache_write += u.cache_write;
        total.total_tokens += u.total_tokens;
        total.cost.input += u.cost.input;
        total.cost.output += u.cost.output;
        total.cost.cache_read += u.cost.cache_read;
        total.cost.cache_write += u.cost.cache_write;
        total.cost.total += u.cost.total;
    }
    total
}

/// Compact token counts: `812`, `4.2k`, `1.3M`.
pub fn format_count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => {
            let k = n as f64 / 1_000.0;
            // Keep a decimal only while it carries information.
            if k >= 100.0 {
                format!("{k:.0}k")
            } else {
                format!("{k:.1}k")
            }
        }
        _ => {
            let m = n as f64 / 1_000_000.0;
            if m >= 100.0 {
                format!("{m:.0}M")
            } else {
                format!("{m:.2}M")
            }
        }
    }
}

/// Costs in US dollars. Sub-cent amounts keep enough precision to be useful
/// rather than rounding to `$0.00`.
pub fn format_cost(cost: f64) -> String {
    if cost <= 0.0 {
        return "$0.00".to_string();
    }
    if cost < 0.01 {
        format!("${cost:.4}")
    } else {
        format!("${cost:.2}")
    }
}

fn format_percent(p: f64) -> String {
    if p >= 10.0 {
        format!("{p:.0}")
    } else {
        format!("{p:.1}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stats(value: serde_json::Value) -> SessionStats {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn counts_are_compact_and_readable() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(812), "812");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1_000), "1.0k");
        assert_eq!(format_count(4_212), "4.2k");
        assert_eq!(format_count(150_000), "150k");
        assert_eq!(format_count(1_300_000), "1.30M");
    }

    /// Real sessions cost fractions of a cent early on; rounding to $0.00 would
    /// make the display look broken.
    #[test]
    fn sub_cent_costs_keep_precision() {
        assert_eq!(format_cost(0.0), "$0.00");
        assert_eq!(format_cost(0.010559), "$0.01");
        assert_eq!(format_cost(0.0001), "$0.0001");
        assert_eq!(format_cost(1.5), "$1.50");
        assert_eq!(format_cost(12.345), "$12.35");
    }

    #[test]
    fn summary_from_a_real_stats_payload() {
        // Shape copied from a live get_session_stats response.
        let s = stats(json!({
            "sessionId": "abc",
            "userMessages": 1, "assistantMessages": 1,
            "toolCalls": 0, "toolResults": 0, "totalMessages": 3,
            "tokens": {"input":2,"output":4,"cacheRead":0,"cacheWrite":4206,"total":4212},
            "cost": 0.010559,
            "contextUsage": {"tokens":4212,"contextWindow":1000000,"percent":0.4212}
        }));
        let u = UsageSummary::from_stats(&s);
        assert_eq!(u.total_tokens, 4212);
        assert!(!u.is_empty());
        let ctx = u.context.unwrap();
        assert_eq!(ctx.window, 1_000_000);
        assert!(!ctx.is_high());
        assert_eq!(u.label(), "4.2k tokens · $0.01 · 0.4% context");
    }

    #[test]
    fn a_fresh_session_has_nothing_to_show() {
        let s = stats(json!({
            "sessionId": "abc",
            "tokens": {"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0},
            "cost": 0,
            "contextUsage": {"tokens":0,"contextWindow":1000000,"percent":0}
        }));
        assert!(UsageSummary::from_stats(&s).is_empty());
    }

    /// Right after compaction Pi reports `tokens`/`percent` as null. Showing 0%
    /// would claim the context is empty, which is the opposite of the truth.
    #[test]
    fn null_context_after_compaction_is_unknown_not_zero() {
        let s = stats(json!({
            "sessionId": "abc",
            "tokens": {"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"total":2},
            "cost": 0.5,
            "contextUsage": {"tokens":null,"contextWindow":200000,"percent":null}
        }));
        let u = UsageSummary::from_stats(&s);
        assert!(u.context.is_none(), "unknown context must not render as 0%");
        assert_eq!(u.label(), "2 tokens · $0.50");
    }

    #[test]
    fn absent_context_usage_is_handled() {
        // `contextUsage` is omitted when no model or context window is known.
        let s = stats(json!({
            "sessionId": "abc",
            "tokens": {"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"total":2},
            "cost": 0
        }));
        let u = UsageSummary::from_stats(&s);
        assert!(u.context.is_none());
        assert_eq!(u.label(), "2 tokens");
    }

    #[test]
    fn percent_is_derived_when_missing_but_tokens_are_known() {
        let s = stats(json!({
            "sessionId": "abc",
            "tokens": {"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":50},
            "cost": 0,
            "contextUsage": {"tokens":50000,"contextWindow":200000}
        }));
        let ctx = UsageSummary::from_stats(&s).context.unwrap();
        assert!((ctx.percent - 25.0).abs() < 1e-9);
    }

    #[test]
    fn zero_context_window_does_not_divide_by_zero() {
        let s = stats(json!({
            "sessionId": "abc",
            "tokens": {"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0},
            "cost": 0,
            "contextUsage": {"tokens":10,"contextWindow":0,"percent":null}
        }));
        assert!(UsageSummary::from_stats(&s).context.is_none());
    }

    #[test]
    fn high_context_is_flagged() {
        let low = ContextLoad {
            tokens: 1,
            window: 10,
            percent: 10.0,
        };
        let high = ContextLoad {
            tokens: 9,
            window: 10,
            percent: 90.0,
        };
        assert!(!low.is_high());
        assert!(high.is_high());
    }

    #[test]
    fn detail_lists_everything_known() {
        let s = stats(json!({
            "sessionId": "abc",
            "userMessages": 3, "assistantMessages": 4, "toolCalls": 2, "toolResults": 2,
            "tokens": {"input":10,"output":20,"cacheRead":0,"cacheWrite":0,"total":30},
            "cost": 1.25,
            "contextUsage": {"tokens":30,"contextWindow":200000,"percent":0.015}
        }));
        let detail = UsageSummary::from_stats(&s).detail();
        assert!(detail.contains("Tokens: 30"), "{detail}");
        assert!(detail.contains("Cost: $1.25"), "{detail}");
        assert!(detail.contains("3 user, 4 assistant"), "{detail}");
        assert!(detail.contains("Tool calls: 2"), "{detail}");
        assert!(detail.contains("Context: 30 of 200k"), "{detail}");
    }

    #[test]
    fn detail_omits_tool_calls_when_there_are_none() {
        let s = stats(json!({
            "sessionId":"a",
            "tokens":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":1},
            "cost":0
        }));
        assert!(!UsageSummary::from_stats(&s).detail().contains("Tool calls"));
    }

    fn chat_usage(tokens: u64, cost: f64) -> Usage {
        Usage {
            total_tokens: tokens,
            cost: pi_client::rpc::message::Cost {
                total: cost,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn project_totals_sum_every_chat() {
        let chats = vec![chat_usage(1000, 0.5), chat_usage(2500, 1.25)];
        let total = ProjectUsage::from_summaries(&chats);
        assert_eq!(total.chats, 2);
        assert_eq!(total.total_tokens, 3500);
        assert!((total.cost - 1.75).abs() < 1e-9);
        assert_eq!(total.label(), "2 chats · 3.5k tokens · $1.75");
    }

    #[test]
    fn project_with_one_chat_reads_correctly() {
        let chats = vec![chat_usage(10, 0.0)];
        assert_eq!(
            ProjectUsage::from_summaries(&chats).label(),
            "1 chat · 10 tokens · $0.00"
        );
    }

    #[test]
    fn empty_project_totals_to_nothing() {
        let total = ProjectUsage::from_summaries(std::iter::empty());
        assert_eq!(total.chats, 0);
        assert_eq!(total.label(), "0 chats · 0 tokens · $0.00");
    }

    #[test]
    fn sum_usage_adds_every_field() {
        let a = Usage {
            input: 1,
            output: 2,
            cache_read: 3,
            cache_write: 4,
            total_tokens: 10,
            cost: pi_client::rpc::message::Cost {
                input: 0.1,
                total: 0.5,
                ..Default::default()
            },
            ..Default::default()
        };
        let total = sum_usage([&a, &a]);
        assert_eq!(total.input, 2);
        assert_eq!(total.total_tokens, 20);
        assert!((total.cost.total - 1.0).abs() < 1e-9);
    }
}
