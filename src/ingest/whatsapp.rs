//! WhatsApp local export importer (`.txt`/`.zip`) and explicitly gated optional bridge client.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, bail};
use regex::Regex;
use serde::Deserialize;
use walkdir::WalkDir;

use crate::archive::ArchiveItem;
use crate::ingest::config::WhatsAppConfig;
use crate::ingest::discord::safe_unzip;
use crate::markdown::{days_from_civil, format_date, parse_date, today_days};

static BRACKET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[(\d{1,2}/\d{1,2}/\d{2,4}),\s+(\d{1,2}:\d{2}(?::\d{2})?(?:\s*[APap][Mm])?)\]\s+([^:]+):\s*(.*)$")
        .expect("valid bracket whatsapp regex")
});

static DASH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d{1,2}/\d{1,2}/\d{2,4}),\s+(\d{1,2}:\d{2}(?::\d{2})?(?:\s*[APap][Mm])?)\s+-\s+([^:]+):\s*(.*)$")
        .expect("valid dash whatsapp regex")
});

/// Import a local WhatsApp chat export (`.txt` or `.zip`).
pub fn import_export(path: &Path) -> anyhow::Result<Vec<ArchiveItem>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "zip" {
        let guard = safe_unzip(path)?;
        let mut items = Vec::new();
        for entry in WalkDir::new(&guard.0) {
            let entry = entry?;
            if entry.file_type().is_file()
                && entry
                    .path()
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("txt"))
            {
                items.extend(import_txt(entry.path())?);
            }
        }
        return Ok(items);
    }
    import_txt(path)
}

#[derive(Debug, Deserialize)]
struct BridgeMsg {
    id: String,
    #[serde(default)]
    date: String,
    #[serde(default)]
    chat: String,
    sender: Option<String>,
    #[serde(default)]
    body: String,
}

/// Run WhatsApp ingestion from `export_dir` and/or an explicitly accepted unofficial bridge URL.
pub async fn fetch(cfg: &WhatsAppConfig) -> anyhow::Result<Vec<ArchiveItem>> {
    if !cfg.enabled {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    if let Some(dir_s) = cfg.export_dir.as_deref().filter(|s| !s.trim().is_empty()) {
        let dir = Path::new(dir_s);
        if dir.is_dir() {
            let mut entries: Vec<_> = fs::read_dir(dir)?
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "txt" | "zip"))
                })
                .collect();
            entries.sort();
            for p in entries {
                items.extend(import_export(&p)?);
            }
        }
    }

    if let Some(url) = cfg.bridge_url.as_deref().filter(|s| !s.trim().is_empty()) {
        if !cfg.bridge_accepted {
            bail!(
                "WhatsApp unofficial bridge carries account ban risk; set `bridge_accepted = true` under [whatsapp] in sources.toml to enable it"
            );
        }
        let endpoint = format!("{}/messages", url.trim_end_matches('/'));
        let resp = reqwest::get(&endpoint)
            .await
            .with_context(|| format!("fetching WhatsApp bridge {endpoint}"))?
            .error_for_status()
            .with_context(|| format!("WhatsApp bridge error from {endpoint}"))?;
        let msgs: Vec<BridgeMsg> = resp.json().await.context("decoding WhatsApp bridge JSON")?;
        for m in msgs {
            let people = m.sender.clone().into_iter().filter(|s| !s.is_empty()).collect();
            let date = if parse_date(m.date.get(..10).unwrap_or("")).is_some() {
                m.date[..10].to_string()
            } else {
                format_date(today_days())
            };
            items.push(ArchiveItem {
                source: "whatsapp".into(),
                external_id: format!("bridge-{}", m.id),
                date,
                sender: m.sender,
                recipients: Vec::new(),
                subject: if m.chat.trim().is_empty() {
                    format!("WhatsApp {}", m.id)
                } else {
                    format!("WhatsApp: {}", m.chat.trim())
                },
                thread: (!m.chat.trim().is_empty()).then(|| m.chat.trim().to_string()),
                people,
                tags: vec!["whatsapp".into()],
                body: m.body,
                attachments: Vec::new(),
            });
        }
    }

    Ok(items)
}

fn import_txt(path: &Path) -> anyhow::Result<Vec<ArchiveItem>> {
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let chat_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("chat")
        .trim()
        .to_string();
    let chat_slug: String = chat_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string();

    let mut by_day: BTreeMap<String, (BTreeSet<String>, Vec<String>)> = BTreeMap::new();
    let mut current_day: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.strip_prefix('\u{feff}').unwrap_or(line);
        let caps = BRACKET_RE.captures(trimmed).or_else(|| DASH_RE.captures(trimmed));
        if let Some(c) = caps {
            let date_raw = c.get(1).map(|m| m.as_str()).unwrap_or("");
            let time = c.get(2).map(|m| m.as_str()).unwrap_or("00:00");
            let sender = c.get(3).map(|m| m.as_str().trim()).unwrap_or("");
            let msg = c.get(4).map(|m| m.as_str()).unwrap_or("");
            let day = parse_wa_date(date_raw).unwrap_or_else(|| format_date(today_days()));
            let entry = by_day.entry(day.clone()).or_default();
            if !sender.is_empty() {
                entry.0.insert(sender.to_string());
            }
            entry.1.push(format!("[{time}] {sender}: {msg}"));
            current_day = Some(day);
        } else if let Some(ref day) = current_day
            && let Some(entry) = by_day.get_mut(day)
            && let Some(last) = entry.1.last_mut()
        {
            last.push('\n');
            last.push_str(trimmed);
        }
    }

    Ok(by_day
        .into_iter()
        .map(|(day, (senders, lines))| ArchiveItem {
            source: "whatsapp".into(),
            external_id: format!("{chat_slug}-{day}"),
            date: day.clone(),
            sender: Some(chat_name.clone()),
            recipients: Vec::new(),
            subject: format!("WhatsApp: {chat_name} ({day})"),
            thread: Some(chat_name.clone()),
            people: senders.into_iter().collect(),
            tags: vec!["whatsapp".into()],
            body: lines.join("\n"),
            attachments: Vec::new(),
        })
        .collect())
}

fn parse_wa_date(raw: &str) -> Option<String> {
    let parts: Vec<&str> = raw.split('/').collect();
    if parts.len() != 3 {
        return None;
    }
    let a: u32 = parts[0].parse().ok()?;
    let b: u32 = parts[1].parse().ok()?;
    let mut y: i64 = parts[2].parse().ok()?;
    if y < 100 {
        y += 2000;
    }
    // Prefer DD/MM when day > 12 or when 4-digit year; fallback to MM/DD when second > 12.
    let (d, m) = if b > 12 {
        (b, a)
    } else if a > 12 || parts[2].len() == 4 {
        (a, b)
    } else {
        (b, a)
    };
    let days = days_from_civil(y, m, d)?;
    Some(format_date(days))
}
