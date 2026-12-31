//! Host-side allowlisting HTTP/CONNECT proxy and sandbox-side netbridge for `bwrap --unshare-net`.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::Context;

/// Running host-side egress and optional daemon-loopback sockets; cleans up on drop.
pub struct NetProxyGuard {
    stop: Arc<AtomicBool>,
    dir: PathBuf,
    threads: Vec<JoinHandle<()>>,
}

impl Drop for NetProxyGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(self.dir.join("egress.sock"));
        let _ = UnixStream::connect(self.dir.join("daemon.sock"));
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Case-insensitive hostname allowlist match supporting exact hosts and `*.domain.tld` wildcards.
pub fn host_allowed(host: &str, patterns: &[String]) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    patterns.iter().any(|raw| {
        let p = raw.trim().trim_end_matches('.').to_ascii_lowercase();
        if p.is_empty() {
            return false;
        }
        if let Some(suffix) = p.strip_prefix("*.") {
            h.ends_with(&format!(".{suffix}"))
        } else {
            h == p
        }
    })
}

/// Start Unix-socket egress proxy (enforcing `allowed_hosts`) and optional daemon loopback bridge.
pub fn start_egress(
    allowed_hosts: Vec<String>,
    daemon_addr: Option<SocketAddr>,
) -> anyhow::Result<(NetProxyGuard, PathBuf, Option<PathBuf>)> {
    let dir = std::env::temp_dir().join(format!("goggins-netproxy-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;

    let stop = Arc::new(AtomicBool::new(false));
    let mut threads = Vec::new();

    let egress_sock = dir.join("egress.sock");
    let egress_listener = UnixListener::bind(&egress_sock)
        .with_context(|| format!("binding {}", egress_sock.display()))?;
    egress_listener.set_nonblocking(true)?;
    let stop_e = stop.clone();
    let hosts = Arc::new(allowed_hosts);
    threads.push(thread::spawn(move || {
        while !stop_e.load(Ordering::Relaxed) {
            match egress_listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let hosts = hosts.clone();
                    thread::spawn(move || {
                        let _ = handle_egress(stream, &hosts);
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    }));

    let daemon_sock = match daemon_addr {
        Some(addr) => {
            let sock = dir.join("daemon.sock");
            let listener = UnixListener::bind(&sock)
                .with_context(|| format!("binding {}", sock.display()))?;
            listener.set_nonblocking(true)?;
            let stop_d = stop.clone();
            threads.push(thread::spawn(move || {
                while !stop_d.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((unix, _)) => {
                            let _ = unix.set_nonblocking(false);
                            thread::spawn(move || {
                                if let Ok(tcp) = TcpStream::connect(addr) {
                                    let _ = bridge(unix, tcp);
                                }
                            });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            }));
            Some(sock)
        }
        None => None,
    };

    Ok((NetProxyGuard { stop, dir, threads }, egress_sock, daemon_sock))
}

fn handle_egress(mut client: UnixStream, allowed_hosts: &[String]) -> anyhow::Result<()> {
    let mut reader = BufReader::new(client.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if !line.to_ascii_lowercase().starts_with("proxy-connection:") {
            headers.push(line);
        }
    }

    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 3 {
        reply_error(&mut client, 400, "Bad Request", "Malformed proxy request")?;
        return Ok(());
    }
    let (method, target, version) = (parts[0], parts[1], parts[2]);

    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = split_host_port(target, 443) else {
            reply_error(&mut client, 400, "Bad Request", "Invalid CONNECT target")?;
            return Ok(());
        };
        if !host_allowed(&host, allowed_hosts) {
            reply_forbidden(&mut client)?;
            return Ok(());
        }
        let Ok(upstream) = TcpStream::connect((host.as_str(), port)) else {
            reply_error(&mut client, 502, "Bad Gateway", "Upstream connection failed")?;
            return Ok(());
        };
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
        client.flush()?;
        let _ = bridge(reader.into_inner(), upstream);
        return Ok(());
    }

    let Some((host, port, path)) = parse_http_proxy_target(target) else {
        reply_error(&mut client, 400, "Bad Request", "Invalid HTTP proxy target")?;
        return Ok(());
    };
    if !host_allowed(&host, allowed_hosts) {
        reply_forbidden(&mut client)?;
        return Ok(());
    }
    let Ok(mut upstream) = TcpStream::connect((host.as_str(), port)) else {
        reply_error(&mut client, 502, "Bad Gateway", "Upstream connection failed")?;
        return Ok(());
    };
    write!(upstream, "{method} {path} {version}\r\n")?;
    for h in headers {
        upstream.write_all(h.as_bytes())?;
    }
    upstream.write_all(b"\r\n")?;
    upstream.flush()?;

    let buf = reader.buffer().to_vec();
    if !buf.is_empty() {
        upstream.write_all(&buf)?;
        upstream.flush()?;
    }
    let _ = bridge(reader.into_inner(), upstream);
    Ok(())
}

fn reply_forbidden(w: &mut impl Write) -> io::Result<()> {
    let body = "Host blocked by Goggins sandbox";
    write!(
        w,
        "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    w.flush()
}

fn reply_error(w: &mut impl Write, code: u16, reason: &str, body: &str) -> io::Result<()> {
    write!(
        w,
        "HTTP/1.1 {code} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    w.flush()
}

fn split_host_port(target: &str, default_port: u16) -> Option<(String, u16)> {
    let t = target.trim();
    if let Some(rest) = t.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if after.is_empty() => default_port,
            None => return None,
        };
        return Some((host.to_string(), port));
    }
    if let Some((host, port_s)) = t.rsplit_once(':')
        && !host.is_empty()
    {
        return Some((host.to_string(), port_s.parse().ok()?));
    }
    (!t.is_empty()).then(|| (t.to_string(), default_port))
}

fn parse_http_proxy_target(target: &str) -> Option<(String, u16, String)> {
    let rest = target.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = split_host_port(authority, 80)?;
    Some((host, port, path.to_string()))
}

fn bridge<A, B>(a: A, b: B) -> io::Result<()>
where
    A: Read + Write + Send + 'static + BridgeStream,
    B: Read + Write + Send + 'static + BridgeStream,
{
    let mut a_read = a.try_clone_stream()?;
    let mut b_write = b.try_clone_stream()?;
    let mut b_read = b;
    let mut a_write = a;
    let t1 = thread::spawn(move || {
        let _ = io::copy(&mut a_read, &mut b_write);
        let _ = b_write.flush();
        b_write.shutdown_write();
    });
    let _ = io::copy(&mut b_read, &mut a_write);
    let _ = a_write.flush();
    a_write.shutdown_write();
    let _ = t1.join();
    Ok(())
}

trait BridgeStream: Sized {
    fn try_clone_stream(&self) -> io::Result<Self>;
    fn shutdown_write(&self);
}

impl BridgeStream for UnixStream {
    fn try_clone_stream(&self) -> io::Result<Self> {
        self.try_clone()
    }

    fn shutdown_write(&self) {
        let _ = self.shutdown(std::net::Shutdown::Write);
    }
}

impl BridgeStream for TcpStream {
    fn try_clone_stream(&self) -> io::Result<Self> {
        self.try_clone()
    }

    fn shutdown_write(&self) {
        let _ = self.shutdown(std::net::Shutdown::Write);
    }
}

/// Run inside `bwrap --unshare-net`: expose local loopback HTTP proxy (and daemon bridge) and exec `program`.
pub fn run_netbridge(
    egress_sock: &Path,
    daemon_sock: Option<&Path>,
    daemon_addr: Option<SocketAddr>,
    program: &Path,
    args: &[String],
) -> anyhow::Result<i32> {
    if let (Some(dsock), Some(daddr)) = (daemon_sock, daemon_addr) {
        let listener =
            TcpListener::bind(daddr).with_context(|| format!("binding daemon bridge {daddr}"))?;
        let sock = dsock.to_path_buf();
        thread::spawn(move || {
            for incoming in listener.incoming().flatten() {
                let s = sock.clone();
                thread::spawn(move || {
                    if let Ok(unix) = UnixStream::connect(&s) {
                        let _ = bridge(incoming, unix);
                    }
                });
            }
        });
    }

    let proxy_listener = TcpListener::bind("127.0.0.1:0").context("binding local egress proxy")?;
    let proxy_port = proxy_listener.local_addr()?.port();
    let esock = egress_sock.to_path_buf();
    thread::spawn(move || {
        for incoming in proxy_listener.incoming().flatten() {
            let s = esock.clone();
            thread::spawn(move || {
                if let Ok(unix) = UnixStream::connect(&s) {
                    let _ = bridge(incoming, unix);
                }
            });
        }
    });

    let proxy_url = format!("http://127.0.0.1:{proxy_port}");
    let status = Command::new(program)
        .args(args)
        .env("HTTP_PROXY", &proxy_url)
        .env("HTTPS_PROXY", &proxy_url)
        .env("http_proxy", &proxy_url)
        .env("https_proxy", &proxy_url)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .status()
        .with_context(|| format!("spawning {}", program.display()))?;
    Ok(status.code().unwrap_or(1))
}
