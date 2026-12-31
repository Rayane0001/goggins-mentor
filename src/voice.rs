use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use learn_voice::{ModelStatus, ParakeetTranscriber, Transcriber, VoiceError};
use serde::Serialize;

const SAMPLE_RATE: usize = 16_000;
const MAX_SECONDS: usize = 5 * 60;
const MAX_PCM16_BYTES: usize = SAMPLE_RATE * MAX_SECONDS * 2;
/// Base64 of 5 minutes of 16 kHz PCM16 is ~12.8 MB; cap slightly higher so our 413 check runs.
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct VoiceModelStatus {
    pub installed: bool,
    pub downloading: bool,
    pub percent: u8,
}

pub enum TranscribeError {
    BadInput(String),
    TooLong,
    NotInstalled(String),
    Internal(anyhow::Error),
}

#[derive(Default)]
struct DownloadState {
    active: bool,
    percent: u8,
}

struct LoadedTranscriber {
    model: ParakeetTranscriber,
    last_used: Instant,
}

/// Shared voice model download state and lazily loaded Parakeet transcriber.
#[derive(Clone, Default)]
pub struct Voice {
    download: Arc<Mutex<DownloadState>>,
    transcriber: Arc<Mutex<Option<LoadedTranscriber>>>,
}

impl Voice {
    pub fn status(&self, dir: &Path) -> VoiceModelStatus {
        let dl = self.download.lock().unwrap_or_else(PoisonError::into_inner);
        if dl.active {
            return VoiceModelStatus {
                installed: false,
                downloading: true,
                percent: dl.percent,
            };
        }
        match learn_voice::model_status(dir) {
            ModelStatus::Ready | ModelStatus::UpgradeAvailable => VoiceModelStatus {
                installed: true,
                downloading: false,
                percent: 100,
            },
            ModelStatus::Downloading { percent } => VoiceModelStatus {
                installed: false,
                downloading: true,
                percent,
            },
            ModelStatus::Missing => VoiceModelStatus {
                installed: false,
                downloading: false,
                percent: 0,
            },
        }
    }

    /// Starts downloading the voice model in the background if missing or upgradable.
    pub fn start_download(&self, dir: PathBuf) -> VoiceModelStatus {
        let adopted = crate::learn_app_model::learn_app_voice_dir()
            .map(|from| crate::learn_app_model::adopt(&dir, &from));
        if let Some(Err(e)) = &adopted {
            eprintln!("Goggins voice: taking learn-app's speech model failed, downloading it: {e}");
        }
        if matches!(learn_voice::model_status(&dir), ModelStatus::Ready) {
            return self.status(&dir);
        }
        let mut dl = self.download.lock().unwrap_or_else(PoisonError::into_inner);
        if !dl.active {
            dl.active = true;
            dl.percent = 0;
            let state = self.download.clone();
            tokio::spawn(async move {
                let res = learn_voice::download_model(&dir, |pct| {
                    state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .percent = pct;
                })
                .await;
                let mut s = state.lock().unwrap_or_else(PoisonError::into_inner);
                s.active = false;
                if let Err(e) = res {
                    s.percent = 0;
                    eprintln!("Goggins voice download: {e:#}");
                }
            });
        }
        VoiceModelStatus {
            installed: false,
            downloading: true,
            percent: dl.percent,
        }
    }

    /// Decodes base64 16 kHz mono signed 16-bit LE PCM and transcribes it on a blocking thread.
    pub async fn transcribe(&self, dir: PathBuf, pcm16_b64: &str) -> Result<String, TranscribeError> {
        let bytes = decode_base64(pcm16_b64).map_err(TranscribeError::BadInput)?;
        if bytes.len() % 2 != 0 {
            return Err(TranscribeError::BadInput(
                "pcm16 byte length must be even".into(),
            ));
        }
        if bytes.len() > MAX_PCM16_BYTES {
            return Err(TranscribeError::TooLong);
        }

        let slot = self.transcriber.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.is_none() {
                *guard = Some(LoadedTranscriber {
                    model: ParakeetTranscriber::load(&dir).map_err(map_voice_err)?,
                    last_used: Instant::now(),
                });
            }
            let samples: Vec<f32> = bytes
                .chunks_exact(2)
                .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32768.0)
                .collect();
            let entry = guard.as_mut().expect("transcriber loaded above");
            let res = entry
                .model
                .transcribe(&samples, &[])
                .map_err(map_voice_err);
            entry.last_used = Instant::now();
            res
        })
        .await
        .map_err(|e| TranscribeError::Internal(e.into()))?
    }

    /// Drops the loaded speech model if it has not been used for `idle` and is not busy.
    pub fn unload_if_idle(&self, idle: Duration) -> bool {
        let Ok(mut guard) = self.transcriber.try_lock() else {
            return false;
        };
        if guard.as_ref().is_some_and(|m| m.last_used.elapsed() >= idle) {
            let dropped = guard.take();
            drop(guard);
            drop(dropped);
            return true;
        }
        false
    }
}

fn map_voice_err(err: VoiceError) -> TranscribeError {
    match err {
        VoiceError::ModelMissing => TranscribeError::NotInstalled(err.to_string()),
        other => TranscribeError::Internal(anyhow::anyhow!(other)),
    }
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let raw = input.as_bytes();
    if raw.len() % 4 != 0 {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity((raw.len() / 4) * 3);
    let chunks = raw.chunks_exact(4);
    let last_chunk = chunks.len().saturating_sub(1);
    for (i, chunk) in chunks.enumerate() {
        let is_last = i == last_chunk;
        let v0 = b64_val(chunk[0]).ok_or_else(|| "invalid base64 character".to_string())?;
        let v1 = b64_val(chunk[1]).ok_or_else(|| "invalid base64 character".to_string())?;
        out.push((v0 << 2) | (v1 >> 4));
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return Err("invalid base64 padding".into());
            }
            break;
        }
        let v2 = b64_val(chunk[2]).ok_or_else(|| "invalid base64 character".to_string())?;
        out.push((v1 << 4) | (v2 >> 2));
        if chunk[3] == b'=' {
            if !is_last {
                return Err("invalid base64 padding".into());
            }
            break;
        }
        let v3 = b64_val(chunk[3]).ok_or_else(|| "invalid base64 character".to_string())?;
        out.push((v2 << 6) | v3);
    }
    Ok(out)
}
