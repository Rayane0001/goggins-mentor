//! Chats synced across devices, and preferences.

use super::*;

/// Removals remembered per chat.
const GONE_KEPT: usize = 400;

impl Db {
    pub fn chats_since(&self, since_ms: i64) -> anyhow::Result<Vec<SyncedChat>> {
        self.chats_where("updated >= ?1", since_ms)
    }

    /// Chats changed after revision `after`, with the latest revision. One from another database starts over.
    pub fn chats_after(&self, after: i64) -> anyhow::Result<(i64, Vec<SyncedChat>)> {
        let rev = self.last_rev()?;
        let after = if after > rev { 0 } else { after };
        Ok((rev, self.chats_where("rev > ?1", after)?))
    }

    fn last_rev(&self) -> anyhow::Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COALESCE(MAX(rev), 0) FROM synced_chats", [], |r| r.get(0))?)
    }

    fn chats_where(&self, condition: &str, value: impl rusqlite::ToSql) -> anyhow::Result<Vec<SyncedChat>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, title, pinned, deleted, updated, edited, gone, messages_json
             FROM synced_chats WHERE {condition} ORDER BY updated DESC"
        ))?;
        let rows = stmt.query_map([value], |r| {
            Ok((
                SyncedChat {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    pinned: r.get(2)?,
                    deleted: r.get(3)?,
                    updated: r.get(4)?,
                    edited: r.get(5)?,
                    gone: vec![],
                    messages: serde_json::Value::Null,
                },
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        rows.map(|row| {
            let (mut chat, gone, messages) = row?;
            chat.gone = serde_json::from_str(&gone).context("reading a chat's removals")?;
            chat.messages = serde_json::from_str(&messages).context("reading a chat's messages")?;
            Ok(chat)
        })
        .collect()
    }

    /// Merge chats from a device into the stored ones; returns them as they now stand.
    pub fn upsert_chats(&self, incoming: &[SyncedChat]) -> anyhow::Result<Vec<SyncedChat>> {
        let tx = self.conn.unchecked_transaction()?;
        let mut merged = vec![];
        for inc in incoming.iter().filter(|c| !c.id.trim().is_empty()) {
            let old = self.chats_where("id = ?1", &inc.id)?.pop();
            let chat = merge(old.as_ref(), inc);
            // Unchanged, it keeps its revision: devices that echo each other come to rest.
            if old.as_ref() != Some(&chat) {
                tx.execute(
                    "INSERT OR REPLACE INTO synced_chats
                       (id, title, pinned, deleted, updated, edited, gone, messages_json, rev)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        chat.id,
                        chat.title,
                        chat.pinned,
                        chat.deleted,
                        chat.updated,
                        chat.edited,
                        serde_json::to_string(&chat.gone)?,
                        serde_json::to_string(&chat.messages)?,
                        self.last_rev()? + 1
                    ],
                )?;
            }
            merged.push(chat);
        }
        tx.commit()?;
        Ok(merged)
    }

    pub fn get_pref(&self, key: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM app_prefs WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_pref(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT INTO app_prefs (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn all_prefs(&self) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
        let mut stmt = self.conn.prepare("SELECT key, value FROM app_prefs ORDER BY key")?;
        let mut map = std::collections::BTreeMap::new();
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (k, v) = row?;
            map.insert(k, v);
        }
        Ok(map)
    }
}

fn text<'a>(m: &'a serde_json::Value, field: &str) -> &'a str {
    m.get(field).and_then(|v| v.as_str()).unwrap_or("")
}

fn time(m: &serde_json::Value) -> i64 {
    m.get("time").and_then(|v| v.as_i64()).unwrap_or(0)
}

/// What makes two copies the same message: a reply its key, a question the first key it was asked under.
fn identity(m: &serde_json::Value) -> String {
    match (text(m, "key"), text(m, "turn")) {
        ("", "") => format!("{}:{}:{}", text(m, "role"), time(m), text(m, "text")),
        ("", turn) => format!("t:{turn}"),
        (key, _) => format!("k:{key}"),
    }
}

/// How settled a reply is: a copy that knows less never replaces one that knows more.
fn settled(m: &serde_json::Value) -> u8 {
    match text(m, "status") {
        "done" => 2,
        "failed" if m.get("ended").and_then(|v| v.as_bool()) == Some(true) => 1,
        _ => 0,
    }
}

fn merge(old: Option<&SyncedChat>, inc: &SyncedChat) -> SyncedChat {
    let empty = SyncedChat { messages: serde_json::json!([]), updated: i64::MIN, ..inc.clone() };
    let old = old.unwrap_or(&empty);
    let newer = inc.updated >= old.updated;
    let named = if inc.edited > old.edited || (inc.edited == old.edited && newer) { inc } else { old };
    let (updated, edited) = (inc.updated.max(old.updated), inc.edited.max(old.edited));

    let messages = || [&old.messages, &inc.messages].into_iter().filter_map(|m| m.as_array()).flatten();
    let mut gone = old.gone.clone();
    // Asked again, a reply has a new key: a copy under an old one is the same reply.
    let tried = messages().filter_map(|m| m.get("tried")?.as_array()).flatten();
    for id in inc.gone.iter().cloned().chain(tried.filter_map(|k| Some(format!("k:{}", k.as_str()?)))) {
        if !gone.contains(&id) {
            gone.push(id);
        }
    }
    gone.drain(..gone.len().saturating_sub(GONE_KEPT));

    let mut kept: Vec<serde_json::Value> = vec![];
    for m in messages() {
        let id = identity(m);
        if gone.contains(&id) {
            continue;
        }
        match kept.iter_mut().find(|k| identity(k) == id) {
            None => kept.push(m.clone()),
            Some(k) if settled(m) > settled(k) || (newer && settled(m) == settled(k)) => *k = m.clone(),
            Some(_) => {}
        }
    }
    // A question and its reply share a time: a stable sort keeps them in order.
    kept.sort_by_key(time);
    // A message newer than the deletion brings the chat back.
    let deleted = named.deleted && edited >= updated;
    SyncedChat {
        id: inc.id.clone(),
        title: if named.title.is_empty() { old.title.clone() } else { named.title.clone() },
        pinned: named.pinned,
        deleted,
        updated,
        edited,
        gone,
        messages: serde_json::Value::Array(if deleted { vec![] } else { kept }),
    }
}
