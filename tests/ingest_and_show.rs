use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use goggins::db::Db;
use goggins::ingest::{self, config as ingest_config};
use goggins::markdown::{format_date, today_days};
use goggins::paths::Paths;
use goggins::speak;
use goggins::{creds, graph, index, memory, show, triage};
use tempfile::TempDir;

const TOKEN: &str = "test-phase3-token";

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_http_mock(day: String) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let handle = thread::spawn(move || {
        for _ in 0..8 {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            if r.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                    break;
                }
            }
            let path = line.split_whitespace().nth(1).unwrap_or("/");
            let (ctype, body) = match path {
                "/rss.xml" => (
                    "application/xml",
                    format!(
                        "<rss version=\"2.0\"><channel><title>Tech</title><item><guid>rss-1</guid><title>Rust Release</title><link>https://example.org/rust</link><pubDate>{day}T08:00:00Z</pubDate><description><![CDATA[<p>New compiler <b>speedup</b>.</p>]]></description></item></channel></rss>"
                    ),
                ),
                "/cal.ics" => {
                    let compact = day.replace('-', "");
                    (
                        "text/calendar",
                        format!(
                            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:evt-1\r\nDTSTART:{compact}T090000Z\r\nSUMMARY:Review Sprint\r\nDESCRIPTION:Line one\r\n  continued here\r\nORGANIZER:mailto:alice@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
                        ),
                    )
                }
                "/weather.json" => (
                    "application/json",
                    format!(
                        "{{\"current\":{{\"temperature_2m\":8.5,\"apparent_temperature\":6.0,\"wind_speed_10m\":12.0,\"weather_code\":2}},\"daily\":{{\"time\":[\"{day}\"],\"temperature_2m_max\":[11.0],\"temperature_2m_min\":[4.0],\"precipitation_probability_max\":[20],\"weather_code\":[2]}}}}"
                    ),
                ),
                _ => ("text/plain", "not found".into()),
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (base, handle)
}

fn spawn_imap_mock(day: String) -> (u16, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hdr = format!(
        "From: Alice <alice@example.com>\r\nTo: me@example.com\r\nSubject: Deadline Reminder\r\nMessage-ID: <msg-1@example.com>\r\nDate: {day}\r\nContent-Transfer-Encoding: quoted-printable\r\nContent-Type: text/html\r\n\r\n"
    );
    let body = "<p>Submit report=20\u{200b}tomorrow.</p>";
    let handle = thread::spawn(move || {
        for _ in 0..2 {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            let mut r = BufReader::new(s.try_clone().unwrap());
            let _ = s.write_all(b"* OK mock IMAP ready\r\n");
            let _ = s.flush();
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let mut parts = line.split_whitespace();
                let tag = parts.next().unwrap_or("A0");
                let cmd = parts.next().unwrap_or("");
                match cmd {
                    "LOGIN" | "EXAMINE" => {
                        let _ = write!(s, "{tag} OK done\r\n");
                    }
                    "UID" => {
                        let sub = parts.next().unwrap_or("");
                        if sub == "SEARCH" {
                            let _ = write!(s, "* SEARCH 42\r\n{tag} OK search done\r\n");
                        } else {
                            let _ = write!(
                                s,
                                "* 1 FETCH (UID 42 BODY[HEADER.FIELDS (FROM TO SUBJECT DATE MESSAGE-ID IN-REPLY-TO REFERENCES CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] {{{}}}\r\n{hdr} BODY[TEXT] {{{}}}\r\n{body})\r\n{tag} OK fetch done\r\n",
                                hdr.len(),
                                body.len()
                            );
                        }
                    }
                    "LOGOUT" => {
                        let _ = write!(s, "* BYE\r\n{tag} OK bye\r\n");
                        break;
                    }
                    _ => {
                        let _ = write!(s, "{tag} OK ignored\r\n");
                    }
                }
                let _ = s.flush();
            }
        }
    });
    (port, handle)
}

