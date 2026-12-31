use std::fs;

use axum::http::StatusCode;
use goggins::serve;
use serde_json::{Value, json};

mod common;
use common::*;

#[tokio::test]
async fn ask_then_wait_returns_answer() {
    let (_dir, state) = setup();
    serve::start_worker(state.clone()).unwrap();

    let id = ask(&state, "What did I do today?", &[]).await;
    let job = wait(&state, &id).await;
    assert_eq!(job["id"], id.as_str());
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(job["answer"], ANSWER);
    assert!(job["failure"].is_null());
}

#[tokio::test]
async fn missing_or_wrong_token_is_401() {
    let (_dir, state) = setup();
    let routes = [
        ("POST", "/ask"),
        ("GET", "/jobs/x"),
        ("GET", "/jobs?since=0"),
        ("GET", "/activity"),
        ("POST", "/undo/abcdef1"),
        ("GET", "/voice/model"),
        ("POST", "/voice/model"),
        ("POST", "/transcribe"),
        ("POST", "/speak/stream"),
    ];
    for (method, uri) in routes {
        for token in [None, Some("wrong")] {
            let body = Some(json!({ "text": "hi" }));
            let (status, _) = send(&state, method, uri, token, &[], body).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri} {token:?}");
        }
    }
    let (status, v) = send(&state, "GET", "/health", None, &[], None).await;
    assert_eq!((status, v), (StatusCode::OK, Value::String("ok".into())));
}

#[tokio::test]
async fn idempotency_key_returns_same_job() {
    let (_dir, state) = setup();
    serve::start_worker(state.clone()).unwrap();

    let key = [("Idempotency-Key", "k-1")];
    let first = ask(&state, "Log my run", &key).await;
    let second = ask(&state, "Log my run", &key).await;
    assert_eq!(first, second);
    assert_eq!(wait(&state, &first).await["status"], "done");
    assert_eq!(runs(&state), 1);
}

/// Review Focus 2: the daemon died while a task was running.
#[tokio::test]
async fn restart_reruns_unfinished_task() {
    let (_dir, state) = setup();
    let id = state
        .db()
        .create_task("Interrupted request", None, None)
        .unwrap();
    state.db().set_running(&id).unwrap();

    serve::start_worker(state.clone()).unwrap();
    let job = wait(&state, &id).await;
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(job["answer"], ANSWER);
    assert_eq!(runs(&state), 1);

    let log = activity(&state).await;
    let started = log
        .iter()
        .filter(|a| a["task_id"] == id.as_str() && a["action"] == "started")
        .count();
    assert_eq!(started, 1, "{log:?}");
    assert!(log.iter().any(|a| a["action"] == "requeued"), "{log:?}");
}

#[tokio::test]
async fn activity_lists_commit_and_scrub() {
    let (_dir, state) = setup();
    serve::start_worker(state.clone()).unwrap();

    let id = ask(&state, "WRITE-CARD please", &[]).await;
    assert_eq!(wait(&state, &id).await["status"], "done");

    let log = activity(&state).await;
    assert!(log.iter().any(|a| a["action"] == "committed"), "{log:?}");
    assert!(
        log.iter()
            .any(|a| a["action"] == "changed" && a["detail"] == "journal/card.md, runs.md"),
        "{log:?}"
    );
    assert!(
        log.iter()
            .any(|a| a["action"] == "removed" && a["detail"] == "card number in journal/card.md:1"),
        "{log:?}"
    );
    let card = fs::read_to_string(state.paths.memory.join("journal/card.md")).unwrap();
    assert!(!card.contains("4111"), "{card}");
}

