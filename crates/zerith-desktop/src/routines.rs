//! The Routines screen: what `zerith_runtime::routines` keeps on disk.
//! Nothing here runs a script; the screen hands the request to the chat.

use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use serde::Serialize;
use tauri::State;
use zerith_runtime::routines;

use crate::state::AppState;

#[derive(Serialize)]
pub struct ParamView {
    name: String,
    optional: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineView {
    name: String,
    description: String,
    params: Vec<ParamView>,
    code: String,
    path: String,
    updated_at: u64,
}

fn folder(state: &AppState) -> PathBuf {
    state.root().join("routines")
}

fn views(dir: &std::path::Path) -> Vec<RoutineView> {
    routines::details(dir)
        .into_iter()
        .map(|r| RoutineView {
            params: r
                .params
                .into_iter()
                .map(|(name, optional)| ParamView { name, optional })
                .collect(),
            updated_at: r
                .modified
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as u64),
            path: r.path.display().to_string(),
            name: r.name,
            description: r.description,
            code: r.code,
        })
        .collect()
}

#[tauri::command]
pub async fn routines_list(state: State<'_, AppState>) -> Result<Vec<RoutineView>, String> {
    let dir = folder(&state);
    tauri::async_runtime::spawn_blocking(move || views(&dir))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn routine_remove(
    state: State<'_, AppState>,
    name: String,
) -> Result<Vec<RoutineView>, String> {
    let dir = folder(&state);
    tauri::async_runtime::spawn_blocking(move || {
        routines::remove(&dir, &name)?;
        Ok(views(&dir))
    })
    .await
    .map_err(|e| e.to_string())?
}
