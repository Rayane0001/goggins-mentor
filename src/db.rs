use std::io::Read;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::live::{self, Session, Step};
use crate::settings::{self, Engine, RoleChain, Settings};

mod chats;
mod engines;
mod inbox;
mod schedules;
mod thread;

pub use schedules::Schedule;
pub use thread::Thread;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    request TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'done', 'failed')),
    answer TEXT,
    failure TEXT,
    idem_key TEXT UNIQUE,
    token TEXT,
    history TEXT,
    session TEXT,
    steps TEXT,
    after TEXT,
    attachments TEXT,
    started INTEGER,
    source TEXT NOT NULL DEFAULT 'user',
    created INTEGER NOT NULL,
    finished INTEGER
);
CREATE TABLE IF NOT EXISTS schedules (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    calendar TEXT NOT NULL,
    prompt TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    next INTEGER,
    created INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS activity (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    task_id TEXT,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    detail TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS cooldowns (
    engine TEXT PRIMARY KEY,
    until INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS role_engines (
    role TEXT PRIMARY KEY,
    chain TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS ingested_items (
    source TEXT NOT NULL,
    external_id TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    subject TEXT NOT NULL,
    sender TEXT NOT NULL,
    date TEXT NOT NULL,
    fetched_at INTEGER NOT NULL,
    triage TEXT NOT NULL DEFAULT 'pending',
    notified INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source, external_id)
);
CREATE TABLE IF NOT EXISTS notifications (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    created INTEGER NOT NULL,
    acked_at INTEGER
);
CREATE TABLE IF NOT EXISTS approvals (
    id TEXT PRIMARY KEY,
    task_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('skill', 'gate_edit')),
    sensitivity TEXT NOT NULL,
    title TEXT NOT NULL,
    detail TEXT NOT NULL,
    payload TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'denied', 'executed', 'failed')),
    result TEXT,
    created INTEGER NOT NULL,
    decided INTEGER
);
CREATE TABLE IF NOT EXISTS skill_usage (
    name TEXT PRIMARY KEY,
    last_used INTEGER NOT NULL,
    run_count INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS captures (
    idem_key TEXT PRIMARY KEY,
    rel_path TEXT NOT NULL,
    created INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS synced_chats (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    pinned INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0,
    updated INTEGER NOT NULL,
    messages_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS app_prefs (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);";

/// A task as the API reports it.
#[derive(Debug, Clone, Serialize)]
pub struct Task {
    pub id: String,
    pub key: Option<String>,
    pub request: String,
    pub status: String,
    pub answer: Option<String>,
    pub failure: Option<String>,
    pub created: i64,
    pub started: Option<i64>,
    pub finished: Option<i64>,
    /// Files sent with the request, as paths on this computer.
    pub attachments: Vec<String>,
    /// What the agent did, in one line.
    pub work: Option<String>,
}

const TASK_COLUMNS: &str = "id, idem_key, request, status, answer, failure, created, started, finished, attachments, steps";

fn json_column<T: serde::de::DeserializeOwned>(
    r: &rusqlite::Row,
    i: usize,
) -> rusqlite::Result<Option<T>> {
    r.get::<_, Option<String>>(i)?
        .map(|text| {
            serde_json::from_str(&text).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e))
            })
        })
        .transpose()
}

fn task_row(r: &rusqlite::Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?,
        key: r.get(1)?,
        request: r.get(2)?,
        status: r.get(3)?,
        answer: r.get(4)?,
        failure: r.get(5)?,
        created: r.get(6)?,
        started: r.get(7)?,
        finished: r.get(8)?,
        attachments: json_column(r, 9)?.unwrap_or_default(),
        work: json_column::<Vec<Step>>(r, 10)?.and_then(|steps| live::summary(&steps)),
    })
}

/// One row of the activity log.
#[derive(Debug, Clone, Serialize)]
pub struct Activity {
    pub id: i64,
    pub ts: i64,
    pub task_id: Option<String>,
    pub actor: String,
    pub action: String,
    pub detail: String,
}

