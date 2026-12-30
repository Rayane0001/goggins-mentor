//! Offline wake-word spotting: a streaming Zipformer transducer run in pure Rust.
//!
//! bpe.rs, fbank.rs, kws.rs and model.rs come from freefall (https://github.com/colonelpanic8/freefall,
//! src/wake/), MIT License, Copyright (c) 2026 Ivan Malison; see LICENSE.

mod bpe;
mod fbank;
mod kws;
mod model;

pub use fbank::SAMPLE_RATE;
pub use kws::{Detection, KeywordSpotter, WakeKind, WakePhase};
pub use model::{MODEL_DIR_NAME, ModelFiles, ensure_model};

/// What the user says to start talking.
/// Measured with THRESHOLD on synthetic clips in six Piper voices and espeak-ng: 17 of 24 woke it (other spellings
/// caught no more), and none of 80 near misses did ("hey google", "hey dog", "he dodged it"). At 0.25, two did.
pub const PHRASES: &[&str] = &["hey dogged"];
/// Said while Dogged reads aloud, these stop it.
pub const STOP_PHRASES: &[&str] = &["stop dogged"];
/// The spotter's trigger threshold: lower wakes more readily.
pub const THRESHOLD: f32 = 0.35;
