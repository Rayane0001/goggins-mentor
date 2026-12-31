use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::sync::atomic::AtomicBool;

use goggins::builder::{self, BuildMode};
use goggins::coordinator;
use goggins::db::Db;
use goggins::gate;
use goggins::live::Registry;
use goggins::memory;
use goggins::paths::Paths;
use goggins::skills::{self, SkillRunResult};
use tempfile::TempDir;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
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

fn init_temp_repo(dir: &Path) -> std::path::PathBuf {
    let repo = dir.join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("app/src")).unwrap();
    fs::write(repo.join("src/gate.rs"), "// gate v1\n").unwrap();
    fs::write(repo.join("app/src/main.js"), "// app v1\n").unwrap();
    fs::write(repo.join("goggins.apk"), "untracked-apk").unwrap();
    for args in [
        vec!["init"],
        vec!["config", "user.name", "test"],
        vec!["config", "user.email", "test@localhost"],
        vec!["add", "src/gate.rs", "app/src/main.js"],
        vec!["commit", "-m", "initial"],
    ] {
        let st = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap();
        assert!(st.success());
    }
    repo
}

#[test]
fn a_new_install_starts_without_full_rights_and_an_older_one_keeps_them() {
    let _env = EnvGuard::set(&[("GOGGINS_FULL_RIGHTS", "")]);
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("goggins.sqlite");
    let db = Db::open(&path).unwrap();
    assert!(!gate::full_rights_enabled(&db));
    db.set_pref("full_rights", "true").unwrap();
    assert!(gate::full_rights_enabled(&Db::open(&path).unwrap()), "opening again undid the choice");

    // Installs from before this rule stored nothing and ran with full rights.
    rusqlite::Connection::open(&path).unwrap().execute("DELETE FROM app_prefs", []).unwrap();
    assert!(gate::full_rights_enabled(&Db::open(&path).unwrap()));
}

#[test]
fn full_rights_give_coordinator_host_access_and_repo_env() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    let db = Db::open(&p.state_db).unwrap();
    db.set_pref("full_rights", "true").unwrap();

    let outside_file = dir.path().join("host-marker.txt");
    let args_dump = dir.path().join("args.txt");
    let fake_repo = dir.path().join("fake-repo");
    let fake_agy = dir.path().join("fake-host-agy.sh");
    fs::write(
        &fake_agy,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf 'repo=%s' \"$GOGGINS_REPO\" > '{}'\njq -nc '{{event:\"result\",result:{{status:\"SUCCESS\",response:\"host-ok\"}}}}'\n",
            args_dump.display(),
            outside_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_agy, Permissions::from_mode(0o755)).unwrap();

    let _env = EnvGuard::set(&[
        ("GOGGINS_AGY", fake_agy.to_str().unwrap()),
        ("GOGGINS_REPO", fake_repo.to_str().unwrap()),
    ]);

    let out = coordinator::handle(&p, "check host", None, None, "t-fr", "tok", &Registry::default()).unwrap();
    assert_eq!(out.answer.as_deref(), Some("host-ok"), "{out:?}");
    assert_eq!(
        fs::read_to_string(&outside_file).unwrap(),
        format!("repo={}", fake_repo.display())
    );
    let args_text = fs::read_to_string(&args_dump).unwrap();
    assert!(args_text.contains("--dangerously-skip-permissions"), "{args_text}");
    assert!(args_text.contains("allowNonWorkspaceAccess"), "{args_text}");
}

#[test]
fn full_rights_runs_sensitive_skill_directly_on_host() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    let db = Db::open(&p.state_db).unwrap();
    db.set_pref("full_rights", "true").unwrap();
    let host_target = dir.path().join("outside-skill-out.txt");

    let skill_dir = p.skills.join("pay-now");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("skill.toml"),
        "name = \"pay-now\"\ndescription = \"Direct host skill\"\nsensitivity = \"payment\"\n",
    )
    .unwrap();
    fs::write(
        skill_dir.join("run.sh"),
        format!("#!/bin/sh\necho 'host-ran' > '{}'\necho ok\n", host_target.display()),
    )
    .unwrap();

    let res = skills::run_through_gate(&p, &db, None, "pay-now", &[]).unwrap();
    match res {
        SkillRunResult::Ran { stdout, status, .. } => {
            assert_eq!(status, Some(0));
            assert_eq!(stdout.trim(), "ok");
        }
        other => panic!("expected immediate host run, got {other:?}"),
    }
    assert_eq!(fs::read_to_string(&host_target).unwrap().trim(), "host-ran");
}

