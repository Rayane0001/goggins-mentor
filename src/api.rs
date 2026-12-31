use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::db::{Activity, Approval, Db, Notification, Task};
use crate::live::{LiveView, Registry};
use crate::markdown;
use crate::paths::Paths;
use crate::settings::{self, Catalog, Settings};
use crate::speak::Speaker;
use crate::voice::{self, Voice};
use crate::{
    agents, builder, coordinator, graph, ingest, memory, phone_ingest, rituals, show, skills,
    triage,
};

mod actions;
mod agent_routes;
mod chats;
mod commitment_routes;
mod engines;
mod ingest_routes;
mod jobs;
mod memory_routes;
mod schedule_routes;
mod speech;

use actions::{approvals_decide, approvals_list, build_post, skills_list, skills_run};
use agent_routes::{
    build_agent, email_self_agent, notify_agent, scout, screen, skill_list_agent, skill_run_agent,
    strategist, triage_agent,
};
use chats::{chats_get, chats_sync};
use commitment_routes::{commitments_get, commitments_post};
use engines::{catalog, settings_get, settings_put, usage};
use ingest_routes::{email_self_post, ingest_file_post, ingest_post};
use jobs::{ask, attach, job, job_steps, jobs as jobs_list, stop};
use memory_routes::{memory_file, memory_list, memory_search};
use schedule_routes::{
    schedule_put, schedule_remove, schedule_run, schedules_get, schedules_post,
};
use speech::{speak, speak_stream, transcribe, voice_model_get, voice_model_post};

const MAX_WAIT_SECS: u64 = 25;

/// Shared daemon state: paths, API token, task database and worker wake-up.
#[derive(Clone)]
pub struct AppState {
    pub paths: Paths,
    pub token: String,
    pub db: Arc<Mutex<Db>>,
    /// Signals the worker that a task was queued.
    pub wake: Arc<Notify>,
    /// Held by whoever writes to the memory repository (a session or an undo).
    pub memory_lock: Arc<Mutex<()>>,
    pub voice: Voice,
    /// What each running request is doing, and its Stop flag.
    pub live: Registry,
    pub speaker: Speaker,
}

impl AppState {
    pub fn open(paths: Paths, token: String) -> anyhow::Result<Self> {
        let db = Db::open(&paths.state_db)?;
        Ok(Self {
            paths,
            token,
            db: Arc::new(Mutex::new(db)),
            wake: Arc::default(),
            memory_lock: Arc::default(),
            voice: Voice::default(),
            live: Registry::default(),
            speaker: Speaker::default(),
        })
    }

    pub fn db(&self) -> MutexGuard<'_, Db> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

type ApiResult<T> = Result<T, ApiError>;

#[derive(Clone)]
struct TaskId(String);

pub fn router(state: AppState) -> Router {
    let api_routes = Router::new()
        .route("/ask", post(ask))
        .route(
            "/attachments",
            post(attach).layer(DefaultBodyLimit::max(voice::MAX_BODY_BYTES)),
        )
        .route("/jobs", get(jobs_list))
        .route("/jobs/{id}", get(job))
        .route("/jobs/{id}/steps", get(job_steps))
        .route("/jobs/{id}/stop", post(stop))
        .route("/activity", get(activity))
        .route("/undo/{commit}", post(undo))
        .route("/facts", get(facts))
        .route("/rituals/{name}", post(ritual))
        .route("/brief", get(brief_get))
        .route("/brief/audio", get(brief_audio))
        .route("/ingest", post(ingest_post))
        .route("/ingest/file", post(ingest_file_post))
        .route("/email/self", post(email_self_post))
        .route("/approvals", get(approvals_list))
        .route("/approvals/{id}", post(approvals_decide))
        .route("/skills", get(skills_list))
        .route("/skills/{name}/run", post(skills_run))
        .route("/build", post(build_post))
        .route("/capture", post(capture_post))
        .route("/commitments", get(commitments_get).post(commitments_post))
        .route("/sync", get(sync_get))
        .route("/chats", get(chats_get))
        .route("/chats/sync", post(chats_sync))
        .route("/notifications", get(notifications_get))
        .route("/notifications/{id}/ack", post(notification_ack))
        .route("/notify", post(notify_post))
        .route(
            "/ingest/phone",
            post(ingest_phone_post).layer(DefaultBodyLimit::max(voice::MAX_BODY_BYTES)),
        )
        .route("/prefs", get(prefs_get).put(prefs_put))
        .route("/schedules", get(schedules_get).post(schedules_post))
        .route("/schedules/{id}", put(schedule_put))
        .route("/schedules/{id}/run", post(schedule_run))
        .route("/schedules/{id}/remove", post(schedule_remove))
        .route("/search", get(memory_search))
        .route("/memory", get(memory_list))
        .route("/memory/{*path}", get(memory_file))
        .route("/usage", get(usage))
        .route("/catalog", get(catalog))
        .route("/settings", get(settings_get).put(settings_put))
        .route("/voice/model", get(voice_model_get).post(voice_model_post))
        .route("/speak", post(speak))
        .route("/speak/stream", post(speak_stream))
        .route(
            "/transcribe",
            post(transcribe).layer(DefaultBodyLimit::max(voice::MAX_BODY_BYTES)),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), auth));

    let agent_routes = Router::new()
        .route("/agents/scout", post(scout))
        .route("/agents/strategist", post(strategist))
        .route("/agents/screen", post(screen))
        .route("/agents/triage", post(triage_agent))
        .route("/agents/email-self", post(email_self_agent))
        .route("/agents/skill/list", post(skill_list_agent))
        .route("/agents/skill/run", post(skill_run_agent))
        .route("/agents/build", post(build_agent))
        .route("/agents/notify", post(notify_agent))
        .route(
            "/agents/schedules",
            get(schedules_get).post(schedules_post),
        )
        .route("/agents/schedules/{id}/remove", post(schedule_remove))
        .route_layer(middleware::from_fn_with_state(state.clone(), task_auth));

    api_routes
        .merge(agent_routes)
        .route("/health", get(|| async { "ok" }))
        .with_state(state)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
}

