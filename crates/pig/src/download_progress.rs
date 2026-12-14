//! Progress of a download running inside a tool call.
//!
//! A collapsed `bash` row says only that something is running. A 40s download
//! and a 40s `sleep` look identical, and nothing says how much is left. Pi
//! streams the tool's partial output while it runs, so the progress the
//! downloader already prints is available — it just has to be read.
//!
//! Measured against pi 1.9.1 (2026-12-14): a running `bash` tool call emits
//! `tool_execution_update` roughly once a second, carrying the cumulative
//! output so far, and **stderr is included** — which is where every
//! downloader writes its progress.
//!
//! There is no structured progress signal anywhere in the RPC protocol, so
//! this is output parsing by nature. Four real formats were captured and are
//! handled here; anything else shows no bar rather than a guessed one.
//!
//! ```text
//! wget                 "..  0%  139K 36s"          percent, then rate and ETA
//! curl --progress-bar  "####      1.6%"            percent only, one decimal
//! curl (default meter) "  3  5.00M   3 160.0k …"   12 columns, no % sign
//! git --progress       "Receiving objects:  45% (450/1000)"
//! ```
//!
//! Two downloads are invisible however good the parser is, because they print
//! nothing to parse: `curl -s` (the flag suppresses the meter) and `git clone`
//! without `--progress` (git is silent when stderr is not a terminal).
//! Measured both ways. PiG cannot distinguish those from a fast command, and
//! does not try.

/// How far a download has got.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadProgress {
    /// Completion, 0.0 to 100.0.
    pub percent: f64,
    /// What the downloader said beside the number — a phase name, a transfer
    /// rate, an ETA. `None` when it said nothing useful.
    pub detail: Option<String>,
}

impl DownloadProgress {
    /// Fraction for a `GtkProgressBar`, clamped to the range it accepts.
    pub fn fraction(&self) -> f64 {
        (self.percent / 100.0).clamp(0.0, 1.0)
    }

    /// One line for the row, e.g. `45% · Receiving objects`.
    pub fn label(&self) -> String {
        let percent = format!("{}%", self.percent.round() as i64);
        match &self.detail {
            Some(detail) => format!("{percent} \u{b7} {detail}"),
            None => percent,
        }
    }

    /// Whether two readings would look the same on screen.
    ///
    /// The row is rebuilt to show a change, and the updates arrive at about
    /// 8 Hz — 346 of them in one measured 39s download. Repainting for a
    /// change nobody can see is a widget rebuild and a markdown pass on the
    /// UI thread, several times a second, for nothing.
    pub fn looks_same_as(&self, other: &DownloadProgress) -> bool {
        self.percent.round() == other.percent.round() && self.detail == other.detail
    }
}

/// Commands whose output is worth scanning for progress.
///
/// A guard, not a feature list. Any text can contain `50%` — a `grep` hit, a
/// file being printed, a model's own prose — and a progress bar drawn from
/// one of those is a claim PiG cannot support. Restricting the scan to
/// commands that genuinely report download progress is what keeps a parsed
/// percentage trustworthy.
///
/// Being liberal here is safe: a command that never prints a percentage
/// simply never gets a bar. Add to this list to cover another downloader.
const DOWNLOAD_COMMANDS: &[&str] = &[
    "wget",
    "curl",
    "git clone",
    "git fetch",
    "git pull",
    "git submodule",
    "aria2c",
    "yt-dlp",
    "youtube-dl",
    "scp",
    "rsync",
    "docker pull",
    "podman pull",
    "pip install",
    "pip3 install",
    "uv pip install",
    "huggingface-cli download",
    "hf download",
];

/// Whether a shell command is one that reports download progress.
pub fn looks_like_download(command: &str) -> bool {
    let command = command.to_ascii_lowercase();
    DOWNLOAD_COMMANDS.iter().any(|needle| {
        command
            .match_indices(needle)
            .any(|(at, _)| starts_a_word(&command, at))
    })
}

