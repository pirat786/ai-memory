use aimem_core::graph::{self, Diagram, ProjectTree, Report, Stats, Storage, TreeSymbol};
use std::path::PathBuf;

async fn background<T: Send + 'static>(
    task: impl FnOnce() -> aimem_core::db::Result<T> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn graph_status(project_id: String) -> Result<Option<Stats>, String> {
    background(move || graph::status(&project_id)).await
}

#[tauri::command]
pub async fn graph_index(
    project_id: String,
    root: PathBuf,
    rebuild: bool,
) -> Result<Report, String> {
    background(move || graph::index(&root, &project_id, rebuild)).await
}

#[tauri::command]
pub async fn graph_view(
    project_id: String,
    query: String,
    offset: usize,
) -> Result<Diagram, String> {
    background(move || graph::diagram(&project_id, &query, offset)).await
}

#[tauri::command]
pub async fn graph_storage() -> Result<Storage, String> {
    background(graph::storage).await
}

#[tauri::command]
pub async fn graph_clear(project_id: String) -> Result<(), String> {
    background(move || graph::clear(&project_id)).await
}

#[tauri::command]
pub async fn graph_limit(mib: u64) -> Result<Vec<String>, String> {
    background(move || graph::set_limit(mib)).await
}

#[tauri::command]
pub async fn graph_tree(project_id: String) -> Result<ProjectTree, String> {
    background(move || graph::tree(&project_id)).await
}

#[tauri::command]
pub async fn graph_file(project_id: String, path: String) -> Result<Vec<TreeSymbol>, String> {
    background(move || graph::file_symbols(&project_id, &path)).await
}
