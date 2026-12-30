//! Markdown parsing helpers (front matter, sections, wikilinks) and civil-date utilities.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Parsed YAML front matter fields used by search indexing and the knowledge graph.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FrontMatter {
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    pub people: Vec<String>,
    pub sender: Option<String>,
    pub domain: Option<String>,
    pub project: Option<String>,
    pub related: Vec<String>,
    pub body_start: usize,
}

/// A heading section extracted from a Markdown file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub line: usize,
    pub title: String,
    pub body: String,
}

/// Parse leading YAML front matter delimited by `---` lines.
pub fn parse_front_matter(lines: &[&str]) -> FrontMatter {
    let mut fm = FrontMatter::default();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return fm;
    }
    let Some(end_offset) = lines[1..]
        .iter()
        .position(|l| matches!(l.trim(), "---" | "..."))
    else {
        return fm;
    };

    enum Key {
        Tags,
        Aliases,
        People,
        Related,
    }

    let mut active: Option<Key> = None;

    for &raw in &lines[1..1 + end_offset] {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(item) = line
            .strip_prefix("- ")
            .or_else(|| (line == "-").then_some(""))
        {
            let val = clean_scalar(item);
            if !val.is_empty() {
                match active {
                    Some(Key::Tags) => fm.tags.push(val),
                    Some(Key::Aliases) => fm.aliases.push(val),
                    Some(Key::People) => fm.people.push(val),
                    Some(Key::Related) => fm.related.push(val),
                    None => {}
                }
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            active = None;
            match key {
                "tags" => {
                    active = parse_list_value(val, &mut fm.tags).then_some(Key::Tags);
                }
                "aliases" => {
                    active = parse_list_value(val, &mut fm.aliases).then_some(Key::Aliases);
                }
                "people" => {
                    active = parse_list_value(val, &mut fm.people).then_some(Key::People);
                }
                "related" => {
                    active = parse_list_value(val, &mut fm.related).then_some(Key::Related);
                }
                "sender" => {
                    let s = clean_scalar(val);
                    if !s.is_empty() {
                        fm.sender = Some(s);
                    }
                }
                "domain" => {
                    let s = clean_scalar(val);
                    if !s.is_empty() {
                        fm.domain = Some(s);
                    }
                }
                "project" => {
                    let s = clean_scalar(val);
                    if !s.is_empty() {
                        fm.project = Some(s);
                    }
                }
                _ => {}
            }
        }
    }

    fm.body_start = 1 + end_offset + 1;
    fm
}

/// Parse an inline YAML list or scalar value into `target`; returns `true` if block items may follow.
fn parse_list_value(val: &str, target: &mut Vec<String>) -> bool {
    if val.is_empty() {
        return true;
    }
    if let Some(inner) = val.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        for part in inner.split(',') {
            let item = clean_scalar(part);
            if !item.is_empty() {
                target.push(item);
            }
        }
    } else {
        let item = clean_scalar(val);
        if !item.is_empty() {
            target.push(item);
        }
    }
    false
}

