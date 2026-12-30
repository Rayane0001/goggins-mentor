//! Speech routes: the dictation model, transcription and the coach's spoken voice.

use std::pin::Pin;
use std::task::{Context, Poll};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::Response;
use base64::prelude::{BASE64_STANDARD, Engine};
use futures_core::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{ApiError, ApiResult, AppState};
use crate::voice::{TranscribeError, VoiceModelStatus};

pub(super) async fn voice_model_get(State(s): State<AppState>) -> Json<VoiceModelStatus> {
    Json(s.voice.status(&s.paths.voice))
}

pub(super) async fn voice_model_post(
    State(s): State<AppState>,
) -> (StatusCode, Json<VoiceModelStatus>) {
    let status = s.voice.start_download(s.paths.voice.clone());
    let code = if status.downloading {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    (code, Json(status))
}

#[derive(Deserialize)]
pub(super) struct TranscribeReq {
    pcm16: String,
}

pub(super) async fn transcribe(
    State(s): State<AppState>,
    body: Result<Json<TranscribeReq>, JsonRejection>,
) -> ApiResult<String> {
    let Json(body) = body.map_err(|e| {
        let code = if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            StatusCode::PAYLOAD_TOO_LARGE
        } else {
            StatusCode::BAD_REQUEST
        };
        ApiError(code, e.body_text())
    })?;
    s.voice
        .transcribe(s.paths.voice.clone(), &body.pcm16)
        .await
        .map_err(|e| match e {
            TranscribeError::BadInput(m) => ApiError(StatusCode::BAD_REQUEST, m),
            TranscribeError::TooLong => ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "audio exceeds 5 minute limit".into(),
            ),
            TranscribeError::NotInstalled(m) => ApiError(StatusCode::CONFLICT, m),
            TranscribeError::Internal(err) => ApiError::from(err),
        })
}

/// Longest text spoken in one `/speak` request.
const MAX_SPEAK_CHARS: usize = 600;
/// Longest reply streamed continuously in one `/speak/stream` request.
const MAX_STREAM_CHARS: usize = 4000;

#[derive(Deserialize)]
pub(super) struct SpeakReq {
    text: String,
}

/// `text` in the coach's voice, as a base64 WAV: the app's bridge to the daemon carries JSON only.
pub(super) async fn speak(
    State(s): State<AppState>,
    Json(body): Json<SpeakReq>,
) -> ApiResult<Json<Value>> {
    let text = body.text.trim().to_owned();
    if text.is_empty() || text.chars().count() > MAX_SPEAK_CHARS {
        let msg = format!("Send between 1 and {MAX_SPEAK_CHARS} characters to speak.");
        return Err(ApiError(StatusCode::BAD_REQUEST, msg));
    }
    s.speaker.ensure(&s.paths.voice).await?;
    let (speaker, dir) = (s.speaker.clone(), s.paths.voice.clone());
    let wav = tokio::task::spawn_blocking(move || speaker.wav(&dir, &text))
        .await
        .map_err(anyhow::Error::from)??;
    Ok(Json(json!({ "wav": BASE64_STANDARD.encode(wav) })))
}

struct MpscByteStream(mpsc::Receiver<Result<Bytes, std::io::Error>>);

impl Stream for MpscByteStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

/// Stream `text` continuously as raw mono signed 16-bit LE PCM; client disconnect aborts synthesis.
pub(super) async fn speak_stream(
    State(s): State<AppState>,
    Json(body): Json<SpeakReq>,
) -> ApiResult<Response> {
    let text = body.text.trim().to_owned();
    if text.is_empty() || text.chars().count() > MAX_STREAM_CHARS {
        let msg = format!("Send between 1 and {MAX_STREAM_CHARS} characters to speak.");
        return Err(ApiError(StatusCode::BAD_REQUEST, msg));
    }
    s.speaker.ensure(&s.paths.voice).await?;
    let (speaker, dir) = (s.speaker.clone(), s.paths.voice.clone());
    let mut stream = tokio::task::spawn_blocking(move || speaker.stream_pcm(&dir, &text))
        .await
        .map_err(anyhow::Error::from)??;
    let rate = stream.sample_rate;

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.blocking_send(Ok(Bytes::copy_from_slice(&buf[..n]))).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    break;
                }
            }
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "audio/pcm")
        .header("x-sample-rate", rate.to_string())
        .header(CACHE_CONTROL, "no-store")
        .body(Body::from_stream(MpscByteStream(rx)))
        .map_err(|e| ApiError::from(anyhow::Error::from(e)))
}
