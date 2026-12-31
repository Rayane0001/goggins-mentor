//! Routes the Coordinator's sandbox calls with its task token: the Scout, the Strategist and the screen.

use std::time::Duration;

use anyhow::{Context, anyhow};
use axum::Json;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use serde::Deserialize;

use super::{ApiError, ApiResult, AppState, TaskId};
use crate::agents;
use crate::builder;
use crate::db::Db;
use crate::ingest;
use crate::memory::SCREENS;
use crate::skills;
use crate::triage;

const SCREEN_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Deserialize)]
pub(super) struct ScoutReq {
    question: String,
}

#[derive(Deserialize)]
pub(super) struct StrategistReq {
    dossier: String,
}

pub(super) async fn scout(
    State(s): State<AppState>,
    Extension(TaskId(task_id)): Extension<TaskId>,
    Json(body): Json<ScoutReq>,
) -> ApiResult<String> {
    // The task's own Stop flag: stopping the request stops the sub-agent it is waiting on.
    let (p, cancel) = (s.paths.clone(), s.live.begin(&task_id));
    let res = tokio::task::spawn_blocking(move || {
        let db = Db::open(&p.state_db)?;
        agents::scout(&p, &db, &body.question, &cancel)
    })
    .await
    .map_err(anyhow::Error::from)??;
    match res {
        Ok((engine, answer)) => {
            s.db().log(Some(&task_id), "scout", "answered", &engine)?;
            Ok(answer)
        }
        Err(err) => {
            s.db().log(Some(&task_id), "scout", "failed", &err)?;
            Err(ApiError(StatusCode::BAD_GATEWAY, err))
        }
    }
}

pub(super) async fn strategist(
    State(s): State<AppState>,
    Extension(TaskId(task_id)): Extension<TaskId>,
    Json(body): Json<StrategistReq>,
) -> ApiResult<String> {
    let (p, cancel) = (s.paths.clone(), s.live.begin(&task_id));
    let res = tokio::task::spawn_blocking(move || {
        let db = Db::open(&p.state_db)?;
        agents::strategist(&p, &db, &body.dossier, &cancel)
    })
    .await
    .map_err(anyhow::Error::from)??;
    match res {
        Ok(answer) => {
            let engine = answer
                .lines()
                .next()
                .and_then(|l| l.strip_prefix("Engine: "))
                .unwrap_or("strategist");
            s.db()
                .log(Some(&task_id), "strategist", "answered", engine)?;
            Ok(answer)
        }
        Err(err) => {
            s.db().log(Some(&task_id), "strategist", "failed", &err)?;
            Err(ApiError(StatusCode::BAD_GATEWAY, err))
        }
    }
}

/// Capture the user's screen into memory for the Coordinator to open, and answer the image's path.
pub(super) async fn screen(
    State(s): State<AppState>,
    Extension(TaskId(task_id)): Extension<TaskId>,
) -> ApiResult<String> {
    if s.db().get_pref("screen_enabled")?.as_deref() == Some("false") {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Screen access is turned off in Settings -> Privacy.".into(),
        ));
    }
    let dir = s.paths.memory_resolved()?.join(SCREENS);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    // The folder ignores itself, so a screenshot is never committed, even in a memory made before it existed.
    std::fs::write(dir.join(".gitignore"), "*\n").context("writing the screenshots' .gitignore")?;
    let file = dir.join(format!("{}.png", uuid::Uuid::new_v4()));
    let run = tokio::process::Command::new(agents::program("GOGGINS_SPECTACLE", "spectacle"))
        .args(["-b", "-n", "-f", "-o"])
        .arg(&file)
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(SCREEN_TIMEOUT, run)
        .await
        .map_err(|_| anyhow!("Taking the screenshot did not finish within {} s.", SCREEN_TIMEOUT.as_secs()))?
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => anyhow!(
                "Looking at the screen needs spectacle, KDE's screenshot tool, on the computer that runs Goggins."
            ),
            _ => anyhow!("Could not run spectacle: {e}"),
        })?;
    if !out.status.success() || !file.is_file() {
        let err = format!(
            "spectacle could not take the screenshot: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        s.db().log(Some(&task_id), "screen", "failed", &err)?;
        return Err(ApiError(StatusCode::BAD_GATEWAY, err));
    }
    s.db().log(Some(&task_id), "screen", "looked", "")?;
    Ok(file.display().to_string())
}

#[derive(Deserialize)]
pub(super) struct TriageReq {
    source: String,
    id: String,
    decision: String,
    #[serde(default)]
    summary: String,
}

