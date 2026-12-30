//! Scheduled requests: list, add, pause, run now, remove.

use super::*;
use crate::db::Schedule;
use crate::schedule;

pub(super) async fn schedules_get(State(s): State<AppState>) -> ApiResult<Json<Vec<Schedule>>> {
    Ok(Json(s.db().schedules()?))
}

#[derive(Deserialize)]
pub(super) struct NewSchedule {
    title: String,
    /// A systemd calendar expression, in this computer's time.
    calendar: String,
    prompt: String,
}

pub(super) async fn schedules_post(
    State(s): State<AppState>,
    Json(body): Json<NewSchedule>,
) -> ApiResult<(StatusCode, Json<Schedule>)> {
    let db = s.db();
    let added = schedule::add(&db, &body.title, &body.calendar, &body.prompt)
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    db.log(None, "schedule", "added", &added.title)?;
    Ok((StatusCode::CREATED, Json(added)))
}

fn find(db: &Db, id: &str) -> ApiResult<Schedule> {
    db.schedule(id)?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no schedule {id}")))
}

#[derive(Deserialize)]
pub(super) struct Enabled {
    enabled: bool,
}

pub(super) async fn schedule_put(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Enabled>,
) -> ApiResult<Json<Schedule>> {
    let db = s.db();
    let found = find(&db, &id)?;
    // Paused for a while, it goes on from now instead of running what it missed.
    let next = schedule::next(&found.calendar)?;
    if body.enabled && next.is_none() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Its only time is past.".into(),
        ));
    }
    db.set_schedule(&id, body.enabled, next)?;
    Ok(Json(find(&db, &id)?))
}

pub(super) async fn schedule_run(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let task = {
        let db = s.db();
        schedule::run_now(&db, &find(&db, &id)?)?
    };
    s.wake.notify_one();
    Ok((StatusCode::ACCEPTED, Json(json!({ "id": task }))))
}

pub(super) async fn schedule_remove(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let db = s.db();
    let found = find(&db, &id)?;
    db.remove_schedule(&id)?;
    db.log(None, "schedule", "removed", &found.title)?;
    Ok(Json(json!({ "removed": id })))
}
