//! learn-app's copy of the Parakeet speech model, taken instead of a 670 MB download.
//! Shared by the daemon and the desktop app (included by path), so it needs only std and learn-voice.

use std::path::{Path, PathBuf};
use std::{env, fs, io};

use learn_voice::model::{MODEL_FILES, model_path};

/// Where learn-app (Tauri identifier dev.learnapp.desktop) keeps its speech model folder.
pub fn learn_app_voice_dir() -> Option<PathBuf> {
    let data = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(data.join("dev.learnapp.desktop/voice-model"))
}

/// Link the model found in `from` into `dir` when every file has learn-voice's expected size; true when it did.
/// Sizes, not SHA-256: learn-voice checked the hashes when it downloaded them, and hashing 670 MB again costs seconds.
pub fn adopt(dir: &Path, from: &Path) -> io::Result<bool> {
    let (src, dest) = (model_path(from), model_path(dir));
    let whole = MODEL_FILES
        .iter()
        .all(|f| fs::metadata(src.join(f.local_name)).is_ok_and(|m| m.len() == f.size));
    if !whole || dest.exists() {
        return Ok(false);
    }
    let stage = dir.join(".goggins-adopt");
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage)?;
    for f in MODEL_FILES {
        let (a, b) = (src.join(f.local_name), stage.join(f.local_name));
        // Another filesystem cannot hard-link: a local copy still beats the download.
        if fs::hard_link(&a, &b).is_err() {
            fs::copy(&a, &b)?;
        }
    }
    fs::rename(&stage, &dest)?;
    Ok(true)
}
