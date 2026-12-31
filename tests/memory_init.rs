use std::process::Command;

use goggins::{memory, paths::Paths};
use tempfile::TempDir;

#[test]
fn init_creates_vault_and_is_idempotent() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(dir.path(), &dir.path().join("creds"));

    memory::init(&p).unwrap();
    memory::init(&p).unwrap();

    for file in [
        "core.md",
        "commitments.md",
        "decisions.md",
        "money.md",
        "growth.md",
        "manual.md",
        "taxonomy.toml",
    ] {
        assert!(p.memory.join(file).is_file(), "missing file {file}");
    }
    for sub in [
        "domains",
        "projects",
        "people",
        "journal",
        "archive",
        "documents",
    ] {
        assert!(p.memory.join(sub).is_dir(), "missing dir {sub}");
    }

    let log = Command::new("git")
        .arg("-C")
        .arg(&p.memory)
        .args(["log", "--oneline"])
        .output()
        .unwrap();
    assert!(log.status.success());
    let log_str = String::from_utf8_lossy(&log.stdout);
    assert_eq!(log_str.lines().count(), 1, "expected 1 commit: {log_str}");

    let name = Command::new("git")
        .arg("-C")
        .arg(&p.memory)
        .args(["config", "user.name"])
        .output()
        .unwrap();
    assert!(name.status.success());
    assert_eq!(String::from_utf8_lossy(&name.stdout).trim(), "goggins");
}
