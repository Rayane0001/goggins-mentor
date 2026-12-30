//! The speech model kept in memory between dictations: loading it takes seconds and delayed each start.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::{model, ParakeetTranscriber, Transcriber, VoiceError};

/// How long the app keeps the model (about 1 GB) after its last dictation.
pub const MODEL_IDLE: Duration = Duration::from_secs(300);

/// Shared by every dictation of the app: the first one loads the model, which then stays until no
/// dictation has used it for `idle`.
#[derive(Clone)]
pub struct ModelCache(Arc<Inner>);

struct Inner {
    slot: Mutex<Option<(PathBuf, ParakeetTranscriber)>>,
    idle: Duration,
    /// Dictations open now, and how many have ended: an idle check only acts when nothing happened since.
    open: AtomicUsize,
    ended: AtomicU64,
}

impl ModelCache {
    pub fn new(idle: Duration) -> Self {
        Self(Arc::new(Inner { slot: Mutex::new(None), idle, open: AtomicUsize::new(0), ended: AtomicU64::new(0) }))
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<(PathBuf, ParakeetTranscriber)>> {
        self.0.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` on the model installed in `dir`, loading it when none or another (an upgrade) is kept.
    fn with<R>(&self, dir: &Path, f: impl FnOnce(&mut ParakeetTranscriber) -> R) -> Result<R, VoiceError> {
        let path = model::active_model_path(dir).ok_or(VoiceError::ModelMissing)?;
        let mut slot = self.slot();
        // `filter` frees a replaced model before the new one loads.
        let kept = match slot.take().filter(|(p, _)| *p == path) {
            Some(kept) => kept,
            None => (path, ParakeetTranscriber::load(dir)?),
        };
        Ok(f(&mut slot.insert(kept).1))
    }

    /// A transcriber on the kept model. A missing model fails here; otherwise the load starts now, in the
    /// background, so the caller opens the microphone at once and the first audio waits in the queue.
    pub(crate) fn transcriber(&self, dir: &Path) -> Result<Box<dyn Transcriber>, VoiceError> {
        model::active_model_path(dir).ok_or(VoiceError::ModelMissing)?;
        self.0.open.fetch_add(1, Ordering::SeqCst);
        let (cache, warm_dir) = (self.clone(), dir.to_path_buf());
        // A failed load is reported by the first transcription, which retries it.
        thread::spawn(move || drop(cache.with(&warm_dir, |_| ())));
        Ok(Box::new(Cached { cache: self.clone(), dir: dir.to_path_buf() }))
    }
}

struct Cached {
    cache: ModelCache,
    dir: PathBuf,
}

impl Transcriber for Cached {
    fn transcribe(&mut self, samples_16k_mono: &[f32], vocabulary: &[String]) -> Result<String, VoiceError> {
        self.cache.with(&self.dir, |model| model.transcribe(samples_16k_mono, vocabulary))?
    }
}

/// A dictation ended: the model goes once `idle` has passed with no dictation opened or ended.
impl Drop for Cached {
    fn drop(&mut self) {
        let cache = self.cache.clone();
        cache.0.open.fetch_sub(1, Ordering::SeqCst);
        let seen = cache.0.ended.fetch_add(1, Ordering::SeqCst) + 1;
        thread::spawn(move || {
            thread::sleep(cache.0.idle);
            if cache.0.open.load(Ordering::SeqCst) == 0 && cache.0.ended.load(Ordering::SeqCst) == seen {
                *cache.slot() = None;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires downloaded Parakeet Ultra int8 model"]
    fn the_model_stays_while_a_dictation_is_open_and_leaves_once_idle() {
        let dir = PathBuf::from(std::env::var_os("LEARN_VOICE_MODEL_DIR").expect("LEARN_VOICE_MODEL_DIR"));
        let cache = ModelCache::new(Duration::from_millis(200));
        let first = cache.transcriber(&dir).expect("model installed");
        cache.with(&dir, |_| ()).expect("load");
        let second = cache.transcriber(&dir).expect("model installed");
        drop(first);
        thread::sleep(Duration::from_millis(600));
        assert!(cache.slot().is_some(), "kept while the second dictation is open");
        drop(second);
        thread::sleep(Duration::from_millis(600));
        assert!(cache.slot().is_none(), "freed once idle");
    }
}
