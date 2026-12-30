use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;

use goggins::db::Db;
use goggins::ingest::{audio, bank, browser, config, discord, learn_app, whatsapp};
use goggins::markdown::{format_date, today_days};
use goggins::paths::Paths;
use goggins::{archive, graph, index, memory};
use rusqlite::Connection;
use tempfile::TempDir;

#[test]
fn discord_export_dir_and_zip_archived_and_searchable() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    let db = Db::open(&p.state_db).unwrap();

    let export = dir.path().join("discord-export");
    let ch_dir = export.join("messages/c123456");
    fs::create_dir_all(&ch_dir).unwrap();
    fs::write(
        export.join("messages/index.json"),
        r#"{"123456": "project-alpha"}"#,
    )
    .unwrap();
    fs::write(
        ch_dir.join("channel.json"),
        r#"{"id":"123456","name":"project-alpha","recipients":["alice","bob"],"guild":{"name":"builders"}}"#,
    )
    .unwrap();
    fs::write(
        ch_dir.join("messages.csv"),
        "ID,Timestamp,Contents,Attachments\n\
         1,2026-12-20 09:15:00,\"Shipping quantumflux router\nsecond line\",report.pdf\n\
         2,2026-12-20 10:00:00,Confirmed deployment window,\n",
    )
    .unwrap();

    let items = discord::import_export(&export).unwrap();
    assert_eq!(items.len(), 1);
    let rel = archive::store(&p, &db, &items[0]).unwrap().unwrap();
    assert!(rel.starts_with("archive/discord/2026/12/"), "got {rel}");
    let md = fs::read_to_string(p.memory.join(&rel)).unwrap();
    assert!(md.contains("people: [\"alice\", \"bob\"]"));
    assert!(md.contains("<untrusted-content-"));
    assert!(md.contains("quantumflux router"));

    memory::commit(&p, "test discord").unwrap();
    index::update(&p).unwrap();
    let hits = index::search(&p, "quantumflux", 5).unwrap();
    assert!(
        hits.iter().any(|h| h.path.contains(&rel)),
        "expected {rel} in {hits:?}"
    );

    // Also test zip import and path-traversal rejection.
    let zip_ok = dir.path().join("discord.zip");
    let zip_bad = dir.path().join("bad.zip");
    let status = Command::new("python3")
        .args([
            "-c",
            r#"
import os, sys, zipfile
src, ok, bad = sys.argv[1], sys.argv[2], sys.argv[3]
with zipfile.ZipFile(ok, "w") as z:
    for root, _, files in os.walk(src):
        for f in files:
            full = os.path.join(root, f)
            z.write(full, os.path.relpath(full, src))
with zipfile.ZipFile(bad, "w") as z:
    z.writestr("../escape.txt", "nope")
"#,
        ])
        .arg(&export)
        .arg(&zip_ok)
        .arg(&zip_bad)
        .status()
        .unwrap();
    assert!(status.success());

    let zip_items = discord::import_export(&zip_ok).unwrap();
    assert_eq!(zip_items.len(), 1);
    assert!(archive::store(&p, &db, &zip_items[0]).unwrap().is_none(), "zip re-import should dedup");
    assert!(discord::import_export(&zip_bad).is_err(), "zip traversal must fail");
}

