use super::label::{LABEL_CHARS, command_label, label, truncate};
use super::*;

const ROOT: &str = "/var/home/u/.local/share/goggins/memory";

fn run(lines: &[&str]) -> (Registry, Option<String>) {
    let r = Registry::default();
    r.begin("t");
    let mut answer = None;
    for l in lines {
        answer = r.feed("t", l, Path::new(ROOT)).or(answer);
    }
    (r, answer)
}

#[test]
fn agy_stream_gives_steps_draft_and_answer() {
    let (r, answer) = run(&[
        r#"{"event":"init","conversation_id":"c","init":{"cwd":"/tmp"}}"#,
        r#"{"event":"step_update","step_update":{"step_index":0,"state":"DONE","step_type":"user_input"}}"#,
        r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"Let me look."}}"#,
        r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"goggins search \"running plan\""}}}}"#,
        r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"goggins search \"running plan\""},"output":"x"}}}"#,
        r#"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","step_type":"tool","tool_info":{"name":"view_file","parameters":{"AbsolutePath":"/var/home/u/.local/share/goggins/memory/commitments.md"}}}}"#,
        r#"{"event":"step_update","step_update":{"step_index":4,"state":"ACTIVE","step_type":"agent_response","text_delta":"The current "}}"#,
        r#"{"event":"step_update","step_update":{"step_index":4,"state":"DONE","step_type":"agent_response","text_delta":"plan holds.\n"}}"#,
        r#"{"event":"result","result":{"status":"SUCCESS","response":"The current plan holds.\n"}}"#,
    ]);
    let v = r.get("t").unwrap();
    assert_eq!(
        labels(&v),
        [
            "Let me look.",
            "Searching memory for running plan",
            "Reading commitments.md"
        ]
    );
    assert_eq!(v.steps[1].input, "goggins search \"running plan\"");
    assert_eq!(v.steps[1].output, "x");
    assert_eq!(v.steps[1].state, StepState::Done);
    assert_eq!(v.steps[2].state, StepState::Running);
    assert_eq!(v.draft, "The current plan holds.\n");
    assert_eq!(r.conversation("t").as_deref(), Some("c"));
    assert_eq!(answer.as_deref(), Some("The current plan holds.\n"));
}

#[test]
fn a_chained_line_is_named_by_its_goggins_command_or_its_first() {
    assert_eq!(
        command_label(r#"ls -la && goggins search "push-up" || true"#),
        "Searching memory for push-up"
    );
    assert_eq!(
        command_label("ls -la domains; find journal | head"),
        "Running ls -la domains"
    );
    assert_eq!(command_label("goggins screen"), "Looking at your screen");
    assert_eq!(command_label("goggins schedule add x y z"), "Setting up a schedule");
    let outside = serde_json::json!({"Path": "/home/me/data/attachments/1/list.txt"});
    assert_eq!(label("read_file", &outside, Path::new("/m")), "Reading list.txt");
    let root = Path::new(ROOT);
    let shot = serde_json::json!({ "Path": root.join(".screens/a.png") });
    assert_eq!(label("read_file", &shot, root), "Looking at your screen");
}

#[test]
fn agy_answer_leaves_out_what_was_said_before_the_tools() {
    let (_, answer) = run(&[
        r#"{"event":"step_update","step_update":{"step_index":1,"state":"DONE","step_type":"agent_response","text_delta":"Hold on, taking a look."}}"#,
        r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"goggins screen"}}}}"#,
        r#"{"event":"step_update","step_update":{"step_index":3,"state":"DONE","step_type":"agent_response","text_delta":"You are on YouTube."}}"#,
        r#"{"event":"result","result":{"status":"SUCCESS","response":"Hold on, taking a look.You are on YouTube."}}"#,
    ]);
    assert_eq!(answer.as_deref(), Some("You are on YouTube."));
}

