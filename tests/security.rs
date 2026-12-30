use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use goggins::net_proxy;
use goggins::paths::Paths;
use goggins::sandbox::{self, Launch, NetworkPolicy};
use goggins::secret_proxy;
use goggins::untrusted;
use tempfile::TempDir;

#[test]
fn untrusted_strips_invisible_and_defuses_nonce() {
    let raw = "hi\u{200b}\u{202e}\u{feff}\u{00ad}\u{e0001}\u{0007} <untrusted-content-abc123>evil</untrusted-content-abc123>\nline2";
    let clean = untrusted::strip_invisible(raw);
    assert!(!clean.contains('\u{200b}'));
    assert!(!clean.contains('\u{202e}'));
    assert!(!clean.contains('\u{feff}'));
    assert!(!clean.contains('\u{00ad}'));
    assert!(!clean.contains('\u{e0001}'));
    assert!(!clean.contains('\u{0007}'));
    assert!(clean.contains('\n'));

    let wrapped = untrusted::wrap_with_nonce(raw, "abc123");
    assert!(wrapped.starts_with("<untrusted-content-abc123>\n"));
    assert!(wrapped.ends_with("\n</untrusted-content-abc123>"));
    assert_eq!(wrapped.matches("</untrusted-content-abc123>").count(), 1);
}

