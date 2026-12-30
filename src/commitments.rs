//! Commitments ledger parser and observed accountability statistics.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::Context;
use regex::Regex;
use serde::Serialize;

use crate::markdown::{self, format_date, parse_date, step_fence};

/// Status of a parsed commitment line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Open,
    Kept,
    Missed,
}

/// One commitment parsed from `commitments.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Commitment {
    pub line: usize,
    pub status: Status,
    pub created: Option<i64>,
    pub due: Option<i64>,
    pub closed: Option<i64>,
    pub text: String,
}

/// Observed accountability statistics computed from `commitments.md` and `journal/`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountabilityStats {
    pub total: usize,
    pub open: usize,
    pub kept: usize,
    pub missed: usize,
    pub overdue: usize,
    pub overdue_items: Vec<Commitment>,
    pub due_within_7d: Vec<Commitment>,
    pub recent_kept: Vec<Commitment>,
    pub recent_missed: Vec<Commitment>,
    pub completion_rate: Option<f64>,
    pub rate_30d: Option<f64>,
    pub journal_days_7d: usize,
    pub journal_days_30d: usize,
    pub journal_streak: usize,
}

static CHECKBOX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[-*]\s+\[([ xX~-])\]\s+(.*)$").expect("checkbox regex"));
static MILESTONE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*[-*]\s+\*\*(?:[Bb]y\s+)?(\d{4}-\d{2}-\d{2})[^*]*\*\*:\s*(.+)$")
        .expect("milestone regex")
});
static INLINE_DUE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:due\s*:|by)\s+(\d{4}-\d{2}-\d{2})\b").expect("inline due regex")
});

/// Parse commitments from Markdown content.
pub fn parse(content: &str) -> Vec<Commitment> {
    let mut items = Vec::new();
    let mut fence: Option<char> = None;
    for (idx, line) in content.lines().enumerate() {
        if step_fence(line, &mut fence) {
            continue;
        }
        let line_no = idx + 1;
        if let Some(caps) = CHECKBOX_RE.captures(line) {
            let status = match &caps[1] {
                "x" | "X" => Status::Kept,
                "~" | "-" => Status::Missed,
                _ => Status::Open,
            };
            items.push(parse_checkbox_body(line_no, status, &caps[2]));
        } else if let Some(caps) = MILESTONE_RE.captures(line) {
            let due = parse_date(&caps[1]);
            let text = caps[2].trim().to_string();
            if due.is_some() && !text.is_empty() {
                items.push(Commitment {
                    line: line_no,
                    status: Status::Open,
                    created: None,
                    due,
                    closed: None,
                    text,
                });
            }
        }
    }
    items
}

static DONE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*\|\s*done\s*:\s*\d{4}-\d{2}-\d{2}").expect("done regex"));

/// `content` with the commitment at `line` marked kept on `today`, or open again.
/// `None` when that line no longer holds `text`, or holds a missed commitment.
pub fn set_kept(content: &str, line: usize, text: &str, kept: bool, today: i64) -> Option<String> {
    let item = parse(content)
        .into_iter()
        .find(|c| c.line == line && c.text == text && c.status != Status::Missed)?;
    // A replayed request finds its work already done.
    if (item.status == Status::Kept) == kept {
        return Some(content.to_owned());
    }
    let mut out = String::with_capacity(content.len() + 40);
    for (i, raw) in content.split_inclusive('\n').enumerate() {
        if i + 1 != line {
            out.push_str(raw);
            continue;
        }
        let bare = raw.trim_end();
        let checkbox = CHECKBOX_RE.captures(bare);
        // A milestone bullet becomes a checkbox that keeps its whole text.
        let body = checkbox
            .as_ref()
            .map_or_else(|| bare.trim_start()[1..].trim_start(), |c| c.get(2).map_or("", |m| m.as_str()));
        let indent = &bare[..bare.len() - bare.trim_start().len()];
        let bullet = &bare.trim_start()[..1];
        if kept {
            out.push_str(&format!("{indent}{bullet} [x] {body}"));
            // Outside a `|` field, a due date is only read from a line that has no fields.
            if let Some(due) = item.due.filter(|_| !body.contains('|') || checkbox.is_none()) {
                out.push_str(&format!(" | due: {}", format_date(due)));
            }
            out.push_str(&format!(" | done: {}", format_date(today)));
        } else {
            out.push_str(&format!("{indent}{bullet} [ ] {}", DONE_RE.replace_all(body, "")));
        }
        out.push_str(&raw[bare.len()..]);
    }
    Some(out)
}

