//! Talking to the daemon from the command line.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;

use anyhow::Context;
use goggins::{creds, paths::Paths};
use serde_json::{Value, json};

use crate::DEFAULT_ADDR;

/// Ask, wait and print the answer.
pub fn ask(paths: &Paths, text: &str) -> anyhow::Result<()> {
    let (addr, token) = (api_addr()?, creds::api_token(paths)?);
    let created = request(addr, &token, "POST", "/ask", Some(&json!({ "text": text })))?;
    poll_job(addr, &token, created["id"].as_str().context("missing job id")?)
}

pub fn poll_job(addr: SocketAddr, token: &str, id: &str) -> anyhow::Result<()> {
    let path = format!("/jobs/{id}?wait=25");
    loop {
        let job = request(addr, token, "GET", &path, None)?;
        match job["status"].as_str() {
            Some("queued" | "running") => continue,
            Some("done") => {
                println!("{}", job["answer"].as_str().unwrap_or_default());
                return Ok(());
            }
            _ => {
                eprintln!("{}", job["failure"].as_str().unwrap_or("task failed"));
                std::process::exit(1);
            }
        }
    }
}

pub fn api_addr() -> anyhow::Result<SocketAddr> {
    let addr = std::env::var("GOGGINS_ADDR")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_ADDR.into());
    addr.parse()
        .with_context(|| format!("parsing GOGGINS_ADDR={addr:?}"))
}

pub fn task_token() -> anyhow::Result<String> {
    std::env::var("GOGGINS_TASK_TOKEN")
        .ok()
        .filter(|v| !v.is_empty())
        .context("GOGGINS_TASK_TOKEN is not set")
}

pub fn dossier_arg(paths: &Paths, dossier: &str) -> String {
    let path = Path::new(dossier);
    if !path.is_absolute() {
        return dossier.to_string();
    }
    if let Ok(rel) = path.strip_prefix(&paths.memory) {
        return rel.to_string_lossy().into_owned();
    }
    if let Ok(root) = paths.memory_resolved() {
        if let Ok(rel) = path.strip_prefix(&root) {
            return rel.to_string_lossy().into_owned();
        }
        if let Ok(canon) = std::fs::canonicalize(path)
            && let Ok(rel) = canon.strip_prefix(&root)
        {
            return rel.to_string_lossy().into_owned();
        }
    }
    dossier.to_string()
}

pub fn post_agent(path: &str, body: &Value) -> anyhow::Result<()> {
    let (addr, token) = (api_addr()?, task_token()?);
    let (status, resp) = http(addr, &token, "POST", path, Some(body))?;
    if (200..300).contains(&status) {
        println!("{resp}");
        Ok(())
    } else {
        let msg = resp.trim();
        if msg.is_empty() {
            eprintln!("HTTP {status}");
        } else {
            eprintln!("{msg}");
        }
        std::process::exit(1);
    }
}

pub fn http(
    addr: SocketAddr,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> anyhow::Result<(u16, String)> {
    let payload = body.map_or_else(String::new, Value::to_string);
    let mut stream = TcpStream::connect(addr).with_context(|| format!("connecting to {addr}"))?;
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    )?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw)?;
    let (head, resp_body) = raw
        .split_once("\r\n\r\n")
        .context("malformed HTTP response")?;
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .context("missing HTTP status")?
        .parse()?;
    Ok((status, resp_body.to_string()))
}

pub fn request(
    addr: SocketAddr,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> anyhow::Result<Value> {
    let (status, resp_body) = http(addr, token, method, path, body)?;
    anyhow::ensure!(
        (200..300).contains(&status),
        "HTTP {status}: {}",
        resp_body.trim()
    );
    serde_json::from_str(&resp_body).context("parsing response JSON")
}

pub fn print_activity(paths: &Paths, since: i64) -> anyhow::Result<()> {
    let token = creds::api_token(paths)?;
    let path = format!("/activity?since={since}");
    let rows = request(api_addr()?, &token, "GET", &path, None)?;
    for row in rows.as_array().context("expected activity array")? {
        let ts = row["ts"].as_i64().unwrap_or_default();
        let text = |k: &str| row[k].as_str().unwrap_or_default();
        let line = format!("{ts} {} {} {}", text("actor"), text("action"), text("detail"));
        println!("{}", line.trim_end());
    }
    Ok(())
}
