//! Read-only browser history connector for Firefox/LibreWolf and Chromium/Brave/Chrome profiles.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use crate::archive::ArchiveItem;
use crate::ingest::config::BrowserConfig;
use crate::ingest::discord::TempDirGuard;
use crate::markdown::format_date;

const CHROMIUM_EPOCH_OFFSET_US: i64 = 11_644_473_600_000_000;
const SENSITIVE_PARAMS: &[&str] = &[
    "token",
    "code",
    "key",
    "secret",
    "session",
    "auth",
    "password",
    "passwd",
    "pwd",
    "access_token",
];

/// Read recent visits from discovered or configured browser profile SQLite databases.
pub fn fetch(cfg: &BrowserConfig) -> anyhow::Result<Vec<ArchiveItem>> {
    if !cfg.enabled {
        return Ok(Vec::new());
    }
    let limit = if cfg.max_items == 0 { 100 } else { cfg.max_items };
    let mut items = Vec::new();

    for db_path in discover_firefox_dbs(&cfg.firefox_profiles) {
        if let Ok(found) = read_firefox(&db_path, limit) {
            items.extend(found);
        }
    }
    for db_path in discover_chromium_dbs(&cfg.chromium_profiles) {
        if let Ok(found) = read_chromium(&db_path, limit) {
            items.extend(found);
        }
    }
    Ok(items)
}

fn discover_firefox_dbs(configured: &[String]) -> Vec<PathBuf> {
    if !configured.is_empty() {
        return resolve_dbs(configured, "places.sqlite");
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let roots = [
        home.join(".mozilla/firefox"),
        home.join(".librewolf"),
        home.join(".var/app/org.mozilla.firefox/.mozilla/firefox"),
        home.join(".var/app/io.gitlab.librewolf-community/.librewolf"),
    ];
    scan_profile_roots(&roots, "places.sqlite")
}

fn discover_chromium_dbs(configured: &[String]) -> Vec<PathBuf> {
    if !configured.is_empty() {
        return resolve_dbs(configured, "History");
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let roots = [
        home.join(".config/BraveSoftware/Brave-Browser"),
        home.join(".var/app/com.brave.Browser/config/BraveSoftware/Brave-Browser"),
        home.join(".config/chromium"),
        home.join(".var/app/org.chromium.Chromium/config/chromium"),
        home.join(".config/google-chrome"),
    ];
    scan_profile_roots(&roots, "History")
}

fn resolve_dbs(configured: &[String], filename: &str) -> Vec<PathBuf> {
    configured
        .iter()
        .map(PathBuf::from)
        .filter_map(|p| {
            if p.is_file() {
                Some(p)
            } else {
                let candidate = p.join(filename);
                candidate.is_file().then_some(candidate)
            }
        })
        .collect()
}

fn scan_profile_roots(roots: &[PathBuf], filename: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path().join(filename);
            if p.is_file() {
                found.push(p);
            }
        }
    }
    found.sort();
    found
}

/// Copy a SQLite file and any `-wal`/`-shm` sidecars into a temp dir so live locks never fail.
pub(crate) fn copy_sqlite_snapshot(db_path: &Path) -> anyhow::Result<(TempDirGuard, PathBuf)> {
    let guard = TempDirGuard::create("goggins-sqlite")?;
    let name = db_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("copy.sqlite");
    let dst = guard.0.join(name);
    fs::copy(db_path, &dst)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", db_path.display()));
        if sidecar.is_file() {
            let _ = fs::copy(&sidecar, guard.0.join(format!("{name}{suffix}")));
        }
    }
    Ok((guard, dst))
}

fn read_firefox(db_path: &Path, limit: usize) -> anyhow::Result<Vec<ArchiveItem>> {
    let (_guard, copy) = copy_sqlite_snapshot(db_path)?;
    let conn = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = conn.prepare(
        "SELECT p.url, COALESCE(p.title, ''), v.visit_date
         FROM moz_places p
         JOIN moz_historyvisits v ON v.place_id = p.id
         WHERE v.visit_date IS NOT NULL
         ORDER BY v.visit_date DESC
         LIMIT ?1",
    )?;
    let mut by_day: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let rows = stmt.query_map([limit as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows.flatten() {
        let (url, title, visit_us) = row;
        let secs = visit_us.div_euclid(1_000_000);
        let day = format_date(secs.div_euclid(86_400));
        let clean_url = strip_sensitive_query(&url);
        let line = if title.trim().is_empty() {
            format!("- {clean_url}")
        } else {
            format!("- {} — {clean_url}", title.trim())
        };
        by_day.entry(day).or_default().push(line);
    }
    Ok(grouped_items("firefox", by_day))
}

fn read_chromium(db_path: &Path, limit: usize) -> anyhow::Result<Vec<ArchiveItem>> {
    let (_guard, copy) = copy_sqlite_snapshot(db_path)?;
    let conn = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = conn.prepare(
        "SELECT url, COALESCE(title, ''), last_visit_time
         FROM urls
         WHERE last_visit_time > 0
         ORDER BY last_visit_time DESC
         LIMIT ?1",
    )?;
    let mut by_day: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let rows = stmt.query_map([limit as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows.flatten() {
        let (url, title, win_us) = row;
        let unix_us = win_us - CHROMIUM_EPOCH_OFFSET_US;
        if unix_us <= 0 {
            continue;
        }
        let secs = unix_us.div_euclid(1_000_000);
        let day = format_date(secs.div_euclid(86_400));
        let clean_url = strip_sensitive_query(&url);
        let line = if title.trim().is_empty() {
            format!("- {clean_url}")
        } else {
            format!("- {} — {clean_url}", title.trim())
        };
        by_day.entry(day).or_default().push(line);
    }
    Ok(grouped_items("chromium", by_day))
}

fn grouped_items(browser: &str, by_day: BTreeMap<String, Vec<String>>) -> Vec<ArchiveItem> {
    by_day
        .into_iter()
        .map(|(day, lines)| ArchiveItem {
            source: "browser".into(),
            external_id: format!("{browser}-{day}"),
            date: day.clone(),
            sender: Some(browser.into()),
            recipients: Vec::new(),
            subject: format!("Browser history ({browser}, {day})"),
            thread: None,
            people: Vec::new(),
            tags: vec!["browser".into(), browser.into()],
            body: lines.join("\n"),
            attachments: Vec::new(),
        })
        .collect()
}

pub(crate) fn strip_sensitive_query(url: &str) -> String {
    let (without_frag, frag) = match url.split_once('#') {
        Some((u, f)) => (u, Some(f)),
        None => (url, None),
    };
    let Some((base, query)) = without_frag.split_once('?') else {
        return url.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
            !key.is_empty() && !SENSITIVE_PARAMS.contains(&key.as_str())
        })
        .collect();
    let mut out = if kept.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out
}
