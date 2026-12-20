//! `desktop_inspect`: look at desktop apps without a vision model and
//! without getting in the way of the person using the same desktop.
//!
//! - `windows`: the visible windows; dialogs, hung and minimized ones marked.
//! - `read`: what a window shows, as text: the UI Automation tree (exact
//!   names, values, states) merged with OCR of a background capture for
//!   what the tree does not expose (Tkinter, canvases, custom drawing). The
//!   window is never brought forward.
//! - `screenshot`: a PNG of the window (captured behind other windows) for a
//!   model that can see; never the whole screen unless asked.
//! - `launch`: starts an app as a background job and waits for its window;
//!   an app already open is reported, not started twice.
//! - `wait`: until a window or text shows up (or goes away).
//! - `focus` / `close`: on request only.
//!
//! The text layout and the OCR fixes are platform-free (`layout.rs`); the
//! Windows calls are in `win.rs`.
//!
//! Ideas (logic only, own code): the UI Automation snapshot of Windows-MCP
//! (MIT, CursorTouch/Windows-MCP `tree/service.py`): control-type filters, an
//! element budget, cutting cyclic branches.

// Platform-free, used by the Windows backend (and tested on every OS).
#[cfg_attr(not(windows), allow(dead_code))]
mod layout;
#[cfg(windows)]
mod win;

use std::time::Duration;

use serde_json::{json, Value};

use crate::fntool::{opt_str, str_arg};
use crate::{CallCtx, Exec, Permission, Result, Tool, ToolSpec};

struct DesktopInspect {
    spec: ToolSpec,
}

impl Tool for DesktopInspect {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn action(&self, args: &Value, ctx: &CallCtx<'_>) -> Result<Option<zerith_security::Action>> {
        action(args, ctx)
    }

    fn run(&self, args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
        run(args, ctx, exec)
    }

    fn concurrency_safe(&self, args: &Value) -> bool {
        matches!(args["action"].as_str(), Some("windows" | "read"))
    }
}

pub(crate) fn all() -> Vec<Box<dyn Tool>> {
    vec![Box::new(DesktopInspect {
        spec: ToolSpec {
            name: "desktop_inspect".into(),
            description: "Look at and drive desktop app windows (Windows) without a vision model and without disturbing the user, who is working on this same desktop. \
`read` returns what a window shows as text in reading order: control names, field values, checkbox/radio state, list and table rows, dialogs, status text (supports `interactive_only: true` and `filter`). It merges the accessibility tree with OCR of a capture taken behind other windows, and never brings the window forward: prefer it over screenshots. \
`windows` lists visible windows (dialogs, hung and minimized marked). \
`launch` starts a GUI app in an interactive job (WebView2/Chromium renderers can open; shell commands keep the sandbox) and waits for its window, reporting the one already open instead of starting a second copy. \
`wait` waits for a window or text to show up or go away. \
`screenshot` returns a PNG of one window for a model with vision; an occluded WebView2 window can capture as one color, and the result says so — prefer `read` (or CDP for WebView2) over pixels when that happens. \
`click` presses a control (found by `name`, or at window-relative `x`/`y` pixels when custom-drawn without UIA), `type` puts text in an edit box (password boxes too), and `scroll` sends wheel notches (`delta`) to the window; all go through UI Automation or window messages (scroll-into-view included), so the window needs no focus, the cursor does not move and nothing reaches the user's window. Pass `read_after: true` on `click`/`type`/`scroll` to return the updated `read` in the same call. When the user asks to annotate/type in an app that is already open with another file or tab (Notepad restored an old document, browser), `read` it, `click` its new-tab/new-document button (e.g. \"Adicionar Nova Guia\"/\"Nova guia\"/\"New tab\") and `type` there instead of creating a separate file on the Desktop. \
`focus` and `close` only when the user asks. \
Never simulate the keyboard or mouse (SendKeys, SendInput, pyautogui, Win+D, Alt+Tab): the keys land in the user's window. Never kill all instances of an app the user may be using.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["windows", "read", "launch", "wait", "screenshot", "click", "type", "scroll", "focus", "close"]
                    },
                    "name": {
                        "type": "string",
                        "description": "click/type: the control's name (its label, placeholder or button text, as `read` shows it); case-insensitive substring, an exact match wins. Optional for `click` when `x` and `y` are given."
                    },
                    "x": {
                        "type": "integer",
                        "description": "click/scroll: window-relative X coordinate in pixels"
                    },
                    "y": {
                        "type": "integer",
                        "description": "click/scroll: window-relative Y coordinate in pixels"
                    },
                    "delta": {
                        "type": "integer",
                        "description": "scroll: mouse wheel notches (positive = up, negative = down, default -3)"
                    },
                    "control": {
                        "type": "string",
                        "description": "click/type: only controls of this kind: button, edit, checkbox, radio, combobox, link, listitem, menuitem, tab, treeitem, row"
                    },
                    "index": {
                        "type": "integer",
                        "description": "click/type: which of several matching controls, from 1 (default 1)"
                    },
                    "interactive_only": {
                        "type": "boolean",
                        "description": "read: return only interactive controls (buttons, inputs, tabs, links, checkboxes, etc.)"
                    },
                    "filter": {
                        "type": "string",
                        "description": "read: keep only lines matching this case-insensitive substring"
                    },
                    "read_after": {
                        "type": "boolean",
                        "description": "click/type/scroll: wait briefly and append the updated window read in the same call"
                    },
                    "title": {
                        "type": "string",
                        "description": "case-insensitive substring of the window title"
                    },
                    "question": {
                        "type": "string",
                        "description": format!("screenshot: {}", crate::builtin::QUESTION_DOC)
                    },
                    "pid": {
                        "type": "integer",
                        "description": "process id; its child processes count too (a PyInstaller exe runs the app as a child)"
                    },
                    "command": {
                        "type": "string",
                        "description": "launch: the command line that starts the app"
                    },
                    "new_instance": {
                        "type": "boolean",
                        "description": "launch: start another copy even if one is already open"
                    },
                    "text": {
                        "type": "string",
                        "description": "wait: text that must appear in the window (case-insensitive); type: the text to put in the control (replaces what it holds)"
                    },
                    "secret": {
                        "type": "string",
                        "description": "type: name of a Zerith vault item to type instead of `text` (a password field); the value never passes through the conversation"
                    },
                    "gone": {
                        "type": "boolean",
                        "description": "wait: wait for the window or text to disappear instead"
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "description": "launch/wait: how long to wait, default 20, max 120"
                    },
                    "ocr": {
                        "type": "string",
                        "enum": ["auto", "always", "never"],
                        "description": "read: OCR where the accessibility tree has no text (auto, default), on everything (always), or never"
                    },
                    "lang": {
                        "type": "string",
                        "description": "read: OCR language tag (pt-BR, en-US); default: the user's languages"
                    },
                    "screen": {
                        "type": "boolean",
                        "description": "screenshot: the whole screen (all monitors) instead of one window"
                    }
                },
                "required": ["action"]
            }),
            returns: "windows: one line per window; read: the window's text with its controls; launch/wait: the window found and its text; screenshot: PNG path and image marker; click/type/scroll: the control acted on (plus updated read when read_after: true)",
            permission: Permission::Read,
            timeout: Duration::from_secs(150),
            cancellable: true,
            local: true,
            source: "built-in".into(),
        },
    })]
}

