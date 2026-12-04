//! Aggregated usage across every session on disk.
//!
//! Answers the questions a running total cannot: which models get used, what
//! they cost, how long their turns take, and how much context they run with.
//!
//! Read from the session files rather than from a running child. Most of the
//! chats being summarised have no child and never will, and `get_session_stats`
//! answers for one session at a time. Measured: 66 files aggregated in 0.3s.
//!
//! GTK-free, so the arithmetic is testable without a display.

use serde::Deserialize;

/// Totals for one model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelStats {
    /// `provider/model`, as pi reports it.
    pub model: String,
    /// Assistant messages — one per model turn, so a proxy for "how often".
    pub turns: u64,
    /// Fresh input: tokens the model had not been shown before.
    pub input: u64,
    /// Tokens re-read from cache.
    ///
    /// Kept apart from `input` because it dwarfs it: measured over 3027
    /// turns of one model, 6,340 fresh input tokens against 1.35 **billion**
    /// cache reads — 445k per turn, since every turn re-reads the whole
    /// conversation. Adding them together makes "tokens in" a number about
    /// context length rather than about what was sent.
    pub cache_read: u64,
    pub output: u64,
    /// Tokens billed as cache writes, which are charged at a premium.
    pub cache_write: u64,
    pub reasoning: u64,
    pub cost: f64,
    /// Total wall time across those turns.
    pub duration_ms: u64,
    /// Context size per turn, kept to derive an average and a peak.
    ///
    /// Public so a caller can construct a `ModelStats` for its own tests;
    /// `mean_context` and `peak_context` are how it is meant to be read.
    pub context_samples: Vec<u64>,
}

impl ModelStats {
    /// Mean seconds per turn.
    pub fn mean_seconds(&self) -> f64 {
        if self.turns == 0 {
            return 0.0;
        }
        self.duration_ms as f64 / self.turns as f64 / 1000.0
    }

    /// Mean context the model ran with.
    ///
    /// Averaged over turns that *reported* a context, not over all turns: a
    /// failed turn reports zero, and counting those drags the average toward
    /// a number no real turn ever used.
    pub fn mean_context(&self) -> u64 {
        if self.context_samples.is_empty() {
            return 0;
        }
        self.context_samples.iter().sum::<u64>() / self.context_samples.len() as u64
    }

    /// Largest context seen, which is what matters for picking a model.
    pub fn peak_context(&self) -> u64 {
        self.context_samples.iter().copied().max().unwrap_or(0)
    }

    /// Fresh tokens: what was actually sent and generated.
    ///
    /// Deliberately excludes cache reads, which are re-reads of context
    /// already counted and would otherwise swamp every other figure.
    pub fn total_tokens(&self) -> u64 {
        self.input + self.output
    }

    /// Everything the model processed, cache included.
    pub fn processed_tokens(&self) -> u64 {
        self.input + self.cache_read + self.output
    }
}

/// Everything aggregated.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageReport {
    /// Per model, most expensive first — then by tokens, so a report with no
    /// prices at all is still ordered by something meaningful.
    pub models: Vec<ModelStats>,
    /// Session files read.
    pub sessions: u64,
    /// Records that could not be decoded, so a silent under-count is visible.
    pub malformed: u64,
}

impl UsageReport {
    pub fn total_cost(&self) -> f64 {
        self.models.iter().map(|m| m.cost).sum()
    }

    pub fn total_tokens(&self) -> u64 {
        self.models.iter().map(ModelStats::total_tokens).sum()
    }

    pub fn total_turns(&self) -> u64 {
        self.models.iter().map(|m| m.turns).sum()
    }

    /// Total wall time the agent spent generating.
    pub fn total_duration_ms(&self) -> u64 {
        self.models.iter().map(|m| m.duration_ms).sum()
    }
}

// Only the fields this needs; everything else in the record is ignored, so a
// pi that adds more does not break the parse.
#[derive(Deserialize)]
struct Record {
    #[serde(default)]
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    role: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    usage: Usage,
    #[serde(default, rename = "durationMs")]
    duration_ms: u64,
}

