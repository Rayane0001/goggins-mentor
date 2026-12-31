use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agents;

/// One engine of a role's chain: a subscription CLI and the model it runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Engine {
    pub subscription: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl Engine {
    /// Shown as `Engine: ...` and used as the cooldown key; effort is left out
    /// so a key stays stable for a subscription and model.
    pub fn label(&self) -> String {
        format!("{} {}", self.subscription, self.model)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoleChain {
    pub role: String,
    pub chain: Vec<Engine>,
}

/// Which engines run each agent role, in fallback order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub roles: Vec<RoleChain>,
}

/// What a role allows, and the chain it runs until the user changes it.
#[derive(Debug, Serialize)]
pub struct RoleSpec {
    pub role: &'static str,
    pub label: &'static str,
    pub subscriptions: &'static [&'static str],
    pub max_chain: usize,
    #[serde(skip)]
    default: &'static [DefaultEngine],
}

/// Subscription, model, effort.
type DefaultEngine = (&'static str, &'static str, Option<&'static str>);
const CLAUDE: DefaultEngine = ("claude", "opus", Some("high"));

impl RoleSpec {
    pub fn default_chain(&self) -> Vec<Engine> {
        // Most defaults run on agy, and would fail the first message of someone who has only Claude Code.
        let default = if !agents::installed("GOGGINS_AGY", "agy")
            && agents::installed("GOGGINS_CLAUDE", "claude")
        {
            &[CLAUDE]
        } else {
            self.default
        };
        default
            .iter()
            .map(|&(subscription, model, effort)| Engine {
                subscription: subscription.into(),
                model: model.into(),
                effort: effort.map(Into::into),
            })
            .collect()
    }
}

pub static ROLES: [RoleSpec; 4] = [
    RoleSpec {
        role: "coordinator",
        label: "Coordinator",
        subscriptions: &["agy", "claude"],
        max_chain: 1,
        default: &[("agy", "gemini-4-hydrogen-high", None)],
    },
    RoleSpec {
        role: "scout",
        label: "Scout",
        subscriptions: &["agy", "claude"],
        max_chain: 3,
        default: &[("agy", "gemini-4-hydrogen-high", None)],
    },
    RoleSpec {
        role: "strategist",
        label: "Strategist",
        subscriptions: &["agy", "claude"],
        max_chain: 3,
        default: &[
            CLAUDE,
            ("agy", "claude-opus-5-5-high", None),
            ("agy", "gemini-4-hydrogen-xhigh", None),
        ],
    },
    RoleSpec {
        role: "builder",
        label: "Builder",
        subscriptions: &["agy", "claude"],
        max_chain: 3,
        default: &[("agy", "gemini-4-hydrogen-high", None)],
    },
];

pub fn role(name: &str) -> Option<&'static RoleSpec> {
    ROLES.iter().find(|r| r.role == name)
}

/// One live model reported by a subscription CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub efforts: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Subscription {
    pub id: &'static str,
    pub label: &'static str,
    pub models: Vec<String>,
    /// The name to show for each model id.
    pub labels: BTreeMap<String, String>,
    /// Deduplicated union of effort levels across this subscription's models.
    pub efforts: Vec<String>,
    /// Exact effort levels supported per model id (empty list = model takes no effort).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_efforts: BTreeMap<String, Vec<String>>,
}

/// Return the exact allowed effort levels for `model` on `sub`.
pub fn efforts_for<'a>(sub: &'a Subscription, model: &str) -> &'a [String] {
    sub.model_efforts
        .get(model)
        .map_or(sub.efforts.as_slice(), Vec::as_slice)
}

/// Every subscription with its live models, and every role with what it allows.
#[derive(Debug, Serialize)]
pub struct Catalog {
    pub subscriptions: Vec<Subscription>,
    pub roles: &'static [RoleSpec],
}