/// Whether a match begins a shell word rather than ending a longer one.
///
/// Without this, `recurl.sh` or `mywget` would be read as a download, and so
/// would the `curl` inside `--data-urlencode`. A match may follow whitespace
/// or a shell operator, nothing else.
fn starts_a_word(haystack: &str, at: usize) -> bool {
    if at == 0 {
        return true;
    }
    matches!(
        haystack[..at].chars().next_back(),
        Some(' ' | '\t' | '\n' | '|' | '&' | ';' | '(' | '$' | '\r')
    )
}

/// How much of the accumulated output to scan.
///
/// Progress is always at the end while a command runs, and the output grows
/// without limit. Scanning the tail keeps the cost flat no matter how much
/// the command has printed.
const TAIL_BYTES: usize = 4096;

/// Read the current progress out of a tool's partial output.
///
/// Returns `None` when the output carries no recognisable progress, which is
/// the normal case for most of a download's life and for every command that
/// reports none at all.
pub fn parse(output: &str) -> Option<DownloadProgress> {
    let tail = tail_of(output, TAIL_BYTES);

    // The last line that parses, not the first: the output is cumulative, so
    // the earlier lines are history and only the end is current. `\r` counts
    // as a line break because a progress meter overwrites itself with one,
    // and pi normalizes some but not all of them.
    tail.split(['\n', '\r']).rev().find_map(parse_line)
}

/// Everything after the last `TAIL_BYTES`, cut on a character boundary.
fn tail_of(text: &str, bytes: usize) -> &str {
    if text.len() <= bytes {
        return text;
    }
    let mut start = text.len() - bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Try every known format against one line.
fn parse_line(line: &str) -> Option<DownloadProgress> {
    if line.trim().is_empty() {
        return None;
    }
    parse_percent_sign(line).or_else(|| parse_curl_meter(line))
}

/// The signature `tqdm` writes between the percentage and its bar.
///
/// `tqdm` is what every Python downloader reports through — `huggingface_hub`,
/// `pip`, and anything else that wraps a transfer in it.
const TQDM_MARKER: &str = "%|";

/// Read progress from a line that **identifies its own format**.
///
/// The command guard exists because a bare `50%` in some output proves
/// nothing. `34%|███▍      | 1.71G/5.00G [00:32<01:02, 52.4MB/s]` is a
/// different case: the percent-then-bar signature is `tqdm`'s and is not
/// something ordinary text produces, so it can be trusted without knowing
/// which command ran. That matters because the Python tools reached this way
/// are invoked as `python3 -c …` or through a wrapper, which no list of
/// command names can usefully enumerate.
fn parse_self_identifying(output: &str) -> Option<DownloadProgress> {
    tail_of(output, TAIL_BYTES)
        .split(['\n', '\r'])
        .rev()
        .find_map(|line| {
            // Cut the line just after the `%` that the marker identifies, so
            // the number read is the one belonging to the bar rather than
            // whatever `%` happens to come last. `tqdm` redraws with a
            // carriage return, and two bars can end up flattened into one
            // line — measured, exactly that happens as one finishes.
            let at = line.rfind(TQDM_MARKER)?;
            parse_percent_sign(&line[..=at])
        })
}

/// Formats that print an explicit `%`: wget, `curl --progress-bar`, git.
///
/// Takes the **last** percentage on the line. git writes several readings
/// into one line when its carriage returns are flattened — measured,
/// `Counting objects: 0% … 1% … 2%` arrived as a single delta — so the first
/// match is stale by the time it is read.
fn parse_percent_sign(line: &str) -> Option<DownloadProgress> {
    let bytes = line.as_bytes();
    let at = line.rfind('%')?;

    // Walk back over the number. One decimal point is allowed, because
    // `curl --progress-bar` reports tenths.
    let mut start = at;
    let mut seen_digit = false;
    let mut seen_dot = false;
    while start > 0 {
        match bytes[start - 1] {
            b'0'..=b'9' => {
                seen_digit = true;
                start -= 1;
            }
            b'.' if !seen_dot && seen_digit => {
                seen_dot = true;
                start -= 1;
            }
            _ => break,
        }
    }
    if !seen_digit {
        return None;
    }

    let percent: f64 = line[start..at].parse().ok()?;
    // A number outside the range is not a percentage, whatever follows it.
    if !(0.0..=100.0).contains(&percent) {
        return None;
    }

    Some(DownloadProgress {
        percent,
        detail: detail_for(line, start, at),
    })
}

/// What to show beside the number.
///
/// Prefers the phase git names before the colon; falls back to whatever the
/// downloader printed after the number, which for wget is the rate and the
/// ETA. A long trailer is dropped rather than truncated: half a column of a
/// transfer table says less than nothing.
fn detail_for(line: &str, number_start: usize, percent_at: usize) -> Option<String> {
    if let Some(phase) = git_phase(&line[..number_start]) {
        return Some(phase);
    }
    let trailer = line[percent_at + 1..].trim();
    // `(450/1000)` and `139K 36s` are worth showing; a wall of columns is not.
    if trailer.is_empty() || trailer.len() > 24 {
        return None;
    }
    Some(label_wget_trailer(trailer).unwrap_or_else(|| trailer.to_string()))
}

/// Name the two numbers `wget` prints after its percentage.
///
/// It writes a transfer **rate** and then an ETA — `97,1M 7m19s` — with no
/// unit on either. Shown verbatim the first reads as the amount downloaded,
/// which is how a 140 MB download came to display `116M` beside a bar at
/// three quarters. Worse, the figure is wget's *instantaneous* rate, so under
/// a rate limit it swings between bursts and looks like nonsense.
///
/// Labelling it does not make the number steadier, but it does stop it being
/// read as something it is not.
fn label_wget_trailer(trailer: &str) -> Option<String> {
    let (rate, eta) = trailer.split_once(char::is_whitespace)?;
    let rate = rate.trim();
    let eta = eta.trim();
    if !is_rate(rate) || !is_duration(eta) {
        return None;
    }
    Some(format!("{rate}B/s \u{b7} {eta} left"))
}

/// A number with an optional SI suffix, as `wget` writes a transfer rate.
///
/// Both `.` and `,` count as the decimal separator: the rate is localized,
/// and a Czech shell prints `97,1M`.
fn is_rate(field: &str) -> bool {
    let digits = field.trim_end_matches(['K', 'M', 'G', 'T', 'k', 'm', 'g']);
    !digits.is_empty()
        && digits.chars().any(|c| c.is_ascii_digit())
        && digits
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == ',')
}

