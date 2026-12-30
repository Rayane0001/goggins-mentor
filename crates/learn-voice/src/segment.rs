//! 16 kHz mono resampling, input level metering, and bounded silence-based segmentation.

pub const TARGET_RATE: u32 = 16_000;
pub const SOFT_SPLIT_SAMPLES: usize = TARGET_RATE as usize * 10;
pub const MAX_SEGMENT_SAMPLES: usize = TARGET_RATE as usize * 12;
const SHORT_SILENCE_SAMPLES: usize = (TARGET_RATE as usize * 150) / 1000;
const MIN_INTERIM_SAMPLES: usize = (TARGET_RATE as usize * 350) / 1000;

/// Linearly resamples mono audio from `src_rate` Hz to 16 kHz.
pub fn resample_to_16k(samples: &[f32], src_rate: u32) -> Vec<f32> {
    if samples.is_empty() || src_rate == 0 || src_rate == TARGET_RATE {
        return samples.to_vec();
    }
    let out_len = ((samples.len() as u64) * (TARGET_RATE as u64) / (src_rate as u64)).max(1) as usize;
    let ratio = src_rate as f64 / TARGET_RATE as f64;
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * ratio;
            let idx = (pos as usize).min(samples.len() - 1);
            let frac = (pos - idx as f64) as f32;
            let next = samples[(idx + 1).min(samples.len() - 1)];
            samples[idx] * (1.0 - frac) + next * frac
        })
        .collect()
}

const LEVEL_NOISE_FLOOR: f32 = 0.015;

/// Returns normalized input loudness in `0.0..=1.0` for UI metering, staying 0.0 in silence.
pub fn rms_level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean_sq = samples.iter().map(|&s| s * s).sum::<f32>() / samples.len() as f32;
    let rms = mean_sq.sqrt();
    if rms < LEVEL_NOISE_FLOOR {
        return 0.0;
    }
    ((rms - LEVEL_NOISE_FLOOR) * 6.0).clamp(0.0, 1.0)
}

/// Splits incoming audio on >= 600 ms silences or max segment length, tracking segment ids for interim/final sync.
pub struct Segmenter {
    src_rate: u32,
    silence_threshold: f32,
    min_silence_samples: usize,
    min_speech_samples: usize,
    soft_split_samples: usize,
    max_segment_samples: usize,
    active: Vec<f32>,
    trailing_silence: usize,
    in_speech: bool,
    segment_id: u64,
}

