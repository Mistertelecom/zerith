//! Calls the person back when the window is not in front: the answer is
//! ready, the turn stopped with an error, or it waits for an approval or an
//! answer. Taskbar flash (Tauri) plus a Windows toast (PowerShell + WinRT, no
//! crate). Nothing happens while the window has focus, except for a
//! conversation that waits on the person while another one is open
//! ([`ping_for`]).

use std::sync::Mutex;

use tauri::{AppHandle, Manager, UserAttentionType};

/// The conversation the window shows, as the frontend last reported it.
static VIEWING: Mutex<Option<String>> = Mutex::new(None);

/// The frontend reports the open conversation (`None`: none open).
pub fn set_viewing(session: Option<String>) {
    if let Ok(mut v) = VIEWING.lock() {
        *v = session;
    }
}

pub fn ping(app: &AppHandle, title: &str, body: &str) {
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    if in_front(&w) {
        return;
    }
    let _ = w.request_user_attention(Some(UserAttentionType::Informational));
    toast(title, body);
}

/// Like [`ping`], for a conversation blocked on the person (an approval, a
/// question). With the window in front it still toasts when another
/// conversation is open: the card sits where nobody looks while the turn
/// waits on it.
pub fn ping_for(app: &AppHandle, session: &str, title: &str, body: &str) {
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    let viewing = VIEWING.lock().ok().and_then(|v| v.clone());
    match alert(in_front(&w), viewing.as_deref(), session) {
        Alert::None => {}
        Alert::Toast => toast(title, body),
        Alert::Full => {
            let _ = w.request_user_attention(Some(UserAttentionType::Informational));
            toast(title, body);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Alert {
    None,
    /// The window is in front: a taskbar flash would do nothing.
    Toast,
    Full,
}

fn alert(in_front: bool, viewing: Option<&str>, session: &str) -> Alert {
    match (in_front, viewing == Some(session)) {
        (false, _) => Alert::Full,
        (true, true) => Alert::None,
        (true, false) => Alert::Toast,
    }
}

/// Whether our window is the one in front. Tauri's `is_focused` says false
/// while the WebView child holds the keyboard focus (seen live), so ask
/// Windows which top-level window is in the foreground.
#[cfg(windows)]
fn in_front(w: &tauri::WebviewWindow) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> *mut std::ffi::c_void;
    }
    // SAFETY: no arguments, returns a window handle or null.
    let front = unsafe { GetForegroundWindow() };
    w.hwnd().is_ok_and(|h| h.0 == front)
}

#[cfg(not(windows))]
fn in_front(w: &tauri::WebviewWindow) -> bool {
    w.is_focused().unwrap_or(false)
}

#[cfg(windows)]
fn toast(title: &str, body: &str) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // Text travels in env vars and is XML-escaped by PowerShell: nothing the
    // model wrote can reach the script as code.
    const SCRIPT: &str = r#"
[Windows.UI.Notifications.ToastNotificationManager,Windows.UI.Notifications,ContentType=WindowsRuntime] > $null
[Windows.Data.Xml.Dom.XmlDocument,Windows.Data.Xml.Dom.XmlDocument,ContentType=WindowsRuntime] > $null
$t = [Security.SecurityElement]::Escape($env:ZERITH_TOAST_TITLE)
$b = [Security.SecurityElement]::Escape($env:ZERITH_TOAST_BODY)
$x = New-Object Windows.Data.Xml.Dom.XmlDocument
$x.LoadXml("<toast><visual><binding template='ToastGeneric'><text>$t</text><text>$b</text></binding></visual></toast>")
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($env:ZERITH_TOAST_APP).Show([Windows.UI.Notifications.ToastNotification]::new($x))
"#;
    // The installer registers this id on the Start menu shortcut.
    // ponytail: a dev build without that shortcut shows the toast as
    // "Windows PowerShell"; register an AUMID at startup if that matters.
    let installed = std::env::var_os("APPDATA")
        .map(|a| {
            std::path::Path::new(&a)
                .join("Microsoft/Windows/Start Menu/Programs/Zerith.lnk")
                .exists()
        })
        .unwrap_or(false);
    let app_id = if installed {
        "com.zerith.desktop"
    } else {
        r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe"
    };
    let _ = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("ZERITH_TOAST_TITLE", title)
        .env(
            "ZERITH_TOAST_BODY",
            body.chars().take(200).collect::<String>(),
        )
        .env("ZERITH_TOAST_APP", app_id)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

#[cfg(not(windows))]
fn toast(_: &str, _: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiting_conversation_alerts_unless_it_is_the_one_on_screen() {
        assert_eq!(alert(false, Some("a"), "a"), Alert::Full);
        assert_eq!(alert(false, None, "a"), Alert::Full);
        assert_eq!(alert(true, Some("a"), "a"), Alert::None);
        assert_eq!(alert(true, Some("b"), "a"), Alert::Toast);
        assert_eq!(alert(true, None, "a"), Alert::Toast);
    }
}