fn parse_checkbox_body(line: usize, status: Status, body: &str) -> Commitment {
    let mut created = None;
    let mut due = None;
    let mut closed = None;
    let mut text_parts = Vec::new();
    let has_pipe = body.contains('|');

    if has_pipe {
        for (i, raw) in body.split('|').enumerate() {
            let seg = raw.trim();
            if seg.is_empty() {
                continue;
            }
            if i == 0 && let Some(d) = parse_date(seg) {
                created = Some(d);
                continue;
            }
            if let Some((key, val)) = seg.split_once(':') {
                let k = key.trim().to_ascii_lowercase();
                let v = val.trim();
                if let Some(d) = parse_date(v) {
                    match k.as_str() {
                        "due" => {
                            due = Some(d);
                            continue;
                        }
                        "done" | "missed" => {
                            closed = Some(d);
                            continue;
                        }
                        "created" => {
                            created = Some(d);
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            text_parts.push(seg.to_string());
        }
    } else {
        if let Some(caps) = INLINE_DUE_RE.captures(body) {
            due = parse_date(&caps[1]);
        }
        text_parts.push(body.trim().to_string());
    }

    Commitment {
        line,
        status,
        created,
        due,
        closed,
        text: text_parts.join(" | "),
    }
}

/// Compute accountability statistics for `today` (pure; never reads the clock).
pub fn compute(commitments: &[Commitment], journal_days: &[i64], today: i64) -> AccountabilityStats {
    let mut open = 0usize;
    let mut kept = 0usize;
    let mut missed = 0usize;
    let mut kept_30d = 0usize;
    let mut missed_30d = 0usize;
    let mut overdue_items = Vec::new();
    let mut due_within_7d = Vec::new();
    let mut recent_kept = Vec::new();
    let mut recent_missed = Vec::new();

    for c in commitments {
        let ref_day = c.closed.or(c.due).or(c.created);
        let in_30d = ref_day.is_some_and(|d| d >= today - 30 && d <= today);
        match c.status {
            Status::Open => {
                open += 1;
                if let Some(d) = c.due {
                    if d < today {
                        overdue_items.push(c.clone());
                    } else if d <= today + 7 {
                        due_within_7d.push(c.clone());
                    }
                }
            }
            Status::Kept => {
                kept += 1;
                if in_30d {
                    kept_30d += 1;
                }
                recent_kept.push(c.clone());
            }
            Status::Missed => {
                missed += 1;
                if in_30d {
                    missed_30d += 1;
                }
                recent_missed.push(c.clone());
            }
        }
    }

    overdue_items.sort_by_key(|c| (c.due.unwrap_or(i64::MAX), c.line));
    due_within_7d.sort_by_key(|c| (c.due.unwrap_or(i64::MAX), c.line));
    let desc_key = |c: &Commitment| std::cmp::Reverse((c.closed.or(c.due).or(c.created).unwrap_or(0), c.line));
    recent_kept.sort_by_key(desc_key);
    recent_missed.sort_by_key(desc_key);
    recent_kept.truncate(10);
    recent_missed.truncate(10);

    let rate = |k: usize, m: usize| {
        let denom = k + m;
        (denom > 0).then(|| k as f64 / denom as f64)
    };

    let unique_days: HashSet<i64> = journal_days.iter().copied().collect();
    let journal_days_7d = unique_days
        .iter()
        .filter(|&&d| d >= today - 6 && d <= today)
        .count();
    let journal_days_30d = unique_days
        .iter()
        .filter(|&&d| d >= today - 29 && d <= today)
        .count();
    let mut streak_day = if unique_days.contains(&today) {
        today
    } else {
        today - 1
    };
    let mut journal_streak = 0usize;
    while unique_days.contains(&streak_day) {
        journal_streak += 1;
        streak_day -= 1;
    }

    AccountabilityStats {
        total: commitments.len(),
        open,
        kept,
        missed,
        overdue: overdue_items.len(),
        overdue_items,
        due_within_7d,
        recent_kept,
        recent_missed,
        completion_rate: rate(kept, missed),
        rate_30d: rate(kept_30d, missed_30d),
        journal_days_7d,
        journal_days_30d,
        journal_streak,
    }
}

/// Read `commitments.md` and `journal/*.md` under `memory_root` and compute stats for `today`.
pub fn stats_for_memory(memory_root: &Path, today: i64) -> anyhow::Result<AccountabilityStats> {
    let commitments_path = memory_root.join("commitments.md");
    let content = if commitments_path.is_file() {
        fs::read_to_string(&commitments_path)
            .with_context(|| format!("reading {}", commitments_path.display()))?
    } else {
        String::new()
    };
    let items = parse(&content);
    let journal_days = collect_journal_days(memory_root);
    Ok(compute(&items, &journal_days, today))
}

/// Collect valid civil days from `journal/YYYY-MM-DD.md` filenames under `memory_root`.
pub fn collect_journal_days(memory_root: &Path) -> Vec<i64> {
    let dir = memory_root.join("journal");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut days = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let rel = format!("journal/{}", name.to_string_lossy());
        if let Some(d) = markdown::journal_date_days(&rel) {
            days.push(d);
        }
    }
    days
}

/// Format accountability statistics as terse plain text.
pub fn format_stats(stats: &AccountabilityStats, today: i64) -> String {
    let fmt_rate = |r: Option<f64>| match r {
        Some(v) => format!("{:.0}%", v * 100.0),
        None => "n/a".into(),
    };
    let mut out = Vec::new();
    out.push(format!("Accountability ({})", format_date(today)));
    out.push(format!(
        "Commitments: {} total | {} open ({} overdue) | {} kept | {} missed | rate {} (30d {})",
        stats.total,
        stats.open,
        stats.overdue,
        stats.kept,
        stats.missed,
        fmt_rate(stats.completion_rate),
        fmt_rate(stats.rate_30d),
    ));
    out.push(format!(
        "Journal: {}/7 days | {}/30 days | streak {}d",
        stats.journal_days_7d, stats.journal_days_30d, stats.journal_streak
    ));
    push_list(&mut out, "Overdue", &stats.overdue_items, |c| {
        c.due.map(format_date)
    });
    push_list(&mut out, "Due within 7 days", &stats.due_within_7d, |c| {
        c.due.map(format_date)
    });
    push_list(&mut out, "Recent kept", &stats.recent_kept, |c| {
        c.closed.or(c.due).map(format_date)
    });
    push_list(&mut out, "Recent missed", &stats.recent_missed, |c| {
        c.closed.or(c.due).map(format_date)
    });
    out.join("\n")
}

fn push_list(
    out: &mut Vec<String>,
    heading: &str,
    items: &[Commitment],
    date: impl Fn(&Commitment) -> Option<String>,
) {
    if items.is_empty() {
        return;
    }
    out.push(format!("{heading}:"));
    for c in items {
        let tag = date(c).map_or_else(String::new, |d| format!("[{d}] "));
        out.push(format!("- {tag}{} (commitments.md:{})", c.text, c.line));
    }
}