impl Segmenter {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            src_rate: sample_rate,
            silence_threshold: 0.015,
            min_silence_samples: (TARGET_RATE as usize * 600) / 1000,
            min_speech_samples: (TARGET_RATE as usize * 150) / 1000,
            soft_split_samples: SOFT_SPLIT_SAMPLES,
            max_segment_samples: MAX_SEGMENT_SAMPLES,
            active: Vec::new(),
            trailing_silence: 0,
            in_speech: false,
            segment_id: 1,
        }
    }

    pub fn current_segment_id(&self) -> u64 {
        self.segment_id
    }

    pub fn active_snapshot(&self) -> Option<(u64, Vec<f32>)> {
        (self.in_speech && self.active.len() >= MIN_INTERIM_SAMPLES)
            .then(|| (self.segment_id, self.active.clone()))
    }

    /// Discards any buffered unfinalized speech and advances to a new segment id.
    pub fn discard_active(&mut self) -> u64 {
        self.active.clear();
        self.trailing_silence = 0;
        self.in_speech = false;
        self.segment_id += 1;
        self.segment_id
    }

    fn take_segment(&mut self, trim_trailing: bool) -> Option<(u64, Vec<f32>)> {
        let end = if trim_trailing {
            self.active.len().saturating_sub(self.trailing_silence)
        } else {
            self.active.len()
        };
        let id = self.segment_id;
        let seg = (end >= self.min_speech_samples).then(|| (id, self.active[..end].to_vec()));
        self.active.clear();
        self.trailing_silence = 0;
        self.in_speech = false;
        self.segment_id += 1;
        seg
    }

    pub fn push_with_id(&mut self, samples: &[f32]) -> Vec<(u64, Vec<f32>)> {
        let mono16 = resample_to_16k(samples, self.src_rate);
        let mut out = Vec::new();
        for &s in &mono16 {
            let loud = s.abs() >= self.silence_threshold;
            if loud {
                self.in_speech = true;
                self.trailing_silence = 0;
                self.active.push(s);
            } else if self.in_speech {
                self.active.push(s);
                self.trailing_silence += 1;
            }
            if !self.in_speech {
                continue;
            }
            let silence_done = self.trailing_silence >= self.min_silence_samples;
            let soft_split = self.active.len() >= self.soft_split_samples
                && self.trailing_silence >= SHORT_SILENCE_SAMPLES;
            if silence_done || soft_split {
                if let Some(seg) = self.take_segment(true) {
                    out.push(seg);
                }
            } else if self.active.len() >= self.max_segment_samples {
                if let Some(seg) = self.take_segment(false) {
                    out.push(seg);
                }
            }
        }
        out
    }

    pub fn push(&mut self, samples: &[f32]) -> Vec<Vec<f32>> {
        self.push_with_id(samples).into_iter().map(|(_, s)| s).collect()
    }

    pub fn flush_with_id(&mut self) -> Option<(u64, Vec<f32>)> {
        if !self.in_speech {
            self.active.clear();
            return None;
        }
        self.take_segment(true)
    }

    pub fn flush(&mut self) -> Option<Vec<f32>> {
        self.flush_with_id().map(|(_, s)| s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(len: usize, amp: f32) -> Vec<f32> {
        (0..len).map(|i| amp * ((i as f32 * 0.1).sin())).collect()
    }

    #[test]
    fn segmenter_splits_on_silence() {
        let mut seg = Segmenter::new(16_000);
        let mut buf = tone(4_000, 0.5);
        buf.extend(vec![0.0; 12_800]);
        buf.extend(tone(4_000, 0.5));
        let mut chunks = seg.push(&buf);
        if let Some(tail) = seg.flush() {
            chunks.push(tail);
        }
        assert_eq!(chunks.len(), 2);
    }

    #[test]
    fn segmenter_ignores_pure_silence() {
        let mut seg = Segmenter::new(16_000);
        assert!(seg.push(&vec![0.0; 32_000]).is_empty());
        assert!(seg.flush().is_none());
    }

    #[test]
    fn segmenter_flush_returns_tail() {
        let mut seg = Segmenter::new(16_000);
        assert!(seg.push(&tone(4_000, 0.5)).is_empty());
        let tail = seg.flush().expect("tail segment");
        assert!(tail.len() >= 3_000);
    }

    #[test]
    fn segmenter_splits_long_monologue_and_advances_ids() {
        let mut seg = Segmenter::new(16_000);
        let long_speech = tone(MAX_SEGMENT_SAMPLES + 8_000, 0.5);
        let mut chunks = seg.push_with_id(&long_speech);
        if let Some(tail) = seg.flush_with_id() {
            chunks.push(tail);
        }
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].0, 1);
        assert_eq!(chunks[0].1.len(), MAX_SEGMENT_SAMPLES);
        assert_eq!(chunks[1].0, 2);
    }

    #[test]
    fn discard_active_drops_interim_and_increments_id() {
        let mut seg = Segmenter::new(16_000);
        assert!(seg.push(&tone(8_000, 0.5)).is_empty());
        assert_eq!(seg.active_snapshot().map(|(id, _)| id), Some(1));
        assert_eq!(seg.discard_active(), 2);
        assert!(seg.active_snapshot().is_none());
        assert!(seg.flush().is_none());
    }

    #[test]
    fn resample_48k_to_16k_keeps_duration() {
        let out = resample_to_16k(&vec![0.25f32; 48_000], 48_000);
        assert_eq!(out.len(), 16_000);
    }

    #[test]
    fn rms_level_stays_zero_in_silence_and_rises_for_speech() {
        assert_eq!(rms_level(&[]), 0.0);
        assert_eq!(rms_level(&vec![0.0; 1_600]), 0.0);
        assert_eq!(rms_level(&tone(1_600, 0.01)), 0.0);
        assert!(rms_level(&tone(1_600, 0.15)) > 0.4);
    }
}
