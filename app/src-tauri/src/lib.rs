use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use ureq::Agent;
use url::Url;

mod desktop;
mod speak;
mod voice;
#[cfg(target_os = "linux")]
mod shortcuts;
#[cfg(not(target_os = "android"))]
mod wake;

const ALLOWED_URLS_MSG: &str =
    "Allowed server addresses: http://127.0.0.1:*, http://localhost:* or https://*.ts.net/*.";

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ApiError {
    pub kind: &'static str,
    pub message: String,
    /// The daemon's HTTP status, 0 when it never answered.
    pub status: u16,
}

impl ApiError {
    fn new(kind: &'static str, msg: impl Into<String>) -> Self {
        Self {
            kind,
            message: msg.into(),
            status: 0,
        }
    }

    fn invalid_url(msg: impl Into<String>) -> Self {
        Self::new("invalid_url", msg)
    }

    /// A daemon error answer: its plain-sentence body when it has one.
    fn http(status: u16, body: &str) -> Self {
        let body = body.trim();
        Self {
            kind: "http",
            message: if body.is_empty() {
                format!("Goggins answered with an error (HTTP {status}).")
            } else {
                body.to_owned()
            },
            status,
        }
    }
}

fn is_tailscale_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    !h.starts_with('.')
        && h.ends_with(".ts.net")
        && h.len() > ".ts.net".len()
        && h.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
}

pub fn validate_url(server_url: &str, path: &str) -> Result<Url, ApiError> {
    let trimmed = server_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(ApiError::invalid_url(
            "Enter a server address in Settings.",
        ));
    }
    if !path.starts_with('/') || path.starts_with("//") {
        return Err(ApiError::invalid_url("Invalid API path."));
    }

    let base = Url::parse(trimmed)
        .map_err(|_| ApiError::invalid_url(format!("Invalid server address. {ALLOWED_URLS_MSG}")))?;

    if !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
        || base.path() != "/"
    {
        return Err(ApiError::invalid_url(format!(
            "Server address must be an origin without path or credentials. {ALLOWED_URLS_MSG}"
        )));
    }

    let allowed = match base.scheme() {
        "http" => matches!(base.host_str(), Some("127.0.0.1" | "localhost")),
        "https" => base.host_str().is_some_and(is_tailscale_host),
        _ => false,
    };
    if !allowed {
        return Err(ApiError::invalid_url(ALLOWED_URLS_MSG));
    }

    let full = Url::parse(&format!("{trimmed}{path}"))
        .map_err(|_| ApiError::invalid_url("Malformed request URL."))?;

    if full.scheme() != base.scheme()
        || full.host_str() != base.host_str()
        || full.port() != base.port()
    {
        return Err(ApiError::invalid_url("Request URL escaped server origin."));
    }

    Ok(full)
}

#[tauri::command]
async fn daemon_request(
    server_url: String,
    token: String,
    method: String,
    path: String,
    idempotency_key: Option<String>,
    body: Option<Value>,
) -> Result<Value, ApiError> {
    let token = token.trim().to_owned();
    if token.is_empty() {
        return Err(ApiError::new(
            "missing_config",
            "This device is not paired yet. Paste the pairing key in Settings.",
        ));
    }

    let url = validate_url(&server_url, &path)?;
    let origin = format!(
        "{}://{}{}",
        url.scheme(),
        url.host_str().unwrap_or_default(),
        url.port().map_or_else(String::new, |p| format!(":{p}"))
    );

    tauri::async_runtime::spawn_blocking(move || {
        let agent: Agent = Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(35)))
            .build()
            .into();

        let auth = format!("Bearer {token}");
        let mut resp = match method.as_str() {
            "GET" => agent
                .get(url.as_str())
                .header("Authorization", &auth)
                .call(),
            "POST" | "PUT" => {
                let payload = body.as_ref().map_or_else(String::new, Value::to_string);
                let builder = if method == "PUT" {
                    agent.put(url.as_str())
                } else {
                    agent.post(url.as_str())
                };
                let mut req = builder
                    .header("Authorization", &auth)
                    .header("Content-Type", "application/json");
                if let Some(key) = idempotency_key.as_deref().filter(|k| !k.is_empty()) {
                    req = req.header("Idempotency-Key", key);
                }
                req.send(payload.as_bytes())
            }
            _ => {
                return Err(ApiError::new("http", format!("Unsupported HTTP method {method}.")));
            }
        }
        .map_err(|_| {
            ApiError::new(
                "unreachable",
                format!("Cannot reach Goggins at {origin}. Check that your computer is on and the server address in Settings is right."),
            )
        })?;

        let status = resp.status().as_u16();
        let is_json = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("application/json"));
        if status == 401 {
            return Err(ApiError {
                status,
                ..ApiError::new(
                    "unauthorized",
                    "Goggins refused the pairing key. Run \"goggins token\" on your computer and paste its output in Settings.",
                )
            });
        }

        let raw = resp.body_mut().read_to_string().map_err(|_| {
            ApiError::new("unreachable", format!("The connection to {origin} dropped while reading the answer."))
        })?;

        if !(200..300).contains(&status) {
            return Err(ApiError::http(status, &raw));
        }

        // Memory files come back as plain text.
        if !is_json {
            return Ok(Value::String(raw));
        }
        serde_json::from_str::<Value>(&raw).map_err(|_| ApiError::new("http", "Goggins answered with invalid JSON."))
    })
    .await
    .map_err(|_| ApiError::new("http", "The request failed inside the app."))?
}

