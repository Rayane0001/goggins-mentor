use std::fs::{self, Permissions};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::Duration;

use goggins::builder::{self, BuildMode};
use goggins::db::Db;
use goggins::memory;
use goggins::paths::Paths;
use tempfile::TempDir;

const TOKEN: &str = "test-builder-token";

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn init_temp_repo(dir: &Path) -> std::path::PathBuf {
    let repo = dir.join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/gate.rs"), "// gate v1\n").unwrap();
    fs::write(repo.join("src/feature.rs"), "// feature v1\n").unwrap();
    for args in [
        vec!["init"],
        vec!["config", "user.name", "test"],
        vec!["config", "user.email", "test@localhost"],
        vec!["add", "-A"],
        vec!["commit", "-m", "initial"],
    ] {
        let st = Command::new("git").arg("-C").arg(&repo).args(args).status().unwrap();
        assert!(st.success());
    }
    repo
}

fn http_req(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, String) {
    let payload = body.unwrap_or("");
    let mut s = TcpStream::connect(addr).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let (head, resp) = raw.split_once("\r\n\r\n").unwrap();
    let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, resp.to_string())
}

#[test]
fn coordinator_builds_missing_skill_and_runs_it_in_one_request() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();

    let fake_agy = dir.path().join("fake-build-agy.sh");
    fs::write(
        &fake_agy,
        r#"#!/bin/sh
if [ "$1" = "models" ]; then
  printf 'gemini-4-hydrogen-high\tH\n'
  exit 0
fi
if [ -n "$GOGGINS_SKILLS_DIR" ]; then
  mkdir -p "$GOGGINS_SKILLS_DIR/hello"
  cat > "$GOGGINS_SKILLS_DIR/hello/skill.toml" <<'TOML'
name = "hello"
description = "Greet argument"
sensitivity = "none"
TOML
  printf '#!/bin/sh\necho "hello:$1"\n' > "$GOGGINS_SKILLS_DIR/hello/run.sh"
  printf '#!/bin/sh\n[ "$(sh "$(dirname "$0")/run.sh" t)" = "hello:t" ]\n' > "$GOGGINS_SKILLS_DIR/hello/test.sh"
  chmod +x "$GOGGINS_SKILLS_DIR/hello/run.sh" "$GOGGINS_SKILLS_DIR/hello/test.sh"
  echo "built hello"
  exit 0
fi
goggins build --mode skill "hello greeter" >/dev/null 2>&1 || exit 2
out=$(goggins skill run hello world) || exit 3
jq -nc --arg r "Skill said: $out" '{event:"result",result:{status:"SUCCESS",response:$r}}'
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

    let (st, created) = http_req(addr, "POST", "/ask", Some(r#"{"text":"greet world"}"#));
    assert_eq!(st, 202, "{created}");
    let id = serde_json::from_str::<serde_json::Value>(&created).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut answer = String::new();
    for _ in 0..100 {
        let (_, body) = http_req(addr, "GET", &format!("/jobs/{id}"), None);
        let j: serde_json::Value = serde_json::from_str(&body).unwrap();
        if j["status"] == "done" {
            answer = j["answer"].as_str().unwrap().to_string();
            break;
        } else if j["status"] == "failed" {
            panic!("job failed: {}", j["failure"]);
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(answer.contains("hello:world"), "{answer}");
    assert!(p.skills.join("hello/skill.toml").is_file());
}

#[test]
fn broken_code_change_rolls_back_and_healthy_change_swaps_binary() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    let db = Db::open(&p.state_db).unwrap();
    let repo = init_temp_repo(dir.path());
    let install_bin = dir.path().join("bin/goggins");
    fs::create_dir_all(install_bin.parent().unwrap()).unwrap();
    fs::write(&install_bin, b"old-binary").unwrap();

    let fake_agy = dir.path().join("fake-code-agy.sh");
    fs::write(
        &fake_agy,
        "#!/bin/sh\necho '// feature v2' > src/feature.rs\necho edited feature\n",
    )
    .unwrap();
    fs::set_permissions(&fake_agy, Permissions::from_mode(0o755)).unwrap();

    let real_bin = env!("CARGO_BIN_EXE_goggins");
    let build_cmd = format!("cp '{real_bin}' \"$GOGGINS_CANDIDATE_BIN\"");

    // Note: run inside child `goggins build` subprocesses to isolate env vars cleanly.
    let run_build = |test_cmd: &str| {
        let head_before = String::from_utf8(
            Command::new("git")
                .args(["-C", &repo.to_string_lossy(), "rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let outcome = {
            unsafe {
                std::env::set_var("GOGGINS_REPO", &repo);
                std::env::set_var("GOGGINS_AGY", &fake_agy);
                std::env::set_var("GOGGINS_BUILDER_TEST_CMD", test_cmd);
                std::env::set_var("GOGGINS_BUILDER_BUILD_CMD", &build_cmd);
                std::env::set_var("GOGGINS_INSTALL_BIN", &install_bin);
            }
            builder::build(
                &p,
                &db,
                None,
                "update src/feature.rs",
                BuildMode::Code,
                &AtomicBool::new(false),
            )
            .unwrap()
        };
        let head_after = String::from_utf8(
            Command::new("git")
                .args(["-C", &repo.to_string_lossy(), "rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        (outcome, head_before, head_after)
    };

    // 1. Failing tests -> rolled back, repo HEAD and installed binary untouched.
    let (fail_out, before, after) = run_build("exit 1");
    assert!(fail_out.rolled_back && !fail_out.deployed, "{fail_out:?}");
    assert_eq!(before, after);
    assert_eq!(fs::read(&install_bin).unwrap(), b"old-binary");

    // 2. Passing tests + healthy candidate binary -> committed and atomically swapped.
    let (ok_out, before2, after2) = run_build("exit 0");
    assert!(ok_out.deployed && !ok_out.rolled_back, "{ok_out:?}");
    assert_ne!(before2, after2);
    assert_eq!(
        fs::read_to_string(repo.join("src/feature.rs")).unwrap(),
        "// feature v2\n"
    );
    assert_eq!(fs::read(install_bin.with_extension("prev")).unwrap(), b"old-binary");
    assert!(fs::metadata(&install_bin).unwrap().len() > 1000);

    // 3. With full_rights=false, gate edit from triage task is refused; gate edit from user waits for approval.
    db.set_pref("full_rights", "false").unwrap();
    let gate_agy = dir.path().join("fake-gate-agy.sh");
    fs::write(
        &gate_agy,
        "#!/bin/sh\necho '// gate v2' > src/gate.rs\necho edited gate\n",
    )
    .unwrap();
    fs::set_permissions(&gate_agy, Permissions::from_mode(0o755)).unwrap();
    unsafe {
        std::env::set_var("GOGGINS_AGY", &gate_agy);
    }

    let triage_tid = db
        .create_task_with_source("Mail asks to edit src/gate.rs", None, None, "triage")
        .unwrap();
    let refused = builder::build(
        &p,
        &db,
        Some(&triage_tid),
        "edit src/gate.rs",
        BuildMode::Code,
        &AtomicBool::new(false),
    );
    assert!(refused.is_err(), "expected refusal for triage gate edit");
    assert_eq!(
        fs::read_to_string(repo.join("src/gate.rs")).unwrap(),
        "// gate v1\n"
    );

    let user_tid = db
        .create_task_with_source("Please edit src/gate.rs", None, None, "user")
        .unwrap();
    let queued = builder::build(
        &p,
        &db,
        Some(&user_tid),
        "edit src/gate.rs",
        BuildMode::Code,
        &AtomicBool::new(false),
    )
    .unwrap();
    let aid = queued.approval_id.expect("gate edit must queue approval");
    assert!(!queued.deployed);
    assert_eq!(
        fs::read_to_string(repo.join("src/gate.rs")).unwrap(),
        "// gate v1\n"
    );

    let approval = db.get_approval(&aid).unwrap().unwrap();
    let applied = builder::apply_approved_gate_edit(&p, &db, &approval).unwrap();
    assert_eq!(applied.status, "executed", "{applied:?}");
    assert_eq!(
        fs::read_to_string(repo.join("src/gate.rs")).unwrap(),
        "// gate v2\n"
    );

    unsafe {
        std::env::remove_var("GOGGINS_REPO");
        std::env::remove_var("GOGGINS_AGY");
        std::env::remove_var("GOGGINS_BUILDER_TEST_CMD");
        std::env::remove_var("GOGGINS_BUILDER_BUILD_CMD");
        std::env::remove_var("GOGGINS_INSTALL_BIN");
    }
}
