use std::fs;
use std::time::Instant;

use axum::http::StatusCode;
use base64::prelude::{BASE64_STANDARD, Engine};
use goggins::markdown::{format_date, today_days};
use serde_json::json;

mod common;
use common::{TOKEN, send};

#[tokio::test]
async fn capture_is_idempotent_and_scrubs_secrets() {
    let (_dir, state) = common::setup();
    let key = [("Idempotency-Key", "cap-1")];
    let body = json!({ "text": "Met Bob; card 4111 1111 1111 1111" });

    let (st1, r1) = send(&state, "POST", "/capture", Some(TOKEN), &key, Some(body.clone())).await;
    assert_eq!(st1, StatusCode::CREATED, "{r1}");
    assert_eq!(r1["created"], true);

    let (st2, r2) = send(&state, "POST", "/capture", Some(TOKEN), &key, Some(body)).await;
    assert_eq!(st2, StatusCode::OK, "{r2}");
    assert_eq!(r2["created"], false);

    let day = format_date(today_days());
    let text = fs::read_to_string(state.paths.memory.join(format!("journal/{day}.md"))).unwrap();
    assert_eq!(text.matches("Met Bob").count(), 1, "{text}");
    assert!(!text.contains("4111"), "{text}");
}

#[tokio::test]
async fn sync_chats_notifications_and_screen_privacy() {
    let (_dir, state) = common::setup();

    // Cross-device chat merge preserves messages from both devices.
    let (st, m1) = send(
        &state,
        "POST",
        "/chats/sync",
        Some(TOKEN),
        &[],
        Some(json!({
            "chats": [{
                "id": "c1",
                "title": "Plan",
                "updated": 1000,
                "messages": [{ "role": "human", "key": "k1", "text": "from phone", "time": 1000 }]
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{m1}");
    let (st, m2) = send(
        &state,
        "POST",
        "/chats/sync",
        Some(TOKEN),
        &[],
        Some(json!({
            "chats": [{
                "id": "c1",
                "title": "Plan Updated",
                "updated": 2000,
                "messages": [{ "role": "agent", "key": "k2", "text": "from desktop", "time": 2000 }]
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{m2}");
    assert_eq!(m2[0]["title"], "Plan Updated");
    assert_eq!(m2[0]["messages"].as_array().unwrap().len(), 2);

    // Long-poll notification wakes immediately when POST /notify arrives.
    let st_clone = state.clone();
    let notifier = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        send(
            &st_clone,
            "POST",
            "/notify",
            Some(TOKEN),
            &[],
            Some(json!({ "kind": "call", "title": "Goggins", "body": "Get up now." })),
        )
        .await
    });
    let t0 = Instant::now();
    let (st, rows) = send(&state, "GET", "/notifications?since=0&wait=5", Some(TOKEN), &[], None).await;
    let _ = notifier.await;
    assert_eq!(st, StatusCode::OK);
    assert!(t0.elapsed() < std::time::Duration::from_secs(3), "took {:?}", t0.elapsed());
    let nid = rows[0]["id"].as_str().unwrap().to_string();
    assert_eq!(rows[0]["kind"], "call");

    // Ack removes it from unacked notifications.
    let (st, _) = send(&state, "POST", &format!("/notifications/{nid}/ack"), Some(TOKEN), &[], None).await;
    assert_eq!(st, StatusCode::OK);
    let (_, after) = send(&state, "GET", "/notifications?since=0&wait=0", Some(TOKEN), &[], None).await;
    assert!(after.as_array().unwrap().is_empty());

    // Privacy toggle blocks /agents/screen with 403.
    let (st, prefs) = send(
        &state,
        "PUT",
        "/prefs",
        Some(TOKEN),
        &[],
        Some(json!({ "screen_enabled": "false" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prefs["screen_enabled"], "false");
    let tid = state.db().create_task("look at screen", None, None).unwrap();
    let task_tok = state.db().set_running(&tid).unwrap();
    let (st, msg) = send(&state, "POST", "/agents/screen", Some(&task_tok), &[], Some(json!({}))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{msg}");

    // GET /sync?since=0 returns unified snapshot.
    let (st, sync) = send(&state, "GET", "/sync?since=0", Some(TOKEN), &[], None).await;
    assert_eq!(st, StatusCode::OK, "{sync}");
    assert_eq!(sync["chats"].as_array().unwrap().len(), 1);
    assert_eq!(sync["prefs"]["screen_enabled"], "false");
}

#[tokio::test]
async fn phone_ingest_archives_sms_calls_notifications_discord_and_scans() {
    let (_dir, state) = common::setup();
    let png_b64 = BASE64_STANDARD.encode(b"\x89PNG\r\n\x1a\nfake");
    let (st, res) = send(
        &state,
        "POST",
        "/ingest/phone",
        Some(TOKEN),
        &[],
        Some(json!({
            "items": [
                { "kind": "sms", "external_id": "s1", "sender": "Mom", "body": "Dinner Sunday" },
                { "kind": "call", "external_id": "c1", "sender": "+33600000000", "body": "Missed call" },
                { "kind": "notification", "external_id": "n1", "sender": "Bank", "body": "Statement ready" },
                { "kind": "discord", "external_id": "d1", "sender": "alex", "body": "Ship tonight?" },
                { "kind": "scan", "external_id": "p1", "subject": "Receipt", "filename": "receipt.png", "body": "Total 42 EUR", "media_b64": png_b64 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["stored"], 4, "{res}");
    assert_eq!(res["scans"], 1, "{res}");
    assert!(res["errors"].as_array().unwrap().is_empty(), "{res}");

    for sub in ["sms", "calls", "notifications", "discord"] {
        assert!(state.paths.memory.join("archive").join(sub).is_dir(), "missing archive/{sub}");
    }
    let docs: Vec<_> = fs::read_dir(state.paths.memory.join("documents"))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(docs.iter().any(|e| e.file_name().to_string_lossy().ends_with(".png")));
    assert!(docs.iter().any(|e| e.file_name().to_string_lossy().ends_with(".md")));
}
