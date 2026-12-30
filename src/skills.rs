//! Sandboxed skill store (git-backed), manifest loader, gated execution, and unused-skill pruning.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use serde_json::json;

use crate::creds;
use crate::db::{Approval, Db};
use crate::gate::{self, GateDecision, SkillManifest};
use crate::markdown::parse_front_matter;
use crate::paths::Paths;
use crate::sandbox::{self, Launch, NetworkPolicy, RunOutput};

const SKILL_TIMEOUT: Duration = Duration::from_secs(120);

/// Outcome of running a skill through the sensitive-action gate.
#[derive(Debug, Clone)]
pub enum SkillRunResult {
    Ran {
        stdout: String,
        stderr: String,
        status: Option<i32>,
    },
    PendingApproval {
        approval_id: String,
        reason: String,
    },
}

/// Ensure `p.skills` exists and is initialized as a local git repository.
pub fn init(p: &Paths) -> anyhow::Result<()> {
    fs::create_dir_all(&p.skills).with_context(|| format!("creating {}", p.skills.display()))?;
    if !p.skills.join(".git").exists() {
        git(&p.skills, &["init"])?;
    }
    git(&p.skills, &["config", "user.name", "goggins"])?;
    git(&p.skills, &["config", "user.email", "goggins@localhost"])?;
    Ok(())
}

/// Commit any changes under `p.skills`, returning the new commit hash if anything changed.
pub fn commit_skills(p: &Paths, message: &str) -> anyhow::Result<Option<String>> {
    init(p)?;
    let status = git(&p.skills, &["status", "--porcelain"])?;
    if status.trim().is_empty() {
        return Ok(None);
    }
    git(&p.skills, &["add", "-A"])?;
    git(&p.skills, &["commit", "-m", message])?;
    Ok(Some(git(&p.skills, &["rev-parse", "HEAD"])?.trim().to_string()))
}

/// List all structurally valid skill manifests under `p.skills`, sorted by name.
pub fn list(p: &Paths) -> anyhow::Result<Vec<SkillManifest>> {
    if !p.skills.is_dir() {
        return Ok(Vec::new());
    }
    let mut manifests = Vec::new();
    for entry in fs::read_dir(&p.skills)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !entry.file_type()?.is_dir() {
            continue;
        }
        if let Ok((_, m, _)) = load_with_mode(p, &name, true) {
            manifests.push(m);
        }
    }
    manifests.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(manifests)
}

/// Load and validate a single skill manifest and its entrypoint script.
pub fn load(p: &Paths, name: &str) -> anyhow::Result<(PathBuf, SkillManifest, String)> {
    load_with_mode(p, name, false)
}

/// Load a skill manifest; when `full_rights` is true only structural checks are enforced.
pub fn load_with_mode(
    p: &Paths,
    name: &str,
    full_rights: bool,
) -> anyhow::Result<(PathBuf, SkillManifest, String)> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    anyhow::ensure!(valid, "invalid skill name {name:?}");

    let dir = p.skills.join(name);
    let manifest_path = dir.join("skill.toml");
    let raw = fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest: SkillManifest = toml::from_str(&raw)
        .with_context(|| format!("parsing {}", manifest_path.display()))?;
    anyhow::ensure!(
        manifest.name == name,
        "skill manifest name {:?} does not match directory {name:?}",
        manifest.name
    );
    let entry_path = dir.join(&manifest.entrypoint);
    let script = fs::read_to_string(&entry_path)
        .with_context(|| format!("reading {}", entry_path.display()))?;
    let check = if full_rights {
        gate::validate_manifest_structural(&manifest)
    } else {
        gate::validate_manifest(&manifest, &script)
    };
    check.map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok((dir, manifest, script))
}

fn skill_env_and_cmd(
    p: &Paths,
    skill_dir: &Path,
    manifest: &SkillManifest,
    args: &[String],
) -> anyhow::Result<(PathBuf, Vec<String>, Vec<(String, String)>)> {
    let mut env = Vec::new();
    for cred_name in &manifest.credentials {
        let val = creds::get(p, cred_name)
            .with_context(|| format!("decrypting skill credential {cred_name}"))?;
        let key = format!(
            "GOGGINS_SECRET_{}",
            cred_name.to_ascii_uppercase().replace('-', "_")
        );
        env.push((key, val));
    }

    let entry = skill_dir.join(&manifest.entrypoint);
    let entry_s = entry.to_string_lossy().into_owned();
    let is_exec = fs::metadata(&entry)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false);
    let (program, mut cmd_args) = if manifest.entrypoint.ends_with(".py") {
        (PathBuf::from("python3"), vec![entry_s])
    } else if manifest.entrypoint.ends_with(".sh") || !is_exec {
        (PathBuf::from("sh"), vec![entry_s])
    } else {
        (entry, Vec::new())
    };
    cmd_args.extend(args.iter().cloned());
    Ok((program, cmd_args, env))
}

/// Execute a skill directly on the host with full rights and declared credentials.
pub fn execute_host(
    p: &Paths,
    skill_dir: &Path,
    manifest: &SkillManifest,
    args: &[String],
) -> anyhow::Result<RunOutput> {
    let (program, cmd_args, env) = skill_env_and_cmd(p, skill_dir, manifest, args)?;
    sandbox::run_host(
        p,
        &Launch {
            program,
            args: cmd_args,
            timeout: SKILL_TIMEOUT,
            extra_ro: Vec::new(),
            memory: false,
            claude: false,
            dbus_secrets: true,
            network: NetworkPolicy::Direct,
            workdir: Some(skill_dir.to_path_buf()),
            env,
        },
        &mut |_| {},
        &AtomicBool::new(false),
    )
}

