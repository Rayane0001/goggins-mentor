use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use rusqlite::{Connection, OpenFlags, params};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::graph;
use crate::markdown::{journal_date_days, parse_sections, today_days};
use crate::paths::Paths;
use crate::taxonomy::Taxonomy;

/// A single search result pointing to a Markdown heading section.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Card {
    pub path: String,
    pub line: usize,
    pub title: String,
    pub snippet: String,
}

impl fmt::Display for Card {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}  {} — {}",
            self.path, self.line, self.title, self.snippet
        )
    }
}

/// Incrementally updates the FTS5 index and knowledge graph from Markdown files under `p.memory`.
/// Returns the number of files newly indexed or re-indexed.
pub fn update(p: &Paths) -> anyhow::Result<usize> {
    if let Some(parent) = p.index_db.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let mut conn = Connection::open(&p.index_db)
        .with_context(|| format!("opening index {}", p.index_db.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = DELETE;
         CREATE TABLE IF NOT EXISTS files (
             path TEXT PRIMARY KEY,
             mtime INTEGER NOT NULL,
             size INTEGER NOT NULL,
             sha256 TEXT NOT NULL
         );
         CREATE VIRTUAL TABLE IF NOT EXISTS sections USING fts5(
             path UNINDEXED,
             line UNINDEXED,
             title,
             tags,
             entities,
             body,
             tokenize='porter unicode61'
         );",
    )?;

    let tx = conn.transaction()?;

    let mut existing: HashMap<String, (i64, i64, String)> = HashMap::new();
    {
        let mut stmt = tx.prepare("SELECT path, mtime, size, sha256 FROM files")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ),
            ))
        })?;
        for row in rows {
            let (path, meta) = row?;
            existing.insert(path, meta);
        }
    }

    let mut seen = HashSet::new();
    let mut reindexed = 0usize;

    if p.memory.exists() {
        let walker = WalkDir::new(&p.memory).into_iter().filter_entry(|entry| {
            let rel = entry.path().strip_prefix(&p.memory).unwrap_or(entry.path());
            if rel.as_os_str().is_empty() {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            !name.starts_with('.')
        });

        for entry in walker {
            let entry = entry?;
            if !entry.file_type().is_file() {
                continue;
            }
            if entry.path().extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }

            let rel_path = entry
                .path()
                .strip_prefix(&p.memory)?
                .to_string_lossy()
                .replace('\\', "/");
            seen.insert(rel_path.clone());

            let meta = entry.metadata()?;
            let size = meta.len() as i64;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as i64)
                .unwrap_or(0);

            if let Some((old_mtime, old_size, _)) = existing.get(&rel_path)
                && *old_mtime == mtime
                && *old_size == size
            {
                continue;
            }

            let bytes = fs::read(entry.path())
                .with_context(|| format!("reading {}", entry.path().display()))?;
            let sha256 = sha256_hex(&bytes);

            if let Some((_, _, old_sha)) = existing.get(&rel_path)
                && *old_sha == sha256
            {
                tx.execute(
                    "UPDATE files SET mtime = ?1, size = ?2 WHERE path = ?3",
                    params![mtime, size, rel_path],
                )?;
                continue;
            }

            let text = String::from_utf8_lossy(&bytes);
            let (fm, sections) = parse_sections(&rel_path, &text);
            let tags = fm.tags.join(" ");
            let mut entity_parts = fm.aliases;
            entity_parts.extend(fm.people);
            if let Some(s) = fm.sender {
                entity_parts.push(s);
            }
            let entities = entity_parts.join(" ");

            tx.execute("DELETE FROM sections WHERE path = ?1", params![rel_path])?;
            {
                let mut ins = tx.prepare_cached(
                    "INSERT INTO sections (path, line, title, tags, entities, body)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                for sec in sections {
                    ins.execute(params![
                        rel_path,
                        sec.line as i64,
                        sec.title,
                        tags,
                        entities,
                        sec.body
                    ])?;
                }
            }
            tx.execute(
                "INSERT OR REPLACE INTO files (path, mtime, size, sha256)
                 VALUES (?1, ?2, ?3, ?4)",
                params![rel_path, mtime, size, sha256],
            )?;
            reindexed += 1;
        }
    }

    for old_path in existing.keys() {
        if !seen.contains(old_path) {
            tx.execute("DELETE FROM sections WHERE path = ?1", params![old_path])?;
            tx.execute("DELETE FROM files WHERE path = ?1", params![old_path])?;
        }
    }

    tx.commit()?;
    graph::update(p)?;
    Ok(reindexed)
}

/// Searches the FTS5 index read-only (`immutable=1`) with taxonomy query expansion.
pub fn search(p: &Paths, query: &str, limit: usize) -> anyhow::Result<Vec<Card>> {
    if limit == 0 || !p.index_db.exists() {
        return Ok(Vec::new());
    }

    let tax_path = p.memory.join("taxonomy.toml");
    let taxonomy = if tax_path.exists() {
        Taxonomy::load(&tax_path)?
    } else {
        Taxonomy::default()
    };
    let match_expr = taxonomy.expand(query);
    if match_expr.is_empty() {
        return Ok(Vec::new());
    }

    let conn = open_readonly_immutable(&p.index_db)?;
    let mut stmt = conn.prepare(
        "SELECT
             path,
             line,
             title,
             COALESCE(
                 NULLIF(snippet(sections, 5, '', '', '…', 12), ''),
                 snippet(sections, -1, '', '', '…', 12)
             ) AS snip,
             bm25(sections, 0.0, 0.0, 10.0, 5.0, 5.0, 1.0) AS score
         FROM sections
         WHERE sections MATCH ?1",
    )?;

    let today = today_days();
    let mut scored: Vec<(f64, Card)> = Vec::new();
    let rows = stmt.query_map(params![match_expr], |row| {
        let path: String = row.get(0)?;
        let line: i64 = row.get(1)?;
        let title: String = row.get(2)?;
        let raw_snip: String = row.get(3)?;
        let score: f64 = row.get(4)?;
        Ok((path, line, title, raw_snip, score))
    })?;

    for row in rows {
        let (path, line, title, raw_snip, score) = row?;
        let adjusted = match journal_date_days(&path) {
            Some(file_days) if today > file_days => score / (1.0 + (today - file_days) as f64 / 90.0),
            _ => score,
        };
        let snippet = raw_snip.split_whitespace().collect::<Vec<_>>().join(" ");
        scored.push((
            adjusted,
            Card {
                path,
                line: line.max(1) as usize,
                title,
                snippet,
            },
        ));
    }

    scored.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.1.path.cmp(&b.1.path))
            .then_with(|| a.1.line.cmp(&b.1.line))
    });
    scored.truncate(limit);
    Ok(scored.into_iter().map(|(_, card)| card).collect())
}

pub(crate) fn open_readonly_immutable(path: &Path) -> anyhow::Result<Connection> {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_str().context("non-UTF-8 index path")?;
    let encoded = s
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    let uri = format!("file:{encoded}?immutable=1");
    Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .with_context(|| format!("opening index read-only at {}", path.display()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}
