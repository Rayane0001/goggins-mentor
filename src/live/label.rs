//! A tool call told in the user's words.

use std::path::Path;

use serde_json::Value;

use super::Step;

pub(super) const LABEL_CHARS: usize = 100;

/// A tool call in the user's words: what it does and, for a file, its path inside memory.
pub(super) fn label(tool: &str, params: &Value, memory_root: &Path) -> String {
    let param = |pred: &dyn Fn(&str) -> bool| {
        params.as_object().and_then(|o| {
            o.iter()
                .find(|(k, v)| pred(&k.to_lowercase()) && v.is_string())
                .and_then(|(_, v)| v.as_str())
        })
    };
    let text = if let Some(cmd) = param(&|k| k == "commandline" || k == "command") {
        command_label(cmd.trim())
    } else {
        let tool_l = tool.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| tool_l.contains(w));
        let target = param(&|k| k.contains("path") || k.contains("file"))
            .map(|p| {
                let path = Path::new(p);
                match path.strip_prefix(memory_root) {
                    Ok(rel) => rel.display().to_string(),
                    // Elsewhere on the computer, the name says enough; the step holds the whole path.
                    Err(_) if path.is_absolute() => path
                        .file_name()
                        .map_or_else(|| p.to_owned(), |n| n.to_string_lossy().into_owned()),
                    Err(_) => p.to_owned(),
                }
            })
            .or_else(|| param(&|k| k == "pattern" || k == "query").map(str::to_owned));
        let verb = if has(&["write", "edit", "replace", "create"]) {
            "Writing"
        } else if has(&["read", "view"]) {
            "Reading"
        } else if has(&["list", "find", "grep", "glob", "search"]) {
            "Looking through"
        } else {
            return truncate(format!("Using {tool}"));
        };
        match target.filter(|t| !t.is_empty()) {
            // A screenshot's file name means nothing to the user.
            Some(t) if t.starts_with(crate::memory::SCREENS) => "Looking at your screen".into(),
            Some(t) => format!("{verb} {t}"),
            None => format!("{verb} memory"),
        }
    };
    truncate(text)
}

/// A shell line in the user's words: its goggins command when one is chained in, else its first command.
pub(super) fn command_label(line: &str) -> String {
    let mut parts = line
        .split(['&', '|', ';'])
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let first = parts.clone().next().unwrap_or(line);
    let cmd = parts.find(|p| p.starts_with("goggins ")).unwrap_or(first);
    let rest = |prefix: &str| {
        cmd.strip_prefix(prefix)
            .map(|r| r.trim().trim_matches(['"', '\'']))
    };
    if let Some(q) = rest("goggins search ") {
        format!("Searching memory for {q}")
    } else if let Some(e) = rest("goggins related ") {
        format!("Looking at what is linked to {e}")
    } else if cmd.starts_with("goggins facts") {
        "Checking accountability and patterns".into()
    } else if let Some(q) = rest("goggins scout ") {
        format!("Searching the web: {q}")
    } else if cmd.starts_with("goggins screen") {
        "Looking at your screen".into()
    } else if cmd.starts_with("goggins triage-set") {
        "Triaging incoming items".into()
    } else if cmd.starts_with("goggins notify") {
        "Sending a notification".into()
    } else if cmd.starts_with("goggins schedule add") {
        "Setting up a schedule".into()
    } else if cmd.starts_with("goggins schedule") {
        "Checking the schedules".into()
    } else if cmd.starts_with("goggins call") {
        "Calling you".into()
    } else if cmd.starts_with("goggins email-self") {
        "Sending you an email".into()
    } else if cmd.starts_with("goggins skill list") {
        "Listing skills".into()
    } else if let Some(rest_s) = rest("goggins skill run ") {
        format!("Running skill {rest_s}")
    } else if let Some(need) = rest("goggins build ") {
        format!("Building {need}")
    } else if cmd.starts_with("goggins strategist") {
        "Thinking it through in depth".into()
    } else {
        format!("Running {cmd}")
    }
}

pub(super) fn truncate(s: String) -> String {
    let line = s.lines().next().unwrap_or_default();
    if line.chars().count() <= LABEL_CHARS && line.len() == s.len() {
        return s;
    }
    let cut: String = line.chars().take(LABEL_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// What a request did, counted: "Ran 3 commands, changed 1 file"; none when it only talked.
pub fn summary(steps: &[Step]) -> Option<String> {
    let count = |verbs: &[&str]| {
        let done = |s: &&Step| verbs.iter().any(|v| s.label.starts_with(v));
        steps.iter().filter(|s| !s.tool.is_empty()).filter(done).count()
    };
    let total = steps.iter().filter(|s| !s.tool.is_empty()).count();
    let (ran, wrote) = (count(&["Running "]), count(&["Writing "]));
    let read = count(&["Reading "]);
    let searched = count(&["Searching ", "Looking through "]);
    let parts: Vec<String> = [
        ("ran", ran, "command"),
        ("changed", wrote, "file"),
        ("read", read, "file"),
        ("searched", searched, "time"),
        ("took", total - ran - wrote - read - searched, "other step"),
    ]
    .into_iter()
    .filter(|(_, n, _)| *n > 0)
    .map(|(verb, n, noun)| format!("{verb} {n} {noun}{}", if n == 1 { "" } else { "s" }))
    .collect();
    let text = parts.join(", ");
    let first = text.chars().next()?;
    Some(first.to_uppercase().chain(text.chars().skip(1)).collect())
}
