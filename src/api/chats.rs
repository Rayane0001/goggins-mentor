//! The chats every device shares: the daemon holds them, each device follows what changes.

use super::*;
use crate::db::SyncedChat;

#[derive(Deserialize)]
pub(super) struct ChatsAfter {
    /// The last revision this device has seen.
    #[serde(default)]
    after: i64,
    #[serde(default)]
    wait: u64,
}

/// Chats changed since a revision, waiting `wait` seconds (at most 25) for one to change.
pub(super) async fn chats_get(
    State(s): State<AppState>,
    Query(q): Query<ChatsAfter>,
) -> ApiResult<Json<Value>> {
    let deadline = Instant::now() + Duration::from_secs(q.wait.min(MAX_WAIT_SECS));
    loop {
        let (rev, chats) = s.db().chats_after(q.after)?;
        if !chats.is_empty() || Instant::now() >= deadline {
            return Ok(Json(json!({ "rev": rev, "chats": chats })));
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

#[derive(Deserialize)]
pub(super) struct ChatsSync {
    chats: Vec<SyncedChat>,
}

pub(super) async fn chats_sync(
    State(s): State<AppState>,
    Json(body): Json<ChatsSync>,
) -> ApiResult<Json<Vec<SyncedChat>>> {
    Ok(Json(s.db().upsert_chats(&body.chats)?))
}
