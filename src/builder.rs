//! Builder agent: creates validated skills and performs worktree-isolated code changes with rollback (invariant 8).

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::agents;
use crate::db::{Approval, Db};
use crate::gate::{self, GateEditDecision, SkillManifest};
use crate::paths::Paths;
use crate::sandbox::{self, Launch, NetworkPolicy};
use crate::skills;

const ROLE_BUILDER: &str = include_str!("../roles/builder.md");
const BUILDER_TIMEOUT: Duration = Duration::from_secs(900);
const CLAUDE_TOOLS: &str = "Bash,Read,Write,Edit,Glob,Grep";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildMode {
    Auto,
    Skill,
    Code,
}

impl BuildMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "skill" => Self::Skill,
            "code" => Self::Code,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BuildOutcome {
    pub summary: String,
    pub approval_id: Option<String>,
    pub deployed: bool,
    pub rolled_back: bool,
}

struct WorktreeGuard {
    repo: PathBuf,
    path: PathBuf,
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        let _ = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["worktree", "remove", "--force"])
            .arg(&self.path)
            .output();
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> anyhow::Result<Self> {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).with_context(|| format!("creating {}", path.display()))?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Run the Builder in either skill mode or worktree-isolated code mode.
pub fn build(
    p: &Paths,
    db: &Db,
    task_id: Option<&str>,
    need: &str,
    mode: BuildMode,
    cancel: &AtomicBool,
) -> anyhow::Result<BuildOutcome> {
    let request_source = match task_id {
        Some(tid) => db
            .task_origin(tid)?
            .map(|(_, s)| s)
            .unwrap_or_else(|| "unknown".into()),
        None => "user".into(),
    };
    let effective = match mode {
        BuildMode::Auto => classify_mode(need),
        other => other,
    };
    let full_rights = gate::full_rights_enabled(db);
    match effective {
        BuildMode::Skill | BuildMode::Auto => build_skill(p, db, task_id, need, full_rights, cancel),
        BuildMode::Code => build_code(p, db, task_id, need, &request_source, full_rights, cancel),
    }
}

fn classify_mode(need: &str) -> BuildMode {
    let l = need.to_ascii_lowercase();
    let code_words = [
        "src/",
        "app/",
        "crates/",
        "roles/",
        "packaging/",
        "daemon",
        "tauri",
        "appimage",
        "apk",
        "android",
        "desktop",
        "rust",
        "frontend",
        "ui",
        "role",
        "prompt",
        "bug",
        "fix",
        "feature",
        "self-improve",
        "improve",
        "refactor",
        "settings",
        "privacy",
        "coordinator",
        "builder",
        "skill runner",
        "goggins code",
        "edit src",
        "modify gate",
        "gate.rs",
    ];
    if code_words.iter().any(|w| l.contains(w))
        || l.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| matches!(w, "app" | "ui" | "apk" | "bug" | "fix" | "role"))
    {
        BuildMode::Code
    } else {
        BuildMode::Skill
    }
}

