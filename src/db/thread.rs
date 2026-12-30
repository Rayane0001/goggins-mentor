//! How a request continues its chat: the message it follows, and the session and words it picks up.

use super::*;
use crate::coordinator::Turn;

/// Earlier messages looked at for a session to resume.
const LINKS: usize = 20;

/// What a request picks up from its chat.
#[derive(Debug, Default)]
pub struct Thread {
    /// The agent conversation to resume.
    pub session: Option<Session>,
    /// How the message before ended, when it did not end with an answer.
    pub ended: Option<String>,
    /// The chat's words, for an engine that cannot resume: what the app sent, then the linked turns.
    pub history: Option<String>,
    pub turns: Vec<Turn>,
}

impl Db {
    /// Link a queued request to the one it follows, and keep the files sent with it.
    pub fn follow(
        &self,
        id: &str,
        after: Option<&str>,
        attachments: &[String],
    ) -> anyhow::Result<()> {
        self.conn.execute(
            "UPDATE tasks SET after = ?2, attachments = ?3 WHERE id = ?1 AND status = 'queued'",
            params![id, after, serde_json::to_string(attachments)?],
        )?;
        Ok(())
    }

    /// Keep the session a task ran in and what it did.
    pub fn record_run(
        &self,
        id: &str,
        session: Option<&Session>,
        steps: &[Step],
    ) -> anyhow::Result<()> {
        self.conn.execute(
            "UPDATE tasks SET session = ?2, steps = ?3 WHERE id = ?1",
            params![
                id,
                session.map(serde_json::to_string).transpose()?,
                serde_json::to_string(steps)?
            ],
        )?;
        Ok(())
    }

    /// What a finished task did, in full; none for a task that is unknown.
    pub fn steps(&self, id: &str) -> anyhow::Result<Option<Vec<Step>>> {
        Ok(self
            .conn
            .query_row("SELECT steps FROM tasks WHERE id = ?1", [id], |r| {
                json_column(r, 0)
            })
            .optional()?
            .map(Option::unwrap_or_default))
    }

    pub fn thread(&self, id: &str) -> anyhow::Result<Thread> {
        struct Link {
            task: Task,
            session: Option<Session>,
            history: Option<String>,
            after: Option<String>,
        }
        let link = |id: &str| -> anyhow::Result<Option<Link>> {
            let Some(task) = self.get(id)? else {
                return Ok(None);
            };
            Ok(Some(self.conn.query_row(
                "SELECT session, history, after FROM tasks WHERE id = ?1",
                [id],
                |r| {
                    Ok(Link {
                        task,
                        session: json_column(r, 0)?,
                        history: r.get(1)?,
                        after: r.get(2)?,
                    })
                },
            )?))
        };
        let mut at = link(id)?.with_context(|| format!("no task {id}"))?;
        let mut thread = Thread::default();
        for n in 0..LINKS {
            // A message from before the links, or from another daemon, ends the chain: its own words take over.
            let Some(before) = at.after.as_deref().map(&link).transpose()?.flatten() else {
                thread.history = at.history;
                break;
            };
            if n == 0 && before.session.is_some() {
                thread.ended = before.task.failure.clone();
            }
            if thread.session.is_none() {
                thread.session = before.session.clone();
            }
            if let Some(answer) = &before.task.answer {
                thread.turns.push(Turn::new("agent", answer));
            }
            thread.turns.push(Turn::new("human", &before.task.request));
            at = before;
        }
        thread.turns.reverse();
        Ok(thread)
    }
}