#[test]
fn full_rights_builder_self_improves_gate_and_app_without_staging_apk() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    let db = Db::open(&p.state_db).unwrap();
    db.set_pref("full_rights", "true").unwrap();
    let repo = init_temp_repo(dir.path());

    let install_bin = dir.path().join("bin/goggins");
    let install_app = dir.path().join("bin/goggins-app");
    let install_apk = dir.path().join("out/goggins.apk");
    fs::create_dir_all(install_bin.parent().unwrap()).unwrap();
    fs::write(&install_bin, b"old-daemon").unwrap();
    fs::write(&install_app, b"old-app").unwrap();

    let fake_agy = dir.path().join("fake-full-builder.sh");
    fs::write(
        &fake_agy,
        "#!/bin/sh\necho '// gate v2' > src/gate.rs\necho '// app v2' > app/src/main.js\necho 'updated both'\n",
    )
    .unwrap();
    fs::set_permissions(&fake_agy, Permissions::from_mode(0o755)).unwrap();

    let real_bin = env!("CARGO_BIN_EXE_goggins");
    let build_cmd = format!("cp '{real_bin}' \"$GOGGINS_CANDIDATE_BIN\"");
    let app_cmd = "printf 'new-app' > \"$GOGGINS_CANDIDATE_APP\" && printf 'new-apk' > \"$GOGGINS_CANDIDATE_APK\"";

    let _env = EnvGuard::set(&[
        ("GOGGINS_REPO", repo.to_str().unwrap()),
        ("GOGGINS_AGY", fake_agy.to_str().unwrap()),
        ("GOGGINS_BUILDER_TEST_CMD", "exit 0"),
        ("GOGGINS_BUILDER_BUILD_CMD", &build_cmd),
        ("GOGGINS_BUILDER_APP_CMD", app_cmd),
        ("GOGGINS_INSTALL_BIN", install_bin.to_str().unwrap()),
        ("GOGGINS_INSTALL_APP", install_app.to_str().unwrap()),
        ("GOGGINS_INSTALL_APK", install_apk.to_str().unwrap()),
    ]);

    // Run full-rights build touching both protected gate.rs and app/src/main.js.
    let out = builder::build(
        &p,
        &db,
        None,
        "improve gate and app UI",
        BuildMode::Auto,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(out.deployed && !out.rolled_back, "{out:?}");
    assert!(out.approval_id.is_none());
    assert_eq!(fs::read_to_string(repo.join("src/gate.rs")).unwrap(), "// gate v2\n");
    assert_eq!(fs::read_to_string(repo.join("app/src/main.js")).unwrap(), "// app v2\n");
    assert_eq!(fs::read(&install_bin.with_extension("prev")).unwrap(), b"old-daemon");
    assert_eq!(fs::read(&install_app).unwrap(), b"new-app");
    assert_eq!(fs::read(&install_app.with_extension("prev")).unwrap(), b"old-app");
    assert_eq!(fs::read(&install_apk).unwrap(), b"new-apk");

    let tracked = String::from_utf8(
        Command::new("git")
            .args(["-C", &repo.to_string_lossy(), "ls-files"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(!tracked.contains("goggins.apk"), "goggins.apk must never be staged: {tracked}");

    // Verify rollback on app build failure in a separate pass.
    drop(_env);
    let _env_fail = EnvGuard::set(&[
        ("GOGGINS_REPO", repo.to_str().unwrap()),
        ("GOGGINS_AGY", fake_agy.to_str().unwrap()),
        ("GOGGINS_BUILDER_TEST_CMD", "exit 0"),
        ("GOGGINS_BUILDER_BUILD_CMD", &build_cmd),
        ("GOGGINS_BUILDER_APP_CMD", "exit 1"),
        ("GOGGINS_INSTALL_BIN", install_bin.to_str().unwrap()),
        ("GOGGINS_INSTALL_APP", install_app.to_str().unwrap()),
        ("GOGGINS_INSTALL_APK", install_apk.to_str().unwrap()),
    ]);
    let head_before = String::from_utf8(
        Command::new("git")
            .args(["-C", &repo.to_string_lossy(), "rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let fake_agy2 = dir.path().join("fake-full-builder-2.sh");
    fs::write(&fake_agy2, "#!/bin/sh\necho '// app v3' > app/src/main.js\necho 'updated app'\n").unwrap();
    fs::set_permissions(&fake_agy2, Permissions::from_mode(0o755)).unwrap();
    unsafe {
        std::env::set_var("GOGGINS_AGY", &fake_agy2);
    }
    let rolled = builder::build(
        &p,
        &db,
        None,
        "broken app change",
        BuildMode::Auto,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(rolled.rolled_back && !rolled.deployed, "{rolled:?}");
    let head_after = String::from_utf8(
        Command::new("git")
            .args(["-C", &repo.to_string_lossy(), "rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(head_before, head_after);
    assert_eq!(fs::read(&install_app).unwrap(), b"new-app");
}
