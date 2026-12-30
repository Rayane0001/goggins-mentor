use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use serde::Deserialize;
use serde_json::json;

use crate::agents;
use crate::builder;
use crate::db::Db;
use crate::gate;
use crate::index;
use crate::live::{Registry, Session, Step, StepState};
use crate::memory::{self, Commit};
use crate::paths::Paths;
use crate::sandbox::{self, Launch, NetworkPolicy};

const ROLE_COORDINATOR: &str = include_str!("../roles/coordinator.md");
const ROLE_VOICE: &str = include_str!("../roles/_voice.md");
const ROLE_MEMORY: &str = include_str!("../roles/_memory.md");

/// A task may build and test for a long while; Stop ends it sooner.
const DEFAULT_TIMEOUT_SECS: u64 = 3660;
const PRINT_TIMEOUT: &str = "3600s";
const SESSION_LOST: &str =
    "The earlier session could not be resumed, so this reply starts from the chat's text.";
/// Claude tools for a Coordinator session: its memory files and the `goggins` commands.
const CLAUDE_TOOLS: &str = "Bash,Read,Write,Edit,Glob,Grep";
const CLAUDE_TOOLS_FULL: &str = "Bash,Read,Write,Edit,Glob,Grep,WebSearch,WebFetch";
const DEFAULT_ADDR: &str = "127.0.0.1:7717";
pub const STOPPED: &str = "Stopped. Nothing it was in the middle of writing was kept.";

/// Outcome of a single Coordinator session.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub answer: Option<String>,
    pub failure: Option<String>,
    pub commit: Commit,
    /// Label of the engine that ran the session.
    pub engine: String,
    /// The conversation the next message of this chat resumes.
    pub session: Option<Session>,
    /// What the agent did, in order.
    pub steps: Vec<Step>,
}

/// The Coordinator's instructions: the embedded role files.
pub fn system() -> String {
    format!(
        "{}\n\n{}\n\n{}",
        ROLE_COORDINATOR.trim_end(),
        ROLE_VOICE.trim_end(),
        ROLE_MEMORY.trim_end()
    )
}

/// One earlier turn of the chat a request belongs to.
#[derive(Debug, Deserialize)]
pub struct Turn {
    pub role: String,
    pub text: String,
}

impl Turn {
    pub fn new(role: &str, text: &str) -> Self {
        Self {
            role: role.into(),
            text: text.into(),
        }
    }
}

/// Turns of earlier conversation kept for the Coordinator, and the characters kept of each.
const HISTORY_TURNS: usize = 20;
const TURN_CHARS: usize = 2000;

/// The chat's earlier turns as prompt text, oldest first: the last 20, each cut to 2000 characters.
pub fn history_text(turns: &[Turn]) -> Option<String> {
    let lines: Vec<String> = turns[turns.len().saturating_sub(HISTORY_TURNS)..]
        .iter()
        .filter(|t| !t.text.trim().is_empty())
        .map(|t| {
            let who = if t.role == "human" { "User" } else { "You" };
            let text: String = t.text.trim().chars().take(TURN_CHARS).collect();
            format!("{who}: {text}")
        })
        .collect();
    (!lines.is_empty()).then(|| format!("Earlier in this conversation:\n{}", lines.join("\n\n")))
}

/// A thread's words: what the app sent, then the turns the daemon knows came after.
pub fn thread_history(sent: Option<&str>, turns: &[Turn]) -> Option<String> {
    let linked = history_text(turns);
    match (sent, linked) {
        (Some(sent), Some(linked)) => {
            let turns = linked.split_once('\n').map_or("", |(_, t)| t);
            Some(format!("{sent}\n\n{turns}"))
        }
        (sent, linked) => linked.or_else(|| sent.map(str::to_owned)),
    }
}

/// The request, after the earlier conversation it follows when there is one.
fn with_history(request: &str, history: Option<&str>) -> String {
    match history {
        Some(h) => format!("{h}\n\nNow the user says:\n{request}"),
        None => request.to_owned(),
    }
}

