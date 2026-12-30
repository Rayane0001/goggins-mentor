use std::fs;

use axum::http::StatusCode;
use serde_json::json;

mod common;
use common::{TOKEN, send};

#[tokio::test]
async fn today_lists_commitments_and_marks_one_kept() {
    let (_dir, state) = common::setup();
    let file = state.paths.memory.join("commitments.md");
    fs::write(
        &file,
        "# Commitments\n- [ ] 2026-12-01 | due: 2026-12-20 | Run 10k\n",
    )
    .unwrap();

    let (st, _) = send(&state, "GET", "/commitments", None, &[], None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, list) = send(&state, "GET", "/commitments", Some(TOKEN), &[], None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert_eq!(
        list["items"][0],
        json!({ "line": 2, "status": "open", "text": "Run 10k", "due": "2026-12-20", "closed": null })
    );

    let body = json!({ "line": 2, "text": "Run 10k", "kept": true });
    for _ in 0..2 {
        let (st, v) = send(
            &state,
            "POST",
            "/commitments",
            Some(TOKEN),
            &[],
            Some(body.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["items"][0]["status"], "kept");
        assert_eq!(v["items"][0]["closed"], v["today"]);
    }
    assert_eq!(
        fs::read_to_string(&file).unwrap().matches("done:").count(),
        1
    );
    let (_, log) = send(&state, "GET", "/activity", Some(TOKEN), &[], None).await;
    assert_eq!(
        log.as_array()
            .unwrap()
            .iter()
            .filter(|a| a["action"] == "kept")
            .count(),
        1,
        "{log}"
    );

    let stale = json!({ "line": 2, "text": "Something else", "kept": true });
    let (st, _) = send(
        &state,
        "POST",
        "/commitments",
        Some(TOKEN),
        &[],
        Some(stale),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
}
