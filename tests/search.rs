use std::fs::{self, File};
use std::process::Command;
use std::time::{Duration, SystemTime};

use goggins::{index, memory, paths::Paths};
use tempfile::TempDir;

fn setup() -> (TempDir, Paths) {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(dir.path(), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    (dir, p)
}

#[test]
fn sections_are_indexed_with_lines() {
    let (_dir, p) = setup();
    fs::write(
        p.memory.join("domains/health.md"),
        "# Health\n\nGeneral notes.\n\n## Sleep\nEight hours of sleep every night.\n",
    )
    .unwrap();

    let count = index::update(&p).unwrap();
    assert!(count >= 1);

    let cards = index::search(&p, "sleep", 10).unwrap();
    assert!(!cards.is_empty());
    let card = &cards[0];
    assert_eq!(card.path, "domains/health.md");
    assert_eq!(card.line, 5);
    assert_eq!(card.title, "Sleep");
    assert!(
        card.to_string()
            .starts_with("domains/health.md:5  Sleep — "),
        "unexpected card format: {card}"
    );
}

#[test]
fn unchanged_files_are_skipped() {
    let (_dir, p) = setup();
    let health = p.memory.join("domains/health.md");
    fs::write(&health, "# Health\n\nBaseline.\n").unwrap();

    assert!(index::update(&p).unwrap() > 0);
    assert_eq!(index::update(&p).unwrap(), 0);

    // Touch mtime to a future timestamp without changing content; SHA-256 must skip re-index.
    let f = File::options().write(true).open(&health).unwrap();
    f.set_modified(SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    assert_eq!(index::update(&p).unwrap(), 0);
}

#[test]
fn taxonomy_expands_query() {
    let (_dir, p) = setup();
    fs::write(
        p.memory.join("taxonomy.toml"),
        "[tags]\nrunning = [\"run\", \"jogging\"]\n",
    )
    .unwrap();
    fs::write(
        p.memory.join("domains/fitness.md"),
        "---\ntags: [running]\n---\n# Fitness\nLogged ten kilometers this morning.\n",
    )
    .unwrap();

    index::update(&p).unwrap();

    let cards = index::search(&p, "jogging", 10).unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].path, "domains/fitness.md");
}

#[test]
fn aliases_are_entities() {
    let (_dir, p) = setup();
    fs::write(
        p.memory.join("people/robert.md"),
        "---\naliases:\n  - Bob\n---\n# Robert\nFriend from college.\n",
    )
    .unwrap();
    fs::write(
        p.memory.join("journal/2026-11-17.md"),
        "# Notes\nTalked with Bob about the weekend plan.\n",
    )
    .unwrap();

    index::update(&p).unwrap();

    let cards = index::search(&p, "bob", 10).unwrap();
    assert!(!cards.is_empty());
    assert_eq!(cards[0].path, "people/robert.md");
}

#[test]
fn old_journal_ranks_below_core() {
    let (_dir, p) = setup();
    let sentence = "Build a profitable software company before thirty.";
    fs::write(p.memory.join("core.md"), format!("# Core\n{sentence}\n")).unwrap();
    fs::write(
        p.memory.join("journal/2025-01-01.md"),
        format!("# Entry\n{sentence}\n"),
    )
    .unwrap();

    index::update(&p).unwrap();

    let cards = index::search(&p, "profitable software company", 10).unwrap();
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[0].path, "core.md");
    assert_eq!(cards[1].path, "journal/2025-01-01.md");
}

#[test]
fn deleted_files_leave_the_index() {
    let (_dir, p) = setup();
    let note = p.memory.join("projects/alpha.md");
    fs::write(&note, "# Alpha\nUnique xylophone prototype.\n").unwrap();

    index::update(&p).unwrap();
    assert_eq!(index::search(&p, "xylophone", 10).unwrap().len(), 1);

    fs::remove_file(&note).unwrap();
    index::update(&p).unwrap();
    assert!(index::search(&p, "xylophone", 10).unwrap().is_empty());
}

#[test]
fn archive_is_indexed_and_cli_works() {
    let (_dir, p) = setup();
    fs::write(
        p.memory.join("archive/old.md"),
        "# Archived\nSecretive aardvark artifact.\n",
    )
    .unwrap();
    fs::write(
        p.memory.join("domains/work.md"),
        "# Work\n\n## Focus\nDeep work blocks every morning.\n",
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_goggins");
    let idx_out = Command::new(bin)
        .env("GOGGINS_DATA", &p.data)
        .env("GOGGINS_CREDS", &p.creds)
        .arg("index")
        .output()
        .unwrap();
    assert!(
        idx_out.status.success(),
        "goggins index failed: {}",
        String::from_utf8_lossy(&idx_out.stderr)
    );

    let arch = index::search(&p, "aardvark", 10).unwrap();
    assert_eq!(arch.len(), 1);
    assert_eq!(arch[0].path, "archive/old.md");

    let search_out = Command::new(bin)
        .env("GOGGINS_DATA", &p.data)
        .env("GOGGINS_CREDS", &p.creds)
        .args(["search", "deep", "work"])
        .output()
        .unwrap();
    assert!(
        search_out.status.success(),
        "goggins search failed: {}",
        String::from_utf8_lossy(&search_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&search_out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with("domains/work.md:3  Focus — "));
}
