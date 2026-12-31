//! Desktop-wide shortcuts through the xdg portal: hold to talk to Goggins, and stop it.

use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
use futures_util::StreamExt;
use tauri::{AppHandle, Emitter, State};

/// What the desktop bound, once bound; the portal session lives as long as the app.
#[derive(Default)]
pub struct Shortcuts(tauri::async_runtime::Mutex<Option<String>>);

/// Ask the desktop for Goggins's shortcuts (it asks the person to confirm the first time) and say what they are.
#[tauri::command]
pub async fn shortcuts_bind(app: AppHandle, state: State<'_, Shortcuts>) -> Result<String, String> {
    let mut bound = state.0.lock().await;
    if let Some(keys) = bound.as_ref() {
        return Ok(keys.clone());
    }
    let fail = |e: ashpd::Error| format!("This desktop does not offer shortcuts to apps: {e}");
    let id = app.config().identifier.as_str().try_into().map_err(fail)?;
    // A host app has no id of its own: the desktop needs one to remember the shortcuts under.
    ashpd::register_host_app(id).await.map_err(fail)?;
    let portal = GlobalShortcuts::new().await.map_err(fail)?;
    let session = portal.create_session(Default::default()).await.map_err(fail)?;
    let wanted = [
        NewShortcut::new("talk", "Hold to talk to Goggins").preferred_trigger("CTRL+space"),
        NewShortcut::new("stop", "Stop Goggins"),
    ];
    let given = portal
        .bind_shortcuts(&session, &wanted, None, Default::default())
        .await
        .map_err(fail)?
        .response()
        .map_err(|e| format!("The shortcuts were not set up: {e}"))?;
    let keys = given
        .shortcuts()
        .iter()
        .map(|s| match s.trigger_description() {
            "" => format!("{}: no keys yet", s.description()),
            keys => format!("{}: {keys}", s.description()),
        })
        .collect::<Vec<_>>()
        .join(". ");
    let presses = portal.receive_activated().await.map_err(fail)?.map(|a| (a.shortcut_id().to_owned(), true));
    let releases = portal.receive_deactivated().await.map_err(fail)?.map(|d| (d.shortcut_id().to_owned(), false));
    tauri::async_runtime::spawn(async move {
        let _session = session;
        let mut events = futures_util::stream::select(presses, releases);
        while let Some((id, pressed)) = events.next().await {
            if id == "talk" && pressed {
                crate::bring_forward(&app);
            }
            let _ = app.emit("shortcut", serde_json::json!({ "id": id, "pressed": pressed }));
        }
    });
    *bound = Some(keys.clone());
    Ok(keys)
}