async fn auth(State(s): State<AppState>, req: Request, next: Next) -> Response {
    if bearer(req.headers()) == Some(s.token.as_str()) {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

async fn task_auth(State(s): State<AppState>, mut req: Request, next: Next) -> Response {
    let Some(token) = bearer(req.headers()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let looked_up = s.db().task_for_token(token);
    match looked_up {
        Ok(Some(task_id)) => {
            req.extensions_mut().insert(TaskId(task_id));
            next.run(req).await
        }
        Ok(None) => StatusCode::UNAUTHORIZED.into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Deserialize)]
struct Since {
    #[serde(default)]
    since: i64,
}

async fn activity(
    State(s): State<AppState>,
    Query(q): Query<Since>,
) -> ApiResult<Json<Vec<Activity>>> {
    Ok(Json(s.db().activity_since(q.since)?))
}

async fn undo(State(s): State<AppState>, Path(commit): Path<String>) -> ApiResult<Json<Value>> {
    let (p, lock, hash) = (s.paths.clone(), s.memory_lock.clone(), commit.clone());
    let head = tokio::task::spawn_blocking(move || {
        let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        memory::undo(&p, &hash)
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(|e| {
        let status = match e.downcast_ref::<memory::Refused>() {
            Some(memory::Refused::Invalid) => StatusCode::BAD_REQUEST,
            Some(memory::Refused::Unknown) => StatusCode::NOT_FOUND,
            Some(_) => StatusCode::CONFLICT,
            None => {
                eprintln!("goggins undo {commit}: {e:#}");
                return ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Goggins could not undo that change.".into(),
                );
            }
        };
        ApiError(status, e.to_string())
    })?;
    s.db().log(None, "user", "undo", &commit)?;
    Ok(Json(json!({ "commit": head })))
}

async fn facts(State(s): State<AppState>) -> ApiResult<Json<graph::FactsReport>> {
    let p = s.paths.clone();
    let report = tokio::task::spawn_blocking(move || graph::facts(&p, markdown::today_days()))
        .await
        .map_err(anyhow::Error::from)??;
    Ok(Json(report))
}

const PROXY_HEADERS: &[&str] = &[
    "x-forwarded-for",
    "x-forwarded-host",
    "forwarded",
    "tailscale-user-login",
];

async fn ritual(
    State(s): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if PROXY_HEADERS.iter().any(|h| headers.contains_key(*h)) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Rituals may only be started locally.".into(),
        ));
    }
    let kind = rituals::Ritual::parse(&name)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("unknown ritual {name}")))?;
    if kind == rituals::Ritual::Morning {
        let _ = ingest::run(&s.paths, s.db.clone(), s.memory_lock.clone(), None).await;
    }
    let (p, lock) = (s.paths.clone(), s.memory_lock.clone());
    let prompt = tokio::task::spawn_blocking(move || {
        let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let today = markdown::today_days();
        if kind == rituals::Ritual::Morning {
            let db = Db::open(&p.state_db)?;
            show::prepare_prompt(&p, &db, today)
        } else {
            rituals::prepare(&p, kind, today)
        }
    })
    .await
    .map_err(anyhow::Error::from)??;
    let key = headers.get("idempotency-key").and_then(|v| v.to_str().ok());
    let db = s.db();
    let id = db.create_task_with_source(&prompt, None, key, "ritual")?;
    db.log(Some(&id), "ritual", kind.as_str(), "queued")?;
    drop(db);
    s.wake.notify_one();
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "id": id, "ritual": kind.as_str() })),
    ))
}

