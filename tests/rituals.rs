use std::fs::{self, Permissions};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use axum::http::StatusCode;
use goggins::api::AppState;
use goggins::memory;
use goggins::paths::Paths;
use goggins::serve;
use tempfile::TempDir;

mod common;
use common::{TOKEN, activity, send, wait};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn facts_route_requires_auth_and_returns_stats() {
    let (_dir, state) = common::setup();
    fs::write(
        state.paths.memory.join("commitments.md"),
        "# Commitments\n- [x] 2026-12-01 | done: 2026-12-26 | Kept one\n- [~] 2026-12-01 | missed: 2026-12-25 | Missed one\n",
    )
    .unwrap();

    let (unauth, _) = send(&state, "GET", "/facts", None, &[], None).await;
    assert_eq!(unauth, StatusCode::UNAUTHORIZED);

    let (status, body) = send(&state, "GET", "/facts", Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accountability"]["kept"], 1);
    assert_eq!(body["accountability"]["missed"], 1);
}

#[tokio::test]
async fn ritual_weekly_queues_and_rejects_proxy_or_unknown() {
    let (_dir, state) = common::setup();
    for hdr in [
        ("X-Forwarded-For", "100.64.0.1"),
        ("Tailscale-User-Login", "user@example.com"),
        ("Forwarded", "for=100.64.0.1"),
    ] {
        let (status, _) = send(&state, "POST", "/rituals/weekly", Some(TOKEN), &[hdr], None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{hdr:?}");
    }

    let (missing, _) = send(&state, "POST", "/rituals/unknown", Some(TOKEN), &[], None).await;
    assert_eq!(missing, StatusCode::NOT_FOUND);

    serve::start_worker(state.clone()).unwrap();
    let (status, created) = send(&state, "POST", "/rituals/weekly", Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let id = created["id"].as_str().unwrap();
    assert_eq!(created["ritual"], "weekly");
    assert_eq!(wait(&state, id).await["status"], "done");

    let log = activity(&state).await;
    assert!(
        log.iter()
            .any(|a| a["task_id"] == id && a["actor"] == "ritual" && a["action"] == "weekly"),
        "{log:?}"
    );
}

#[test]
fn roadmap_audit_creates_dossier_rewrites_core_and_undoes() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    let original_core = "# Core\nOriginal goal.\n";
    fs::write(p.memory.join("core.md"), original_core).unwrap();
    memory::commit(&p, "seed core").unwrap();

    let fake_agy = dir.path().join("fake-roadmap-agy.sh");
    fs::write(
        &fake_agy,
        r#"#!/bin/sh
if [ "$1" = "models" ]; then
  printf 'gemini-4-hydrogen-high\tH\n'
  exit 0
fi
if ls dossiers/*-roadmap-audit.md >/dev/null 2>&1; then
  printf '# Core\nAudited goal after strategist.\n' > core.md
  jq -nc '{event:"result",result:{status:"SUCCESS",response:"Updated core.md after audit."}}'
else
  jq -nc '{event:"result",result:{status:"ERROR",response:"missing dossier"}}'
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&fake_agy, Permissions::from_mode(0o755)).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let child = Command::new(env!("CARGO_BIN_EXE_goggins"))
        .arg("serve")
        .env("GOGGINS_DATA", &p.data)
        .env("GOGGINS_CREDS", &p.creds)
        .env("GOGGINS_AGY", &fake_agy)
        .env("GOGGINS_ADDR", addr.to_string())
        .env("GOGGINS_TOKEN", TOKEN)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _server = Server(child);

    for _ in 0..100 {
        if TcpStream::connect(addr).is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    let out = Command::new(env!("CARGO_BIN_EXE_goggins"))
        .args(["ritual", "roadmap"])
        .env("GOGGINS_DATA", &p.data)
        .env("GOGGINS_CREDS", &p.creds)
        .env("GOGGINS_ADDR", addr.to_string())
        .env("GOGGINS_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let core_after = fs::read_to_string(p.memory.join("core.md")).unwrap();
    assert!(core_after.contains("Audited goal after strategist."), "{core_after}");

    let state = AppState::open(p.clone(), TOKEN.into()).unwrap();
    let entries = state.db().activity_since(0).unwrap();
    let commit = entries
        .iter()
        .rev()
        .find(|a| a.actor == "memory" && a.action == "committed")
        .expect("roadmap commit logged")
        .detail
        .clone();

    let undo = Command::new(env!("CARGO_BIN_EXE_goggins"))
        .args(["undo", &commit])
        .env("GOGGINS_DATA", &p.data)
        .env("GOGGINS_CREDS", &p.creds)
        .env("GOGGINS_ADDR", addr.to_string())
        .env("GOGGINS_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(undo.status.success(), "stderr: {}", String::from_utf8_lossy(&undo.stderr));
    assert_eq!(fs::read_to_string(p.memory.join("core.md")).unwrap(), original_core);

    let dossiers: Vec<_> = fs::read_dir(p.memory.join("dossiers"))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(!dossiers.is_empty(), "expected roadmap dossier");
}
