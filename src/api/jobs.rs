//! Requests: asking, following, stopping, and the files sent with them.

use super::*;
use crate::live::Step;

#[derive(Deserialize)]
pub(super) struct Ask {
    text: String,
    /// The chat so far, for a session that cannot be resumed.
    #[serde(default)]
    history: Vec<coordinator::Turn>,
    /// The earlier request of the same chat this one continues.
    after: Option<String>,
    /// Paths given by `/attachments`.
    #[serde(default)]
    attachments: Vec<String>,
}

pub(super) async fn ask(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Ask>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let key = headers.get("idempotency-key").and_then(|v| v.to_str().ok());
    let history = coordinator::history_text(&body.history);
    let root = s.paths.attachments();
    if let Some(bad) = body.attachments.iter().find(|a| !attached(&root, a)) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("{bad} was not attached here."),
        ));
    }
    let id = {
        let db = s.db();
        let id = db.create_task(&body.text, history.as_deref(), key)?;
        db.follow(&id, body.after.as_deref(), &body.attachments)?;
        id
    };
    s.wake.notify_one();
    Ok((StatusCode::ACCEPTED, Json(json!({ "id": id }))))
}

#[derive(Deserialize)]
pub(super) struct Wait {
    #[serde(default)]
    wait: u64,
    /// Also answer as soon as the live view's version passes this one.
    after: Option<u64>,
}

/// A task with what it is doing while it is queued or running.
#[derive(Serialize)]
pub(super) struct Job {
    #[serde(flatten)]
    task: Task,
    live: Option<LiveView>,
}

impl AppState {
    fn job(&self, id: &str) -> ApiResult<Job> {
        let task = self.db().get(id)?;
        let task = task.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no job {id}")))?;
        let unfinished = matches!(task.status.as_str(), "queued" | "running");
        let live = unfinished.then(|| self.live.poll(id).unwrap_or_default());
        Ok(Job { task, live })
    }
}

/// Report a task, polling until it is finished or `wait` seconds (at most 25) have passed.
pub(super) async fn job(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<Wait>,
) -> ApiResult<Json<Job>> {
    let deadline = Instant::now() + Duration::from_secs(q.wait.min(MAX_WAIT_SECS));
    loop {
        let job = s.job(&id)?;
        let moved = match (&job.live, q.after) {
            (None, _) => true,
            (Some(live), Some(after)) => live.version > after,
            (Some(_), None) => false,
        };
        if moved || Instant::now() >= deadline {
            return Ok(Json(job));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Stop a request: a queued one never starts, a running one is killed and its memory changes dropped.
pub(super) async fn stop(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<Job>> {
    let stopped = s.db().stop_queued(&id, "Stopped before it started.")?;
    let job = s.job(&id)?;
    if !stopped && !(job.task.status == "running" && s.live.cancel(&id)) {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "That request already finished.".into(),
        ));
    }
    Ok(Json(job))
}


/// The app's chat tasks since a time, so a phone that lost one can find its answer.
pub(super) async fn jobs(State(s): State<AppState>, Query(q): Query<Since>) -> ApiResult<Json<Vec<Task>>> {
    Ok(Json(s.db().keyed_tasks_since(q.since)?))
}

/// What a request did so far, with what went in and out of each step.
pub(super) async fn job_steps(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<Step>>> {
    if let Some(view) = s.live.get(&id) {
        return Ok(Json(view.steps));
    }
    let steps = s.db().steps(&id)?;
    let steps = steps.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no job {id}")))?;
    Ok(Json(steps))
}

fn attached(root: &std::path::Path, path: &str) -> bool {
    match (root.canonicalize(), std::path::Path::new(path).canonicalize()) {
        (Ok(root), Ok(file)) => file.starts_with(root) && file.is_file(),
        _ => false,
    }
}

#[derive(Deserialize)]
pub(super) struct Attachment {
    name: String,
    data_b64: String,
}

/// Keep a file to send with a message; it stays on this computer, where the agent opens it.
// shortcut: attachments are never deleted, add a clean-up when the folder grows past a few GB.
pub(super) async fn attach(
    State(s): State<AppState>,
    Json(body): Json<Attachment>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    use base64::prelude::{BASE64_STANDARD, Engine};
    let refuse = |m: &str| ApiError(StatusCode::BAD_REQUEST, m.into());
    let name: String = std::path::Path::new(&body.name)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.trim_start_matches('.').replace(char::is_control, ""))
        .filter(|n| !n.is_empty() && n.len() <= 200)
        .ok_or_else(|| refuse("That file name cannot be used."))?;
    let bytes = BASE64_STANDARD
        .decode(&body.data_b64)
        .map_err(|_| refuse("That file arrived damaged."))?;
    let dir = s.paths.attachments().join(uuid::Uuid::new_v4().to_string());
    let file = dir.join(&name);
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&file, &bytes))
        .map_err(anyhow::Error::from)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "path": file, "name": name, "size": bytes.len() })),
    ))
}