fn run_builder_agent(
    p: &Paths,
    db: &Db,
    workdir: &Path,
    prompt_body: &str,
    extra_env: Vec<(String, String)>,
    full_rights: bool,
    cancel: &AtomicBool,
) -> anyhow::Result<String> {
    let wd_canon = fs::canonicalize(workdir)
        .with_context(|| format!("canonicalizing {}", workdir.display()))?;
    let wd_s = wd_canon
        .to_str()
        .with_context(|| format!("non-UTF-8 workdir {}", wd_canon.display()))?;
    let mut failures = Vec::new();
    for engine in db.chain("builder")? {
        if cancel.load(Ordering::SeqCst) {
            bail!("Stopped.");
        }
        let label = engine.label();
        if db.cooling(&label)? {
            failures.push(format!("{label}: in cooldown"));
            continue;
        }
        let network = if full_rights {
            NetworkPolicy::Direct
        } else {
            NetworkPolicy::Allowlist {
                hosts: agents::egress_hosts(&engine.subscription),
                daemon_addr: None,
            }
        };
        let launch = if engine.subscription == "claude" {
            let mut l = agents::claude_launch(
                &engine,
                ROLE_BUILDER,
                prompt_body,
                CLAUDE_TOOLS,
                BUILDER_TIMEOUT,
                false,
                network,
                extra_env.clone(),
            );
            l.workdir = Some(wd_canon.clone());
            l.args.extend(["--output-format".into(), "json".into()]);
            l
        } else {
            let (args, settings) = if full_rights {
                let s = json!({ "allowNonWorkspaceAccess": true });
                let prompt = format!("{}\n\nTask:\n{prompt_body}", ROLE_BUILDER.trim_end());
                (
                    vec![
                        "-p".into(),
                        prompt,
                        "--model".into(),
                        engine.model.clone(),
                        "--dangerously-skip-permissions".into(),
                        "--disable-slash-commands".into(),
                        "--print-timeout".into(),
                        "840s".into(),
                        "--settings".into(),
                        s.to_string(),
                    ],
                    s,
                )
            } else {
                let s = json!({
                    "toolPermission": "request-review",
                    "allowNonWorkspaceAccess": false,
                    "permissions": {
                        "allow": [
                            format!("read_file({wd_s})"),
                            format!("write_file({wd_s})"),
                            "command(*)",
                        ]
                    }
                });
                let prompt = format!("{}\n\nTask:\n{prompt_body}", ROLE_BUILDER.trim_end());
                (
                    vec![
                        "-p".into(),
                        prompt,
                        "--model".into(),
                        engine.model.clone(),
                        "--disable-slash-commands".into(),
                        "--print-timeout".into(),
                        "840s".into(),
                        "--settings".into(),
                        s.to_string(),
                    ],
                    s,
                )
            };
            let _ = settings;
            Launch {
                program: agents::program("GOGGINS_AGY", "agy"),
                args,
                timeout: BUILDER_TIMEOUT,
                extra_ro: agents::ssl_cert_ro(),
                memory: false,
                claude: false,
                dbus_secrets: true,
                network,
                workdir: Some(wd_canon.clone()),
                env: extra_env.clone(),
            }
        };
        let out = if full_rights {
            sandbox::run_host(p, &launch, &mut |_| {}, cancel)?
        } else {
            sandbox::run_with(p, &launch, &mut |_| {}, cancel)?
        };
        let res = if engine.subscription == "claude" {
            agents::classify_claude(&out, BUILDER_TIMEOUT)
        } else {
            agents::classify(&out, BUILDER_TIMEOUT)
        };
        match res {
            Ok(ans) => return Ok(ans),
            Err(err) => failures.push(format!("{label}: {err}")),
        }
    }
    bail!("all builder engines failed: {}", failures.join("; "))
}

