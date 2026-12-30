//! The Coordinator's sandbox routes, reached with its task token.
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use axum::http::StatusCode;
use goggins::serve;
use serde_json::json;

mod common;
use common::*;

/// Review Focus 1: a task token is refused on every non-agent route and works on agent routes.
#[tokio::test]
async fn task_token_only_on_agent_routes() {
    let (_dir, state) = setup();
    let id = state
        .db()
        .create_task("strategy check", None, None)
        .unwrap();
    let task_token = state.db().set_running(&id).unwrap();
    assert_eq!(task_token.len(), 64);
    assert!(task_token.bytes().all(|b| b.is_ascii_hexdigit()));

    let forbidden = [
        ("POST", "/ask", Some(json!({ "text": "hi" }))),
        ("GET", "/jobs/x", None),
        ("GET", "/activity", None),
        ("POST", "/undo/abcdef1", None),
        ("GET", "/memory", None),
        ("GET", "/memory/core.md", None),
        ("GET", "/usage", None),
    ];
    for (method, uri, body) in forbidden {
        let (status, _) = send(&state, method, uri, Some(&task_token), &[], body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
    }

    fs::create_dir_all(state.paths.memory.join("dossiers")).unwrap();
    fs::write(state.paths.memory.join("dossiers/q.md"), "Should I pivot?").unwrap();
    let (status, v) = send(
        &state,
        "POST",
        "/agents/strategist",
        Some(&task_token),
        &[],
        Some(json!({ "dossier": "dossiers/q.md" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v, json!("Engine: claude opus\nCut scope and ship."));

    let log = activity(&state).await;
    assert!(
        log.iter().any(|a| a["task_id"] == id.as_str()
            && a["actor"] == "strategist"
            && a["action"] == "answered"
            && a["detail"] == "claude opus"),
        "{log:?}"
    );
    assert!(!json!(log).to_string().contains(&task_token));
}

/// Review Focus 2: once a task finishes, its token is rejected with 401.
#[tokio::test]
async fn token_dies_with_its_task() {
    let (_dir, state) = setup();
    let id = state.db().create_task("short task", None, None).unwrap();
    let task_token = state.db().set_running(&id).unwrap();

    let (status, _) = send(
        &state,
        "POST",
        "/agents/scout",
        Some(&task_token),
        &[],
        Some(json!({ "question": "alive?" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    state.db().finish(&id, Some("done"), None).unwrap();
    assert_eq!(state.db().task_for_token(&task_token).unwrap(), None);

    for (uri, body) in [
        ("/agents/scout", json!({ "question": "still alive?" })),
        ("/agents/strategist", json!({ "dossier": "core.md" })),
    ] {
        let (status, _) = send(&state, "POST", uri, Some(&task_token), &[], Some(body)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

#[tokio::test]
async fn scout_route_returns_answer_and_logs() {
    let (_dir, state) = setup();
    let id = state.db().create_task("lookup", None, None).unwrap();
    let task_token = state.db().set_running(&id).unwrap();

    let (status, v) = send(
        &state,
        "POST",
        "/agents/scout",
        Some(&task_token),
        &[],
        Some(json!({ "question": "latest rust release" })),
    )
    .await;
    assert_eq!((status, v), (StatusCode::OK, json!(ANSWER)));

    let (status, err) = send(
        &state,
        "POST",
        "/agents/scout",
        Some(&task_token),
        &[],
        Some(json!({ "question": "FAIL-SCOUT" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{err}");
    assert!(
        err.as_str().is_some_and(|s| s.contains("scout exploded")),
        "{err}"
    );

    let log = activity(&state).await;
    assert!(
        log.iter().any(|a| a["task_id"] == id.as_str()
            && a["actor"] == "scout"
            && a["action"] == "answered"
            && a["detail"] == "agy gemini-4-hydrogen-high"),
        "{log:?}"
    );
    assert!(
        log.iter().any(|a| a["task_id"] == id.as_str()
            && a["actor"] == "scout"
            && a["action"] == "failed"
            && a["detail"]
                .as_str()
                .is_some_and(|d| d.contains("scout exploded"))),
        "{log:?}"
    );
    assert!(!json!(log).to_string().contains(&task_token));
}

#[tokio::test]
async fn api_token_refused_on_agent_routes() {
    let (_dir, state) = setup();
    let id = state.db().create_task("active", None, None).unwrap();
    let _task_token = state.db().set_running(&id).unwrap();

    for (uri, body) in [
        ("/agents/scout", json!({ "question": "hi" })),
        ("/agents/strategist", json!({ "dossier": "core.md" })),
    ] {
        for token in [Some(TOKEN), None, Some("wrong")] {
            let (status, _) = send(&state, "POST", uri, token, &[], Some(body.clone())).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri} {token:?}");
        }
    }
}

#[tokio::test]
async fn screen_route_captures_into_ignored_memory_and_the_task_end_removes_it() {
    let (dir, state) = setup();
    let id = state.db().create_task("look", None, None).unwrap();
    let task_token = state.db().set_running(&id).unwrap();
    let spectacle = dir.path().join("spectacle.sh");
    let use_spectacle = |body: &str| {
        fs::write(&spectacle, body).unwrap();
        fs::set_permissions(&spectacle, Permissions::from_mode(0o755)).unwrap();
        unsafe { std::env::set_var("GOGGINS_SPECTACLE", &spectacle) };
    };

    // spectacle -b -n -f -o <file>
    use_spectacle("#!/bin/sh\necho png > \"$5\"\n");
    let (status, v) = send(
        &state,
        "POST",
        "/agents/screen",
        Some(&task_token),
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let shot = std::path::PathBuf::from(v.as_str().unwrap());
    assert!(shot.starts_with(state.paths.memory_resolved().unwrap().join(".screens")));
    assert_eq!(fs::read_to_string(&shot).unwrap(), "png\n");
    let git = Command::new("git")
        .arg("-C")
        .arg(&state.paths.memory)
        .args(["status", "--porcelain", "-uall"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&git.stdout),
        "",
        "a screenshot shows in git"
    );

    use_spectacle("#!/bin/sh\necho 'no screen' >&2\nexit 3\n");
    let (status, v) = send(
        &state,
        "POST",
        "/agents/screen",
        Some(&task_token),
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(v.as_str().is_some_and(|s| s.contains("no screen")), "{v}");
    let log = activity(&state).await;
    for action in ["looked", "failed"] {
        assert!(
            log.iter().any(|a| a["task_id"] == id.as_str()
                && a["actor"] == "screen"
                && a["action"] == action),
            "{log:?}"
        );
    }

    // A request whose session left a screenshot behind ends without it.
    serve::start_worker(state.clone()).unwrap();
    let id = ask(&state, "TAKE-SCREEN", &[]).await;
    assert_eq!(wait(&state, &id).await["status"], "done");
    assert!(!state.paths.memory.join(".screens").exists());
}
