//! System tray, close-to-tray behavior, Windows autostart registry helper,
//! and auto-start preference for the embedded mobile connector.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::Manager;

const PREFS_FILE: &str = "desktop_tray.json";
#[cfg(target_os = "windows")]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(target_os = "windows")]
const RUN_VALUE: &str = "Zerith";
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static ALLOW_EXIT: AtomicBool = AtomicBool::new(false);

pub fn allow_exit() {
    ALLOW_EXIT.store(true, Ordering::SeqCst);
}

pub fn is_exit_allowed() -> bool {
    ALLOW_EXIT.load(Ordering::SeqCst)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrayPrefs {
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default = "default_true")]
    pub auto_start_mobile: bool,
}

fn default_true() -> bool {
    true
}

impl Default for TrayPrefs {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            auto_start_mobile: true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayPrefsView {
    pub close_to_tray: bool,
    pub start_with_windows: bool,
    pub auto_start_mobile: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayPrefsPatch {
    pub close_to_tray: Option<bool>,
    pub start_with_windows: Option<bool>,
    pub auto_start_mobile: Option<bool>,
}

fn prefs_path(root: &Path) -> PathBuf {
    root.join(PREFS_FILE)
}

pub fn load_prefs(root: &Path) -> TrayPrefs {
    let path = prefs_path(root);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return TrayPrefs::default();
    };
    serde_json::from_str::<TrayPrefs>(&raw).unwrap_or_default()
}

pub fn save_prefs(root: &Path, prefs: &TrayPrefs) -> Result<(), String> {
    std::fs::create_dir_all(root)
        .map_err(|e| format!("não foi possível criar pasta de dados: {e}"))?;
    let json = serde_json::to_string_pretty(prefs)
        .map_err(|e| format!("não foi possível serializar preferências da bandeja: {e}"))?;
    let path = prefs_path(root);
    std::fs::write(&path, json)
        .map_err(|e| format!("não foi possível gravar {}: {e}", path.display()))
}

#[cfg(target_os = "windows")]
pub fn is_autostart_enabled() -> bool {
    use std::os::windows::process::CommandExt;
    let output = std::process::Command::new("reg.exe")
        .args(["query", RUN_KEY, "/v", RUN_VALUE])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match output {
        Ok(out) => out.status.success(),
        Err(_) => false,
    }
}

#[cfg(not(target_os = "windows"))]
pub fn is_autostart_enabled() -> bool {
    false
}

#[cfg(target_os = "windows")]
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    if enabled {
        let exe = std::env::current_exe()
            .map_err(|e| format!("não foi possível localizar o executável: {e}"))?;
        let cmd = format!("\"{}\" --minimized", exe.display());
        let out = std::process::Command::new("reg.exe")
            .args([
                "add",
                RUN_KEY,
                "/v",
                RUN_VALUE,
                "/t",
                "REG_SZ",
                "/d",
                &cmd,
                "/f",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("falha ao chamar reg.exe: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "não foi possível registrar inicialização com o Windows: {}",
                stderr.trim()
            ));
        }
    } else {
        let out = std::process::Command::new("reg.exe")
            .args(["delete", RUN_KEY, "/v", RUN_VALUE, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("falha ao chamar reg.exe: {e}"))?;
        // Missing value (code 1) is fine when disabling.
        if !out.status.success() {
            let combined = format!(
                "{} {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .to_ascii_lowercase();
            if !combined.contains("unable to find") && !combined.contains("não pôde localizar") {
                return Err(format!(
                    "não foi possível remover inicialização com o Windows: {}",
                    combined.trim()
                ));
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn set_autostart(_enabled: bool) -> Result<(), String> {
    Ok(())
}

pub fn show_main_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

pub fn setup(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "tray_open", "Abrir Zerith", true, None::<&str>)?;
    let reconnect = MenuItem::with_id(
        app,
        "tray_reconnect",
        "Reconectar Mobile",
        true,
        None::<&str>,
    )?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "tray_quit", "Sair completamente", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &reconnect, &sep, &quit])?;

    let mut builder = TrayIconBuilder::with_id("zerith-tray")
        .tooltip("Zerith — Em segundo plano")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            match event {
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
                | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } => {
                    show_main_window(tray.app_handle());
                }
                _ => {}
            }
        })
        .on_menu_event(|app, event| match event.id().as_ref() {
            "tray_open" => {
                show_main_window(app);
            }
            "tray_reconnect" => {
                std::thread::spawn(|| {
                    let _ = crate::mobile::mobile_reconnect();
                });
            }
            "tray_quit" => {
                allow_exit();
                app.exit(0);
            }
            _ => {}
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app)?;
    Ok(())
}

#[tauri::command]
pub fn tray_prefs() -> Result<TrayPrefsView, String> {
    let root = crate::data_root();
    let prefs = load_prefs(&root);
    Ok(TrayPrefsView {
        close_to_tray: prefs.close_to_tray,
        start_with_windows: is_autostart_enabled(),
        auto_start_mobile: prefs.auto_start_mobile,
    })
}

#[tauri::command]
pub fn set_tray_prefs(patch: TrayPrefsPatch) -> Result<TrayPrefsView, String> {
    let root = crate::data_root();
    let mut prefs = load_prefs(&root);
    if let Some(v) = patch.close_to_tray {
        prefs.close_to_tray = v;
    }
    if let Some(v) = patch.auto_start_mobile {
        prefs.auto_start_mobile = v;
    }
    if let Some(v) = patch.start_with_windows {
        set_autostart(v)?;
    }
    save_prefs(&root, &prefs)?;
    Ok(TrayPrefsView {
        close_to_tray: prefs.close_to_tray,
        start_with_windows: is_autostart_enabled(),
        auto_start_mobile: prefs.auto_start_mobile,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_prefs_defaults_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = load_prefs(dir.path());
        assert!(prefs.close_to_tray);
        assert!(prefs.auto_start_mobile);
    }

    #[test]
    fn tray_prefs_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let custom = TrayPrefs {
            close_to_tray: false,
            auto_start_mobile: true,
        };
        save_prefs(dir.path(), &custom).unwrap();
        assert_eq!(load_prefs(dir.path()), custom);
    }

    #[test]
    fn tray_prefs_corrupt_file_falls_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(prefs_path(dir.path()), "{not json").unwrap();
        assert_eq!(load_prefs(dir.path()), TrayPrefs::default());
    }
}