/// `launch` runs a program, `close` ends someone's window, and `click`, `type`
/// or `scroll` change what an app holds: they go through the policy as shell
/// commands; looking is free.
fn action(args: &Value, _ctx: &CallCtx<'_>) -> Result<Option<zerith_security::Action>> {
    Ok(match args["action"].as_str() {
        Some("launch") => Some(zerith_security::Action::Shell(
            str_arg(args, "command")?.to_string(),
        )),
        Some("close") => Some(zerith_security::Action::Shell(format!(
            "close window {}",
            target_label(args)
        ))),
        Some("scroll") => Some(zerith_security::Action::Shell(format!(
            "desktop scroll {} in window {}",
            args["delta"].as_i64().unwrap_or(-3),
            target_label(args)
        ))),
        Some(a @ ("click" | "type")) => {
            let what = match (
                a,
                opt_str(args, "name").filter(|s| !s.trim().is_empty()),
                args["x"].as_i64(),
                args["y"].as_i64(),
            ) {
                ("click", None, Some(x), Some(y)) => format!("({x}, {y})"),
                (_, name, _, _) => format!("\"{}\"", name.unwrap_or("")),
            };
            Some(zerith_security::Action::Shell(format!(
                "desktop {a} {what} in window {}",
                target_label(args)
            )))
        }
        _ => None,
    })
}

fn target_label(args: &Value) -> String {
    match (opt_str(args, "title"), args["pid"].as_u64()) {
        (Some(t), Some(p)) => format!("\"{t}\" (pid {p})"),
        (Some(t), None) => format!("\"{t}\""),
        (None, Some(p)) => format!("pid {p}"),
        (None, None) => "(no target)".into(),
    }
}

fn secs(args: &Value) -> std::time::Duration {
    std::time::Duration::from_secs(args["timeout_secs"].as_u64().unwrap_or(20).clamp(1, 120))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn filter_read_lines(text: &str, needle: &str) -> String {
    let want = needle.trim().to_lowercase();
    if want.is_empty() {
        return text.to_string();
    }
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| line.to_lowercase().contains(&want))
        .collect();
    if kept.is_empty() {
        format!("(nenhuma linha corresponde a \"{needle}\")\n")
    } else {
        format!("{}\n", kept.join("\n"))
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn prune_old_shots(dir: &std::path::Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut shots: Vec<(u128, String, std::path::PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("png") {
                return None;
            }
            let stem = p.file_stem()?.to_str()?.to_string();
            let stamp = stem.parse::<u128>().unwrap_or(0);
            Some((stamp, stem, p))
        })
        .collect();
    if shots.len() <= keep {
        return;
    }
    shots.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, old) in shots.into_iter().skip(keep) {
        let _ = std::fs::remove_file(old);
    }
}

#[cfg(not(windows))]
fn run(args: &Value, _ctx: &CallCtx<'_>, _exec: &Exec<'_>) -> Result<String> {
    let _ = secs(args);
    Err(crate::ToolError::Failed(
        "desktop_inspect works on Windows only for now".into(),
    ))
}

#[cfg(windows)]
fn run(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    imp::run(args, ctx, exec)
}

#[cfg(windows)]
mod imp {
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    use image::{imageops, RgbaImage};
    use serde_json::Value;

    use super::layout::{self, Item, Word};
    use super::win::{self, Win};
    use super::{opt_str, secs, str_arg};
    use crate::{CallCtx, Exec, Result, ToolError};

    pub(super) fn run(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
        win::dpi_aware();
        let action = str_arg(args, "action")?;
        match action {
            "windows" => Ok(list(args)),
            "read" => read(args, exec),
            "launch" => launch(args, ctx, exec),
            "wait" => wait(args, exec),
            "screenshot" => screenshot(args),
            "click" | "type" => act(args, action == "type", exec),
            "scroll" => scroll(args, exec),
            "focus" => focus(args),
            "close" => close(args),
            other => Err(ToolError::BadArguments(format!(
                "unknown action `{other}`: use windows, read, launch, wait, screenshot, click, type, scroll, focus or close"
            ))),
        }
    }

    // ------------------------------------------------------ click / type / scroll

    fn append_read_after(mut msg: String, w: &Win, args: &Value) -> String {
        if args["read_after"].as_bool().unwrap_or(false) {
            std::thread::sleep(Duration::from_millis(200));
            let r = read_window(w, "auto", None);
            msg.push_str("\n\n--- após ação\n");
            msg.push_str(r.text.trim_end());
        }
        msg
    }

    fn act(args: &Value, typing: bool, exec: &Exec<'_>) -> Result<String> {
        let w = one(args)?;
        let title = line(&w);
        let title = title.trim_start_matches("- ");
        let want = opt_str(args, "name").map(str::trim).unwrap_or("");
        if want.is_empty() {
            if !typing {
                if let (Some(x), Some(y)) = (
                    args["x"].as_i64().and_then(|v| i32::try_from(v).ok()),
                    args["y"].as_i64().and_then(|v| i32::try_from(v).ok()),
                ) {
                    return match win::post_click_xy(w.hwnd, w.rect, x, y) {
                        Some(how) => Ok(append_read_after(
                            format!("{how}, na janela {title}."),
                            &w,
                            args,
                        )),
                        None => Err(ToolError::Failed(format!(
                            "não foi possível clicar em ({x}, {y}) na janela {title} (fora dos limites ou minimizada)"
                        ))),
                    };
                }
            }
            return Err(ToolError::BadArguments(if typing {
                "pass `name`: the control's label as `read` shows it".into()
            } else {
                "pass `name` (the control's label as `read` shows it), or `x` and `y` for a coordinate click".into()
            }));
        }
        let control = match opt_str(args, "control") {
            Some(c) => Some(layout::control_type(c).ok_or_else(|| {
                ToolError::BadArguments(format!(
                    "unknown control `{c}`: use button, edit, checkbox, radio, combobox, link, listitem, menuitem, tab, treeitem or row"
                ))
            })?),
            None => None,
        };
        let index = args["index"].as_u64().and_then(|i| usize::try_from(i).ok());
        // A password field: typed from the vault, so the value is neither
        // written in the call nor shown in the answer (the session had to
        // paste a production password through `text`).
        let from_vault: String;
        let what = if typing {
            match opt_str(args, "secret").filter(|s| !s.trim().is_empty()) {
                Some(name) => {
                    from_vault = zerith_core::secrets::get_secret(name.trim()).map_err(|e| {
                        ToolError::Failed(format!(
                            "vault item `{name}` unavailable ({e}): ask the user to store it (Ajustes › Cofre); do not ask for the value in the chat"
                        ))
                    })?;
                    win::Act::Type(&from_vault)
                }
                // `text: ""` clears the field: a search box emptied before
                // the next search was refused as "not a string".
                None => win::Act::Type(args["text"].as_str().ok_or_else(|| {
                    ToolError::BadArguments(
                        "text precisa ser uma string (\"\" limpa o campo)".into(),
                    )
                })?),
            }
        } else {
            win::Act::Click
        };
        match win::act(w.hwnd, want, control, index, &what, exec.cancel) {
            Ok(win::Acted::Done(how)) => {
                let tail = if args["read_after"].as_bool().unwrap_or(false) {
                    String::new()
                } else {
                    " Confira o efeito com action=read.".to_string()
                };
                Ok(append_read_after(
                    format!("{how}, na janela {title}.{tail}"),
                    &w,
                    args,
                ))
            }
            Ok(win::Acted::Refused(why)) => Err(ToolError::Failed(format!("{why} ({title})"))),
            Ok(win::Acted::NoMatch) => Err(ToolError::Failed(no_match(&w, want, typing, index))),
            Err(e) => Err(ToolError::Failed(format!(
                "UI Automation falhou na janela {title}: {e}"
            ))),
        }
    }

