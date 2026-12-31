use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use goggins::coordinator;
use goggins::live::Registry;
use goggins::memory;
use goggins::paths::Paths;
use serde_json::Value;
use tempfile::TempDir;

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

fn setup() -> (TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    (dir, p)
}

fn write_fake_agy(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("fake-agy.sh");
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
    path
}

fn git_last_files(memory_dir: &Path) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(memory_dir)
        .args(["log", "-1", "--name-only", "--pretty=format:%s"])
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn agy_args_are_exact() {
    let dir = tempfile::tempdir().unwrap();
    let real_data = dir.path().join("real-data");
    fs::create_dir_all(&real_data).unwrap();
    let link_data = dir.path().join("link-data");
    symlink(&real_data, &link_data).unwrap();

    let p = Paths::at(&link_data, &dir.path().join("creds"));
    memory::init(&p).unwrap();

    let args = coordinator::agy_args(&p, "gemini-4-hydrogen-high", "hello world").unwrap();
    assert!(args.windows(2).any(|w| w == ["-p", "hello world"]));
    assert!(
        args.windows(2)
            .any(|w| w == ["--model", "gemini-4-hydrogen-high"])
    );
    assert!(args.iter().any(|a| a == "--disable-slash-commands"));
    assert!(args.windows(2).any(|w| w == ["--print-timeout", "3600s"]));
    assert!(
        args.windows(2)
            .any(|w| w == ["--output-format", "stream-json"])
    );

    let settings_pos = args.iter().position(|a| a == "--settings").unwrap();
    let settings: Value = serde_json::from_str(&args[settings_pos + 1]).unwrap();
    assert_eq!(settings["toolPermission"], "request-review");
    assert_eq!(settings["allowNonWorkspaceAccess"], false);

    let resolved = fs::canonicalize(&p.memory).unwrap();
    let resolved_s = resolved.to_str().unwrap();
    assert_ne!(resolved_s, p.memory.to_str().unwrap());

    let allow = settings["permissions"]["allow"].as_array().unwrap();
    let expected = vec![
        Value::String(format!("read_file({resolved_s})")),
        Value::String(format!("write_file({resolved_s})")),
        Value::String("command(*)".into()),
    ];
    assert_eq!(allow, &expected);
}

#[test]
fn answer_and_commit() {
    let (dir, p) = setup();
    let script = write_fake_agy(
        dir.path(),
        "printf '%s %s\\n' \"$GOGGINS_TASK_TOKEN\" \"$GOGGINS_ADDR\" > journal/2026-11-17.md\njq -nc '{event:\"result\",result:{status:\"SUCCESS\",response:\"Done. See core.md:1\"}}'",
    );
    let _env = EnvGuard::set(&[
        ("GOGGINS_AGY", script.to_str().unwrap()),
        ("GOGGINS_ADDR", "127.0.0.1:17717"),
    ]);

    let out = coordinator::handle(
        &p,
        "Record today's progress",
        None, None,
        "t-1",
        "tok-abc",
        &Registry::default(),
    )
    .unwrap();
    assert_eq!(out.answer.as_deref(), Some("Done. See core.md:1"));
    assert!(
        out.failure.is_none(),
        "unexpected failure: {:?}",
        out.failure
    );
    assert!(out.commit.hash.is_some());

    let note = fs::read_to_string(p.memory.join("journal/2026-11-17.md")).unwrap();
    assert_eq!(note.trim(), "tok-abc 127.0.0.1:17717");

    let log = git_last_files(&p.memory);
    assert!(
        log.contains("task t-1: Record today's progress"),
        "log: {log}"
    );
    assert!(log.contains("journal/2026-11-17.md"), "log: {log}");
}

#[test]
fn refusal_is_failure() {
    let (dir, p) = setup();
    for redirect in ["", ">&2"] {
        let script = write_fake_agy(
            dir.path(),
            &format!("echo 'jetski: no output produced — tool denied' {redirect}\nexit 0"),
        );
        let _env = EnvGuard::set(&[("GOGGINS_AGY", script.to_str().unwrap())]);

        let out =
            coordinator::handle(&p, "Do something", None, None, "t-2", "", &Registry::default()).unwrap();
        assert!(out.answer.is_none());
        let failure = out.failure.expect("refusal must fail");
        assert!(
            failure.contains("refus") || failure.contains("jetski:"),
            "failure: {failure}"
        );
    }
}

#[test]
fn empty_output_is_failure() {
    let (dir, p) = setup();
    let script = write_fake_agy(dir.path(), "exit 0");
    let _env = EnvGuard::set(&[("GOGGINS_AGY", script.to_str().unwrap())]);

    let out =
        coordinator::handle(&p, "Say something", None, None, "t-3", "", &Registry::default()).unwrap();
    assert!(out.answer.is_none());
    assert!(out.failure.is_some());
}

#[test]
fn timeout_still_commits() {
    let (dir, p) = setup();
    let script = write_fake_agy(
        dir.path(),
        "echo 'partial note' > journal/partial.md\nsleep 10",
    );
    let _env = EnvGuard::set(&[
        ("GOGGINS_AGY", script.to_str().unwrap()),
        ("GOGGINS_TIMEOUT_SECS", "2"),
    ]);

    let out = coordinator::handle(
        &p,
        "Long running task",
        None, None,
        "t-4",
        "",
        &Registry::default(),
    )
    .unwrap();
    assert!(out.answer.is_none());
    let failure = out.failure.expect("timeout must fail");
    assert!(
        failure.to_lowercase().contains("time"),
        "expected timeout failure, got: {failure}"
    );
    assert!(out.commit.hash.is_some());

    let log = git_last_files(&p.memory);
    assert!(log.contains("journal/partial.md"), "log: {log}");
}

