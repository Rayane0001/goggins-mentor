//! Ingested items, notifications, approvals, skill use and captures.

use super::*;

impl Db {
    pub fn has_ingested(&self, source: &str, external_id: &str) -> anyhow::Result<bool> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM ingested_items WHERE source = ?1 AND external_id = ?2",
                params![source, external_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn record_ingested(
        &self,
        source: &str,
        external_id: &str,
        rel_path: &str,
        subject: &str,
        sender: &str,
        date: &str,
    ) -> anyhow::Result<bool> {
        let changed = self.conn.execute(
            "INSERT OR IGNORE INTO ingested_items
             (source, external_id, rel_path, subject, sender, date, fetched_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![source, external_id, rel_path, subject, sender, date, now()],
        )?;
        Ok(changed == 1)
    }

    pub fn pending_triage(&self, limit: usize) -> anyhow::Result<Vec<IngestedItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT source, external_id, rel_path, subject, sender, date, fetched_at, triage, notified
             FROM ingested_items WHERE triage = 'pending' ORDER BY fetched_at ASC LIMIT ?1",
        )?;
        Ok(stmt
            .query_map([limit as i64], ingested_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn set_triage(
        &self,
        source: &str,
        external_id: &str,
        triage: &str,
        notified: bool,
    ) -> anyhow::Result<bool> {
        let changed = self.conn.execute(
            "UPDATE ingested_items SET triage = ?3, notified = ?4 WHERE source = ?1 AND external_id = ?2",
            params![source, external_id, triage, i64::from(notified)],
        )?;
        Ok(changed == 1)
    }

    pub fn ingested_item(
        &self,
        source: &str,
        external_id: &str,
    ) -> anyhow::Result<Option<IngestedItem>> {
        Ok(self
            .conn
            .query_row(
                "SELECT source, external_id, rel_path, subject, sender, date, fetched_at, triage, notified
                 FROM ingested_items WHERE source = ?1 AND external_id = ?2",
                params![source, external_id],
                ingested_row,
            )
            .optional()?)
    }

    pub fn ingested_since(
        &self,
        since: i64,
        exclude_noise: bool,
    ) -> anyhow::Result<Vec<IngestedItem>> {
        let sql = if exclude_noise {
            "SELECT source, external_id, rel_path, subject, sender, date, fetched_at, triage, notified
             FROM ingested_items WHERE fetched_at >= ?1 AND triage != 'noise' ORDER BY fetched_at DESC"
        } else {
            "SELECT source, external_id, rel_path, subject, sender, date, fetched_at, triage, notified
             FROM ingested_items WHERE fetched_at >= ?1 ORDER BY fetched_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        Ok(stmt
            .query_map([since], ingested_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn add_notification(&self, kind: &str, title: &str, body: &str) -> anyhow::Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO notifications (id, kind, title, body, created) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, kind, title, body, now()],
        )?;
        Ok(id)
    }

    pub fn notifications_since(&self, since: i64) -> anyhow::Result<Vec<Notification>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, title, body, created, acked_at
             FROM notifications WHERE created >= ?1 ORDER BY created ASC",
        )?;
        Ok(stmt
            .query_map([since], |r| {
                Ok(Notification {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    title: r.get(2)?,
                    body: r.get(3)?,
                    created: r.get(4)?,
                    acked_at: r.get(5)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    pub fn create_approval(
        &self,
        task_id: Option<&str>,
        kind: &str,
        sensitivity: &str,
        title: &str,
        detail: &str,
        payload: &str,
    ) -> anyhow::Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO approvals (id, task_id, kind, sensitivity, title, detail, payload, status, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8)",
            params![id, task_id, kind, sensitivity, title, detail, payload, now()],
        )?;
        let _ = self.add_notification("approval", title, detail);
        Ok(id)
    }

    pub fn list_approvals(&self, pending_only: bool) -> anyhow::Result<Vec<Approval>> {
        let sql = if pending_only {
            "SELECT id, task_id, kind, sensitivity, title, detail, payload, status, result, created, decided
             FROM approvals WHERE status = 'pending' ORDER BY created DESC, rowid DESC"
        } else {
            "SELECT id, task_id, kind, sensitivity, title, detail, payload, status, result, created, decided
             FROM approvals ORDER BY created DESC, rowid DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        Ok(stmt
            .query_map([], approval_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn get_approval(&self, id: &str) -> anyhow::Result<Option<Approval>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, task_id, kind, sensitivity, title, detail, payload, status, result, created, decided
                 FROM approvals WHERE id = ?1",
                [id],
                approval_row,
            )
            .optional()?)
    }

    pub fn set_approval_status(
        &self,
        id: &str,
        status: &str,
        result: Option<&str>,
    ) -> anyhow::Result<bool> {
        let changed = self.conn.execute(
            "UPDATE approvals SET status = ?2, result = ?3, decided = ?4 WHERE id = ?1",
            params![id, status, result, now()],
        )?;
        Ok(changed == 1)
    }

    pub fn record_skill_use(&self, name: &str) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT INTO skill_usage (name, last_used, run_count) VALUES (?1, ?2, 1)
             ON CONFLICT (name) DO UPDATE SET last_used = excluded.last_used, run_count = run_count + 1",
            params![name, now()],
        )?;
        Ok(())
    }

    pub fn skill_last_used(&self, name: &str) -> anyhow::Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT last_used FROM skill_usage WHERE name = ?1",
                [name],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn has_capture(&self, key: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT rel_path FROM captures WHERE idem_key = ?1",
                [key],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn record_capture(&self, key: &str, rel_path: &str) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO captures (idem_key, rel_path, created) VALUES (?1, ?2, ?3)",
            params![key, rel_path, now()],
        )?;
        Ok(())
    }

    pub fn ack_notification(&self, id: &str) -> anyhow::Result<bool> {
        let changed = self.conn.execute(
            "UPDATE notifications SET acked_at = ?2 WHERE id = ?1",
            params![id, now()],
        )?;
        Ok(changed == 1)
    }

    pub fn unacked_notifications_since(&self, since: i64) -> anyhow::Result<Vec<Notification>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, title, body, created, acked_at
             FROM notifications WHERE created >= ?1 AND acked_at IS NULL ORDER BY created ASC",
        )?;
        Ok(stmt
            .query_map([since], |r| {
                Ok(Notification {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    title: r.get(2)?,
                    body: r.get(3)?,
                    created: r.get(4)?,
                    acked_at: r.get(5)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }
}

fn approval_row(r: &rusqlite::Row) -> rusqlite::Result<Approval> {
    Ok(Approval {
        id: r.get(0)?,
        task_id: r.get(1)?,
        kind: r.get(2)?,
        sensitivity: r.get(3)?,
        title: r.get(4)?,
        detail: r.get(5)?,
        payload: r.get(6)?,
        status: r.get(7)?,
        result: r.get(8)?,
        created: r.get(9)?,
        decided: r.get(10)?,
    })
}

fn ingested_row(r: &rusqlite::Row) -> rusqlite::Result<IngestedItem> {
    Ok(IngestedItem {
        source: r.get(0)?,
        external_id: r.get(1)?,
        rel_path: r.get(2)?,
        subject: r.get(3)?,
        sender: r.get(4)?,
        date: r.get(5)?,
        fetched_at: r.get(6)?,
        triage: r.get(7)?,
        notified: r.get::<_, i64>(8)? != 0,
    })
}
