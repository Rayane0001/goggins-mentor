//! Local voice capture, segmentation, live interim transcription, and Parakeet ONNX engine.

mod cache;
pub mod capture;
pub mod model;
mod pipeline;
pub mod segment;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub use cache::{ModelCache, MODEL_IDLE};
use capture::CaptureStream;
pub use model::{download_model, model_status, ModelStatus};
use pipeline::{emit, run_worker, AudioInbox, EventSink, Pipeline};
use segment::{Segmenter, TARGET_RATE};
use serde::{Deserialize, Serialize};
use transcribe_rs::onnx::parakeet::ParakeetModel;
use transcribe_rs::onnx::Quantization;
use transcribe_rs::{set_ort_accelerator, OrtAccelerator, SpeechModel, TranscribeOptions};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VoiceError {
    #[error("No microphone detected. Connect a microphone and try again.")]
    NoMicrophone,
    #[error("Microphone permission denied. Allow microphone access and try again.")]
    PermissionDenied,
    #[error("Speech model not installed. Download the offline voice model to use dictation.")]
    ModelMissing,
    #[error("Speech model checksum mismatch.")]
    ChecksumMismatch,
    #[error("Model download failed: {0}")]
    Download(String),
    #[error("Speech engine error: {0}")]
    Engine(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceErrorKind {
    ModelMissing,
    NoMicrophone,
    PermissionDenied,
    Engine,
}

impl VoiceError {
    pub fn kind(&self) -> VoiceErrorKind {
        match self {
            Self::ModelMissing => VoiceErrorKind::ModelMissing,
            Self::NoMicrophone => VoiceErrorKind::NoMicrophone,
            Self::PermissionDenied => VoiceErrorKind::PermissionDenied,
            Self::ChecksumMismatch | Self::Download(_) | Self::Engine(_) => VoiceErrorKind::Engine,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceState {
    Idle,
    Listening,
    Transcribing,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VoiceEvent {
    State { state: VoiceState },
    Level { level: f32 },
    Interim { segment_id: u64, text: String },
    Final { segment_id: u64, text: String },
    Error { error_kind: VoiceErrorKind, message: String },
}

pub trait Transcriber: Send {
    fn transcribe(&mut self, samples_16k_mono: &[f32], vocabulary: &[String]) -> Result<String, VoiceError>;
}

/// CPU-backed Parakeet TDT 0.6B Ultra int8 ONNX transcriber (falls back to installed v3 until upgraded).
pub struct ParakeetTranscriber {
    model: ParakeetModel,
}

impl ParakeetTranscriber {
    pub fn load(dir: &Path) -> Result<Self, VoiceError> {
        let path = model::active_model_path(dir).ok_or(VoiceError::ModelMissing)?;
        set_ort_accelerator(OrtAccelerator::CpuOnly);
        let model = ParakeetModel::load(&path, &Quantization::Int8)
            .map_err(|e| VoiceError::Engine(format!("failed to load Parakeet model: {e}")))?;
        Ok(Self { model })
    }
}

impl Transcriber for ParakeetTranscriber {
    fn transcribe(&mut self, samples_16k_mono: &[f32], _vocabulary: &[String]) -> Result<String, VoiceError> {
        if samples_16k_mono.is_empty() {
            return Ok(String::new());
        }
        let result = self
            .model
            .transcribe(samples_16k_mono, &TranscribeOptions::default())
            .map_err(|e| VoiceError::Engine(format!("transcription failed: {e}")))?;
        Ok(result.text.trim().to_string())
    }
}

pub struct Dictation {
    capture: Option<CaptureStream>,
    feeder_stop: Option<Arc<AtomicBool>>,
    feeder: Option<JoinHandle<()>>,
    pipeline: Pipeline,
    worker: Option<JoinHandle<()>>,
}

impl Dictation {
    pub fn start(
        dir: &Path,
        cache: &ModelCache,
        vocabulary: Vec<String>,
        on_event: impl FnMut(VoiceEvent) + Send + 'static,
    ) -> Result<Self, VoiceError> {
        let mut d = Self::start_scripted(TARGET_RATE, cache.transcriber(dir)?, vocabulary, on_event);
        let p_samples = d.pipeline.clone();
        let p_err = d.pipeline.clone();
        let capture = CaptureStream::start(
            move |samples| p_samples.push_samples(samples),
            move |err| p_err.push_error(err),
        )?;
        if let Ok(mut seg) = d.pipeline.segmenter.lock() {
            *seg = Segmenter::new(capture.sample_rate);
        }
        d.capture = Some(capture);
        emit(&d.pipeline.sink, VoiceEvent::State { state: VoiceState::Listening });
        Ok(d)
    }

    /// Streams a WAV file in real-time chunks (for debug/test verification without hardware mic).
    pub fn start_wav(
        dir: &Path,
        cache: &ModelCache,
        wav_path: &Path,
        vocabulary: Vec<String>,
        on_event: impl FnMut(VoiceEvent) + Send + 'static,
    ) -> Result<Self, VoiceError> {
        let samples = transcribe_rs::audio::read_wav_samples(wav_path)
            .map_err(|e| VoiceError::Engine(format!("failed to read WAV fixture: {e}")))?;
        let mut d = Self::start_scripted(TARGET_RATE, cache.transcriber(dir)?, vocabulary, on_event);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let flag = stop_flag.clone();
        let pipe = d.pipeline.clone();
        emit(&d.pipeline.sink, VoiceEvent::State { state: VoiceState::Listening });
        let feeder = thread::spawn(move || {
            for chunk in samples.chunks(1_600) {
                if flag.load(Ordering::Relaxed) {
                    return;
                }
                pipe.push_samples(chunk);
                thread::sleep(Duration::from_millis(100));
            }
            for _ in 0..8 {
                if flag.load(Ordering::Relaxed) {
                    return;
                }
                pipe.push_samples(&[0.0f32; 1_600]);
                thread::sleep(Duration::from_millis(100));
            }
        });
        d.feeder_stop = Some(stop_flag);
        d.feeder = Some(feeder);
        Ok(d)
    }

    pub fn start_scripted(
        sample_rate: u32,
        mut transcriber: Box<dyn Transcriber>,
        vocabulary: Vec<String>,
        on_event: impl FnMut(VoiceEvent) + Send + 'static,
    ) -> Self {
        let segmenter = Arc::new(Mutex::new(Segmenter::new(sample_rate)));
        let inbox = Arc::new((Mutex::new(AudioInbox { active_segment_id: 1, ..Default::default() }), Condvar::new()));
        let sink: EventSink = Arc::new(Mutex::new(Box::new(on_event)));
        let pipeline = Pipeline { segmenter, inbox: inbox.clone(), sink: sink.clone() };
        let worker = thread::spawn(move || run_worker(&inbox, &sink, &mut *transcriber, &vocabulary));
        Self { capture: None, feeder_stop: None, feeder: None, pipeline, worker: Some(worker) }
    }

    pub fn push_samples(&self, samples: &[f32]) {
        self.pipeline.push_samples(samples);
    }

    pub fn push_error(&self, err: VoiceError) {
        self.pipeline.push_error(err);
    }

    /// Discards the active unfinalized interim segment only, leaving earlier finalized segments intact.
    pub fn discard_interim(&self) {
        let Ok(mut seg) = self.pipeline.segmenter.lock() else { return };
        let Ok(mut box_st) = self.pipeline.inbox.0.lock() else { return };
        let new_id = seg.discard_active();
        box_st.active_segment_id = new_id;
        box_st.cancelled_below_id = new_id;
        box_st.latest_interim = None;
        box_st.last_interim_len = 0;
    }

    fn stop_sources(&mut self) {
        drop(self.capture.take());
        if let Some(flag) = self.feeder_stop.take() {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(h) = self.feeder.take() {
            let _ = h.join();
        }
    }

    pub fn stop(mut self) -> Result<String, VoiceError> {
        self.stop_sources();
        if let (Ok(mut seg), Ok(mut box_st)) = (self.pipeline.segmenter.lock(), self.pipeline.inbox.0.lock()) {
            if let Some((id, tail)) = seg.flush_with_id() {
                box_st.pending_finals.push_back((id, tail));
            }
            box_st.active_segment_id = seg.current_segment_id();
            box_st.latest_interim = None;
            box_st.stop_requested = true;
            self.pipeline.inbox.1.notify_one();
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        let mut box_st = self.pipeline.inbox.0.lock().map_err(|_| VoiceError::Engine("state poisoned".into()))?;
        if let Some(err) = box_st.failed.take() {
            return Err(err);
        }
        Ok(box_st.transcript.clone())
    }

    pub fn cancel(mut self) {
        self.stop_sources();
        self.discard_interim();
        if let Ok(mut box_st) = self.pipeline.inbox.0.lock() {
            box_st.cancel_all = true;
            self.pipeline.inbox.1.notify_one();
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        emit(&self.pipeline.sink, VoiceEvent::State { state: VoiceState::Idle });
    }
}

impl Drop for Dictation {
    fn drop(&mut self) {
        self.stop_sources();
        if let Ok(mut box_st) = self.pipeline.inbox.0.lock() {
            box_st.cancel_all = true;
            self.pipeline.inbox.1.notify_one();
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
