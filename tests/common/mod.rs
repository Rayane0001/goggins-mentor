//! Shared by the API test files: a fake agy and claude, a fresh daemon state, and request helpers.
#![allow(dead_code)]

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::sync::OnceLock;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header::AUTHORIZATION};
use goggins::api::{self, AppState};
use goggins::memory;
use goggins::paths::Paths;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

pub const TOKEN: &str = "test-token";
pub const ANSWER: &str = "Noted. See runs.md:1";

/// One fake agy for every test: lists two models for `agy models`, counts runs in
/// `runs.md`, writes a card number on WRITE-CARD, shows a step then hangs on SLOW, answers its own arguments on SHOW-CALL, and fails on FAIL-SCOUT (the prompt is `$2`).
pub const FAKE_AGY: &str = "#!/bin/sh
# The Coordinator reads stream-json; the Scout reads plain text.
case \" $* \" in *' stream-json '*) say() { jq -nc --arg r \"$1\" '{event:\"result\",result:{status:\"SUCCESS\",response:$r}}'; };; *) say() { echo \"$1\"; };; esac
[ \"$1\" = models ] && { echo 'Fetching available models...'; printf 'gemini-4-hydrogen-high\\tH\\nclaude-opus-5-5-high\\tO\\n'; exit 0; }
echo run >> runs.md
case \"$2\" in *WRITE-CARD*) echo 'card 4111 1111 1111 1111' > journal/card.md;; esac
case \"$2\" in *'Earlier in this conversation'*'User: My name is Sam'*) say 'Noted, Sam.'; exit 0;; esac
case \"$2\" in *SLOW*) echo half >> core.md; jq -nc '{event:\"step_update\",step_update:{step_index:1,state:\"ACTIVE\",step_type:\"tool\",tool_info:{name:\"run_command\",parameters:{CommandLine:\"goggins search sleep\"}}}}'; sleep 10;; esac
case \"$2\" in *SHOW-CALL*) jq -nc '{event:\"init\",conversation_id:\"conv-1\"}'; say \"$*\"; exit 0;; esac
case \"$2\" in *TAKE-SCREEN*) mkdir -p .screens && echo png > .screens/a.png;; esac
case \"$2\" in *FAIL-SCOUT*) echo 'scout exploded' >&2; exit 1;; esac
say 'Noted. See runs.md:1'
";

pub const FAKE_CLAUDE: &str = "#!/bin/sh
case \" $* \" in
  *'--input-format stream-json'*)
    cat >/dev/null
    printf '{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"1\",\"response\":{\"models\":[{\"value\":\"default\",\"displayName\":\"Default\",\"supportsEffort\":true,\"supportedEffortLevels\":[\"low\",\"medium\",\"high\"]},{\"value\":\"opus\",\"displayName\":\"Opus\",\"supportsEffort\":true,\"supportedEffortLevels\":[\"low\",\"medium\",\"high\",\"xhigh\",\"max\"]},{\"value\":\"sonnet\",\"displayName\":\"Sonnet\",\"supportsEffort\":true,\"supportedEffortLevels\":[\"low\",\"medium\",\"high\",\"xhigh\",\"max\"]},{\"value\":\"fable\",\"displayName\":\"Fable\",\"supportsEffort\":true,\"supportedEffortLevels\":[\"low\",\"medium\",\"high\",\"xhigh\",\"max\"]},{\"value\":\"claude-haiku-4-5\",\"displayName\":\"Haiku 4.5\",\"supportsEffort\":false}]}}}\\n'
    exit 0
    ;;
esac
printf '{\"is_error\":false,\"result\":\"Cut scope and ship.\"}\\n'
";

static AGENT_DIR: OnceLock<TempDir> = OnceLock::new();

pub fn setup() -> (TempDir, AppState) {
    AGENT_DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        for (name, body, var) in [
            ("fake-agy.sh", FAKE_AGY, "GOGGINS_AGY"),
            ("fake-claude.sh", FAKE_CLAUDE, "GOGGINS_CLAUDE"),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
            unsafe { std::env::set_var(var, &path) };
        }
        dir
    });
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    let state = AppState::open(p, TOKEN.into()).unwrap();
    (dir, state)
}

pub fn runs(state: &AppState) -> usize {
    fs::read_to_string(state.paths.memory.join("runs.md")).map_or(0, |s| s.lines().count())
}

pub async fn send(
    state: &AppState,
    method: &str,
    uri: &str,
    token: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header(AUTHORIZATION, format!("Bearer {t}"));
    }
    for &(k, v) in headers {
        req = req.header(k, v);
    }
    let req = match body {
        Some(b) => req
            .header("content-type", "application/json")
            .body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    };
    let resp = api::router(state.clone())
        .oneshot(req.unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
    (status, value)
}

pub async fn ask(state: &AppState, text: &str, headers: &[(&str, &str)]) -> String {
    let body = json!({ "text": text });
    let (status, v) = send(state, "POST", "/ask", Some(TOKEN), headers, Some(body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    v["id"].as_str().unwrap().to_string()
}

pub async fn wait(state: &AppState, id: &str) -> Value {
    let uri = format!("/jobs/{id}?wait=25");
    let (status, v) = send(state, "GET", &uri, Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v
}

pub async fn activity(state: &AppState) -> Vec<Value> {
    let (status, v) = send(state, "GET", "/activity?since=0", Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v.as_array().unwrap().clone()
}
