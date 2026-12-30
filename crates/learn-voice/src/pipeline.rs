//! Coalescing interim/final audio queue and off-UI transcription worker.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::segment::{rms_level, Segmenter, TARGET_RATE};
use crate::{Transcriber, VoiceError, VoiceEvent, VoiceState};

const INTERIM_INTERVAL: Duration = Duration::from_millis(650);
const LEVEL_INTERVAL: Duration = Duration::from_millis(80);
const MIN_INTERIM_DELTA_SAMPLES: usize = (TARGET_RATE as usize * 200) / 1000;

pub(crate) type EventSink = Arc<Mutex<Box<dyn FnMut(VoiceEvent) + Send>>>;

pub(crate) fn emit(sink: &EventSink, ev: VoiceEvent) {
    if let Ok(mut cb) = sink.lock() {
        cb(ev);
    }
}

fn append_text(transcript: &mut String, chunk: &str) {
    let t = chunk.trim();
    if t.is_empty() {
        return;
    }
    if !transcript.is_empty() {
        transcript.push(' ');
    }
    transcript.push_str(t);
}

#[derive(Default)]
pub(crate) struct AudioInbox {
    pub active_segment_id: u64,
    pub cancelled_below_id: u64,
    pub pending_finals: VecDeque<(u64, Vec<f32>)>,
    pub latest_interim: Option<(u64, Vec<f32>)>,
    pub last_interim_at: Option<Instant>,
    pub last_interim_len: usize,
    pub last_level_at: Option<Instant>,
    pub stop_requested: bool,
    pub cancel_all: bool,
    pub fatal_error: Option<VoiceError>,
    pub transcript: String,
    pub failed: Option<VoiceError>,
}

enum Job {
    Final(u64, Vec<f32>),
    Interim(u64, Vec<f32>),
}

#[derive(Clone)]
pub(crate) struct Pipeline {
    pub segmenter: Arc<Mutex<Segmenter>>,
    pub inbox: Arc<(Mutex<AudioInbox>, Condvar)>,
    pub sink: EventSink,
}

impl Pipeline {
    pub fn push_samples(&self, samples: &[f32]) {
        let Ok(mut seg) = self.segmenter.lock() else { return };
        let Ok(mut box_st) = self.inbox.0.lock() else { return };
        if box_st.stop_requested || box_st.cancel_all {
            return;
        }
        let now = Instant::now();
        if box_st.last_level_at.is_none_or(|t| now.duration_since(t) >= LEVEL_INTERVAL) {
            box_st.last_level_at = Some(now);
            emit(&self.sink, VoiceEvent::Level { level: rms_level(samples) });
        }
        let finals = seg.push_with_id(samples);
        box_st.active_segment_id = seg.current_segment_id();
        if !finals.is_empty() {
            for (id, chunk) in finals {
                box_st.pending_finals.push_back((id, chunk));
            }
            box_st.latest_interim = None;
            box_st.last_interim_len = 0;
            self.inbox.1.notify_one();
            return;
        }
        if let Some((id, snap)) = seg.active_snapshot() {
            let due = box_st.last_interim_at.is_none_or(|t| now.duration_since(t) >= INTERIM_INTERVAL);
            let grew = snap.len() >= box_st.last_interim_len + MIN_INTERIM_DELTA_SAMPLES;
            if due && grew {
                box_st.last_interim_at = Some(now);
                box_st.last_interim_len = snap.len();
                box_st.latest_interim = Some((id, snap));
                self.inbox.1.notify_one();
            }
        }
    }

    pub fn push_error(&self, err: VoiceError) {
        if let Ok(mut box_st) = self.inbox.0.lock() {
            box_st.fatal_error = Some(err);
            self.inbox.1.notify_one();
        }
    }
}

pub(crate) fn run_worker(
    inbox: &Arc<(Mutex<AudioInbox>, Condvar)>,
    sink: &EventSink,
    transcriber: &mut dyn Transcriber,
    vocabulary: &[String],
) {
    let mut errored = false;
    loop {
        let job = {
            let Ok(mut st) = inbox.0.lock() else { break };
            loop {
                if st.cancel_all {
                    return;
                }
                if let Some(err) = st.fatal_error.take() {
                    emit(sink, VoiceEvent::Error { error_kind: err.kind(), message: err.to_string() });
                    emit(sink, VoiceEvent::State { state: VoiceState::Error });
                    st.failed = Some(err);
                    errored = true;
                    break None;
                }
                if let Some((id, chunk)) = st.pending_finals.pop_front() {
                    break Some(Job::Final(id, chunk));
                }
                if let Some((id, snap)) = st.latest_interim.take() {
                    if id >= st.active_segment_id && id >= st.cancelled_below_id {
                        break Some(Job::Interim(id, snap));
                    }
                    continue;
                }
                if st.stop_requested {
                    break None;
                }
                st = match inbox.1.wait(st) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
        };
        let Some(job) = job else { break };
        emit(sink, VoiceEvent::State { state: VoiceState::Transcribing });
        let samples = match &job { Job::Final(_, s) | Job::Interim(_, s) => s };
        match transcriber.transcribe(samples, vocabulary) {
            Ok(text) => {
                let trimmed = text.trim().to_string();
                let Ok(mut st) = inbox.0.lock() else { break };
                if st.cancel_all {
                    return;
                }
                match job {
                    Job::Final(id, _) if id >= st.cancelled_below_id => {
                        append_text(&mut st.transcript, &trimmed);
                        emit(sink, VoiceEvent::Final { segment_id: id, text: trimmed });
                    }
                    Job::Interim(id, _) if id == st.active_segment_id && id >= st.cancelled_below_id => {
                        emit(sink, VoiceEvent::Interim { segment_id: id, text: trimmed });
                    }
                    _ => {}
                }
                if !st.stop_requested && st.pending_finals.is_empty() {
                    emit(sink, VoiceEvent::State { state: VoiceState::Listening });
                }
            }
            Err(e) => {
                emit(sink, VoiceEvent::Error { error_kind: e.kind(), message: e.to_string() });
                emit(sink, VoiceEvent::State { state: VoiceState::Error });
                if let Ok(mut st) = inbox.0.lock() { st.failed = Some(e); }
                errored = true;
                break;
            }
        }
    }
    if !errored {
        emit(sink, VoiceEvent::State { state: VoiceState::Idle });
    }
}