fn build_skill(
    p: &Paths,
    db: &Db,
    task_id: Option<&str>,
    need: &str,
    full_rights: bool,
    cancel: &AtomicBool,
) -> anyhow::Result<BuildOutcome> {
    skills::init(p)?;
    let work = TempDirGuard::new("goggins-skill-build")?;
    copy_dir_skip_git(&p.skills, work.path())?;

    let prompt = format!(
        "Build a skill in the current directory for this need:\n{need}\n\
         Create `<name>/skill.toml` and its entrypoint script (and `test.sh` when testable offline)."
    );
    let summary = run_builder_agent(
        p,
        db,
        work.path(),
        &prompt,
        vec![("GOGGINS_SKILLS_DIR".into(), work.path().display().to_string())],
        full_rights,
        cancel,
    )?;

    let mut installed = Vec::new();
    for entry in fs::read_dir(work.path())? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !entry.file_type()?.is_dir() {
            continue;
        }
        let skill_dir = entry.path();
        let manifest_path = skill_dir.join("skill.toml");
        if !manifest_path.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&manifest_path)?;
        let manifest: SkillManifest =
            toml::from_str(&raw).with_context(|| format!("parsing {}", manifest_path.display()))?;
        let script_path = skill_dir.join(&manifest.entrypoint);
        let script = fs::read_to_string(&script_path)
            .with_context(|| format!("reading {}", script_path.display()))?;
        let valid = if full_rights {
            gate::validate_manifest_structural(&manifest)
        } else {
            gate::validate_manifest(&manifest, &script)
        };
        valid.map_err(|e| anyhow::anyhow!("rejected skill {name}: {e}"))?;

        let test_sh = skill_dir.join("test.sh");
        if test_sh.is_file() {
            let launch = Launch {
                program: PathBuf::from("sh"),
                args: vec![test_sh.to_string_lossy().into_owned()],
                timeout: Duration::from_secs(60),
                extra_ro: vec![skill_dir.clone()],
                memory: false,
                claude: false,
                dbus_secrets: false,
                network: if full_rights {
                    NetworkPolicy::Direct
                } else {
                    NetworkPolicy::Offline
                },
                workdir: Some(skill_dir.clone()),
                env: Vec::new(),
            };
            let out = if full_rights {
                sandbox::run_host(p, &launch, &mut |_| {}, &AtomicBool::new(false))?
            } else {
                sandbox::run(p, &launch)?
            };
            if out.status != Some(0) || out.timed_out {
                bail!("skill {name} test.sh failed: {}", out.stderr.trim());
            }
        }

        let dst = p.skills.join(&manifest.name);
        if dst.exists() {
            fs::remove_dir_all(&dst)?;
        }
        copy_dir_skip_git(&skill_dir, &dst)?;
        installed.push(manifest.name);
    }

    if installed.is_empty() {
        bail!("builder finished without producing a skill directory containing skill.toml");
    }
    let commit = skills::commit_skills(p, &format!("builder: {}", truncate(need, 60)))?;
    db.log(task_id, "builder", "skill_built", &installed.join(", "))?;
    if let Some(h) = commit {
        db.log(task_id, "skills", "committed", &h)?;
    }
    Ok(BuildOutcome {
        summary: format!("Built skill(s) {}. {summary}", installed.join(", ")),
        approval_id: None,
        deployed: true,
        rolled_back: false,
    })
}

