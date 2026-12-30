use std::net::SocketAddr;
use std::sync::PoisonError;
use std::time::Duration;

use anyhow::Context;
use tokio::task::JoinHandle;

use crate::api::{self, AppState};
use crate::coordinator;
use crate::creds;
use crate::ingest;
use crate::markdown::{format_date, today_days};
use crate::paths::Paths;
use crate::schedule;
use crate::show;
use crate::triage;

const SCHEDULE_INTERVAL: Duration = Duration::from_secs(20);
const REAPER_INTERVAL: Duration = Duration::from_secs(60);

/// Run the daemon: read the API token, resume the queue, and serve the API on a loopback address.
pub async fn serve(p: Paths, addr: SocketAddr) -> anyhow::Result<()> {
    anyhow::ensure!(
        addr.ip().is_loopback(),
        "refusing to listen on non-loopback address {addr}"
    );
    let token = creds::api_token(&p)?;
    let state = AppState::open(p, token)?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    start_worker(state.clone())?;
    start_scheduler(state.clone());
    start_model_reaper(state.clone());
    start_ingest_loop(state.clone());
    axum::serve(listener, api::router(state)).await?;
    Ok(())
}

/// Periodically run configured source connectors when `sources.toml` sets `poll_minutes > 0`.
fn start_ingest_loop(state: AppState) {
    let mins = ingest::config::load(&state.paths)
        .map(|c| c.poll_minutes)
        .unwrap_or(0);
    if mins == 0 {
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(mins * 60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tick.tick().await;
            match ingest::run(&state.paths, state.db.clone(), state.memory_lock.clone(), None).await {
                Ok(sum) if sum.new_items > 0 => {
                    let db = state.db();
                    if let Ok(Some(prompt)) = triage::prepare_prompt(&db)
                        && let Ok(tid) = db.create_task_with_source(&prompt, None, None, "triage")
                    {
                        let _ = db.log(Some(&tid), "triage", "queued", &format!("{} items", sum.new_items));
                        drop(db);
                        state.wake.notify_one();
                    }
                }
                Ok(_) => {}
                Err(e) => eprintln!("goggins ingest loop: {e:#}"),
            }
        }
    });
}

/// Queue scheduled requests as their time comes.
fn start_scheduler(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SCHEDULE_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let queued = schedule::queue_due(&state.db());
            match queued {
                Ok(true) => state.wake.notify_one(),
                Ok(false) => {}
                Err(e) => eprintln!("goggins schedules: {e:#}"),
            }
        }
    });
}

/// Drop cached voice and speech models once idle so the daemon stays small between requests.
fn start_model_reaper(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(REAPER_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tick.tick().await;
            state.voice.unload_if_idle(learn_voice::MODEL_IDLE);
            state.speaker.unload_if_idle(learn_voice::MODEL_IDLE);
        }
    });
}

