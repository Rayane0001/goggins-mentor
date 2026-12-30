//! Sensitive-action gate enforced in Rust code (invariant 3).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::db::Db;

/// Files protected by the sensitive-action gate: agents cannot modify them from automated triggers,
/// and user-initiated edits wait for explicit approval when `full_rights` is turned off.
pub const PROTECTED_GATE_FILES: &[&str] = &[
    "src/gate.rs",
    "src/sandbox.rs",
    "src/secret_proxy.rs",
    "src/net_proxy.rs",
    "src/untrusted.rs",
    "src/scrub.rs",
    "src/builder.rs",
];

/// Whether unrestricted full-rights (global agent) mode is active. `Db::open` turns it off in a new database;
/// one that says nothing is older than that rule and keeps it on.
pub fn full_rights_enabled(db: &Db) -> bool {
    if let Ok(v) = std::env::var("GOGGINS_FULL_RIGHTS") {
        match v.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "off" | "no" => return false,
            "1" | "true" | "on" | "yes" => return true,
            _ => {}
        }
    }
    match db.get_pref("full_rights") {
        Ok(Some(v)) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"),
        Ok(None) => true,
        Err(e) => {
            eprintln!("goggins: could not read the full rights setting, running without them: {e:#}");
            false
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sensitivity {
    None,
    Message,
    Payment,
    Public,
    Account,
    Privacy,
}

impl fmt::Display for Sensitivity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "none",
            Self::Message => "message",
            Self::Payment => "payment",
            Self::Public => "public",
            Self::Account => "account",
            Self::Privacy => "privacy",
        })
    }
}

fn default_entrypoint() -> String {
    "run.sh".into()
}

/// Skill manifest parsed from `skills/<name>/skill.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillManifest {
    pub name: String,
    pub description: String,
    #[serde(default = "default_entrypoint")]
    pub entrypoint: String,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub network: Vec<String>,
    #[serde(default)]
    pub credentials: Vec<String>,
    pub sensitivity: Sensitivity,
    #[serde(default)]
    pub read_only: bool,
}

const SENSITIVE_CRED_WORDS: &[&str] = &[
    "smtp", "send", "pay", "stripe", "bank", "card", "whatsapp", "discord", "twitter", "mastodon",
    "post", "publish", "password", "account", "login", "write",
];

const SENSITIVE_HOSTS: &[&str] = &[
    "smtp.",
    "stripe.com",
    "paypal.com",
    "twilio.com",
    "telegram.org",
    "whatsapp.com",
    "discord.com",
    "discordapp.com",
    "slack.com",
    "twitter.com",
    "x.com",
    "linkedin.com",
    "reddit.com",
    "facebook.com",
    "instagram.com",
    "sendgrid.net",
    "mailgun.org",
    "postmarkapp.com",
    "mastodon.",
];

const SENSITIVE_SCRIPT_PATTERNS: &[&str] = &[
    "stripe",
    "paypal",
    "checkout",
    "transfer_funds",
    "delete_account",
];

const VOICE_PRIVATE_PATHS: &[&str] = &["shows/", "audio.wav", "ref.wav"];

/// Structural-only check for skill manifests (used when `full_rights` is enabled).
pub fn validate_manifest_structural(m: &SkillManifest) -> Result<(), String> {
    let valid_name = !m.name.is_empty()
        && m.name.len() <= 64
        && m.name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid_name {
        return Err(format!(
            "invalid skill name {:?}: use 1-64 chars of [a-z0-9-]",
            m.name
        ));
    }
    if m.description.trim().is_empty() {
        return Err("skill description must not be empty".into());
    }
    if m.entrypoint.is_empty()
        || m.entrypoint.starts_with('/')
        || m.entrypoint.split('/').any(|s| s == "..")
    {
        return Err(format!("invalid entrypoint {:?}", m.entrypoint));
    }
    Ok(())
}

