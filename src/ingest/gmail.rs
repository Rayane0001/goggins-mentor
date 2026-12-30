//! Read-only IMAPS Gmail connector and self-only SMTPS sender.

use std::sync::Arc;

use anyhow::{Context, bail};
use base64::prelude::{BASE64_STANDARD, Engine};
use rustls::ClientConfig;
use rustls::RootCertStore;
use rustls_pki_types::ServerName;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::archive::ArchiveItem;
use crate::creds;
use crate::ingest::config::GmailConfig;
use crate::markdown::today_days;
use crate::paths::Paths;

trait AsyncStream: AsyncBufRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncBufRead + AsyncWrite + Unpin + Send> AsyncStream for T {}

async fn connect(host: &str, port: u16, use_tls: bool) -> anyhow::Result<Box<dyn AsyncStream>> {
    let tcp = TcpStream::connect((host, port))
        .await
        .with_context(|| format!("connecting to {host}:{port}"))?;
    if !use_tls {
        return Ok(Box::new(BufReader::new(tcp)));
    }
    let mut roots = RootCertStore::empty();
    let loaded = rustls_native_certs::load_native_certs();
    for cert in loaded.certs {
        let _ = roots.add(cert);
    }
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(config));
    let server_name = ServerName::try_from(host.to_owned())
        .map_err(|_| anyhow::anyhow!("invalid TLS server name {host:?}"))?;
    let tls = connector
        .connect(server_name, tcp)
        .await
        .with_context(|| format!("TLS handshake with {host}:{port}"))?;
    Ok(Box::new(BufReader::new(tls)))
}

fn gmail_user(p: &Paths, cfg: &GmailConfig) -> anyhow::Result<String> {
    if !cfg.user.trim().is_empty() {
        return Ok(cfg.user.trim().to_string());
    }
    creds::get(p, "gmail-user").map(|s| s.trim().to_string())
}

enum Auth {
    Password(String),
    OAuth2(String),
}

fn gmail_auth(p: &Paths) -> anyhow::Result<Auth> {
    if let Ok(pw) = creds::get(p, "gmail-password")
        && !pw.trim().is_empty()
    {
        return Ok(Auth::Password(pw.trim().to_string()));
    }
    if let Ok(tok) = creds::get(p, "gmail-oauth-token")
        && !tok.trim().is_empty()
    {
        return Ok(Auth::OAuth2(tok.trim().to_string()));
    }
    bail!("missing gmail-password or gmail-oauth-token systemd credential")
}

/// Fetch recent messages from `cfg.mailbox` in read-only `EXAMINE` mode.
pub async fn fetch(
    p: &Paths,
    cfg: &GmailConfig,
    already_seen: &(dyn Fn(&str) -> bool + Sync),
) -> anyhow::Result<Vec<ArchiveItem>> {
    if !cfg.enabled {
        return Ok(Vec::new());
    }
    let user = gmail_user(p, cfg)?;
    let auth = gmail_auth(p)?;
    let mut s = connect(&cfg.imap_host, cfg.imap_port, cfg.imap_tls.unwrap_or(true)).await?;
    let mut tag_n = 0u32;
    let mut next_tag = || {
        tag_n += 1;
        format!("A{tag_n:04}")
    };

    let mut greeting = String::new();
    s.read_line(&mut greeting).await?;
    anyhow::ensure!(greeting.starts_with("* OK") || greeting.starts_with("* PREAUTH"), "IMAP greeting: {}", greeting.trim());

    let auth_cmd = match auth {
        Auth::Password(pw) => format!("LOGIN {} {}", imap_quote(&user), imap_quote(&pw)),
        Auth::OAuth2(tok) => {
            let blob = BASE64_STANDARD.encode(format!("user={user}\x01auth=Bearer {tok}\x01\x01"));
            format!("AUTHENTICATE XOAUTH2 {blob}")
        }
    };
    imap_cmd(&mut *s, &next_tag(), &auth_cmd).await?;
    imap_cmd(&mut *s, &next_tag(), &format!("EXAMINE {}", imap_quote(&cfg.mailbox))).await?;

    let search_lines = imap_cmd(&mut *s, &next_tag(), "UID SEARCH ALL").await?;
    let mut uids = Vec::new();
    for line in search_lines {
        if let Some(rest) = line.strip_prefix("* SEARCH") {
            for tok in rest.split_whitespace() {
                if tok.bytes().all(|b| b.is_ascii_digit()) {
                    uids.push(tok.to_string());
                }
            }
        }
    }
    let limit = if cfg.max_fetch == 0 { 25 } else { cfg.max_fetch };
    let selected: Vec<String> = uids
        .into_iter()
        .rev()
        .take(limit)
        .filter(|uid| !already_seen(uid))
        .collect();

    let mut items = Vec::new();
    for uid in selected {
        let tag = next_tag();
        let cmd = format!(
            "{tag} UID FETCH {uid} (BODY.PEEK[HEADER.FIELDS (FROM TO SUBJECT DATE MESSAGE-ID IN-REPLY-TO REFERENCES CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] BODY.PEEK[TEXT])\r\n"
        );
        s.write_all(cmd.as_bytes()).await?;
        s.flush().await?;
        let parts = read_fetch_response(&mut *s, &tag).await?;
        let raw_hdr = parts.first().map(String::as_str).unwrap_or("");
        let raw_body = parts.get(1).map(String::as_str).unwrap_or("");
        if raw_hdr.is_empty() && raw_body.is_empty() {
            continue;
        }
        items.push(parse_email_item(&uid, raw_hdr, raw_body));
    }

    let _ = imap_cmd(&mut *s, &next_tag(), "LOGOUT").await;
    Ok(items)
}

