use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use goggins::api::{self, AppState};
use goggins::coordinator;
use goggins::memory;
use goggins::paths::Paths;
use goggins::sandbox::{self, Launch, NetworkPolicy};

#[test]
#[ignore]
fn e2e_answers_from_memory() {
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();

    fs::write(
        p.memory.join("core.md"),
        "# Core\n\nThe user's five-year goal is to run a company of 50 people.\n",
    )
    .unwrap();
    memory::commit(&p, "seed core.md").unwrap();

    let out = coordinator::handle(&p, "What is my five-year goal?", None, None, "e2e-1", "", &goggins::live::Registry::default()).unwrap();
    assert!(
        out.failure.is_none(),
        "coordinator failed: {:?}, answer: {:?}",
        out.failure,
        out.answer
    );
    let answer = out.answer.expect("expected answer from agy");
    assert!(answer.contains("50"), "answer did not mention 50: {answer}");
    assert!(
        !answer.contains("core.md"),
        "answer talked about its memory files: {answer}"
    );
}

#[test]
#[ignore]
fn e2e_no_plugins_inside() {
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();

    let out = sandbox::run(
        &p,
        &Launch {
            program: PathBuf::from("agy"),
            args: vec!["plugin".into(), "list".into()],
            timeout: Duration::from_secs(30),
            extra_ro: Vec::new(),
            memory: true,
            claude: false,
            dbus_secrets: true,
            network: NetworkPolicy::Direct,
            workdir: None,
            env: Vec::new(),
        },
    )
    .unwrap();
    assert!(!out.timed_out);
    assert_eq!(out.status, Some(0), "stderr: {}", out.stderr);
    assert!(
        out.stdout.contains("No plugins installed."),
        "unexpected stdout: {}",
        out.stdout
    );
}

#[test]
#[ignore]
fn e2e_opus_only_when_complex() {
    let _ = env!("CARGO_BIN_EXE_goggins");
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();

    fs::write(
        p.memory.join("core.md"),
        "# Core\n\nSenior software engineer, 28, EUR 40k savings, EUR 95k salary.\n\
         Weighing quitting to bootstrap a B2B SaaS vs joining a seed startup at EUR 75k + 1.5% equity.\n",
    )
    .unwrap();
    memory::commit(&p, "seed core.md").unwrap();

    let state = AppState::open(p.clone(), "e2e-api-token".into()).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = state.clone();
    let server = rt.spawn(async move {
        axum::serve(listener, api::router(server_state))
            .await
            .unwrap();
    });

    let prev_addr = std::env::var_os("GOGGINS_ADDR");
    unsafe { std::env::set_var("GOGGINS_ADDR", addr.to_string()) };

    let run = |req: &str| {
        let id = state.db().create_task(req, None, None).unwrap();
        let tok = state.db().set_running(&id).unwrap();
        let out = coordinator::handle(&p, req, None, None, &id, &tok, &goggins::live::Registry::default()).unwrap();
        state
            .db()
            .finish(&id, out.answer.as_deref(), out.failure.as_deref())
            .unwrap();
        assert!(
            out.failure.is_none(),
            "coordinator failed: {:?}",
            out.failure
        );
        id
    };

    let complex_id = run(
        "I need a deep strategic decision on my career and finances: should I quit my EUR 95k job \
         to bootstrap a B2B SaaS on EUR 40k savings, or take the seed startup offer at EUR 75k + \
         1.5% equity? Challenge my assumptions and give a clear recommendation with trade-offs.",
    );
    let trivial_id = run("What is my current age according to my memory?");

    unsafe {
        match prev_addr {
            Some(v) => std::env::set_var("GOGGINS_ADDR", v),
            None => std::env::remove_var("GOGGINS_ADDR"),
        }
    }
    server.abort();

    let log = state.db().activity_since(0).unwrap();
    assert!(
        log.iter()
            .any(|a| a.task_id.as_deref() == Some(complex_id.as_str()) && a.actor == "strategist"),
        "expected strategist call for complex request: {log:?}"
    );
    assert!(
        !log.iter()
            .any(|a| a.task_id.as_deref() == Some(trivial_id.as_str()) && a.actor == "strategist"),
        "unexpected strategist call for trivial request: {log:?}"
    );
}
