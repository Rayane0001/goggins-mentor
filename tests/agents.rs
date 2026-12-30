use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard};

use goggins::agents;
use goggins::api::{self, AppState};
use goggins::coordinator;
use goggins::db::Db;
use goggins::live::Registry;
use goggins::memory;
use goggins::paths::Paths;
use goggins::settings::Engine;
use tempfile::TempDir;

/// The cancel flag of a run nobody stops.
static NOT_STOPPED: AtomicBool = AtomicBool::new(false);
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvGuard {
    fn set(vars: &[(&'static str, &str)]) -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut saved = Vec::with_capacity(vars.len());
        for &(k, v) in vars {
            saved.push((k, std::env::var_os(k)));
            unsafe {
                std::env::set_var(k, v);
            }
        }
        Self { _lock: lock, saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, prev) in self.saved.drain(..).rev() {
            unsafe {
                match prev {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }
}

fn setup() -> (TempDir, Paths, Db) {
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    let db = Db::open(&p.state_db).unwrap();
    (dir, p, db)
}

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
    path
}

fn write_dossier(p: &Paths, rel: &str, content: &str) -> PathBuf {
    let path = p.memory.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, content).unwrap();
    path
}

/// Model-dispatching helper snippet for fake `agy` scripts: sets `$MODEL` and `$PROMPT`.
const PARSE_AGY_ARGS: &str = r#"
MODEL=""
PROMPT=""
while [ $# -gt 0 ]; do
    case "$1" in
        --model) MODEL="$2"; shift 2 ;;
        -p) PROMPT="$2"; shift 2 ;;
        *) shift ;;
    esac
done
"#;

#[test]
fn scout_has_no_memory() {
    let (dir, p, db) = setup();
    fs::write(p.memory.join("core.md"), "SECRET_CORE_CONTENT").unwrap();

    let agy = write_script(
        dir.path(),
        "fake-agy.sh",
        r#"
if cat core.md >/dev/null 2>&1 || cat "$GOGGINS_DATA/memory/core.md" >/dev/null 2>&1; then
    echo "LEAKED"
    exit 0
fi
printf 'clean pwd=%s\n' "$(pwd)"
"#,
    );
    let _env = EnvGuard::set(&[("GOGGINS_AGY", agy.to_str().unwrap())]);

    let (engine, ans) = agents::scout(&p, &db, "latest rust release", &NOT_STOPPED)
        .unwrap()
        .unwrap();
    assert_eq!(engine, "agy gemini-4-hydrogen-high");
    assert!(
        !ans.contains("LEAKED") && !ans.contains("SECRET_CORE_CONTENT"),
        "{ans}"
    );
    assert_eq!(ans, "clean pwd=/tmp");
}

/// Review Focus 3: dossier paths outside memory are refused before any engine runs.
#[test]
fn dossier_outside_memory_is_refused() {
    let (dir, p, db) = setup();
    let outside = dir.path().join("x.md");
    fs::write(&outside, "secret outside").unwrap();
    fs::create_dir_all(p.memory.join("dossiers")).unwrap();
    symlink(&outside, p.memory.join("dossiers/escape.md")).unwrap();

    let claude = write_script(
        dir.path(),
        "fake-claude.sh",
        r#"printf '{"is_error":false,"result":"SHOULD_NOT_RUN"}\n'"#,
    );
    let agy = write_script(dir.path(), "fake-agy.sh", "echo SHOULD_NOT_RUN");
    let _env = EnvGuard::set(&[
        ("GOGGINS_CLAUDE", claude.to_str().unwrap()),
        ("GOGGINS_AGY", agy.to_str().unwrap()),
    ]);

    for bad in ["../x.md", "/etc/passwd", "dossiers/escape.md"] {
        let res = agents::strategist(&p, &db, bad, &NOT_STOPPED).unwrap();
        let err = res.expect_err(&format!("expected refusal for {bad}"));
        assert!(!err.contains("SHOULD_NOT_RUN"), "{bad}: {err}");
    }
}

/// Review Focus 4: quota failure cools down the engine and falls back; next call skips it.
#[test]
fn quota_falls_back_and_cools_down() {
    let (dir, p, db) = setup();
    write_dossier(&p, "dossiers/q.md", "Should I pivot?");

    let claude = write_script(
        dir.path(),
        "fake-claude.sh",
        r#"printf '{"is_error":true,"result":"You have hit your usage limit"}\n'"#,
    );
    let agy = write_script(
        dir.path(),
        "fake-agy.sh",
        &format!("{PARSE_AGY_ARGS}\nprintf 'from %s\\n' \"$MODEL\""),
    );
    let _env = EnvGuard::set(&[
        ("GOGGINS_CLAUDE", claude.to_str().unwrap()),
        ("GOGGINS_AGY", agy.to_str().unwrap()),
    ]);

    let first = agents::strategist(&p, &db, "dossiers/q.md", &NOT_STOPPED)
        .unwrap()
        .unwrap();
    assert_eq!(
        first,
        "Engine: agy claude-opus-5-5-high\nfrom claude-opus-5-5-high"
    );
    assert!(db.cooling("claude opus").unwrap());
    assert!(!db.cooling("agy claude-opus-5-5-high").unwrap());

    // Replace fake claude with one that succeeds; cooldown must skip it completely.
    write_script(
        dir.path(),
        "fake-claude.sh",
        r#"printf '{"is_error":false,"result":"SHOULD_BE_SKIPPED"}\n'"#,
    );
    let second = agents::strategist(&p, &db, "dossiers/q.md", &NOT_STOPPED)
        .unwrap()
        .unwrap();
    assert_eq!(
        second,
        "Engine: agy claude-opus-5-5-high\nfrom claude-opus-5-5-high"
    );
}

#[test]
fn other_failure_falls_back_without_cooldown() {
    let (dir, p, db) = setup();
    write_dossier(&p, "dossiers/q.md", "Should I pivot?");

    let claude = write_script(
        dir.path(),
        "fake-claude.sh",
        r#"printf '{"is_error":true,"result":"transient backend crash"}\n'"#,
    );
    let agy = write_script(
        dir.path(),
        "fake-agy.sh",
        &format!("{PARSE_AGY_ARGS}\nprintf 'from %s\\n' \"$MODEL\""),
    );
    let _env = EnvGuard::set(&[
        ("GOGGINS_CLAUDE", claude.to_str().unwrap()),
        ("GOGGINS_AGY", agy.to_str().unwrap()),
    ]);

    let first = agents::strategist(&p, &db, "dossiers/q.md", &NOT_STOPPED)
        .unwrap()
        .unwrap();
    assert_eq!(
        first,
        "Engine: agy claude-opus-5-5-high\nfrom claude-opus-5-5-high"
    );
    assert!(!db.cooling("claude opus").unwrap());

    // Without cooldown, the next call starts at claude again.
    write_script(
        dir.path(),
        "fake-claude.sh",
        r#"printf '{"is_error":false,"result":"claude is back"}\n'"#,
    );
    let second = agents::strategist(&p, &db, "dossiers/q.md", &NOT_STOPPED)
        .unwrap()
        .unwrap();
    assert_eq!(second, "Engine: claude opus\nclaude is back");
}

/// Review Focus 5: all three engines fail -> each failure reported, CLI exits non-zero,
/// and the Coordinator's task still finishes.
#[test]
fn all_engines_fail_reports_each() {
    let (dir, p, db) = setup();
    write_dossier(&p, "dossiers/q.md", "Hard decision");

    let claude = write_script(
        dir.path(),
        "fake-claude.sh",
        r#"printf '{"is_error":true,"result":"claude-boom"}\n'"#,
    );
    let agy = write_script(
        dir.path(),
        "fake-agy.sh",
        &format!(
            r#"{PARSE_AGY_ARGS}
case "$MODEL" in
    claude-opus-5-5-high) echo "agy-opus-boom" >&2; exit 1 ;;
    gemini-4-hydrogen-xhigh) echo "agy-hydrogen-boom" >&2; exit 1 ;;
    gemini-4-hydrogen-high)
        err=$(goggins strategist dossiers/q.md 2>&1)
        code=$?
        jq -nc --arg r "tool_exit=$code err=$err" '{{event:"result",result:{{status:"SUCCESS",response:$r}}}}'
        ;;
esac"#
        ),
    );

    let rt = tokio::runtime::Runtime::new().unwrap();
    let state = AppState::open(p.clone(), "api-tok".into()).unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = state.clone();
    let server = rt.spawn(async move {
        axum::serve(listener, api::router(server_state))
            .await
            .unwrap();
    });

    let _env = EnvGuard::set(&[
        ("GOGGINS_CLAUDE", claude.to_str().unwrap()),
        ("GOGGINS_AGY", agy.to_str().unwrap()),
        ("GOGGINS_ADDR", &addr.to_string()),
    ]);

    let err = agents::strategist(&p, &db, "dossiers/q.md", &NOT_STOPPED)
        .unwrap()
        .unwrap_err();
    for needle in [
        "claude opus",
        "claude-boom",
        "agy claude-opus-5-5-high",
        "agy-opus-boom",
        "agy gemini-4-hydrogen-xhigh",
        "agy-hydrogen-boom",
    ] {
        assert!(err.contains(needle), "missing {needle:?} in {err}");
    }

    // End-to-end Coordinator task calls `goggins strategist`, gets non-zero exit + all failures,
    // and still completes its own task.
    let task_id = state.db().create_task("hard decision", None, None).unwrap();
    let task_token = state.db().set_running(&task_id).unwrap();
    let out = coordinator::handle(
        &p,
        "hard decision",
        None, None,
        &task_id,
        &task_token,
        &Registry::default(),
    )
    .unwrap();
    state
        .db()
        .finish(&task_id, out.answer.as_deref(), out.failure.as_deref())
        .unwrap();
    server.abort();

    assert!(
        out.failure.is_none(),
        "coordinator failed: {:?}",
        out.failure
    );
    let ans = out.answer.unwrap();
    assert!(ans.contains("tool_exit=1"), "{ans}");
    for needle in ["claude-boom", "agy-opus-boom", "agy-hydrogen-boom"] {
        assert!(ans.contains(needle), "missing {needle:?} in {ans}");
    }
}