/// Send a plain-text email strictly to the user's own address.
pub async fn send_self(
    p: &Paths,
    cfg: &GmailConfig,
    subject: &str,
    body: &str,
) -> anyhow::Result<()> {
    let user = gmail_user(p, cfg)?;
    anyhow::ensure!(user.contains('@'), "invalid gmail user address {user:?}");
    let auth = gmail_auth(p)?;
    let mut s = connect(&cfg.smtp_host, cfg.smtp_port, cfg.smtp_tls.unwrap_or(true)).await?;

    let (code, msg) = smtp_read(&mut *s).await?;
    anyhow::ensure!(code == 220, "SMTP greeting {code}: {msg}");
    let (code, msg) = smtp_cmd(&mut *s, "EHLO localhost").await?;
    anyhow::ensure!(code == 250, "SMTP EHLO {code}: {msg}");

    let auth_cmd = match auth {
        Auth::Password(pw) => {
            let token = BASE64_STANDARD.encode(format!("\0{user}\0{pw}"));
            format!("AUTH PLAIN {token}")
        }
        Auth::OAuth2(tok) => {
            let blob = BASE64_STANDARD.encode(format!("user={user}\x01auth=Bearer {tok}\x01\x01"));
            format!("AUTH XOAUTH2 {blob}")
        }
    };
    let (code, msg) = smtp_cmd(&mut *s, &auth_cmd).await?;
    anyhow::ensure!(code == 235, "SMTP auth {code}: {msg}");
    let (code, msg) = smtp_cmd(&mut *s, &format!("MAIL FROM:<{user}>")).await?;
    anyhow::ensure!(code == 250, "SMTP MAIL FROM {code}: {msg}");
    let (code, msg) = smtp_cmd(&mut *s, &format!("RCPT TO:<{user}>")).await?;
    anyhow::ensure!(code == 250 || code == 251, "SMTP RCPT TO {code}: {msg}");
    let (code, msg) = smtp_cmd(&mut *s, "DATA").await?;
    anyhow::ensure!(code == 354, "SMTP DATA {code}: {msg}");

    let clean_subj: String = subject.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
    let mut data = format!(
        "From: <{user}>\r\nTo: <{user}>\r\nSubject: {clean_subj}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n"
    );
    for line in body.replace("\r\n", "\n").split('\n') {
        if line.starts_with('.') {
            data.push('.');
        }
        data.push_str(line);
        data.push_str("\r\n");
    }
    data.push_str(".\r\n");
    s.write_all(data.as_bytes()).await?;
    s.flush().await?;

    let (code, msg) = smtp_read(&mut *s).await?;
    anyhow::ensure!(code == 250, "SMTP message rejected {code}: {msg}");
    let _ = smtp_cmd(&mut *s, "QUIT").await;
    Ok(())
}

async fn imap_cmd(s: &mut dyn AsyncStream, tag: &str, cmd: &str) -> anyhow::Result<Vec<String>> {
    s.write_all(format!("{tag} {cmd}\r\n").as_bytes()).await?;
    s.flush().await?;
    let mut lines = Vec::new();
    let prefix = format!("{tag} ");
    loop {
        let mut line = String::new();
        if s.read_line(&mut line).await? == 0 {
            bail!("IMAP closed unexpectedly during {cmd}");
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            anyhow::ensure!(rest.starts_with("OK"), "IMAP {cmd} failed: {rest}");
            return Ok(lines);
        }
        lines.push(trimmed.to_string());
    }
}

async fn read_fetch_response(s: &mut dyn AsyncStream, tag: &str) -> anyhow::Result<Vec<String>> {
    let mut literals = Vec::new();
    let prefix = format!("{tag} ");
    loop {
        let mut line = String::new();
        if s.read_line(&mut line).await? == 0 {
            bail!("IMAP closed during FETCH");
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            anyhow::ensure!(rest.starts_with("OK"), "IMAP FETCH failed: {rest}");
            return Ok(literals);
        }
        if let Some(n) = parse_literal_len(trimmed) {
            let mut buf = vec![0u8; n];
            s.read_exact(&mut buf).await?;
            literals.push(String::from_utf8_lossy(&buf).into_owned());
        }
    }
}

fn parse_literal_len(line: &str) -> Option<usize> {
    let rest = line.strip_suffix('}')?;
    let (_, digits) = rest.rsplit_once('{')?;
    digits.parse().ok()
}

