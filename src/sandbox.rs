use std::fs;
use std::io::Read;
use std::net::SocketAddr;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use crate::net_proxy;
use crate::paths::Paths;
use crate::secret_proxy;

mod process;
use process::collect_process_output;
pub use process::run_host;

const CLI_TMPFS: &[&str] = &[
    "bin",
    "conversations",
    "brain",
    "implicit",
    "annotations",
    "log",
    "cache",
    "persistent_terminals",
    "presence",
    "crashes",
    "updater",
    "plugin_data",
    "builtin/skills",
    "builtin/plugins",
];

const GEMINI_TMPFS: &[&str] = &[
    "config/plugins",
    "config/skills",
    "antigravity",
    "antigravity-ide",
    "antigravity-backup",
    "history",
    "tmp",
];

const CLI_DEVNULL: &[&str] = &["history.jsonl", "conversation_summaries.db"];

/// Network isolation policy enforced by `bwrap`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum NetworkPolicy {
    #[default]
    Direct,
    Offline,
    Allowlist {
        hosts: Vec<String>,
        daemon_addr: Option<SocketAddr>,
    },
}

/// Parameters for launching a command inside the `bwrap` sandbox.
#[derive(Debug, Clone)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub timeout: Duration,
    pub extra_ro: Vec<PathBuf>,
    pub memory: bool,
    pub claude: bool,
    pub dbus_secrets: bool,
    pub network: NetworkPolicy,
    pub workdir: Option<PathBuf>,
    pub env: Vec<(String, String)>,
}

/// Captured output and termination status from a sandboxed run.
#[derive(Debug, Clone)]
pub struct RunOutput {
    pub stdout: String,
    pub stderr: String,
    pub status: Option<i32>,
    pub timed_out: bool,
    /// The run was stopped through its cancel flag.
    pub cancelled: bool,
}

struct ProxyGuard {
    child: Option<Child>,
    dir: PathBuf,
}

impl Drop for ProxyGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn path_str(p: &Path) -> anyhow::Result<String> {
    p.to_str()
        .map(str::to_owned)
        .with_context(|| format!("non-UTF-8 path: {}", p.display()))
}

fn push_bind(args: &mut Vec<String>, flag: &str, src: &str, dst: &str) {
    args.push(flag.into());
    args.push(src.into());
    args.push(dst.into());
}

fn push_pair(args: &mut Vec<String>, flag: &str, val: &str) {
    args.push(flag.into());
    args.push(val.into());
}

fn push_env(args: &mut Vec<String>, key: &str, val: &str) {
    args.push("--setenv".into());
    args.push(key.into());
    args.push(val.into());
}

pub(crate) fn resolve_program(program: &Path) -> anyhow::Result<PathBuf> {
    let candidate = if program.components().count() == 1 && !program.is_absolute() {
        let path_var = std::env::var_os("PATH").context("PATH is not set")?;
        std::env::split_paths(&path_var)
            .map(|dir| dir.join(program))
            .find(|p| p.is_file())
            .with_context(|| format!("{} not found on PATH", program.display()))?
    } else {
        program.to_path_buf()
    };
    fs::canonicalize(&candidate).with_context(|| format!("canonicalizing {}", candidate.display()))
}

fn goggins_exe() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe().context("locating current executable")?;
    if exe.file_name() != Some(std::ffi::OsStr::new("goggins"))
        && let Some(bin) = exe
            .ancestors()
            .skip(1)
            .map(|dir| dir.join("goggins"))
            .find(|p| p.is_file())
    {
        return Ok(bin);
    }
    Ok(exe)
}

/// Build the `bwrap` argument list for `launch` against `p` and optional proxy sockets.
pub fn bwrap_args(p: &Paths, launch: &Launch, bus: Option<&Path>) -> anyhow::Result<Vec<String>> {
    bwrap_args_with_net(p, launch, bus, None, None)
}

