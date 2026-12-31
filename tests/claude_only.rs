//! A computer with Claude Code and no agy. One test, alone in its process: it changes the environment.
use axum::http::StatusCode;
use serde_json::json;

mod common;
use common::*;

#[tokio::test]
async fn every_role_starts_on_claude_and_no_quota_shows() {
    let (dir, state) = setup();
    assert_eq!(
        state.db().chain("coordinator").unwrap()[0].subscription,
        "agy"
    );

    unsafe { std::env::set_var("GOGGINS_AGY", dir.path().join("missing")) };
    for role in ["coordinator", "scout", "strategist", "builder"] {
        let chain = state.db().chain(role).unwrap();
        assert_eq!(chain.len(), 1, "{role}");
        assert_eq!(chain[0].label(), "claude opus", "{role}");
    }
    let (status, quota) = send(&state, "GET", "/usage", Some(TOKEN), &[], None).await;
    assert_eq!((status, quota), (StatusCode::OK, json!([])));
}