/// Requeue tasks a previous daemon left running, then run queued tasks one at a time.
pub fn start_worker(state: AppState) -> anyhow::Result<JoinHandle<()>> {
    let requeued = state.db().requeue_running()?;
    if requeued > 0 {
        let detail = format!("{requeued} unfinished task(s)");
        state.db().log(None, "daemon", "requeued", &detail)?;
    }
    Ok(tokio::spawn(async move {
        loop {
            let next = state.db().next_queued();
            let result = match next {
                Ok(Some((id, request, _))) => run(&state, &id, &request).await,
                Ok(None) => {
                    state.wake.notified().await;
                    continue;
                }
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                eprintln!("goggins worker: {e:#}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }))
}

async fn run(state: &AppState, id: &str, request: &str) -> anyhow::Result<()> {
    // Live before running, so a Stop never finds a running task it cannot reach.
    state.live.begin(id);
    let token = state.db().set_running(id);
    let token = token.inspect_err(|_| state.live.end(id))?;
    state
        .db()
        .log(Some(id), "coordinator", "started", request)?;

    let (p, lock, live) = (
        state.paths.clone(),
        state.memory_lock.clone(),
        state.live.clone(),
    );
    let (request, task_id) = (request.to_owned(), id.to_owned());
    let (thread, attachments) = {
        let db = state.db();
        let attachments = db.get(id)?.map(|t| t.attachments).unwrap_or_default();
        (db.thread(id)?, attachments)
    };
    let history = coordinator::thread_history(thread.history.as_deref(), &thread.turns);
    let mut request = request;
    if !attachments.is_empty() {
        request += &format!("\n\nAttached files:\n{}", attachments.join("\n"));
    }
    if let Some(ended) = &thread.ended {
        request += &format!("\n\n(Your previous turn ended early: {ended})");
    }
    let session = thread.session;
    let outcome = tokio::task::spawn_blocking(move || {
        let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let history = history.as_deref();
        let session = session.as_ref();
        coordinator::handle(&p, &request, history, session, &task_id, &token, &live)
    })
    .await
    .map_err(anyhow::Error::from)
    .and_then(|r| r);
    let watched = state.live.watched(id);
    state.live.end(id);
    // A screenshot lives only as long as the request that took it.
    let screens = state.paths.memory.join(crate::memory::SCREENS);
    if let Err(e) = std::fs::remove_dir_all(&screens)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("goggins worker: removing {}: {e}", screens.display());
    }

    let is_morning = state
        .db()
        .activity_since(0)?
        .iter()
        .any(|a| a.task_id.as_deref() == Some(id) && a.actor == "ritual" && a.action == "morning");
    let day = format_date(today_days());
    let (answer, failure, engine) = match outcome {
        Ok(o) => {
            if is_morning && o.failure.is_none() {
                let (p, speaker, day_c, ans_c) = (
                    state.paths.clone(),
                    state.speaker.clone(),
                    day.clone(),
                    o.answer.clone(),
                );
                let finalized = tokio::task::spawn_blocking(move || {
                    show::finalize(&p, &speaker, &day_c, ans_c.as_deref())
                })
                .await
                .map_err(anyhow::Error::from)
                .and_then(|r| r);
                match finalized {
                    Ok(_) => state.db().log(Some(id), "show", "ready", &day)?,
                    Err(e) => state.db().log(Some(id), "show", "failed", &format!("{e:#}"))?,
                }
            }
            let _ = std::fs::remove_dir_all(state.paths.memory.join(show::SHOW_DRAFT));
            let db = state.db();
            if let Some(hash) = &o.commit.hash {
                db.log(Some(id), "memory", "committed", hash)?;
                db.log(Some(id), "memory", "changed", &o.commit.files.join(", "))?;
            }
            for (path, line, kind) in &o.commit.removed {
                let detail = format!("{kind} in {}:{line}", path.display());
                db.log(Some(id), "memory", "removed", &detail)?;
            }
            db.record_run(id, o.session.as_ref(), &o.steps)?;
            (o.answer, o.failure, o.engine)
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(state.paths.memory.join(show::SHOW_DRAFT));
            (None, Some(format!("{e:#}")), String::new())
        }
    };
    let db = state.db();
    match &failure {
        Some(f) => db.log(Some(id), "coordinator", "failed", f)?,
        None => db.log(Some(id), "coordinator", "answered", &engine)?,
    }
    db.finish(id, answer.as_deref(), failure.as_deref())?;
    let source = db.task_origin(id)?.map(|(_, source)| source);
    if source.as_deref() == Some(schedule::SOURCE) {
        schedule::deliver(&db, id)?;
    } else if !watched
        && source.as_deref() == Some("user")
        && db.get(id)?.is_some_and(|t| t.key.is_some())
    {
        // Asked from an app that has since closed or slept: its device is told.
        let text = failure.or(answer).unwrap_or_default();
        db.add_notification("alert", "goggins answered", &schedule::preview(&text))?;
    }
    Ok(())
}
