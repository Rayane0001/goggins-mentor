//! Memory: its files, and searching them.

use super::*;
use crate::index;

/// Every Markdown file of the memory repository, as paths relative to its root.
pub(super) async fn memory_list(State(s): State<AppState>) -> ApiResult<Json<Vec<String>>> {
    let root = s.paths.memory_resolved()?;
    let mut files: Vec<String> = walkdir::WalkDir::new(&root)
        .into_iter()
        .filter_entry(|e| e.file_name() != ".git")
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "md"))
        .filter_map(|e| {
            Some(
                e.path()
                    .strip_prefix(&root)
                    .ok()?
                    .to_string_lossy()
                    .into_owned(),
            )
        })
        .collect();
    files.sort();
    Ok(Json(files))
}

/// One memory file as text; anything resolving outside the repository is not found.
pub(super) async fn memory_file(State(s): State<AppState>, Path(path): Path<String>) -> ApiResult<String> {
    let file = s
        .paths
        .memory_file(&path)?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no memory file {path}")))?;
    Ok(std::fs::read_to_string(file).map_err(anyhow::Error::from)?)
}

#[derive(Deserialize)]
pub(super) struct Search {
    q: String,
}

/// The memory sections that match a search, best first.
pub(super) async fn memory_search(
    State(s): State<AppState>,
    Query(q): Query<Search>,
) -> ApiResult<Json<Vec<index::Card>>> {
    let p = s.paths.clone();
    let cards = tokio::task::spawn_blocking(move || index::search(&p, &q.q, 30))
        .await
        .map_err(anyhow::Error::from)??;
    Ok(Json(cards))
}
