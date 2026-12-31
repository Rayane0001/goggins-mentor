//! Requests Goggins runs by itself at set times.

use super::*;

/// A request run at the times a systemd calendar expression names.
#[derive(Debug, Clone, Serialize)]
pub struct Schedule {
    pub id: String,
    pub title: String,
    pub calendar: String,
    pub prompt: String,
    pub enabled: bool,
    /// Unix time of the next run; none when its times are all past.
    pub next: Option<i64>,
    pub created: i64,
}

impl Db {
    pub fn add_schedule(
        &self,
        title: &str,
        calendar: &str,
        prompt: &str,
        next: Option<i64>,
    ) -> anyhow::Result<Schedule> {
        let id: String = uuid::Uuid::new_v4().to_string()[..8].into();
        self.conn.execute(
            "INSERT INTO schedules (id, title, calendar, prompt, next, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, title, calendar, prompt, next, now()],
        )?;
        self.schedule(&id)?.context("the new schedule is missing")
    }

    /// Every schedule, the next to run first.
    pub fn schedules(&self) -> anyhow::Result<Vec<Schedule>> {
        Ok(self
            .conn
            .prepare("SELECT id, title, calendar, prompt, enabled, next, created FROM schedules ORDER BY enabled DESC, next IS NULL, next, created")?
            .query_map([], |r| {
                Ok(Schedule {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    calendar: r.get(2)?,
                    prompt: r.get(3)?,
                    enabled: r.get(4)?,
                    next: r.get(5)?,
                    created: r.get(6)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    pub fn schedule(&self, id: &str) -> anyhow::Result<Option<Schedule>> {
        Ok(self.schedules()?.into_iter().find(|s| s.id == id))
    }

    /// Set when a schedule runs next and whether it runs at all.
    pub fn set_schedule(&self, id: &str, enabled: bool, next: Option<i64>) -> anyhow::Result<()> {
        self.conn.execute(
            "UPDATE schedules SET enabled = ?2, next = ?3 WHERE id = ?1",
            params![id, enabled, next],
        )?;
        Ok(())
    }

    /// Remove a schedule; false when there is none by that id.
    pub fn remove_schedule(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self.conn.execute("DELETE FROM schedules WHERE id = ?1", [id])? == 1)
    }
}
