//! "Hey Goggins": an offline spotter listening to the microphone while the desktop app runs.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};

use learn_voice::capture::CaptureStream;
use learn_voice::segment::resample_to_16k;
use tauri::{AppHandle, Emitter, Manager, State};
use wake::{KeywordSpotter, WakeKind, WakePhase};

/// Below this loudness the spotter is not fed: a quiet room costs almost no CPU.
const QUIET_RMS: f32 = 0.004;
/// Audio kept from before the room got loud, so the start of "hey" is not lost.
const PRE_ROLL: usize = wake::SAMPLE_RATE as usize * 3 / 10;
/// How long the spotter keeps listening after the last loud moment.
const HOT_SAMPLES: usize = wake::SAMPLE_RATE as usize * 3 / 2;

/// What the spotter listens for.
const NAME: u8 = 0;
const STOP: u8 = 1;
const NOTHING: u8 = 2;

/// Seconds kept of what is said between the name and the dictation's own microphone opening.
const EARLY_SECS: usize = 10;

/// What was said right after the name, kept until the dictation takes it; `None` when no turn is starting.
#[derive(Clone, Default)]
struct Early(Arc<Mutex<Option<Vec<f32>>>>);

impl Early {
    fn set(&self, to: Option<Vec<f32>>) -> Option<Vec<f32>> {
        std::mem::replace(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner), to)
    }

    fn hear(&self, chunk: &[f32], max: usize) {
        let mut early = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kept) = early.as_mut().filter(|k| k.len() < max) {
            kept.extend(chunk);
        }
    }
}

#[derive(Default)]
pub struct WakeState {
    capture: Mutex<Option<CaptureStream>>,
    listen_for: Arc<AtomicU8>,
    early: Early,
}

impl WakeState {
    pub fn on(&self) -> bool {
        self.capture.lock().is_ok_and(|c| c.is_some())
    }

    /// What was said since the name, at the microphone's own rate; empty when no wake started this dictation.
    pub fn take_early(&self) -> Vec<f32> {
        self.early.set(None).unwrap_or_default()
    }
}

/// Start or stop listening for the wake word; starting downloads the model the first time.
#[tauri::command]
pub async fn wake_set(app: AppHandle, state: State<'_, WakeState>, enabled: bool) -> Result<(), String> {
    if !enabled {
        state.capture.lock().map_err(|e| e.to_string())?.take();
        return Ok(());
    }
    if state.capture.lock().map_err(|e| e.to_string())?.is_some() {
        return Ok(());
    }
    let dir = crate::voice::voice_dir()?.join(wake::MODEL_DIR_NAME);
    let status_app = app.clone();
    let files = wake::ensure_model(&dir, |text| {
        let _ = status_app.emit("wake-status", text);
    })
    .await
    .map_err(|e| format!("{e:#}"))?;
    let spotter = tauri::async_runtime::spawn_blocking(move || {
        let phrases: Vec<String> = wake::PHRASES.iter().map(|p| p.to_string()).collect();
        let stops: Vec<String> = wake::STOP_PHRASES.iter().map(|p| p.to_string()).collect();
        KeywordSpotter::load(&files, &phrases, &stops, wake::THRESHOLD)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("The wake word model did not load: {e:#}"))?;

    let (tx, rx) = mpsc::channel::<Vec<f32>>();
    let err_app = app.clone();
    let capture = CaptureStream::start(
        move |mono| {
            let _ = tx.send(mono.to_vec());
        },
        move |e| {
            let _ = err_app.emit("wake-off", format!("The microphone stopped: {e}"));
            // Dropped off the audio thread that reports the error.
            let app = err_app.clone();
            std::thread::spawn(move || {
                if let Ok(mut capture) = app.state::<WakeState>().capture.lock() {
                    capture.take();
                }
            });
        },
    )
    .map_err(|e| format!("The microphone could not start: {e}"))?;
    state.listen_for.store(NAME, Ordering::SeqCst);
    let (rate, listen_for, early) = (capture.sample_rate, state.listen_for.clone(), state.early.clone());
    // Ends when the capture is dropped, which closes the channel.
    std::thread::spawn(move || listen(rx, rate, spotter, listen_for, early, app));
    *state.capture.lock().map_err(|e| e.to_string())? = Some(capture);
    Ok(())
}

/// Listen for Goggins's name, for "stop Goggins" while it reads aloud, or for nothing while it is talked to.
#[tauri::command]
pub fn wake_listen(state: State<'_, WakeState>, listen_for: &str) -> Result<(), String> {
    let mode = match listen_for {
        "name" => NAME,
        "stop" => STOP,
        "nothing" => NOTHING,
        other => return Err(format!("unknown wake mode {other:?}")),
    };
    state.listen_for.store(mode, Ordering::SeqCst);
    Ok(())
}

fn listen(
    rx: mpsc::Receiver<Vec<f32>>,
    rate: u32,
    mut spotter: KeywordSpotter,
    listen_for: Arc<AtomicU8>,
    early: Early,
    app: AppHandle,
) {
    let mut pre_roll = VecDeque::with_capacity(PRE_ROLL);
    let (mut hot, mut was) = (0usize, NAME);
    for chunk in rx {
        let mode = listen_for.load(Ordering::SeqCst);
        if mode != was {
            was = mode;
            let _ = spotter.reset_all();
            spotter.set_phase(if mode == STOP { WakePhase::Active } else { WakePhase::Standby });
            pre_roll.clear();
            hot = 0;
            if mode != NOTHING {
                early.set(None);
            }
        }
        if mode == NOTHING {
            early.hear(&chunk, rate as usize * EARLY_SECS);
            continue;
        }
        let samples = resample_to_16k(&chunk, rate);
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt();
        if rms > QUIET_RMS {
            if hot == 0 {
                let earlier: Vec<f32> = pre_roll.drain(..).collect();
                feed(&mut spotter, &earlier, &listen_for, &early, &app);
            }
            hot = HOT_SAMPLES;
        }
        if hot == 0 {
            pre_roll.extend(&samples);
            let over = pre_roll.len().saturating_sub(PRE_ROLL);
            pre_roll.drain(..over);
            continue;
        }
        hot = hot.saturating_sub(samples.len());
        feed(&mut spotter, &samples, &listen_for, &early, &app);
    }
}

fn feed(spotter: &mut KeywordSpotter, samples: &[f32], listen_for: &AtomicU8, early: &Early, app: &AppHandle) {
    match spotter.accept_samples(samples) {
        Ok(Some(d)) if d.kind == WakeKind::Start => {
            early.set(Some(Vec::new()));
            listen_for.store(NOTHING, Ordering::SeqCst);
            crate::bring_forward(app);
            let _ = app.emit("wake", ());
        }
        Ok(Some(_)) => {
            listen_for.store(NAME, Ordering::SeqCst);
            let _ = app.emit("wake-stop", ());
        }
        Ok(None) => {}
        Err(e) => {
            let _ = app.emit("wake-status", format!("The wake word stopped working: {e:#}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_follows_the_name_is_kept_once_and_only_for_the_turn_it_starts() {
        let state = WakeState::default();
        state.early.hear(&[1.0], 4);
        assert!(state.take_early().is_empty(), "kept sound with no wake");
        state.early.set(Some(Vec::new()));
        for _ in 0..4 {
            state.early.hear(&[0.1, 0.2], 4);
        }
        assert_eq!(state.take_early(), [0.1, 0.2, 0.1, 0.2]);
        state.early.hear(&[1.0], 4);
        assert!(state.take_early().is_empty(), "the next dictation got an old turn's words");
    }
}