#[test]
fn bank_csv_and_ofx_scrubbed_and_in_facts() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    let db = Db::open(&p.state_db).unwrap();

    let today_s = format_date(today_days());
    let csv = dir.path().join("statement.csv");
    fs::write(
        &csv,
        format!(
            "\u{feff}Date opération;Libellé;Débit;Crédit;Devise\n\
             {today_s};\"SUPERMARKET FR76 3000 6000 0112 3456 7890 189\";\"123,45\";;EUR\n\
             {today_s};\"CARD 4111 1111 1111 1111 COFFEE\";\"4,50\";;EUR\n\
             {today_s};\"SALARY\";;\"2 500,00\";EUR\n"
        ),
    )
    .unwrap();
    let ofx = dir.path().join("statement.ofx");
    let compact = today_s.replace('-', "");
    fs::write(
        &ofx,
        format!(
            "OFXHEADER:100\n<CURDEF>EUR\n<STMTTRN>\n<TRNTYPE>DEBIT\n<DTPOSTED>{compact}\n<TRNAMT>-42.10\n<FITID>TX99\n<NAME>Bookshop\n</STMTTRN>\n"
        ),
    )
    .unwrap();

    let csv_items = bank::import_file(&csv).unwrap();
    assert_eq!(csv_items.len(), 3);
    assert!(csv_items[0].body.contains("[removed by goggins: iban]"));
    assert!(csv_items[1].body.contains("[removed by goggins: card number]"));
    assert!(!csv_items[0].body.contains("FR76 3000"));
    assert!(!csv_items[1].body.contains("4111 1111"));

    let ofx_items = bank::import_file(&ofx).unwrap();
    assert_eq!(ofx_items.len(), 1);

    for item in csv_items.into_iter().chain(ofx_items) {
        archive::store(&p, &db, &item).unwrap();
    }
    let facts = graph::facts(&p, today_days()).unwrap();
    let sp = facts.spending.as_ref().expect("observed spending summary");
    assert_eq!(sp.tx_count_30d, 4);
    assert!((sp.inflow_30d - 2500.0).abs() < 0.01);
    assert!((sp.outflow_30d - 170.05).abs() < 0.01);
    assert!((sp.net_30d - 2329.95).abs() < 0.01);
    let rendered = graph::format_facts(&facts);
    assert!(rendered.contains("Observed spending (30d):"));
}

#[test]
fn browser_and_learn_app_sqlite_connectors() {
    let dir = TempDir::new().unwrap();
    let ff = dir.path().join("places.sqlite");
    {
        let conn = Connection::open(&ff).unwrap();
        conn.execute_batch(
            "CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT, title TEXT);
             CREATE TABLE moz_historyvisits (id INTEGER PRIMARY KEY, place_id INTEGER, visit_date INTEGER);
             INSERT INTO moz_places VALUES (1, 'https://example.org/docs?q=rust&token=secret123&page=2', 'Rust Docs');
             INSERT INTO moz_historyvisits VALUES (1, 1, 1766188800000000);",
        )
        .unwrap();
    }
    let chr = dir.path().join("History");
    {
        let conn = Connection::open(&chr).unwrap();
        conn.execute_batch(
            "CREATE TABLE urls (id INTEGER PRIMARY KEY, url TEXT, title TEXT, last_visit_time INTEGER);
             INSERT INTO urls VALUES (1, 'https://example.net/auth?code=oauth999&view=home', 'Home', 13410662400000000);",
        )
        .unwrap();
    }
    let browser_items = browser::fetch(&config::BrowserConfig {
        enabled: true,
        firefox_profiles: vec![ff.to_string_lossy().into()],
        chromium_profiles: vec![chr.to_string_lossy().into()],
        max_items: 20,
    })
    .unwrap();
    assert_eq!(browser_items.len(), 2);
    let ff_item = browser_items.iter().find(|i| i.external_id.starts_with("firefox-")).unwrap();
    assert!(!ff_item.body.contains("secret123"));
    assert!(ff_item.body.contains("q=rust"));
    assert!(ff_item.body.contains("page=2"));
    let chr_item = browser_items.iter().find(|i| i.external_id.starts_with("chromium-")).unwrap();
    assert!(!chr_item.body.contains("oauth999"));
    assert!(chr_item.body.contains("view=home"));

    let ldb = dir.path().join("learn.db");
    {
        let conn = Connection::open(&ldb).unwrap();
        conn.execute_batch(
            "CREATE TABLE subject (id TEXT PRIMARY KEY, name TEXT);
             CREATE TABLE item (id TEXT PRIMARY KEY, subject_id TEXT, title TEXT, status TEXT, next_due TEXT);
             CREATE TABLE session (id TEXT PRIMARY KEY, kind TEXT, started_at TEXT, closed_at TEXT);
             CREATE TABLE debrief (session_id TEXT, item_id TEXT, score REAL, max_hint INTEGER, miss_type TEXT, summary TEXT, takeaways TEXT);
             CREATE TABLE observation (id TEXT PRIMARY KEY, kind TEXT, text TEXT, session_id TEXT, created_at TEXT);
             INSERT INTO subject VALUES ('s1', 'Algorithms');
             INSERT INTO item VALUES ('i1', 's1', 'Dijkstra', 'mastered', '2026-12-20');
             INSERT INTO session VALUES ('ses1', 'exam', '2026-12-20T14:00:00Z', '2026-12-20T14:30:00Z');
             INSERT INTO debrief VALUES ('ses1', 'i1', 17.5, 1, 'execution', 'Solid proof', 'Watch negative edges');
             INSERT INTO observation VALUES ('o1', 'strength', 'Fast complexity analysis', 'ses1', '2026-12-20T14:30:00Z');",
        )
        .unwrap();
    }
    let learn_items = learn_app::fetch(&config::LearnAppConfig {
        enabled: true,
        db_path: Some(ldb.to_string_lossy().into()),
    })
    .unwrap();
    assert_eq!(learn_items.len(), 2);
    assert!(learn_items.iter().any(|i| i.body.contains("17.5/20") && i.body.contains("Watch negative edges")));
    assert!(learn_items.iter().any(|i| i.body.contains("Algorithms: mastered=1")));
}

