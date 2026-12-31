//! Running a launch's process: reading its output as it comes, killing it on time or on Stop.

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Context;

use super::{Launch, RunOutput, goggins_exe};
use crate::paths::Paths;

fn spawn_reader<R: Read + Send + 'static>(pipe: Option<R>) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    })
}

/// Send each stdout line to `tx` as it arrives, with its newline when it has one.
fn spawn_line_reader(pipe: Option<ChildStdout>, tx: mpsc::Sender<String>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(r) = pipe else { return };
        let mut r = BufReader::new(r);
        let mut buf = Vec::new();
        while r.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
            buf.clear();
        }
    })
}

/// Run `launch` directly on the host with full inherited filesystem, network, D-Bus, and tools.
pub fn run_host(
    p: &Paths,
    launch: &Launch,
    on_line: &mut dyn FnMut(&str),
    cancel: &AtomicBool,
) -> anyhow::Result<RunOutput> {
    let mut cmd = Command::new(&launch.program);
    cmd.args(&launch.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    if let Some(ref wd) = launch.workdir {
        cmd.current_dir(wd);
    } else if launch.memory {
        cmd.current_dir(p.memory_resolved()?);
    }

    let mut path_parts = Vec::new();
    if let Ok(exe) = goggins_exe()
        && let Some(parent) = exe.parent()
    {
        path_parts.push(parent.to_string_lossy().into_owned());
    }
    if let Some(home) = std::env::var_os("HOME") {
        path_parts.push(format!("{}/.local/bin", Path::new(&home).display()));
    }
    if let Some(cur) = std::env::var_os("PATH") {
        path_parts.push(cur.to_string_lossy().into_owned());
    }
    cmd.env("PATH", path_parts.join(":"));
    cmd.env("GOGGINS_DATA", &p.data);
    for (k, v) in &launch.env {
        cmd.env(k, v);
    }

    let child = cmd
        .spawn()
        .with_context(|| format!("spawning {}", launch.program.display()))?;
    collect_process_output(child, launch.timeout, on_line, cancel)
}

pub(super) fn collect_process_output(
    mut child: Child,
    timeout: Duration,
    on_line: &mut dyn FnMut(&str),
    cancel: &AtomicBool,
) -> anyhow::Result<RunOutput> {
    let pgid = child.id() as libc::pid_t;
    let (tx, lines) = mpsc::channel();
    let out_handle = spawn_line_reader(child.stdout.take(), tx);
    let err_handle = spawn_reader(child.stderr.take());

    let mut stdout = String::new();
    let mut take = |line: String| {
        on_line(line.strip_suffix('\n').unwrap_or(&line));
        stdout.push_str(&line);
    };
    let deadline = Instant::now() + timeout;
    let (mut timed_out, mut cancelled) = (false, false);
    let status = loop {
        while let Ok(line) = lines.try_recv() {
            take(line);
        }
        if let Some(status) = child.try_wait().context("waiting on child process")? {
            break status.code();
        }
        let now = Instant::now();
        timed_out = now >= deadline;
        cancelled = cancel.load(Ordering::Relaxed);
        if timed_out || cancelled {
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
            let _ = child.wait();
            break None;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(10)));
    };

    let _ = out_handle.join();
    for line in lines.try_iter() {
        take(line);
    }
    let stderr = String::from_utf8_lossy(&err_handle.join().unwrap_or_default()).into_owned();

    Ok(RunOutput {
        stdout,
        stderr,
        status,
        timed_out,
        cancelled,
    })
}