async fn smtp_cmd(s: &mut dyn AsyncStream, cmd: &str) -> anyhow::Result<(u16, String)> {
    s.write_all(format!("{cmd}\r\n").as_bytes()).await?;
    s.flush().await?;
    smtp_read(s).await
}

async fn smtp_read(s: &mut dyn AsyncStream) -> anyhow::Result<(u16, String)> {
    let mut out = Vec::new();
    let mut last_code = 0u16;
    loop {
        let mut line = String::new();
        if s.read_line(&mut line).await? == 0 {
            bail!("SMTP closed unexpectedly");
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.len() >= 3 && let Ok(code) = trimmed[..3].parse::<u16>() {
            last_code = code;
        }
        out.push(trimmed.to_string());
        if trimmed.len() < 4 || trimmed.as_bytes()[3] != b'-' {
            return Ok((last_code, out.join("\n")));
        }
    }
}

fn imap_quote(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn parse_email_item(uid: &str, raw_headers: &str, raw_body: &str) -> ArchiveItem {
    let mut headers = Vec::<(String, String)>::new();
    for line in raw_headers.replace("\r\n", "\n").split('\n') {
        if (line.starts_with(' ') || line.starts_with('\t'))
            && let Some(last) = headers.last_mut()
        {
            last.1.push(' ');
            last.1.push_str(line.trim());
        } else if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let get = |k: &str| {
        headers
            .iter()
            .find(|(hk, _)| hk == k)
            .map(|(_, v)| v.clone())
    };
    let sender = get("from");
    let to = get("to").unwrap_or_default();
    let recipients: Vec<String> = to
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut people = Vec::new();
    if let Some(ref f) = sender {
        people.push(extract_person_name(f));
    }
    for r in &recipients {
        people.push(extract_person_name(r));
    }
    let subject = get("subject").unwrap_or_else(|| format!("email-{uid}"));
    let date = get("date")
        .as_deref()
        .and_then(parse_rfc2822_date)
        .unwrap_or_else(|| crate::markdown::format_date(today_days()));
    let thread = get("in-reply-to").or_else(|| get("references"));
    let enc = get("content-transfer-encoding")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let ctype = get("content-type").unwrap_or_default().to_ascii_lowercase();
    let decoded = if enc.contains("quoted-printable") {
        decode_qp(raw_body)
    } else if enc.contains("base64") {
        let compact: String = raw_body.chars().filter(|c| !c.is_whitespace()).collect();
        BASE64_STANDARD
            .decode(compact)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_else(|_| raw_body.to_string())
    } else {
        raw_body.to_string()
    };
    let body = if ctype.contains("text/html") || decoded.contains("<html") || decoded.contains("<div") {
        strip_html(&decoded)
    } else {
        decoded
    };
    let external_id = get("message-id")
        .map(|m| m.trim().trim_matches(['<', '>']).to_string())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| uid.to_string());

    ArchiveItem {
        source: "gmail".into(),
        external_id,
        date,
        sender,
        recipients,
        subject,
        thread,
        people,
        tags: vec!["email".into()],
        body: body.trim().to_string(),
        attachments: Vec::new(),
    }
}

fn extract_person_name(addr: &str) -> String {
    if let Some((name, _)) = addr.split_once('<') {
        let clean = name.trim().trim_matches('"').trim();
        if !clean.is_empty() {
            return clean.to_string();
        }
    }
    addr.trim().trim_matches(['<', '>']).to_string()
}

pub(crate) fn parse_rfc2822_date(raw: &str) -> Option<String> {
    let tokens: Vec<&str> = raw.split(|c: char| c.is_whitespace() || c == ',').filter(|s| !s.is_empty()).collect();
    for i in 0..tokens.len().saturating_sub(2) {
        if let Ok(day) = tokens[i].parse::<u32>()
            && let Some(month) = month_num(tokens[i + 1])
            && tokens[i + 2].len() == 4
            && let Ok(year) = tokens[i + 2].parse::<i64>()
            && crate::markdown::days_from_civil(year, month, day).is_some()
        {
            return Some(format!("{year:04}-{month:02}-{day:02}"));
        }
    }
    None
}

fn month_num(s: &str) -> Option<u32> {
    match s.get(..3)?.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn decode_qp(input: &str) -> String {
    let normalized = input.replace("\r\n", "\n");
    let bytes = normalized.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
                continue;
            }
            if i + 2 < bytes.len()
                && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
                && let Ok(val) = u8::from_str_radix(hex, 16)
            {
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut skip_tag: Option<&'static str> = None;
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end_tag) = skip_tag {
            if lower[i..].starts_with(end_tag) {
                i += end_tag.len();
                skip_tag = None;
                continue;
            }
            i += html[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        if bytes[i] == b'<' {
            if lower[i..].starts_with("<script") {
                skip_tag = Some("</script>");
            } else if lower[i..].starts_with("<style") {
                skip_tag = Some("</style>");
            } else {
                in_tag = true;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'>' {
            in_tag = false;
            out.push(' ');
            i += 1;
            continue;
        }
        if !in_tag {
            let ch = html[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        } else {
            i += html[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
