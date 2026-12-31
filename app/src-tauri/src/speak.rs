//! Speech streamed from the daemon to the page.
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;
use ureq::Agent;

use super::{ApiError, validate_url};

#[derive(Default)]
pub struct SpeakStreamState {
    active: Mutex<(u64, Option<Arc<AtomicBool>>)>,
}

fn b64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 0x3f) as usize] as char } else { '=' });
    }
    out
}

/// Cancel the active speech stream if it matches or predates `stream_id`.
#[tauri::command]
pub fn speak_stop(state: tauri::State<'_, SpeakStreamState>, stream_id: Option<u64>) {
    let guard = state.active.lock().unwrap_or_else(PoisonError::into_inner);
    let (active_id, ref cancel) = *guard;
    if stream_id.is_none_or(|id| active_id <= id) {
        if let Some(flag) = cancel {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

/// Stream continuous mono s16le PCM audio from `/speak/stream` over a Tauri IPC channel.
#[tauri::command]
pub async fn speak_stream(
    state: tauri::State<'_, SpeakStreamState>,
    server_url: String,
    token: String,
    text: String,
    stream_id: u64,
    on_chunk: tauri::ipc::Channel<Value>,
) -> Result<(), ApiError> {
    let token = token.trim().to_owned();
    if token.is_empty() {
        return Err(ApiError::new(
            "missing_config",
            "This device is not paired yet. Paste the pairing key in Settings.",
        ));
    }

    let url = validate_url(&server_url, "/speak/stream")?;
    let origin = format!(
        "{}://{}{}",
        url.scheme(),
        url.host_str().unwrap_or_default(),
        url.port().map_or_else(String::new, |p| format!(":{p}"))
    );

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut guard = state.active.lock().unwrap_or_else(PoisonError::into_inner);
        let (active_id, ref prev) = *guard;
        if active_id > stream_id {
            return Ok(());
        }
        if let Some(flag) = prev {
            flag.store(true, Ordering::SeqCst);
        }
        *guard = (stream_id, Some(cancel.clone()));
    }

    tauri::async_runtime::spawn_blocking(move || {
        let agent: Agent = Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_recv_body(Some(Duration::from_secs(30)))
            .build()
            .into();

        if cancel.load(Ordering::SeqCst) {
            return Ok(());
        }

        let auth = format!("Bearer {token}");
        let payload = serde_json::json!({ "text": text }).to_string();
        let mut resp = agent
            .post(url.as_str())
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .send(payload.as_bytes())
            .map_err(|_| {
                ApiError::new(
                    "unreachable",
                    format!("Cannot reach Goggins at {origin}. Check that your computer is on and the server address in Settings is right."),
                )
            })?;

        let status = resp.status().as_u16();
        if status == 401 {
            return Err(ApiError {
                status,
                ..ApiError::new(
                    "unauthorized",
                    "Goggins refused the pairing key. Run \"goggins token\" on your computer and paste its output in Settings.",
                )
            });
        }
        if !(200..300).contains(&status) {
            let raw = resp.body_mut().read_to_string().unwrap_or_default();
            return Err(ApiError::http(status, &raw));
        }

        let sample_rate: u32 = resp
            .headers()
            .get("x-sample-rate")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(24_000);

        let mut reader = resp.into_body().into_reader();
        let mut tmp = [0u8; 4096];
        let mut pending: Vec<u8> = Vec::with_capacity(12_288);
        let mut first = true;

        loop {
            if cancel.load(Ordering::SeqCst) {
                return Ok(());
            }
            let n = match reader.read(&mut tmp) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    if cancel.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    return Err(ApiError::new(
                        "unreachable",
                        format!("The connection to {origin} dropped while streaming audio."),
                    ));
                }
            };
            if cancel.load(Ordering::SeqCst) {
                return Ok(());
            }
            if n == 0 {
                let even = pending.len() & !1;
                if even > 0 {
                    let _ = on_chunk.send(serde_json::json!({
                        "rate": sample_rate,
                        "pcm16": b64_encode(&pending[..even]),
                    }));
                }
                return Ok(());
            }
            pending.extend_from_slice(&tmp[..n]);
            let threshold = if first { 3840 } else { 9600 };
            if pending.len() >= threshold {
                let even = pending.len() & !1;
                if even > 0 {
                    let msg = serde_json::json!({
                        "rate": sample_rate,
                        "pcm16": b64_encode(&pending[..even]),
                    });
                    if on_chunk.send(msg).is_err() {
                        return Ok(());
                    }
                    pending.drain(..even);
                    first = false;
                }
            }
        }
    })
    .await
    .map_err(|_| ApiError::new("http", "The speech stream failed inside the app."))?
}

#[cfg(test)]
mod tests {
    use super::b64_encode;

    #[test]
    fn b64_encode_matches_rfc4648() {
        assert_eq!(b64_encode(b""), "");
        assert_eq!(b64_encode(b"f"), "Zg==");
        assert_eq!(b64_encode(b"fo"), "Zm8=");
        assert_eq!(b64_encode(b"foo"), "Zm9v");
        assert_eq!(b64_encode(b"foobar"), "Zm9vYmFy");
    }
}
