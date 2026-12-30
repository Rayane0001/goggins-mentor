//! Read-only source connectors writing immutable Markdown into `memory/archive/`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::bail;
use serde::Serialize;

use crate::archive::{self, ArchiveItem};
use crate::db::Db;
use crate::index;
use crate::memory;
use crate::paths::Paths;
use crate::voice::Voice;

pub mod audio;
pub mod bank;
pub mod browser;
pub mod calendar;
pub mod config;
pub mod discord;
pub mod gmail;
pub mod learn_app;
pub mod rss;
pub mod weather;
pub mod whatsapp;

#[derive(Debug, Default, Clone, Serialize)]
pub struct IngestSummary {
    pub new_items: usize,
    pub by_source: BTreeMap<String, usize>,
    pub errors: Vec<String>,
}

/// Run configured connectors (or just `only`), archive new items, commit, and re-index.
pub async fn run(
    p: &Paths,
    db: Arc<Mutex<Db>>,
    memory_lock: Arc<Mutex<()>>,
    only: Option<&str>,
) -> anyhow::Result<IngestSummary> {
    let cfg = config::load(p)?;
    let mut summary = IngestSummary::default();
    let mut collected: Vec<ArchiveItem> = Vec::new();
    let wants = |name: &str| only.is_none() || only == Some(name);

    if wants("gmail")
        && let Some(ref g) = cfg.gmail
    {
        let db_check = db.clone();
        let seen = |uid: &str| {
            db_check
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .has_ingested("gmail", uid)
                .unwrap_or(false)
        };
        match gmail::fetch(p, g, &seen).await {
            Ok(items) => collected.extend(items),
            Err(e) => summary.errors.push(format!("gmail: {e:#}")),
        }
    }
    if wants("calendar")
        && let Some(ref c) = cfg.calendar
    {
        match calendar::fetch(p, c).await {
            Ok(items) => collected.extend(items),
            Err(e) => summary.errors.push(format!("calendar: {e:#}")),
        }
    }
    if wants("rss")
        && let Some(ref r) = cfg.rss
    {
        match rss::fetch(r).await {
            Ok(items) => collected.extend(items),
            Err(e) => summary.errors.push(format!("rss: {e:#}")),
        }
    }
    if wants("weather")
        && let Some(ref w) = cfg.weather
    {
        match weather::fetch(w).await {
            Ok(items) => collected.extend(items),
            Err(e) => summary.errors.push(format!("weather: {e:#}")),
        }
    }
    if wants("bank")
        && let Some(ref b) = cfg.bank
    {
        match bank::fetch_inbox(p, b) {
            Ok(items) => collected.extend(items),
            Err(e) => summary.errors.push(format!("bank: {e:#}")),
        }
    }
    if wants("browser")
        && let Some(ref b) = cfg.browser
    {
        match browser::fetch(b) {
            Ok(items) => collected.extend(items),
            Err(e) => summary.errors.push(format!("browser: {e:#}")),
        }
    }
    if wants("learn-app")
        && let Some(ref l) = cfg.learn_app
    {
        match learn_app::fetch(l) {
            Ok(items) => collected.extend(items),
            Err(e) => summary.errors.push(format!("learn-app: {e:#}")),
        }
    }
    if wants("whatsapp")
        && let Some(ref wa) = cfg.whatsapp
    {
        match whatsapp::fetch(wa).await {
            Ok(items) => collected.extend(items),
            Err(e) => summary.errors.push(format!("whatsapp: {e:#}")),
        }
    }

    if collected.is_empty() {
        return Ok(summary);
    }

    store_items(p, db, memory_lock, collected, summary).await
}

/// Import a single local export or audio file (`discord`, `whatsapp`, `bank`, `meeting`, `voice-note`).
pub async fn ingest_file(
    p: &Paths,
    db: Arc<Mutex<Db>>,
    memory_lock: Arc<Mutex<()>>,
    voice: &Voice,
    kind: &str,
    path: &Path,
    title: Option<&str>,
) -> anyhow::Result<IngestSummary> {
    let summary = IngestSummary::default();
    let collected = match kind.trim().to_ascii_lowercase().as_str() {
        "discord" => {
            let owned = path.to_path_buf();
            tokio::task::spawn_blocking(move || discord::import_export(&owned))
                .await
                .map_err(anyhow::Error::from)??
        }
        "whatsapp" => {
            let owned = path.to_path_buf();
            tokio::task::spawn_blocking(move || whatsapp::import_export(&owned))
                .await
                .map_err(anyhow::Error::from)??
        }
        "bank" => {
            let owned = path.to_path_buf();
            tokio::task::spawn_blocking(move || bank::import_file(&owned))
                .await
                .map_err(anyhow::Error::from)??
        }
        "meeting" | "meetings" | "voice-note" | "voice_note" | "voice-notes" => {
            vec![audio::transcribe_file(voice, &p.voice, path, kind, title).await?]
        }
        other => bail!("unknown ingest-file kind: {other}"),
    };
    if collected.is_empty() {
        return Ok(summary);
    }
    store_items(p, db, memory_lock, collected, summary).await
}

async fn store_items(
    p: &Paths,
    db: Arc<Mutex<Db>>,
    memory_lock: Arc<Mutex<()>>,
    collected: Vec<ArchiveItem>,
    mut summary: IngestSummary,
) -> anyhow::Result<IngestSummary> {
    let p_clone = p.clone();
    tokio::task::spawn_blocking(move || -> anyhow::Result<IngestSummary> {
        let _mem = memory_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let db_guard = db.lock().unwrap_or_else(PoisonError::into_inner);
        for item in &collected {
            if let Some(_rel) = archive::store(&p_clone, &db_guard, item)? {
                summary.new_items += 1;
                *summary.by_source.entry(item.source.clone()).or_default() += 1;
            }
        }
        drop(db_guard);
        if summary.new_items > 0 {
            let msg = format!("ingest: {} new items", summary.new_items);
            memory::commit(&p_clone, &msg)?;
            index::update(&p_clone)?;
        }
        Ok(summary)
    })
    .await
    .map_err(anyhow::Error::from)?
}
