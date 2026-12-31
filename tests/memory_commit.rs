use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use goggins::{memory, paths::Paths, scrub::SecretKind};
use tempfile::TempDir;

fn setup() -> (TempDir, Paths) {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(dir.path(), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    (dir, p)
}

fn git_stdout(memory_dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(memory_dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {:?} failed", args);
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn commit_scrubs_then_commits() {
    let (_dir, p) = setup();
    let bob = p.memory.join("people/bob.md");
    fs::write(&bob, "Bob card: 4111 1111 1111 1111\n").unwrap();

    let c = memory::commit(&p, "add bob").unwrap();
    assert!(c.hash.is_some());
    assert_eq!(
        c.removed,
        vec![(PathBuf::from("people/bob.md"), 1, SecretKind::CardNumber)]
    );

    let on_disk = fs::read_to_string(&bob).unwrap();
    assert!(!on_disk.contains("4111"));
    assert_eq!(on_disk, "Bob card: [removed by Goggins: card number]\n");

    let in_git = git_stdout(&p.memory, &["show", "HEAD:people/bob.md"]);
    assert!(!in_git.contains("4111"));
    assert_eq!(in_git, on_disk);
}

#[test]
fn commit_nothing_changed_returns_none() {
    let (_dir, p) = setup();
    let c = memory::commit(&p, "noop").unwrap();
    assert!(c.hash.is_none());
    assert!(c.removed.is_empty());
}

#[test]
fn undo_restores_previous_content() {
    let (_dir, p) = setup();
    let core = p.memory.join("core.md");
    let before = fs::read_to_string(&core).unwrap();
    fs::write(&core, format!("{before}train at 6am\n")).unwrap();

    let c = memory::commit(&p, "add training").unwrap();
    let hash = c.hash.unwrap();

    let revert_hash = memory::undo(&p, &hash).unwrap();
    assert!(!revert_hash.is_empty());
    assert_eq!(fs::read_to_string(&core).unwrap(), before);

    let log = git_stdout(&p.memory, &["log", "--oneline"]);
    assert!(log.contains("Revert"), "expected Revert in git log: {log}");
}

#[test]
fn undo_rejects_bad_hash() {
    let (_dir, p) = setup();
    assert!(memory::undo(&p, "zzz").is_err());
    assert!(memory::undo(&p, "deadbeef").is_err());
    assert!(git_stdout(&p.memory, &["status", "--porcelain"]).is_empty());
}

#[test]
fn undo_conflict_aborts_cleanly() {
    let (_dir, p) = setup();
    let core = p.memory.join("core.md");

    fs::write(&core, "# Version A\n").unwrap();
    let hash_a = memory::commit(&p, "commit A").unwrap().hash.unwrap();

    fs::write(&core, "# Version B\n").unwrap();
    memory::commit(&p, "commit B").unwrap();

    let err = memory::undo(&p, &hash_a).unwrap_err();
    assert_eq!(
        err.downcast_ref(),
        Some(&memory::Refused::Conflict),
        "{err:#}"
    );
    assert!(git_stdout(&p.memory, &["status", "--porcelain"]).is_empty());
    assert_eq!(fs::read_to_string(&core).unwrap(), "# Version B\n");
}

#[test]
fn undo_of_a_change_later_ones_took_out_is_refused_plainly() {
    let (_dir, p) = setup();
    let core = p.memory.join("core.md");
    let before = fs::read_to_string(&core).unwrap();

    fs::write(&core, format!("{before}train at 6am\n")).unwrap();
    let c = memory::commit(&p, "add training").unwrap();
    assert_eq!(c.files, ["core.md"]);
    fs::write(&core, &before).unwrap();
    memory::commit(&p, "drop training").unwrap();

    let err = memory::undo(&p, &c.hash.unwrap()).unwrap_err();
    assert_eq!(err.downcast_ref(), Some(&memory::Refused::NothingLeft), "{err:#}");
    assert!(git_stdout(&p.memory, &["status", "--porcelain"]).is_empty());
}

#[test]
fn undo_of_a_deleted_file_is_a_conflict() {
    let (_dir, p) = setup();
    let bob = p.memory.join("people/bob.md");
    fs::write(&bob, "Bob A\n").unwrap();
    memory::commit(&p, "add bob").unwrap();
    fs::write(&bob, "Bob B\n").unwrap();
    let hash = memory::commit(&p, "edit bob").unwrap().hash.unwrap();
    fs::remove_file(&bob).unwrap();
    memory::commit(&p, "delete bob").unwrap();

    let err = memory::undo(&p, &hash).unwrap_err();
    assert_eq!(err.downcast_ref(), Some(&memory::Refused::Conflict), "{err:#}");
    assert!(git_stdout(&p.memory, &["status", "--porcelain"]).is_empty());
}
