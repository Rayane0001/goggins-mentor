use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use learn_voice::{Dictation, ModelCache, Transcriber, MODEL_IDLE, VoiceError, VoiceErrorKind, VoiceEvent, VoiceState};

struct ScriptedTranscriber {
    delay: Duration,
    calls: Arc<Mutex<Vec<usize>>>,
}

impl Transcriber for ScriptedTranscriber {
    fn transcribe(&mut self, samples_16k_mono: &[f32], _vocabulary: &[String]) -> Result<String, VoiceError> {
        self.calls.lock().unwrap().push(samples_16k_mono.len());
        if !self.delay.is_zero() {
            thread::sleep(self.delay);
        }
        let secs = samples_16k_mono.len() as f32 / 16_000.0;
        Ok(format!("words {:.1}s", secs))
    }
}

fn tone(len: usize) -> Vec<f32> {
    (0..len).map(|i| 0.4 * ((i as f32 * 0.1).sin())).collect()
}

#[test]
fn interim_updates_drop_stale_requests_and_finalize_on_pause() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let events: Arc<Mutex<Vec<VoiceEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_sink = events.clone();

    let tr = ScriptedTranscriber { delay: Duration::from_millis(80), calls: calls.clone() };
    let d = Dictation::start_scripted(16_000, Box::new(tr), vec![], move |ev| {
        ev_sink.lock().unwrap().push(ev);
    });

    // Push first 700ms of speech -> triggers 1st interim
    d.push_samples(&tone(11_200));
    thread::sleep(Duration::from_millis(700));
    // Push more speech rapidly while worker sleeps -> stale snapshots must coalesce, not queue
    for _ in 0..5 {
        d.push_samples(&tone(3_200));
        thread::sleep(Duration::from_millis(20));
    }
    // Pause 700ms -> finalizes segment 1
    d.push_samples(&vec![0.0; 11_200]);

    let transcript = d.stop().unwrap();
    assert!(transcript.contains("words"), "expected finalized transcript, got {transcript:?}");

    let evs = events.lock().unwrap();
    let interims: Vec<_> = evs.iter().filter(|e| matches!(e, VoiceEvent::Interim { .. })).collect();
    let finals: Vec<_> = evs.iter().filter(|e| matches!(e, VoiceEvent::Final { .. })).collect();
    assert!(!interims.is_empty(), "expected interim event before final: {evs:?}");
    assert_eq!(finals.len(), 1, "expected 1 final event: {evs:?}");
    assert!(calls.lock().unwrap().len() <= 4, "stale interims should coalesce, calls={:?}", *calls.lock().unwrap());
    assert!(matches!(evs.last(), Some(VoiceEvent::State { state: VoiceState::Idle })));
}

#[test]
fn cancel_discards_interim_only_and_keeps_earlier_finalized() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let events: Arc<Mutex<Vec<VoiceEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_sink = events.clone();

    let tr = ScriptedTranscriber { delay: Duration::from_millis(20), calls };
    let d = Dictation::start_scripted(16_000, Box::new(tr), vec![], move |ev| {
        ev_sink.lock().unwrap().push(ev);
    });

    // Utterance 1 finalized by pause
    d.push_samples(&tone(8_000));
    d.push_samples(&vec![0.0; 11_200]);
    thread::sleep(Duration::from_millis(100));

    // Utterance 2 only interim, then cancelled
    d.push_samples(&tone(8_000));
    thread::sleep(Duration::from_millis(100));
    d.cancel();

    let evs = events.lock().unwrap();
    let finals: Vec<_> = evs.iter().filter(|e| matches!(e, VoiceEvent::Final { .. })).collect();
    assert_eq!(finals.len(), 1, "cancelled interim must not emit final: {evs:?}");
    assert!(matches!(evs.last(), Some(VoiceEvent::State { state: VoiceState::Idle })));
}

#[test]
fn discard_interim_keeps_session_open_and_ignores_stale_segment() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let events: Arc<Mutex<Vec<VoiceEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_sink = events.clone();

    let tr = ScriptedTranscriber { delay: Duration::from_millis(120), calls };
    let d = Dictation::start_scripted(16_000, Box::new(tr), vec![], move |ev| {
        ev_sink.lock().unwrap().push(ev);
    });

    d.push_samples(&tone(8_000));
    thread::sleep(Duration::from_millis(20));
    d.discard_interim(); // Discards segment 1 while worker is transcribing it

    // Speak segment 2 and stop
    d.push_samples(&tone(6_400));
    let transcript = d.stop().unwrap();
    assert!(!transcript.is_empty());

    let evs = events.lock().unwrap();
    let finals: Vec<u64> = evs
        .iter()
        .filter_map(|e| match e { VoiceEvent::Final { segment_id, .. } => Some(*segment_id), _ => None })
        .collect();
    assert_eq!(finals, vec![2], "only segment 2 should finalize: {evs:?}");
}

