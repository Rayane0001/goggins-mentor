//! A chat as the daemon keeps it: resumed sessions, attached files, schedules and telling closed apps.

mod common;

use axum::http::StatusCode;
use common::{TOKEN, send, setup};
use goggins::api::AppState;
use goggins::{schedule, serve};
use serde_json::{Value, json};

async fn post(state: &AppState, uri: &str, key: &str, body: Value) -> (StatusCode, Value) {
    let headers = [("idempotency-key", key)];
    send(state, "POST", uri, Some(TOKEN), &headers, Some(body)).await
}

async fn ask(state: &AppState, key: &str, body: Value) -> String {
    let (status, v) = post(state, "/ask", key, body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    v["id"].as_str().unwrap().to_owned()
}

async fn get(state: &AppState, uri: &str) -> Value {
    let (status, v) = send(state, "GET", uri, Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v
}

async fn answer(state: &AppState, id: &str) -> String {
    for _ in 0..3 {
        let job = get(state, &format!("/jobs/{id}?wait=25")).await;
        if job["status"] == "done" {
            return job["answer"].as_str().unwrap().to_owned();
        }
        assert_ne!(job["status"], "failed", "{job}");
    }
    panic!("{id} never ended");
}

#[tokio::test]
async fn a_message_queued_behind_another_resumes_its_session() {
    let (_dir, state) = setup();
    let first = ask(&state, "a", json!({ "text": "SHOW-CALL one" })).await;
    let second = ask(
        &state,
        "b",
        json!({ "text": "SHOW-CALL two", "after": first }),
    )
    .await;
    serve::start_worker(state.clone()).unwrap();

    assert!(!answer(&state, &first).await.contains("--conversation"));
    let said = answer(&state, &second).await;
    assert!(said.contains("--conversation conv-1"), "{said}");
    assert!(!said.contains("SHOW-CALL one"), "{said}");
}

#[tokio::test]
async fn a_message_after_one_without_a_session_gets_the_words_instead() {
    let (_dir, state) = setup();
    let history = json!([{ "role": "human", "text": "older words" }]);
    let first = ask(&state, "a", json!({ "text": "plain", "history": history })).await;
    let second = ask(
        &state,
        "b",
        json!({ "text": "SHOW-CALL two", "after": first }),
    )
    .await;
    let lost = json!({ "text": "SHOW-CALL three", "after": "elsewhere", "history": history });
    let lost = ask(&state, "c", lost).await;
    serve::start_worker(state.clone()).unwrap();

    let said = answer(&state, &second).await;
    assert!(!said.contains("--conversation"), "{said}");
    let (older, newer) = (said.find("older words"), said.find("User: plain"));
    assert!(older.is_some() && older < newer, "{said}");
    assert!(answer(&state, &lost).await.contains("older words"));
}

#[tokio::test]
async fn attached_files_reach_the_agent_and_other_paths_do_not() {
    let (_dir, state) = setup();
    let file = json!({ "name": "../../run plan.txt", "data_b64": "Ni4gYW0=" });
    let (status, kept) = post(&state, "/attachments", "f", file).await;
    assert_eq!(status, StatusCode::CREATED, "{kept}");
    let path = kept["path"].as_str().unwrap().to_owned();
    assert!(path.starts_with(state.paths.attachments().to_str().unwrap()));
    assert!(path.ends_with("/run plan.txt"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "6. am");

    let escape = format!("{}/../state.db", state.paths.attachments().display());
    for bad in ["/etc/passwd", &escape] {
        let body = json!({ "text": "read it", "attachments": [bad] });
        let (status, _) = post(&state, "/ask", bad, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }

    let body = json!({ "text": "SHOW-CALL", "attachments": [path] });
    let id = ask(&state, "a", body).await;
    serve::start_worker(state.clone()).unwrap();
    let said = answer(&state, &id).await;
    assert!(said.contains(&format!("Attached files:\n{path}")), "{said}");
}

#[tokio::test]
async fn an_answer_nobody_waited_for_is_notified() {
    let (_dir, state) = setup();
    let left = ask(&state, "a", json!({ "text": "SHOW-CALL alone" })).await;
    serve::start_worker(state.clone()).unwrap();
    for _ in 0..100 {
        if state.db().get(&left).unwrap().unwrap().finished.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let notes = state.db().notifications_since(0).unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].title, "Goggins answered");

    let waited = ask(&state, "b", json!({ "text": "SLOW" })).await;
    get(&state, &format!("/jobs/{waited}?wait=25&after=0")).await;
    let stop = format!("/jobs/{waited}/stop");
    post(&state, &stop, "s", json!({})).await;
    get(&state, &format!("/jobs/{waited}?wait=25")).await;
    assert_eq!(state.db().notifications_since(0).unwrap().len(), 1);
}

#[tokio::test]
async fn a_schedule_runs_once_when_due_and_answers_in_its_own_chat() {
    let (_dir, state) = setup();
    let new = |calendar: &str| json!({ "title": "Weigh in", "calendar": calendar, "prompt": "SHOW-CALL weight" });
    for bad in ["whenever", "2001-01-01 09:00"] {
        let (status, v) = post(&state, "/schedules", bad, new(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    }
    let (status, added) = post(&state, "/schedules", "a", new("daily")).await;
    assert_eq!(status, StatusCode::CREATED, "{added}");
    let id = added["id"].as_str().unwrap().to_owned();
    assert!(!schedule::queue_due(&state.db()).unwrap(), "ran early");

    // Its time passed while the computer was off.
    state.db().set_schedule(&id, true, Some(1)).unwrap();
    assert!(schedule::queue_due(&state.db()).unwrap());
    assert!(!schedule::queue_due(&state.db()).unwrap(), "ran twice");
    serve::start_worker(state.clone()).unwrap();

    let chat = format!("schedule-{id}");
    let mut messages = Value::Null;
    for _ in 0..100 {
        let chats = state.db().chats_since(0).unwrap();
        if let Some(c) = chats.into_iter().find(|c| c.id == chat) {
            assert_eq!(c.title, "Weigh in");
            messages = c.messages;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(messages[0]["text"], "SHOW-CALL weight");
    assert_eq!(messages[1]["status"], "done");
    assert_eq!(state.db().notifications_since(0).unwrap()[0].title, "Weigh in");

    // The user can go on from it.
    let next = json!({ "text": "SHOW-CALL more", "after": messages[1]["id"] });
    let next = ask(&state, "n", next).await;
    assert!(answer(&state, &next).await.contains("--conversation conv-1"));

    let paused = json!({ "enabled": false });
    let uri = format!("/schedules/{id}");
    let (_, v) = send(&state, "PUT", &uri, Some(TOKEN), &[], Some(paused)).await;
    assert_eq!(v["enabled"], false, "{v}");
    let (status, _) = post(&state, &format!("{uri}/remove"), "r", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(get(&state, "/schedules").await, json!([]));
}
