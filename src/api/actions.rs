//! Approvals, skills and the Builder.

use super::*;

#[derive(Deserialize, Default)]
pub(super) struct ApprovalsQuery {
    #[serde(default)]
    pending: bool,
}

pub(super) async fn approvals_list(
    State(s): State<AppState>,
    Query(q): Query<ApprovalsQuery>,
) -> ApiResult<Json<Vec<Approval>>> {
    Ok(Json(s.db().list_approvals(q.pending)?))
}

#[derive(Deserialize)]
pub(super) struct ApprovalDecision {
    decision: String,
}

pub(super) async fn approvals_decide(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ApprovalDecision>,
) -> ApiResult<Json<Approval>> {
    let approval = s
        .db()
        .get_approval(&id)?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no approval {id}")))?;
    if approval.status != "pending" {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!("Approval {id} is already {}.", approval.status),
        ));
    }
    match body.decision.trim().to_ascii_lowercase().as_str() {
        "deny" => {
            let db = s.db();
            db.set_approval_status(&id, "denied", Some("Denied by user."))?;
            db.log(approval.task_id.as_deref(), "user", "denied", &id)?;
            Ok(Json(db.get_approval(&id)?.expect("approval exists")))
        }
        "approve" => {
            {
                let db = s.db();
                db.set_approval_status(&id, "approved", None)?;
                db.log(approval.task_id.as_deref(), "user", "approved", &id)?;
            }
            let p = s.paths.clone();
            let updated = tokio::task::spawn_blocking(move || {
                let db = Db::open(&p.state_db)?;
                if approval.kind == "gate_edit" {
                    builder::apply_approved_gate_edit(&p, &db, &approval)
                } else {
                    skills::execute_approved_skill(&p, &db, &approval)
                }
            })
            .await
            .map_err(anyhow::Error::from)??;
            Ok(Json(updated))
        }
        other => Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("invalid decision {other:?}: expected approve or deny"),
        )),
    }
}

pub(super) async fn skills_list(
    State(s): State<AppState>,
) -> ApiResult<Json<Vec<crate::gate::SkillManifest>>> {
    Ok(Json(skills::list(&s.paths)?))
}

#[derive(Deserialize, Default)]
pub(super) struct SkillRunReq {
    #[serde(default)]
    args: Vec<String>,
}

pub(super) async fn skills_run(
    State(s): State<AppState>,
    Path(name): Path<String>,
    body: Option<Json<SkillRunReq>>,
) -> ApiResult<Json<Value>> {
    let args = body.map(|Json(b)| b.args).unwrap_or_default();
    let p = s.paths.clone();
    let res = tokio::task::spawn_blocking(move || {
        let db = Db::open(&p.state_db)?;
        skills::run_through_gate(&p, &db, None, &name, &args)
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(Json(match res {
        skills::SkillRunResult::Ran {
            stdout,
            stderr,
            status,
        } => json!({ "status": "ran", "exit": status, "stdout": stdout, "stderr": stderr }),
        skills::SkillRunResult::PendingApproval {
            approval_id,
            reason,
        } => json!({ "status": "pending_approval", "approval_id": approval_id, "reason": reason }),
    }))
}

#[derive(Deserialize)]
pub(super) struct BuildReq {
    need: String,
    #[serde(default = "default_mode")]
    mode: String,
}

pub(super) fn default_mode() -> String {
    "auto".into()
}

pub(super) async fn build_post(
    State(s): State<AppState>,
    Json(body): Json<BuildReq>,
) -> ApiResult<Json<builder::BuildOutcome>> {
    let p = s.paths.clone();
    let mode = builder::BuildMode::parse(&body.mode);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let outcome = tokio::task::spawn_blocking(move || {
        let db = Db::open(&p.state_db)?;
        builder::build(&p, &db, None, &body.need, mode, &cancel)
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(Json(outcome))
}
