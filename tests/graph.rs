use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use goggins::markdown::{format_date, parse_date};
use goggins::paths::Paths;
use goggins::sandbox::{self, Launch, NetworkPolicy};
use goggins::{graph, index, memory};
use rusqlite::{Connection, params};
use tempfile::TempDir;

fn setup() -> (TempDir, Paths) {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    (dir, p)
}

#[test]
fn graph_links_aliases_idf_cooccurrence_and_related() {
    let (_dir, p) = setup();
    fs::write(
        p.memory.join("core.md"),
        "# Core\nFocus on [[domains/career]] and [[projects/alpha]].\n",
    )
    .unwrap();
    fs::write(
        p.memory.join("domains/career.md"),
        "---\ntags: [focus]\n---\n# Career\nLand target role.\n",
    )
    .unwrap();
    fs::write(
        p.memory.join("projects/alpha.md"),
        "---\ntags: [focus]\npeople:\n  - Bob\n---\n# Alpha\nBuild prototype.\n",
    )
    .unwrap();
    fs::write(
        p.memory.join("projects/beta.md"),
        "# Beta\nLong neglected side project.\n",
    )
    .unwrap();
    fs::write(
        p.memory.join("people/robert.md"),
        "---\naliases:\n  - Bob\n---\n# Robert\nMentor.\n",
    )
    .unwrap();
    fs::write(
        p.memory.join("projects/gamma.md"),
        "# Gamma\nRare topic.\n",
    )
    .unwrap();
    fs::write(
        p.memory.join("projects/delta.md"),
        "# Delta\nRare partner.\n",
    )
    .unwrap();

    // Career appears in every journal entry (low IDF); gamma & delta appear once together (high IDF).
    for day in ["2026-12-20", "2026-12-21", "2026-12-22", "2026-12-23"] {
        fs::write(
            p.memory.join(format!("journal/{day}.md")),
            "# Log\nWorked on career and alpha.\n",
        )
        .unwrap();
    }
    fs::write(
        p.memory.join("journal/2026-12-24.md"),
        "# Log\nWorked on career, gamma, and delta.\n",
    )
    .unwrap();

    let today = parse_date("2026-12-27").unwrap();
    index::update(&p).unwrap();
    graph::update_on(&p, today).unwrap();

    let by_alias = graph::related(&p, "Bob").unwrap().expect("alias resolves");
    assert_eq!(by_alias.id, "people/robert");
    assert!(by_alias.neighbors.iter().any(|n| n.id == "projects/alpha"));

    let by_stem = graph::related(&p, "alpha").unwrap().expect("stem resolves");
    assert_eq!(by_stem.id, "projects/alpha");
    assert!(by_stem.neighbors.iter().any(|n| n.id == "people/robert" && n.relation == "mentions"));
    assert!(by_stem.neighbors.iter().any(|n| n.id == "tag/focus" && n.relation == "tagged"));

    let gamma = graph::related(&p, "projects/gamma").unwrap().unwrap();
    let delta_w = gamma
        .neighbors
        .iter()
        .find(|n| n.id == "projects/delta" && n.relation == "co_occurs")
        .expect("gamma-delta co-occurrence")
        .weight;
    let career_w = gamma
        .neighbors
        .iter()
        .find(|n| n.id == "domains/career" && n.relation == "co_occurs")
        .expect("gamma-career co-occurrence")
        .weight;
    assert!(delta_w > career_w, "expected rare IDF weight {delta_w} > common {career_w}");
}

#[test]
fn facts_include_commitments_cold_goals_week_diff_and_sandbox_works() {
    let (_dir, p) = setup();
    let today = parse_date("2026-12-27").unwrap();
    fs::write(
        p.memory.join("core.md"),
        "# Core\nPrioritize [[domains/career]] and [[projects/stale]].\n",
    )
    .unwrap();
    fs::write(
        p.memory.join("commitments.md"),
        "# Commitments\n\
         - [x] 2026-12-01 | done: 2026-12-25 | Ship index\n\
         - [~] 2026-12-01 | missed: 2026-12-20 | Skip sugar\n\
         - [ ] 2026-12-01 | due: 2026-12-24 | Overdue call\n",
    )
    .unwrap();
    fs::write(p.memory.join("domains/career.md"), "# Career\n").unwrap();
    fs::write(p.memory.join("projects/stale.md"), "# Stale\n").unwrap();
    fs::write(
        p.memory.join("journal/2026-12-26.md"),
        "# Log\nFocused on career.\n",
    )
    .unwrap();
    fs::write(
        p.memory.join("journal/2026-12-01.md"),
        "# Log\nTouched stale.\n",
    )
    .unwrap();

    // Build an earlier snapshot representing 7 days ago, before projects/added existed.
    index::update(&p).unwrap();
    graph::update_on(&p, today - 7).unwrap();

    // Seed a node with a real new page so week_diff sees an addition.
    fs::write(p.memory.join("projects/added.md"), "# Added\nLinked to [[domains/career]].\n").unwrap();
    graph::update_on(&p, today).unwrap();

    // Verify older snapshots still drive the diff.
    let conn = Connection::open(&p.index_db).unwrap();
    let snap_day: String = conn
        .query_row(
            "SELECT day FROM graph_snapshots WHERE day = ?1",
            params![format_date(today - 7)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(snap_day, "2026-12-20");

    let report = graph::facts(&p, today).unwrap();
    assert_eq!(report.accountability.kept, 1);
    assert_eq!(report.accountability.missed, 1);
    assert_eq!(report.accountability.overdue, 1);
    assert!(
        report.pagerank.iter().any(|r| r.id == "domains/career" && r.in_core),
        "{:?}",
        report.pagerank
    );
    assert!(
        report
            .cold_goals
            .iter()
            .any(|g| g.id == "projects/stale" && g.days_since == Some(26)),
        "{:?}",
        report.cold_goals
    );
    let diff = report.week_diff.as_ref().expect("week diff present");
    assert_eq!(diff.baseline_day, "2026-12-20");
    assert!(diff.nodes_added >= 1 && diff.added_nodes.contains(&"projects/added".to_string()), "{diff:?}");

    // Verify both CLI commands work read-only inside bwrap with no write access to index_db.
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_goggins"));
    let out = sandbox::run(
        &p,
        &Launch {
            program: bin,
            args: vec!["facts".into()],
            timeout: Duration::from_secs(10),
            extra_ro: Vec::new(),
            memory: true,
            claude: false,
            dbus_secrets: false,
            network: NetworkPolicy::Offline,
            workdir: None,
            env: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(out.status, Some(0), "stderr: {}", out.stderr);
    assert!(out.stdout.contains("1 kept | 1 missed"), "stdout: {}", out.stdout);
    assert!(out.stdout.contains("projects/stale"), "stdout: {}", out.stdout);

    let rel_out = sandbox::run(
        &p,
        &Launch {
            program: PathBuf::from(env!("CARGO_BIN_EXE_goggins")),
            args: vec!["related".into(), "career".into()],
            timeout: Duration::from_secs(10),
            extra_ro: Vec::new(),
            memory: true,
            claude: false,
            dbus_secrets: false,
            network: NetworkPolicy::Offline,
            workdir: None,
            env: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(rel_out.status, Some(0), "stderr: {}", rel_out.stderr);
    assert!(rel_out.stdout.contains("projects/added"), "stdout: {}", rel_out.stdout);
}