#[derive(Deserialize, Default)]
struct Usage {
    #[serde(default)]
    input: u64,
    #[serde(default)]
    output: u64,
    #[serde(default, rename = "cacheRead")]
    cache_read: u64,
    #[serde(default, rename = "cacheWrite")]
    cache_write: u64,
    #[serde(default)]
    reasoning: u64,
    #[serde(default, rename = "totalTokens")]
    total_tokens: u64,
    #[serde(default)]
    cost: Cost,
}

/// `cost` is an object, not a number — the per-component breakdown plus a
/// total. Deserializing it as a float silently drops every price.
#[derive(Deserialize, Default)]
struct Cost {
    #[serde(default)]
    total: f64,
}

/// Fold one session file's text into an accumulator.
pub fn accumulate(text: &str, into: &mut UsageReport) {
    use std::collections::HashMap;

    let mut index: HashMap<String, usize> = into
        .models
        .iter()
        .enumerate()
        .map(|(i, m)| (m.model.clone(), i))
        .collect();

    into.sessions += 1;

    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Record>(line) else {
            // Counted rather than ignored: an under-count that says nothing
            // reads as the tokens never having been spent.
            into.malformed += 1;
            continue;
        };
        let Some(message) = record.message else {
            continue;
        };
        // Only assistant turns carry usage; a user message has none.
        if message.role != "assistant" {
            continue;
        }

        let key = format!("{}/{}", message.provider, message.model);
        let slot = *index.entry(key.clone()).or_insert_with(|| {
            into.models.push(ModelStats {
                model: key,
                ..Default::default()
            });
            into.models.len() - 1
        });

        let stats = &mut into.models[slot];
        let u = &message.usage;
        stats.turns += 1;
        stats.input += u.input;
        stats.cache_read += u.cache_read;
        stats.output += u.output;
        stats.cache_write += u.cache_write;
        stats.reasoning += u.reasoning;
        stats.cost += u.cost.total;
        stats.duration_ms += message.duration_ms;
        if u.total_tokens > 0 {
            stats.context_samples.push(u.total_tokens);
        }
    }
}

