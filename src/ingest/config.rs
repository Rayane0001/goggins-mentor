//! Configuration loaded from `<config>/sources.toml`.

use std::fs;

use anyhow::Context;
use serde::Deserialize;

use crate::paths::Paths;

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct SourcesConfig {
    pub poll_minutes: u64,
    pub gmail: Option<GmailConfig>,
    pub calendar: Option<CalendarConfig>,
    pub rss: Option<RssConfig>,
    pub weather: Option<WeatherConfig>,
    pub bank: Option<BankConfig>,
    pub browser: Option<BrowserConfig>,
    pub learn_app: Option<LearnAppConfig>,
    pub whatsapp: Option<WhatsAppConfig>,
    pub show: ShowConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct BankConfig {
    pub enabled: bool,
    pub inbox_dir: Option<String>,
}

impl Default for BankConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            inbox_dir: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct BrowserConfig {
    pub enabled: bool,
    pub firefox_profiles: Vec<String>,
    pub chromium_profiles: Vec<String>,
    pub max_items: usize,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            firefox_profiles: Vec::new(),
            chromium_profiles: Vec::new(),
            max_items: 100,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct LearnAppConfig {
    pub enabled: bool,
    pub db_path: Option<String>,
}

impl Default for LearnAppConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            db_path: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct WhatsAppConfig {
    pub enabled: bool,
    pub export_dir: Option<String>,
    pub bridge_accepted: bool,
    pub bridge_url: Option<String>,
}

impl Default for WhatsAppConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            export_dir: None,
            bridge_accepted: false,
            bridge_url: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GmailConfig {
    pub enabled: bool,
    pub user: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_tls: Option<bool>,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_tls: Option<bool>,
    pub mailbox: String,
    pub max_fetch: usize,
}

impl Default for GmailConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            user: String::new(),
            imap_host: "imap.gmail.com".into(),
            imap_port: 993,
            imap_tls: Some(true),
            smtp_host: "smtp.gmail.com".into(),
            smtp_port: 465,
            smtp_tls: Some(true),
            mailbox: "INBOX".into(),
            max_fetch: 25,
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct CalendarConfig {
    pub ics_urls: Vec<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct RssConfig {
    pub feeds: Vec<RssFeed>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RssFeed {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub max_items: usize,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct WeatherConfig {
    pub latitude: f64,
    pub longitude: f64,
    pub location: String,
    pub api_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ShowConfig {
    pub voice: String,
}

impl Default for ShowConfig {
    fn default() -> Self {
        Self {
            voice: "piper".into(),
        }
    }
}

pub fn load(p: &Paths) -> anyhow::Result<SourcesConfig> {
    let path = p.config.join("sources.toml");
    if !path.is_file() {
        return Ok(SourcesConfig::default());
    }
    let raw = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
}