pub fn repo_root() -> PathBuf {
    std::env::var_os("GOGGINS_REPO")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

fn worktree_path(repo: &Path) -> PathBuf {
    repo.parent()
        .unwrap_or_else(|| Path::new("/tmp"))
        .join(format!(".goggins-wt-{}", uuid::Uuid::new_v4()))
}

fn build_code(
    p: &Paths,
    db: &Db,
    task_id: Option<&str>,
    need: &str,
    request_source: &str,
    full_rights: bool,
    cancel: &AtomicBool,
) -> anyhow::Result<BuildOutcome> {
    let repo = repo_root();
    let wt_path = worktree_path(&repo);
    git(&repo, &["worktree", "add", "--detach", &wt_path.to_string_lossy(), "HEAD"])?;
    let _wt = WorktreeGuard {
        repo: repo.clone(),
        path: wt_path.clone(),
    };

    let prompt = format!(
        "Implement this repository change in the current worktree:\n{need}\n\
         Keep changes clean and leave tests passing."
    );
    let summary = run_builder_agent(p, db, &wt_path, &prompt, Vec::new(), full_rights, cancel)?;

    let (changed, patch) = collect_worktree_diff(&wt_path)?;
    if changed.is_empty() {
        return Ok(BuildOutcome {
            summary: format!("No code changes made. {summary}"),
            approval_id: None,
            deployed: false,
            rolled_back: false,
        });
    }

    if !full_rights {
        match gate::evaluate_code_diff(&changed, request_source) {
            GateEditDecision::Refuse { files } => {
                let list = files.join(", ");
                db.log(task_id, "gate", "refused_gate_edit", &list)?;
                bail!("Refused: protected gate files ({list}) cannot be modified from an automated or external trigger.");
            }
            GateEditDecision::RequireApproval { files } => {
                let list = files.join(", ");
                let payload = json!({
                    "repo": repo.display().to_string(),
                    "patch": patch,
                    "files": files,
                    "need": need,
                })
                .to_string();
                let id = db.create_approval(
                    task_id,
                    "gate_edit",
                    "account",
                    "Approve gate code edit",
                    &format!("Protected files: {list}. Need: {need}"),
                    &payload,
                )?;
                db.log(task_id, "gate", "queued_gate_edit", &id)?;
                return Ok(BuildOutcome {
                    summary: format!("Approval {id} required to edit gate files: {list}"),
                    approval_id: Some(id),
                    deployed: false,
                    rolled_back: false,
                });
            }
            GateEditDecision::NoGateFiles => {}
        }
    }

    verify_and_deploy(&repo, &wt_path, need, &changed, &patch, db, task_id, &summary)
}

/// Apply an approved `gate_edit` approval in a fresh worktree and verify/deploy it.
pub fn apply_approved_gate_edit(
    _p: &Paths,
    db: &Db,
    approval: &Approval,
) -> anyhow::Result<Approval> {
    let v: Value = serde_json::from_str(&approval.payload).context("parsing gate approval payload")?;
    let repo = PathBuf::from(v["repo"].as_str().context("missing repo")?);
    let patch = v["patch"].as_str().context("missing patch")?;
    let need = v["need"].as_str().unwrap_or("approved gate edit");
    let files: Vec<String> = v["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_owned))
        .collect();

    let wt_path = worktree_path(&repo);
    git(&repo, &["worktree", "add", "--detach", &wt_path.to_string_lossy(), "HEAD"])?;
    let _wt = WorktreeGuard {
        repo: repo.clone(),
        path: wt_path.clone(),
    };
    apply_patch(&wt_path, patch)?;

    let outcome = verify_and_deploy(
        &repo,
        &wt_path,
        need,
        &files,
        patch,
        db,
        approval.task_id.as_deref(),
        "approved gate edit",
    )?;
    let status = if outcome.deployed { "executed" } else { "failed" };
    db.set_approval_status(&approval.id, status, Some(&outcome.summary))?;
    db.get_approval(&approval.id)?
        .context("approval vanished after update")
}

fn run_shell_cmd(wt: &Path, cmd: &str, extra_env: &[(&str, &Path)]) -> anyhow::Result<std::process::Output> {
    let under_systemd = std::env::var_os("INVOCATION_ID").is_some_and(|v| !v.is_empty());
    if under_systemd {
        let mut c = Command::new("systemd-run");
        c.args(["--user", "--scope", "--quiet", "--", "sh", "-c", cmd])
            .current_dir(wt);
        for (k, v) in extra_env {
            c.env(k, v);
        }
        if let Ok(out) = c.output() {
            return Ok(out);
        }
    }
    let mut c = Command::new("sh");
    c.args(["-c", cmd]).current_dir(wt);
    for (k, v) in extra_env {
        c.env(k, v);
    }
    c.output().with_context(|| format!("running shell command: {cmd}"))
}

fn newest_file_with_ext(dir: &Path, ext: &str) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in walkdir::WalkDir::new(dir).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some(ext) {
            continue;
        }
        let mtime = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _)| mtime >= *t) {
            best = Some((mtime, path.to_path_buf()));
        }
    }
    best.map(|(_, p)| p)
}