/// A duration as `wget` writes an ETA: `36s`, `7m19s`, `1h2m`.
fn is_duration(field: &str) -> bool {
    !field.is_empty()
        && field.chars().any(|c| c.is_ascii_digit())
        && field
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, 's' | 'm' | 'h' | 'd'))
}

/// The phase name git puts before the percentage, e.g. `Receiving objects`.
///
/// Scans back from the colon nearest the number. git prefixes server-side
/// phases with `remote: `, so the previous colon bounds the phrase.
fn git_phase(before: &str) -> Option<String> {
    let colon = before.rfind(':')?;
    // Only the colon immediately before the number, not one further back in
    // an unrelated sentence.
    if before[colon + 1..].trim().len() > 2 {
        return None;
    }
    let phrase_start = before[..colon].rfind(':').map(|at| at + 1).unwrap_or(0);
    let phase = before[phrase_start..colon].trim();
    if phase.is_empty() || phase.len() > 32 {
        return None;
    }
    Some(phase.to_string())
}

/// `curl`'s default transfer meter, which prints **no** `%` sign in its rows.
///
/// ```text
///   % Total    % Received % Xferd  Average Speed   Time    Time     Time  Current
///   3  5.00M   3 160.0k    0     0   147k      0  0:00:34  0:00:01  0:00:33  147k
/// ```
///
/// Measured against a real `curl -o file url`. Recognised by its shape rather
/// than by a header, which has usually scrolled out of the tail: twelve
/// columns, three percentages, and three clock fields.
///
/// **The rows do not arrive one per line.** `curl` redraws its meter with a
/// carriage return, and by the time the output reaches PiG those are spaces —
/// measured on a real 133 MB transfer, every reading of the whole download
/// was a single line of hundreds of fields. So the twelve columns are found
/// by sliding a window back from the end rather than by taking the line
/// whole, which matched nothing and was why curl showed no bar at all.
fn parse_curl_meter(line: &str) -> Option<DownloadProgress> {
    const COLUMNS: usize = 12;
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() < COLUMNS {
        return None;
    }
    // Newest reading first: the last complete window is the current one. The
    // very last may be a partial row, either because the transfer is still
    // writing it or because the tail was cut mid-record, so keep stepping
    // back until one validates.
    (0..=fields.len() - COLUMNS)
        .rev()
        .find_map(|start| curl_meter_row(&fields[start..start + COLUMNS]))
}