#[test]
fn history_keeps_the_last_twenty_turns_cut_to_two_thousand_characters() {
    let turn = |i: usize| coordinator::Turn {
        role: if i % 2 == 0 { "human" } else { "agent" }.into(),
        text: format!("t{i} {}", "x".repeat(3000)),
    };
    let turns: Vec<_> = (0..25).map(turn).collect();
    let text = coordinator::history_text(&turns).unwrap();
    assert!(
        text.starts_with("Earlier in this conversation:\n"),
        "{text}"
    );
    assert!(!text.contains("User: t4 ") && text.contains("User: t6 ") && text.contains("You: t5 "));
    assert_eq!(text.matches(": t").count(), 20);
    assert!(
        text.lines()
            .all(|l| l.chars().count() <= "User: ".len() + 2000)
    );
    assert_eq!(coordinator::history_text(&[]), None);
}

#[test]
fn steps_show_while_running_and_a_result_line_is_the_answer() {
    let (dir, p) = setup();
    let script = write_fake_agy(
        dir.path(),
        r#"echo '{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"tool","tool_info":{"name":"run_command","parameters":{"CommandLine":"goggins search sleep"}}}}'
echo '{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"agent_response","text_delta":"Sleep more."}}'
echo 'not json'
echo '{"event":"result","result":{"status":"SUCCESS","response":"Sleep more."}}'"#,
    );
    let _env = EnvGuard::set(&[("GOGGINS_AGY", script.to_str().unwrap())]);
    let live = Registry::default();
    live.begin("t-5");

    let out = coordinator::handle(&p, "How do I sleep?", None, None, "t-5", "", &live).unwrap();
    assert_eq!(out.answer.as_deref(), Some("Sleep more."));
    let view = live.get("t-5").unwrap();
    assert_eq!(view.steps[0].label, "Searching memory for sleep");
    assert_eq!(view.draft, "Sleep more.");
}

#[test]
fn output_without_a_result_line_is_a_failure() {
    let (dir, p) = setup();
    let script = write_fake_agy(dir.path(), "echo 'plain words'");
    let _env = EnvGuard::set(&[("GOGGINS_AGY", script.to_str().unwrap())]);

    let out =
        coordinator::handle(&p, "Say something", None, None, "t-6", "", &Registry::default()).unwrap();
    assert!(out.answer.is_none());
    assert!(
        out.failure
            .unwrap()
            .contains("without an answer: plain words")
    );
}

#[test]
fn stop_discards_the_session_changes_and_keeps_earlier_edits() {
    let (dir, p) = setup();
    fs::write(p.memory.join("core.md"), "# Core\nedited by hand\n").unwrap();
    let script = write_fake_agy(
        dir.path(),
        "echo 'half' >> core.md\necho 'new' > journal/half.md\necho '{\"event\":\"init\"}'\nsleep 10",
    );
    let _env = EnvGuard::set(&[("GOGGINS_AGY", script.to_str().unwrap())]);
    let live = Registry::default();
    let flag = live.begin("t-7");
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });

    let started = std::time::Instant::now();
    let out = coordinator::handle(&p, "Long task", None, None, "t-7", "", &live).unwrap();
    stopper.join().unwrap();
    assert!(
        started.elapsed().as_secs() < 8,
        "stop must kill the session"
    );
    assert_eq!(out.failure.as_deref(), Some(coordinator::STOPPED));
    assert!(out.answer.is_none() && out.commit.hash.is_none());
    assert_eq!(
        fs::read_to_string(p.memory.join("core.md")).unwrap(),
        "# Core\nedited by hand\n"
    );
    assert!(!p.memory.join("journal/half.md").exists());
    assert!(git_last_files(&p.memory).starts_with("changes made outside a request"));
}

#[test]
fn a_chat_resumes_its_session_and_starts_over_when_it_is_gone() {
    let (dir, p) = setup();
    // Echoes what it was asked to resume; "gone" is refused the way agy refuses it.
    let script = write_fake_agy(
        dir.path(),
        r#"case "$*" in *"--conversation gone"*) echo 'error: conversation "gone" not found' >&2; exit 1;; esac
resumed=none
case "$*" in *"--conversation kept"*) resumed=kept;; esac
case "$2" in *'Earlier in this conversation'*) resumed="$resumed with-history";; esac
echo '{"event":"init","conversation_id":"c-9"}'
jq -nc --arg r "$resumed" '{event:"result",result:{status:"SUCCESS",response:$r}}'"#,
    );
    let _env = EnvGuard::set(&[("GOGGINS_AGY", script.to_str().unwrap())]);
    let ask = |task: &str, subscription: &str, id: &str| {
        let session = goggins::live::Session {
            subscription: subscription.into(),
            id: id.into(),
        };
        let history = Some("Earlier in this conversation:\n\nUser: hi");
        coordinator::handle(&p, "Go on", history, Some(&session), task, "", &Registry::default())
            .unwrap()
    };

    let out = ask("t-8", "agy", "kept");
    assert_eq!(out.answer.as_deref(), Some("kept"));
    assert_eq!(out.session.unwrap().id, "c-9");

    let out = ask("t-9", "agy", "gone");
    assert_eq!(out.answer.as_deref(), Some("none with-history"));
    assert!(out.steps[0].label.contains("could not be resumed"));

    // A claude session is of no use to agy.
    let out = ask("t-10", "claude", "kept");
    assert_eq!(out.answer.as_deref(), Some("none with-history"));
    assert!(out.steps.is_empty());
}
