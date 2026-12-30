//! Local Parakeet Ultra int8 ONNX model presence, per-file SHA-256 verification, and atomic install.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::VoiceError;

pub const MODEL_DIR_NAME: &str = "parakeet-tdt-0.6b-v3-ultra-int8";
pub const LEGACY_MODEL_DIR_NAME: &str = "parakeet-tdt-0.6b-v3-int8";
pub const LEGACY_SHA_FILE: &str = "model.sha256";
pub const MODEL_COMMIT: &str = "b27f93c2238aa35e138996c005a62f1e8430f801";
pub const MODEL_BASE_URL: &str =
    "https://huggingface.co/Olicorne/parakeet-tdt-0.6b-v3-ultra-onnx/resolve/b27f93c2238aa35e138996c005a62f1e8430f801";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelFile {
    pub local_name: &'static str,
    pub remote_path: &'static str,
    pub sha256: &'static str,
    pub size: u64,
}

pub const MODEL_FILES: &[ModelFile] = &[
    ModelFile {
        local_name: "encoder-model.int8.onnx",
        remote_path: "int8/encoder-model.int8.onnx",
        sha256: "714047d70be4b612dce02e0ab2f9e0d6552f78adc421f408d154070796bc2dcf",
        size: 649_431_593,
    },
    ModelFile {
        local_name: "decoder_joint-model.int8.onnx",
        remote_path: "int8/decoder_joint-model.int8.onnx",
        sha256: "667ffde2242a560923cba6bc7f69ef03d736f8a36ca9588f2e6f9fa818cf2fc1",
        size: 18_203_490,
    },
    ModelFile {
        local_name: "nemo128.onnx",
        remote_path: "nemo128.onnx",
        sha256: "a9fde1486ebfcc08f328d75ad4610c67835fea58c73ba57e3209a6f6cf019e9f",
        size: 139_764,
    },
    ModelFile {
        local_name: "vocab.txt",
        remote_path: "vocab.txt",
        sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
        size: 93_939,
    },
    ModelFile {
        local_name: "config.json",
        remote_path: "config.json",
        sha256: "666903c76b9798caf2c210afd4f6cd60b08a8dbf9800ec8d7a3bc0d2148ac466",
        size: 97,
    },
];

const LEGACY_REQUIRED_FILES: &[&str] = &[
    "encoder-model.int8.onnx",
    "decoder_joint-model.int8.onnx",
    "nemo128.onnx",
    "vocab.txt",
];

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
static ACTIVE_DOWNLOADS: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ModelStatus {
    Missing,
    Downloading { percent: u8 },
    UpgradeAvailable,
    Ready,
}

fn dl_err(e: impl std::fmt::Display) -> VoiceError {
    VoiceError::Download(e.to_string())
}

fn temp_path(dir: &Path, kind: &str) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".{MODEL_DIR_NAME}.{kind}.{}.{seq}", std::process::id()))
}

pub fn model_path(dir: &Path) -> PathBuf {
    dir.join(MODEL_DIR_NAME)
}

pub fn legacy_model_path(dir: &Path) -> PathBuf {
    dir.join(LEGACY_MODEL_DIR_NAME)
}

fn has_ultra_files(model_dir: &Path) -> bool {
    MODEL_FILES.iter().all(|f| model_dir.join(f.local_name).is_file())
}

fn has_legacy_files(model_dir: &Path) -> bool {
    LEGACY_REQUIRED_FILES.iter().all(|name| model_dir.join(name).is_file())
}

/// Returns the usable model directory on disk (Ultra first, or legacy v3 until upgraded).
pub fn active_model_path(dir: &Path) -> Option<PathBuf> {
    let ultra = model_path(dir);
    if has_ultra_files(&ultra) {
        return Some(ultra);
    }
    let legacy = legacy_model_path(dir);
    has_legacy_files(&legacy).then_some(legacy)
}

pub fn model_status(dir: &Path) -> ModelStatus {
    if ACTIVE_DOWNLOADS.lock().is_ok_and(|a| a.contains(dir)) {
        return ModelStatus::Downloading { percent: 0 };
    }
    if has_ultra_files(&model_path(dir)) {
        ModelStatus::Ready
    } else if has_legacy_files(&legacy_model_path(dir)) {
        ModelStatus::UpgradeAvailable
    } else {
        ModelStatus::Missing
    }
}

struct ActiveDownloadGuard(PathBuf);

impl ActiveDownloadGuard {
    fn acquire(dir: &Path) -> Result<Self, VoiceError> {
        let mut active = ACTIVE_DOWNLOADS.lock().map_err(|_| dl_err("download state lock poisoned"))?;
        if !active.insert(dir.to_path_buf()) {
            return Err(dl_err("model download already in progress"));
        }
        Ok(Self(dir.to_path_buf()))
    }
}

impl Drop for ActiveDownloadGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE_DOWNLOADS.lock() {
            active.remove(&self.0);
        }
    }
}