#[tokio::test]
async fn undo_route_reverts_and_rejects_garbage() {
    let (_dir, state) = setup();
    serve::start_worker(state.clone()).unwrap();

    let id = ask(&state, "Log my run", &[]).await;
    assert_eq!(wait(&state, &id).await["status"], "done");
    let log = activity(&state).await;
    let commit = log.iter().find(|a| a["action"] == "committed").unwrap()["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(runs(&state), 1);

    let uri = format!("/undo/{commit}");
    let (status, v) = send(&state, "POST", &uri, Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v["commit"].as_str().is_some_and(|c| c != commit), "{v}");
    assert_eq!(runs(&state), 0);
    let log = activity(&state).await;
    assert!(
        log.iter()
            .any(|a| a["action"] == "undo" && a["detail"] == commit.as_str())
    );

    let (status, v) = send(&state, "POST", &uri, Some(TOKEN), &[], None).await;
    assert_eq!(
        (status, v.as_str()),
        (StatusCode::CONFLICT, Some("That change is already undone."))
    );
    let (status, _) = send(&state, "POST", "/undo/zzz", Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, v) = send(&state, "POST", "/undo/deadbeef", Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
    assert!(!v.as_str().unwrap().contains("git"), "{v}");
}

#[tokio::test]
async fn ask_with_history_reaches_the_coordinator_and_jobs_lists_chat_tasks() {
    let (_dir, state) = setup();
    serve::start_worker(state.clone()).unwrap();

    let body = json!({
        "text": "What is my name?",
        "history": [{ "role": "human", "text": "My name is Sam" }, { "role": "agent", "text": "Got it." }],
    });
    let headers = [("Idempotency-Key", "chat-1")];
    let (status, v) = send(&state, "POST", "/ask", Some(TOKEN), &headers, Some(body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(wait(&state, &id).await["answer"], "Noted, Sam.");
    let unkeyed = ask(&state, "No key", &[]).await;
    wait(&state, &unkeyed).await;

    let (status, jobs) = send(&state, "GET", "/jobs?since=0", Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK, "{jobs}");
    let jobs = jobs.as_array().unwrap();
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    let job = &jobs[0];
    assert_eq!(
        (job["id"].as_str(), job["key"].as_str()),
        (Some(id.as_str()), Some("chat-1"))
    );
    assert_eq!(
        (job["request"].as_str(), job["status"].as_str()),
        (Some("What is my name?"), Some("done"))
    );
    assert_eq!(job["answer"], "Noted, Sam.");
    assert!(job["created"].as_i64().is_some_and(|t| t > 0), "{job}");
    let (_, later) = send(
        &state,
        "GET",
        "/jobs?since=99999999999",
        Some(TOKEN),
        &[],
        None,
    )
    .await;
    assert_eq!(later, json!([]));
}

#[tokio::test]
async fn memory_routes_list_and_read_only_inside_the_repository() {
    let (dir, state) = setup();
    fs::write(state.paths.memory.join("core.md"), "goal: ship").unwrap();
    fs::write(dir.path().join("secret.md"), "outside").unwrap();

    let (status, list) = send(&state, "GET", "/memory", Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let list: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(list.contains(&"core.md"), "{list:?}");
    assert!(
        list.iter()
            .all(|f| f.ends_with(".md") && !f.starts_with(".git"))
    );

    let (status, text) = send(&state, "GET", "/memory/core.md", Some(TOKEN), &[], None).await;
    assert_eq!((status, text), (StatusCode::OK, json!("goal: ship")));
    for bad in [
        "/memory/../../secret.md",
        "/memory/%2e%2e/%2e%2e/secret.md",
        "/memory/.git/HEAD",
    ] {
        let (status, _) = send(&state, "GET", bad, Some(TOKEN), &[], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{bad}");
    }
    let (status, _) = send(&state, "GET", "/memory", None, &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn serve_refuses_non_loopback_address() {
    let (_dir, state) = setup();
    let err = serve::serve(state.paths.clone(), "0.0.0.0:7717".parse().unwrap())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("loopback"), "{err:#}");
}

#[tokio::test]
async fn catalog_and_settings_round_trip() {
    let (_dir, state) = setup();
    let (status, cat) = send(&state, "GET", "/catalog", Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK, "{cat}");
    assert_eq!(
        cat["subscriptions"][0]["models"],
        json!(["gemini-4-hydrogen-high", "claude-opus-5-5-high"])
    );
    assert_eq!(
        cat["subscriptions"][0]["labels"],
        json!({"gemini-4-hydrogen-high": "H", "claude-opus-5-5-high": "O"})
    );
    assert_eq!(cat["subscriptions"][1]["labels"]["opus"], json!("Opus"));
    assert_eq!(
        cat["subscriptions"][1]["efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(
        cat["subscriptions"][1]["model_efforts"]["claude-haiku-4-5"],
        json!([])
    );
    assert_eq!(
        cat["roles"][0],
        json!({"role": "coordinator", "label": "Coordinator", "subscriptions": ["agy", "claude"], "max_chain": 1})
    );

    let (status, defaults) = send(&state, "GET", "/settings", Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        defaults["roles"][2]["chain"][0],
        json!({"subscription": "claude", "model": "opus", "effort": "high"})
    );

    let mut wanted = defaults.clone();
    wanted["roles"][0]["chain"] =
        json!([{"subscription": "claude", "model": "opus", "effort": "high"}]);
    wanted["roles"][2]["chain"] = json!([
        {"subscription": "agy", "model": "claude-opus-5-5-high"},
        {"subscription": "claude", "model": "sonnet", "effort": "max"}
    ]);
    let (status, saved) = send(
        &state,
        "PUT",
        "/settings",
        Some(TOKEN),
        &[],
        Some(wanted.clone()),
    )
    .await;
    assert_eq!((status, &saved), (StatusCode::OK, &wanted));
    let (_, read) = send(&state, "GET", "/settings", Some(TOKEN), &[], None).await;
    assert_eq!(read, wanted);

    let mut bad = wanted.clone();
    bad["roles"][0]["chain"][0] = json!({"subscription": "agy", "model": "gemini-4-neon-high"});
    let (status, err) = send(&state, "PUT", "/settings", Some(TOKEN), &[], Some(bad)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        err.as_str()
            .is_some_and(|e| e.contains("gemini-4-neon-high")),
        "{err}"
    );
    let (status, _) = send(
        &state,
        "PUT",
        "/settings",
        Some(TOKEN),
        &[],
        Some(json!({"roles": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, read) = send(&state, "GET", "/settings", Some(TOKEN), &[], None).await;
    assert_eq!(read, wanted);

    let (status, _) = send(&state, "GET", "/settings", None, &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let mut no_effort = wanted.clone();
    no_effort["roles"][0]["chain"] =
        json!([{"subscription": "claude", "model": "claude-haiku-4-5"}]);
    let (status, saved) = send(
        &state,
        "PUT",
        "/settings",
        Some(TOKEN),
        &[],
        Some(no_effort.clone()),
    )
    .await;
    assert_eq!((status, &saved), (StatusCode::OK, &no_effort));
}

#[tokio::test]
async fn voice_model_status_and_transcribe_validation() {
    let (_dir, state) = setup();

    let (status, body) = send(&state, "GET", "/voice/model", Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "installed": false, "downloading": false, "percent": 0 })
    );

    for bad in ["not valid base64!!!", "abc", "ab=c", "AA==", "AAAA"] {
        let (status, msg) = send(
            &state,
            "POST",
            "/transcribe",
            Some(TOKEN),
            &[],
            Some(json!({ "pcm16": bad })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "input={bad}: {msg}");
    }

    // 5 minutes + 1 sample at 16 kHz PCM16 = 9_600_002 bytes -> 413 Payload Too Large.
    let too_long = format!("{}AAA=", "A".repeat(12_800_000));
    let (status, _) = send(
        &state,
        "POST",
        "/transcribe",
        Some(TOKEN),
        &[],
        Some(json!({ "pcm16": too_long })),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    // Valid audio (and exact 5-minute boundary) without a model -> 409 Conflict.
    for valid in ["AAA=".to_string(), "A".repeat(12_800_000)] {
        let (status, msg) = send(
            &state,
            "POST",
            "/transcribe",
            Some(TOKEN),
            &[],
            Some(json!({ "pcm16": valid })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{msg}");
        assert!(!msg.as_str().unwrap_or_default().is_empty());
    }
}

#[tokio::test]
async fn running_job_shows_its_steps_and_stop_drops_its_changes() {
    let (_dir, state) = setup();
    serve::start_worker(state.clone()).unwrap();
    let id = ask(&state, "SLOW request", &[]).await;

    let uri = format!("/jobs/{id}?wait=25&after=0");
    let (status, job) = send(&state, "GET", &uri, Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["status"], "running", "{job}");
    let step = &job["live"]["steps"][0];
    assert_eq!(step["label"], "Searching memory for sleep");
    assert!(step["input"].is_null(), "the poll carries step details");
    let steps_uri = format!("/jobs/{id}/steps");
    let (_, steps) = send(&state, "GET", &steps_uri, Some(TOKEN), &[], None).await;
    assert_eq!(steps[0]["input"], "goggins search sleep");

    let stop = format!("/jobs/{id}/stop");
    let (status, _) = send(&state, "POST", &stop, Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let started = std::time::Instant::now();
    let job = wait(&state, &id).await;
    assert!(started.elapsed().as_secs() < 5, "stop must kill the run");
    assert_eq!(job["status"], "failed", "{job}");
    assert_eq!(job["failure"], goggins::coordinator::STOPPED);
    assert!(job["live"].is_null());
    assert_eq!(job["work"], "Searched 1 time");
    let (_, steps) = send(&state, "GET", &steps_uri, Some(TOKEN), &[], None).await;
    assert_eq!(steps[0]["state"], "failed", "still running once stopped");
    let core = fs::read_to_string(state.paths.memory.join("core.md")).unwrap();
    assert!(!core.contains("half"), "{core}");

    let (status, v) = send(&state, "POST", &stop, Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(v, "That request already finished.");
}

#[tokio::test]
async fn queued_job_stops_before_it_starts() {
    let (_dir, state) = setup();
    let id = ask(&state, "Never runs", &[]).await;

    let (status, job) = send(
        &state,
        "POST",
        &format!("/jobs/{id}/stop"),
        Some(TOKEN),
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["status"], "failed");
    assert_eq!(job["failure"], "Stopped before it started.");
    assert!(state.db().set_running(&id).is_err());

    let (status, _) = send(&state, "POST", "/jobs/nope/stop", Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn speak_refuses_empty_or_long_text() {
    let (_dir, state) = setup();
    for text in ["  ".to_owned(), "a".repeat(601)] {
        let body = json!({ "text": text });
        let (status, v) = send(&state, "POST", "/speak", Some(TOKEN), &[], Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v, "Send between 1 and 600 characters to speak.");
    }
}

#[tokio::test]
async fn speak_stream_refuses_empty_or_long_text() {
    let (_dir, state) = setup();
    for text in ["  ".to_owned(), "a".repeat(4001)] {
        let body = json!({ "text": text });
        let (status, v) =
            send(&state, "POST", "/speak/stream", Some(TOKEN), &[], Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v, "Send between 1 and 4000 characters to speak.");
    }
}
