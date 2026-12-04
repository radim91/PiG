//! Aggregated usage across every chat, from the primary menu.
//!
//! The details panel answers "this chat, right now". This answers "what have
//! I been using, and what has it cost" — a different question, asked
//! occasionally, so it gets a dialog rather than a permanent panel.

use adw::prelude::*;
use pi_client::session::stats::{ModelStats, UsageReport};

/// Show the statistics dialog.
pub fn present(parent: &impl IsA<gtk::Widget>, report: &UsageReport) {
    let page = adw::PreferencesPage::new();

    page.add(&totals_group(report));

    if report.models.is_empty() {
        let empty = adw::PreferencesGroup::new();
        empty.add(
            &adw::ActionRow::builder()
                .title("No usage recorded yet")
                .subtitle("Statistics are read from Pi's session files")
                .build(),
        );
        page.add(&empty);
    } else {
        for model in &report.models {
            page.add(&model_group(model));
        }
    }

    let dialog = adw::PreferencesDialog::builder()
        .title("Usage Statistics")
        .build();
    dialog.add(&page);
    dialog.present(Some(parent));
}

fn totals_group(report: &UsageReport) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("All chats")
        .description(format!(
            "{} session{}",
            report.sessions,
            if report.sessions == 1 { "" } else { "s" }
        ))
        .build();

    group.add(&row(
        "Tokens",
        &crate::stats_format::tokens(report.total_tokens()),
    ));
    group.add(&row(
        "Cost",
        &crate::stats_format::cost(report.total_cost()),
    ));
    group.add(&row(
        "Model turns",
        &crate::stats_format::count(report.total_turns()),
    ));
    group.add(&row(
        "Time generating",
        &crate::stats_format::duration(report.total_duration_ms()),
    ));

    // Only when there are any: a permanent "0 unreadable records" is noise,
    // but a silent under-count reads as tokens that were never spent.
    if report.malformed > 0 {
        let row = adw::ActionRow::builder()
            .title("Unreadable records")
            .subtitle("Skipped; totals are lower than reality by this much")
            .build();
        row.add_suffix(&value_label(&crate::stats_format::count(report.malformed)));
        group.add(&row);
    }

    group
}

fn model_group(model: &ModelStats) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(glib::markup_escape_text(&model.model))
        .description(crate::stats_format::share_line(model))
        .build();

    group.add(&row("Tokens in / out", &crate::stats_format::in_out(model)));
    // Separately, and only when there is any: 1.3B of cache reads beside
    // 1.6M of output reads as a fault unless it is labelled as what it is.
    if model.cache_read > 0 {
        let row = adw::ActionRow::builder()
            .title("Cache reads")
            .subtitle("Context re-read on each turn")
            .build();
        row.add_suffix(&value_label(&crate::stats_format::cache_line(model)));
        group.add(&row);
    }
    // Only where it exists: a local model reports zero, measured, and a row
    // of "$0.00" invites the reading that it failed to record rather than
    // that it was free.
    if model.cost > 0.0 {
        group.add(&row("Cost", &crate::stats_format::cost(model.cost)));
    }
    group.add(&row(
        "Average turn",
        &crate::stats_format::seconds(model.mean_seconds()),
    ));
    group.add(&row(
        "Average context",
        &crate::stats_format::context(model.mean_context(), model.peak_context()),
    ));

    group
}

fn row(title: &str, value: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title(title).build();
    row.add_suffix(&value_label(value));
    row
}

fn value_label(value: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(value)
        .css_classes(["dim-label", "numeric"])
        .build()
}

use gtk::glib;