    fn scroll(args: &Value, exec: &Exec<'_>) -> Result<String> {
        exec.check()?;
        let w = one(args)?;
        let raw_delta = args["delta"].as_i64().unwrap_or(-3);
        if raw_delta == 0 {
            return Err(ToolError::BadArguments(
                "`delta` deve ser diferente de zero (positivo = cima, negativo = baixo)".into(),
            ));
        }
        let delta = raw_delta.clamp(-20, 20) as i32;
        let x = args["x"].as_i64().and_then(|v| i32::try_from(v).ok());
        let y = args["y"].as_i64().and_then(|v| i32::try_from(v).ok());
        let title = line(&w);
        let title = title.trim_start_matches("- ");
        match win::scroll_window(w.hwnd, w.rect, delta, x, y) {
            Some(how) => Ok(append_read_after(
                format!("{how}, na janela {title}."),
                &w,
                args,
            )),
            None => Err(ToolError::Failed(format!(
                "não foi possível rolar a janela {title} (minimizada ou sem área visível)"
            ))),
        }
    }

    /// Nothing matched: the names that would, so the next call can hit.
    fn no_match(w: &Win, want: &str, typing: bool, index: Option<usize>) -> String {
        let (what, whats) = if typing {
            ("de texto", "de texto")
        } else {
            ("clicável", "clicáveis")
        };
        let mut msg = match index {
            Some(i) if i > 1 => format!("Não há {i}º controle com nome contendo \"{want}\"."),
            _ => format!("Nenhum controle com nome contendo \"{want}\"."),
        };
        if let Ok((nodes, _)) = win::tree(w.hwnd, (0, 0)) {
            let mut names: Vec<String> = Vec::new();
            for n in nodes
                .iter()
                .filter(|n| layout::fits(n.ctype, typing) && !n.offscreen)
            {
                let name = n.name.trim();
                let shown = format!("[{}] \"{name}\"", layout::kind_name(n.ctype));
                if !name.is_empty() && !names.contains(&shown) {
                    names.push(shown);
                }
                if names.len() == 25 {
                    break;
                }
            }
            if names.is_empty() {
                msg.push_str(&format!(
                    " A janela não expõe nenhum controle {what} com nome; leia com action=read."
                ));
            } else {
                msg.push_str(&format!(" Controles {whats}: {}.", names.join(", ")));
            }
        }
        msg
    }

    struct Target {
        title: Option<String>,
        pids: Option<HashSet<u32>>,
        pid: Option<u32>,
    }

    fn target(args: &Value) -> Target {
        let pid = args["pid"].as_u64().and_then(|v| u32::try_from(v).ok());
        Target {
            title: opt_str(args, "title").map(str::to_lowercase),
            pids: pid.map(win::process_tree),
            pid,
        }
    }

    impl Target {
        fn any(&self) -> bool {
            self.title.is_some() || self.pid.is_some()
        }
        fn matches(&self, w: &Win) -> bool {
            self.pids.as_ref().is_none_or(|p| p.contains(&w.pid))
                && self
                    .title
                    .as_deref()
                    .is_none_or(|t| w.title.to_lowercase().contains(t))
        }
    }

    /// The windows of `t`, the main one first: a dialog of the target before
    /// its owner (it is what blocks the app), then the largest.
    fn find(t: &Target) -> Vec<Win> {
        let all = win::windows();
        let mut hits: Vec<Win> = all.iter().filter(|w| t.matches(w)).cloned().collect();
        // A dialog owned by a matching window belongs to it even when its
        // own title does not match ("Error" over "Parks ONT").
        let owners: HashSet<isize> = hits.iter().map(|w| w.hwnd).collect();
        for w in &all {
            if w.dialog && owners.contains(&w.owner) && !hits.iter().any(|h| h.hwnd == w.hwnd) {
                hits.push(w.clone());
            }
        }
        hits.sort_by_key(|w| {
            let area =
                i64::from(w.rect.right - w.rect.left) * i64::from(w.rect.bottom - w.rect.top);
            (!w.dialog, w.minimized, -area)
        });
        hits
    }