pub fn clean_scalar(s: &str) -> String {
    let s = s.trim();
    s.strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .or_else(|| s.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
        .unwrap_or(s)
        .trim()
        .to_string()
}

pub fn parse_atx_heading(line: &str) -> Option<(usize, &str)> {
    let after_first = line.strip_prefix('#')?;
    let hashes = 1 + after_first.bytes().take_while(|&b| b == b'#').count();
    if hashes > 6 {
        return None;
    }
    let rest = &line[hashes..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let title = rest.trim();
    if title.is_empty() {
        None
    } else {
        Some((hashes, title))
    }
}

/// Update code-fence state for `line`; returns `true` if the line is inside or toggles a fence.
pub fn step_fence(line: &str, fence: &mut Option<char>) -> bool {
    let trimmed = line.trim_start();
    if let Some(f) = *fence {
        if trimmed.starts_with(f) && trimmed.chars().take_while(|&c| c == f).count() >= 3 {
            *fence = None;
        }
        return true;
    }
    if trimmed.starts_with("```") {
        *fence = Some('`');
        return true;
    }
    if trimmed.starts_with("~~~") {
        *fence = Some('~');
        return true;
    }
    false
}

/// Parse front matter and ATX heading sections from a Markdown file.
pub fn parse_sections(rel_path: &str, text: &str) -> (FrontMatter, Vec<Section>) {
    let lines: Vec<&str> = text.lines().collect();
    let fm = parse_front_matter(&lines);
    let body_start = fm.body_start;

    let fallback_title = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path)
        .to_string();

    let mut sections = Vec::new();
    let mut cur_line: Option<usize> = None;
    let mut cur_title: Option<String> = None;
    let mut cur_body = String::new();
    let mut fence: Option<char> = None;

    for (offset, &line) in lines[body_start..].iter().enumerate() {
        let line_no = body_start + offset + 1;
        let in_fence = step_fence(line, &mut fence);
        if !in_fence && let Some((_, heading)) = parse_atx_heading(line) {
            if cur_title.is_some() || !cur_body.trim().is_empty() {
                sections.push(Section {
                    line: cur_line.unwrap_or(body_start + 1),
                    title: cur_title.take().unwrap_or_else(|| fallback_title.clone()),
                    body: std::mem::take(&mut cur_body),
                });
            } else {
                cur_body.clear();
            }
            cur_line = Some(line_no);
            cur_title = Some(heading.to_string());
            continue;
        }

        if cur_line.is_none() && !line.trim().is_empty() {
            cur_line = Some(line_no);
        }
        if !cur_body.is_empty() {
            cur_body.push('\n');
        }
        cur_body.push_str(line);
    }

    if cur_title.is_some() || !cur_body.trim().is_empty() {
        sections.push(Section {
            line: cur_line.unwrap_or(body_start + 1),
            title: cur_title.unwrap_or_else(|| fallback_title.clone()),
            body: cur_body,
        });
    } else if sections.is_empty() && (!fm.tags.is_empty() || !fm.aliases.is_empty()) {
        sections.push(Section {
            line: 1,
            title: fallback_title,
            body: String::new(),
        });
    }

    (fm, sections)
}

/// Return the first level-1 ATX heading outside fenced code blocks.
pub fn first_h1(text: &str, body_start: usize) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = body_start.min(lines.len());
    let mut fence: Option<char> = None;
    for &line in &lines[start..] {
        if step_fence(line, &mut fence) {
            continue;
        }
        if let Some((1, title)) = parse_atx_heading(line) {
            return Some(title.to_string());
        }
    }
    None
}

/// Extract `[[target]]` and `[[target|label]]` links outside code fences and inline code spans.
pub fn extract_wikilinks(text: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut fence: Option<char> = None;
    for line in text.lines() {
        if step_fence(line, &mut fence) {
            continue;
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut in_code = false;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                in_code = !in_code;
                i += 1;
                continue;
            }
            if !in_code && i + 1 < bytes.len() && bytes[i] == b'[' && bytes[i + 1] == b'[' {
                let start = i + 2;
                if let Some(rel_end) = line[start..].find("]]") {
                    let inner = &line[start..start + rel_end];
                    let target = inner.split('|').next().unwrap_or("");
                    let target = target.split('#').next().unwrap_or("").trim();
                    let target = target.strip_suffix(".md").unwrap_or(target).trim();
                    if !target.is_empty() {
                        links.push(target.to_string());
                    }
                    i = start + rel_end + 2;
                    continue;
                }
            }
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    links
}

/// Current UTC day as days since Unix epoch (1970-01-01).
pub fn today_days() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    secs.div_euclid(86_400)
}

/// Convert a proleptic Gregorian date `(y, m, d)` to days since 1970-01-01.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> Option<i64> {
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let d = i64::from(d);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Convert days since 1970-01-01 back to `(year, month, day)`.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

/// Format days since epoch as `YYYY-MM-DD`.
pub fn format_date(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Strictly parse `YYYY-MM-DD` and validate that the calendar day exists.
pub fn parse_date(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    let days = days_from_civil(y, m, d)?;
    (civil_from_days(days) == (y, m, d)).then_some(days)
}

/// Parse the date from a `journal/YYYY-MM-DD.md` relative path.
pub fn journal_date_days(rel_path: &str) -> Option<i64> {
    let stem = rel_path.strip_prefix("journal/")?.strip_suffix(".md")?;
    parse_date(stem)
}
