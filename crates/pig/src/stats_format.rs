//! Turning usage figures into something readable.
//!
//! Separate from the widgets so the rounding and the wording are testable
//! without a display.

use pi_client::session::stats::ModelStats;

/// Token counts, abbreviated.
///
/// 538 million tokens is a real figure from one provider here, and printed
/// in full it is a number nobody reads — the magnitude is the point.
pub fn tokens(n: u64) -> String {
    const K: u64 = 1_000;
    const M: u64 = 1_000_000;
    const G: u64 = 1_000_000_000;
    match n {
        n if n >= G => format!("{:.1}B", n as f64 / G as f64),
        n if n >= M => format!("{:.1}M", n as f64 / M as f64),
        n if n >= K => format!("{:.1}k", n as f64 / K as f64),
        n => n.to_string(),
    }
}

/// A plain count, grouped.
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    out
}

/// Money.
///
/// Sub-cent totals are shown as `<$0.01` rather than `$0.00`: the latter
/// claims nothing was spent, which is a different statement from "not much".
pub fn cost(amount: f64) -> String {
    if amount <= 0.0 {
        "$0.00".to_string()
    } else if amount < 0.01 {
        "<$0.01".to_string()
    } else {
        format!("${amount:.2}")
    }
}

/// Wall time, at a granularity that suits the magnitude.
pub fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        s if s >= 3600 => format!("{}h {}m", s / 3600, (s % 3600) / 60),
        s if s >= 60 => format!("{}m {}s", s / 60, s % 60),
        s => format!("{s}s"),
    }
}

/// Seconds, for a per-turn average.
pub fn seconds(value: f64) -> String {
    format!("{value:.1}s")
}

/// `in / out`, abbreviated.
pub fn in_out(model: &ModelStats) -> String {
    format!("{} / {}", tokens(model.input), tokens(model.output))
}

/// Cache reads, with what they mean.
///
/// Shown separately because the figure is otherwise baffling: 1.3B against
/// 1.6M of output invites the reading that something is broken, when it is
/// simply every turn re-reading the conversation.
pub fn cache_line(model: &ModelStats) -> String {
    tokens(model.cache_read)
}

/// Mean context, with the peak when it differs enough to be worth saying.
///
/// The peak is what decides whether a model's window is big enough; the mean
/// alone can sit comfortably under a limit that individual turns blew past.
pub fn context(mean: u64, peak: u64) -> String {
    if mean == 0 {
        return "unknown".to_string();
    }
    // Only when meaningfully larger: "452k (peak 453k)" is noise.
    if peak > mean + mean / 10 {
        format!("{} (peak {})", tokens(mean), tokens(peak))
    } else {
        tokens(mean)
    }
}

/// The line under a model's heading.
pub fn share_line(model: &ModelStats) -> String {
    format!(
        "{} turn{}",
        count(model.turns),
        if model.turns == 1 { "" } else { "s" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_abbreviate_by_magnitude() {
        assert_eq!(tokens(0), "0");
        assert_eq!(tokens(999), "999");
        assert_eq!(tokens(1_500), "1.5k");
        assert_eq!(tokens(23_657_665), "23.7M");
        // A real figure from this machine, which in full nobody reads.
        assert_eq!(tokens(538_836_261), "538.8M");
        assert_eq!(tokens(161_341_463_562), "161.3B");
    }

    #[test]
    fn a_tiny_cost_is_not_reported_as_nothing() {
        // "$0.00" claims nothing was spent, which is a different statement
        // from "not much".
        assert_eq!(cost(0.0), "$0.00");
        assert_eq!(cost(0.004), "<$0.01");
        assert_eq!(cost(0.015), "$0.01");
        assert_eq!(cost(827.4), "$827.40");
    }

    #[test]
    fn duration_changes_unit_with_magnitude() {
        assert_eq!(duration(5_000), "5s");
        assert_eq!(duration(95_000), "1m 35s");
        assert_eq!(duration(7_200_000), "2h 0m");
    }

    #[test]
    fn the_peak_context_is_shown_only_when_it_says_something() {
        // A peak a few percent above the mean is noise.
        assert_eq!(context(100_000, 103_000), "100.0k");
        assert_eq!(context(100_000, 300_000), "100.0k (peak 300.0k)");
    }

    #[test]
    fn an_unknown_context_is_not_reported_as_zero() {
        // Zero would claim the model ran with an empty context.
        assert_eq!(context(0, 0), "unknown");
    }

    #[test]
    fn counts_are_grouped() {
        assert_eq!(count(7), "7");
        assert_eq!(count(1626), "1\u{202f}626");
        assert_eq!(count(3016), "3\u{202f}016");
    }

    #[test]
    fn fresh_tokens_and_cache_reads_are_reported_separately() {
        let m = ModelStats {
            input: 6_340,
            cache_read: 1_348_140_710,
            output: 1_635_681,
            ..Default::default()
        };
        assert_eq!(in_out(&m), "6.3k / 1.6M");
        assert_eq!(cache_line(&m), "1.3B");
    }

    #[test]
    fn one_turn_is_singular() {
        let mut m = ModelStats {
            turns: 1,
            ..Default::default()
        };
        assert_eq!(share_line(&m), "1 turn");
        m.turns = 2;
        assert_eq!(share_line(&m), "2 turns");
    }
}
