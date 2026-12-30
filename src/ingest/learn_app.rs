//! Read-only connector for learn-app's SQLite database (`~/.local/share/dev.learnapp.desktop/learn.db`).

use std::path::PathBuf;

use rusqlite::{Connection, OpenFlags};

use crate::archive::ArchiveItem;
use crate::ingest::browser::copy_sqlite_snapshot;
use crate::ingest::config::LearnAppConfig;
use crate::markdown::{format_date, parse_date, today_days};

/// Read graded debriefs and a daily per-subject progress snapshot from `learn.db`.
pub fn fetch(cfg: &LearnAppConfig) -> anyhow::Result<Vec<ArchiveItem>> {
    if !cfg.enabled {
        return Ok(Vec::new());
    }
    let db_path = match cfg.db_path.as_deref() {
        Some(p) => PathBuf::from(p),
        None => {
            let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
                return Ok(Vec::new());
            };
            home.join(".local/share/dev.learnapp.desktop/learn.db")
        }
    };
    if !db_path.is_file() {
        return Ok(Vec::new());
    }

    let (_guard, copy) = copy_sqlite_snapshot(&db_path)?;
    let conn = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let today = format_date(today_days());
    let mut items = Vec::new();

    // Graded session debriefs.
    let mut debrief_stmt = conn.prepare(
        "SELECT d.session_id, d.item_id, s.name, i.title, ses.started_at,
                d.score, COALESCE(d.miss_type, ''), d.summary, d.takeaways
         FROM debrief d
         JOIN session ses ON ses.id = d.session_id
         JOIN item i ON i.id = d.item_id
         JOIN subject s ON s.id = i.subject_id
         ORDER BY ses.started_at DESC
         LIMIT 200",
    )?;
    let debriefs = debrief_stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, f64>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, String>(8)?,
        ))
    })?;
    for row in debriefs.flatten() {
        let (session_id, item_id, subject_name, item_title, started_at, score, miss_type, summary, takeaways) = row;
        let date = started_at
            .get(..10)
            .filter(|d| parse_date(d).is_some())
            .unwrap_or(&today)
            .to_string();
        let mut body = format!("Subject: {subject_name}\nItem: {item_title}\nScore: {score:.1}/20");
        if !miss_type.is_empty() {
            body.push_str(&format!("\nMiss type: {miss_type}"));
        }
        if !summary.trim().is_empty() {
            body.push_str(&format!("\n\nSummary:\n{}", summary.trim()));
        }
        if !takeaways.trim().is_empty() {
            body.push_str(&format!("\n\nTakeaways:\n{}", takeaways.trim()));
        }
        items.push(ArchiveItem {
            source: "learn-app".into(),
            external_id: format!("debrief-{session_id}-{item_id}"),
            date,
            sender: Some("learn-app".into()),
            recipients: Vec::new(),
            subject: format!("learn-app: {subject_name} - {item_title} ({score:.1}/20)"),
            thread: Some(session_id),
            people: Vec::new(),
            tags: vec!["learn-app".into(), "debrief".into()],
            body,
            attachments: Vec::new(),
        });
    }

    // Daily subject mastery & due-review snapshot.
    let mut snap_stmt = conn.prepare(
        "SELECT s.name,
                SUM(CASE WHEN i.status = 'mastered' THEN 1 ELSE 0 END),
                SUM(CASE WHEN i.status = 'review' THEN 1 ELSE 0 END),
                SUM(CASE WHEN i.status = 'relearn' THEN 1 ELSE 0 END),
                SUM(CASE WHEN i.status = 'new' THEN 1 ELSE 0 END),
                SUM(CASE WHEN i.next_due IS NOT NULL AND substr(i.next_due, 1, 10) <= ?1 THEN 1 ELSE 0 END)
         FROM subject s
         LEFT JOIN item i ON i.subject_id = s.id
         GROUP BY s.id, s.name
         ORDER BY s.name",
    )?;
    let mut lines = Vec::new();
    let snaps = snap_stmt.query_map([&today], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
        ))
    })?;
    for row in snaps.flatten() {
        let (name, mastered, review, relearn, new_count, due) = row;
        lines.push(format!(
            "- {name}: mastered={mastered}, review={review}, relearn={relearn}, new={new_count}, due={due}"
        ));
    }

    if let Ok(mut obs_stmt) = conn.prepare(
        "SELECT kind, text, created_at FROM observation ORDER BY created_at DESC LIMIT 10",
    ) && let Ok(obs_rows) = obs_stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    }) {
        let obs_lines: Vec<String> = obs_rows
            .flatten()
            .map(|(k, t, ts)| format!("- [{k}] {} ({})", t.trim(), ts.get(..10).unwrap_or(&ts)))
            .collect();
        if !obs_lines.is_empty() {
            lines.push(String::new());
            lines.push("Recent observations:".into());
            lines.extend(obs_lines);
        }
    }

    if !lines.is_empty() {
        items.push(ArchiveItem {
            source: "learn-app".into(),
            external_id: format!("snapshot-{today}"),
            date: today.clone(),
            sender: Some("learn-app".into()),
            recipients: Vec::new(),
            subject: format!("learn-app progress snapshot ({today})"),
            thread: None,
            people: Vec::new(),
            tags: vec!["learn-app".into(), "snapshot".into()],
            body: lines.join("\n"),
            attachments: Vec::new(),
        });
    }

    Ok(items)
}