fn bwrap_args_with_net(
    p: &Paths,
    launch: &Launch,
    bus: Option<&Path>,
    egress_sock: Option<&Path>,
    daemon_sock: Option<&Path>,
) -> anyhow::Result<Vec<String>> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    let prog = resolve_program(&launch.program)?;
    let prog_s = path_str(&prog)?;
    let exe = goggins_exe()?;
    let exe_s = path_str(&exe)?;
    let goggins_dst = format!("{home}/.local/bin/goggins");
    let uid = unsafe { libc::getuid() };

    let mut args = Vec::new();
    push_bind(&mut args, "--ro-bind", "/", "/");
    push_pair(&mut args, "--dev", "/dev");
    push_pair(&mut args, "--proc", "/proc");
    push_pair(&mut args, "--tmpfs", "/tmp");
    push_pair(&mut args, "--tmpfs", &home);

    if !matches!(launch.network, NetworkPolicy::Direct) {
        args.push("--unshare-net".into());
    }

    push_bind(&mut args, "--ro-bind", &prog_s, &prog_s);
    for extra in &launch.extra_ro {
        let resolved = fs::canonicalize(extra)
            .with_context(|| format!("canonicalizing {}", extra.display()))?;
        let s = path_str(&resolved)?;
        push_bind(&mut args, "--ro-bind", &s, &s);
    }
    push_bind(&mut args, "--ro-bind", &exe_s, &goggins_dst);

    if launch.claude {
        for name in [".claude", ".claude.json"] {
            let path = Path::new(&home).join(name);
            if path.exists() {
                let s = path_str(&path)?;
                push_bind(&mut args, "--bind", &s, &s);
            }
        }
    } else {
        let gemini = Path::new(&home).join(".gemini");
        if gemini.exists() {
            let gemini_s = path_str(&gemini)?;
            push_bind(&mut args, "--ro-bind", &gemini_s, &gemini_s);

            let cli = gemini.join("antigravity-cli");
            for sub in CLI_TMPFS {
                let path = cli.join(sub);
                if path.exists() {
                    push_pair(&mut args, "--tmpfs", &path_str(&path)?);
                }
            }
            for sub in GEMINI_TMPFS {
                let path = gemini.join(sub);
                if path.exists() {
                    push_pair(&mut args, "--tmpfs", &path_str(&path)?);
                }
            }
            for file in CLI_DEVNULL {
                let path = cli.join(file);
                if path.exists() {
                    push_bind(&mut args, "--ro-bind", "/dev/null", &path_str(&path)?);
                }
            }

            // Over the throwaway folders: a chat's conversation must outlive one call.
            if launch.memory {
                for sub in ["conversations", "brain"] {
                    let kept = p.sessions().join(sub);
                    let path = cli.join(sub);
                    if kept.is_dir() && path.exists() {
                        push_bind(&mut args, "--bind", &path_str(&kept)?, &path_str(&path)?);
                    }
                }
            }
        }
    }

    if launch.memory {
        let attached = p.attachments();
        if attached.is_dir() {
            let s = path_str(&attached)?;
            push_bind(&mut args, "--ro-bind", &s, &s);
        }
        if p.index_db.exists() {
            let idx_s = path_str(&p.index_db)?;
            push_bind(&mut args, "--ro-bind", &idx_s, &idx_s);
        }
        let mem = p.memory_resolved()?;
        let mem_s = path_str(&mem)?;
        push_bind(&mut args, "--bind", &mem_s, &mem_s);
        let archive = mem.join("archive");
        if archive.is_dir() {
            let arch_s = path_str(&archive)?;
            push_bind(&mut args, "--ro-bind", &arch_s, &arch_s);
        }
        if launch.workdir.is_none() {
            push_pair(&mut args, "--chdir", &mem_s);
        }
    }
    if let Some(ref wd) = launch.workdir {
        let resolved = fs::canonicalize(wd)
            .with_context(|| format!("canonicalizing workdir {}", wd.display()))?;
        let wd_s = path_str(&resolved)?;
        push_bind(&mut args, "--bind", &wd_s, &wd_s);
        push_pair(&mut args, "--chdir", &wd_s);
    } else if !launch.memory {
        push_pair(&mut args, "--chdir", "/tmp");
    }

    let run_user = format!("/run/user/{uid}");
    push_pair(&mut args, "--tmpfs", &run_user);
    if let Some(sock) = bus {
        let bus_dst = format!("{run_user}/bus");
        push_bind(&mut args, "--bind", &path_str(sock)?, &bus_dst);
        push_env(
            &mut args,
            "DBUS_SESSION_BUS_ADDRESS",
            &format!("unix:path={bus_dst}"),
        );
    }

    let mut netbridge_prefix: Option<Vec<String>> = None;
    if let NetworkPolicy::Allowlist { daemon_addr, .. } = &launch.network
        && let Some(esock) = egress_sock
    {
        let e_dst = format!("{run_user}/egress.sock");
        push_bind(&mut args, "--bind", &path_str(esock)?, &e_dst);
        let mut cmd = vec![goggins_dst, "_netbridge".into(), "--egress".into(), e_dst];
        if let (Some(dsock), Some(daddr)) = (daemon_sock, daemon_addr) {
            let d_dst = format!("{run_user}/daemon.sock");
            push_bind(&mut args, "--bind", &path_str(dsock)?, &d_dst);
            cmd.extend([
                "--daemon-sock".into(),
                d_dst,
                "--daemon-addr".into(),
                daddr.to_string(),
            ]);
        }
        cmd.push("--".into());
        netbridge_prefix = Some(cmd);
    }

    push_env(
        &mut args,
        "PATH",
        &format!("{home}/.local/bin:/usr/bin:/bin"),
    );
    push_env(&mut args, "GOGGINS_DATA", &path_str(&p.data)?);
    for (k, v) in &launch.env {
        push_env(&mut args, k, v);
    }
    args.push("--die-with-parent".into());
    args.push("--".into());
    if let Some(prefix) = netbridge_prefix {
        args.extend(prefix);
    }
    args.push(prog_s);
    args.extend(launch.args.iter().cloned());
    Ok(args)
}