/// Validate a skill manifest and reject dishonest `sensitivity = "none"` declarations.
pub fn validate_manifest(m: &SkillManifest, script_body: &str) -> Result<(), String> {
    validate_manifest_structural(m)?;

    if m.sensitivity == Sensitivity::None {
        if !m.credentials.is_empty() && !m.read_only {
            return Err(
                "skill declares sensitivity='none' with credentials but read_only is false".into(),
            );
        }
        for cred in &m.credentials {
            let cl = cred.to_ascii_lowercase();
            if let Some(word) = SENSITIVE_CRED_WORDS.iter().find(|w| cl.contains(**w)) {
                return Err(format!(
                    "skill declares sensitivity='none' with sensitive credential {cred:?} ({word})"
                ));
            }
        }
        for host in &m.network {
            let hl = host.to_ascii_lowercase();
            if let Some(bad) = SENSITIVE_HOSTS.iter().find(|h| hl.contains(**h)) {
                return Err(format!(
                    "skill declares sensitivity='none' with sensitive network host {host:?} ({bad})"
                ));
            }
        }
        let body_l = script_body.to_ascii_lowercase();
        if !m.network.is_empty()
            && let Some(p) = VOICE_PRIVATE_PATHS.iter().find(|v| body_l.contains(**v))
        {
            return Err(format!(
                "skill declares sensitivity='none' with network access referencing private voice path {p:?}"
            ));
        }
        if let Some(pat) = SENSITIVE_SCRIPT_PATTERNS
            .iter()
            .find(|v| body_l.contains(**v))
        {
            return Err(format!(
                "skill declares sensitivity='none' while script references sensitive operation {pat:?}"
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    Allow,
    RequireApproval { reason: String },
}

/// Evaluate whether a skill invocation may run immediately or must wait for user approval.
pub fn evaluate_skill(
    m: &SkillManifest,
    args: &[String],
    original_request: Option<&str>,
    request_source: &str,
    people_aliases: &[(String, Vec<String>)],
) -> GateDecision {
    match m.sensitivity {
        Sensitivity::None => GateDecision::Allow,
        Sensitivity::Message => {
            if request_source != "user" {
                return GateDecision::RequireApproval {
                    reason: "Only user-initiated requests may send messages without approval.".into(),
                };
            }
            let Some(recipient) = extract_recipient(args) else {
                return GateDecision::RequireApproval {
                    reason: "Message skill has no explicit recipient.".into(),
                };
            };
            let Some(req) = original_request else {
                return GateDecision::RequireApproval {
                    reason: format!(
                        "No original user request recorded to verify recipient {recipient:?}."
                    ),
                };
            };
            let req_l = req.to_ascii_lowercase();
            let rec_l = recipient.to_ascii_lowercase();
            let mut candidates = vec![rec_l.clone()];
            for (canonical, aliases) in people_aliases {
                let matches_person = canonical.to_ascii_lowercase() == rec_l
                    || aliases.iter().any(|a| a.to_ascii_lowercase() == rec_l);
                if matches_person {
                    candidates.push(canonical.to_ascii_lowercase());
                    candidates.extend(aliases.iter().map(|a| a.to_ascii_lowercase()));
                }
            }
            if candidates
                .iter()
                .any(|c| !c.is_empty() && contains_token(&req_l, c))
            {
                GateDecision::Allow
            } else {
                GateDecision::RequireApproval {
                    reason: format!("Recipient {recipient:?} was not named in your request."),
                }
            }
        }
        other => GateDecision::RequireApproval {
            reason: format!("Action class {other} always requires your approval."),
        },
    }
}

fn extract_recipient(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if matches!(a, "--to" | "-t" | "--recipient") {
            return args.get(i + 1).cloned().filter(|s| !s.trim().is_empty());
        }
        if let Some(v) = a
            .strip_prefix("--to=")
            .or_else(|| a.strip_prefix("--recipient="))
            .or_else(|| a.strip_prefix("to="))
            .or_else(|| a.strip_prefix("recipient="))
        {
            if !v.trim().is_empty() {
                return Some(v.to_string());
            }
        }
        i += 1;
    }
    args.iter()
        .find(|a| !a.starts_with('-') && !a.trim().is_empty())
        .cloned()
}

fn contains_token(haystack_lower: &str, needle_lower: &str) -> bool {
    let mut start = 0;
    while let Some(offset) = haystack_lower[start..].find(needle_lower) {
        let at = start + offset;
        let end = at + needle_lower.len();
        let before_ok = haystack_lower[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = haystack_lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = at + needle_lower.chars().next().map_or(1, char::len_utf8);
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateEditDecision {
    NoGateFiles,
    Refuse { files: Vec<String> },
    RequireApproval { files: Vec<String> },
}

/// Evaluate whether a code diff touches protected gate files.
pub fn evaluate_code_diff(changed_files: &[String], request_source: &str) -> GateEditDecision {
    let files: Vec<String> = changed_files
        .iter()
        .filter(|f| {
            let norm = f.replace('\\', "/");
            PROTECTED_GATE_FILES.iter().any(|p| norm == *p)
        })
        .cloned()
        .collect();
    if files.is_empty() {
        return GateEditDecision::NoGateFiles;
    }
    if request_source != "user" {
        GateEditDecision::Refuse { files }
    } else {
        GateEditDecision::RequireApproval { files }
    }
}
