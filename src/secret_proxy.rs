//! Item-filtering D-Bus proxy layered in front of `xdg-dbus-proxy` for `org.freedesktop.secrets`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::Context;

const MAX_MSG_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_ALLOWLIST: &[&str] = &["antigravity", "agy", "jetski", "gemini-cli"];

const MSG_METHOD_CALL: u8 = 1;
const MSG_METHOD_RETURN: u8 = 2;
const MSG_ERROR: u8 = 3;

const HDR_PATH: u8 = 1;
const HDR_INTERFACE: u8 = 2;
const HDR_MEMBER: u8 = 3;
const HDR_REPLY_SERIAL: u8 = 5;
const HDR_SIGNATURE: u8 = 8;

/// Running item-filter proxy; removes its socket directory when dropped.
pub struct SecretProxyGuard {
    stop: Arc<AtomicBool>,
    dir: PathBuf,
    accept_thread: Option<JoinHandle<()>>,
}

impl Drop for SecretProxyGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(self.dir.join("bus"));
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Read `GOGGINS_SECRET_ALLOWLIST` (comma-separated) or return the default agy allowlist.
pub fn default_allowlist() -> Vec<String> {
    if let Ok(raw) = std::env::var("GOGGINS_SECRET_ALLOWLIST") {
        let items: Vec<String> = raw
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if !items.is_empty() {
            return items;
        }
    }
    DEFAULT_ALLOWLIST.iter().map(|s| (*s).to_owned()).collect()
}