/// The Goggins installed on this computer: its address and API token, so the desktop app needs no pasting.
/// Fails on the phone, where both are entered in Settings.
#[tauri::command]
async fn local_daemon() -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let program = goggins_program().ok_or("Goggins is not installed on this computer.")?;
        let out = std::process::Command::new(program)
            .arg("token")
            // The AppImage points these at its bundled libraries, which host binaries must not load.
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("LD_PRELOAD")
            .output()
            .map_err(|e| format!("running goggins token: {e}"))?;
        let token = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !out.status.success() || token.is_empty() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        }
        // The same variable the daemon and the CLI read.
        let addr = std::env::var("GOGGINS_ADDR").ok().filter(|a| !a.is_empty());
        let url = format!("http://{}", addr.as_deref().unwrap_or("127.0.0.1:7717"));
        Ok(serde_json::json!({ "token": token, "url": url }))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// `goggins` on PATH, else where `cargo install --root ~/.local` puts it; never this app's own binary,
/// which is also called goggins and sits on the AppImage's PATH.
fn goggins_program() -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".local/bin"));
    let own = std::env::current_exe().and_then(std::fs::canonicalize).ok();
    std::env::split_paths(&path)
        .chain(home)
        .map(|dir| dir.join("goggins"))
        .find(|p| p.is_file() && std::fs::canonicalize(p).ok() != own)
}

/// Show the window in front, as when the person called Goggins from elsewhere.
#[cfg(not(target_os = "android"))]
fn bring_forward(app: &tauri::AppHandle) {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .manage(voice::VoiceState::default())
        .manage(speak::SpeakStreamState::default());
    #[cfg(not(target_os = "android"))]
    let builder = builder
        // A second launch would open a second microphone: it shows the first window instead.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| bring_forward(app)))
        .manage(wake::WakeState::default())
        .on_window_event(|window, event| {
            use tauri::Manager;
            // Closing would stop the wake word: the window waits in the taskbar, where it shows it still listens.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.state::<wake::WakeState>().on() {
                    api.prevent_close();
                    let _ = window.minimize();
                }
            }
        });
    #[cfg(target_os = "linux")]
    let builder = builder.manage(shortcuts::Shortcuts::default());
    builder
        .invoke_handler(tauri::generate_handler![
            daemon_request,
            speak::speak_stream,
            speak::speak_stop,
            local_daemon,
            desktop::desktop_notify,
            desktop::open_url,
            voice::voice_status,
            voice::voice_download_model,
            voice::voice_start,
            voice::voice_stop,
            voice::voice_cancel,
            #[cfg(not(target_os = "android"))]
            wake::wake_set,
            #[cfg(not(target_os = "android"))]
            wake::wake_listen,
            #[cfg(target_os = "linux")]
            shortcuts::shortcuts_bind,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Goggins application");
}

#[cfg(test)]
mod tests {
    use super::{goggins_program, validate_url, ApiError};

    #[test]
    fn http_errors_carry_the_daemon_sentence_and_status() {
        let e = ApiError::http(409, "That change conflicts with later ones.\n");
        assert_eq!((e.message.as_str(), e.status), ("That change conflicts with later ones.", 409));
        assert!(ApiError::http(500, " ").message.contains("HTTP 500"));
    }

    #[test]
    fn allows_loopback_and_tailscale_only() {
        assert!(validate_url("http://127.0.0.1:7717", "/ask").is_ok());
        assert!(validate_url("http://127.0.0.1:8080/", "/jobs/1?wait=25").is_ok());
        assert!(validate_url("http://localhost:7717", "/ask").is_ok());
        assert!(validate_url("https://goggins.tail1234.ts.net", "/ask").is_ok());
        assert!(validate_url("https://box.ts.net:8443/", "/jobs/abc?wait=25").is_ok());

        assert!(validate_url("https://127.0.0.1:7717", "/ask").is_err());
        assert!(validate_url("http://goggins.tail1234.ts.net", "/ask").is_err());
        assert!(validate_url("https://ts.net", "/ask").is_err());
        assert!(validate_url("https://.ts.net", "/ask").is_err());
        assert!(validate_url("https://evil.com", "/ask").is_err());
        assert!(validate_url("http://192.168.1.10:7717", "/ask").is_err());
        assert!(validate_url("http://127.0.0.1:7717/extra", "/ask").is_err());
        assert!(validate_url("http://user@127.0.0.1:7717", "/ask").is_err());
        assert!(validate_url("http://127.0.0.1:7717", "//evil.com").is_err());
    }

    #[test]
    fn the_daemon_search_skips_this_binary() {
        let own = std::env::current_exe().unwrap();
        let dir = tempfile_dir();
        std::fs::copy(&own, dir.join("goggins")).unwrap();
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::os::unix::fs::symlink(&own, other.join("goggins")).unwrap();
        // This binary, reached by a symlink, is skipped; a real other file is found.
        std::env::set_var("PATH", std::env::join_paths([other.clone(), dir.clone()]).unwrap());
        std::env::set_var("HOME", &dir);
        assert_eq!(goggins_program(), Some(dir.join("goggins")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn tempfile_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("goggins-app-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