/// Build the Coordinator prompt from the role files and the user request.
pub fn prompt(request: &str) -> String {
    format!("{}\n\nRequest:\n{request}", system())
}

/// Build the `agy` CLI arguments for a Coordinator session with canonicalized permission rules.
pub fn agy_args(p: &Paths, model: &str, prompt: &str) -> anyhow::Result<Vec<String>> {
    let mem = p.memory_resolved()?;
    let mem_s = mem
        .to_str()
        .with_context(|| format!("non-UTF-8 memory path: {}", mem.display()))?;
    let settings = json!({
        "toolPermission": "request-review",
        "allowNonWorkspaceAccess": false,
        "permissions": {
            "allow": [
                format!("read_file({mem_s})"),
                format!("write_file({mem_s})"),
                "command(*)",
            ]
        }
    });
    Ok(vec![
        "-p".into(),
        prompt.into(),
        "--model".into(),
        model.into(),
        "--disable-slash-commands".into(),
        "--print-timeout".into(),
        PRINT_TIMEOUT.into(),
        "--output-format".into(),
        "stream-json".into(),
        "--settings".into(),
        settings.to_string(),
    ])
}

/// Build unrestricted host `agy` arguments for full-rights mode (session-only settings).
pub fn agy_args_full_rights(model: &str, prompt: &str) -> Vec<String> {
    let settings = json!({
        "allowNonWorkspaceAccess": true
    });
    vec![
        "-p".into(),
        prompt.into(),
        "--model".into(),
        model.into(),
        "--dangerously-skip-permissions".into(),
        "--disable-slash-commands".into(),
        "--print-timeout".into(),
        PRINT_TIMEOUT.into(),
        "--output-format".into(),
        "stream-json".into(),
        "--settings".into(),
        settings.to_string(),
    ]
}

fn session_timeout() -> anyhow::Result<Duration> {
    let secs = match std::env::var("GOGGINS_TIMEOUT_SECS") {
        Ok(v) if !v.is_empty() => v
            .parse::<u64>()
            .with_context(|| format!("parsing GOGGINS_TIMEOUT_SECS={v:?}"))?,
        _ => DEFAULT_TIMEOUT_SECS,
    };
    Ok(Duration::from_secs(secs))
}

