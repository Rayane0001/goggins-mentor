use goggins::db::Db;
use goggins::settings::{self, Catalog, Settings};
use serde_json::{Value, json};

fn claude_discovered() -> Vec<settings::DiscoveredModel> {
    settings::parse_claude_models(
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"1","response":{"models":[{"value":"default","displayName":"Default","supportsEffort":true,"supportedEffortLevels":["low","high"]},{"value":"opus","displayName":"Opus","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},{"value":"sonnet","displayName":"Sonnet","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},{"value":"fable","displayName":"Fable","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},{"value":"claude-haiku-4-5","displayName":"Haiku 4.5","supportsEffort":false}]}}}"#,
    )
}

fn cat() -> Catalog {
    settings::catalog(
        settings::parse_agy_models(
            "Fetching available models...\ngemini-4-hydrogen-high\tH\ngemini-4-neon-low\tN\n\
             claude-opus-5-5-high\tO\ngemini-4-hydrogen-xhigh\tX\n",
        ),
        claude_discovered(),
    )
}

fn defaults() -> Value {
    json!({"roles": [
        {"role": "coordinator", "chain": [{"subscription": "agy", "model": "gemini-4-hydrogen-high"}]},
        {"role": "scout", "chain": [{"subscription": "agy", "model": "gemini-4-hydrogen-high"}]},
        {"role": "strategist", "chain": [
            {"subscription": "claude", "model": "opus", "effort": "high"},
            {"subscription": "agy", "model": "claude-opus-5-5-high"},
            {"subscription": "agy", "model": "gemini-4-hydrogen-xhigh"}
        ]},
        {"role": "builder", "chain": [{"subscription": "agy", "model": "gemini-4-hydrogen-high"}]}
    ]})
}

fn settings_of(v: Value) -> Settings {
    serde_json::from_value(v).unwrap()
}

fn check(v: Value) -> Result<(), String> {
    settings::validate(&settings_of(v), &cat(), &settings_of(defaults()))
}

#[test]
fn fresh_db_yields_todays_engines_and_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite");
    let db = Db::open(&path).unwrap();
    assert_eq!(
        serde_json::to_value(db.settings().unwrap()).unwrap(),
        defaults()
    );

    let mut v = defaults();
    v["roles"][1]["chain"] = json!([
        {"subscription": "agy", "model": "gemini-4-neon-low"},
        {"subscription": "agy", "model": "gemini-4-hydrogen-high"}
    ]);
    v["roles"][2]["chain"] = json!([{"subscription": "claude", "model": "fable", "effort": "max"}]);
    db.save_settings(&serde_json::from_value(v.clone()).unwrap())
        .unwrap();
    drop(db);

    let reopened = Db::open(&path).unwrap();
    assert_eq!(
        serde_json::to_value(reopened.settings().unwrap()).unwrap(),
        v
    );
}

#[test]
fn validation_accepts_allowed_chains() {
    let mut v = defaults();
    v["roles"][2]["chain"] = json!([
        {"subscription": "agy", "model": "gemini-4-neon-low"},
        {"subscription": "claude", "model": "sonnet", "effort": "low"}
    ]);
    check(v).unwrap();
}

#[test]
fn every_role_accepts_claude() {
    let mut v = defaults();
    for role in 0..4 {
        v["roles"][role]["chain"] =
            json!([{"subscription": "claude", "model": "opus", "effort": "high"}]);
    }
    check(v).unwrap();
}

#[test]
fn validation_rejects_what_the_catalog_does_not_allow() {
    let cases: [(&str, Value, &str); 9] = [
        ("/roles/0/chain/0/model", json!("gemini-9"), "no model"),
        ("/roles/2/chain/0/model", json!("haiku"), "no model"),
        ("/roles/2/chain/0/effort", json!("extreme"), "effort"),
        ("/roles/2/chain/0/effort", Value::Null, "needs an effort"),
        (
            "/roles/1/chain/0",
            json!({"subscription": "agy", "model": "gemini-4-neon-low", "effort": "high"}),
            "takes no effort",
        ),
        (
            "/roles/2/chain/0/subscription",
            json!("openai"),
            "not allowed",
        ),
        ("/roles/0/chain", json!([]), "1 to 1"),
        ("/roles/1/role", json!("builder"), "exactly once"),
        ("/roles/2/role", json!("scout"), "exactly once"),
    ];
    for (ptr, val, want) in cases {
        let mut v = defaults();
        *v.pointer_mut(ptr).unwrap() = val;
        let err = check(v).unwrap_err();
        assert!(err.contains(want), "{ptr}: {err}");
    }

    let mut v = defaults();
    v["roles"][0]["chain"] = json!([
        {"subscription": "agy", "model": "gemini-4-neon-low"},
        {"subscription": "agy", "model": "gemini-4-hydrogen-high"}
    ]);
    assert!(check(v).unwrap_err().contains("1 to 1"));

    let mut v = defaults();
    let e = json!({"subscription": "agy", "model": "gemini-4-neon-low"});
    v["roles"][1]["chain"] = json!([e, e]);
    assert!(check(v).unwrap_err().contains("already in the chain"));

    let mut v = defaults();
    let e = json!({"subscription": "agy", "model": "gemini-4-neon-low"});
    v["roles"][2]["chain"] = json!([e, e, e, e]);
    assert!(check(v).unwrap_err().contains("1 to 3"));
}

#[test]
fn a_saved_engine_agy_stopped_listing_stays_valid_in_its_role_only() {
    let mut saved = defaults();
    saved["roles"][2]["chain"][1]["model"] = json!("claude-opus-4-high");
    let mut v = saved.clone();
    v["roles"][0]["chain"] = json!([{"subscription": "claude", "model": "opus", "effort": "high"}]);
    settings::validate(&settings_of(v.clone()), &cat(), &settings_of(saved.clone())).unwrap();

    v["roles"][1]["chain"] = json!([{"subscription": "agy", "model": "claude-opus-4-high"}]);
    let err = settings::validate(&settings_of(v), &cat(), &settings_of(saved)).unwrap_err();
    assert!(err.contains("scout engine 1") && err.contains("no model"), "{err}");
}

#[test]
fn the_catalog_names_every_model() {
    let cat = cat();
    let names = |i: usize| &cat.subscriptions[i].labels;
    assert_eq!(names(0)["gemini-4-hydrogen-high"], "H");
    assert_eq!(names(0).len(), cat.subscriptions[0].models.len());
    assert_eq!(names(1)["sonnet"], "Sonnet");
    assert_eq!(names(1).len(), cat.subscriptions[1].models.len());
    assert!(!cat.subscriptions[1].models.contains(&"default".into()));
    assert_eq!(
        settings::efforts_for(&cat.subscriptions[1], "claude-haiku-4-5"),
        &[] as &[String]
    );
}

#[test]
fn parse_agy_models_handles_tabs_spaces_ansi_and_spinner_frames() {
    let raw = "\r\x1b[2K⠋ Fetching available models...\r\x1b[2Kgemini-helium-high   Gemini Helium (High)\n\
               gemini-4-hydrogen-high\tGemini Hydrogen (High)\n\
               \x1b[32mgemini-pro-orchestrator-neon\x1b[0m  Orchestrator (Neon)\n";
    let got = settings::parse_agy_models(raw);
    assert_eq!(
        got,
        vec![
            ("gemini-helium-high".into(), "Gemini Helium (High)".into()),
            ("gemini-4-hydrogen-high".into(), "Gemini Hydrogen (High)".into()),
            ("gemini-pro-orchestrator-neon".into(), "Orchestrator (Neon)".into()),
        ]
    );
}

#[test]
fn validate_enforces_per_model_efforts_and_future_effort_levels() {
    let cat = settings::catalog(
        vec![],
        settings::parse_claude_models(
            r#"{"response":{"response":{"models":[{"value":"claude-haiku-4-5","displayName":"Haiku 4.5","supportsEffort":false},{"value":"claude-future-9","displayName":"Future 9","supportsEffort":true,"supportedEffortLevels":["low","ultra"]}]}}}"#,
        ),
    );
    let mut v = defaults();
    v["roles"][0]["chain"] = json!([{"subscription":"claude","model":"claude-haiku-4-5"}]);
    v["roles"][1]["chain"] = json!([{"subscription":"claude","model":"claude-future-9","effort":"ultra"}]);
    settings::validate(&settings_of(v.clone()), &cat, &settings_of(defaults())).unwrap();

    v["roles"][0]["chain"] = json!([{"subscription":"claude","model":"claude-haiku-4-5","effort":"high"}]);
    assert!(
        settings::validate(&settings_of(v), &cat, &settings_of(defaults()))
            .unwrap_err()
            .contains("takes no effort")
    );
}
