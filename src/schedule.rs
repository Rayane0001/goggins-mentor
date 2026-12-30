//! Running scheduled requests: systemd reads the calendar expression, the daemon queues what is due.

use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;

use crate::db::{Db, Schedule, SyncedChat};
use crate::markdown::parse_date;

pub const SOURCE: &str = "schedule";

/// Unix time of the next moment `calendar` names; none when every one is past.
pub fn next(calendar: &str) -> anyhow::Result<Option<i64>> {
    let out = Command::new("systemd-analyze")
        .args(["calendar", "--", calendar])
        .env("LC_ALL", "C")
        .output()
        .context("running systemd-analyze")?;
    anyhow::ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let line = |name: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(name))
            .map(str::trim)
    };
    // The UTC line is left out on a computer already on UTC.
    let at = line("(in UTC):")
        .or_else(|| line("Next elapse:"))
        .with_context(|| format!("systemd-analyze gave no next time for {calendar:?}"))?;
    if at == "never" {
        return Ok(None);
    }
    parse_utc(at)
        .map(Some)
        .with_context(|| format!("unexpected time from systemd-analyze: {at:?}"))
}

/// `Tue 2026-12-29 06:00:00 UTC` as Unix time.
fn parse_utc(text: &str) -> Option<i64> {
    let mut parts = text.split_whitespace().skip(1);
    let days = parse_date(parts.next()?)?;
    let mut clock = parts.next()?.split(':').map(str::parse::<i64>);
    let mut unit = || clock.next()?.ok();
    let secs = unit()? * 3600 + unit()? * 60 + unit()?;
    (parts.next() == Some("UTC")).then_some(days * 86_400 + secs)
}

fn now() -> anyhow::Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64)
}

pub fn add(db: &Db, title: &str, calendar: &str, prompt: &str) -> anyhow::Result<Schedule> {
    for (name, value) in [("title", title), ("time", calendar), ("request", prompt)] {
        anyhow::ensure!(!value.trim().is_empty(), "a schedule needs a {name}");
    }
    let at = next(calendar)?;
    anyhow::ensure!(at.is_some(), "{calendar:?} is already past");
    db.add_schedule(title.trim(), calendar.trim(), prompt.trim(), at)
}

/// Queue every schedule whose time has come, once however many times it missed; true when one was queued.
pub fn queue_due(db: &Db) -> anyhow::Result<bool> {
    let now = now()?;
    let mut queued = false;
    for s in db.schedules()? {
        if !s.enabled || s.next.is_none_or(|at| at > now) {
            continue;
        }
        let at = next(&s.calendar)?;
        // Its next time is moved first: a crash skips one run and never repeats one.
        db.set_schedule(&s.id, at.is_some(), at)?;
        run_now(db, &s)?;
        queued = true;
    }
    Ok(queued)
}

pub fn run_now(db: &Db, s: &Schedule) -> anyhow::Result<String> {
    let key = format!("{SOURCE}/{}/{}", chat_id(&s.id), uuid::Uuid::new_v4());
    let id = db.create_task_with_source(&s.prompt, None, Some(&key), SOURCE)?;
    db.log(Some(&id), SOURCE, "ran", &s.title)?;
    Ok(id)
}

fn chat_id(schedule: &str) -> String {
    format!("schedule-{schedule}")
}

/// Put a finished run in its schedule's chat, where the user can answer it, and tell their devices.
pub fn deliver(db: &Db, task_id: &str) -> anyhow::Result<()> {
    let task = db.get(task_id)?.context("the finished task is missing")?;
    let key = task.key.context("a scheduled task has no key")?;
    let chat = key.split('/').nth(1).unwrap_or_default().to_owned();
    // Removed while it ran: its answer still lands, under a plain name.
    let title = db
        .schedules()?
        .into_iter()
        .find(|s| chat_id(&s.id) == chat)
        .map_or_else(|| "Scheduled request".into(), |s| s.title);
    let time = task.created * 1000;
    let failed = task.failure.is_some();
    let text = task.failure.or(task.answer).unwrap_or_default();
    let messages = serde_json::json!([
        { "role": "human", "turn": key, "text": task.request, "time": time },
        {
            "role": "agent", "ask": task.request, "key": key, "id": task_id, "time": time,
            "status": if failed { "failed" } else { "done" }, "ended": true, "text": text, "work": task.work,
        },
    ]);
    db.upsert_chats(&[SyncedChat {
        id: chat,
        title: title.clone(),
        pinned: false,
        deleted: false,
        updated: now()? * 1000,
        edited: 0,
        gone: vec![],
        messages,
    }])?;
    db.add_notification("alert", &title, &preview(&text))?;
    Ok(())
}

/// The start of an answer, short enough for a notification.
pub fn preview(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(160) {
        Some((at, _)) => format!("{}…", line[..at].trim_end()),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_times_come_from_systemd() {
        assert_eq!(parse_utc("Thu 1970-01-02 01:02:03 UTC"), Some(90_123));
        assert_eq!(parse_utc("Thu 1970-01-02 01:02:03 CET"), None);
        assert_eq!(next("2001-01-01 09:00").unwrap(), None);
        assert!(next("whenever").is_err());
        let at = next("daily").unwrap().unwrap();
        let now = now().unwrap();
        assert!(at > now && at <= now + 86_400 + 3600);
    }
}