/// Run one Coordinator session on its configured engine, showing its steps in `live`,
/// re-index memory, and commit its changes; a stopped session's changes are thrown away.
pub fn handle(
    p: &Paths,
    request: &str,
    history: Option<&str>,
    session: Option<&Session>,
    task_id: &str,
    task_token: &str,
    live: &Registry,
) -> anyhow::Result<Outcome> {
    // Changes made outside goggins get their own commit, so a stopped session can discard only its own.
    memory::commit(p, "changes made outside a request")?;
    index::update(p)?;

    let db = Db::open(&p.state_db)?;
    let full_rights = gate::full_rights_enabled(&db);
    let engine = db
        .chain("coordinator")?
        .into_iter()
        .next()
        .context("no coordinator engine configured")?;
    let timeout = session_timeout()?;
    let addr = std::env::var("GOGGINS_ADDR")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_ADDR.into());
    let daemon_addr = addr.parse().ok();
    let env: Vec<(String, String)> = vec![
        ("GOGGINS_TASK_TOKEN".into(), task_token.into()),
        ("GOGGINS_ADDR".into(), addr),
        (
            "GOGGINS_REPO".into(),
            builder::repo_root().to_string_lossy().into_owned(),
        ),
    ];
    let network = if full_rights {
        NetworkPolicy::Direct
    } else {
        NetworkPolicy::Allowlist {
            hosts: agents::egress_hosts(&engine.subscription),
            daemon_addr,
        }
    };
    let cancel = live.begin(task_id);
    let root = p.memory_resolved()?;
    if !full_rights {
        // The sandbox binds these over agy's throwaway folders, so a chat's session outlives the call.
        for dir in [p.sessions().join("conversations"), p.sessions().join("brain")] {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
    }
    let mut answer = None;
    // A resumed session already holds the role and the earlier turns.
    let mut attempt = |resume: Option<&str>| -> anyhow::Result<sandbox::RunOutput> {
        let asked = match resume {
            Some(_) => request.to_owned(),
            None => with_history(request, history),
        };
        let launch = if engine.subscription == "claude" {
            let tools = if full_rights {
                CLAUDE_TOOLS_FULL
            } else {
                CLAUDE_TOOLS
            };
            let mut launch = agents::claude_launch(
                &engine,
                &system(),
                &asked,
                tools,
                timeout,
                true,
                network.clone(),
                env.clone(),
            );
            launch.args.retain(|a| a != "--no-session-persistence");
            launch.args.extend(
                [
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--include-partial-messages",
                ]
                .map(Into::into),
            );
            if let Some(id) = resume {
                launch.args.extend(["--resume".into(), id.into()]);
            }
            launch
        } else {
            let text = match resume {
                Some(_) => asked,
                None => prompt(&asked),
            };
            let mut args = if full_rights {
                agy_args_full_rights(&engine.model, &text)
            } else {
                agy_args(p, &engine.model, &text)?
            };
            if let Some(id) = resume {
                args.extend(["--conversation".into(), id.into()]);
            }
            Launch {
                program: agents::program("GOGGINS_AGY", "agy"),
                args,
                timeout,
                extra_ro: agents::ssl_cert_ro(),
                memory: true,
                claude: false,
                dbus_secrets: true,
                network: network.clone(),
                workdir: None,
                env: env.clone(),
            }
        };
        let mut on_line = |line: &str| answer = live.feed(task_id, line, &root).or(answer.take());
        if full_rights {
            sandbox::run_host(p, &launch, &mut on_line, &cancel)
        } else {
            sandbox::run_with(p, &launch, &mut on_line, &cancel)
        }
    };
    // Another subscription cannot resume this one's conversation: it gets the chat's text.
    let resume = session
        .filter(|s| s.subscription == engine.subscription)
        .map(|s| s.id.as_str());
    let mut out = attempt(resume)?;
    if resume.is_some_and(|id| session_lost(&out, id)) {
        live.note(task_id, SESSION_LOST);
        out = attempt(None)?;
    }
    let mut steps = live.get(task_id).unwrap_or_default().steps;
    // Nothing is still running once the engine is gone.
    for step in &mut steps {
        if step.state == StepState::Running {
            step.state = StepState::Failed;
        }
    }
    let session = live.conversation(task_id).map(|id| Session {
        subscription: engine.subscription.clone(),
        id,
    });

    if out.cancelled || cancel.load(Ordering::SeqCst) {
        memory::discard(p)?;
        index::update(p)?;
        return Ok(Outcome {
            answer: None,
            failure: Some(STOPPED.into()),
            commit: Commit {
                hash: None,
                removed: Vec::new(),
                files: Vec::new(),
            },
            engine: engine.label(),
            session,
            steps,
        });
    }
    let result = agents::classify_stream(&out, answer, timeout);

    index::update(p)?;
    let summary: String = request.lines().next().unwrap_or_default().chars().take(60).collect();
    let commit = memory::commit(p, &format!("task {task_id}: {summary}"))?;

    let (answer, failure) = match result {
        Ok(ans) => (Some(ans), None),
        Err(err) => (None, Some(err)),
    };

    Ok(Outcome {
        answer,
        failure,
        commit,
        engine: engine.label(),
        session,
        steps,
    })
}

/// The engine refused to resume: agy and claude each say the conversation is not found.
fn session_lost(out: &sandbox::RunOutput, id: &str) -> bool {
    out.status != Some(0)
        && out.stderr.lines().any(|l| {
            l.contains(id) && (l.contains("not found") || l.starts_with("No conversation found"))
        })
}