fn spawn_smtp_mock() -> (u16, Arc<Mutex<String>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = Arc::new(Mutex::new(String::new()));
    let recv_c = received.clone();
    let handle = thread::spawn(move || {
        let Ok((mut s, _)) = listener.accept() else {
            return;
        };
        let mut r = BufReader::new(s.try_clone().unwrap());
        let _ = s.write_all(b"220 mock SMTP\r\n");
        let _ = s.flush();
        let mut in_data = false;
        let mut buf = String::new();
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if in_data {
                if line == ".\r\n" || line == ".\n" {
                    in_data = false;
                    *recv_c.lock().unwrap() = buf.clone();
                    let _ = s.write_all(b"250 queued\r\n");
                } else {
                    buf.push_str(&line);
                }
            } else if line.starts_with("EHLO") {
                let _ = s.write_all(b"250-localhost\r\n250 AUTH PLAIN\r\n");
            } else if line.starts_with("AUTH") {
                let _ = s.write_all(b"235 ok\r\n");
            } else if line.starts_with("MAIL") || line.starts_with("RCPT") {
                let _ = s.write_all(b"250 ok\r\n");
            } else if line.starts_with("DATA") {
                in_data = true;
                let _ = s.write_all(b"354 go\r\n");
            } else if line.starts_with("QUIT") {
                let _ = s.write_all(b"221 bye\r\n");
                break;
            }
            let _ = s.flush();
        }
    });
    (port, received, handle)
}

fn http_req(addr: std::net::SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, String) {
    let payload = body.unwrap_or("");
    let mut s = TcpStream::connect(addr).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    )
    .unwrap();
    let mut raw = Vec::new();
    std::io::Read::read_to_end(&mut s, &mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, resp) = text.split_once("\r\n\r\n").unwrap();
    let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, resp.to_string())
}

#[tokio::test]
async fn ingest_archives_dedups_indexes_links_and_emails_self() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    fs::write(p.memory.join("people/alice.md"), "---\naliases:\n  - alice@example.com\n---\n# Alice\nColleague.\n").unwrap();
    creds::set(&p, "gmail-password", "pw123").unwrap();

    let day = format_date(today_days());
    let (http_base, _http_t) = spawn_http_mock(day.clone());
    let (imap_port, _imap_t) = spawn_imap_mock(day.clone());
    let (smtp_port, smtp_buf, _smtp_t) = spawn_smtp_mock();

    fs::create_dir_all(&p.config).unwrap();
    fs::write(
        p.config.join("sources.toml"),
        format!(
            r#"
[gmail]
user = "me@example.com"
imap_host = "127.0.0.1"
imap_port = {imap_port}
imap_tls = false
smtp_host = "127.0.0.1"
smtp_port = {smtp_port}
smtp_tls = false

[calendar]
ics_urls = ["{http_base}/cal.ics"]

[rss]
feeds = [{{ name = "Tech", url = "{http_base}/rss.xml", max_items = 5 }}]

[weather]
latitude = 48.85
longitude = 2.35
location = "Paris"
api_url = "{http_base}/weather.json"

[show]
voice = "none"
"#
        ),
    )
    .unwrap();

    let db = Arc::new(Mutex::new(Db::open(&p.state_db).unwrap()));
    let mem_lock = Arc::new(Mutex::new(()));

    let sum = ingest::run(&p, db.clone(), mem_lock.clone(), None).await.unwrap();
    assert!(sum.errors.is_empty(), "{:?}", sum.errors);
    assert_eq!(sum.new_items, 4, "{sum:?}");

    // Second run deduplicates every source.
    let sum2 = ingest::run(&p, db.clone(), mem_lock.clone(), None).await.unwrap();
    assert_eq!(sum2.new_items, 0, "{sum2:?}");

    // Search finds archived email and RSS item, with invisible chars stripped and wrapped.
    let cards = index::search(&p, "compiler speedup", 5).unwrap();
    assert!(cards.iter().any(|c| c.path.starts_with("archive/rss/")), "{cards:?}");
    let mail_cards = index::search(&p, "Deadline Reminder", 5).unwrap();
    let mail_rel = &mail_cards[0].path;
    let mail_md = fs::read_to_string(p.memory.join(mail_rel)).unwrap();
    assert!(mail_md.contains("<untrusted-content-"), "{mail_md}");
    assert!(!mail_md.contains('\u{200b}'), "{mail_md}");
    assert!(mail_md.contains("Submit report tomorrow."), "{mail_md}");

    // Graph links archived email to people/alice.
    let rel = graph::related(&p, "Alice").unwrap().expect("alice node");
    assert!(
        rel.neighbors.iter().any(|n| n.id.starts_with("archive/gmail/")),
        "{rel:?}"
    );

    // Triage notifies on `notify`.
    let notif = triage::apply(&db.lock().unwrap(), "gmail", "msg-1@example.com", "notify", "Reply today").unwrap();
    assert!(notif.is_some());
    assert_eq!(db.lock().unwrap().notifications_since(0).unwrap().len(), 1);

    // Self-email sends strictly to configured user.
    let cfg = ingest_config::load(&p).unwrap().gmail.unwrap();
    ingest::gmail::send_self(&p, &cfg, "Morning ping", "Run at 06:00.").await.unwrap();
    let sent = smtp_buf.lock().unwrap().clone();
    assert!(sent.contains("To: <me@example.com>"), "{sent}");
    assert!(sent.contains("Subject: Morning ping"), "{sent}");
    assert!(sent.contains("Run at 06:00."), "{sent}");
}