#[allow(clippy::too_many_arguments)]
fn verify_and_deploy(
    repo: &Path,
    wt: &Path,
    need: &str,
    changed: &[String],
    patch: &str,
    db: &Db,
    task_id: Option<&str>,
    builder_summary: &str,
) -> anyhow::Result<BuildOutcome> {
    // 1. Tests in isolated worktree.
    let test_out = if let Ok(cmd) = std::env::var("GOGGINS_BUILDER_TEST_CMD")
        && !cmd.trim().is_empty()
    {
        run_shell_cmd(wt, &cmd, &[])?
    } else {
        run_shell_cmd(wt, "cargo test", &[])?
    };
    if !test_out.status.success() {
        db.log(task_id, "builder", "rollback", "tests failed")?;
        return Ok(BuildOutcome {
            summary: format!("Rolled back: tests failed. {}", String::from_utf8_lossy(&test_out.stderr).trim()),
            approval_id: None,
            deployed: false,
            rolled_back: true,
        });
    }

    // 2. Daemon build & /health probe when Rust or role files changed (or override command is set).
    let rust_changed = changed
        .iter()
        .any(|f| f.ends_with(".rs") || f == "Cargo.toml" || f == "Cargo.lock" || f.starts_with("roles/"));
    let build_override = std::env::var("GOGGINS_BUILDER_BUILD_CMD")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let candidate_bin = wt.join("target/release/goggins");
    let mut built_candidate = false;
    if rust_changed || build_override.is_some() {
        if let Some(parent) = candidate_bin.parent() {
            fs::create_dir_all(parent)?;
        }
        let build_out = match build_override {
            Some(cmd) => run_shell_cmd(wt, &cmd, &[("GOGGINS_CANDIDATE_BIN", &candidate_bin)])?,
            None => run_shell_cmd(wt, "cargo build --release", &[])?,
        };
        if !build_out.status.success() || !candidate_bin.is_file() {
            db.log(task_id, "builder", "rollback", "build failed")?;
            return Ok(BuildOutcome {
                summary: "Rolled back: build failed.".into(),
                approval_id: None,
                deployed: false,
                rolled_back: true,
            });
        }
        if !health_probe(&candidate_bin) {
            db.log(task_id, "builder", "rollback", "health check failed")?;
            return Ok(BuildOutcome {
                summary: "Rolled back: candidate binary failed /health check.".into(),
                approval_id: None,
                deployed: false,
                rolled_back: true,
            });
        }
        built_candidate = true;
    }

    // 3. App UI checks, Desktop AppImage, and Android APK when app/ or crates/wake/ changed.
    let app_changed = changed
        .iter()
        .any(|f| f.starts_with("app/") || f.starts_with("crates/wake/"));
    let app_override = std::env::var("GOGGINS_BUILDER_APP_CMD")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let mut candidate_app: Option<PathBuf> = None;
    let mut candidate_apk: Option<PathBuf> = None;
    if app_changed || app_override.is_some() {
        match app_override {
            Some(cmd) => {
                let staged_app = wt.join("target/candidate.AppImage");
                let staged_apk = wt.join("target/candidate.apk");
                if let Some(parent) = staged_app.parent() {
                    fs::create_dir_all(parent)?;
                }
                let app_out = run_shell_cmd(
                    wt,
                    &cmd,
                    &[
                        ("GOGGINS_CANDIDATE_APP", &staged_app),
                        ("GOGGINS_CANDIDATE_APK", &staged_apk),
                    ],
                )?;
                if !app_out.status.success() {
                    db.log(task_id, "builder", "rollback", "app build failed")?;
                    return Ok(BuildOutcome {
                        summary: "Rolled back: app build or UI checks failed.".into(),
                        approval_id: None,
                        deployed: false,
                        rolled_back: true,
                    });
                }
                if staged_app.is_file() {
                    candidate_app = Some(staged_app);
                }
                if staged_apk.is_file() {
                    candidate_apk = Some(staged_apk);
                }
            }
            None => {
                let shots = TempDirGuard::new("goggins-builder-shots")?;
                let ui_cmd = "node app/tests/ui.mjs && node app/tests/chat.mjs && node app/tests/voice.mjs && node app/tests/speak.mjs && node app/tests/phase5.mjs && node app/tests/agent.mjs && GOGGINS_BIN=target/release/goggins node app/tests/devices.mjs";
                let ui_out = run_shell_cmd(wt, ui_cmd, &[("GOGGINS_SHOTS", shots.path())])?;
                if !ui_out.status.success() {
                    db.log(task_id, "builder", "rollback", "ui tests failed")?;
                    return Ok(BuildOutcome {
                        summary: format!(
                            "Rolled back: UI checks failed. {}",
                            String::from_utf8_lossy(&ui_out.stderr).trim()
                        ),
                        approval_id: None,
                        deployed: false,
                        rolled_back: true,
                    });
                }
                let app_out = run_shell_cmd(wt, "distrobox enter tauri-dev -- app/build-appimage.sh", &[])?;
                if !app_out.status.success() {
                    db.log(task_id, "builder", "rollback", "appimage build failed")?;
                    return Ok(BuildOutcome {
                        summary: "Rolled back: AppImage build failed.".into(),
                        approval_id: None,
                        deployed: false,
                        rolled_back: true,
                    });
                }
                candidate_app = newest_file_with_ext(
                    &wt.join("app/src-tauri/target/release/bundle/appimage"),
                    "AppImage",
                );
                let skip_apk = std::env::var("GOGGINS_BUILDER_SKIP_APK")
                    .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                let android_dir = wt.join("app/src-tauri/gen/android");
                if android_dir.is_dir() && !skip_apk {
                    let _ = fs::remove_dir_all(android_dir.join(".gradle/configuration-cache"));
                    let apk_cmd = "distrobox enter tauri-dev -- bash -lc '. ~/.local/share/tauri-dev/env.sh && export RUSTC_WRAPPER= CARGO_BUILD_RUSTC_WRAPPER= RUSTFLAGS= && cd app/src-tauri && cargo tauri android build --debug --apk --target aarch64'";
                    let apk_out = run_shell_cmd(wt, apk_cmd, &[])?;
                    if !apk_out.status.success() {
                        db.log(task_id, "builder", "rollback", "apk build failed")?;
                        return Ok(BuildOutcome {
                            summary: "Rolled back: Android APK build failed.".into(),
                            approval_id: None,
                            deployed: false,
                            rolled_back: true,
                        });
                    }
                    candidate_apk = newest_file_with_ext(
                        &android_dir.join("app/build/outputs/apk"),
                        "apk",
                    );
                }
            }
        }
    }

    // 4. Commit patch to main repo (never staging goggins.apk) and swap installed artifacts atomically.
    apply_patch(repo, patch)?;
    git(repo, &["add", "-A", "--", ":!goggins.apk"])?;
    git(repo, &["commit", "-m", &format!("builder: {}", truncate(need, 60))])?;
    let commit = git(repo, &["rev-parse", "HEAD"])?.trim().to_string();

    let install_bin_override = std::env::var_os("GOGGINS_INSTALL_BIN").filter(|v| !v.is_empty());
    if built_candidate {
        let install_target = install_bin_override
            .clone()
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join(".local/bin/goggins"))
                    .filter(|p| p.exists())
            });
        if let Some(target) = install_target {
            if let Err(e) = swap_binary(&candidate_bin, &target) {
                let _ = git(repo, &["revert", "--no-edit", &commit]);
                db.log(task_id, "builder", "rollback", &format!("swap failed: {e:#}"))?;
                return Ok(BuildOutcome {
                    summary: format!("Rolled back: binary swap failed: {e:#}"),
                    approval_id: None,
                    deployed: false,
                    rolled_back: true,
                });
            }
            if install_bin_override.is_none()
                && std::env::var_os("INVOCATION_ID").is_some_and(|v| !v.is_empty())
            {
                let _ = Command::new("systemd-run")
                    .args([
                        "--user",
                        "--on-active=2s",
                        "systemctl",
                        "--user",
                        "restart",
                        "goggins",
                    ])
                    .spawn();
            }
        }
    }

    if let Some(ref app_bin) = candidate_app {
        let app_target = std::env::var_os("GOGGINS_INSTALL_APP")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin/goggins-app"))
            });
        if let Some(target) = app_target {
            if let Err(e) = swap_binary(app_bin, &target) {
                let _ = git(repo, &["revert", "--no-edit", &commit]);
                db.log(task_id, "builder", "rollback", &format!("app swap failed: {e:#}"))?;
                return Ok(BuildOutcome {
                    summary: format!("Rolled back: AppImage swap failed: {e:#}"),
                    approval_id: None,
                    deployed: false,
                    rolled_back: true,
                });
            }
        }
    }

    if let Some(ref apk_file) = candidate_apk {
        let apk_target = std::env::var_os("GOGGINS_INSTALL_APK")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| repo.join("goggins.apk"));
        if let Err(e) = swap_binary(apk_file, &apk_target) {
            let _ = git(repo, &["revert", "--no-edit", &commit]);
            db.log(task_id, "builder", "rollback", &format!("apk swap failed: {e:#}"))?;
            return Ok(BuildOutcome {
                summary: format!("Rolled back: APK swap failed: {e:#}"),
                approval_id: None,
                deployed: false,
                rolled_back: true,
            });
        }
    }

    db.log(task_id, "builder", "deployed", &commit)?;
    Ok(BuildOutcome {
        summary: format!("Deployed commit {commit}. {builder_summary}"),
        approval_id: None,
        deployed: true,
        rolled_back: false,
    })
}