#[test]
fn answer_names_engine() {
    let (dir, p, db) = setup();
    write_dossier(&p, "dossiers/q.md", "Evaluate options A and B.");
    let role_line = include_str!("../roles/strategist.md")
        .lines()
        .next()
        .unwrap();

    let claude = write_script(
        dir.path(),
        "fake-claude.sh",
        r#"
SYS=""
PROMPT=""
while [ $# -gt 0 ]; do
    case "$1" in
        --system-prompt) SYS="$2"; shift 2 ;;
        -p) PROMPT="$2"; shift 2 ;;
        *) shift ;;
    esac
done
printf '{"is_error":false,"result":"sys=%s | p=%s"}\n' "$(printf '%s' "$SYS" | head -n 1)" "$PROMPT"
"#,
    );
    let agy = write_script(
        dir.path(),
        "fake-agy.sh",
        &format!(
            r#"{PARSE_AGY_ARGS}
printf 'model=%s | head=%s | tail=%s\n' "$MODEL" "$(printf '%s' "$PROMPT" | head -n 1)" "$(printf '%s' "$PROMPT" | tail -n 1)"
"#
        ),
    );
    let _env = EnvGuard::set(&[
        ("GOGGINS_CLAUDE", claude.to_str().unwrap()),
        ("GOGGINS_AGY", agy.to_str().unwrap()),
    ]);

    // Engine 1: claude opus receives roles/strategist.md as --system-prompt.
    let a1 = agents::strategist(&p, &db, "dossiers/q.md", &NOT_STOPPED)
        .unwrap()
        .unwrap();
    assert_eq!(a1.lines().next(), Some("Engine: claude opus"));
    assert!(a1.contains(role_line), "{a1}");
    assert!(a1.contains("Evaluate options A and B."), "{a1}");

    // Engine 2: agy claude-opus-5-5-high receives roles/strategist.md as prompt preamble.
    db.cool("claude opus", 3600).unwrap();
    let a2 = agents::strategist(&p, &db, "dossiers/q.md", &NOT_STOPPED)
        .unwrap()
        .unwrap();
    assert_eq!(a2.lines().next(), Some("Engine: agy claude-opus-5-5-high"));
    assert!(a2.contains(role_line), "{a2}");
    assert!(a2.contains("Evaluate options A and B."), "{a2}");

    // Engine 3: agy gemini-4-hydrogen-xhigh.
    db.cool("agy claude-opus-5-5-high", 3600).unwrap();
    let a3 = agents::strategist(&p, &db, "dossiers/q.md", &NOT_STOPPED)
        .unwrap()
        .unwrap();
    assert_eq!(
        a3.lines().next(),
        Some("Engine: agy gemini-4-hydrogen-xhigh")
    );
    assert!(a3.contains(role_line), "{a3}");
}

