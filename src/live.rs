//! What a running request is doing, read from the agent's stream-json output as it arrives.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

mod label;
use label::label;
pub use label::summary;

/// Characters kept of a tool call's input and of its output, and steps kept per request.
const DETAIL_CHARS: usize = 4000;
const MAX_STEPS: usize = 400;
/// A client that has not polled for this long is gone.
const WATCHED: Duration = Duration::from_secs(5);

/// The agent CLI conversation a chat continues in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub subscription: String,
    pub id: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepState {
    #[default]
    Done,
    Running,
    Failed,
}

/// One thing the agent did: a tool call, or words it said before going on to more tools.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// The tool's name; empty for words.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool: String,
    /// What the call does in the user's words, or the words said.
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub input: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    #[serde(default)]
    pub state: StepState,
}

impl Step {
    pub fn said(text: &str) -> Self {
        Self {
            label: text.trim().to_owned(),
            ..Self::default()
        }
    }
}

/// The steps a request took so far and the answer it is writing.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LiveView {
    pub version: u64,
    pub steps: Vec<Step>,
    pub draft: String,
}

#[derive(Default)]
struct Live {
    view: LiveView,
    cancel: Arc<AtomicBool>,
    /// The engine's id of each tool call still running, to its place in the steps.
    open: HashMap<String, usize>,
    conversation: Option<String>,
    /// When a client last looked.
    seen: Option<Instant>,
}

/// Live state of every running request, by task id.
#[derive(Clone, Default)]
pub struct Registry(Arc<Mutex<HashMap<String, Live>>>);