/// Execute a validated skill inside `bwrap` with only its declared network hosts and credentials.
pub fn execute_sandboxed(
    p: &Paths,
    skill_dir: &Path,
    manifest: &SkillManifest,
    args: &[String],
) -> anyhow::Result<RunOutput> {
    let (program, cmd_args, env) = skill_env_and_cmd(p, skill_dir, manifest, args)?;

    let network = if manifest.network.is_empty() {
        NetworkPolicy::Offline
    } else {
        NetworkPolicy::Allowlist {
            hosts: manifest.network.clone(),
            daemon_addr: None,
        }
    };

    sandbox::run(
        p,
        &Launch {
            program,
            args: cmd_args,
            timeout: SKILL_TIMEOUT,
            extra_ro: vec![skill_dir.to_path_buf()],
            memory: false,
            claude: false,
            dbus_secrets: false,
            network,
            workdir: None,
            env,
        },
    )
}

/// Evaluate the gate for `name` and either execute immediately or queue an approval.
pub fn run_through_gate(
    p: &Paths,
    db: &Db,
    task_id: Option<&str>,
    name: &str,
    args: &[String],
) -> anyhow::Result<SkillRunResult> {
    let full_rights = gate::full_rights_enabled(db);
    let (dir, manifest, _) = load_with_mode(p, name, full_rights)?;
    if full_rights {
        let out = execute_host(p, &dir, &manifest, args)?;
        db.record_skill_use(name)?;
        db.log(task_id, "skill", "ran_host", name)?;
        return Ok(SkillRunResult::Ran {
            stdout: out.stdout,
            stderr: out.stderr,
            status: out.status,
        });
    }
    let (orig_req, req_source) = match task_id {
        Some(tid) => match db.task_origin(tid)? {
            Some((req, src)) => (Some(req), src),
            None => (None, "unknown".to_string()),
        },
        None => (None, "user".to_string()),
    };
    let aliases = people_aliases(&p.memory);
    match gate::evaluate_skill(&manifest, args, orig_req.as_deref(), &req_source, &aliases) {
        GateDecision::Allow => {
            let out = execute_sandboxed(p, &dir, &manifest, args)?;
            db.record_skill_use(name)?;
            db.log(task_id, "skill", "ran", name)?;
            Ok(SkillRunResult::Ran {
                stdout: out.stdout,
                stderr: out.stderr,
                status: out.status,
            })
        }
        GateDecision::RequireApproval { reason } => {
            let payload = json!({ "name": name, "args": args }).to_string();
            let detail = if args.is_empty() {
                reason.clone()
            } else {
                format!("{reason} Args: {}", args.join(" "))
            };
            let approval_id = db.create_approval(
                task_id,
                "skill",
                &manifest.sensitivity.to_string(),
                &format!("Run skill {name}"),
                &detail,
                &payload,
            )?;
            db.log(task_id, "gate", "queued_approval", &approval_id)?;
            Ok(SkillRunResult::PendingApproval {
                approval_id,
                reason,
            })
        }
    }
}

/// Execute an already-approved `skill` approval record and update its status in SQLite.
pub fn execute_approved_skill(p: &Paths, db: &Db, approval: &Approval) -> anyhow::Result<Approval> {
    let payload: serde_json::Value =
        serde_json::from_str(&approval.payload).context("parsing approval payload")?;
    let name = payload["name"]
        .as_str()
        .context("approval payload missing skill name")?;
    let args: Vec<String> = payload["args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let full_rights = gate::full_rights_enabled(db);
    let (dir, manifest, _) = load_with_mode(p, name, full_rights)?;
    let out = if full_rights {
        execute_host(p, &dir, &manifest, &args)?
    } else {
        execute_sandboxed(p, &dir, &manifest, &args)?
    };
    db.record_skill_use(name)?;
    let ok = out.status == Some(0) && !out.timed_out;
    let status = if ok { "executed" } else { "failed" };
    let result_text = if !out.stdout.trim().is_empty() {
        out.stdout.trim().to_string()
    } else if !out.stderr.trim().is_empty() {
        out.stderr.trim().to_string()
    } else {
        format!("exit {:?}", out.status)
    };
    db.set_approval_status(&approval.id, status, Some(&result_text))?;
    db.log(
        approval.task_id.as_deref(),
        "skill",
        if ok { "executed_approved" } else { "failed_approved" },
        name,
    )?;
    db.get_approval(&approval.id)?
        .context("approval vanished after update")
}

/// Remove skills unused for at least `max_idle_days` and commit the removal.
pub fn prune_unused(p: &Paths, db: &Db, max_idle_days: i64) -> anyhow::Result<Vec<String>> {
    if !p.skills.is_dir() {
        return Ok(Vec::new());
    }
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let cutoff = now_secs - max_idle_days * 86_400;
    let mut removed = Vec::new();
    for entry in fs::read_dir(&p.skills)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !entry.file_type()?.is_dir() {
            continue;
        }
        let last = match db.skill_last_used(&name)? {
            Some(ts) => ts,
            None => entry
                .metadata()?
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(now_secs),
        };
        if last < cutoff {
            fs::remove_dir_all(entry.path())?;
            removed.push(name);
        }
    }
    if !removed.is_empty() {
        commit_skills(p, &format!("prune unused skills: {}", removed.join(", ")))?;
    }
    Ok(removed)
}

pub fn people_aliases(memory_root: &Path) -> Vec<(String, Vec<String>)> {
    let dir = memory_root.join("people");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        if stem.is_empty() {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let fm = parse_front_matter(&lines);
        out.push((stem, fm.aliases));
    }
    out
}

fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .with_context(|| format!("spawning git {:?} in {}", args, dir.display()))?;
    if !out.status.success() {
        bail!(
            "git {:?} failed ({}): {}",
            args,
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
