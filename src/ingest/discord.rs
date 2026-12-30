//! Official Discord data export importer (`.zip` or extracted directory).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};
use serde::Deserialize;
use walkdir::WalkDir;

use crate::archive::ArchiveItem;
use crate::markdown::{format_date, parse_date, today_days};

/// RAII temporary directory removed on drop.
pub(crate) struct TempDirGuard(pub PathBuf);

impl TempDirGuard {
    pub(crate) fn create(prefix: &str) -> anyhow::Result<Self> {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        Ok(Self(dir))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Safely extract a `.zip` archive after rejecting absolute or `..` entries.
pub(crate) fn safe_unzip(zip_path: &Path) -> anyhow::Result<TempDirGuard> {
    let list_out = Command::new("unzip")
        .args(["-Z1"])
        .arg(zip_path)
        .output()
        .context("listing zip archive with unzip")?;
    if !list_out.status.success() {
        bail!(
            "unzip listing failed: {}",
            String::from_utf8_lossy(&list_out.stderr).trim()
        );
    }
    for entry in String::from_utf8_lossy(&list_out.stdout).lines() {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = Path::new(trimmed);
        if p.is_absolute()
            || p.components()
                .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
        {
            bail!("refusing unsafe zip entry path: {trimmed}");
        }
    }
    let tmp = TempDirGuard::create("goggins-zip")?;
    let out = Command::new("unzip")
        .args(["-q", "-o"])
        .arg(zip_path)
        .arg("-d")
        .arg(&tmp.0)
        .output()
        .context("extracting zip archive with unzip")?;
    if !out.status.success() {
        bail!(
            "unzip extraction failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(tmp)
}

/// Parse RFC-4180 CSV records with the given delimiter, supporting quoted multi-line fields.
pub(crate) fn parse_delimited(text: &str, delim: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut in_quotes = false;

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.is_empty() {
            in_quotes = true;
        } else if c == delim {
            row.push(std::mem::take(&mut field));
        } else if c == '\n' {
            row.push(std::mem::take(&mut field));
            if row.iter().any(|s| !s.is_empty()) {
                rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
        } else if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(std::mem::take(&mut field));
            if row.iter().any(|s| !s.is_empty()) {
                rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
        } else {
            field.push(c);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        if row.iter().any(|s| !s.is_empty()) {
            rows.push(row);
        }
    }
    rows
}

#[derive(Debug, Default, Deserialize)]
struct ChannelMeta {
    id: Option<String>,
    name: Option<String>,
    #[serde(default)]
    recipients: Vec<String>,
    guild: Option<GuildMeta>,
}

#[derive(Debug, Default, Deserialize)]
struct GuildMeta {
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JsonMessage {
    #[serde(alias = "Timestamp", alias = "timestamp")]
    timestamp: Option<String>,
    #[serde(alias = "Contents", alias = "contents", alias = "content")]
    contents: Option<String>,
    #[serde(alias = "Attachments", alias = "attachments")]
    attachments: Option<serde_json::Value>,
    #[serde(alias = "Author", alias = "author")]
    author: Option<serde_json::Value>,
}

/// Import an official Discord data export directory or `.zip` into daily per-channel archive items.
pub fn import_export(path: &Path) -> anyhow::Result<Vec<ArchiveItem>> {
    let is_zip = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    let _zip_guard = if is_zip {
        Some(safe_unzip(path)?)
    } else {
        None
    };
    let root = _zip_guard.as_ref().map_or(path, |g| g.0.as_path());
    let messages_root = find_messages_root(root);

    let index_map: HashMap<String, String> = {
        let idx_path = messages_root.join("index.json");
        if idx_path.is_file() {
            fs::read_to_string(&idx_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            HashMap::new()
        }
    };

    let mut channel_dirs: Vec<PathBuf> = Vec::new();
    for entry in WalkDir::new(&messages_root).max_depth(3).min_depth(0) {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if matches!(name.as_ref(), "messages.csv" | "messages.json")
            && let Some(parent) = entry.path().parent()
            && !channel_dirs.contains(&parent.to_path_buf())
        {
            channel_dirs.push(parent.to_path_buf());
        }
    }
    channel_dirs.sort();

    let mut items = Vec::new();
    for dir in channel_dirs {
        let meta = load_channel_meta(&dir);
        let fallback_id = dir
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.trim_start_matches('c').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "channel".into());
        let channel_id = meta
            .id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(fallback_id);

        let channel_label = build_channel_label(&channel_id, &meta, &index_map);
        let people: Vec<String> = meta
            .recipients
            .iter()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .collect();

        let json_path = dir.join("messages.json");
        let csv_path = dir.join("messages.csv");
        let msgs = if json_path.is_file() {
            parse_messages_json(&json_path)?
        } else if csv_path.is_file() {
            parse_messages_csv(&csv_path)?
        } else {
            continue;
        };

        let mut by_day: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (ts, author, text, att) in msgs {
            let day = normalize_day(&ts);
            let time = extract_time(&ts);
            let mut line = if let Some(a) = author.filter(|s| !s.is_empty()) {
                format!("[{time}] {a}: {text}")
            } else {
                format!("[{time}] {text}")
            };
            if let Some(a) = att.filter(|s| !s.trim().is_empty()) {
                line.push_str(&format!(" (attachment: {a})"));
            }
            by_day.entry(day).or_default().push(line);
        }

        for (day, lines) in by_day {
            items.push(ArchiveItem {
                source: "discord".into(),
                external_id: format!("{channel_id}-{day}"),
                date: day.clone(),
                sender: Some(channel_label.clone()),
                recipients: people.clone(),
                subject: format!("Discord: {channel_label} ({day})"),
                thread: Some(channel_id.clone()),
                people: people.clone(),
                tags: vec!["discord".into()],
                body: lines.join("\n"),
                attachments: Vec::new(),
            });
        }
    }
    Ok(items)
}

fn find_messages_root(root: &Path) -> PathBuf {
    let direct = root.join("messages");
    if direct.is_dir() {
        return direct;
    }
    for entry in WalkDir::new(root).max_depth(3).min_depth(1) {
        if let Ok(e) = entry
            && e.file_type().is_dir()
            && e.file_name().to_string_lossy().eq_ignore_ascii_case("messages")
        {
            return e.into_path();
        }
    }
    root.to_path_buf()
}

fn load_channel_meta(dir: &Path) -> ChannelMeta {
    let path = dir.join("channel.json");
    if !path.is_file() {
        return ChannelMeta::default();
    }
    fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn build_channel_label(
    channel_id: &str,
    meta: &ChannelMeta,
    index_map: &HashMap<String, String>,
) -> String {
    let base = meta
        .name
        .as_deref()
        .or_else(|| index_map.get(channel_id).map(String::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (
        meta.guild
            .as_ref()
            .and_then(|g| g.name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        base,
    ) {
        (Some(guild), Some(ch)) => format!("{guild} / {ch}"),
        (None, Some(ch)) => ch.to_string(),
        _ if !meta.recipients.is_empty() => meta.recipients.join(", "),
        _ => channel_id.to_string(),
    }
}

type MsgRow = (String, Option<String>, String, Option<String>);

fn parse_messages_json(path: &Path) -> anyhow::Result<Vec<MsgRow>> {
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let parsed: Vec<JsonMessage> =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    let mut out = Vec::with_capacity(parsed.len());
    for m in parsed {
        let ts = m.timestamp.unwrap_or_default();
        let body = m.contents.unwrap_or_default();
        let att = match m.attachments {
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => Some(s),
            Some(serde_json::Value::Array(arr)) if !arr.is_empty() => {
                let parts: Vec<String> = arr
                    .iter()
                    .filter_map(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .or_else(|| v.get("url").and_then(serde_json::Value::as_str).map(str::to_owned))
                            .or_else(|| {
                                v.get("filename")
                                    .and_then(serde_json::Value::as_str)
                                    .map(str::to_owned)
                            })
                    })
                    .collect();
                (!parts.is_empty()).then(|| parts.join(", "))
            }
            _ => None,
        };
        let author = match m.author {
            Some(serde_json::Value::String(s)) => Some(s),
            Some(serde_json::Value::Object(obj)) => obj
                .get("name")
                .or_else(|| obj.get("username"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            _ => None,
        };
        if !body.trim().is_empty() || att.is_some() {
            out.push((ts, author, body, att));
        }
    }
    Ok(out)
}

fn parse_messages_csv(path: &Path) -> anyhow::Result<Vec<MsgRow>> {
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let stripped = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let rows = parse_delimited(stripped, ',');
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let header: Vec<String> = rows[0]
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    let idx = |name: &str| header.iter().position(|h| h == name);
    let ts_i = idx("timestamp");
    let content_i = idx("contents").or_else(|| idx("content"));
    let att_i = idx("attachments");
    let author_i = idx("author");

    let mut out = Vec::new();
    for row in rows.into_iter().skip(1) {
        let get = |i: Option<usize>| i.and_then(|k| row.get(k)).map(|s| s.as_str()).unwrap_or("");
        let ts = get(ts_i).to_string();
        let body = get(content_i).to_string();
        let att_raw = get(att_i).trim();
        let att = (!att_raw.is_empty()).then(|| att_raw.to_string());
        let author_raw = get(author_i).trim();
        let author = (!author_raw.is_empty()).then(|| author_raw.to_string());
        if !body.trim().is_empty() || att.is_some() {
            out.push((ts, author, body, att));
        }
    }
    Ok(out)
}

fn normalize_day(ts: &str) -> String {
    let prefix = ts.trim().get(..10).unwrap_or("");
    if parse_date(prefix).is_some() {
        prefix.to_string()
    } else {
        format_date(today_days())
    }
}

fn extract_time(ts: &str) -> &str {
    let t = ts.trim();
    if t.len() >= 16 && (t.as_bytes()[10] == b' ' || t.as_bytes()[10] == b'T') {
        &t[11..16]
    } else {
        "00:00"
    }
}