struct TempCleanup(Vec<PathBuf>);

impl Drop for TempCleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            if p.is_dir() {
                let _ = fs::remove_dir_all(p);
            } else if p.exists() {
                let _ = fs::remove_file(p);
            }
        }
    }
}

fn clean_stale_temps(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let prefixes = [format!(".{MODEL_DIR_NAME}."), format!(".{LEGACY_MODEL_DIR_NAME}.")];
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if prefixes.iter().any(|p| name.starts_with(p)) {
            let p = entry.path();
            let _ = if p.is_dir() { fs::remove_dir_all(p) } else { fs::remove_file(p) };
        }
    }
}

fn install_stage_atomically(dir: &Path, stage_dir: &Path) -> Result<(), VoiceError> {
    let dest = model_path(dir);
    let backup = temp_path(dir, "old");

    if dest.exists() {
        fs::rename(&dest, &backup).map_err(dl_err)?;
    }
    if let Err(e) = fs::rename(stage_dir, &dest) {
        if backup.exists() {
            let _ = fs::rename(&backup, &dest);
        }
        return Err(dl_err(format!("failed to install speech model: {e}")));
    }
    if backup.exists() {
        let _ = fs::remove_dir_all(&backup);
    }
    let legacy = legacy_model_path(dir);
    if legacy.exists() {
        let _ = fs::remove_dir_all(&legacy);
    }
    let legacy_sha = dir.join(LEGACY_SHA_FILE);
    if legacy_sha.exists() {
        let _ = fs::remove_file(&legacy_sha);
    }
    Ok(())
}

async fn stream_verified_file(
    client: &reqwest::Client,
    url: &str,
    dest_path: &Path,
    expected_sha256: &str,
    on_bytes: &mut impl FnMut(u64),
) -> Result<u64, VoiceError> {
    let mut resp = client.get(url).send().await.map_err(|e| dl_err(format!("network request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(dl_err(format!("server returned HTTP {}", resp.status())));
    }
    let total = resp.content_length();
    let mut writer = BufWriter::new(File::create(dest_path).map_err(dl_err)?);
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;

    while let Some(chunk) = resp.chunk().await.map_err(|e| dl_err(format!("network stream interrupted: {e}")))? {
        writer.write_all(&chunk).map_err(|e| dl_err(format!("disk write failed: {e}")))?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        on_bytes(downloaded);
    }
    writer.flush().map_err(|e| dl_err(format!("disk flush failed: {e}")))?;
    if let Some(tot) = total.filter(|&t| downloaded != t) {
        return Err(dl_err(format!("incomplete download: received {downloaded} of {tot} bytes")));
    }
    let actual_sha = format!("{:x}", hasher.finalize());
    if !actual_sha.eq_ignore_ascii_case(expected_sha256.trim()) {
        return Err(VoiceError::ChecksumMismatch);
    }
    Ok(downloaded)
}

/// Downloads `files` from `base_url`, verifies each file's SHA-256, installs atomically, and removes any legacy v3 copy.
pub async fn download_model_from(
    dir: &Path,
    base_url: &str,
    files: &[ModelFile],
    mut on_progress: impl FnMut(u8),
) -> Result<(), VoiceError> {
    if matches!(model_status(dir), ModelStatus::Ready) {
        on_progress(100);
        return Ok(());
    }
    fs::create_dir_all(dir).map_err(dl_err)?;
    let _active = ActiveDownloadGuard::acquire(dir)?;
    clean_stale_temps(dir);

    let stage_dir = temp_path(dir, "stage");
    fs::create_dir_all(&stage_dir).map_err(dl_err)?;
    let _cleanup = TempCleanup(vec![stage_dir.clone()]);

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| dl_err(format!("HTTP client initialization failed: {e}")))?;

    let base = base_url.trim_end_matches('/');
    let total_bytes = files.iter().map(|f| f.size).sum::<u64>().max(1);
    let (mut completed_bytes, mut last_pct) = (0u64, 0u8);
    on_progress(0);

    for file in files {
        let url = format!("{base}/{}", file.remote_path.trim_start_matches('/'));
        let target = stage_dir.join(file.local_name);
        let received = stream_verified_file(&client, &url, &target, file.sha256, &mut |file_dl| {
            let pct = ((completed_bytes + file_dl).saturating_mul(95) / total_bytes).min(95) as u8;
            if pct > last_pct {
                last_pct = pct;
                on_progress(pct);
            }
        })
        .await?;
        completed_bytes += file.size.max(received);
    }

    install_stage_atomically(dir, &stage_dir)?;
    on_progress(100);
    Ok(())
}

/// Downloads and installs the pinned Parakeet Ultra int8 speech model into `dir`.
pub async fn download_model(dir: &Path, on_progress: impl FnMut(u8)) -> Result<(), VoiceError> {
    download_model_from(dir, MODEL_BASE_URL, MODEL_FILES, on_progress).await
}
