//! Read-only archive storage under `memory/archive/<source>/YYYY/MM/`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Context;
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::markdown::{format_date, parse_date, today_days};
use crate::paths::Paths;
use crate::untrusted;

/// One ingested external record to archive immutably as Markdown.
#[derive(Debug, Clone)]
pub struct ArchiveItem {
    pub source: String,
    pub external_id: String,
    pub date: String,
    pub sender: Option<String>,
    pub recipients: Vec<String>,
    pub subject: String,
    pub thread: Option<String>,
    pub people: Vec<String>,
    pub tags: Vec<String>,
    pub body: String,
    pub attachments: Vec<(String, Vec<u8>)>,
}

/// Store `item` under `memory/archive/<source>/YYYY/MM/` if not already ingested.
/// Returns `Ok(Some(rel_path))` when newly written, `Ok(None)` when deduplicated.
pub fn store(p: &Paths, db: &Db, item: &ArchiveItem) -> anyhow::Result<Option<String>> {
    let source = safe_segment(&item.source);
    anyhow::ensure!(!source.is_empty(), "empty archive source");
    if db.has_ingested(&source, &item.external_id)? {
        return Ok(None);
    }

    let date = normalize_date(&item.date);
    let year = &date[0..4];
    let month = &date[5..7];
    let dir = p.memory.join("archive").join(&source).join(year).join(month);
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;

    let hash = short_sha8(&format!("{source}:{}", item.external_id));
    let slug = slugify(&item.subject, 48);
    let stem = if slug.is_empty() {
        format!("{date}-{hash}")
    } else {
        format!("{date}-{slug}-{hash}")
    };
    let rel_path = format!("archive/{source}/{year}/{month}/{stem}.md");
    let full_path = p.memory.join(&rel_path);

    let mut attachment_rels = Vec::new();
    if !item.attachments.is_empty() {
        let att_dir = dir.join(format!("{stem}_attachments"));
        fs::create_dir_all(&att_dir).with_context(|| format!("creating {}", att_dir.display()))?;
        for (name, bytes) in &item.attachments {
            let safe_name = safe_filename(name);
            let att_path = att_dir.join(&safe_name);
            if !att_path.exists() {
                fs::write(&att_path, bytes)
                    .with_context(|| format!("writing {}", att_path.display()))?;
            }
            attachment_rels.push(format!("{stem}_attachments/{safe_name}"));
        }
    }

    let subject_clean = single_line(&untrusted::strip_invisible(&item.subject));
    let sender_clean = item
        .sender
        .as_deref()
        .map(|s| single_line(&untrusted::strip_invisible(s)))
        .filter(|s| !s.is_empty());

    if !full_path.exists() {
        let content = render_markdown(item, &date, &subject_clean, sender_clean.as_deref(), &attachment_rels);
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&full_path)
            .with_context(|| format!("creating {}", full_path.display()))?;
        f.write_all(content.as_bytes())
            .with_context(|| format!("writing {}", full_path.display()))?;
    }

    let inserted = db.record_ingested(
        &source,
        &item.external_id,
        &rel_path,
        &subject_clean,
        sender_clean.as_deref().unwrap_or(""),
        &date,
    )?;
    Ok(inserted.then_some(rel_path))
}

fn render_markdown(
    item: &ArchiveItem,
    date: &str,
    subject: &str,
    sender: Option<&str>,
    attachments: &[String],
) -> String {
    let mut fm = vec![
        "---".to_string(),
        format!("source: {}", yaml_quote(&item.source)),
        format!("id: {}", yaml_quote(&item.external_id)),
        format!("date: {}", yaml_quote(date)),
    ];
    if let Some(s) = sender {
        fm.push(format!("sender: {}", yaml_quote(s)));
    }
    if !item.recipients.is_empty() {
        fm.push(format!("recipients: {}", yaml_list(&item.recipients)));
    }
    fm.push(format!("subject: {}", yaml_quote(subject)));
    if let Some(th) = item.thread.as_deref().filter(|t| !t.trim().is_empty()) {
        fm.push(format!("thread: {}", yaml_quote(&single_line(&untrusted::strip_invisible(th)))));
    }
    if !item.people.is_empty() {
        fm.push(format!("people: {}", yaml_list(&item.people)));
    }
    if !item.tags.is_empty() {
        fm.push(format!("tags: {}", yaml_list(&item.tags)));
    }
    if !attachments.is_empty() {
        fm.push(format!("attachments: {}", yaml_list(attachments)));
    }
    fm.push("---".to_string());
    let wrapped = untrusted::wrap(&item.body);
    let title = if subject.is_empty() { &item.external_id } else { subject };
    format!("{}\n# {title}\n\n{wrapped}\n", fm.join("\n"))
}

fn yaml_quote(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn yaml_list(items: &[String]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|s| single_line(&untrusted::strip_invisible(s)))
        .filter(|s| !s.is_empty())
        .map(|s| yaml_quote(&s))
        .collect();
    format!("[{}]", parts.join(", "))
}

fn single_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_date(raw: &str) -> String {
    let prefix = raw.trim().get(..10).unwrap_or("");
    if parse_date(prefix).is_some() {
        prefix.to_string()
    } else {
        format_date(today_days())
    }
}

fn short_sha8(s: &str) -> String {
    let d = Sha256::digest(s.as_bytes());
    format!("{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3])
}

fn safe_segment(s: &str) -> String {
    s.trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

fn slugify(s: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in s.chars() {
        if out.len() >= max_len {
            break;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn safe_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("attachment");
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let cleaned = cleaned.trim_matches('.');
    if cleaned.is_empty() {
        "attachment".into()
    } else {
        cleaned.to_string()
    }
}

/// Remove the temporary path safely, ignoring `NotFound`.
pub fn remove_dir_quiet(path: &PathBuf) {
    let _ = fs::remove_dir_all(path);
}