fn start_dbus_proxy(addr: &str) -> anyhow::Result<(ProxyGuard, PathBuf)> {
    let dir = std::env::temp_dir().join(format!("goggins-dbus-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let sock = dir.join("bus");

    let child = Command::new("xdg-dbus-proxy")
        .arg(addr)
        .arg(&sock)
        .arg("--filter")
        .arg("--talk=org.freedesktop.secrets")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawning xdg-dbus-proxy")?;

    let mut guard = ProxyGuard {
        child: Some(child),
        dir,
    };

    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        if let Some(status) = guard.child.as_mut().unwrap().try_wait()? {
            let mut err = String::new();
            if let Some(mut stderr) = guard.child.as_mut().unwrap().stderr.take() {
                let _ = stderr.read_to_string(&mut err);
            }
            bail!("xdg-dbus-proxy exited early ({status}): {err}");
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for xdg-dbus-proxy socket");
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    Ok((guard, sock))
}

/// Run `launch` inside `bwrap` with an isolated process group, filtered Secret Service proxy, and network policy.
pub fn run(p: &Paths, launch: &Launch) -> anyhow::Result<RunOutput> {
    run_with(p, launch, &mut |_| {}, &AtomicBool::new(false))
}

/// [`run`], handing each stdout line to `on_line` as it arrives and killing the run once `cancel` is set.
pub fn run_with(
    p: &Paths,
    launch: &Launch,
    on_line: &mut dyn FnMut(&str),
    cancel: &AtomicBool,
) -> anyhow::Result<RunOutput> {
    let bus_addr = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .ok()
        .filter(|s| !s.is_empty());
    let (_dbus_guard, _sec_guard, sock) = if !launch.claude && launch.dbus_secrets {
        match bus_addr.as_deref() {
            Some(addr) => {
                let (dg, raw_sock) = start_dbus_proxy(addr)?;
                let (sg, filtered_sock) =
                    secret_proxy::start(&raw_sock, secret_proxy::default_allowlist())?;
                (Some(dg), Some(sg), Some(filtered_sock))
            }
            None => (None, None, None),
        }
    } else {
        (None, None, None)
    };

    let (_net_guard, egress_sock, daemon_sock) = match &launch.network {
        NetworkPolicy::Allowlist { hosts, daemon_addr } => {
            let (ng, e, d) = net_proxy::start_egress(hosts.clone(), *daemon_addr)?;
            (Some(ng), Some(e), d)
        }
        _ => (None, None, None),
    };

    let args = bwrap_args_with_net(
        p,
        launch,
        sock.as_deref(),
        egress_sock.as_deref(),
        daemon_sock.as_deref(),
    )?;
    let child = Command::new("bwrap")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .context("spawning bwrap")?;

    collect_process_output(child, launch.timeout, on_line, cancel)
}
