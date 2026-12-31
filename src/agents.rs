use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use regex::Regex;
use serde_json::{Value, json};

use crate::db::Db;
use crate::paths::Paths;
use crate::sandbox::{self, Launch, NetworkPolicy, RunOutput};
use crate::settings::Engine;

const ROLE_SCOUT: &str = include_str!("../roles/scout.md");
const ROLE_STRATEGIST: &str = include_str!("../roles/strategist.md");
const SCOUT_TIMEOUT: Duration = Duration::from_secs(300);
const STRATEGIST_TIMEOUT: Duration = Duration::from_secs(900);
const COOLDOWN_SECS: u64 = 3600;

/// An agent role run through an engine chain: its role file, the heading its input goes under, its time limit.
struct Role {
    name: &'static str,
    text: &'static str,
    heading: &'static str,
    timeout: Duration,
    /// Built-in claude tools the role gets; empty means none.
    tools: &'static str,
}

const SCOUT: Role = Role {
    name: "scout",
    text: ROLE_SCOUT,
    heading: "Question",
    timeout: SCOUT_TIMEOUT,
    tools: "WebSearch,WebFetch",
};

const STRATEGIST: Role = Role {
    name: "strategist",
    text: ROLE_STRATEGIST,
    heading: "Dossier",
    timeout: STRATEGIST_TIMEOUT,
    tools: "",
};

pub(crate) fn program(env: &str, default: &str) -> PathBuf {
    match std::env::var_os(env) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from(default),
    }
}

pub(crate) fn installed(env: &str, default: &str) -> bool {
    sandbox::resolve_program(&program(env, default)).is_ok()
}

pub(crate) fn ssl_cert_ro() -> Vec<PathBuf> {
    std::env::var_os("SSL_CERT_FILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .into_iter()
        .collect()
}

pub(crate) fn egress_hosts(subscription: &str) -> Vec<String> {
    let base: &[&str] = if subscription == "claude" {
        &[
            "api.anthropic.com",
            "*.anthropic.com",
            "*.claude.ai",
            "*.claude.com",
        ]
    } else {
        &["*.googleapis.com", "*.google.com", "*.gstatic.com"]
    };
    let mut hosts: Vec<String> = base.iter().map(|s| (*s).to_owned()).collect();
    if let Ok(extra) = std::env::var("GOGGINS_EGRESS_ALLOWLIST") {
        for item in extra.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            hosts.push(item.to_owned());
        }
    }
    hosts
}

/// Classify a sandboxed agent run into an answer or a failure message: its whole stdout is the answer.
pub fn classify(out: &RunOutput, timeout: Duration) -> Result<String, String> {
    classify_stream(out, Some(out.stdout.clone()), timeout)
}

/// Classify a stream-json run whose final answer was read from its result line.
pub fn classify_stream(
    out: &RunOutput,
    answer: Option<String>,
    timeout: Duration,
) -> Result<String, String> {
    let stderr = out.stderr.trim();
    let last = out
        .stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty());
    let detail = if stderr.is_empty() {
        last.unwrap_or("no output")
    } else {
        stderr
    };
    let answer = answer
        .map(|a| a.trim().to_owned())
        .filter(|a| !a.is_empty());
    if out.timed_out {
        Err(format!("agent timed out after {}s", timeout.as_secs()))
    } else if let Some(refusal) = out
        .stdout
        .lines()
        .chain(out.stderr.lines())
        .map(str::trim)
        .find(|l| l.starts_with("jetski:"))
    {
        Err(format!("agent refused: {refusal}"))
    } else if out.status != Some(0) {
        Err(format!("agent exited with {:?}: {detail}", out.status))
    } else {
        answer.ok_or_else(|| format!("agent ended without an answer: {detail}"))
    }
}

fn is_quota_failure(err: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new("(?i)usage limit|quota|rate limit|resource exhausted|limit reached").unwrap()
    })
    .is_match(err)
}

fn run_agy(
    p: &Paths,
    model: &str,
    prompt: String,
    timeout: Duration,
    network: NetworkPolicy,
    cancel: &AtomicBool,
) -> anyhow::Result<Result<String, String>> {
    let settings = json!({
        "toolPermission": "request-review",
        "allowNonWorkspaceAccess": false,
        "permissions": { "allow": [] }
    });
    let out = sandbox::run_with(
        p,
        &Launch {
            program: program("GOGGINS_AGY", "agy"),
            args: vec![
                "-p".into(),
                prompt,
                "--model".into(),
                model.into(),
                "--disable-slash-commands".into(),
                "--print-timeout".into(),
                format!("{}s", timeout.as_secs()),
                "--settings".into(),
                settings.to_string(),
            ],
            timeout,
            extra_ro: ssl_cert_ro(),
            memory: false,
            claude: false,
            dbus_secrets: true,
            network,
            workdir: None,
            env: Vec::new(),
        },
        &mut |_| {},
        cancel,
    )?;
    Ok(classify(&out, timeout))
}

