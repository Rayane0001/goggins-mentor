use std::path::{Path, PathBuf};

use anyhow::Context;

#[derive(Debug, Clone)]
pub struct Paths {
    pub data: PathBuf,
    pub memory: PathBuf,
    pub index_db: PathBuf,
    pub state_db: PathBuf,
    pub config: PathBuf,
    pub creds: PathBuf,
    pub voice: PathBuf,
    pub shows: PathBuf,
    pub skills: PathBuf,
}

impl Paths {
    /// Agent conversations kept for the sandbox, and files attached to chat messages.
    pub fn sessions(&self) -> PathBuf {
        self.data.join("sessions")
    }

    pub fn attachments(&self) -> PathBuf {
        self.data.join("attachments")
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let data = env_path("GOGGINS_DATA", ".local/share/goggins")?;
        let config = env_path("GOGGINS_CONFIG", ".config/goggins")?;
        let creds = env_path("GOGGINS_CREDS", ".config/goggins/credentials")?;
        Ok(Self {
            memory: data.join("memory"),
            index_db: data.join("index.sqlite"),
            state_db: data.join("goggins.sqlite"),
            voice: data.join("voice"),
            shows: data.join("shows"),
            skills: data.join("skills"),
            data,
            config,
            creds,
        })
    }

    pub fn at(data: &Path, creds: &Path) -> Self {
        Self {
            data: data.to_path_buf(),
            memory: data.join("memory"),
            index_db: data.join("index.sqlite"),
            state_db: data.join("goggins.sqlite"),
            config: creds.parent().unwrap_or(creds).to_path_buf(),
            creds: creds.to_path_buf(),
            voice: data.join("voice"),
            shows: data.join("shows"),
            skills: data.join("skills"),
        }
    }

    pub fn memory_resolved(&self) -> anyhow::Result<PathBuf> {
        std::fs::canonicalize(&self.memory)
            .with_context(|| format!("canonicalizing {}", self.memory.display()))
    }

    /// Resolve a path relative to the memory root, returning `None` if missing or outside memory.
    pub fn memory_file(&self, rel: &str) -> anyhow::Result<Option<PathBuf>> {
        if rel.is_empty() || Path::new(rel).is_absolute() {
            return Ok(None);
        }
        let root = self.memory_resolved()?;
        let Ok(file) = std::fs::canonicalize(root.join(rel)) else {
            return Ok(None);
        };
        if !file.starts_with(&root) || file.starts_with(root.join(".git")) || !file.is_file() {
            return Ok(None);
        }
        Ok(Some(file))
    }
}

fn env_path(var: &str, home_suffix: &str) -> anyhow::Result<PathBuf> {
    if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(v));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(home_suffix))
}