/// One archived item tracked for deduplication and triage.
#[derive(Debug, Clone, Serialize)]
pub struct IngestedItem {
    pub source: String,
    pub external_id: String,
    pub rel_path: String,
    pub subject: String,
    pub sender: String,
    pub date: String,
    pub fetched_at: i64,
    pub triage: String,
    pub notified: bool,
}

/// One notification waiting for or sent to the user.
#[derive(Debug, Clone, Serialize)]
pub struct Notification {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub created: i64,
    pub acked_at: Option<i64>,
}

/// One sensitive action or gate code edit awaiting or after user approval.
#[derive(Debug, Clone, Serialize)]
pub struct Approval {
    pub id: String,
    pub task_id: Option<String>,
    pub kind: String,
    pub sensitivity: String,
    pub title: String,
    pub detail: String,
    pub payload: String,
    pub status: String,
    pub result: Option<String>,
    pub created: i64,
    pub decided: Option<i64>,
}

/// One chat thread synchronized across desktop and Android devices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncedChat {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub updated: i64,
    /// When it was last renamed, pinned or deleted: the latest wins.
    #[serde(default)]
    pub edited: i64,
    /// Identities of messages taken out for good.
    #[serde(default)]
    pub gone: Vec<String>,
    #[serde(default)]
    pub messages: serde_json::Value,
}

/// The daemon's state database: task queue, idempotency keys and activity log.
pub struct Db {
    conn: Connection,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn random_token() -> anyhow::Result<String> {
    let mut buf = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .context("reading /dev/urandom")?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

impl Db {
    pub fn open(path: &Path) -> anyhow::Result<Db> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let new: bool = conn.query_row("SELECT NOT EXISTS (SELECT 1 FROM sqlite_master)", [], |r| r.get(0))?;
        if new {
            // Full rights are opt-in. Installs from before this rule stored nothing, and keep them.
            conn.execute_batch(&format!(
                "BEGIN IMMEDIATE; {SCHEMA} INSERT OR IGNORE INTO app_prefs VALUES ('full_rights', 'false'); COMMIT;"
            ))
        } else {
            conn.execute_batch(SCHEMA)
        }
        .context("creating state schema")?;
        // Databases from older daemons lack the columns added since.
        for (table, column, kind) in [
            ("tasks", "token", "TEXT"),
            ("tasks", "history", "TEXT"),
            ("tasks", "session", "TEXT"),
            ("tasks", "steps", "TEXT"),
            ("tasks", "after", "TEXT"),
            ("tasks", "attachments", "TEXT"),
            ("tasks", "started", "INTEGER"),
            ("tasks", "source", "TEXT NOT NULL DEFAULT 'user'"),
            ("synced_chats", "edited", "INTEGER NOT NULL DEFAULT 0"),
            ("synced_chats", "gone", "TEXT NOT NULL DEFAULT '[]'"),
            ("synced_chats", "rev", "INTEGER NOT NULL DEFAULT 1"),
        ] {
            let known: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
                [table, column],
                |r| r.get(0),
            )?;
            if known == 0 {
                conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"), [])?;
            }
        }
        Ok(Db { conn })
    }

    /// Queue a user-initiated request with earlier conversation history; returns existing id on idempotency hit.
    pub fn create_task(
        &self,
        request: &str,
        history: Option<&str>,
        idem_key: Option<&str>,
    ) -> anyhow::Result<String> {
        self.create_task_with_source(request, history, idem_key, "user")
    }

