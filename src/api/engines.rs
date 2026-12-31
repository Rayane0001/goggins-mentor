//! Engines: the subscriptions' quota, their live models, and who answers with which.

use super::*;

pub(super) fn bad_gateway(m: String) -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, m)
}

/// Run the agy CLI outside the sandbox for a read-only report, killed after `secs`.
pub(super) async fn agy(args: &[&str], secs: u64) -> ApiResult<std::process::Output> {
    let run = tokio::process::Command::new(agents::program("GOGGINS_AGY", "agy"))
        .args(args)
        .current_dir(std::env::temp_dir())
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    tokio::time::timeout(Duration::from_secs(secs), run)
        .await
        .map_err(|_| bad_gateway(format!("agy {} timed out", args.join(" "))))?
        .map_err(|e| bad_gateway(format!("running agy: {e}")))
}

/// The agy subscription quota groups, as reported by `agy -p /usage`.
/// Empty when agy is not installed.
pub(super) async fn usage() -> ApiResult<Json<Value>> {
    if !agents::installed("GOGGINS_AGY", "agy") {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let out = agy(&["-p", "/usage", "--output-format", "json"], 75).await?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let report: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| bad_gateway(format!("agy /usage: {}", stderr.trim())))?;
    let groups = report.pointer("/command/data/groups").cloned();
    Ok(Json(groups.ok_or_else(|| {
        bad_gateway("agy /usage reported no quota".into())
    })?))
}

/// Query Claude Code's live model and effort catalog via `stream-json` `initialize` control request.
pub(super) async fn claude_models() -> Result<Vec<settings::DiscoveredModel>, String> {
    use tokio::io::AsyncWriteExt;
    let mut child = tokio::process::Command::new(agents::program("GOGGINS_CLAUDE", "claude"))
        .args([
            "-p",
            "--verbose",
            "--setting-sources",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ])
        .current_dir(std::env::temp_dir())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("running claude: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let req = b"{\"type\":\"control_request\",\"request_id\":\"1\",\"request\":{\"subtype\":\"initialize\"}}\n";
        let _ = stdin.write_all(req).await;
        let _ = stdin.shutdown().await;
    }
    let out = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
        .await
        .map_err(|_| "claude model discovery timed out".to_string())?
        .map_err(|e| format!("waiting for claude: {e}"))?;
    let models = settings::parse_claude_models(&String::from_utf8_lossy(&out.stdout));
    if models.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("claude listed no models: {}", err.trim()));
    }
    Ok(models)
}

/// The live catalog from both `agy models` and Claude Code's `initialize` response.
pub(super) async fn load_catalog() -> ApiResult<Catalog> {
    let (agy_res, claude_res) = tokio::join!(agy(&["models"], 30), claude_models());
    let agy_models = match agy_res {
        Ok(out) => {
            let models = settings::parse_agy_models(&String::from_utf8_lossy(&out.stdout));
            if models.is_empty() {
                eprintln!(
                    "agy models listed nothing: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            models
        }
        Err(e) => {
            eprintln!("agy models failed: {}", e.1);
            Vec::new()
        }
    };
    let claude_list = match claude_res {
        Ok(models) => models,
        Err(err) => {
            eprintln!("{err}");
            Vec::new()
        }
    };
    if agy_models.is_empty() && claude_list.is_empty() {
        return Err(bad_gateway(
            "Goggins could not get the model list from agy or claude. Check that at least one CLI is signed in on your computer, then try again.".into(),
        ));
    }
    Ok(settings::catalog(agy_models, claude_list))
}

pub(super) async fn catalog() -> ApiResult<Json<Catalog>> {
    Ok(Json(load_catalog().await?))
}

pub(super) async fn settings_get(State(s): State<AppState>) -> ApiResult<Json<Settings>> {
    Ok(Json(s.db().settings()?))
}

pub(super) async fn settings_put(
    State(s): State<AppState>,
    body: Result<Json<Settings>, JsonRejection>,
) -> ApiResult<Json<Settings>> {
    let Json(body) = body.map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.body_text()))?;
    let saved = s.db().settings()?;
    settings::validate(&body, &load_catalog().await?, &saved)
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e))?;
    let db = s.db();
    db.save_settings(&body)?;
    db.log(None, "user", "settings", "engines changed")?;
    Ok(Json(db.settings()?))
}