#[test]
fn cli_scout_and_strategist_paths() {
    let (dir, p, _db) = setup();
    let dossier_abs = write_dossier(&p, "dossiers/plan.md", "Plan content");

    let claude = write_script(
        dir.path(),
        "fake-claude.sh",
        r#"printf '{"is_error":false,"result":"Ship it."}\n'"#,
    );
    let agy = write_script(
        dir.path(),
        "fake-agy.sh",
        "echo 'Rust 1.100 https://rust-lang.org'",
    );

    let rt = tokio::runtime::Runtime::new().unwrap();
    let state = AppState::open(p.clone(), "api-tok".into()).unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = state.clone();
    let server = rt.spawn(async move {
        axum::serve(listener, api::router(server_state))
            .await
            .unwrap();
    });

    let _env = EnvGuard::set(&[
        ("GOGGINS_CLAUDE", claude.to_str().unwrap()),
        ("GOGGINS_AGY", agy.to_str().unwrap()),
    ]);

    let task_id = state.db().create_task("cli check", None, None).unwrap();
    let task_token = state.db().set_running(&task_id).unwrap();

    let run_cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_goggins"))
            .args(args)
            .env("GOGGINS_DATA", &p.data)
            .env("GOGGINS_CREDS", &p.creds)
            .env("GOGGINS_ADDR", addr.to_string())
            .env("GOGGINS_TASK_TOKEN", &task_token)
            .output()
            .unwrap()
    };

    let scout = run_cli(&["scout", "latest", "rust", "version"]);
    assert!(
        scout.status.success(),
        "{}",
        String::from_utf8_lossy(&scout.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&scout.stdout).trim(),
        "Rust 1.100 https://rust-lang.org"
    );

    // Relative path
    let rel = run_cli(&["strategist", "dossiers/plan.md"]);
    assert!(
        rel.status.success(),
        "{}",
        String::from_utf8_lossy(&rel.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&rel.stdout).trim(),
        "Engine: claude opus\nShip it."
    );

    // Absolute path inside memory (converted to relative before posting)
    let abs = run_cli(&["strategist", dossier_abs.to_str().unwrap()]);
    assert!(
        abs.status.success(),
        "{}",
        String::from_utf8_lossy(&abs.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&abs.stdout).trim(),
        "Engine: claude opus\nShip it."
    );

    // Absolute path outside memory -> exit 1
    let bad = run_cli(&["strategist", "/etc/passwd"]);
    assert!(!bad.status.success());
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("invalid dossier path"),
        "{}",
        String::from_utf8_lossy(&bad.stderr)
    );

    server.abort();
}