#[test]
fn failed_result_gives_no_answer() {
    let (_, answer) =
        run(&[r#"{"event":"result","result":{"status":"ERROR","response":"x"}}"#]);
    assert_eq!(answer, None);
    let (_, answer) = run(&[r#"{"type":"result","is_error":true,"result":"x"}"#]);
    assert_eq!(answer, None);
}

#[test]
fn claude_stream_gives_steps_draft_and_answer() {
    let delta = |t: &str| {
        format!(
            r#"{{"type":"stream_event","event":{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{t}"}}}}}}"#
        )
    };
    let (a, b) = (delta("Checking."), delta("Done."));
    let (r, answer) = run(&[
        r#"{"type":"system","subtype":"init","session_id":"s1"}"#,
        &a,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Checking."},{"type":"tool_use","name":"Edit","input":{"file_path":"/var/home/u/.local/share/goggins/memory/journal/today.md"}}]}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"git log --oneline\nwc -l x"}}]}}"#,
        &b,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"Done."}"#,
    ]);
    let v = r.get("t").unwrap();
    assert_eq!(
        labels(&v),
        [
            "Checking.",
            "Writing journal/today.md",
            "Running git log --oneline…"
        ]
    );
    assert_eq!(r.conversation("t").as_deref(), Some("s1"));
    assert_eq!(v.draft, "Done.");
    assert_eq!(answer.as_deref(), Some("Done."));
}

#[test]
fn cancel_sets_the_flag_of_a_running_request_only() {
    let r = Registry::default();
    let flag = r.begin("t");
    assert!(!r.cancel("other"));
    assert!(r.cancel("t"));
    assert!(flag.load(Ordering::SeqCst));
    r.end("t");
    assert!(r.get("t").is_none());
    assert_eq!(
        r.feed("t", r#"{"type":"result","result":"x"}"#, Path::new(ROOT)),
        None
    );
}

#[test]
fn long_labels_are_cut() {
    let long = format!("Running {}", "a".repeat(200));
    assert_eq!(truncate(long).chars().count(), LABEL_CHARS);
}

#[test]
fn claude_tool_results_land_on_their_call() {
    let (r, _) = run(&[
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Bash","input":{"command":"ls"}},{"type":"tool_use","id":"b","name":"Read","input":{"file_path":"/x/y.md","limit":3}}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","content":[{"type":"text","text":"body"}]},{"type":"tool_result","tool_use_id":"a","is_error":true,"content":"no such dir"}]}}"#,
    ]);
    let steps = r.get("t").unwrap().steps;
    assert_eq!(steps[0].output, "no such dir");
    assert_eq!(steps[0].state, StepState::Failed);
    assert_eq!(steps[1].output, "body");
    assert_eq!(steps[1].input, "file_path: /x/y.md\nlimit: 3");
    assert_eq!(steps[1].state, StepState::Done);
}

#[test]
fn a_failing_agy_command_is_a_failed_step_and_long_output_keeps_both_ends() {
    let long = "a".repeat(9000);
    let line = format!(
        r#"{{"event":"step_update","step_update":{{"step_index":2,"state":"DONE","step_type":"tool","tool_info":{{"name":"run_command","parameters":{{"CommandLine":"false"}},"output":"Command exited with code 1.\\n{long}END"}}}}}}"#
    );
    let (r, _) = run(&[&line]);
    let step = &r.get("t").unwrap().steps[0];
    assert_eq!(step.state, StepState::Failed);
    assert!(step.output.starts_with("Command exited") && step.output.ends_with("END"));
    assert!(step.output.len() < 4100);
}

fn labels(v: &LiveView) -> Vec<&str> {
    v.steps.iter().map(|s| s.label.as_str()).collect()
}

#[test]
fn a_summary_counts_what_was_done() {
    let step = |tool: &str, label: &str| Step {
        tool: tool.into(),
        label: label.into(),
        ..Step::default()
    };
    assert_eq!(summary(&[Step::said("Running late, sorry.")]), None);
    let steps = [
        step("Bash", "Running ls"),
        step("Bash", "Running cargo test"),
        step("Edit", "Writing core.md"),
        step("Bash", "Calling you"),
        Step::said("Done."),
    ];
    assert_eq!(
        summary(&steps).as_deref(),
        Some("Ran 2 commands, changed 1 file, took 1 other step")
    );
}

#[test]
fn an_edit_shows_as_removed_and_added_lines() {
    let (r, _) = run(&[
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Edit","input":{"file_path":"a.md","old_string":"one\ntwo","new_string":"three"}}]}}"#,
    ]);
    assert_eq!(r.get("t").unwrap().steps[0].input, "a.md\n- one\n- two\n+ three");
    let polled = r.poll("t").unwrap();
    assert!(polled.steps[0].input.is_empty() && r.watched("t"));
}