/// The sandboxed `claude` launch for one engine. With tools, permission prompts are bypassed:
/// nobody can answer them in print mode, and bwrap is the boundary, as for agy's `command(*)`.
pub(crate) fn claude_launch(
    engine: &Engine,
    system: &str,
    input: &str,
    tools: &str,
    timeout: Duration,
    memory: bool,
    network: NetworkPolicy,
    env: Vec<(String, String)>,
) -> Launch {
    let mut args: Vec<String> = vec![
        "-p".into(),
        input.into(),
        "--model".into(),
        engine.model.clone(),
        "--system-prompt".into(),
        system.trim_end().into(),
        "--tools".into(),
        tools.into(),
        "--setting-sources".into(),
        String::new(),
        "--strict-mcp-config".into(),
        "--disable-slash-commands".into(),
        "--no-session-persistence".into(),
    ];
    if let Some(effort) = engine.effort.as_deref().filter(|e| !e.is_empty()) {
        args.extend(["--effort".into(), effort.into()]);
    }
    if !tools.is_empty() {
        args.extend(["--permission-mode".into(), "bypassPermissions".into()]);
    }
    Launch {
        program: program("GOGGINS_CLAUDE", "claude"),
        args,
        timeout,
        extra_ro: ssl_cert_ro(),
        memory,
        claude: true,
        dbus_secrets: false,
        network,
        workdir: None,
        env,
    }
}

fn run_claude(
    p: &Paths,
    engine: &Engine,
    role: &Role,
    input: &str,
    network: NetworkPolicy,
    cancel: &AtomicBool,
) -> anyhow::Result<Result<String, String>> {
    let mut launch = claude_launch(
        engine,
        role.text,
        input,
        role.tools,
        role.timeout,
        false,
        network,
        Vec::new(),
    );
    launch
        .args
        .extend(["--output-format".into(), "json".into()]);
    let out = sandbox::run_with(p, &launch, &mut |_| {}, cancel)?;
    Ok(classify_claude(&out, role.timeout))
}

/// Run the role's configured chain in order: an engine in cooldown is skipped and one that
/// fails on quota is cooled down. Returns the engine label with the answer, or every failure.
fn run_chain(
    p: &Paths,
    db: &Db,
    role: &Role,
    input: &str,
    cancel: &AtomicBool,
) -> anyhow::Result<Result<(String, String), String>> {
    let mut failures = Vec::new();
    for engine in db.chain(role.name)? {
        if cancel.load(Ordering::SeqCst) {
            return Ok(Err("Stopped.".into()));
        }
        let label = engine.label();
        if db.cooling(&label)? {
            failures.push(format!("{label}: in cooldown"));
            continue;
        }
        let network = if role.name == "scout" {
            NetworkPolicy::Direct
        } else {
            NetworkPolicy::Allowlist {
                hosts: egress_hosts(&engine.subscription),
                daemon_addr: None,
            }
        };
        let res = match engine.subscription.as_str() {
            "claude" => run_claude(p, &engine, role, input, network, cancel),
            _ => {
                let prompt = format!("{}\n\n{}:\n{input}", role.text.trim_end(), role.heading);
                run_agy(p, &engine.model, prompt, role.timeout, network, cancel)
            }
        };
        match res {
            Ok(Ok(answer)) => return Ok(Ok((label, answer))),
            Ok(Err(err)) => {
                if is_quota_failure(&err) {
                    db.cool(&label, COOLDOWN_SECS)?;
                }
                failures.push(format!("{label}: {err}"));
            }
            Err(e) => failures.push(format!("{label}: {e:#}")),
        }
    }
    Ok(Err(failures.join("; ")))
}

/// Run the web Scout in a memory-less sandbox on one question; returns the engine label with the answer.
/// Setting `cancel` stops it, as for the Strategist.
pub fn scout(
    p: &Paths,
    db: &Db,
    question: &str,
    cancel: &AtomicBool,
) -> anyhow::Result<Result<(String, String), String>> {
    run_chain(p, db, &SCOUT, question, cancel)
}

/// Resolve a dossier inside memory and run the Strategist chain; the answer starts with `Engine: <label>`.
pub fn strategist(
    p: &Paths,
    db: &Db,
    dossier: &str,
    cancel: &AtomicBool,
) -> anyhow::Result<Result<String, String>> {
    let Some(file) = p.memory_file(dossier)? else {
        return Ok(Err(format!("invalid dossier path: {dossier}")));
    };
    let content =
        std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let res = run_chain(p, db, &STRATEGIST, &content, cancel)?;
    Ok(res.map(|(engine, answer)| format!("Engine: {engine}\n{answer}")))
}

pub(crate) fn classify_claude(out: &RunOutput, timeout: Duration) -> Result<String, String> {
    if out.timed_out {
        return Err(format!("agent timed out after {}s", timeout.as_secs()));
    }
    let trimmed = out.stdout.trim();
    let stderr = out.stderr.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        let result = v["result"].as_str().unwrap_or("").trim();
        let detail = if !result.is_empty() {
            result
        } else if !stderr.is_empty() {
            stderr
        } else {
            trimmed
        };
        if v["is_error"].as_bool() == Some(true) {
            return Err(detail.to_string());
        }
        if out.status != Some(0) {
            return Err(format!("exited with {:?}: {detail}", out.status));
        }
        if result.is_empty() {
            return Err("empty result".into());
        }
        return Ok(result.to_string());
    }
    match classify(out, timeout) {
        Ok(s) => Err(format!("invalid json output: {s}")),
        Err(e) => Err(e),
    }
}
