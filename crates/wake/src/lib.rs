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

/// What the user says to start talking, with the spellings the model hears it as.
/// Measured on 24 synthetic "hey goggins" clips in six Piper voices and espeak-ng: these spellings caught 17
/// (the misses are clips Parakeet also mishears), and none woke on 38 near misses ("hey google", "goblins").
pub const PHRASES: &[&str] = &["hey goggins", "hey goggin", "hey gogins", "hey go gins", "hey gaggins", "hey gargins"];
/// Said while goggins reads aloud, these stop it.
pub const STOP_PHRASES: &[&str] = &["stop goggins", "stop goggin", "stop gogins", "stop gaggins"];
/// The spotter's trigger threshold: lower wakes more readily.
pub const THRESHOLD: f32 = 0.25;