/// Build the catalog solely from live discovered models of each subscription CLI.
pub fn catalog(
    agy_models: Vec<(String, String)>,
    claude_models: Vec<DiscoveredModel>,
) -> Catalog {
    let mut claude_efforts = Vec::new();
    let mut claude_model_efforts = BTreeMap::new();
    let mut claude_labels = BTreeMap::new();
    let mut claude_ids = Vec::with_capacity(claude_models.len());
    for m in claude_models {
        for e in &m.efforts {
            if !claude_efforts.contains(e) {
                claude_efforts.push(e.clone());
            }
        }
        claude_model_efforts.insert(m.id.clone(), m.efforts);
        claude_labels.insert(m.id.clone(), m.label);
        claude_ids.push(m.id);
    }

    Catalog {
        subscriptions: vec![
            Subscription {
                id: "agy",
                label: "Google subscription (Antigravity)",
                models: agy_models.iter().map(|(id, _)| id.clone()).collect(),
                labels: agy_models.into_iter().collect(),
                efforts: Vec::new(),
                model_efforts: BTreeMap::new(),
            },
            Subscription {
                id: "claude",
                label: "Claude subscription (Claude Code)",
                models: claude_ids,
                labels: claude_labels,
                efforts: claude_efforts,
                model_efforts: claude_model_efforts,
            },
        ],
        roles: &ROLES,
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Parse `agy models` output (tab-separated or space-aligned columns), stripping spinner frames and ANSI codes.
pub fn parse_agy_models(out: &str) -> Vec<(String, String)> {
    let mut models = Vec::new();
    for raw in out.lines() {
        let after_cr = raw.rsplit('\r').next().unwrap_or(raw);
        let cleaned = strip_ansi(after_cr);
        let line = cleaned.trim();
        if line.is_empty() || line.starts_with("Fetching ") {
            continue;
        }
        let parsed = if let Some((id, name)) = line.split_once('\t') {
            Some((id.trim(), name.trim()))
        } else if let Some(pos) = line.find("  ") {
            let id = line[..pos].trim();
            let name = line[pos..].trim();
            if !id.is_empty() && !id.contains(' ') && !name.is_empty() {
                Some((id, name))
            } else {
                None
            }
        } else {
            None
        };
        if let Some((id, name)) = parsed
            && !id.is_empty()
        {
            models.push((
                id.to_string(),
                if name.is_empty() { id } else { name }.to_string(),
            ));
        }
    }
    models
}

/// Parse Claude Code's `stream-json` `initialize` `control_response` into live discovered models.
pub fn parse_claude_models(out: &str) -> Vec<DiscoveredModel> {
    let mut models = Vec::new();
    for line in out.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(arr) = v
            .pointer("/response/response/models")
            .or_else(|| v.get("models"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for item in arr {
            let Some(id) = item
                .get("value")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let label = item
                .get("displayName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_string();
            let supports_effort = item.get("supportsEffort").and_then(Value::as_bool);
            let efforts = if supports_effort == Some(false) {
                Vec::new()
            } else {
                item.get("supportedEffortLevels")
                    .and_then(Value::as_array)
                    .map(|levels| {
                        levels
                            .iter()
                            .filter_map(Value::as_str)
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default()
            };
            models.push(DiscoveredModel {
                id: id.to_string(),
                label,
                efforts,
            });
        }
        if !models.is_empty() {
            break;
        }
    }
    if models.iter().any(|m| m.id != "default") {
        models.retain(|m| m.id != "default");
    }
    models
}

/// Check settings against the live catalog: every role exactly once, each chain allowed for its role.
/// An engine already in `saved` for its role stays valid when a CLI stops listing its model, so a
/// change to one role never fails on another role's untouched chain.
pub fn validate(s: &Settings, cat: &Catalog, saved: &Settings) -> Result<(), String> {
    for spec in &ROLES {
        let n = s.roles.iter().filter(|r| r.role == spec.role).count();
        if n != 1 {
            return Err(format!(
                "role {} must appear exactly once, found {n}",
                spec.role
            ));
        }
    }
    for rc in &s.roles {
        let spec = role(&rc.role).ok_or_else(|| format!("unknown role {:?}", rc.role))?;
        let len = rc.chain.len();
        if !(1..=spec.max_chain).contains(&len) {
            return Err(format!(
                "{} takes 1 to {} engines, got {len}",
                spec.role, spec.max_chain
            ));
        }
        for (i, e) in rc.chain.iter().enumerate() {
            let at = format!("{} engine {}", spec.role, i + 1);
            if !spec.subscriptions.contains(&e.subscription.as_str()) {
                return Err(format!(
                    "{at}: subscription {:?} is not allowed",
                    e.subscription
                ));
            }
            let sub = cat.subscriptions.iter().find(|c| c.id == e.subscription);
            let sub =
                sub.ok_or_else(|| format!("{at}: unknown subscription {:?}", e.subscription))?;
            let kept = saved
                .roles
                .iter()
                .any(|r| r.role == rc.role && r.chain.iter().any(|k| k.label() == e.label()));
            if !kept && !sub.models.contains(&e.model) {
                return Err(format!("{at}: {} has no model {:?}", sub.id, e.model));
            }
            let model_listed = sub.models.contains(&e.model);
            if model_listed || !kept {
                let allowed_efforts = efforts_for(sub, &e.model);
                match (&e.effort, allowed_efforts.is_empty()) {
                    (Some(effort), true) => {
                        return Err(format!("{at}: {} takes no effort, got {effort:?}", sub.id));
                    }
                    (None, false) => return Err(format!("{at}: {} needs an effort", sub.id)),
                    (Some(effort), false)
                        if !allowed_efforts.iter().any(|a| a == effort) =>
                    {
                        return Err(format!("{at}: effort {effort:?} is not allowed"));
                    }
                    _ => {}
                }
            }
            if rc.chain[..i].iter().any(|p| p.label() == e.label()) {
                return Err(format!("{at}: {} is already in the chain", e.label()));
            }
        }
    }
    Ok(())
}