fn swap_binary(candidate: &Path, target: &Path) -> anyhow::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let prev = target.with_extension("prev");
    let staged = target.with_extension("new");
    if target.exists() {
        fs::copy(target, &prev).with_context(|| format!("backing up {}", target.display()))?;
    }
    fs::copy(candidate, &staged).with_context(|| format!("staging {}", staged.display()))?;
    fs::rename(&staged, target).with_context(|| format!("swapping {}", target.display()))?;
    Ok(())
}

fn health_probe(bin: &Path) -> bool {
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        return false;
    };
    let Ok(addr) = listener.local_addr() else {
        return false;
    };
    drop(listener);
    let Ok(dir) = TempDirGuard::new("goggins-health-probe") else {
        return false;
    };
    let Ok(child) = Command::new(bin)
        .arg("serve")
        .env("GOGGINS_DATA", dir.path().join("data"))
        .env("GOGGINS_CREDS", dir.path().join("creds"))
        .env("GOGGINS_ADDR", addr.to_string())
        .env("GOGGINS_TOKEN", "health-probe-token")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let _guard = ChildGuard(child);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(mut s) = TcpStream::connect(addr) {
            let _ = write!(
                s,
                "GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
            );
            let mut resp = String::new();
            if s.read_to_string(&mut resp).is_ok()
                && resp.starts_with("HTTP/1.1 200")
                && resp.trim_end().ends_with("ok")
            {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn collect_worktree_diff(wt: &Path) -> anyhow::Result<(Vec<String>, String)> {
    let status = git(wt, &["status", "--porcelain", "-z", "-uall"])?;
    if status.is_empty() {
        return Ok((Vec::new(), String::new()));
    }
    let mut files = Vec::new();
    let mut fields = status.split('\0').filter(|s| !s.is_empty());
    while let Some(entry) = fields.next() {
        if entry.len() < 4 {
            continue;
        }
        let xy = entry.as_bytes();
        let path = entry[3..].to_string();
        if xy[0] == b'R' || xy[0] == b'C' {
            let _ = fields.next();
        }
        files.push(path);
    }
    files.sort();
    files.dedup();
    git(wt, &["add", "-A"])?;
    let patch = git(wt, &["diff", "--cached", "HEAD"])?;
    Ok((files, patch))
}

fn apply_patch(repo: &Path, patch: &str) -> anyhow::Result<()> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["apply", "--whitespace=nowarn", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawning git apply")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(patch.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("git apply failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

fn copy_dir_skip_git(src: &Path, dst: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if entry.file_type()?.is_dir() {
            copy_dir_skip_git(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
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
