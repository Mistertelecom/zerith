//! The window's self-update commands, over [`zerith_update`] (shared with
//! `zerith update` in the CLI): GitHub's latest release, the NSIS installer
//! verified by SHA-256 and Ed25519, then the installer takes over.

use std::time::Duration;

use tauri::{AppHandle, State};

use crate::state::AppState;

pub use zerith_update::UpdateInfo;

/// Asks GitHub for the latest release. No release yet = `newer: false`.
#[tauri::command]
pub async fn update_check() -> Result<UpdateInfo, String> {
    tauri::async_runtime::spawn_blocking(zerith_update::check)
        .await
        .map_err(|e| e.to_string())?
}

/// Re-checks the latest release directly from GitHub, downloads and verifies
/// both SHA-256 and the Ed25519 signature, starts the installer, and quits.
/// Accepts no URL from the WebView.
#[tauri::command]
pub async fn update_install(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let pubkey = zerith_update::embedded_pubkey()?;
        let latest = zerith_update::fetch_latest()?;
        if !latest.info.newer {
            return Err(latest.info.message);
        }
        let url = latest
            .installer_url
            .ok_or("a versão mais recente não traz instalador para Windows")?;
        let ver = latest
            .info
            .latest
            .ok_or("versão da release inválida para verificação de assinatura")?;
        let path = zerith_update::download_verified(
            &root,
            &url,
            &ver,
            &pubkey,
            zerith_update::loopback(),
        )?;
        zerith_update::launch_installer(&path, true)?;
        // Let the answer reach the window, then step aside.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            app.exit(0);
        });
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}