#[test]
fn stream_error_emits_voice_error_and_stops_cleanly() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let events: Arc<Mutex<Vec<VoiceEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_sink = events.clone();

    let tr = ScriptedTranscriber { delay: Duration::ZERO, calls };
    let d = Dictation::start_scripted(16_000, Box::new(tr), vec![], move |ev| {
        ev_sink.lock().unwrap().push(ev);
    });

    d.push_error(VoiceError::NoMicrophone);
    let err = d.stop().unwrap_err();
    assert_eq!(err, VoiceError::NoMicrophone);

    let evs = events.lock().unwrap();
    assert!(evs.iter().any(|e| matches!(e, VoiceEvent::Error { error_kind: VoiceErrorKind::NoMicrophone, .. })));
    assert!(evs.iter().any(|e| matches!(e, VoiceEvent::State { state: VoiceState::Error })));
}

#[test]
#[ignore = "requires downloaded Parakeet Ultra int8 model"]
fn wav_streaming_produces_interim_before_final_and_measures_latency() {
    let dir = Path::new(option_env!("LEARN_VOICE_MODEL_DIR").unwrap_or("/tmp/voice-bench"));
    let dir = std::env::var_os("LEARN_VOICE_MODEL_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| dir.to_path_buf());
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.wav");

    // The first run loads the model while it listens, the second finds it kept.
    let cache = ModelCache::new(MODEL_IDLE);
    let cold = wav_run(&dir, &cache, &fixture);
    let warm = wav_run(&dir, &cache, &fixture).expect("a kept model gives an interim before the final");
    println!("first interim after: cold {cold:?}, warm {warm:?}");
}

/// Dictates the fixture once; returns when its first interim arrived, if one came before the final.
fn wav_run(dir: &Path, cache: &ModelCache, fixture: &Path) -> Option<Duration> {
    let events: Arc<Mutex<Vec<(Instant, VoiceEvent)>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_sink = events.clone();
    let t_start = Instant::now();
    let d = Dictation::start_wav(dir, cache, fixture, vec![], move |ev| {
        ev_sink.lock().unwrap().push((Instant::now(), ev));
    })
    .expect("start_wav");
    let started = t_start.elapsed();
    println!("listening after {started:?}");
    assert!(started < Duration::from_millis(500), "listening must not wait for the model to load");

    // Wait for WAV (~2.65s) + 0.8s trailing silence + transcription (~0.3s)
    thread::sleep(Duration::from_millis(4200));
    let transcript = d.stop().expect("stop");
    println!("final transcript: {transcript:?}");

    let evs = events.lock().unwrap();
    let mut interim_times = Vec::new();
    let mut interim_costs = Vec::new();
    let mut transcribing_at: Option<Instant> = None;
    let mut final_cost = None;
    let mut final_time = None;
    for (ts, ev) in evs.iter() {
        match ev {
            VoiceEvent::State { state: VoiceState::Transcribing } => transcribing_at = Some(*ts),
            VoiceEvent::Interim { segment_id, text } => {
                let cost = transcribing_at.map(|t| ts.duration_since(t).as_secs_f64() * 1000.0).unwrap_or(0.0);
                println!("+{:.3}s INTERIM #{segment_id} ({cost:.1}ms): {text:?}", ts.duration_since(t_start).as_secs_f64());
                interim_times.push(*ts);
                interim_costs.push(cost);
            }
            VoiceEvent::Final { segment_id, text } => {
                let cost = transcribing_at.map(|t| ts.duration_since(t).as_secs_f64() * 1000.0).unwrap_or(0.0);
                println!("+{:.3}s FINAL   #{segment_id} ({cost:.1}ms): {text:?}", ts.duration_since(t_start).as_secs_f64());
                final_cost = Some(cost);
                final_time = Some(*ts);
            }
            _ => {}
        }
    }
    println!("interim_costs_ms={interim_costs:?}, final_infer_ms={final_cost:?}");
    let ft = final_time.expect("expected final event");
    assert!(transcript.to_lowercase().contains("binary") && transcript.to_lowercase().contains("search"));
    interim_times.first().filter(|t| **t < ft).map(|t| t.duration_since(t_start))
}