/// Start the Secret Service item-filter proxy forwarding to `upstream_sock`.
pub fn start(
    upstream_sock: &Path,
    allowlist: Vec<String>,
) -> anyhow::Result<(SecretProxyGuard, PathBuf)> {
    let dir = std::env::temp_dir().join(format!("goggins-secproxy-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let sock = dir.join("bus");
    let listener = UnixListener::bind(&sock)
        .with_context(|| format!("binding {}", sock.display()))?;
    listener.set_nonblocking(true)?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let upstream = upstream_sock.to_path_buf();
    let allowlist: Arc<Vec<String>> = Arc::new(
        allowlist
            .into_iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
    );

    let accept_thread = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((client, _)) => {
                    let _ = client.set_nonblocking(false);
                    let up = upstream.clone();
                    let list = allowlist.clone();
                    thread::spawn(move || {
                        let _ = handle_client(client, &up, &list);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    Ok((
        SecretProxyGuard {
            stop,
            dir,
            accept_thread: Some(accept_thread),
        },
        sock,
    ))
}

#[derive(Clone, Copy)]
enum PendingReply {
    ServiceSearch,
    CollectionSearch,
    CreateItem,
}

#[derive(Default)]
struct ConnState {
    allowed_items: HashSet<String>,
    pending: HashMap<u32, PendingReply>,
}

fn handle_client(
    client: UnixStream,
    upstream_sock: &Path,
    allowlist: &[String],
) -> anyhow::Result<()> {
    let upstream = UnixStream::connect(upstream_sock)
        .with_context(|| format!("connecting upstream {}", upstream_sock.display()))?;
    let mut c_reader = BufReader::new(client.try_clone()?);
    let mut c_writer = client;
    let mut u_reader = BufReader::new(upstream.try_clone()?);
    let mut u_writer = upstream;

    sasl_handshake(&mut c_reader, &mut c_writer, &mut u_reader, &mut u_writer)?;

    let state = Arc::new(Mutex::new(ConnState::default()));
    let c_write_shared = Arc::new(Mutex::new(c_writer));
    let state_s2c = state.clone();
    let c_write_s2c = c_write_shared.clone();

    let s2c = thread::spawn(move || {
        while let Ok(Some(msg)) = read_message(&mut u_reader) {
            if msg.msg_type == MSG_METHOD_RETURN
                && let Some(rs) = msg.reply_serial
            {
                let mut st = state_s2c.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(kind) = st.pending.remove(&rs) {
                    record_allowed_paths(&mut st.allowed_items, kind, &msg);
                }
            }
            let mut cw = c_write_s2c.lock().unwrap_or_else(PoisonError::into_inner);
            if cw.write_all(&msg.raw).is_err() || cw.flush().is_err() {
                break;
            }
        }
        let _ = c_write_s2c
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shutdown(std::net::Shutdown::Write);
    });

    while let Ok(Some(msg)) = read_message(&mut c_reader) {
        if msg.msg_type == MSG_METHOD_CALL {
            let decision = {
                let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                check_client_call(&msg, allowlist, &mut st)
            };
            if let Err((err_name, reason)) = decision {
                let err_pkt = build_error_reply(msg.endian, msg.serial, err_name, reason);
                let mut cw = c_write_shared.lock().unwrap_or_else(PoisonError::into_inner);
                if cw.write_all(&err_pkt).is_err() || cw.flush().is_err() {
                    break;
                }
                continue;
            }
        }
        if u_writer.write_all(&msg.raw).is_err() || u_writer.flush().is_err() {
            break;
        }
    }

    let _ = u_writer.shutdown(std::net::Shutdown::Both);
    let _ = s2c.join();
    Ok(())
}

fn sasl_handshake(
    c_reader: &mut BufReader<UnixStream>,
    c_writer: &mut UnixStream,
    u_reader: &mut BufReader<UnixStream>,
    u_writer: &mut UnixStream,
) -> anyhow::Result<()> {
    let mut nul = [0u8; 1];
    c_reader.read_exact(&mut nul)?;
    u_writer.write_all(&nul)?;
    u_writer.flush()?;

    // Queue preserves exact reply order for both lock-step and pipelined clients (e.g. sd-bus).
    let mut pending_replies = std::collections::VecDeque::<bool>::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        if c_reader.read_until(b'\n', &mut line)? == 0 {
            anyhow::bail!("client closed during SASL");
        }
        if line.starts_with(b"BEGIN") {
            drain_sasl_replies(&mut pending_replies, c_writer, u_reader)?;
            u_writer.write_all(&line)?;
            u_writer.flush()?;
            return Ok(());
        }
        if line.starts_with(b"NEGOTIATE_UNIX_FD") {
            // Reject UNIX FD negotiation so out-of-band descriptors cannot bypass filtering.
            pending_replies.push_back(false);
        } else {
            u_writer.write_all(&line)?;
            u_writer.flush()?;
            pending_replies.push_back(true);
        }
        if c_reader.buffer().is_empty() {
            drain_sasl_replies(&mut pending_replies, c_writer, u_reader)?;
        }
    }
}

fn drain_sasl_replies(
    pending: &mut std::collections::VecDeque<bool>,
    c_writer: &mut UnixStream,
    u_reader: &mut BufReader<UnixStream>,
) -> anyhow::Result<()> {
    let mut reply = Vec::new();
    while let Some(from_upstream) = pending.pop_front() {
        if from_upstream {
            reply.clear();
            if u_reader.read_until(b'\n', &mut reply)? == 0 {
                anyhow::bail!("upstream closed during SASL");
            }
            c_writer.write_all(&reply)?;
        } else {
            c_writer.write_all(b"ERROR\r\n")?;
        }
        c_writer.flush()?;
    }
    Ok(())
}

struct Message {
    endian: u8,
    msg_type: u8,
    serial: u32,
    path: Option<String>,
    interface: Option<String>,
    member: Option<String>,
    reply_serial: Option<u32>,
    body_offset: usize,
    raw: Vec<u8>,
}

fn read_u32(buf: &[u8], endian: u8) -> u32 {
    let b: [u8; 4] = buf[..4].try_into().unwrap_or([0; 4]);
    if endian == b'B' {
        u32::from_be_bytes(b)
    } else {
        u32::from_le_bytes(b)
    }
}

fn write_u32(out: &mut Vec<u8>, val: u32, endian: u8) {
    let b = if endian == b'B' {
        val.to_be_bytes()
    } else {
        val.to_le_bytes()
    };
    out.extend_from_slice(&b);
}

fn align_up(pos: usize, align: usize) -> usize {
    (pos + align - 1) & !(align - 1)
}

fn read_message(r: &mut impl Read) -> anyhow::Result<Option<Message>> {
    let mut head = [0u8; 16];
    match r.read_exact(&mut head) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let endian = head[0];
    if endian != b'l' && endian != b'B' {
        anyhow::bail!("invalid D-Bus endian byte {endian}");
    }
    let msg_type = head[1];
    let body_len = read_u32(&head[4..8], endian) as usize;
    let serial = read_u32(&head[8..12], endian);
    let fields_len = read_u32(&head[12..16], endian) as usize;
    if fields_len > MAX_MSG_BYTES || body_len > MAX_MSG_BYTES {
        anyhow::bail!("D-Bus message exceeds size limit");
    }
    let body_offset = align_up(16 + fields_len, 8);
    let total = body_offset
        .checked_add(body_len)
        .context("D-Bus message length overflow")?;
    let mut raw = vec![0u8; total];
    raw[..16].copy_from_slice(&head);
    r.read_exact(&mut raw[16..])?;

    let mut path = None;
    let mut interface = None;
    let mut member = None;
    let mut reply_serial = None;
    parse_headers(
        &raw,
        endian,
        16 + fields_len,
        &mut path,
        &mut interface,
        &mut member,
        &mut reply_serial,
    );

    Ok(Some(Message {
        endian,
        msg_type,
        serial,
        path,
        interface,
        member,
        reply_serial,
        body_offset,
        raw,
    }))
}

fn parse_headers(
    raw: &[u8],
    endian: u8,
    fields_end: usize,
    path: &mut Option<String>,
    interface: &mut Option<String>,
    member: &mut Option<String>,
    reply_serial: &mut Option<u32>,
) {
    let mut pos = 16;
    while pos < fields_end {
        pos = align_up(pos, 8);
        if pos + 2 > fields_end {
            break;
        }
        let code = raw[pos];
        let sig_len = raw[pos + 1] as usize;
        pos += 2;
        if pos + sig_len + 1 > fields_end {
            break;
        }
        let sig = raw[pos];
        pos += sig_len + 1;
        match sig {
            b's' | b'o' => {
                if let Some((val, next)) = read_dbus_string(raw, pos, endian) {
                    match code {
                        HDR_PATH => *path = Some(val),
                        HDR_INTERFACE => *interface = Some(val),
                        HDR_MEMBER => *member = Some(val),
                        _ => {}
                    }
                    pos = next;
                } else {
                    break;
                }
            }
            b'u' => {
                pos = align_up(pos, 4);
                if pos + 4 > fields_end {
                    break;
                }
                if code == HDR_REPLY_SERIAL {
                    *reply_serial = Some(read_u32(&raw[pos..], endian));
                }
                pos += 4;
            }
            b'g' => {
                if pos + 1 > fields_end {
                    break;
                }
                let l = raw[pos] as usize;
                pos += 1 + l + 1;
            }
            _ => break,
        }
    }
}

fn read_dbus_string(raw: &[u8], pos: usize, endian: u8) -> Option<(String, usize)> {
    let pos = align_up(pos, 4);
    if pos + 4 > raw.len() {
        return None;
    }
    let len = read_u32(&raw[pos..], endian) as usize;
    let start = pos + 4;
    let end = start.checked_add(len)?;
    if end + 1 > raw.len() {
        return None;
    }
    let s = String::from_utf8_lossy(&raw[start..end]).into_owned();
    Some((s, end + 1))
}

fn read_dict_ss(body: &[u8], pos: usize, endian: u8) -> Option<(Vec<(String, String)>, usize)> {
    let pos = align_up(pos, 4);
    if pos + 4 > body.len() {
        return None;
    }
    let array_len = read_u32(&body[pos..], endian) as usize;
    let data_start = align_up(pos + 4, 8);
    let end = data_start.checked_add(array_len)?;
    if end > body.len() {
        return None;
    }
    let mut cur = data_start;
    let mut pairs = Vec::new();
    while cur < end {
        cur = align_up(cur, 8);
        if cur >= end {
            break;
        }
        let (k, next) = read_dbus_string(body, cur, endian)?;
        let (v, next2) = read_dbus_string(body, next, endian)?;
        pairs.push((k, v));
        cur = next2;
    }
    Some((pairs, end))
}

fn read_obj_path_array(body: &[u8], pos: usize, endian: u8) -> Option<(Vec<String>, usize)> {
    let pos = align_up(pos, 4);
    if pos + 4 > body.len() {
        return None;
    }
    let array_len = read_u32(&body[pos..], endian) as usize;
    let start = pos + 4;
    let end = start.checked_add(array_len)?;
    if end > body.len() {
        return None;
    }
    let mut cur = start;
    let mut paths = Vec::new();
    while cur < end {
        let (p, next) = read_dbus_string(body, cur, endian)?;
        paths.push(p);
        cur = next;
    }
    Some((paths, end))
}

fn matches_allowlist(pairs: &[(String, String)], allowlist: &[String]) -> bool {
    if pairs.is_empty() || allowlist.is_empty() {
        return false;
    }
    pairs.iter().any(|(k, v)| {
        let kl = k.to_ascii_lowercase();
        let vl = v.to_ascii_lowercase();
        allowlist.iter().any(|a| kl.contains(a) || vl.contains(a))
    })
}

fn body_mentions_allowlist(body: &[u8], allowlist: &[String]) -> bool {
    if allowlist.is_empty() {
        return false;
    }
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    allowlist.iter().any(|a| text.contains(a))
}

fn is_collection_path(path: &str) -> bool {
    if let Some(rest) = path.strip_prefix("/org/freedesktop/secrets/collection/") {
        return !rest.is_empty() && !rest.contains('/');
    }
    if let Some(rest) = path.strip_prefix("/org/freedesktop/secrets/aliases/") {
        return !rest.is_empty() && !rest.contains('/');
    }
    false
}

fn is_item_path(path: &str) -> bool {
    if let Some(rest) = path.strip_prefix("/org/freedesktop/secrets/collection/") {
        return rest.contains('/');
    }
    if let Some(rest) = path.strip_prefix("/org/freedesktop/secrets/aliases/") {
        return rest.contains('/');
    }
    false
}

fn check_client_call(
    msg: &Message,
    allowlist: &[String],
    state: &mut ConnState,
) -> Result<(), (&'static str, &'static str)> {
    const DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";
    const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
    let iface = msg.interface.as_deref().unwrap_or("");
    let member = msg.member.as_deref().unwrap_or("");
    let path = msg.path.as_deref().unwrap_or("");
    let body = &msg.raw[msg.body_offset..];

    match (iface, member) {
        ("org.freedesktop.DBus", "GetConnectionCredentials") => {
            Err((UNKNOWN_METHOD, "GetConnectionCredentials is not supported by proxy."))
        }
        ("org.freedesktop.Secret.Service", "SearchItems") => {
            let (attrs, _) = read_dict_ss(body, 0, msg.endian)
                .ok_or((DENIED, "Malformed SearchItems request."))?;
            if !matches_allowlist(&attrs, allowlist) {
                return Err((DENIED, "Secret Service search is restricted to allowed entries."));
            }
            state.pending.insert(msg.serial, PendingReply::ServiceSearch);
            Ok(())
        }
        ("org.freedesktop.Secret.Service", "GetSecrets") => {
            let (paths, _) = read_obj_path_array(body, 0, msg.endian)
                .ok_or((DENIED, "Malformed GetSecrets request."))?;
            if paths.is_empty() || paths.iter().any(|p| !state.allowed_items.contains(p)) {
                return Err((DENIED, "Secret Service item access denied."));
            }
            Ok(())
        }
        ("org.freedesktop.Secret.Service", "CreateCollection" | "SetAlias") => {
            Err((DENIED, "Secret Service collection mutation denied."))
        }
        ("org.freedesktop.Secret.Collection", "SearchItems") => {
            let (attrs, _) = read_dict_ss(body, 0, msg.endian)
                .ok_or((DENIED, "Malformed SearchItems request."))?;
            if !matches_allowlist(&attrs, allowlist) {
                return Err((DENIED, "Secret Service search is restricted to allowed entries."));
            }
            state
                .pending
                .insert(msg.serial, PendingReply::CollectionSearch);
            Ok(())
        }
        ("org.freedesktop.Secret.Collection", "CreateItem") => {
            if !body_mentions_allowlist(body, allowlist) {
                return Err((DENIED, "Secret Service CreateItem denied outside allowlist."));
            }
            state.pending.insert(msg.serial, PendingReply::CreateItem);
            Ok(())
        }
        ("org.freedesktop.Secret.Collection", "Delete") => {
            Err((DENIED, "Secret Service collection deletion denied."))
        }
        ("org.freedesktop.Secret.Item", "GetSecret" | "SetSecret" | "Delete") => {
            if !state.allowed_items.contains(path) {
                return Err((DENIED, "Secret Service item access denied."));
            }
            Ok(())
        }
        ("org.freedesktop.DBus.Properties", prop_member) => {
            if is_collection_path(path) {
                match prop_member {
                    "Get" => {
                        let Some((target_iface, next)) = read_dbus_string(body, 0, msg.endian)
                        else {
                            return Err((DENIED, "Malformed Properties.Get request."));
                        };
                        let Some((prop, _)) = read_dbus_string(body, next, msg.endian) else {
                            return Err((DENIED, "Malformed Properties.Get request."));
                        };
                        if target_iface == "org.freedesktop.Secret.Collection" && prop == "Items" {
                            return Err((DENIED, "Listing collection items is denied."));
                        }
                    }
                    "GetAll" => {
                        let Some((target_iface, _)) = read_dbus_string(body, 0, msg.endian)
                        else {
                            return Err((DENIED, "Malformed Properties.GetAll request."));
                        };
                        if target_iface == "org.freedesktop.Secret.Collection" {
                            return Err((DENIED, "Reading all collection properties is denied."));
                        }
                    }
                    _ => {}
                }
            } else if is_item_path(path) && !state.allowed_items.contains(path) {
                return Err((DENIED, "Secret Service item properties denied."));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn record_allowed_paths(allowed: &mut HashSet<String>, kind: PendingReply, msg: &Message) {
    let body = &msg.raw[msg.body_offset..];
    match kind {
        PendingReply::ServiceSearch => {
            if let Some((unlocked, next)) = read_obj_path_array(body, 0, msg.endian) {
                for p in unlocked {
                    allowed.insert(p);
                }
                if let Some((locked, _)) = read_obj_path_array(body, next, msg.endian) {
                    for p in locked {
                        allowed.insert(p);
                    }
                }
            }
        }
        PendingReply::CollectionSearch => {
            if let Some((items, _)) = read_obj_path_array(body, 0, msg.endian) {
                for p in items {
                    allowed.insert(p);
                }
            }
        }
        PendingReply::CreateItem => {
            if let Some((p, _)) = read_dbus_string(body, 0, msg.endian)
                && p != "/"
                && !p.is_empty()
            {
                allowed.insert(p);
            }
        }
    }
}

fn push_header_string(fields: &mut Vec<u8>, code: u8, sig: u8, val: &str, endian: u8) {
    let pad = align_up(fields.len(), 8) - fields.len();
    fields.resize(fields.len() + pad, 0);
    fields.push(code);
    fields.push(1);
    fields.push(sig);
    fields.push(0);
    write_u32(fields, val.len() as u32, endian);
    fields.extend_from_slice(val.as_bytes());
    fields.push(0);
}

fn push_header_u32(fields: &mut Vec<u8>, code: u8, val: u32, endian: u8) {
    let pad = align_up(fields.len(), 8) - fields.len();
    fields.resize(fields.len() + pad, 0);
    fields.push(code);
    fields.push(1);
    fields.push(b'u');
    fields.push(0);
    write_u32(fields, val, endian);
}

fn build_error_reply(endian: u8, reply_serial: u32, error_name: &str, message: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    push_header_string(&mut fields, 4, b's', error_name, endian);
    push_header_u32(&mut fields, HDR_REPLY_SERIAL, reply_serial, endian);
    // Signature field (type g, 1-byte length).
    let pad = align_up(fields.len(), 8) - fields.len();
    fields.resize(fields.len() + pad, 0);
    fields.extend_from_slice(&[HDR_SIGNATURE, 1, b'g', 0, 1, b's', 0]);

    let mut body = Vec::new();
    write_u32(&mut body, message.len() as u32, endian);
    body.extend_from_slice(message.as_bytes());
    body.push(0);

    let mut out = Vec::with_capacity(align_up(16 + fields.len(), 8) + body.len());
    out.extend_from_slice(&[endian, MSG_ERROR, 0, 1]);
    write_u32(&mut out, body.len() as u32, endian);
    write_u32(&mut out, reply_serial.wrapping_add(1).max(1), endian);
    write_u32(&mut out, fields.len() as u32, endian);
    out.extend_from_slice(&fields);
    let pad = align_up(out.len(), 8) - out.len();
    out.resize(out.len() + pad, 0);
    out.extend_from_slice(&body);
    out
}