impl Registry {
    fn with<T>(&self, f: impl FnOnce(&mut HashMap<String, Live>) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Start tracking a request; the flag it returns is set when the user stops it.
    pub fn begin(&self, id: &str) -> Arc<AtomicBool> {
        self.with(|m| m.entry(id.to_owned()).or_default().cancel.clone())
    }

    /// Ask a tracked request to stop; false when it is not running.
    pub fn cancel(&self, id: &str) -> bool {
        self.with(|m| m.get(id).map(|l| l.cancel.store(true, Ordering::SeqCst)))
            .is_some()
    }

    /// Whether a client is waiting on this request right now.
    pub fn watched(&self, id: &str) -> bool {
        self.with(|m| m.get(id).and_then(|l| l.seen))
            .is_some_and(|at| at.elapsed() < WATCHED)
    }

    /// The live view as a client polls it: steps without what went in and out of them.
    pub fn poll(&self, id: &str) -> Option<LiveView> {
        self.with(|m| {
            let live = m.get_mut(id)?;
            live.seen = Some(Instant::now());
            let bare = |s: &Step| Step {
                tool: s.tool.clone(),
                label: s.label.clone(),
                state: s.state,
                ..Step::default()
            };
            Some(LiveView {
                version: live.view.version,
                steps: live.view.steps.iter().map(bare).collect(),
                draft: live.view.draft.clone(),
            })
        })
    }

    pub fn get(&self, id: &str) -> Option<LiveView> {
        self.with(|m| m.get(id).map(|l| l.view.clone()))
    }

    /// The engine's id of the conversation a request runs in.
    pub fn conversation(&self, id: &str) -> Option<String> {
        self.with(|m| m.get(id).and_then(|l| l.conversation.clone()))
    }

    /// Add words of Goggins's own to a request's steps.
    pub fn note(&self, id: &str, text: &str) {
        self.with(|m| {
            if let Some(live) = m.get_mut(id) {
                push(live, Step::said(text));
            }
        });
    }

    pub fn end(&self, id: &str) {
        self.with(|m| m.remove(id));
    }

    /// Read one line of agy or claude stream-json; the final answer when the line is a successful result.
    pub fn feed(&self, id: &str, line: &str, memory_root: &Path) -> Option<String> {
        let v: Value = serde_json::from_str(line).ok()?;
        self.with(|m| {
            let live = m.get_mut(id)?;
            match (v["event"].as_str(), v["type"].as_str()) {
                (Some("init"), _) => {
                    live.conversation = v["conversation_id"].as_str().map(str::to_owned);
                }
                (_, Some("system")) if v["subtype"] == "init" => {
                    live.conversation = v["session_id"].as_str().map(str::to_owned);
                }
                (Some("step_update"), _) => agy_step(live, &v["step_update"], memory_root),
                (Some("result"), _) => {
                    let r = &v["result"];
                    if r["status"] != "SUCCESS" {
                        return None;
                    }
                    // agy's response also holds what it said before its tools ("let me look"): the answer is what came after.
                    let after_tools = Some(live.view.draft.clone()).filter(|d| !d.trim().is_empty());
                    return after_tools.or_else(|| r["response"].as_str().map(str::to_owned));
                }
                (_, Some("stream_event")) => {
                    let e = &v["event"];
                    if e["type"] == "content_block_delta" {
                        if let Some(t) = e["delta"]["text"].as_str() {
                            write_draft(live, t);
                        }
                    }
                }
                (_, Some("assistant")) => {
                    for block in v["message"]["content"].as_array().into_iter().flatten() {
                        if block["type"] == "tool_use" {
                            let name = block["name"].as_str().unwrap_or("a tool");
                            let key = block["id"].as_str().map(str::to_owned);
                            call(live, key, name, &block["input"], memory_root);
                        }
                    }
                }
                (_, Some("user")) => {
                    for block in v["message"]["content"].as_array().into_iter().flatten() {
                        if block["type"] == "tool_result" {
                            let failed = block["is_error"] == true;
                            let key = block["tool_use_id"].as_str().unwrap_or_default();
                            finish_call(live, key, &text_of(&block["content"]), failed);
                        }
                    }
                }
                (_, Some("result")) => {
                    let ok = v["is_error"] != true;
                    return v["result"].as_str().filter(|_| ok).map(str::to_owned);
                }
                _ => {}
            }
            None
        })
    }
}

fn agy_step(live: &mut Live, s: &Value, memory_root: &Path) {
    match s["step_type"].as_str() {
        Some("tool") => {
            // agy reports a call when it starts and again when it ends, under one step index.
            let key = s["step_index"].as_i64().map(|i| i.to_string());
            let info = &s["tool_info"];
            let name = info["name"]
                .as_str()
                .or(s["tool_name"].as_str())
                .unwrap_or("a tool");
            if key.as_ref().is_none_or(|k| !live.open.contains_key(k)) {
                call(live, key.clone(), name, &info["parameters"], memory_root);
            }
            let state = s["state"].as_str().unwrap_or_default();
            if state != "ACTIVE" {
                let output = text_of(&info["output"]);
                let failed = matches!(state, "ERROR" | "FAILED")
                    || output
                        .strip_prefix("Command exited with code ")
                        .is_some_and(|rest| !rest.starts_with("0."));
                finish_call(live, &key.unwrap_or_default(), &output, failed);
            }
        }
        Some("agent_response") => {
            if let Some(t) = s["text_delta"].as_str() {
                write_draft(live, t);
            }
        }
        _ => {}
    }
}

fn push(live: &mut Live, step: Step) {
    let step = match live.view.steps.len() {
        n if n < MAX_STEPS => step,
        MAX_STEPS => Step::said("It took more steps than are kept here."),
        _ => return,
    };
    live.view.steps.push(step);
    live.view.version += 1;
}

/// A tool call starting: what was said before it becomes a step of its own.
fn call(live: &mut Live, key: Option<String>, name: &str, params: &Value, memory_root: &Path) {
    let said = std::mem::take(&mut live.view.draft);
    if !said.trim().is_empty() {
        push(live, Step::said(&said));
    }
    if let Some(key) = key {
        live.open.insert(key, live.view.steps.len());
    }
    push(
        live,
        Step {
            tool: name.to_owned(),
            label: label(name, params, memory_root),
            input: clip(&input_of(params)),
            output: String::new(),
            state: StepState::Running,
        },
    );
}

fn finish_call(live: &mut Live, key: &str, output: &str, failed: bool) {
    let Some(step) = live
        .open
        .remove(key)
        .and_then(|at| live.view.steps.get_mut(at))
    else {
        return;
    };
    step.output = clip(output);
    step.state = if failed {
        StepState::Failed
    } else {
        StepState::Done
    };
    live.view.version += 1;
}

fn write_draft(live: &mut Live, text: &str) {
    if text.is_empty() {
        return;
    }
    live.view.draft.push_str(text);
    live.view.version += 1;
}

/// A tool call's parameters as text: its command, or one `name: value` line each.
fn input_of(params: &Value) -> String {
    let Some(object) = params.as_object() else {
        return text_of(params);
    };
    if let Some(cmd) = object.iter().find_map(|(k, v)| {
        matches!(k.to_lowercase().as_str(), "command" | "commandline").then(|| v.as_str())?
    }) {
        return cmd.to_owned();
    }
    let text = |names: [&str; 2]| names.iter().find_map(|n| object.get(*n)?.as_str());
    if let (Some(old), Some(new)) = (
        text(["old_string", "TargetContent"]),
        text(["new_string", "ReplacementContent"]),
    ) {
        let path = text(["file_path", "TargetFile"]).unwrap_or_default();
        let signed = |sign: char, text: &str| -> String {
            text.lines().map(|l| format!("\n{sign} {l}")).collect()
        };
        return format!("{path}{}{}", signed('-', old), signed('+', new));
    }
    object
        .iter()
        .map(|(k, v)| match v.as_str() {
            Some(text) => format!("{k}: {text}"),
            None => format!("{k}: {v}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The words of a tool result, which is a string or a list of text blocks.
fn text_of(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

/// Keep the start and the end of a long text: the end of a command's output says how it went.
fn clip(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let count = text.chars().count();
    if count <= DETAIL_CHARS {
        return text;
    }
    let half = DETAIL_CHARS / 2;
    let head: String = text.chars().take(half).collect();
    let tail: String = text.chars().skip(count - half).collect();
    format!("{head}\n… {} characters left out …\n{tail}", count - half * 2)
}

#[cfg(test)]
mod tests;
