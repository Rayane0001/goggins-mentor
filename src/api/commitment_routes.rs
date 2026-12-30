//! The commitments shown on Today: list them, and mark one kept or open again.

use std::fs;
use std::sync::PoisonError;

use anyhow::Context;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ApiError, ApiResult, AppState};
use crate::markdown::{format_date, today_days};
use crate::paths::Paths;
use crate::{commitments, index, memory};

fn read(p: &Paths) -> anyhow::Result<String> {
    fs::read_to_string(p.memory.join("commitments.md")).context("reading commitments.md")
}

fn view(content: &str) -> Value {
    let items: Vec<Value> = commitments::parse(content)
        .into_iter()
        .map(|c| {
            json!({
                "line": c.line,
                "status": c.status,
                "text": c.text,
                "due": c.due.map(format_date),
                "closed": c.closed.map(format_date),
            })
        })
        .collect();
    json!({ "today": format_date(today_days()), "items": items })
}

pub(super) async fn commitments_get(State(s): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(view(&read(&s.paths)?)))
}

#[derive(Deserialize)]
pub(super) struct KeptReq {
    line: usize,
    text: String,
    kept: bool,
}

pub(super) async fn commitments_post(
    State(s): State<AppState>,
    Json(body): Json<KeptReq>,
) -> ApiResult<Json<Value>> {
    let (p, lock, text) = (s.paths.clone(), s.memory_lock.clone(), body.text.clone());
    let done = tokio::task::spawn_blocking(move || -> anyhow::Result<Option<(String, bool)>> {
        let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let before = read(&p)?;
        let Some(after) =
            commitments::set_kept(&before, body.line, &body.text, body.kept, today_days())
        else {
            return Ok(None);
        };
        if after == before {
            return Ok(Some((after, false)));
        }
        memory::commit(&p, "changes made outside a request")?;
        fs::write(p.memory.join("commitments.md"), &after).context("writing commitments.md")?;
        memory::commit(
            &p,
            if body.kept {
                "commitment kept"
            } else {
                "commitment reopened"
            },
        )?;
        index::update(&p)?;
        Ok(Some((after, true)))
    })
    .await
    .map_err(anyhow::Error::from)??;
    let Some((content, changed)) = done else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "That commitment changed since this screen loaded. Refresh and try again.".into(),
        ));
    };
    if changed {
        s.db().log(
            None,
            "user",
            if body.kept { "kept" } else { "reopened" },
            &text,
        )?;
    }
    Ok(Json(view(&content)))
}