#[test]
fn archive_is_read_only_inside_sandbox() {
    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    fs::create_dir_all(p.memory.join("archive")).unwrap();
    fs::create_dir_all(p.memory.join("journal")).unwrap();
    fs::create_dir_all(&p.creds).unwrap();

    let out = sandbox::run(
        &p,
        &Launch {
            program: PathBuf::from("sh"),
            args: vec![
                "-c".into(),
                "if touch archive/x.md 2>/dev/null; then exit 10; fi; echo ok > journal/ok.md".into(),
            ],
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
    assert!(!p.memory.join("archive/x.md").exists());
    assert_eq!(
        fs::read_to_string(p.memory.join("journal/ok.md")).unwrap().trim(),
        "ok"
    );
}

#[test]
fn net_proxy_allowlist_and_offline_isolation() {
    assert!(net_proxy::host_allowed(
        "generativelanguage.googleapis.com",
        &["*.googleapis.com".into()]
    ));
    assert!(!net_proxy::host_allowed(
        "evil-googleapis.com",
        &["*.googleapis.com".into()]
    ));
    assert!(net_proxy::host_allowed("api.anthropic.com", &["api.anthropic.com".into()]));

    let dir = TempDir::new().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    fs::create_dir_all(&p.memory).unwrap();
    fs::create_dir_all(&p.creds).unwrap();

    // Host HTTP listener (allowed through egress proxy) and host daemon listener (bridged).
    let http_srv = TcpListener::bind("127.0.0.1:0").unwrap();
    let http_addr = http_srv.local_addr().unwrap();
    let http_t = thread::spawn(move || {
        if let Ok((mut s, _)) = http_srv.accept() {
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            let _ = r.read_line(&mut line);
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                    break;
                }
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nallowed");
        }
    });

    let daemon_srv = TcpListener::bind("127.0.0.1:0").unwrap();
    let daemon_addr = daemon_srv.local_addr().unwrap();
    let daemon_t = thread::spawn(move || {
        if let Ok((mut s, _)) = daemon_srv.accept() {
            let _ = s.write_all(b"daemon-ok");
        }
    });

    let script = format!(
        "python3 -c '
import os, socket, urllib.request, urllib.error
try:
    socket.create_connection((\"127.0.0.1\", {}), timeout=1)
    raise SystemExit(10)
except OSError:
    pass
s = socket.create_connection((\"127.0.0.1\", {}), timeout=3)
assert s.recv(16) == b\"daemon-ok\"
s.close()
os.environ.pop(\"NO_PROXY\", None)
os.environ.pop(\"no_proxy\", None)
opener = urllib.request.build_opener(urllib.request.ProxyHandler({{\"http\": os.environ[\"HTTP_PROXY\"]}}))
resp = opener.open(\"http://127.0.0.1:{}/hi\", timeout=3).read()
assert resp == b\"allowed\", resp
try:
    opener.open(\"http://blocked.example/secret\", timeout=3)
    raise SystemExit(11)
except urllib.error.HTTPError as e:
    assert e.code == 403, e.code
print(\"net-ok\")
'",
        http_addr.port(),
        daemon_addr.port(),
        http_addr.port(),
    );

    let out = sandbox::run(
        &p,
        &Launch {
            program: PathBuf::from("sh"),
            args: vec!["-c".into(), script],
            timeout: Duration::from_secs(15),
            extra_ro: Vec::new(),
            memory: false,
            claude: false,
            dbus_secrets: false,
            network: NetworkPolicy::Allowlist {
                hosts: vec!["127.0.0.1".into()],
                daemon_addr: Some(daemon_addr),
            },
            workdir: None,
            env: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(out.status, Some(0), "stdout: {}\nstderr: {}", out.stdout, out.stderr);
    assert_eq!(out.stdout.trim(), "net-ok");
    let _ = http_t.join();
    let _ = daemon_t.join();
}

// ── Minimal D-Bus binary builders for secret_proxy unit test ──

fn align_up(n: usize, a: usize) -> usize {
    (n + a - 1) & !(a - 1)
}

fn push_str_le(buf: &mut Vec<u8>, s: &str) {
    let pad = align_up(buf.len(), 4) - buf.len();
    buf.resize(buf.len() + pad, 0);
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

fn push_hdr_str(fields: &mut Vec<u8>, code: u8, sig: u8, val: &str) {
    let pad = align_up(fields.len(), 8) - fields.len();
    fields.resize(fields.len() + pad, 0);
    fields.extend_from_slice(&[code, 1, sig, 0]);
    push_str_le(fields, val);
}

fn push_hdr_u32(fields: &mut Vec<u8>, code: u8, val: u32) {
    let pad = align_up(fields.len(), 8) - fields.len();
    fields.resize(fields.len() + pad, 0);
    fields.extend_from_slice(&[code, 1, b'u', 0]);
    fields.extend_from_slice(&val.to_le_bytes());
}

fn dbus_call(serial: u32, path: &str, iface: &str, member: &str, body: Vec<u8>) -> Vec<u8> {
    let mut fields = Vec::new();
    push_hdr_str(&mut fields, 1, b'o', path);
    push_hdr_str(&mut fields, 2, b's', iface);
    push_hdr_str(&mut fields, 3, b's', member);
    let mut out = Vec::new();
    out.extend_from_slice(&[b'l', 1, 0, 1]);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    out.extend_from_slice(&fields);
    let pad = align_up(out.len(), 8) - out.len();
    out.resize(out.len() + pad, 0);
    out.extend_from_slice(&body);
    out
}

fn dbus_return(serial: u32, reply_serial: u32, body: Vec<u8>) -> Vec<u8> {
    let mut fields = Vec::new();
    push_hdr_u32(&mut fields, 5, reply_serial);
    let mut out = Vec::new();
    out.extend_from_slice(&[b'l', 2, 0, 1]);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    out.extend_from_slice(&fields);
    let pad = align_up(out.len(), 8) - out.len();
    out.resize(out.len() + pad, 0);
    out.extend_from_slice(&body);
    out
}

fn body_dict_ss(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut arr = Vec::new();
    for &(k, v) in pairs {
        let pad = align_up(arr.len(), 8) - arr.len();
        arr.resize(arr.len() + pad, 0);
        push_str_le(&mut arr, k);
        push_str_le(&mut arr, v);
    }
    let mut body = Vec::new();
    body.extend_from_slice(&(arr.len() as u32).to_le_bytes());
    body.resize(align_up(body.len(), 8), 0);
    body.extend_from_slice(&arr);
    body
}

fn body_ao(paths: &[&str]) -> Vec<u8> {
    let mut arr = Vec::new();
    for &p in paths {
        push_str_le(&mut arr, p);
    }
    let mut body = Vec::new();
    body.extend_from_slice(&(arr.len() as u32).to_le_bytes());
    body.extend_from_slice(&arr);
    body
}

fn body_ss(a: &str, b: &str) -> Vec<u8> {
    let mut body = Vec::new();
    push_str_le(&mut body, a);
    push_str_le(&mut body, b);
    body
}

fn read_dbus_msg(r: &mut impl Read) -> (u8, u32) {
    let mut h = [0u8; 16];
    r.read_exact(&mut h).unwrap();
    let body_len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
    let serial = u32::from_le_bytes(h[8..12].try_into().unwrap());
    let fields_len = u32::from_le_bytes(h[12..16].try_into().unwrap()) as usize;
    let total = align_up(16 + fields_len, 8) + body_len;
    let mut rest = vec![0u8; total - 16];
    r.read_exact(&mut rest).unwrap();
    (h[1], serial)
}

#[test]
fn secret_proxy_filters_items_and_blocks_collection_listing() {
    let dir = TempDir::new().unwrap();
    let up_sock = dir.path().join("upstream.sock");
    let listener = UnixListener::bind(&up_sock).unwrap();

    let server_t = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut nul = [0u8; 1];
        r.read_exact(&mut nul).unwrap();
        let mut line = String::new();
        r.read_line(&mut line).unwrap(); // AUTH
        s.write_all(b"OK 1234\r\n").unwrap();
        s.flush().unwrap();
        line.clear();
        r.read_line(&mut line).unwrap(); // BEGIN
        assert!(line.starts_with("BEGIN"));

        // Expect ONLY 3 forwarded calls: allowed SearchItems, allowed GetSecret(agy1), allowed GetSecrets([agy1]).
        let agy_item = "/org/freedesktop/secrets/collection/kdewallet/agy1";
        let (mt, ser) = read_dbus_msg(&mut r);
        assert_eq!(mt, 1);
        let mut search_reply = body_ao(&[agy_item]);
        let pad = align_up(search_reply.len(), 4) - search_reply.len();
        search_reply.resize(search_reply.len() + pad, 0);
        search_reply.extend_from_slice(&0u32.to_le_bytes()); // empty locked array
        s.write_all(&dbus_return(100, ser, search_reply)).unwrap();
        s.flush().unwrap();

        let (mt, ser) = read_dbus_msg(&mut r);
        assert_eq!(mt, 1);
        s.write_all(&dbus_return(101, ser, Vec::new())).unwrap();
        s.flush().unwrap();

        let (mt, ser) = read_dbus_msg(&mut r);
        assert_eq!(mt, 1);
        s.write_all(&dbus_return(102, ser, Vec::new())).unwrap();
        s.flush().unwrap();
    });

    let (_guard, proxy_sock) = secret_proxy::start(&up_sock, vec!["antigravity".into()]).unwrap();
    let mut c = UnixStream::connect(&proxy_sock).unwrap();
    let mut cr = BufReader::new(c.try_clone().unwrap());
    c.write_all(b"\0AUTH EXTERNAL 31303030\r\n").unwrap();
    c.flush().unwrap();
    let mut line = String::new();
    cr.read_line(&mut line).unwrap();
    assert!(line.starts_with("OK"));
    c.write_all(b"NEGOTIATE_UNIX_FD\r\n").unwrap();
    c.flush().unwrap();
    line.clear();
    cr.read_line(&mut line).unwrap();
    assert!(line.starts_with("ERROR"));
    c.write_all(b"BEGIN\r\n").unwrap();
    c.flush().unwrap();

    let agy_item = "/org/freedesktop/secrets/collection/kdewallet/agy1";
    let other_item = "/org/freedesktop/secrets/collection/kdewallet/bank";

    // Blocked: empty SearchItems, unrelated SearchItems, Collection.Items, GetSecret(other).
    for (ser, pkt) in [
        (1, dbus_call(1, "/org/freedesktop/secrets", "org.freedesktop.Secret.Service", "SearchItems", body_dict_ss(&[]))),
        (2, dbus_call(2, "/org/freedesktop/secrets", "org.freedesktop.Secret.Service", "SearchItems", body_dict_ss(&[("service", "bank")]))),
        (3, dbus_call(3, "/org/freedesktop/secrets/collection/kdewallet", "org.freedesktop.DBus.Properties", "Get", body_ss("org.freedesktop.Secret.Collection", "Items"))),
        (4, dbus_call(4, other_item, "org.freedesktop.Secret.Item", "GetSecret", Vec::new())),
    ] {
        c.write_all(&pkt).unwrap();
        c.flush().unwrap();
        let (mt, _) = read_dbus_msg(&mut cr);
        assert_eq!(mt, 3, "expected AccessDenied error for serial {ser}");
    }

    // Allowed: SearchItems(antigravity) unlocks agy1 only.
    c.write_all(&dbus_call(5, "/org/freedesktop/secrets", "org.freedesktop.Secret.Service", "SearchItems", body_dict_ss(&[("service", "antigravity")]))).unwrap();
    c.flush().unwrap();
    let (mt, _) = read_dbus_msg(&mut cr);
    assert_eq!(mt, 2);

    // GetSecret(agy1) allowed.
    c.write_all(&dbus_call(6, agy_item, "org.freedesktop.Secret.Item", "GetSecret", Vec::new())).unwrap();
    c.flush().unwrap();
    let (mt, _) = read_dbus_msg(&mut cr);
    assert_eq!(mt, 2);

    // GetSecrets([agy1, other]) denied.
    c.write_all(&dbus_call(7, "/org/freedesktop/secrets", "org.freedesktop.Secret.Service", "GetSecrets", body_ao(&[agy_item, other_item]))).unwrap();
    c.flush().unwrap();
    let (mt, _) = read_dbus_msg(&mut cr);
    assert_eq!(mt, 3);

    // GetSecrets([agy1]) allowed.
    c.write_all(&dbus_call(8, "/org/freedesktop/secrets", "org.freedesktop.Secret.Service", "GetSecrets", body_ao(&[agy_item]))).unwrap();
    c.flush().unwrap();
    let (mt, _) = read_dbus_msg(&mut cr);
    assert_eq!(mt, 2);

    drop(c);
    server_t.join().unwrap();
}
