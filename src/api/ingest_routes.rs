//! Bringing sources in, and mail to oneself.

use super::*;

#[derive(Deserialize, Default)]
pub(super) struct IngestReq {
    source: Option<String>,
}

pub(super) async fn ingest_post(
    State(s): State<AppState>,
    body: Option<Json<IngestReq>>,
) -> ApiResult<Json<ingest::IngestSummary>> {
    let only = body.and_then(|Json(b)| b.source);
    let summary = ingest::run(&s.paths, s.db.clone(), s.memory_lock.clone(), only.as_deref()).await?;
    if summary.new_items > 0 {
        let db = s.db();
        if let Some(prompt) = triage::prepare_prompt(&db)? {
            let tid = db.create_task_with_source(&prompt, None, None, "triage")?;
            db.log(Some(&tid), "triage", "queued", &format!("{} items", summary.new_items))?;
            drop(db);
            s.wake.notify_one();
        }
    }
    Ok(Json(summary))
}

#[derive(Deserialize)]
pub(super) struct IngestFileReq {
    kind: String,
    path: String,
    title: Option<String>,
}

pub(super) async fn ingest_file_post(
    State(s): State<AppState>,
    Json(body): Json<IngestFileReq>,
) -> ApiResult<Json<ingest::IngestSummary>> {
    let target = std::path::Path::new(&body.path);
    if !target.is_file() && !target.is_dir() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("path not found: {}", body.path),
        ));
    }
    let summary = ingest::ingest_file(
        &s.paths,
        s.db.clone(),
        s.memory_lock.clone(),
        &s.voice,
        &body.kind,
        target,
        body.title.as_deref(),
    )
    .await?;
    if summary.new_items > 0 {
        let db = s.db();
        if let Some(prompt) = triage::prepare_prompt(&db)? {
            let tid = db.create_task_with_source(&prompt, None, None, "triage")?;
            db.log(
                Some(&tid),
                "triage",
                "queued",
                &format!("{} items", summary.new_items),
            )?;
            drop(db);
            s.wake.notify_one();
        }
    }
    Ok(Json(summary))
}

#[derive(Deserialize)]
pub(super) struct EmailSelfReq {
    subject: String,
    body: String,
}

pub(super) async fn email_self_post(
    State(s): State<AppState>,
    Json(body): Json<EmailSelfReq>,
) -> ApiResult<Json<Value>> {
    let cfg = ingest::config::load(&s.paths)?
        .gmail
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "Gmail is not configured in sources.toml.".into()))?;
    ingest::gmail::send_self(&s.paths, &cfg, &body.subject, &body.body).await?;
    s.db().log(None, "email", "sent_self", &body.subject)?;
    Ok(Json(json!({ "sent": true })))
}
