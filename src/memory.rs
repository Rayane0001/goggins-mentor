use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context;

use crate::paths::Paths;
use crate::scrub::{self, SecretKind};

/// Outcome of committing pending memory changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub hash: Option<String>,
    pub removed: Vec<(PathBuf, usize, SecretKind)>,
    /// The paths the commit changed, relative to the memory root.
    pub files: Vec<String>,
}

const SEED_FILES: &[(&str, &str)] = &[
    ("core.md", "# Core\n"),
    ("commitments.md", "# Commitments\n"),
    ("decisions.md", "# Decisions\n"),
    ("money.md", "# Money\n"),
    ("growth.md", "# Growth\n"),
    ("manual.md", "# Manual\n"),
    ("taxonomy.toml", "[tags]\n"),
];

const SEED_DIRS: &[&str] = &[
    "domains",
    "projects",
    "people",
    "journal",
    "archive",
    "documents",
];

/// Folder in memory where the user's screen is captured for the running request; never committed.
pub const SCREENS: &str = ".screens";

pub fn init(p: &Paths) -> anyhow::Result<()> {
    fs::create_dir_all(&p.memory).with_context(|| format!("creating {}", p.memory.display()))?;

    if !p.memory.join(".git").exists() {
        git(p, &["init"])?;
    }
    git(p, &["config", "user.name", "goggins"])?;
    git(p, &["config", "user.email", "goggins@localhost"])?;

    for &(name, content) in SEED_FILES {
        let path = p.memory.join(name);
        if !path.exists() {
            fs::write(&path, content).with_context(|| format!("writing {}", path.display()))?;
        }
    }

    for &dir in SEED_DIRS {
        let dir_path = p.memory.join(dir);
        fs::create_dir_all(&dir_path)
            .with_context(|| format!("creating {}", dir_path.display()))?;
        let keep = dir_path.join(".gitkeep");
        if !keep.exists() {
            fs::write(&keep, "").with_context(|| format!("writing {}", keep.display()))?;
        }
    }

    if git(p, &["rev-parse", "--verify", "HEAD"]).is_err() {
        git(p, &["add", "-A"])?;
        git(p, &["commit", "-m", "init memory"])?;
    }

    Ok(())
}

/// Scrub changed text files in memory and create a git commit if anything changed.
pub fn commit(p: &Paths, message: &str) -> anyhow::Result<Commit> {
    let status = git(p, &["status", "--porcelain", "-z", "-uall"])?;
    if status.is_empty() {
        return Ok(Commit {
            hash: None,
            removed: Vec::new(),
            files: Vec::new(),
        });
    }

    let mut removed = Vec::new();
    let mut fields = status.split('\0').filter(|s| !s.is_empty());
    while let Some(entry) = fields.next() {
        if entry.len() < 4 {
            continue;
        }
        let xy = &entry.as_bytes()[..2];
        let rel = Path::new(&entry[3..]);
        if xy.contains(&b'R') || xy.contains(&b'C') {
            let _ = fields.next();
        }
        if xy.contains(&b'D') {
            continue;
        }
        let is_text = rel
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e, "md" | "toml"));
        if !is_text {
            continue;
        }

        let full = p.memory.join(rel);
        if !full.is_file() {
            continue;
        }
        let content =
            fs::read_to_string(&full).with_context(|| format!("reading {}", full.display()))?;
        let (scrubbed, file_removed) = scrub::scrub(&content);
        if !file_removed.is_empty() {
            fs::write(&full, scrubbed).with_context(|| format!("writing {}", full.display()))?;
            for (line, kind) in file_removed {
                removed.push((rel.to_path_buf(), line, kind));
            }
        }
    }

    git(p, &["add", "-A"])?;
    if git(p, &["status", "--porcelain", "-z"])?.is_empty() {
        return Ok(Commit {
            hash: None,
            removed,
            files: Vec::new(),
        });
    }

    git(p, &["commit", "-m", message])?;
    let hash = git(p, &["rev-parse", "HEAD"])?.trim().to_string();
    let files = git(p, &["diff-tree", "--no-commit-id", "--name-only", "-r", "-z", &hash])?
        .split('\0')
        .filter(|f| !f.is_empty())
        .map(str::to_owned)
        .collect();
    Ok(Commit {
        hash: Some(hash),
        removed,
        files,
    })
}

/// Why memory refused an undo, as the sentence the app shows.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    Invalid,
    Unknown,
    AlreadyUndone,
    Conflict,
    NothingLeft,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refused::Invalid => "That is not a change goggins made.",
            Refused::Unknown => "goggins has no record of that change.",
            Refused::AlreadyUndone => "That change is already undone.",
            Refused::Conflict => {
                "Later changes edited the same lines, so this one cannot be undone alone. Undo the later ones first."
            }
            Refused::NothingLeft => "Later changes already took this one out, so there is nothing left to undo.",
        })
    }
}

impl std::error::Error for Refused {}

/// Revert an existing commit in memory, aborting cleanly on conflict or failure.
/// Refusals the person can act on are a [`Refused`] inside the error.
pub fn undo(p: &Paths, hash: &str) -> anyhow::Result<String> {
    if !(7..=40).contains(&hash.len())
        || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(Refused::Invalid.into());
    }

    let full = git(
        p,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{hash}^{{commit}}"),
        ],
    )
    .map_err(|_| Refused::Unknown)?;
    let full = full.trim();
    let marker = format!("This reverts commit {full}.");
    if !git(p, &["log", "--format=%H", "-F", "--grep", &marker])?
        .trim()
        .is_empty()
    {
        return Err(Refused::AlreadyUndone.into());
    }

    if let Err(err) = git(p, &["revert", "--no-edit", full]) {
        // Read the outcome from the index, whatever language git speaks: unmerged entries are a
        // conflict (modify/delete too), a clean tree is a revert with nothing left to take out.
        let conflicted = git(p, &["ls-files", "-u"]).is_ok_and(|out| !out.trim().is_empty());
        let clean = git(p, &["status", "--porcelain"]).is_ok_and(|out| out.trim().is_empty());
        let _ = git(p, &["revert", "--abort"]);
        return Err(if conflicted {
            Refused::Conflict.into()
        } else if clean {
            Refused::NothingLeft.into()
        } else {
            err.context(format!("reverting commit {hash}"))
        });
    }

    Ok(git(p, &["rev-parse", "HEAD"])?.trim().to_string())
}

/// Throw away every memory change since the last commit, new files included.
pub fn discard(p: &Paths) -> anyhow::Result<()> {
    git(p, &["reset", "--hard", "HEAD"])?;
    git(p, &["clean", "-fd"])?;
    Ok(())
}

fn git(p: &Paths, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(&p.memory)
        .args(args)
        .output()
        .with_context(|| format!("spawning git {:?}", args))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("git {:?} failed ({}): {}", args, out.status, stderr.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
