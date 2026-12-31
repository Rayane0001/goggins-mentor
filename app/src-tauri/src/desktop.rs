//! What the computer does for the app: open a link, show a notification.
use url::Url;

/// Links come from what the agent wrote: anything but a web address could start a program.
fn web_address(url: &str) -> Result<Url, String> {
    let parsed = Url::parse(url).map_err(|e| e.to_string())?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed),
        _ => Err("Only web addresses can be opened.".into()),
    }
}

/// Open a web address in the computer's browser; the phone opens its own through the Android bridge.
#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    let address = web_address(&url)?;
    std::process::Command::new("xdg-open")
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("LD_PRELOAD")
        .arg(address.as_str())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("opening the browser: {e}"))
}

/// Show a desktop notification through `notify-send` when available; Android uses its foreground service.
#[tauri::command]
pub fn desktop_notify(title: String, body: String) {
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("notify-send")
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("LD_PRELOAD")
            .args(["-a", "goggins", &title, &body])
            .spawn();
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (title, body);
    }
}

#[cfg(test)]
mod tests {
    use super::web_address;

    #[test]
    fn only_web_addresses_open() {
        assert!(web_address("https://example.org/a?b=c").is_ok());
        for bad in ["file:///etc/passwd", "javascript:alert(1)", "tel:112", "example.org", "--help"] {
            assert!(web_address(bad).is_err(), "{bad}");
        }
    }
}
