//! One chat on several devices: the daemon merges what each one sends and tells the others.

mod common;

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::{TOKEN, send, setup};
use goggins::api::AppState;
use serde_json::{Value, json};

async fn push(state: &AppState, chat: Value) -> Value {
    let body = json!({ "chats": [chat] });
    let (status, v) = send(state, "POST", "/chats/sync", Some(TOKEN), &[], Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v[0].clone()
}

async fn after(state: &AppState, rev: i64, wait: u64) -> Value {
    let uri = format!("/chats?after={rev}&wait={wait}");
    let (status, v) = send(state, "GET", &uri, Some(TOKEN), &[], None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v
}

fn turn(key: &str, time: i64, status: &str) -> [Value; 2] {
    [
        json!({ "role": "human", "turn": key, "text": key, "time": time }),
        json!({ "role": "agent", "key": key, "id": key, "time": time, "status": status, "text": status }),
    ]
}

fn keys(chat: &Value) -> Vec<String> {
    let messages = chat["messages"].as_array().unwrap();
    messages.iter().filter_map(|m| Some(m["key"].as_str()?.to_owned())).collect()
}

#[tokio::test]
async fn a_waiting_device_hears_of_a_change_and_an_echo_changes_nothing() {
    let (_dir, state) = setup();
    let chat = json!({ "id": "c", "title": "Plan", "updated": 10, "messages": turn("a", 10, "pending") });
    let other = state.clone();
    let sent = chat.clone();
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        push(&other, sent).await
    });
    let began = Instant::now();
    let news = after(&state, 0, 10).await;
    assert!(began.elapsed() < Duration::from_secs(3), "waited for nothing");
    assert_eq!(news["chats"][0]["title"], "Plan");
    let stored = writer.await.unwrap();

    push(&state, chat).await;
    push(&state, stored).await;
    let rev = news["rev"].as_i64().unwrap();
    assert_eq!(after(&state, rev, 0).await["chats"], json!([]), "an echo made a new revision");
    // A device that followed another database starts over.
    assert_eq!(after(&state, rev + 50, 0).await["chats"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_stale_copy_never_undoes_an_answer_an_edit_or_a_name() {
    let (_dir, state) = setup();
    let [q, a] = turn("a", 10, "done");
    let [q2, a2] = turn("b", 20, "done");
    push(&state, json!({ "id": "c", "title": "Old", "updated": 20, "messages": [q, a, q2, a2] })).await;
    // Another device edited the second turn, asked the first again and named the chat.
    let [q3, a3] = turn("e", 30, "done");
    let mut again = turn("a2", 10, "done");
    again[0]["turn"] = json!("a");
    again[1]["tried"] = json!(["a"]);
    let [q, a] = again;
    push(&state, json!({ "id": "c", "title": "Named", "edited": 31, "updated": 30, "gone": ["t:b", "k:b"], "messages": [q, a, q3, a3] })).await;

    let [q, a] = turn("a", 10, "pending");
    let [q2, a2] = turn("b", 20, "done");
    let [q3, a3] = turn("e", 30, "pending");
    let stale = json!({ "id": "c", "title": "Old", "updated": 40, "messages": [q, a, q2, a2, q3, a3] });
    let chat = push(&state, stale).await;
    assert_eq!(chat["title"], "Named");
    assert_eq!(keys(&chat), ["a2", "e"], "{chat}");
    assert_eq!(chat["messages"].as_array().unwrap().len(), 4, "{chat}");
    assert_eq!(chat["messages"][3]["status"], "done", "{chat}");
}

#[tokio::test]
async fn a_deleted_chat_stays_deleted_until_a_newer_message_or_undo() {
    let (_dir, state) = setup();
    let whole = json!({ "id": "c", "title": "Plan", "updated": 10, "messages": turn("a", 10, "done") });
    push(&state, whole.clone()).await;
    let gone = push(&state, json!({ "id": "c", "deleted": true, "edited": 20, "messages": [] })).await;
    assert_eq!((&gone["deleted"], &gone["messages"]), (&json!(true), &json!([])));
    let stale = push(&state, whole.clone()).await;
    assert_eq!((&stale["deleted"], &stale["messages"]), (&json!(true), &json!([])));

    let mut undone = whole.clone();
    undone["edited"] = json!(21);
    let undone = push(&state, undone).await;
    assert_eq!((&undone["deleted"], &undone["title"]), (&json!(false), &json!("Plan")));
    assert_eq!(keys(&undone), ["a"]);

    push(&state, json!({ "id": "c", "deleted": true, "edited": 30, "messages": [] })).await;
    let revived = push(&state, json!({ "id": "c", "title": "Plan", "updated": 40, "messages": turn("b", 40, "done") })).await;
    assert_eq!(revived["deleted"], json!(false));
}