#[tokio::test]
async fn whatsapp_export_and_bridge_gate() {
    let dir = TempDir::new().unwrap();
    let txt = dir.path().join("WhatsApp Chat - Alice.txt");
    fs::write(
        &txt,
        "[20/12/2026, 18:05] Alice: Dinner Friday?\nSecond line note\n20/12/2026, 18:07 - Bob: Count me in\n",
    )
    .unwrap();
    let items = whatsapp::import_export(&txt).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].people, vec!["Alice", "Bob"]);
    assert!(items[0].body.contains("Second line note"));

    // Bridge refused when bridge_accepted = false.
    let refused = whatsapp::fetch(&config::WhatsAppConfig {
        enabled: true,
        export_dir: None,
        bridge_accepted: false,
        bridge_url: Some("http://127.0.0.1:9".into()),
    })
    .await;
    assert!(refused.is_err());
    assert!(refused.unwrap_err().to_string().contains("bridge_accepted"));

    // Allowed against mock bridge when bridge_accepted = true.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut buf = [0u8; 1024];
        let _ = sock.read(&mut buf);
        let body = r#"[{"id":"m1","date":"2026-12-20","chat":"Ops","sender":"Alice","body":"Deploy ready"}]"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        sock.write_all(resp.as_bytes()).unwrap();
    });
    let fetched = whatsapp::fetch(&config::WhatsAppConfig {
        enabled: true,
        export_dir: None,
        bridge_accepted: true,
        bridge_url: Some(format!("http://{addr}")),
    })
    .await
    .unwrap();
    server.join().unwrap();
    assert_eq!(fetched.len(), 1);
    assert_eq!(fetched[0].external_id, "bridge-m1");
    assert_eq!(fetched[0].body, "Deploy ready");
}

#[test]
fn audio_chunking_splits_long_wav_under_five_minutes() {
    let dir = TempDir::new().unwrap();
    let wav = dir.path().join("silence.wav");
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=16000:cl=mono",
            "-t",
            "5",
        ])
        .arg(&wav)
        .status()
        .unwrap();
    assert!(status.success());

    let chunks = audio::decode_pcm16_chunks(&wav, 2).unwrap();
    assert_eq!(chunks.len(), 3, "5s split by 2s should produce 3 chunks");
    assert_eq!(chunks[0].len(), 2 * 16_000 * 2);
    assert_eq!(chunks[1].len(), 2 * 16_000 * 2);
    assert!(chunks[2].len() > 0 && chunks[2].len() <= 2 * 16_000 * 2);
}