#[test]
fn configured_chains_are_honoured() {
    let (dir, p, db) = setup();
    write_dossier(&p, "dossiers/q.md", "Pick one.");
    let claude = write_script(
        dir.path(),
        "fake-claude.sh",
        r#"
while [ $# -gt 0 ]; do
    case "$1" in
        --model) MODEL="$2"; shift 2 ;;
        --effort) EFFORT="$2"; shift 2 ;;
        *) shift ;;
    esac
done
printf '{"is_error":false,"result":"model=%s effort=%s"}\n' "$MODEL" "$EFFORT"
"#,
    );
    let agy = write_script(
        dir.path(),
        "fake-agy.sh",
        &format!("{PARSE_AGY_ARGS}\nprintf 'model=%s\\n' \"$MODEL\""),
    );
    let _env = EnvGuard::set(&[
        ("GOGGINS_CLAUDE", claude.to_str().unwrap()),
        ("GOGGINS_AGY", agy.to_str().unwrap()),
    ]);
    let engine = |subscription: &str, model: &str, effort: Option<&str>| Engine {
        subscription: subscription.into(),
        model: model.into(),
        effort: effort.map(Into::into),
    };
    let mut s = db.settings().unwrap();
    s.roles[1].chain = vec![engine("agy", "gemini-4-neon-high", None)];
    s.roles[2].chain = vec![
        engine("claude", "sonnet", Some("max")),
        engine("agy", "gemini-4-argon-high", None),
    ];
    db.save_settings(&s).unwrap();

    let scout = agents::scout(&p, &db, "q", &NOT_STOPPED).unwrap().unwrap();
    assert_eq!(
        scout,
        (
            "agy gemini-4-neon-high".into(),
            "model=gemini-4-neon-high".into()
        )
    );

    let first = agents::strategist(&p, &db, "dossiers/q.md", &NOT_STOPPED)
        .unwrap()
        .unwrap();
    assert_eq!(first, "Engine: claude sonnet\nmodel=sonnet effort=max");

    db.cool("claude sonnet", 3600).unwrap();
    let second = agents::strategist(&p, &db, "dossiers/q.md", &NOT_STOPPED)
        .unwrap()
        .unwrap();
    assert_eq!(
        second,
        "Engine: agy gemini-4-argon-high\nmodel=gemini-4-argon-high"
    );
}