/// Order for display: cost, then tokens.
pub fn finish(mut report: UsageReport) -> UsageReport {
    report.models.sort_by(|a, b| {
        b.cost
            .partial_cmp(&a.cost)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.total_tokens().cmp(&a.total_tokens()))
    });
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shaped exactly like a real record, including `cost` as an object.
    fn turn(model: &str, input: u64, output: u64, cost: f64, ms: u64, total: u64) -> String {
        format!(
            r#"{{"message":{{"role":"assistant","provider":"p","model":"{model}",
            "durationMs":{ms},"usage":{{"input":{input},"output":{output},
            "cacheRead":0,"cacheWrite":0,"reasoning":0,"totalTokens":{total},
            "cost":{{"total":{cost}}}}}}}}}"#
        )
        .replace('\n', "")
    }

    fn report_of(text: &str) -> UsageReport {
        let mut r = UsageReport::default();
        accumulate(text, &mut r);
        finish(r)
    }

    #[test]
    fn turns_tokens_and_cost_add_up() {
        let text = format!(
            "{}\n{}\n",
            turn("m1", 100, 10, 0.5, 2000, 1000),
            turn("m1", 200, 20, 1.5, 4000, 3000)
        );
        let r = report_of(&text);
        assert_eq!(r.models.len(), 1);
        let m = &r.models[0];
        assert_eq!(m.turns, 2);
        assert_eq!(m.input, 300);
        assert_eq!(m.output, 30);
        assert!((m.cost - 2.0).abs() < 1e-9, "{}", m.cost);
        assert_eq!(m.mean_seconds(), 3.0);
    }

    #[test]
    fn cost_is_read_from_the_object_not_as_a_number() {
        // Measured: `cost` is a breakdown object. Reading it as a float
        // silently drops every price, which looks exactly like a free model.
        let r = report_of(&turn("m1", 1, 1, 12.5, 0, 0));
        assert!((r.total_cost() - 12.5).abs() < 1e-9, "{}", r.total_cost());
    }

    #[test]
    fn cache_reads_are_kept_apart_from_fresh_input() {
        // Measured over 3027 turns of one model: 6,340 fresh input tokens
        // against 1.35 billion cache reads. Summing them makes "tokens in"
        // a statement about context length, not about what was sent.
        let line = r#"{"message":{"role":"assistant","provider":"p","model":"m",
            "usage":{"input":5,"cacheRead":95,"output":1,"totalTokens":100,
            "cost":{"total":0}}}}"#
            .replace('\n', "");
        let m = &report_of(&line).models[0];
        assert_eq!(m.input, 5);
        assert_eq!(m.cache_read, 95);
        assert_eq!(m.total_tokens(), 6, "fresh only");
        assert_eq!(m.processed_tokens(), 101, "everything the model read");
    }

    #[test]
    fn a_turn_that_reported_no_context_does_not_drag_the_average_down() {
        // A failed turn reports zero; averaging it in produces a number no
        // real turn ever ran with.
        let text = format!(
            "{}\n{}\n",
            turn("m1", 1, 1, 0.0, 0, 10_000),
            turn("m1", 1, 1, 0.0, 0, 0)
        );
        let m = &report_of(&text).models[0];
        assert_eq!(m.mean_context(), 10_000);
        assert_eq!(m.peak_context(), 10_000);
        assert_eq!(m.turns, 2, "the turn still counts as a turn");
    }

    #[test]
    fn models_are_kept_apart() {
        let text = format!(
            "{}\n{}\n",
            turn("cheap", 10, 1, 0.01, 0, 0),
            turn("dear", 10, 1, 9.99, 0, 0)
        );
        let r = report_of(&text);
        assert_eq!(r.models.len(), 2);
        // Most expensive first: that is the question being asked.
        assert_eq!(r.models[0].model, "p/dear");
    }

    #[test]
    fn models_without_prices_are_still_ordered_by_something() {
        // Local models report a cost of zero — measured, not a parse bug —
        // so ordering by cost alone would leave them in arbitrary order.
        let text = format!(
            "{}\n{}\n",
            turn("small", 10, 1, 0.0, 0, 0),
            turn("big", 10_000, 500, 0.0, 0, 0)
        );
        let r = report_of(&text);
        assert_eq!(r.models[0].model, "p/big");
    }

    #[test]
    fn user_messages_are_not_counted_as_turns() {
        let text = format!(
            "{}\n{}\n",
            r#"{"message":{"role":"user","content":"hello"}}"#,
            turn("m1", 1, 1, 0.0, 0, 0)
        );
        assert_eq!(report_of(&text).total_turns(), 1);
    }

    #[test]
    fn a_malformed_record_is_counted_rather_than_ignored() {
        // An under-count that says nothing reads as tokens never spent.
        let text = format!("not json\n{}\n", turn("m1", 1, 1, 0.0, 0, 0));
        let r = report_of(&text);
        assert_eq!(r.malformed, 1);
        assert_eq!(r.total_turns(), 1);
    }

    #[test]
    fn unknown_fields_do_not_break_the_parse() {
        // A pi that adds a field must not take the statistics with it.
        let line = r#"{"type":"entry","id":"x","message":{"role":"assistant",
            "provider":"p","model":"m","somethingNew":42,
            "usage":{"input":1,"output":1,"cost":{"total":0,"brandNew":1}}}}"#
            .replace('\n', "");
        assert_eq!(report_of(&line).total_turns(), 1);
    }

    #[test]
    fn several_sessions_accumulate() {
        let mut r = UsageReport::default();
        accumulate(&turn("m1", 10, 1, 1.0, 0, 0), &mut r);
        accumulate(&turn("m1", 10, 1, 1.0, 0, 0), &mut r);
        let r = finish(r);
        assert_eq!(r.sessions, 2);
        assert_eq!(r.total_turns(), 2);
        assert_eq!(r.models.len(), 1, "one model, not one per file");
    }

    #[test]
    fn an_empty_report_answers_zero_rather_than_dividing_by_it() {
        let r = UsageReport::default();
        assert_eq!(r.total_tokens(), 0);
        assert_eq!(r.total_cost(), 0.0);
        assert_eq!(ModelStats::default().mean_seconds(), 0.0);
        assert_eq!(ModelStats::default().mean_context(), 0);
    }
}