/// One candidate row of `curl`'s meter, or `None` if it is not one.
fn curl_meter_row(fields: &[&str]) -> Option<DownloadProgress> {
    // Columns 0, 2 and 4 are percentages; nothing else has that shape.
    for index in [0, 2, 4] {
        match fields[index].parse::<u32>() {
            Ok(value) if value <= 100 => {}
            _ => return None,
        }
    }
    // Columns 8, 9 and 10 are durations. `--:--:--` stands in for one that is
    // not known yet, which is the normal state at the start of a transfer.
    if !fields[8..=10].iter().all(|f| f.contains(':')) {
        return None;
    }

    let percent: f64 = fields[0].parse::<u32>().ok()? as f64;
    // Received of total, and the time left, which is what a reader wants.
    let detail = match fields[10] {
        "--:--:--" => format!("{} of {}", fields[3], fields[1]),
        left => format!("{} of {} \u{b7} {left} left", fields[3], fields[1]),
    };
    Some(DownloadProgress {
        percent,
        detail: Some(detail),
    })
}

/// Progress for a tool call, or `None` when the call is not a download.
///
/// The one entry point the UI needs: it applies the command guard and the
/// parser together, so neither can be used without the other.
pub fn for_tool_call(tool: &str, arguments: &str, output: &str) -> Option<DownloadProgress> {
    if tool != "bash" {
        return None;
    }
    let args: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let command = args.get("command")?.as_str()?;
    if looks_like_download(command) {
        parse(output)
    } else {
        // Not a command PiG recognises, so only a format that names itself
        // is trusted. See `parse_self_identifying`.
        parse_self_identifying(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from a real `wget` over a throttled server (pi 1.9.1).
    #[test]
    fn reads_wget() {
        let progress = parse("     0K .......... ..........  0%  139K 36s\n    50K ....").unwrap();
        assert_eq!(progress.percent, 0.0);
        assert_eq!(progress.detail.as_deref(), Some("139KB/s \u{b7} 36s left"));

        let progress = parse(".......... ....  1%  138K 36s\n   100K ....").unwrap();
        assert_eq!(progress.percent, 1.0);
    }

    /// wget's two trailing numbers are a **rate** and an ETA, neither
    /// carrying a unit. Verbatim, `116M` reads as the amount downloaded —
    /// reported from a real run as "strange MB figures" beside a bar at three
    /// quarters of a 140 MB file.
    #[test]
    fn wget_rate_is_named_as_a_rate() {
        let progress = parse("103500K ....... 75%  116M 16s").unwrap();
        assert_eq!(progress.percent, 75.0);
        assert_eq!(progress.detail.as_deref(), Some("116MB/s \u{b7} 16s left"));
    }

    /// The rate is localized: a Czech shell prints a comma, and wget writes
    /// longer ETAs as `7m19s`.
    #[test]
    fn a_localized_rate_and_a_long_eta_are_named_too() {
        let progress = parse("  3350K ....... 2% 97,1M 7m19s").unwrap();
        assert_eq!(
            progress.detail.as_deref(),
            Some("97,1MB/s \u{b7} 7m19s left")
        );
    }

    /// Anything that is not a rate and an ETA is left exactly as printed,
    /// rather than labelled as something it might not be.
    #[test]
    fn a_trailer_that_is_not_a_rate_is_left_alone() {
        let progress = parse("Receiving objects:  45% (450/1000)").unwrap();
        assert_eq!(progress.detail.as_deref(), Some("Receiving objects"));

        assert_eq!(label_wget_trailer("(450/1000)"), None);
        assert_eq!(label_wget_trailer("139K"), None);
        assert_eq!(label_wget_trailer("abc def"), None);
    }

    /// The localized case: a Czech locale prints `Délka: 5,0M`, so nothing
    /// may depend on an English word or on `.` as the decimal separator.
    #[test]
    fn survives_a_localized_wget() {
        let text = "Ukládám do: \u{2018}/dev/null\u{2019}\n\n  50K ....... 12%  139K 36s";
        assert_eq!(parse(text).unwrap().percent, 12.0);
    }

    /// Captured from a real `curl --progress-bar`.
    #[test]
    fn reads_curl_progress_bar() {
        let progress = parse("##                                     2.8%").unwrap();
        assert_eq!(progress.percent, 2.8);
        assert_eq!(progress.detail, None);
    }

    /// Captured from a real `curl -o file url`, which prints no `%` sign.
    #[test]
    fn reads_curl_default_meter() {
        let line =
            "  3  5.00M   3 160.0k   0     0  147.6k     0  0:00:34  0:00:01  0:00:33 147.6k";
        let progress = parse(line).unwrap();
        assert_eq!(progress.percent, 3.0);
        assert_eq!(
            progress.detail.as_deref(),
            Some("160.0k of 5.00M \u{b7} 0:00:33 left")
        );
    }

    /// What a real `curl -o file url` actually delivers: it redraws with a
    /// carriage return, so by the time the output reaches PiG every reading
    /// of the whole transfer is one line. Measured on a 133 MB download, and
    /// the reason curl showed no bar at all — the rows were never one per
    /// line, so a whole-line field count matched nothing.
    #[test]
    fn reads_curl_rows_flattened_onto_one_line() {
        // Joined exactly as it arrived: each row padded apart, no newline.
        let line = [
            "  0      0   0      0   0      0      0      0                              0",
            "  1 133.5M   1  2.02M   0      0  1.80M      0   01:14   00:01   01:13  1.95M",
            "  3 133.5M   3  4.04M   0      0  1.89M      0   01:10   00:02   01:08  1.97M",
        ]
        .concat();

        let progress = parse(&line).unwrap();
        assert_eq!(progress.percent, 3.0, "the newest reading, not the first");
        assert_eq!(
            progress.detail.as_deref(),
            Some("4.04M of 133.5M \u{b7} 01:08 left")
        );
    }

    /// The tail is cut at a fixed size, so the last window is often a partial
    /// row. Stepping back must find the last complete one.
    #[test]
    fn a_partial_trailing_row_falls_back_to_the_last_complete_one() {
        let line = [
            "  3 133.5M   3  4.04M   0      0  1.89M      0   01:10   00:02   01:08  1.97M",
            "  5 133.5M   5  6.06M   0      0",
        ]
        .concat();
        assert_eq!(parse(&line).unwrap().percent, 3.0);
    }

    /// At the start of a transfer curl has no estimate yet.
    #[test]
    fn curl_meter_without_an_estimate() {
        let line = "  0  5.00M   0     0   0     0      0     0 --:--:-- --:--:-- --:--:--     0";
        let progress = parse(line).unwrap();
        assert_eq!(progress.percent, 0.0);
        assert_eq!(progress.detail.as_deref(), Some("0 of 5.00M"));
    }

    /// Captured from a real `git clone --progress`.
    #[test]
    fn reads_git_phases() {
        let progress = parse("remote: Counting objects:   8% (132/1646)        ").unwrap();
        assert_eq!(progress.percent, 8.0);
        assert_eq!(progress.detail.as_deref(), Some("Counting objects"));

        let progress = parse("Receiving objects:  45% (450/1000)").unwrap();
        assert_eq!(progress.percent, 45.0);
        assert_eq!(progress.detail.as_deref(), Some("Receiving objects"));
    }

    /// git flattens several readings into one line. The first is stale.
    #[test]
    fn takes_the_last_reading_on_a_line() {
        let line = "remote: Counting objects:   0% (1/1646)        \
                    remote: Counting objects:   1% (17/1646)        \
                    remote: Counting objects:   2% (33/1646)        ";
        assert_eq!(parse(line).unwrap().percent, 2.0);
    }

    /// Output is cumulative, so the last line is the current one.
    #[test]
    fn takes_the_last_line() {
        let text = "Receiving objects:  10% (100/1000)\nReceiving objects:  90% (900/1000)";
        assert_eq!(parse(text).unwrap().percent, 90.0);
    }

    /// A trailing newline must not hide the reading above it.
    #[test]
    fn ignores_trailing_blank_lines() {
        let text = "Receiving objects:  42% (420/1000)\n\n";
        assert_eq!(parse(text).unwrap().percent, 42.0);
    }

    #[test]
    fn rejects_text_without_progress() {
        assert!(parse("Cloning into 'clone-test'...").is_none());
        assert!(parse("").is_none());
        assert!(parse("no numbers here").is_none());
    }

    /// A number above 100 is not a percentage, whatever follows it.
    #[test]
    fn rejects_an_impossible_percentage() {
        assert!(parse("discount 150% off").is_none());
    }

    /// The scan is bounded, and a long history must not hide the end.
    #[test]
    fn scans_only_the_tail() {
        let mut text = "x".repeat(TAIL_BYTES * 3);
        text.push_str("\nReceiving objects:  77% (770/1000)");
        assert_eq!(parse(&text).unwrap().percent, 77.0);
    }

    /// Cutting the tail must not split a character in half.
    #[test]
    fn tail_cuts_on_a_character_boundary() {
        let text = format!(
            "{}\np\u{159}íliš 33% žluťoučký",
            "\u{159}".repeat(TAIL_BYTES)
        );
        assert_eq!(parse(&text).unwrap().percent, 33.0);
    }

    #[test]
    fn recognizes_download_commands() {
        assert!(looks_like_download("wget -O out https://example.com/f"));
        assert!(looks_like_download("curl -L -o out https://example.com/f"));
        assert!(looks_like_download("git clone --progress https://x/y"));
        assert!(looks_like_download("cd /tmp && wget https://example.com/f"));
        assert!(looks_like_download("mkdir x; curl https://example.com/f"));
        assert!(looks_like_download("CURL -s https://example.com"));
    }

    /// The guard is what keeps a parsed percentage trustworthy, so a command
    /// that merely contains the letters must not pass it.
    #[test]
    fn rejects_commands_that_only_contain_the_word() {
        assert!(!looks_like_download("./recurl.sh"));
        assert!(!looks_like_download("mywget --help"));
        assert!(!looks_like_download("ls -la"));
        assert!(!looks_like_download("cargo build"));
    }

    /// Captured from a real `huggingface_hub` download (hub 1.33.0), which
    /// reports through `tqdm`. Xet-backed transfers name a phase.
    #[test]
    fn reads_huggingface_tqdm() {
        let line = "model.safetensors: reconstructing file:  25%|\u{2588}\u{2588}\u{258d}       |  239MB /  967MB, 5.55MB/s  ";
        let progress = parse_self_identifying(line).unwrap();
        assert_eq!(progress.percent, 25.0);
        assert_eq!(progress.detail.as_deref(), Some("reconstructing file"));
    }

    /// The classic `tqdm` shape, as non-Xet hub downloads and `pip` report.
    #[test]
    fn reads_classic_tqdm() {
        let line = "model.safetensors:  34%|\u{2588}\u{2588}\u{2588}\u{258d}      | 1.71G/5.00G [00:32<01:02, 52.4MB/s]";
        let progress = parse_self_identifying(line).unwrap();
        assert_eq!(progress.percent, 34.0);
        assert_eq!(progress.detail.as_deref(), Some("model.safetensors"));
    }

    /// A real cumulative snapshot, exactly as it reached PiG mid-download.
    ///
    /// Xet runs two bars at once and only one of them carries a percentage:
    /// `downloading bytes` reports a size and a rate and never a percent, and
    /// it is the one that comes *last*. The readings are also flattened onto
    /// a single line, since `tqdm` redraws with a carriage return. So the
    /// percentage has to be found by its marker rather than by position —
    /// taking the last line, or the last `%`, finds nothing here.
    #[test]
    fn reads_a_real_huggingface_snapshot() {
        let line = "model.safetensors: reconstructing file:  22%|\u{2588}\u{2588}\u{258f}       |  218MB /  967MB, 14.1MB/s  \
            model.safetensors: downloading bytes: \u{2588}\u{2588}\u{2588}\u{258e}      |  314MB, 19.0MB/s  \
            model.safetensors: downloading bytes: \u{2588}\u{2588}\u{2588}\u{258e}      |  319MB, 19.0MB/s  \
            model.safetensors: downloading bytes: \u{2588}\u{2588}\u{2588}\u{258d}      |  346MB, 20.0MB/s  ";

        let progress = parse_self_identifying(line).unwrap();
        assert_eq!(progress.percent, 22.0);
        assert_eq!(progress.detail.as_deref(), Some("reconstructing file"));

        // The percentage-free bar that follows must not be read as one.
        assert!(!line[line.rfind(TQDM_MARKER).unwrap()..].contains("downloading bytes: 3"));
    }

    /// A self-identifying format is trusted without the command guard,
    /// because the Python tools that produce it are reached as `python3 -c`
    /// or through a wrapper that no list of names can enumerate.
    #[test]
    fn tqdm_is_read_from_an_unrecognised_command() {
        let arguments = r#"{"command":"python3 train.py"}"#;
        let output = "epoch.pt:  60%|\u{2588}\u{2588}\u{2588}| 3.0G/5.0G [00:10<00:06, 52.4MB/s]";
        let progress = for_tool_call("bash", arguments, output).unwrap();
        assert_eq!(progress.percent, 60.0);
    }

    /// A bare percentage is still not evidence. Only the signature is.
    #[test]
    fn a_bare_percentage_still_needs_the_command_guard() {
        let arguments = r#"{"command":"python3 report.py"}"#;
        assert!(for_tool_call("bash", arguments, "coverage: 87%").is_none());
    }

    #[test]
    fn end_to_end_for_a_tool_call() {
        let arguments = r#"{"command":"wget -O /dev/null https://example.com/big.bin"}"#;
        let output = "     0K ....... 15%  139K 30s";
        let progress = for_tool_call("bash", arguments, output).unwrap();
        assert_eq!(progress.percent, 15.0);
    }

    /// Only `bash` runs downloads, and only its `command` is a shell command.
    #[test]
    fn other_tools_never_report_progress() {
        let arguments = r#"{"path":"notes.md","content":"done 50%"}"#;
        assert!(for_tool_call("write", arguments, "50%").is_none());
    }

    /// A percentage printed by something that is not a download gets no bar.
    #[test]
    fn a_non_download_command_gets_no_bar() {
        let arguments = r#"{"command":"grep -rn battery ./notes"}"#;
        assert!(for_tool_call("bash", arguments, "notes.md:3: battery at 80%").is_none());
    }

    #[test]
    fn malformed_arguments_are_not_a_download() {
        assert!(for_tool_call("bash", "not json", "50%").is_none());
        assert!(for_tool_call("bash", r#"{"no":"command"}"#, "50%").is_none());
    }

    #[test]
    fn fraction_is_clamped_and_labelled() {
        let progress = DownloadProgress {
            percent: 45.4,
            detail: Some("Receiving objects".into()),
        };
        assert!((progress.fraction() - 0.454).abs() < 1e-9);
        assert_eq!(progress.label(), "45% \u{b7} Receiving objects");

        let bare = DownloadProgress {
            percent: 7.0,
            detail: None,
        };
        assert_eq!(bare.label(), "7%");
    }

    /// The repaint guard: a change nobody can see must not rebuild the row.
    #[test]
    fn readings_that_round_alike_look_the_same() {
        let make = |percent, detail: Option<&str>| DownloadProgress {
            percent,
            detail: detail.map(str::to_string),
        };
        assert!(make(45.1, None).looks_same_as(&make(45.4, None)));
        assert!(!make(45.1, None).looks_same_as(&make(46.0, None)));
        assert!(!make(45.1, None).looks_same_as(&make(45.1, Some("x"))));
    }
}