pub(super) async fn triage_agent(
    State(s): State<AppState>,
    Extension(TaskId(task_id)): Extension<TaskId>,
    Json(body): Json<TriageReq>,
) -> ApiResult<String> {
    let notif = {
        let db = s.db();
        let notif = triage::apply(&db, &body.source, &body.id, &body.decision, &body.summary)
            .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
        let detail = format!("{}:{} -> {}", body.source, body.id, body.decision);
        db.log(Some(&task_id), "triage", "classified", &detail)?;
        notif
    };
    Ok(match notif {
        Some(id) => format!("classified {} (notification {id})", body.decision),
        None => format!("classified {}", body.decision),
    })
}

#[derive(Deserialize)]
pub(super) struct EmailSelfReq {
    subject: String,
    body: String,
}

pub(super) async fn email_self_agent(
    State(s): State<AppState>,
    Extension(TaskId(task_id)): Extension<TaskId>,
    Json(body): Json<EmailSelfReq>,
) -> ApiResult<String> {
    let cfg = ingest::config::load(&s.paths)?
        .gmail
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "Gmail is not configured.".into()))?;
    ingest::gmail::send_self(&s.paths, &cfg, &body.subject, &body.body).await?;
    s.db()
        .log(Some(&task_id), "email", "sent_self", &body.subject)?;
    Ok("sent".into())
}

pub(super) async fn skill_list_agent(State(s): State<AppState>) -> ApiResult<String> {
    let list = skills::list(&s.paths)?;
    if list.is_empty() {
        return Ok("No skills installed.".into());
    }
    Ok(list
        .into_iter()
        .map(|m| format!("{} [{}] — {}", m.name, m.sensitivity, m.description))
        .collect::<Vec<_>>()
        .join("\n"))
}

#[derive(Deserialize)]
pub(super) struct SkillRunAgentReq {
    name: String,
    #[serde(default)]
    args: Vec<String>,
}

pub(super) async fn skill_run_agent(
    State(s): State<AppState>,
    Extension(TaskId(task_id)): Extension<TaskId>,
    Json(body): Json<SkillRunAgentReq>,
) -> ApiResult<String> {
    let p = s.paths.clone();
    let res = tokio::task::spawn_blocking(move || {
        let db = Db::open(&p.state_db)?;
        skills::run_through_gate(&p, &db, Some(&task_id), &body.name, &body.args)
    })
    .await
    .map_err(anyhow::Error::from)??;
    match res {
        skills::SkillRunResult::Ran {
            stdout,
            stderr,
            status,
        } => {
            if status != Some(0) {
                let detail = if stderr.trim().is_empty() {
                    stdout.trim().to_string()
                } else {
                    stderr.trim().to_string()
                };
                return Err(ApiError(StatusCode::BAD_GATEWAY, detail));
            }
            Ok(stdout)
        }
        skills::SkillRunResult::PendingApproval {
            approval_id,
            reason,
        } => Ok(format!("Pending approval {approval_id}: {reason}")),
    }
}

#[derive(Deserialize)]
pub(super) struct BuildAgentReq {
    need: String,
    #[serde(default = "default_build_mode")]
    mode: String,
}

fn default_build_mode() -> String {
    "auto".into()
}

pub(super) async fn build_agent(
    State(s): State<AppState>,
    Extension(TaskId(task_id)): Extension<TaskId>,
    Json(body): Json<BuildAgentReq>,
) -> ApiResult<String> {
    let (p, cancel) = (s.paths.clone(), s.live.begin(&task_id));
    let mode = builder::BuildMode::parse(&body.mode);
    let outcome = tokio::task::spawn_blocking(move || {
        let db = Db::open(&p.state_db)?;
        builder::build(&p, &db, Some(&task_id), &body.need, mode, &cancel)
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(outcome.summary)
}

#[derive(Deserialize)]
pub(super) struct NotifyAgentReq {
    #[serde(default = "default_alert_kind")]
    kind: String,
    title: String,
    body: String,
}

fn default_alert_kind() -> String {
    "alert".into()
}

pub(super) async fn notify_agent(
    State(s): State<AppState>,
    Extension(TaskId(task_id)): Extension<TaskId>,
    Json(body): Json<NotifyAgentReq>,
) -> ApiResult<String> {
    let kind = if body.kind == "call" { "call" } else { "alert" };
    let db = s.db();
    let id = db.add_notification(kind, &body.title, &body.body)?;
    db.log(Some(&task_id), "notify", kind, &body.title)?;
    Ok(id)
}