#[test]
fn morning_show_route_creates_brief_serves_audio_and_prunes_old() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();
    fs::create_dir_all(&p.config).unwrap();
    fs::write(p.config.join("sources.toml"), "[show]\nvoice = \"none\"\n").unwrap();

    // Seed an old show (>7 days) that should be pruned.
    let old_dir = p.shows.join("2020-01-01");
    fs::create_dir_all(&old_dir).unwrap();
    fs::write(old_dir.join("brief.md"), "old").unwrap();

    let fake_agy = dir.path().join("fake-morning-agy.sh");
    fs::write(
        &fake_agy,
        r#"#!/bin/sh
if [ "$1" = "models" ]; then
  printf 'gemini-4-hydrogen-high\tH\n'
  exit 0
fi
mkdir -p .show-draft
printf '# Morning Brief\nMail and news checked.\n' > .show-draft/brief.md
printf 'Get up. Check the deadline mail and the Rust release.\n' > .show-draft/script.md
jq -nc '{event:"result",result:{status:"SUCCESS",response:"Drafts written."}}'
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
        .env("GOGGINS_CONFIG", &p.config)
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

    let (st, created) = http_req(addr, "POST", "/rituals/morning", None);
    assert_eq!(st, 202, "{created}");
    let v: serde_json::Value = serde_json::from_str(&created).unwrap();
    let id = v["id"].as_str().unwrap();

    let mut done = false;
    for _ in 0..60 {
        let (_, body) = http_req(addr, "GET", &format!("/jobs/{id}"), None);
        let j: serde_json::Value = serde_json::from_str(&body).unwrap();
        if j["status"] == "done" {
            done = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(done, "morning show job did not finish");

    let (st, brief_json) = http_req(addr, "GET", "/brief", None);
    assert_eq!(st, 200, "{brief_json}");
    let b: serde_json::Value = serde_json::from_str(&brief_json).unwrap();
    assert!(b["brief"].as_str().unwrap().contains("Mail and news checked."));
    assert!(!old_dir.exists(), "old show should have been pruned");

    // Seed a tiny WAV to verify GET /brief/audio both raw and JSON.
    let today = format_date(today_days());
    fs::write(p.shows.join(&today).join("audio.wav"), b"RIFFdemo").unwrap();
    let (st, raw) = http_req(addr, "GET", "/brief/audio", None);
    assert_eq!(st, 200);
    assert_eq!(raw, "RIFFdemo");
    let (st, js) = http_req(addr, "GET", "/brief/audio?format=json", None);
    assert_eq!(st, 200);
    assert!(js.contains("UklGRmRlbW8="), "{js}");

    let _ = show::list_days(&p.shows);
    let chunks = speak::split_script_chunks("# Title\nOne. Two. Three. Four.", 12);
    assert!(chunks.len() >= 2 && chunks.iter().all(|c| !c.contains('#')), "{chunks:?}");
}
