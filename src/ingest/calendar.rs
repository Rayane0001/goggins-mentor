//! Read-only Google Calendar / ICS feed connector.

use std::fs;
use std::path::Path;

use anyhow::Context;
use walkdir::WalkDir;

use crate::archive::ArchiveItem;
use crate::creds;
use crate::ingest::config::CalendarConfig;
use crate::markdown::{days_from_civil, format_date, parse_date, today_days};
use crate::paths::Paths;

/// Fetch all configured ICS feeds and return archive items for each `VEVENT`.
pub async fn fetch(p: &Paths, cfg: &CalendarConfig) -> anyhow::Result<Vec<ArchiveItem>> {
    let mut urls = cfg.ics_urls.clone();
    if let Ok(cred_url) = creds::get(p, "gcal-ics-url") {
        let trimmed = cred_url.trim();
        if !trimmed.is_empty() {
            urls.push(trimmed.to_string());
        }
    }
    if urls.is_empty() {
        return Ok(Vec::new());
    }
    let client = reqwest::Client::new();
    let mut items = Vec::new();
    for url in urls {
        let body = client
            .get(&url)
            .send()
            .await
            .with_context(|| format!("fetching calendar {url}"))?
            .error_for_status()
            .with_context(|| format!("calendar HTTP status for {url}"))?
            .text()
            .await?;
        items.extend(parse_ics(&body));
    }
    Ok(items)
}

/// Parse unfolded RFC 5545 `VEVENT` entries into `ArchiveItem`s.
pub fn parse_ics(raw: &str) -> Vec<ArchiveItem> {
    let unfolded = unfold_ics(raw);
    let mut items = Vec::new();
    let mut in_event = false;
    let mut uid = String::new();
    let mut summary = String::new();
    let mut dtstart = String::new();
    let mut dtend = String::new();
    let mut location = String::new();
    let mut desc = String::new();
    let mut organizer = None;
    let mut people = Vec::new();

    for line in unfolded.lines() {
        let line = line.trim();
        if line == "BEGIN:VEVENT" {
            in_event = true;
            uid.clear();
            summary.clear();
            dtstart.clear();
            dtend.clear();
            location.clear();
            desc.clear();
            organizer = None;
            people.clear();
            continue;
        }
        if line == "END:VEVENT" && in_event {
            in_event = false;
            let date = parse_ics_date(&dtstart).unwrap_or_else(|| format_date(today_days()));
            let ext_id = if uid.is_empty() {
                format!("{date}-{summary}")
            } else {
                uid.clone()
            };
            let mut body_parts = vec![format!("Start: {dtstart}")];
            if !dtend.is_empty() {
                body_parts.push(format!("End: {dtend}"));
            }
            if !location.is_empty() {
                body_parts.push(format!("Location: {location}"));
            }
            if !desc.is_empty() {
                body_parts.push(desc.replace("\\n", "\n").replace("\\,", ","));
            }
            items.push(ArchiveItem {
                source: "calendar".into(),
                external_id: ext_id,
                date,
                sender: organizer.clone(),
                recipients: Vec::new(),
                subject: if summary.is_empty() {
                    "Untitled event".into()
                } else {
                    summary.replace("\\,", ",")
                },
                thread: None,
                people: people.clone(),
                tags: vec!["calendar".into()],
                body: body_parts.join("\n"),
                attachments: Vec::new(),
            });
            continue;
        }
        if !in_event {
            continue;
        }
        let Some((key_full, val)) = line.split_once(':') else {
            continue;
        };
        let key = key_full.split(';').next().unwrap_or("");
        match key {
            "UID" => uid = val.to_string(),
            "SUMMARY" => summary = val.to_string(),
            "DTSTART" => dtstart = val.to_string(),
            "DTEND" => dtend = val.to_string(),
            "LOCATION" => location = val.to_string(),
            "DESCRIPTION" => desc = val.to_string(),
            "ORGANIZER" => {
                let p = val.strip_prefix("mailto:").unwrap_or(val).to_string();
                organizer = Some(p.clone());
                people.push(p);
            }
            "ATTENDEE" => {
                people.push(val.strip_prefix("mailto:").unwrap_or(val).to_string());
            }
            _ => {}
        }
    }
    items
}

/// List archived calendar events occurring within `[today, today + days]`.
pub fn upcoming_events(memory_root: &Path, today: i64, days: i64) -> Vec<String> {
    let dir = memory_root.join("archive/calendar");
    if !dir.is_dir() {
        return Vec::new();
    }
    let end = today + days;
    let mut events = Vec::new();
    for entry in WalkDir::new(dir).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file()
            || entry.path().extension().and_then(|e| e.to_str()) != Some("md")
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let mut date = None;
        let mut subject = None;
        for line in text.lines().take(20) {
            if let Some(v) = line.strip_prefix("date:") {
                date = Some(v.trim().trim_matches('"').to_string());
            } else if let Some(v) = line.strip_prefix("subject:") {
                subject = Some(v.trim().trim_matches('"').to_string());
            }
        }
        if let (Some(d_str), Some(subj)) = (date, subject)
            && let Some(d) = parse_date(&d_str)
            && d >= today
            && d <= end
        {
            events.push((d, format!("- [{d_str}] {subj}")));
        }
    }
    events.sort_by_key(|(d, s)| (*d, s.clone()));
    events.into_iter().map(|(_, s)| s).collect()
}

fn unfold_ics(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.replace("\r\n", "\n").split('\n') {
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            out.push_str(rest);
        } else {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(line);
        }
    }
    out
}

fn parse_ics_date(val: &str) -> Option<String> {
    let digits: String = val.chars().take(8).collect();
    if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y: i64 = digits[0..4].parse().ok()?;
    let m: u32 = digits[4..6].parse().ok()?;
    let d: u32 = digits[6..8].parse().ok()?;
    days_from_civil(y, m, d)?;
    Some(format!("{y:04}-{m:02}-{d:02}"))
}