    fn line(w: &Win) -> String {
        let mut flags = Vec::new();
        if w.dialog {
            flags.push("dialog");
        }
        if w.hung {
            flags.push("NOT RESPONDING");
        }
        if w.minimized {
            flags.push("minimized");
        }
        if w.hwnd == win::foreground() {
            flags.push("foreground");
        }
        let flags = if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(", "))
        };
        let title = if w.title.is_empty() {
            "(no title)"
        } else {
            &w.title
        };
        format!(
            "- \"{title}\" pid {} {}x{}{flags}",
            w.pid,
            w.rect.right - w.rect.left,
            w.rect.bottom - w.rect.top
        )
    }

    fn list(args: &Value) -> String {
        let t = target(args);
        let wins = if t.any() { find(&t) } else { win::windows() };
        if wins.is_empty() {
            return not_found(&t);
        }
        let mut out = format!("{} window(s):\n", wins.len());
        for w in wins.iter().take(60) {
            out.push_str(&line(w));
            if w.dialog {
                let msg = win::dialog_text(w.hwnd);
                if !msg.is_empty() {
                    out.push_str(&format!(": {msg}"));
                }
            }
            out.push('\n');
        }
        out
    }

    /// Why nothing matched: the process ended (and how), or it runs without
    /// a visible window yet.
    fn not_found(t: &Target) -> String {
        let what = match (&t.title, t.pid) {
            (Some(s), Some(p)) => format!("titled \"{s}\" in pid {p}"),
            (Some(s), None) => format!("titled \"{s}\""),
            (None, Some(p)) => format!("for pid {p}"),
            (None, None) => String::new(),
        };
        let mut msg = format!("No visible window {what}.");
        if let Some(p) = t.pid {
            match win::exit_code(p) {
                Some(code) => msg.push_str(&format!(
                    " Process {p} has exited (code {code}{}).",
                    if code == 0 { "" } else { ": it failed or crashed; read its output or log" }
                )),
                None if t.pids.as_ref().is_some_and(|s| s.len() > 1) => msg.push_str(&format!(
                    " Process {p} and its children are running but show no window yet: wait for it (action wait)."
                )),
                None => msg.push_str(&format!(
                    " Process {p} is running without a visible window (still starting, or a console/background process)."
                )),
            }
        }
        msg
    }

    fn one(args: &Value) -> Result<Win> {
        let t = target(args);
        if !t.any() {
            return Err(ToolError::BadArguments("pass `title` or `pid`".into()));
        }
        find(&t)
            .into_iter()
            .next()
            .ok_or_else(|| ToolError::Failed(not_found(&t)))
    }

    // ------------------------------------------------------------- read

    struct Reading {
        text: String,
        uia_items: usize,
        ocr_items: usize,
        notes: Vec<String>,
    }

    fn read(args: &Value, exec: &Exec<'_>) -> Result<String> {
        let t = target(args);
        if !t.any() {
            return Err(ToolError::BadArguments("pass `title` or `pid`".into()));
        }
        let wins = find(&t);
        let Some(main) = wins.first().cloned() else {
            return Err(ToolError::Failed(not_found(&t)));
        };
        let mode = opt_str(args, "ocr").unwrap_or("auto");
        let lang = opt_str(args, "lang");
        let interactive_only = args["interactive_only"].as_bool().unwrap_or(false);
        let filter = opt_str(args, "filter").filter(|s| !s.trim().is_empty());
        let started = Instant::now();
        let mut out = String::new();
        // A dialog first (it is what the app waits on), then its owner.
        let mut shown = 0;
        for w in wins
            .iter()
            .filter(|w| w.dialog || w.hwnd == main.hwnd)
            .take(3)
        {
            exec.check()?;
            let r = read_window_opts(w, mode, lang, interactive_only, filter);
            out.push_str(&format!("{}\n", line(w).trim_start_matches("- ")));
            out.push_str(&r.text);
            if !r.text.ends_with('\n') {
                out.push('\n');
            }
            let src = match (r.uia_items, r.ocr_items) {
                (0, 0) => "nothing readable".to_string(),
                (u, 0) => format!("accessibility tree: {u} items"),
                (0, o) => format!("OCR: {o} items"),
                (u, o) => format!("accessibility tree: {u} items + OCR: {o} items"),
            };
            out.push_str(&format!("(source: {src})\n"));
            for n in r.notes {
                out.push_str(&format!("({n})\n"));
            }
            out.push('\n');
            shown += 1;
        }
        let others = wins.len().saturating_sub(shown);
        if others > 0 {
            out.push_str(&format!(
                "{others} more window(s) of this target; pass a more specific `title` to read them.\n"
            ));
        }
        out.push_str(&format!("[read in {} ms]", started.elapsed().as_millis()));
        Ok(out)
    }

    fn read_window(w: &Win, mode: &str, lang: Option<&str>) -> Reading {
        read_window_opts(w, mode, lang, false, None)
    }

    fn read_window_opts(
        w: &Win,
        mode: &str,
        lang: Option<&str>,
        interactive_only: bool,
        filter: Option<&str>,
    ) -> Reading {
        let mut notes = Vec::new();
        if w.hung {
            notes.push("the window is NOT RESPONDING: what follows may be stale".into());
        }
        let origin = (w.rect.left, w.rect.top);
        let (nodes, truncated) = match win::tree(w.hwnd, origin) {
            Ok(v) => v,
            Err(e) => {
                notes.push(format!("accessibility tree unavailable: {}", e.message()));
                (Vec::new(), false)
            }
        };
        if truncated {
            notes.push(format!(
                "accessibility tree cut at {} elements",
                win::MAX_NODES
            ));
        }
        let uia_nodes: Vec<layout::Node>;
        let used_nodes = if interactive_only {
            uia_nodes = nodes
                .iter()
                .filter(|n| layout::fits(n.ctype, false) || layout::fits(n.ctype, true))
                .cloned()
                .collect();
            &uia_nodes
        } else {
            &nodes
        };
        let (uia, covered) = layout::nodes_to_items(used_nodes);
        let uia_count = uia.len();

        let want_ocr = match mode {
            "never" => false,
            "always" => true,
            _ if interactive_only => false,
            // The tree says enough when it names most of what is on screen;
            // Tk, canvases and custom-drawn apps expose empty panes only.
            _ => !rich_tree(&nodes, uia_count),
        };
        let mut ocr_items = Vec::new();
        if want_ocr {
            if w.minimized {
                notes.push(
                    "minimized: nothing on screen to OCR (focus it, or ask the user to restore it)"
                        .into(),
                );
            } else {
                match win::capture(w) {
                    None => notes.push(
                        "the window could not be captured (it does not render off-screen)".into(),
                    ),
                    Some(img) => match ocr_vote(&img, lang) {
                        Ok((mut words, n_pass)) => {
                            let fixes = layout::fix_ocr(&mut words);
                            let mut cover = if mode == "always" {
                                Vec::new()
                            } else {
                                covered
                            };
                            cover.retain(|r| !r.is_empty());
                            ocr_items = layout::fuse(words, &cover);
                            if fixes.changed > 0 {
                                notes.push(format!(
                                    "OCR ({n_pass} passes): {} look-alike character(s) fixed (O/0, l/1)",
                                    fixes.changed
                                ));
                            }
                            if !fixes.unsure.is_empty() {
                                notes.push(format!(
                                    "OCR may still confuse O/0 or l/1 in: {}",
                                    fixes.unsure.join(", ")
                                ));
                            }
                        }
                        Err(e) => notes.push(format!("OCR unavailable: {e}")),
                    },
                }
            }
        }
        let ocr_count = ocr_items.len();
        let mut items: Vec<Item> = uia;
        items.extend(ocr_items);
        let mut text = layout::render(items);
        if let Some(needle) = filter {
            text = super::filter_read_lines(&text, needle);
        }
        if text.trim().is_empty() {
            text = "(no text found in the window)\n".into();
        }
        Reading {
            text,
            uia_items: uia_count,
            ocr_items: ocr_count,
            notes,
        }
    }

    /// A tree with real content: named controls, not a few empty panes.
    fn rich_tree(nodes: &[layout::Node], items: usize) -> bool {
        let leaves = nodes
            .iter()
            .filter(|n| n.children == 0 && !n.rect.is_empty())
            .count();
        items >= 3 && items * 2 >= leaves.min(40)
    }

    /// OCR at two scales, merged.
    ///
    /// UI text is 9-12 px tall; at 1x the engine misreads a third of it
    /// (`17220402` for `172.20.40.2`), at 2-3x almost nothing. The two passes
    /// see different words (each drops a few), so the 3x reading is the base
    /// and the 2x one fills what it missed; where both read a word, the 3x
    /// reading stays unless it carries stray symbols the other does not.
    /// O/0 and l/1 are left to [`layout::fix_ocr`], which uses context the
    /// passes do not have (separators, table columns).
    fn ocr_vote(
        img: &RgbaImage,
        lang: Option<&str>,
    ) -> std::result::Result<(Vec<Word>, usize), String> {
        let max = 10_000f32;
        let longest = img.width().max(img.height()) as f32;
        let mut scales: Vec<f32> = [3.0f32, 2.0]
            .into_iter()
            .filter(|s| longest * s <= max)
            .collect();
        if scales.is_empty() {
            scales.push((max / longest).min(1.0));
        }
        // Both passes at once: the 3x one is the slow one (~350 ms), the 2x
        // one finishes inside it. Each thread has its own OCR engine.
        let results: Vec<std::result::Result<Vec<Word>, String>> = std::thread::scope(|sc| {
            let handles: Vec<_> = scales
                .iter()
                .map(|&s| {
                    sc.spawn(move || {
                        let big = imageops::resize(
                            img,
                            (img.width() as f32 * s) as u32,
                            (img.height() as f32 * s) as u32,
                            imageops::FilterType::CatmullRom,
                        );
                        win::ocr(&big, s, lang).map_err(|e| e.message().to_string())
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err("OCR thread panicked".into()))
                })
                .collect()
        });
        let mut passes: Vec<Vec<Word>> = Vec::new();
        let mut last_err = String::new();
        for r in results {
            match r {
                Ok(w) => passes.push(w),
                Err(e) => last_err = e,
            }
        }
        let n = passes.len();
        let mut it = passes.into_iter();
        let Some(mut base) = it.next() else {
            return Err(last_err);
        };
        for other in it {
            base = merge(base, other);
        }
        Ok((base, n))
    }

    fn merge(a: Vec<Word>, b: Vec<Word>) -> Vec<Word> {
        let mut used = vec![false; b.len()];
        let mut out = Vec::with_capacity(a.len());
        for mut w in a {
            let best = b
                .iter()
                .enumerate()
                .filter(|(i, _)| !used[*i])
                .map(|(i, o)| (i, iou(&w.rect, &o.rect)))
                .filter(|(_, s)| *s >= 0.4)
                .max_by(|x, y| x.1.total_cmp(&y.1));
            if let Some((i, _)) = best {
                used[i] = true;
                if noise(&b[i].text) < noise(&w.text) {
                    w.text = b[i].text.clone();
                }
            }
            out.push(w);
        }
        // What only the second pass saw: real words, not specks.
        for (i, o) in b.into_iter().enumerate() {
            if !used[i]
                && (o.text.chars().count() >= 2 || o.text.chars().any(|c| c.is_ascii_digit()))
            {
                out.push(o);
            }
        }
        out.sort_by(|x, y| x.line.cmp(&y.line).then(x.rect.x.total_cmp(&y.rect.x)));
        out
    }

    fn iou(a: &layout::Rect, b: &layout::Rect) -> f32 {
        let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
        let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
        if w <= 0.0 || h <= 0.0 {
            return 0.0;
        }
        let i = w * h;
        i / (a.w * a.h + b.w * b.h - i).max(1.0)
    }

    /// Symbols a UI label rarely has: what a misread speck turns into.
    fn noise(s: &str) -> usize {
        s.chars()
            .filter(|c| {
                !c.is_alphanumeric()
                    && !c.is_whitespace()
                    && !r#".,:;/-_()[]%@#&+'"\$=<>?*"#.contains(*c)
            })
            .count()
    }

    // ----------------------------------------------------------- launch

    fn launch(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
        let command = str_arg(args, "command")?;
        let wait = secs(args);
        let has_url = command.contains("http://") || command.contains("https://");
        if !args["new_instance"].as_bool().unwrap_or(false) && !has_url {
            if let Some(w) = already_open(command) {
                return Ok(format!(
                    "Already open, not started again (pass new_instance: true for a second copy):\n{}\n\n{}",
                    line(&w).trim_start_matches("- "),
                    read_window(&w, "auto", None).text
                ));
            }
        }
        let before: HashSet<isize> = win::windows().iter().map(|w| w.hwnd).collect();
        // GUI apps need a job without the sandbox UI limits, or WebView2's
        // renderer never starts and the window opens blank. Shell commands
        // keep the full jail; this path is the one the person asked to open.
        let started =
            exec.host
                .jobs()
                .start_gui(command, ctx.workspace, ctx.policy, exec.host.session())?;
        let job = started
            .split_whitespace()
            .next()
            .unwrap_or("job")
            .to_string();
        // The job's Job Object holds every process it starts, detached or
        // not: a PyInstaller exe and its real app, `start`, `cmd /c`.
        let pids = || -> HashSet<u32> { exec.host.jobs().pids(&job).into_iter().collect() };
        let found = win::wait_for(wait, || {
            if exec.cancel.is_cancelled() {
                return Some(None);
            }
            let tree = pids();
            if tree.is_empty() {
                // Over before showing anything: a crash at start.
                return Some(None);
            }
            win::windows()
                .into_iter()
                .filter(|w| !before.contains(&w.hwnd) && tree.contains(&w.pid))
                .max_by_key(|w| (w.dialog, w.rect.right - w.rect.left))
                .map(Some)
        });
        exec.check()?;
        match found.flatten() {
            Some(w) => {
                // Let it paint its first frame before reading.
                std::thread::sleep(Duration::from_millis(400));
                Ok(format!(
                    "Started as {job}; window open:
{}

{}
It keeps running after this turn; stop it with process action=kill id={job}.",
                    line(&w).trim_start_matches("- "),
                    read_window(&w, "auto", None).text
                ))
            }
            None => {
                // Some Windows apps (Store/packaged apps like Notepad, or a
                // single-instance launcher) hand off to a process outside the
                // job and exit 0, even though a window did open. Look for a new
                // window of the same executable before calling it a failure.
                let new_window = || -> Option<Win> {
                    let exe = program_name(command)?;
                    win::windows()
                        .into_iter()
                        .filter(|w| !before.contains(&w.hwnd))
                        .filter(|w| {
                            let by_path = win::exe_path(w.pid).is_some_and(|p| {
                                p.rsplit(['\\', '/']).next().unwrap_or(&p).to_lowercase() == exe
                            });
                            by_path || win::process_name(w.pid).as_deref() == Some(exe.as_str())
                        })
                        .max_by_key(|w| (w.dialog, w.rect.right - w.rect.left))
                };
                let handed = win::wait_for(wait.min(Duration::from_secs(3)), || {
                    if exec.cancel.is_cancelled() {
                        return Some(None);
                    }
                    new_window().map(Some)
                });
                exec.check()?;
                if let Some(Some(w)) = handed {
                    std::thread::sleep(Duration::from_millis(350));
                    return Ok(format!(
                        "Started as {job}; window open (the app handed off to its own process):\n{}\n\n{}",
                        line(&w).trim_start_matches("- "),
                        read_window(&w, "auto", None).text
                    ));
                }
                let still = !pids().is_empty();
                let out = exec.host.jobs().read(&job).unwrap_or_default();
                if has_url && !still && out.contains("exit 0") {
                    return Ok(format!(
                        "URL handed off to existing browser window ({job}).\n{out}"
                    ));
                }
                let why = if still {
                    format!(
                        "no window appeared within {}s (it is still running)",
                        wait.as_secs()
                    )
                } else {
                    "it ended before opening a window".to_string()
                };
                Ok(format!(
                    "Started as {job}, but {why}.\n{out}\nUse desktop_inspect action=windows to check whether the app reused an existing window."
                ))
            }
        }
    }

    /// An open window of the program `command` starts (same executable, or a
    /// script named in the command line shown in its title).
    fn already_open(command: &str) -> Option<Win> {
        let exe = program_name(command)?;
        if matches!(
            exe.as_str(),
            "python.exe"
                | "pythonw.exe"
                | "cmd.exe"
                | "powershell.exe"
                | "pwsh.exe"
                | "node.exe"
                | "java.exe"
                | "javaw.exe"
        ) {
            return None;
        }
        win::windows().into_iter().find(|w| {
            let by_path = win::exe_path(w.pid)
                .is_some_and(|p| p.rsplit(['\\', '/']).next().unwrap_or(&p).to_lowercase() == exe);
            // Packaged/Store apps may refuse the full-path query, but the
            // Toolhelp executable name still matches ("Notepad.exe").
            by_path || win::process_name(w.pid).as_deref() == Some(exe.as_str())
        })
    }

    /// The executable a command line runs, lowercased with `.exe` (`./dist/App.exe --x` → `app.exe`).
    pub(super) fn program_name(command: &str) -> Option<String> {
        let c = command.trim();
        let c = c.strip_prefix("start ").unwrap_or(c);
        let first = match c.strip_prefix('"') {
            Some(rest) => rest.split('"').next()?,
            None => c.split_whitespace().next()?,
        };
        let name = first.rsplit(['\\', '/']).next()?.to_lowercase();
        if name.is_empty() {
            return None;
        }
        Some(if name.ends_with(".exe") {
            name
        } else {
            format!("{name}.exe")
        })
    }

    // ------------------------------------------------------------- wait

    fn wait(args: &Value, exec: &Exec<'_>) -> Result<String> {
        let t = target(args);
        if !t.any() {
            return Err(ToolError::BadArguments("pass `title` or `pid`".into()));
        }
        let text = opt_str(args, "text").map(str::to_lowercase);
        let gone = args["gone"].as_bool().unwrap_or(false);
        let limit = secs(args);
        let started = Instant::now();
        let mut last_read = String::new();
        let mut first = true;
        // Some(Some(w)): seen in `w`; Some(None): gone (or cancelled).
        let hit: Option<Option<Win>> = win::wait_for(limit, || {
            if exec.cancel.is_cancelled() {
                return Some(None);
            }
            let t = target(args);
            let wins = find(&t);
            let Some(w) = wins.first() else {
                return gone.then_some(None);
            };
            match &text {
                None => (!gone).then(|| Some(w.clone())),
                Some(needle) => {
                    // Read immediately on the first pass; only pace retries (~600 ms).
                    if first {
                        first = false;
                    } else {
                        std::thread::sleep(Duration::from_millis(600));
                        if exec.cancel.is_cancelled() {
                            return Some(None);
                        }
                    }
                    let r = read_window(w, "auto", None);
                    let has = r.text.to_lowercase().contains(needle.as_str());
                    last_read = r.text;
                    (has != gone).then(|| Some(w.clone()))
                }
            }
        });
        exec.check()?;
        let took = started.elapsed().as_millis();
        match hit {
            Some(Some(w)) => Ok(format!(
                "Done after {took} ms:\n{}\n\n{}",
                line(&w).trim_start_matches("- "),
                if last_read.is_empty() {
                    read_window(&w, "auto", None).text
                } else {
                    last_read
                }
            )),
            Some(None) => Ok(format!("Done after {took} ms: the window is gone.")),
            None => {
                let state = if find(&t).is_empty() {
                    not_found(&t)
                } else {
                    format!("Last read:\n{last_read}")
                };
                Ok(format!(
                    "Timed out after {}s ({}).\n{state}",
                    limit.as_secs(),
                    if gone { "still there" } else { "not seen" }
                ))
            }
        }
    }

    // ------------------------------------------------- screenshot, focus

    fn screenshot(args: &Value) -> Result<String> {
        let t = target(args);
        let (img, what) = if args["screen"].as_bool().unwrap_or(false) {
            let r = virtual_screen();
            (win::capture_screen(r), "the whole screen".to_string())
        } else {
            if !t.any() {
                return Err(ToolError::BadArguments(
                    "pass `title` or `pid` (or `screen: true` for the whole screen)".into(),
                ));
            }
            let w = find(&t)
                .into_iter()
                .next()
                .ok_or_else(|| ToolError::Failed(not_found(&t)))?;
            if w.minimized {
                return Err(ToolError::Failed(format!(
                    "\"{}\" is minimized: nothing to capture. Use action read for its controls, or focus it first.",
                    w.title
                )));
            }
            (win::capture(&w), format!("\"{}\"", w.title))
        };
        let img = img.ok_or_else(|| ToolError::Failed(format!("could not capture {what}")))?;
        let uniform = win::client_is_uniform(&img);
        let out = save(&img, &what)?;
        if uniform {
            // A black screenshot of an occluded WebView2 window reads as "the
            // app is blank" and sends the model down the wrong path. Keep the
            // image (the person may still see something), but say what it is.
            Ok(format!(
                "[captura uniforme: a área útil da janela saiu de uma cor só (provável janela ocluída ou WebView2 sem composição). Não conclua que o app está vazio: use action=read (UIA+OCR); para WebView2, confirme por CDP; action=focus só quando o usuário permitir.]\n\n{out}"
            ))
        } else {
            Ok(out)
        }
    }

    fn virtual_screen() -> windows::Win32::Foundation::RECT {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        };
        // SAFETY: plain metric queries.
        unsafe {
            let (x, y) = (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
            );
            windows::Win32::Foundation::RECT {
                left: x,
                top: y,
                right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN),
                bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }

    fn save(img: &RgbaImage, what: &str) -> Result<String> {
        use std::time::{SystemTime, UNIX_EPOCH};
        let dir = zerith_core::Paths::resolve()
            .root
            .join("desktop")
            .join("shots");
        std::fs::create_dir_all(&dir)?;
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let path = dir.join(format!("{ms}.png"));
        img.save(&path)
            .map_err(|e| ToolError::Failed(format!("could not save the PNG: {e}")))?;
        super::prune_old_shots(&dir, 30);
        let kb = std::fs::metadata(&path)?.len().div_ceil(1024);
        let shown = path.display().to_string().replace('\\', "/");
        Ok(format!(
            "{} png, {kb} KB: ![imagem](<{shown}>)\nScreenshot of {what}, {}x{} px, saved at {} (captured without bringing it forward).",
            crate::IMAGE_MARKER,
            img.width(),
            img.height(),
            path.display()
        ))
    }

    fn focus(args: &Value) -> Result<String> {
        let w = one(args)?;
        if win::focus(w.hwnd) {
            Ok(format!(
                "In front now: {}",
                line(&w).trim_start_matches("- ")
            ))
        } else {
            let front = win::windows()
                .into_iter()
                .find(|f| f.hwnd == win::root_of(win::foreground()))
                .map(|f| f.title)
                .unwrap_or_default();
            Ok(format!(
                "Windows did not hand over the focus (it only lets the app the user is using do that); \"{}\" is flashing in the taskbar instead. In front: \"{front}\". `read` and `screenshot` work without focus.",
                w.title
            ))
        }
    }

    fn close(args: &Value) -> Result<String> {
        let w = one(args)?;
        if !win::close(w.hwnd) {
            return Err(ToolError::Failed(format!(
                "could not ask \"{}\" to close",
                w.title
            )));
        }
        let gone = win::wait_for(Duration::from_secs(3), || {
            (!win::alive(w.hwnd)).then_some(())
        });
        Ok(match gone {
            Some(()) => format!("Closed: \"{}\" (pid {}).", w.title, w.pid),
            None => {
                let still = find(&Target {
                    title: None,
                    pids: Some(win::process_tree(w.pid)),
                    pid: Some(w.pid),
                });
                let dialog = still.iter().find(|d| d.dialog);
                match dialog {
                    Some(d) => format!(
                        "\"{}\" asked something before closing:\n{}",
                        w.title,
                        read_window(d, "auto", None).text
                    ),
                    None => format!("\"{}\" did not close within 3 s (still running).", w.title),
                }
            }
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_program_of_a_command_line() {
            assert_eq!(
                program_name("./dist/Parks-ONT.exe").as_deref(),
                Some("parks-ont.exe")
            );
            assert_eq!(
                program_name(r#""C:\Program Files\App\app.exe" --x"#).as_deref(),
                Some("app.exe")
            );
            assert_eq!(
                program_name("notepad a.txt").as_deref(),
                Some("notepad.exe")
            );
            assert_eq!(program_name("   ").as_deref(), None);
        }

        #[test]
        fn the_merge_keeps_the_base_fills_gaps_and_drops_specks() {
            let w = |t: &str, x: f32, line| Word {
                rect: layout::Rect::new(x, 0.0, 60.0, 14.0),
                text: t.into(),
                line,
            };
            let base = vec![w("HWTCOOOOO", 0.0, 0), w("pr~nto", 200.0, 0)];
            let other = vec![
                w("HWTC00000", 1.0, 0),
                w("pronto", 201.0, 0),
                w("PON", 400.0, 0),
                w("x", 600.0, 0),
            ];
            let got: Vec<String> = merge(base, other).into_iter().map(|w| w.text).collect();
            // O/0 is fix_ocr's job; a stray symbol loses; a missed word is
            // added; a one-letter speck only one pass saw is not.
            assert_eq!(got, ["HWTCOOOOO", "pronto", "PON"]);
        }

        /// The Tkinter window of the Parks ONT session: no accessibility
        /// tree at all, so everything comes from OCR. Opens a real window
        /// (behind the others, never focused): run by hand.
        ///   cargo test -p zerith-tools --lib desktop -- --ignored --nocapture
        #[test]
        #[ignore = "opens a real window"]
        fn reads_a_tkinter_window_behind_others_without_focus() {
            win::dpi_aware();
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("zdemo.py");
            std::fs::write(&script, TK_DEMO).unwrap();
            let mut child = std::process::Command::new("python")
                .arg(&script)
                .spawn()
                .expect("python on PATH");
            let t = Target {
                title: Some("zdemo parks".into()),
                pids: None,
                pid: None,
            };
            let w = win::wait_for(Duration::from_secs(15), || find(&t).into_iter().next())
                .expect("the window opens");
            std::thread::sleep(Duration::from_millis(500));
            let fg = win::foreground();
            let t0 = Instant::now();
            let r = read_window(&w, "auto", None);
            let ms = t0.elapsed().as_millis();
            let fg_after = win::foreground();
            let (nodes, _) = win::tree(w.hwnd, (w.rect.left, w.rect.top)).unwrap();
            let _ = child.kill();
            let _ = child.wait();
            assert!(
                nodes.iter().any(|n| n.password),
                "expected at least one password node in UIA tree"
            );
            assert!(
                nodes
                    .iter()
                    .filter(|n| n.password)
                    .all(|n| n.value.is_none()),
                "password node leaked value into Node.value"
            );
            println!("{}\n{:?}\n{ms} ms", r.text, r.notes);
            assert_eq!(
                fg_after, fg,
                "reading must not change the foreground window"
            );
            for want in [
                "Host da OLT",
                "172.20.40.2",
                "Ler OLT",
                "Lembrar senha",
                "bridge",
                "Serial",
                "PON",
                "HWTC00000",
                "HWTC00001",
                "HWTC00003",
                "gpon1/1",
                "gpon1/4",
                "19 ONTs pendentes",
                "status: pronto",
            ] {
                assert!(r.text.contains(want), "missing {want:?} in:\n{}", r.text);
            }
            assert!(ms < 3000, "read took {ms} ms");
        }

        /// An app with a full accessibility tree (WinForms): the text comes
        /// from it, exact, and OCR stays off.
        #[test]
        #[ignore = "opens a real window"]
        fn reads_a_winforms_window_from_its_accessibility_tree() {
            win::dpi_aware();
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("zform.ps1");
            std::fs::write(&script, WINFORMS_DEMO).unwrap();
            let mut child = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&script)
                .spawn()
                .unwrap();
            let t = Target {
                title: Some("zform olt".into()),
                pids: None,
                pid: None,
            };
            let w = win::wait_for(Duration::from_secs(20), || find(&t).into_iter().next())
                .expect("the window opens");
            std::thread::sleep(Duration::from_millis(500));
            let fg = win::foreground();
            let t0 = Instant::now();
            let r = read_window(&w, "auto", None);
            let ms = t0.elapsed().as_millis();
            let fg_after = win::foreground();
            let (nodes, _) = win::tree(w.hwnd, (w.rect.left, w.rect.top)).unwrap();
            let _ = child.kill();
            let _ = child.wait();
            assert!(
                nodes.iter().any(|n| n.password),
                "expected at least one password node in UIA tree"
            );
            assert!(
                nodes
                    .iter()
                    .filter(|n| n.password)
                    .all(|n| n.value.is_none()),
                "password node leaked value into Node.value"
            );
            println!(
                "{}
{:?} uia={} ocr={}
{ms} ms",
                r.text, r.notes, r.uia_items, r.ocr_items
            );
            assert_eq!(
                fg_after, fg,
                "reading must not change the foreground window"
            );
            for want in [
                "Host: [10.27.30.2]",
                "[x] Lembrar senha",
                "( ) veip",
                "(•) bridge",
                "[Ler OLT]",
                "[Aplicar] (disabled)",
                "Senha: [password]",
            ] {
                assert!(
                    r.text.contains(want),
                    "missing {want:?} in:
{}",
                    r.text
                );
            }
            assert!(!r.text.contains("segredo123"), "a password leaked");
            assert!(
                !r.text.contains("Host Host"),
                "the label is said twice:
{}",
                r.text
            );
            assert_eq!(r.ocr_items, 0, "OCR ran on a window with a full tree");
        }

        const WINFORMS_DEMO: &str = r#"
Add-Type -AssemblyName System.Windows.Forms
$f = New-Object Windows.Forms.Form; $f.Text = "ZFORM OLT teste"; $f.Width = 520; $f.Height = 300
$f.StartPosition = "Manual"; $f.Left = 60; $f.Top = 60
function Add($c, $x, $y, $w) { $c.Left = $x; $c.Top = $y; if ($w) { $c.Width = $w }; $f.Controls.Add($c) }
$l = New-Object Windows.Forms.Label; $l.Text = "Host"; Add $l 10 14 60
$h = New-Object Windows.Forms.TextBox; $h.Name = "Host"; $h.AccessibleName = "Host"; $h.Text = "10.27.30.2"; Add $h 80 10 160
$p = New-Object Windows.Forms.TextBox; $p.AccessibleName = "Senha"; $p.UseSystemPasswordChar = $true; $p.Text = "segredo123"; Add $p 80 40 160
$c = New-Object Windows.Forms.CheckBox; $c.Text = "Lembrar senha"; $c.Checked = $true; Add $c 10 70 160
$r1 = New-Object Windows.Forms.RadioButton; $r1.Text = "bridge"; $r1.Checked = $true; Add $r1 10 100 100
$r2 = New-Object Windows.Forms.RadioButton; $r2.Text = "veip"; Add $r2 120 100 100
$b = New-Object Windows.Forms.Button; $b.Text = "Ler OLT"; Add $b 260 10 100
$a = New-Object Windows.Forms.Button; $a.Text = "Aplicar"; $a.Enabled = $false; Add $a 260 40 100
$t = New-Object Windows.Forms.Timer; $t.Interval = 60000; $t.Add_Tick({ $f.Close() }); $t.Start()
[void]$f.ShowDialog()
"#;

        /// The Parks ONT session: an error box over the app, nobody to click
        /// it. `read` puts the dialog first, with its message.
        #[test]
        #[ignore = "opens a real window"]
        fn a_modal_error_box_is_read_first_with_its_message() {
            win::dpi_aware();
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("zmodal.py");
            std::fs::write(&script, MODAL_DEMO).unwrap();
            let mut child = std::process::Command::new("python")
                .arg(&script)
                .spawn()
                .expect("python on PATH");
            let pid = child.id();
            let args = serde_json::json!({"action": "read", "pid": pid});
            let t = target(&args);
            let ready = win::wait_for(Duration::from_secs(15), || {
                find(&target(&args)).into_iter().find(|w| w.dialog)
            });
            assert!(ready.is_some(), "the dialog opens");
            std::thread::sleep(Duration::from_millis(400));
            let listed = list(&args);
            let wins = find(&t);
            let r = read_window(&wins[0], "auto", None);
            let _ = child.kill();
            let _ = child.wait();
            println!("{listed}\n{}", r.text);
            assert!(wins[0].dialog, "the dialog comes first");
            assert!(listed.contains("login nao aceito"), "{listed}");
            assert!(r.text.contains("login nao aceito"), "{}", r.text);
        }

        const MODAL_DEMO: &str = r#"
import tkinter as tk
from tkinter import messagebox
r = tk.Tk(); r.title("ZMODAL Parks"); r.geometry("500x300+80+80")
tk.Label(r, text="Parks ONT").pack()
r.after(300, lambda: messagebox.showerror("Parks ONT", "login nao aceito pela OLT (nao apareceu prompt)"))
r.after(60000, r.destroy)
r.mainloop()
"#;

        const TK_DEMO: &str = r#"
import tkinter as tk
from tkinter import ttk
r = tk.Tk(); r.title("ZDEMO Parks teste"); r.geometry("700x420+40+40")
f = ttk.Frame(r, padding=8); f.pack(fill="both", expand=True)
ttk.Label(f, text="Host da OLT:").grid(row=0, column=0, sticky="w")
e = ttk.Entry(f, width=30); e.insert(0, "172.20.40.2"); e.grid(row=0, column=1)
ttk.Button(f, text="Ler OLT").grid(row=0, column=2, padx=6)
tk.Button(f, text="Botao classico").grid(row=0, column=3)
ttk.Checkbutton(f, text="Lembrar senha").grid(row=1, column=0, sticky="w")
cb = ttk.Combobox(f, values=["bridge", "veip"]); cb.set("bridge"); cb.grid(row=1, column=1)
tv = ttk.Treeview(f, columns=("serial", "pon"), show="headings", height=5)
tv.heading("serial", text="Serial"); tv.heading("pon", text="PON")
for i in range(4): tv.insert("", "end", values=(f"HWTC0000{i}", f"gpon1/{i+1}"))
tv.grid(row=2, column=0, columnspan=4, pady=8, sticky="nsew")
t = tk.Text(f, height=4); t.insert("1.0", "log: conectado em 172.20.40.2\nlog: 19 ONTs pendentes"); t.grid(row=3, column=0, columnspan=4, sticky="ew")
ttk.Label(f, text="status: pronto").grid(row=4, column=0, sticky="w")
r.after(60000, r.destroy)
r.mainloop()
"#;

        #[test]
        #[ignore = "opens a real window"]
        fn ocr_keeps_portuguese_words_beside_digits_intact_in_real_window() {
            win::dpi_aware();
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("zpt.py");
            std::fs::write(&script, PT_WORDS_DEMO).unwrap();
            let mut child = std::process::Command::new("python")
                .arg(&script)
                .spawn()
                .expect("python on PATH");
            let t = Target {
                title: Some("zpt ocr".into()),
                pids: None,
                pid: None,
            };
            let w = win::wait_for(Duration::from_secs(15), || find(&t).into_iter().next())
                .expect("the window opens");
            std::thread::sleep(Duration::from_millis(500));
            let fg = win::foreground();
            let r = read_window(&w, "auto", None);
            let fg_after = win::foreground();
            let _ = child.kill();
            let _ = child.wait();
            println!("{}\n{:?}", r.text, r.notes);
            assert_eq!(fg_after, fg, "reading must not change foreground");
            for bad in ["Err0:1", "Protocol0-1", "Nive1-2", "1-0utubro", "2.1nfo"] {
                assert!(
                    !r.text.contains(bad),
                    "corrupted OCR {bad:?} in:\n{}",
                    r.text
                );
            }
            for want in ["172.20.40.2", "gpon1/2"] {
                assert!(r.text.contains(want), "missing {want:?} in:\n{}", r.text);
            }
        }

        const PT_WORDS_DEMO: &str = r#"
import tkinter as tk
from tkinter import ttk
r = tk.Tk(); r.title("ZPT OCR teste"); r.geometry("520x320+60+60")
f = ttk.Frame(r, padding=10); f.pack(fill="both", expand=True)
for i, txt in enumerate([
    "Erro:1",
    "Protocolo-1",
    "Nivel-2",
    "1-Outubro",
    "2.Info",
    "172.20.40.2",
    "gpon1/2",
]):
    ttk.Label(f, text=txt).grid(row=i, column=0, sticky="w", pady=2)
r.after(60000, r.destroy)
r.mainloop()
"#;
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use zerith_security::{preset, Mode, Policy};

    #[test]
    fn concurrency_safe_matches_read_only_actions() {
        let tool = all().into_iter().next().unwrap();
        for safe in ["windows", "read"] {
            assert!(
                tool.concurrency_safe(&json!({ "action": safe })),
                "{safe} should be concurrency_safe"
            );
        }
        for mutating in [
            "screenshot",
            "click",
            "type",
            "scroll",
            "launch",
            "focus",
            "close",
        ] {
            assert!(
                !tool.concurrency_safe(&json!({ "action": mutating })),
                "{mutating} should NOT be concurrency_safe"
            );
        }
    }

    #[test]
    fn action_maps_scroll_and_coordinate_click_to_shell() {
        let ws = std::env::current_dir().unwrap();
        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Default, &ws);
        let ctx = CallCtx {
            workspace: &ws,
            policy: &pol,
            memory: None,
            scope: None,
        };
        let scroll_act = action(
            &json!({"action": "scroll", "title": "Zerith", "delta": -5}),
            &ctx,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            scroll_act,
            zerith_security::Action::Shell(s) if s.contains("desktop scroll -5") && s.contains("Zerith")
        ));

        let xy_act = action(
            &json!({"action": "click", "title": "Zerith", "x": 120, "y": 45}),
            &ctx,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            xy_act,
            zerith_security::Action::Shell(s) if s.contains("(120, 45)") && s.contains("Zerith")
        ));
    }

    #[test]
    fn filter_read_lines_filters_case_insensitively() {
        let sample = "[Save]\nCancel button\n[SAVE ALL]\n";
        assert_eq!(filter_read_lines(sample, "save"), "[Save]\n[SAVE ALL]\n");
        let miss = filter_read_lines(sample, "nonexistent");
        assert!(miss.contains("nenhuma linha corresponde"), "{miss}");
    }

    #[test]
    fn prune_old_shots_keeps_newest_n() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["100.png", "200.png", "300.png", "400.png", "notes.txt"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        prune_old_shots(dir.path(), 2);
        assert!(!dir.path().join("100.png").exists());
        assert!(!dir.path().join("200.png").exists());
        assert!(dir.path().join("300.png").exists());
        assert!(dir.path().join("400.png").exists());
        assert!(dir.path().join("notes.txt").exists());
    }
}
