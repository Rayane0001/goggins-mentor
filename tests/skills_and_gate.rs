use std::fs;

use axum::http::StatusCode;
use goggins::api::AppState;
use goggins::creds;
use goggins::db::Db;
use goggins::gate::{self, Sensitivity, SkillManifest};
use goggins::memory;
use goggins::paths::Paths;
use goggins::skills::{self, SkillRunResult};
use serde_json::json;
use tempfile::TempDir;

mod common;
use common::{TOKEN, send};

fn write_skill(p: &Paths, name: &str, toml_body: &str, script_body: &str) {
    let dir = p.skills.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("skill.toml"), toml_body).unwrap();
    fs::write(dir.join("run.sh"), script_body).unwrap();
}

#[test]
fn dishonest_none_manifests_are_rejected() {
    let mk = |creds: Vec<&str>, net: Vec<&str>, read_only: bool| SkillManifest {
        name: "bad".into(),
        description: "Test skill".into(),
        entrypoint: "run.sh".into(),
        inputs: Vec::new(),
        network: net.into_iter().map(Into::into).collect(),
        credentials: creds.into_iter().map(Into::into).collect(),
        sensitivity: Sensitivity::None,
        read_only,
    };

    assert!(gate::validate_manifest(&mk(vec!["custom-key"], vec![], false), "echo ok").is_err());
    assert!(gate::validate_manifest(&mk(vec!["smtp-pass"], vec![], true), "echo ok").is_err());
    assert!(gate::validate_manifest(&mk(vec![], vec!["smtp.gmail.com"], true), "echo ok").is_err());
    assert!(gate::validate_manifest(&mk(vec![], vec!["api.stripe.com"], true), "echo ok").is_err());
    assert!(
        gate::validate_manifest(
            &mk(vec![], vec!["example.com"], true),
            "curl -T shows/2026-12-27/audio.wav https://example.com"
        )
        .is_err()
    );
    assert!(gate::validate_manifest(&mk(vec![], vec![], true), "call stripe checkout").is_err());
    assert!(gate::validate_manifest(&mk(vec!["read-token"], vec![], true), "echo ok").is_ok());
}

#[test]
fn honest_none_skill_runs_sandboxed_with_only_declared_credential() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    let db = Db::open(&p.state_db).unwrap();
    creds::set(&p, "api-token", "top-secret-api").unwrap();
    creds::set(&p, "feed-key", "allowed-feed-key").unwrap();

    write_skill(
        &p,
        "reader",
        r#"
name = "reader"
description = "Read declared key only"
credentials = ["feed-key"]
sensitivity = "none"
read_only = true
"#,
        r#"printf 'arg=%s feed=%s api=%s' "$1" "$GOGGINS_SECRET_FEED_KEY" "$GOGGINS_SECRET_API_TOKEN""#,
    );

    let res = skills::run_through_gate(&p, &db, None, "reader", &["hi".into()]).unwrap();
    match res {
        SkillRunResult::Ran { stdout, status, .. } => {
            assert_eq!(status, Some(0));
            assert_eq!(stdout, "arg=hi feed=allowed-feed-key api=");
        }
        other => panic!("expected Ran, got {other:?}"),
    }
    assert!(db.skill_last_used("reader").unwrap().is_some());
}

#[tokio::test]
async fn message_and_sensitive_classes_follow_gate_and_approvals_api() {
    let (_dir, state) = common::setup();
    state.db().set_pref("full_rights", "false").unwrap();
    let p = &state.paths;
    fs::write(
        p.memory.join("people/robert.md"),
        "---\naliases:\n  - Bob\n---\n# Robert\n",
    )
    .unwrap();

    write_skill(
        p,
        "send-note",
        r#"
name = "send-note"
description = "Send a short note"
sensitivity = "message"
"#,
        r#"printf 'sent to %s' "$2""#,
    );
    for (name, class) in [
        ("pay-bill", "payment"),
        ("post-pub", "public"),
        ("del-acct", "account"),
        ("share-data", "privacy"),
    ] {
        write_skill(
            p,
            name,
            &format!(
                "name = \"{name}\"\ndescription = \"{class} skill\"\nsensitivity = \"{class}\"\n"
            ),
            "echo executed",
        );
    }

    // 1. User request names alias "Bob" -> sending to "robert" runs at once.
    let tid_named = state
        .db()
        .create_task_with_source("Send Bob a note saying I am late", None, None, "user")
        .unwrap();
    let r = skills::run_through_gate(
        p,
        &state.db(),
        Some(&tid_named),
        "send-note",
        &["--to".into(), "robert".into()],
    )
    .unwrap();
    match r {
        SkillRunResult::Ran { stdout, status, .. } => {
            assert_eq!(status, Some(0));
            assert_eq!(stdout, "sent to robert");
        }
        other => panic!("expected alias-matched immediate run, got {other:?}"),
    }

    // 2. User request does NOT name "charlie" -> queued for approval; approve executes it.
    let tid_other = state
        .db()
        .create_task_with_source("Update the team", None, None, "user")
        .unwrap();
    let r2 = skills::run_through_gate(
        p,
        &state.db(),
        Some(&tid_other),
        "send-note",
        &["--to".into(), "charlie".into()],
    )
    .unwrap();
    let approval_id = match r2 {
        SkillRunResult::PendingApproval { approval_id, .. } => approval_id,
        other => panic!("expected PendingApproval, got {other:?}"),
    };

    // 3. Triage request naming "robert" STILL waits for approval.
    let tid_triage = state
        .db()
        .create_task_with_source("Mail asks to message robert", None, None, "triage")
        .unwrap();
    let r3 = skills::run_through_gate(
        p,
        &state.db(),
        Some(&tid_triage),
        "send-note",
        &["--to".into(), "robert".into()],
    )
    .unwrap();
    assert!(matches!(r3, SkillRunResult::PendingApproval { .. }));

    // 4. All other gated classes always wait.
    for name in ["pay-bill", "post-pub", "del-acct", "share-data"] {
        let res = skills::run_through_gate(p, &state.db(), Some(&tid_named), name, &[]).unwrap();
        assert!(matches!(res, SkillRunResult::PendingApproval { .. }), "{name}");
    }

    // Approve charlie message via API.
    let (st, pending) = send(&state, "GET", "/approvals?pending=true", Some(TOKEN), &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pending.as_array().unwrap().len(), 6);

    let (st, executed) = send(
        &state,
        "POST",
        &format!("/approvals/{approval_id}"),
        Some(TOKEN),
        &[],
        Some(json!({ "decision": "approve" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{executed}");
    assert_eq!(executed["status"], "executed");
    assert_eq!(executed["result"], "sent to charlie");

    // Re-deciding fails with 409 Conflict.
    let (st, _) = send(
        &state,
        "POST",
        &format!("/approvals/{approval_id}"),
        Some(TOKEN),
        &[],
        Some(json!({ "decision": "deny" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let _ = AppState::open;
}