    /// Queue a request tagged with its origin (`user`, `ritual`, `triage`, ...).
    pub fn create_task_with_source(
        &self,
        request: &str,
        history: Option<&str>,
        idem_key: Option<&str>,
        source: &str,
    ) -> anyhow::Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO tasks (id, request, history, source, status, idem_key, created)
             VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6) ON CONFLICT (idem_key) DO NOTHING",
            params![id, request, history, source, idem_key, now()],
        )?;
        match idem_key {
            Some(key) => {
                Ok(self
                    .conn
                    .query_row("SELECT id FROM tasks WHERE idem_key = ?1", [key], |r| {
                        r.get(0)
                    })?)
            }
            None => Ok(id),
        }
    }

    /// Return `(request, source)` for a task id.
    pub fn task_origin(&self, id: &str) -> anyhow::Result<Option<(String, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT request, COALESCE(source, 'user') FROM tasks WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Oldest queued task as `(id, request, history)`.
    pub fn next_queued(&self) -> anyhow::Result<Option<(String, String, Option<String>)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, request, history FROM tasks WHERE status = 'queued' ORDER BY rowid LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }

    /// Mark a queued task `running` and return its freshly generated 32-byte hex token.
    pub fn set_running(&self, id: &str) -> anyhow::Result<String> {
        let token = random_token()?;
        let changed = self.conn.execute(
            "UPDATE tasks SET status = 'running', token = ?2, started = ?3 WHERE id = ?1 AND status = 'queued'",
            params![id, token, now()],
        )?;
        anyhow::ensure!(changed == 1, "task {id} is no longer queued");
        Ok(token)
    }

    /// Fail a task that has not started yet; false when it already left the queue.
    pub fn stop_queued(&self, id: &str, failure: &str) -> anyhow::Result<bool> {
        let changed = self.conn.execute(
            "UPDATE tasks SET status = 'failed', failure = ?2, finished = ?3 WHERE id = ?1 AND status = 'queued'",
            params![id, failure, now()],
        )?;
        Ok(changed == 1)
    }

    /// Return the task id for `token`, only while that task is `running`.
    pub fn task_for_token(&self, token: &str) -> anyhow::Result<Option<String>> {
        if token.is_empty() {
            return Ok(None);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM tasks WHERE token = ?1 AND status = 'running'",
                [token],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Mark a task `failed` if `failure` is set, `done` otherwise, and clear its token.
    pub fn finish(
        &self,
        id: &str,
        answer: Option<&str>,
        failure: Option<&str>,
    ) -> anyhow::Result<()> {
        let status = if failure.is_some() { "failed" } else { "done" };
        self.conn.execute(
            "UPDATE tasks SET status = ?2, answer = ?3, failure = ?4, token = NULL, finished = ?5 WHERE id = ?1",
            params![id, status, answer, failure, now()],
        )?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> anyhow::Result<Option<Task>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id = ?1"),
                [id],
                task_row,
            )
            .optional()?)
    }

    /// Tasks asked with an idempotency key (the app's chats) since `since`, oldest first.
    pub fn keyed_tasks_since(&self, since: i64) -> anyhow::Result<Vec<Task>> {
        let sql = format!(
            "SELECT {TASK_COLUMNS} FROM tasks WHERE idem_key IS NOT NULL AND created >= ?1 ORDER BY created, rowid"
        );
        Ok(self
            .conn
            .prepare(&sql)?
            .query_map([since], task_row)?
            .collect::<Result<_, _>>()?)
    }

    /// Put tasks a dead daemon left `running` back in the queue; returns how many.
    pub fn requeue_running(&self) -> anyhow::Result<usize> {
        Ok(self.conn.execute(
            "UPDATE tasks SET status = 'queued', token = NULL WHERE status = 'running'",
            [],
        )?)
    }

    pub fn log(
        &self,
        task_id: Option<&str>,
        actor: &str,
        action: &str,
        detail: &str,
    ) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT INTO activity (ts, task_id, actor, action, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![now(), task_id, actor, action, detail],
        )?;
        Ok(())
    }

    /// Activity rows with `ts >= since` (unix seconds), oldest first.
    pub fn activity_since(&self, since: i64) -> anyhow::Result<Vec<Activity>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, ts, task_id, actor, action, detail FROM activity WHERE ts >= ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([since], |r| {
            Ok(Activity {
                id: r.get(0)?,
                ts: r.get(1)?,
                task_id: r.get(2)?,
                actor: r.get(3)?,
                action: r.get(4)?,
                detail: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