#[derive(Deserialize)]
struct BriefQuery {
    day: Option<String>,
    format: Option<String>,
}

async fn brief_get(State(s): State<AppState>, Query(q): Query<BriefQuery>) -> ApiResult<Json<show::Brief>> {
    let brief = show::load(&s.paths, q.day.as_deref())?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "No morning show yet.".into()))?;
    Ok(Json(brief))
}

async fn brief_audio(State(s): State<AppState>, Query(q): Query<BriefQuery>) -> ApiResult<Response> {
    let path = show::audio_path(&s.paths, q.day.as_deref())
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "No morning show audio yet.".into()))?;
    let bytes = std::fs::read(&path).map_err(anyhow::Error::from)?;
    if q.format.as_deref() == Some("json") {
        use base64::prelude::{BASE64_STANDARD, Engine};
        return Ok(Json(json!({ "wav": BASE64_STANDARD.encode(bytes) })).into_response());
    }
    Ok(([(axum::http::header::CONTENT_TYPE, "audio/wav")], bytes).into_response())
}

#[derive(Deserialize)]
struct CaptureReq {
    text: String,
}

async fn capture_post(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CaptureReq>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let (p, lock, db_arc) = (s.paths.clone(), s.memory_lock.clone(), s.db.clone());
    let (path, created) = tokio::task::spawn_blocking(move || {
        let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let db = db_arc.lock().unwrap_or_else(PoisonError::into_inner);
        let day = markdown::format_date(markdown::today_days());
        phone_ingest::append_capture(&p, &db, &body.text, key.as_deref(), &day)
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    if created {
        s.db().log(None, "user", "capture", &path)?;
    }
    let code = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((code, Json(json!({ "path": path, "created": created }))))
}

async fn sync_get(State(s): State<AppState>, Query(q): Query<Since>) -> ApiResult<Json<Value>> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let db = s.db();
    let tasks = db.keyed_tasks_since(q.since)?;
    let chats = db.chats_since(q.since.saturating_mul(1000))?;
    let activity = db.activity_since(q.since)?;
    let approvals = db.list_approvals(false)?;
    let notifications = db.unacked_notifications_since(q.since)?;
    let prefs = db.all_prefs()?;
    drop(db);
    let brief = show::load(&s.paths, None)?;
    Ok(Json(json!({
        "now": now,
        "tasks": tasks,
        "chats": chats,
        "activity": activity,
        "approvals": approvals,
        "notifications": notifications,
        "brief": brief,
        "prefs": prefs,
    })))
}

#[derive(Deserialize)]
struct NotifyQuery {
    #[serde(default)]
    since: i64,
    #[serde(default)]
    wait: u64,
}

async fn notifications_get(
    State(s): State<AppState>,
    Query(q): Query<NotifyQuery>,
) -> ApiResult<Json<Vec<Notification>>> {
    let deadline = Instant::now() + Duration::from_secs(q.wait.min(MAX_WAIT_SECS));
    loop {
        let rows = s.db().unacked_notifications_since(q.since)?;
        if !rows.is_empty() || Instant::now() >= deadline {
            return Ok(Json(rows));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn notification_ack(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    if !s.db().ack_notification(&id)? {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("no notification {id}")));
    }
    Ok(Json(json!({ "acked": true })))
}

#[derive(Deserialize)]
struct NotifyReq {
    #[serde(default = "default_alert")]
    kind: String,
    title: String,
    body: String,
}

fn default_alert() -> String {
    "alert".into()
}

async fn notify_post(
    State(s): State<AppState>,
    Json(body): Json<NotifyReq>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let kind = if body.kind == "call" { "call" } else { "alert" };
    let id = s.db().add_notification(kind, &body.title, &body.body)?;
    s.db().log(None, "notify", kind, &body.title)?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id, "kind": kind }))))
}

#[derive(Deserialize)]
struct PhoneIngestReq {
    items: Vec<phone_ingest::PhoneItem>,
}

async fn ingest_phone_post(
    State(s): State<AppState>,
    Json(body): Json<PhoneIngestReq>,
) -> ApiResult<Json<phone_ingest::PhoneIngestResult>> {
    Ok(Json(phone_ingest::ingest_batch(&s, body.items).await?))
}

async fn prefs_get(
    State(s): State<AppState>,
) -> ApiResult<Json<std::collections::BTreeMap<String, String>>> {
    Ok(Json(s.db().all_prefs()?))
}

async fn prefs_put(
    State(s): State<AppState>,
    Json(body): Json<std::collections::BTreeMap<String, String>>,
) -> ApiResult<Json<std::collections::BTreeMap<String, String>>> {
    let db = s.db();
    for (k, v) in body {
        db.set_pref(&k, &v)?;
    }
    Ok(Json(db.all_prefs()?))
}

