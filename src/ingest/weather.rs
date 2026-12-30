//! Read-only Open-Meteo weather connector.

use std::fs;
use std::path::Path;

use anyhow::Context;
use serde_json::Value;

use crate::archive::ArchiveItem;
use crate::ingest::config::WeatherConfig;
use crate::markdown::{format_date, today_days};

/// Fetch current weather and 3-day forecast from Open-Meteo (or `cfg.api_url` override).
pub async fn fetch(cfg: &WeatherConfig) -> anyhow::Result<Vec<ArchiveItem>> {
    let url = match cfg.api_url.as_deref().filter(|u| !u.is_empty()) {
        Some(u) => u.to_string(),
        None => format!(
            "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}&current=temperature_2m,apparent_temperature,wind_speed_10m,weather_code&daily=temperature_2m_max,temperature_2m_min,precipitation_probability_max,weather_code&forecast_days=3&timezone=auto",
            cfg.latitude, cfg.longitude
        ),
    };
    let v: Value = reqwest::Client::new()
        .get(&url)
        .send()
        .await
        .with_context(|| format!("fetching weather {url}"))?
        .error_for_status()
        .context("weather HTTP status")?
        .json()
        .await
        .context("parsing weather JSON")?;

    let day = format_date(today_days());
    let location = if cfg.location.trim().is_empty() {
        format!("{:.2},{:.2}", cfg.latitude, cfg.longitude)
    } else {
        cfg.location.trim().to_string()
    };
    let mut lines = vec![format!("Location: {location}")];
    if let Some(cur) = v.get("current") {
        let temp = cur["temperature_2m"].as_f64().unwrap_or(0.0);
        let feels = cur["apparent_temperature"].as_f64().unwrap_or(temp);
        let wind = cur["wind_speed_10m"].as_f64().unwrap_or(0.0);
        let code = cur["weather_code"].as_u64().unwrap_or(0);
        lines.push(format!(
            "Current: {temp:.1}C (feels {feels:.1}C), wind {wind:.1} km/h, {}",
            wmo_text(code)
        ));
    }
    if let Some(daily) = v.get("daily")
        && let Some(times) = daily["time"].as_array()
    {
        for (i, t) in times.iter().enumerate() {
            let d = t.as_str().unwrap_or("");
            let hi = daily["temperature_2m_max"][i].as_f64().unwrap_or(0.0);
            let lo = daily["temperature_2m_min"][i].as_f64().unwrap_or(0.0);
            let rain = daily["precipitation_probability_max"][i].as_u64().unwrap_or(0);
            let code = daily["weather_code"][i].as_u64().unwrap_or(0);
            lines.push(format!(
                "{d}: {lo:.1}..{hi:.1}C, rain {rain}%, {}",
                wmo_text(code)
            ));
        }
    }

    Ok(vec![ArchiveItem {
        source: "weather".into(),
        external_id: day.clone(),
        date: day.clone(),
        sender: Some("open-meteo".into()),
        recipients: Vec::new(),
        subject: format!("Weather {location} {day}"),
        thread: None,
        people: Vec::new(),
        tags: vec!["weather".into()],
        body: lines.join("\n"),
        attachments: Vec::new(),
    }])
}

/// Return the contents of the most recent weather file in `archive/weather/`, if any.
pub fn latest(memory_root: &Path) -> Option<String> {
    let dir = memory_root.join("archive/weather");
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(dir).into_iter().filter_map(Result::ok) {
        if entry.file_type().is_file()
            && entry.path().extension().and_then(|e| e.to_str()) == Some("md")
        {
            files.push(entry.path().to_path_buf());
        }
    }
    files.sort();
    fs::read_to_string(files.last()?).ok()
}

fn wmo_text(code: u64) -> &'static str {
    match code {
        0 => "clear",
        1..=3 => "partly cloudy",
        45 | 48 => "fog",
        51..=57 => "drizzle",
        61..=67 => "rain",
        71..=77 => "snow",
        80..=82 => "showers",
        85 | 86 => "snow showers",
        95..=99 => "thunderstorm",
        _ => "mixed conditions",
    }
}
