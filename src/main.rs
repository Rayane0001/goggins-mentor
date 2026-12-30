use std::io::{Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::Context;
use base64::prelude::{BASE64_STANDARD, Engine};
use clap::{Parser, Subcommand};
use goggins::{creds, graph, index, markdown, memory, net_proxy, paths::Paths, serve, show};
use serde_json::json;

mod client;
mod schedule_cli;

use client::{api_addr, ask, dossier_arg, poll_job, post_agent, print_activity, request};
use schedule_cli::ScheduleCmd;

const DEFAULT_ADDR: &str = "127.0.0.1:7717";

#[derive(Parser)]
#[command(name = "goggins")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Init,
    Index,
    Search {
        #[arg(required = true)]
        query: Vec<String>,
    },
    /// Show graph neighbors and community peers for an entity.
    Related {
        #[arg(required = true)]
        entity: Vec<String>,
    },
    /// Print observed accountability and graph facts.
    Facts,
    /// Queue a ritual (`weekly`, `roadmap`, or `morning`) on the daemon.
    Ritual {
        name: String,
        #[arg(long)]
        nowait: bool,
    },
    /// Run configured source connectors and queue triage.
    Ingest {
        source: Option<String>,
    },
    /// Import a local export or audio file (`discord`, `whatsapp`, `bank`, `meeting`, `voice-note`).
    IngestFile {
        kind: String,
        path: PathBuf,
        #[arg(long)]
        title: Option<String>,
    },
    /// Print or play the morning show briefing.
    Brief {
        #[arg(long)]
        day: Option<String>,
        #[arg(long)]
        play: bool,
        #[arg(long)]
        generate: bool,
    },
    /// Classify an ingested archive item (`noise`, `show`, or `notify`).
    TriageSet {
        source: String,
        id: String,
        decision: String,
        summary: Vec<String>,
    },
    /// Send a plain-text email strictly to the user's own configured address.
    EmailSelf {
        subject: String,
        #[arg(required = true)]
        body: Vec<String>,
    },
    /// List or execute sandboxed skills.
    Skill {
        #[command(subcommand)]
        command: SkillCmd,
    },
    /// List, add or remove requests goggins runs by itself.
    Schedule {
        #[command(subcommand)]
        command: ScheduleCmd,
    },
    /// Run the Builder agent to create a skill or modify code in an isolated worktree.
    Build {
        #[arg(long, default_value = "auto")]
        mode: String,
        #[arg(required = true)]
        need: Vec<String>,
    },
    /// List pending or all sensitive-action approvals.
    Approvals {
        #[arg(long)]
        pending: bool,
    },
    /// Approve a queued sensitive action or gate edit.
    Approve { id: String },
    /// Deny a queued sensitive action or gate edit.
    Deny { id: String },
    /// Append a quick note to today's journal.
    Capture {
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// Send a notification to the user's devices over Tailscale.
    Notify {
        title: String,
        #[arg(required = true)]
        body: Vec<String>,
    },
    /// Ring the user's app with an incoming voice call.
    Call {
        #[arg(required = true)]
        message: Vec<String>,
    },
    #[command(hide = true, name = "_netbridge")]
    Netbridge {
        #[arg(long)]
        egress: PathBuf,
        #[arg(long)]
        daemon_sock: Option<PathBuf>,
        #[arg(long)]
        daemon_addr: Option<String>,
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },
    /// Run the daemon: task worker and HTTP API.
    Serve,
    Ask {
        #[arg(required = true)]
        text: Vec<String>,
    },
    Scout {
        #[arg(required = true)]
        question: Vec<String>,
    },
    Strategist {
        dossier: String,
    },
    /// Capture the user's screen for the running request and print the image's path.
    Screen,
    Activity {
        #[arg(long, default_value_t = 0)]
        since: i64,
    },
    Undo {
        hash: String,
    },
    /// Print the API token for client configuration.
    Token,
    Secret {
        #[command(subcommand)]
        command: Secret,
    },
}

#[derive(Subcommand)]
enum SkillCmd {
    List,
    Run {
        name: String,
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
enum Secret {
    /// Store a credential; the value is read from one line of stdin.
    Set { name: String },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let paths = Paths::from_env()?;
    match cli.command {
        Command::Init => {
            memory::init(&paths)?;
            if !paths.creds.join("api-token.cred").exists() {
                let mut buf = [0u8; 32];
                std::fs::File::open("/dev/urandom")
                    .and_then(|mut f| f.read_exact(&mut buf))
                    .context("reading /dev/urandom")?;
                let token: String = buf.iter().map(|b| format!("{b:02x}")).collect();
                creds::set(&paths, "api-token", &token)?;
            }
        }
        Command::Index => {
            index::update(&paths)?;
        }
        Command::Search { query } => {
            let q = query.join(" ");
            for card in index::search(&paths, &q, 10)? {
                println!("{card}");
            }
        }
        Command::Related { entity } => {
            let name = entity.join(" ");
            match graph::related(&paths, &name)? {
                Some(report) => println!("{}", graph::format_related(&report)),
                None => println!("No graph node matching {name:?}."),
            }
        }
        Command::Facts => {
            let report = graph::facts(&paths, markdown::today_days())?;
            println!("{}", graph::format_facts(&report));
        }
        Command::Ritual { name, nowait } => {
            let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
            let created = request(addr, &token, "POST", &format!("/rituals/{name}"), None)?;
            let id = created["id"].as_str().context("missing job id")?;
            if nowait {
                println!("{id}");
            } else {
                poll_job(addr, &token, id)?;
            }
        }
        Command::Ingest { source } => {
            let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
            let body = json!({ "source": source });
            let res = request(addr, &token, "POST", "/ingest", Some(&body))?;
            println!("{}", serde_json::to_string_pretty(&res)?);
        }
        Command::IngestFile { kind, path, title } => {
            let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
            let resolved = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()?.join(path)
            };
            let body = json!({
                "kind": kind,
                "path": resolved.to_string_lossy(),
                "title": title,
            });
            let res = request(addr, &token, "POST", "/ingest/file", Some(&body))?;
            println!("{}", serde_json::to_string_pretty(&res)?);
        }
        Command::Brief {
            day,
            play,
            generate,
        } => {
            let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
            if generate {
                let created = request(addr, &token, "POST", "/rituals/morning", None)?;
                let id = created["id"].as_str().context("missing job id")?;
                poll_job(addr, &token, id)?;
            }
            let query = day
                .as_deref()
                .map_or_else(String::new, |d| format!("?day={d}"));
            let brief = request(addr, &token, "GET", &format!("/brief{query}"), None)?;
            println!("{}", brief["brief"].as_str().unwrap_or_default());
            if play {
                let local = show::audio_path(&paths, day.as_deref());
                let (wav_path, _tmp) = match local {
                    Some(p) => (p, None),
                    None => {
                        let sep = if query.is_empty() { "?" } else { "&" };
                        let res = request(
                            addr,
                            &token,
                            "GET",
                            &format!("/brief/audio{query}{sep}format=json"),
                            None,
                        )?;
                        let b64 = res["wav"].as_str().context("missing wav payload")?;
                        let bytes = BASE64_STANDARD.decode(b64).context("decoding audio wav")?;
                        let tmp = std::env::temp_dir()
                            .join(format!("goggins-brief-{}.wav", uuid::Uuid::new_v4()));
                        std::fs::write(&tmp, bytes)?;
                        (tmp.clone(), Some(tmp))
                    }
                };
                let play_res = show::play_audio(&wav_path);
                if let Some(tmp) = _tmp {
                    let _ = std::fs::remove_file(tmp);
                }
                play_res?;
            }
        }
        Command::TriageSet {
            source,
            id,
            decision,
            summary,
        } => {
            post_agent(
                "/agents/triage",
                &json!({
                    "source": source,
                    "id": id,
                    "decision": decision,
                    "summary": summary.join(" "),
                }),
            )?;
        }
        Command::EmailSelf { subject, body } => {
            let payload = json!({ "subject": subject, "body": body.join(" ") });
            if std::env::var_os("GOGGINS_TASK_TOKEN").is_some_and(|v| !v.is_empty()) {
                post_agent("/agents/email-self", &payload)?;
            } else {
                let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
                let _ = request(addr, &token, "POST", "/email/self", Some(&payload))?;
                println!("sent");
            }
        }
        Command::Skill { command } => {
            let has_task = std::env::var_os("GOGGINS_TASK_TOKEN").is_some_and(|v| !v.is_empty());
            match command {
                SkillCmd::List => {
                    if has_task {
                        post_agent("/agents/skill/list", &json!({}))?;
                    } else {
                        let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
                        let list = request(addr, &token, "GET", "/skills", None)?;
                        for item in list.as_array().into_iter().flatten() {
                            println!(
                                "{} [{}] — {}",
                                item["name"].as_str().unwrap_or(""),
                                item["sensitivity"].as_str().unwrap_or(""),
                                item["description"].as_str().unwrap_or("")
                            );
                        }
                    }
                }
                SkillCmd::Run { name, args } => {
                    if has_task {
                        post_agent("/agents/skill/run", &json!({ "name": name, "args": args }))?;
                    } else {
                        let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
                        let res = request(
                            addr,
                            &token,
                            "POST",
                            &format!("/skills/{name}/run"),
                            Some(&json!({ "args": args })),
                        )?;
                        if res["status"] == "pending_approval" {
                            println!(
                                "Pending approval {}: {}",
                                res["approval_id"].as_str().unwrap_or(""),
                                res["reason"].as_str().unwrap_or("")
                            );
                        } else {
                            print!("{}", res["stdout"].as_str().unwrap_or(""));
                        }
                    }
                }
            }
        }
        Command::Build { mode, need } => {
            let payload = json!({ "mode": mode, "need": need.join(" ") });
            if std::env::var_os("GOGGINS_TASK_TOKEN").is_some_and(|v| !v.is_empty()) {
                post_agent("/agents/build", &payload)?;
            } else {
                let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
                let res = request(addr, &token, "POST", "/build", Some(&payload))?;
                println!("{}", res["summary"].as_str().unwrap_or(""));
            }
        }
        Command::Approvals { pending } => {
            let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
            let q = if pending { "?pending=true" } else { "" };
            let list = request(addr, &token, "GET", &format!("/approvals{q}"), None)?;
            for a in list.as_array().into_iter().flatten() {
                println!(
                    "{} [{} / {}] {} — {}",
                    a["id"].as_str().unwrap_or(""),
                    a["status"].as_str().unwrap_or(""),
                    a["sensitivity"].as_str().unwrap_or(""),
                    a["title"].as_str().unwrap_or(""),
                    a["detail"].as_str().unwrap_or("")
                );
            }
        }
        Command::Approve { id } => {
            let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
            let res = request(
                addr,
                &token,
                "POST",
                &format!("/approvals/{id}"),
                Some(&json!({ "decision": "approve" })),
            )?;
            println!(
                "{} {}",
                res["status"].as_str().unwrap_or(""),
                res["result"].as_str().unwrap_or("")
            );
        }
        Command::Deny { id } => {
            let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
            let res = request(
                addr,
                &token,
                "POST",
                &format!("/approvals/{id}"),
                Some(&json!({ "decision": "deny" })),
            )?;
            println!("{}", res["status"].as_str().unwrap_or(""));
        }
        Command::Capture { text } => {
            let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
            let res = request(
                addr,
                &token,
                "POST",
                "/capture",
                Some(&json!({ "text": text.join(" ") })),
            )?;
            println!("{}", res["path"].as_str().unwrap_or(""));
        }
        Command::Notify { title, body } => {
            let payload = json!({ "kind": "alert", "title": title, "body": body.join(" ") });
            if std::env::var_os("GOGGINS_TASK_TOKEN").is_some_and(|v| !v.is_empty()) {
                post_agent("/agents/notify", &payload)?;
            } else {
                let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
                let res = request(addr, &token, "POST", "/notify", Some(&payload))?;
                println!("{}", res["id"].as_str().unwrap_or(""));
            }
        }
        Command::Call { message } => {
            let payload = json!({ "kind": "call", "title": "Goggins", "body": message.join(" ") });
            if std::env::var_os("GOGGINS_TASK_TOKEN").is_some_and(|v| !v.is_empty()) {
                post_agent("/agents/notify", &payload)?;
            } else {
                let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
                let res = request(addr, &token, "POST", "/notify", Some(&payload))?;
                println!("{}", res["id"].as_str().unwrap_or(""));
            }
        }
        Command::Netbridge {
            egress,
            daemon_sock,
            daemon_addr,
            cmd,
        } => {
            let daddr = match daemon_addr {
                Some(s) => Some(
                    s.parse::<SocketAddr>()
                        .with_context(|| format!("parsing --daemon-addr {s:?}"))?,
                ),
                None => None,
            };
            let code = net_proxy::run_netbridge(
                &egress,
                daemon_sock.as_deref(),
                daddr,
                Path::new(&cmd[0]),
                &cmd[1..],
            )?;
            std::process::exit(code);
        }
        Command::Serve => {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?
                .block_on(serve::serve(paths, api_addr()?))?;
        }
        Command::Ask { text } => ask(&paths, &text.join(" "))?,
        Command::Scout { question } => {
            post_agent("/agents/scout", &json!({ "question": question.join(" ") }))?;
        }
        Command::Strategist { dossier } => {
            let rel = dossier_arg(&paths, &dossier);
            post_agent("/agents/strategist", &json!({ "dossier": rel }))?;
        }
        Command::Schedule { command } => schedule_cli::run(&paths, command)?,
        Command::Screen => post_agent("/agents/screen", &json!({}))?,
        Command::Activity { since } => print_activity(&paths, since)?,
        Command::Undo { hash } => {
            let (addr, token) = (api_addr()?, creds::api_token(&paths)?);
            let res = request(addr, &token, "POST", &format!("/undo/{hash}"), None)?;
            println!("{}", res["commit"].as_str().unwrap_or_default());
        }
        Command::Token => {
            println!("{}", creds::api_token(&paths)?);
        }
        Command::Secret {
            command: Secret::Set { name },
        } => {
            let mut value = String::new();
            std::io::stdin().read_line(&mut value)?;
            let value = value.trim_end_matches(['\r', '\n']);
            anyhow::ensure!(!value.is_empty(), "empty secret value");
            creds::set(&paths, &name, value)?;
        }
    }
    Ok(())
}
