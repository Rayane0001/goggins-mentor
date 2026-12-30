//! Local-only meeting and voice-note transcription using `ffmpeg` and local Parakeet.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::UNIX_EPOCH;

use anyhow::{Context, bail};
use base64::prelude::{BASE64_STANDARD, Engine};
use sha2::{Digest, Sha256};

use crate::archive::ArchiveItem;
use crate::markdown::{format_date, parse_date, today_days};
use crate::voice::{TranscribeError, Voice};

/// 4-minute chunks keep every transcription call well under `voice.rs`'s 5-minute cap.
pub const CHUNK_SECONDS: usize = 240;
const BYTES_PER_SECOND: usize = 16_000 * 2;

/// Decode any local audio file via `ffmpeg` to 16 kHz mono s16le PCM and split into chunks.
pub fn decode_pcm16_chunks(path: &Path, chunk_seconds: usize) -> anyhow::Result<Vec<Vec<u8>>> {
    anyhow::ensure!(chunk_seconds > 0, "chunk_seconds must be > 0");
    let out = Command::new("ffmpeg")
        .args(["-y", "-i"])
        .arg(path)
        .args(["-ar", "16000", "-ac", "1", "-f", "s16le", "-"])
        .output()
        .context("running ffmpeg to decode audio")?;
    if !out.status.success() {
        bail!(
            "ffmpeg failed decoding {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let chunk_bytes = chunk_seconds * BYTES_PER_SECOND;
    let chunks = if out.stdout.is_empty() {
        Vec::new()
    } else {
        out.stdout.chunks(chunk_bytes).map(|c| c.to_vec()).collect()
    };
    Ok(chunks)
}

/// Transcribe a local meeting or voice-note audio file offline into an `ArchiveItem`.
pub async fn transcribe_file(
    voice: &Voice,
    voice_dir: &Path,
    path: &Path,
    kind: &str,
    title: Option<&str>,
) -> anyhow::Result<ArchiveItem> {
    let source = match kind.trim().to_ascii_lowercase().as_str() {
        "meeting" | "meetings" => "meetings",
        "voice-note" | "voice_note" | "voice-notes" => "voice-notes",
        other => bail!("unsupported audio kind: {other}"),
    };
    let raw_bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let digest = Sha256::digest(&raw_bytes);
    let mut hash = String::with_capacity(16);
    for b in &digest[..8] {
        hash.push_str(&format!("{b:02x}"));
    }

    let path_owned = path.to_path_buf();
    let chunks = tokio::task::spawn_blocking(move || decode_pcm16_chunks(&path_owned, CHUNK_SECONDS))
        .await
        .map_err(anyhow::Error::from)??;
    if chunks.is_empty() {
        bail!("audio file {} contains no decodable samples", path.display());
    }

    let multi = chunks.len() > 1;
    let mut parts = Vec::new();
    for (idx, pcm) in chunks.into_iter().enumerate() {
        let b64 = BASE64_STANDARD.encode(pcm);
        let text = voice
            .transcribe(voice_dir.to_path_buf(), &b64)
            .await
            .map_err(|e| match e {
                TranscribeError::BadInput(m) => anyhow::anyhow!("bad audio input: {m}"),
                TranscribeError::TooLong => anyhow::anyhow!("audio chunk exceeded limit"),
                TranscribeError::NotInstalled(m) => {
                    anyhow::anyhow!("local speech model unavailable: {m}")
                }
                TranscribeError::Internal(err) => err,
            })?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if multi {
            let start = idx * CHUNK_SECONDS;
            parts.push(format!("[{:02}:{:02}] {trimmed}", start / 60, start % 60));
        } else {
            parts.push(trimmed.to_string());
        }
    }

    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("recording");
    let date = file_date(path, stem);
    let subject = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(stem)
        .to_string();

    Ok(ArchiveItem {
        source: source.into(),
        external_id: format!("{source}-{hash}"),
        date,
        sender: None,
        recipients: Vec::new(),
        subject,
        thread: None,
        people: Vec::new(),
        tags: vec![source.into()],
        body: parts.join("\n\n"),
        attachments: Vec::new(),
    })
}

fn file_date(path: &Path, stem: &str) -> String {
    if let Some(prefix) = stem.get(..10)
        && parse_date(prefix).is_some()
    {
        return prefix.to_string();
    }
    if let Ok(meta) = fs::metadata(path)
        && let Ok(mtime) = meta.modified()
        && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
    {
        return format_date((dur.as_secs() as i64).div_euclid(86_400));
    }
    format_date(today_days())
}
