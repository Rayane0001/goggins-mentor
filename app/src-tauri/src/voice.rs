//! Voice dictation and model management (desktop via `learn-voice`, Android via daemon).

#[cfg(not(target_os = "android"))]
use std::path::PathBuf;
use std::sync::Mutex;

// The daemon's copy: one rule for both installs.
#[cfg(not(target_os = "android"))]
#[path = "../../../src/learn_app_model.rs"]
mod learn_app_model;
#[cfg(not(target_os = "android"))]
use learn_voice::{download_model, model_status, Dictation, ModelCache, VoiceError, VoiceEvent, VoiceState as LvState};
use serde_json::Value;
#[cfg(not(target_os = "android"))]
use tauri::{AppHandle, Emitter, State};

#[derive(Default)]
pub struct VoiceState {
    #[cfg(not(target_os = "android"))]
    active: Mutex<Option<Dictation>>,
    /// The speech model, kept loaded between dictations so each one starts at once.
    #[cfg(not(target_os = "android"))]
    model: VoiceModel,
    #[cfg(target_os = "android")]
    _unused: Mutex<()>,
}

#[cfg(not(target_os = "android"))]
struct VoiceModel(ModelCache);

#[cfg(not(target_os = "android"))]
impl Default for VoiceModel {
    fn default() -> Self {
        // About 1 GB: a minute covers a back-and-forth, and reloading loses no words (the microphone opens at once).
        Self(ModelCache::new(std::time::Duration::from_secs(60)))
    }
}

#[cfg(not(target_os = "android"))]
pub(crate) fn voice_dir() -> Result<PathBuf, String> {
    let base = match std::env::var_os("GOGGINS_DATA").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
            PathBuf::from(home).join(".local/share/goggins")
        }
    };
    Ok(base.join("voice"))
}

#[cfg(not(target_os = "android"))]
fn emit_voice_event(app: &AppHandle, ev: &VoiceEvent) {
    let _ = app.emit("voice-event", ev);
}

#[tauri::command]
pub async fn voice_status() -> Result<Value, String> {
    #[cfg(not(target_os = "android"))]
    {
        let model = model_status(&voice_dir()?);
        Ok(serde_json::json!({ "mode": "local", "model": model }))
    }
    #[cfg(target_os = "android")]
    {
        Ok(serde_json::json!({ "mode": "remote" }))
    }
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
pub async fn voice_download_model(app: AppHandle) -> Result<(), String> {
    let dir = voice_dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if let Some(from) = learn_app_model::learn_app_voice_dir() {
        match learn_app_model::adopt(&dir, &from) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => eprintln!("goggins voice: taking learn-app's speech model failed, downloading it: {e}"),
        }
    }
    download_model(&dir, |pct| {
        let _ = app.emit("voice-progress", serde_json::json!({ "percent": pct }));
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn voice_download_model() -> Result<(), String> {
    Err("Voice model downloads happen on the host.".into())
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
pub async fn voice_start(
    app: AppHandle,
    state: State<'_, VoiceState>,
    wake: State<'_, crate::wake::WakeState>,
) -> Result<(), String> {
    if let Ok(mut guard) = state.active.lock() {
        drop(guard.take());
    }
    let dir = voice_dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (app_cb, cache) = (app.clone(), state.model.0.clone());
    let res = tauri::async_runtime::spawn_blocking(move || {
        let on_event = move |ev: VoiceEvent| emit_voice_event(&app_cb, &ev);
        #[cfg(debug_assertions)]
        if let Some(wav) = std::env::var_os("GOGGINS_TEST_VOICE_WAV")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_file())
        {
            return Dictation::start_wav(&dir, &cache, &wav, Vec::new(), on_event);
        }
        Dictation::start(&dir, &cache, Vec::new(), on_event)
    })
    .await
    .map_err(|e| VoiceError::Engine(format!("voice task failed: {e}")).to_string())?;

    match res {
        Ok(dict) => {
            // Said between "Hey Goggins" and this microphone opening: the wake word's own was already recording.
            for chunk in wake.take_early().chunks(1_600) {
                dict.push_samples(chunk);
            }
            *state.active.lock().map_err(|_| "voice lock poisoned".to_string())? = Some(dict);
            Ok(())
        }
        Err(err) => {
            emit_voice_event(&app, &VoiceEvent::Error { error_kind: err.kind(), message: err.to_string() });
            emit_voice_event(&app, &VoiceEvent::State { state: LvState::Error });
            Err(err.to_string())
        }
    }
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn voice_start() -> Result<(), String> {
    Err("Local dictation is unavailable on Android.".into())
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
pub async fn voice_stop(state: State<'_, VoiceState>) -> Result<String, String> {
    let dict = state.active.lock().map_err(|_| "voice lock poisoned".to_string())?.take();
    let Some(dict) = dict else { return Ok(String::new()) };
    tauri::async_runtime::spawn_blocking(move || dict.stop().map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("voice stop failed: {e}"))?
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn voice_stop() -> Result<String, String> {
    Ok(String::new())
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
pub async fn voice_cancel(state: State<'_, VoiceState>) -> Result<(), String> {
    let dict = state.active.lock().map_err(|_| "voice lock poisoned".to_string())?.take();
    if let Some(dict) = dict {
        tauri::async_runtime::spawn_blocking(move || dict.cancel())
            .await
            .map_err(|e| format!("voice cancel failed: {e}"))?;
    }
    Ok(())
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn voice_cancel() -> Result<(), String> {
    Ok(())
}
