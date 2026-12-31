use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use goggins::paths::Paths;
use goggins::sandbox::{self, Launch, NetworkPolicy, RunOutput};
use tempfile::TempDir;

fn temp_paths() -> (TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    fs::create_dir_all(&p.memory).unwrap();
    fs::create_dir_all(&p.creds).unwrap();
    (dir, p)
}

fn sh_launch(script: &str, timeout: Duration) -> Launch {
    Launch {
        program: PathBuf::from("sh"),
        args: vec!["-c".into(), script.into()],
        timeout,
        extra_ro: Vec::new(),
        memory: true,
        claude: false,
        dbus_secrets: true,
        network: NetworkPolicy::Direct,
        workdir: None,
        env: Vec::new(),
    }
}

fn run_sh(p: &Paths, script: &str, timeout: Duration) -> RunOutput {
    sandbox::run(p, &sh_launch(script, timeout)).unwrap()
}

#[test]
fn memory_is_writable() {
    let (_dir, p) = temp_paths();
    let out = run_sh(&p, "echo x > note.md", Duration::from_secs(10));
    assert!(!out.timed_out);
    assert_eq!(out.status, Some(0), "stderr: {}", out.stderr);
    assert_eq!(
        fs::read_to_string(p.memory.join("note.md")).unwrap().trim(),
        "x"
    );
}

#[test]
fn secrets_and_state_are_hidden() {
    let (_dir, p) = temp_paths();
    let cred = p.creds.join("api-token.cred");
    fs::write(&cred, "secret").unwrap();
    fs::write(&p.state_db, "state").unwrap();

    let script = format!(
        "if cat '{}' >/dev/null 2>&1; then exit 10; fi; \
         if cat '{}' >/dev/null 2>&1; then exit 11; fi; \
         ls -A \"$HOME\"",
        cred.display(),
        p.state_db.display()
    );
    let out = run_sh(&p, &script, Duration::from_secs(10));
    assert!(!out.timed_out);
    assert_eq!(out.status, Some(0), "stderr: {}", out.stderr);
    let entries: BTreeSet<&str> = out.stdout.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(entries, BTreeSet::from([".gemini", ".local"]));
}

#[test]
fn gemini_is_read_only() {
    let (_dir, p) = temp_paths();
    let out = run_sh(
        &p,
        "touch \"$HOME/.gemini/antigravity-cli/settings.json\"",
        Duration::from_secs(10),
    );
    assert!(!out.timed_out);
    assert_ne!(out.status, Some(0));
}

#[test]
fn only_secret_service_on_bus() {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS")
        .filter(|v| !v.is_empty())
        .is_none()
    {
        return;
    }
    let (_dir, p) = temp_paths();
    let out = run_sh(
        &p,
        "busctl --user list --no-legend",
        Duration::from_secs(10),
    );
    assert!(!out.timed_out);
    assert_eq!(out.status, Some(0), "stderr: {}", out.stderr);
    let names: BTreeSet<&str> = out
        .stdout
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| !name.starts_with(':'))
        .collect();
    assert_eq!(
        names,
        BTreeSet::from(["org.freedesktop.DBus", "org.freedesktop.secrets"])
    );
}

#[test]
fn timeout_kills_process_group() {
    let (_dir, p) = temp_paths();
    let marker = format!("0.000{:06}", std::process::id());
    let script = format!("sleep 100 {marker} & sleep 100 {marker}");
    let start = Instant::now();
    let out = run_sh(&p, &script, Duration::from_secs(2));
    let elapsed = start.elapsed();

    assert!(out.timed_out);
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");

    let pgrep = Command::new("pgrep")
        .arg("-f")
        .arg(&marker)
        .output()
        .unwrap();
    assert!(
        !pgrep.status.success(),
        "leftover sleep processes: {}",
        String::from_utf8_lossy(&pgrep.stdout)
    );
}

#[test]
fn no_memory_profile_hides_memory() {
    let (_dir, p) = temp_paths();
    fs::write(p.memory.join("note.md"), "secret").unwrap();
    fs::write(&p.index_db, "index").unwrap();

    let script = format!(
        "if ls '{}' >/dev/null 2>&1; then exit 10; fi; \
         if cat '{}' >/dev/null 2>&1; then exit 11; fi; \
         pwd",
        p.memory.display(),
        p.index_db.display()
    );
    let mut launch = sh_launch(&script, Duration::from_secs(10));
    launch.memory = false;
    let out = sandbox::run(&p, &launch).unwrap();
    assert!(!out.timed_out);
    assert_eq!(out.status, Some(0), "stderr: {}", out.stderr);
    assert_eq!(out.stdout.trim(), "/tmp");
}

#[test]
fn claude_profile_exposes_only_claude() {
    let (_dir, p) = temp_paths();
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let mut launch = sh_launch("ls -A \"$HOME\"", Duration::from_secs(10));
    launch.memory = false;
    launch.claude = true;

    let args = sandbox::bwrap_args(&p, &launch, None).unwrap();
    for name in [".claude", ".claude.json"] {
        let path = home.join(name);
        if path.exists() {
            let s = path.to_str().unwrap();
            assert!(
                args.windows(3).any(|w| w == ["--bind", s, s]),
                "missing rw bind for {s}"
            );
        }
    }

    let out = sandbox::run(&p, &launch).unwrap();
    assert!(!out.timed_out);
    assert_eq!(out.status, Some(0), "stderr: {}", out.stderr);
    let entries: BTreeSet<&str> = out.stdout.lines().filter(|l| !l.is_empty()).collect();
    let mut expected = BTreeSet::from([".local"]);
    if home.join(".claude").exists() {
        expected.insert(".claude");
    }
    if home.join(".claude.json").exists() {
        expected.insert(".claude.json");
    }
    assert_eq!(entries, expected);
    assert!(!entries.contains(".gemini"));
}

#[test]
fn env_is_passed() {
    let (_dir, p) = temp_paths();
    let mut launch = sh_launch("printf '%s' \"$GOGGINS_TEST_VAR\"", Duration::from_secs(10));
    launch.env = vec![("GOGGINS_TEST_VAR".into(), "hello-sandbox".into())];
    let out = sandbox::run(&p, &launch).unwrap();
    assert!(!out.timed_out);
    assert_eq!(out.status, Some(0), "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "hello-sandbox");
}

#[test]
fn lines_arrive_while_running_and_cancel_kills() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_dir, p) = temp_paths();
    let cancel = AtomicBool::new(false);
    let mut seen = Vec::new();
    let start = Instant::now();
    let launch = sh_launch("echo one; echo two; sleep 30; echo never", Duration::from_secs(60));
    let out = sandbox::run_with(
        &p,
        &launch,
        &mut |line| {
            seen.push(line.to_owned());
            if line == "two" {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    )
    .unwrap();
    assert_eq!(seen, ["one", "two"]);
    assert!(out.cancelled && !out.timed_out);
    assert_eq!(out.stdout, "one\ntwo\n");
    assert!(start.elapsed() < Duration::from_secs(10));
}
