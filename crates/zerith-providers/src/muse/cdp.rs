//! A real Chrome/Edge, driven over the DevTools protocol, for the three things
//! that need one:
//!
//! * **login**: a visible window on muse.ai; the person signs in with Meta
//!   there (Zerith never sees the password, or the page), and Zerith reads
//!   the resulting cookies, HttpOnly included, with `Storage.getCookies`;
//! * **bootstrap fallback**: when muse.ai refuses the direct calls (TLS
//!   fingerprint), the same four calls run as `fetch` inside the page;
//! * **quota**: the plan numbers only exist in the Settings dialog.
//!
//! Every run uses a fresh profile folder that is deleted afterwards, so no
//! cookie outlives the run on disk: the vault is the only place they live.
//! Browser lookup mirrors `zerith-tools`' `browser_exe` (`ZERITH_BROWSER`,
//! then Edge, then Chrome). The quota clicks are ported from
//! Alishahryar1/muse2api `engine.py` (MIT): the menu opens on pointer events,
//! so a JS `click()` is not enough and real mouse events are dispatched.

use super::bootstrap::{BootError, Tokens};
use super::ws::{Message, WebSocket};
use super::MuseSecret;
use serde_json::{json, Value};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub fn browser_exe() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("ZERITH_BROWSER") {
        return Some(p.into());
    }
    let candidates: &[&str] = if cfg!(windows) {
        &[
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ]
    } else {
        &[
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/usr/bin/microsoft-edge",
            "/snap/bin/chromium",
        ]
    };
    candidates.iter().map(PathBuf::from).find(|p| p.exists())
}

pub struct Browser {
    child: Child,
    profile: PathBuf,
    ws: Option<WebSocket<TcpStream>>,
    next_id: u64,
}

fn err(m: impl std::fmt::Display) -> String {
    super::redact(&m.to_string())
}

impl Browser {
    pub fn launch(headless: bool, url: &str) -> Result<Self, String> {
        let exe = browser_exe().ok_or_else(|| {
            "nenhum Chrome ou Edge encontrado (defina ZERITH_BROWSER, ou cole o cabeçalho Cookie)"
                .to_string()
        })?;
        let runs = super::state_dir().join("muse-browser");
        sweep_stale_profiles(&runs);
        let profile = runs.join(format!(
            "run-{}-{}",
            std::process::id(),
            super::hex(&super::noise::random::<6>())
        ));
        std::fs::create_dir_all(&profile).map_err(err)?;
        let mut cmd = Command::new(&exe);
        // No --remote-allow-origins: our client sends no Origin header, and
        // the flag would let any local page drive the logged-in browser.
        cmd.arg(format!("--user-data-dir={}", profile.display()))
            .arg("--remote-debugging-port=0")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-sync")
            .arg("--window-size=1280,900");
        if headless {
            cmd.arg("--headless=new").arg("--mute-audio");
        } else {
            cmd.arg("--new-window");
        }
        cmd.arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = cmd
            .spawn()
            .map_err(|e| err(format!("não abriu {}: {e}", exe.display())))?;
        let mut b = Self {
            child,
            profile,
            ws: None,
            next_id: 0,
        };
        let deadline = Instant::now() + Duration::from_secs(25);
        let (port, path) = loop {
            if let Some(found) = active_port(&b.profile) {
                break found;
            }
            if Instant::now() > deadline {
                return Err("o navegador não abriu a porta de depuração".into());
            }
            if let Ok(Some(_)) = b.child.try_wait() {
                return Err(
                    "o navegador fechou ao abrir (já há uma janela usando este perfil?)".into(),
                );
            }
            std::thread::sleep(Duration::from_millis(150));
        };
        let tcp = TcpStream::connect(("127.0.0.1", port)).map_err(err)?;
        let ws = WebSocket::connect(
            tcp,
            &format!("127.0.0.1:{port}"),
            &path,
            &[],
            Duration::from_secs(10),
        )
        .map_err(err)?;
        b.ws = Some(ws);
        Ok(b)
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// One command; events in between are skipped.
    pub fn send(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let mut msg = json!({"id": id, "method": method, "params": params});
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        let ws = self.ws.as_mut().ok_or("navegador sem conexão")?;
        ws.send_text(&msg.to_string()).map_err(err)?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("o navegador não respondeu a {method}"));
            }
            let Some(Message::Text(t)) =
                ws.poll(left.min(Duration::from_millis(500))).map_err(err)?
            else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<Value>(&t) else {
                continue;
            };
            if v["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(e) = v.get("error") {
                return Err(err(format!(
                    "{method}: {}",
                    e["message"].as_str().unwrap_or("erro")
                )));
            }
            return Ok(v["result"].clone());
        }
    }

    /// A flat session on the first page target.
    pub fn page(&mut self) -> Result<String, String> {
        let t = Duration::from_secs(10);
        let targets = self.send(None, "Target.getTargets", json!({}), t)?;
        let target = targets["targetInfos"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["type"] == "page"))
            .and_then(|x| x["targetId"].as_str())
            .map(str::to_string);
        let target = match target {
            Some(id) => id,
            None => self.send(
                None,
                "Target.createTarget",
                json!({"url": "about:blank"}),
                t,
            )?["targetId"]
                .as_str()
                .ok_or("sem aba")?
                .to_string(),
        };
        let s = self.send(
            None,
            "Target.attachToTarget",
            json!({"targetId": target, "flatten": true}),
            t,
        )?;
        s["sessionId"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "não anexou à aba".to_string())
    }

    /// `muse.ai` cookies, HttpOnly included.
    pub fn muse_cookies(&mut self) -> Result<Vec<(String, String)>, String> {
        let r = self.send(
            None,
            "Storage.getCookies",
            json!({}),
            Duration::from_secs(10),
        )?;
        Ok(r["cookies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| {
                let d = c["domain"].as_str().unwrap_or("").trim_start_matches('.');
                d == "muse.ai" || d.ends_with(".muse.ai")
            })
            .filter_map(|c| {
                Some((
                    c["name"].as_str()?.to_string(),
                    c["value"].as_str()?.to_string(),
                ))
            })
            .filter(|(_, v)| !v.is_empty())
            .collect())
    }

    pub fn set_cookies(&mut self, secret: &MuseSecret) -> Result<(), String> {
        let cookies: Vec<Value> = secret
            .cookies
            .iter()
            .map(|(k, v)| {
                json!({"name": k, "value": v, "url": "https://muse.ai/", "secure": true,
                       "httpOnly": true, "sameSite": "Lax"})
            })
            .collect();
        self.send(
            None,
            "Storage.setCookies",
            json!({"cookies": cookies}),
            Duration::from_secs(10),
        )
        .map(|_| ())
    }

    pub fn eval(&mut self, session: &str, expr: &str, timeout: Duration) -> Result<Value, String> {
        let r = self.send(
            Some(session),
            "Runtime.evaluate",
            json!({"expression": expr, "awaitPromise": true, "returnByValue": true}),
            timeout + Duration::from_secs(2),
        )?;
        if let Some(ex) = r.get("exceptionDetails") {
            return Err(err(format!(
                "erro no script da página: {}",
                ex["exception"]["description"]
                    .as_str()
                    .or_else(|| ex["text"].as_str())
                    .unwrap_or("?")
            )));
        }
        Ok(r["result"]["value"].clone())
    }

    /// The person's login UA, and matching client hints, so the session's
    /// binding holds inside this browser too.
    pub fn impersonate(&mut self, session: &str, secret: &MuseSecret) -> Result<(), String> {
        let Some(ua) = secret.user_agent.clone() else {
            return Ok(());
        };
        let major = ua
            .split("Chrome/")
            .nth(1)
            .and_then(|r| r.split('.').next())
            .unwrap_or("143")
            .to_string();
        let brand = if ua.contains("Edg/") {
            "Microsoft Edge"
        } else {
            "Google Chrome"
        };
        let platform = if ua.contains("Windows") {
            "Windows"
        } else if ua.contains("Mac OS X") {
            "macOS"
        } else {
            "Linux"
        };
        self.send(
            Some(session),
            "Emulation.setUserAgentOverride",
            json!({
                "userAgent": ua,
                "userAgentMetadata": {
                    "brands": [
                        {"brand": "Chromium", "version": major},
                        {"brand": brand, "version": major},
                        {"brand": "Not A(Brand", "version": "99"},
                    ],
                    "platform": platform, "platformVersion": "", "architecture": "x86",
                    "model": "", "mobile": false,
                }
            }),
            Duration::from_secs(10),
        )
        .map(|_| ())
    }

    pub fn goto(&mut self, session: &str, url: &str) -> Result<(), String> {
        self.send(
            Some(session),
            "Page.enable",
            json!({}),
            Duration::from_secs(10),
        )?;
        self.send(
            Some(session),
            "Page.navigate",
            json!({"url": url}),
            Duration::from_secs(30),
        )?;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let state = self
                .eval(session, "document.readyState", Duration::from_secs(5))
                .unwrap_or(Value::Null);
            if state == "complete" || state == "interactive" {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Err("muse.ai não carregou no navegador".into())
    }

    pub fn click_at(&mut self, session: &str, x: f64, y: f64) -> Result<(), String> {
        for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
            self.send(
                Some(session),
                "Input.dispatchMouseEvent",
                json!({"type": kind, "x": x, "y": y, "button": "left", "clickCount": 1}),
                Duration::from_secs(5),
            )?;
        }
        Ok(())
    }

    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if self.ws.is_some() {
            let _ = self.send(None, "Browser.close", json!({}), Duration::from_secs(3));
        }
        self.ws = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && self.alive() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        // the profile held the session cookies: it must not stay behind
        remove_profile(&self.profile);
    }
}

/// Deletes a profile folder, retrying while the browser lets go of its files.
/// A folder that stays is reported: it holds the account's cookies, and the
/// next launch sweeps it.
fn remove_profile(profile: &Path) -> bool {
    for _ in 0..20 {
        if std::fs::remove_dir_all(profile).is_ok() || !profile.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    eprintln!(
        "zerith: muse: não consegui apagar o perfil temporário {} (o próximo uso tenta de novo)",
        profile.display()
    );
    false
}

/// Whether process `pid` still runs. Unknown counts as running, so a folder
/// in use by another Zerith is never touched.
fn pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    let out = {
        use std::os::windows::process::CommandExt;
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output()
    };
    #[cfg(not(windows))]
    let out = Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match out {
        #[cfg(windows)]
        Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&format!("\"{pid}\"")),
        #[cfg(not(windows))]
        Ok(o) => o.status.success(),
        Err(_) => true,
    }
}

/// Profiles left by runs whose Zerith process is gone (killed mid-login, a
/// panic, a delete Windows refused): each one holds live muse.ai and Meta
/// cookies. A browser still open on one is closed first.
fn sweep_stale_profiles(runs: &Path) {
    let Ok(entries) = std::fs::read_dir(runs) else {
        return;
    };
    let me = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(pid) = name
            .strip_prefix("run-")
            .and_then(|r| r.split('-').next())
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me || pid_alive(pid) {
            continue;
        }
        let path = entry.path();
        if let Some((port, ws_path)) = active_port(&path) {
            close_orphan(port, &ws_path);
        }
        remove_profile(&path);
    }
}

/// `Browser.close` to a browser whose owner died; nothing if it is gone.
fn close_orphan(port: u16, ws_path: &str) {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(tcp) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else {
        return;
    };
    let Ok(mut ws) = WebSocket::connect(
        tcp,
        &format!("127.0.0.1:{port}"),
        ws_path,
        &[],
        Duration::from_secs(3),
    ) else {
        return;
    };
    let _ = ws.send_text(&json!({"id": 1, "method": "Browser.close", "params": {}}).to_string());
    let _ = ws.poll(Duration::from_secs(2));
}

impl Drop for Browser {
    fn drop(&mut self) {
        if self.profile.exists() || self.alive() {
            self.shutdown();
        }
    }
}

fn active_port(profile: &Path) -> Option<(u16, String)> {
    let text = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok()?;
    let mut lines = text.lines();
    let port = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim().to_string();
    (!path.is_empty()).then_some((port, path))
}

/// `"Chromium";v="142", "Microsoft Edge";v="142"` from `navigator.userAgentData`.
pub fn brands_header(brands: &Value) -> Option<String> {
    let list: Vec<String> = brands
        .as_array()?
        .iter()
        .filter_map(|b| {
            Some(format!(
                "\"{}\";v=\"{}\"",
                b["brand"].as_str()?,
                b["version"].as_str()?
            ))
        })
        .collect();
    (!list.is_empty()).then(|| list.join(", "))
}

/// Opens muse.ai in a visible window and waits for the person to sign in.
/// Returns the cookies and the browser's identity; never reads the page.
pub fn login(timeout: Duration, on_status: &dyn Fn(&str)) -> Result<MuseSecret, String> {
    let mut b = Browser::launch(false, "https://muse.ai/")?;
    on_status("Entre na sua conta Muse (Meta) na janela que abriu; ela fecha sozinha no fim.");
    let deadline = Instant::now() + timeout;
    let required = super::REQUIRED_COOKIES;
    let mut seen_at: Option<Instant> = None;
    let cookies = loop {
        if !b.alive() {
            return Err("a janela foi fechada antes do login terminar".into());
        }
        if Instant::now() > deadline {
            return Err("tempo esgotado esperando o login no muse.ai".into());
        }
        let got = b.muse_cookies().unwrap_or_default();
        let has_all = required.iter().all(|r| got.iter().any(|(k, _)| k == r));
        match (has_all, seen_at) {
            // the app rotates cookies right after login: read once more
            (true, None) => seen_at = Some(Instant::now()),
            (true, Some(t)) if t.elapsed() > Duration::from_secs(3) => break got,
            (false, _) => seen_at = None,
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(1000));
    };
    let mut secret = MuseSecret::default();
    secret.cookies.extend(cookies);
    if let Ok(session) = b.page() {
        let who = b
            .eval(
                &session,
                "JSON.stringify({ua: navigator.userAgent, brands: (navigator.userAgentData||{}).brands||null, platform: (navigator.userAgentData||{}).platform||null})",
                Duration::from_secs(5),
            )
            .ok()
            .and_then(|v| v.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()))
            .unwrap_or(Value::Null);
        secret.user_agent = who["ua"].as_str().map(str::to_string);
        secret.sec_ch_ua = brands_header(&who["brands"]);
        secret.platform = who["platform"].as_str().map(|p| format!("\"{p}\""));
    }
    super::remember(&secret);
    b.close();
    Ok(secret)
}

const BOOTSTRAP_JS: &str = r#"(async () => {
  const j = async (method, path, body) => {
    const r = await fetch(path, {method, credentials: 'include',
      headers: body ? {'content-type': 'application/json'} : {},
      body: body ? JSON.stringify(body) : undefined});
    const t = await r.text(); let v = null; try { v = JSON.parse(t); } catch (e) {}
    return {status: r.status, body: v, text: v ? '' : t.slice(0, 200)};
  };
  const s = await j('GET', '/api/session');
  if (s.status !== 200) return {step: 'session', status: s.status, text: s.text};
  let vm = s.body && s.body.vm_id, gw = s.body && (s.body.gateway_url || s.body.gatewayUrl);
  if (!vm || (s.body && s.body.status !== 'assigned')) {
    const st = window.__hatchEarlyGatewayRuntimeState;
    if (st && st.activeGatewayUrl) {
      gw = st.activeGatewayUrl;
      vm = (gw.match(/wss:\/\/([a-f0-9-]{36})\./) || [])[1] || vm;
    }
  }
  if (!vm) return {step: 'vm', status: 0, text: String(s.body && s.body.status)};
  if (!gw) gw = 'wss://' + vm + '.metaaivm.com/';
  await j('POST', '/api/hatch/vm/wake', {vm_id: vm, retry_count: 0, connect_attempt_id: crypto.randomUUID()});
  const t = await j('POST', '/api/hatch/token', {vmAddress: gw, vmName: vm});
  if (t.status !== 200) return {step: 'token', status: t.status, text: t.text};
  const n = await j('POST', '/api/hatch/noise-notary-token', {vmName: vm});
  if (n.status !== 200) return {step: 'notary', status: n.status, text: n.text};
  return {ok: true, vm, gw, token: t.body && t.body.token, notary: n.body && n.body.notaryToken};
})()"#;

/// Muse's page, with the stored cookies and identity, headless.
fn open_muse(secret: &MuseSecret) -> Result<(Browser, String), String> {
    let mut b = Browser::launch(true, "about:blank")?;
    b.set_cookies(secret)?;
    let session = b.page()?;
    b.impersonate(&session, secret)?;
    b.goto(&session, "https://muse.ai/")?;
    Ok((b, session))
}

/// The bootstrap calls as `fetch` inside a real browser (Chrome's TLS).
pub fn bootstrap_in_browser(secret: &mut MuseSecret) -> Result<Tokens, BootError> {
    let (mut b, session) = open_muse(secret).map_err(BootError::Transport)?;
    let out = b
        .eval(&session, BOOTSTRAP_JS, Duration::from_secs(60))
        .map_err(BootError::Transport)?;
    if let Ok(c) = b.muse_cookies() {
        secret.cookies.extend(c);
        super::remember(secret);
    }
    b.close();
    if out["ok"] == true {
        let get = |k: &str| out[k].as_str().map(str::trim).filter(|s| !s.is_empty());
        return match (get("vm"), get("gw"), get("token"), get("notary")) {
            (Some(vm), Some(gw), Some(token), Some(notary)) => Ok(Tokens {
                vm_id: vm.into(),
                gateway_url: gw.into(),
                auth_token: token.into(),
                notary_token: notary.into(),
            }),
            _ => Err(BootError::Malformed(
                "tokens incompletos no navegador".into(),
            )),
        };
    }
    let status = out["status"].as_u64().unwrap_or(0) as u16;
    let step = out["step"].as_str().unwrap_or("?");
    let text = super::redact(out["text"].as_str().unwrap_or(""));
    Err(match status {
        401 => BootError::LoginLost(format!("{step}: http 401 no navegador")),
        0 => BootError::Malformed(format!("{step}: {text}")),
        s => BootError::Refused {
            status: s,
            body: format!("{step} (navegador): {text}"),
        },
    })
}

// muse2api `_QUOTA_SETTINGS_JS` / `_QUOTA_MENU_JS` / `_QUOTA_DIALOG_JS` (MIT)
const SETTINGS_BUTTON_JS: &str = r#"(() => {
  const visible = e => e.getClientRects().length > 0 && getComputedStyle(e).visibility !== 'hidden';
  const labels = ['Settings', '設定', '设置'];
  const b = [...document.querySelectorAll('[data-testid="hatch-dock-more"]')].find(visible)
    || [...document.querySelectorAll('button,[role=button]')].find(e =>
        visible(e) && labels.includes((e.getAttribute('aria-label') || '').trim()));
  if (!b) return null;
  const r = b.getBoundingClientRect();
  return JSON.stringify({x: r.x + r.width / 2, y: r.y + r.height / 2});
})()"#;

const SETTINGS_ITEM_JS: &str = r#"(() => {
  const visible = e => e.getClientRects().length > 0 && getComputedStyle(e).visibility !== 'hidden';
  const labels = ['Settings', '設定', '设置'];
  const exact = e => labels.includes((e.textContent || '').trim());
  const b = [...document.querySelectorAll('[role=menuitem]')].find(e =>
        visible(e) && (exact(e) || [...e.querySelectorAll('span,div')].some(exact)))
    || [...document.querySelectorAll('[role=menu] button,[role=menu] span,[role=menu] div')]
        .find(e => visible(e) && exact(e));
  if (!b) return null;
  const r = b.getBoundingClientRect();
  return JSON.stringify({x: r.x + r.width / 2, y: r.y + r.height / 2});
})()"#;

const DIALOG_TEXT_JS: &str = r#"(() => {
  const d = [...document.querySelectorAll('[role=dialog],[aria-modal=true]')]
    .find(e => e.getClientRects().length > 0 && getComputedStyle(e).visibility !== 'hidden');
  return d ? (d.innerText || '') : '';
})()"#;

fn click_found(b: &mut Browser, session: &str, js: &str, what: &str) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let v = b
            .eval(session, js, Duration::from_secs(5))
            .unwrap_or(Value::Null);
        if let Some(pt) = v
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        {
            let (x, y) = (
                pt["x"].as_f64().unwrap_or(0.0),
                pt["y"].as_f64().unwrap_or(0.0),
            );
            return b.click_at(session, x, y);
        }
        if Instant::now() > deadline {
            return Err(format!("não achei {what} no muse.ai (a interface mudou?)"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The Settings dialog's text, once it shows a weekly percentage. Cookies
/// the visit rotated land back in `secret`, for the caller to persist.
pub fn read_usage_text(secret: &mut MuseSecret) -> Result<String, String> {
    let (mut b, session) = open_muse(secret)?;
    let out = read_dialog(&mut b, &session);
    if let Ok(c) = b.muse_cookies() {
        let before = secret.cookies.clone();
        secret.cookies.extend(c);
        if secret.cookies != before {
            secret.updated_at = super::now_secs();
            super::remember(secret);
        }
    }
    b.close();
    out
}

fn read_dialog(b: &mut Browser, session: &str) -> Result<String, String> {
    click_found(b, session, SETTINGS_BUTTON_JS, "o botão de configurações")?;
    click_found(b, session, SETTINGS_ITEM_JS, "o item Settings do menu")?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut last = String::new();
    while Instant::now() < deadline {
        let text = b
            .eval(session, DIALOG_TEXT_JS, Duration::from_secs(5))
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if super::quota::parse_usage(&text).found {
            return Ok(text);
        }
        last = text;
        std::thread::sleep(Duration::from_millis(300));
    }
    Err(if last.is_empty() {
        "o painel de configurações do muse.ai não abriu".into()
    } else {
        "o painel de configurações não mostrou o uso semanal".into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_hint_brands_are_formatted_like_the_browser_sends_them() {
        let brands = json!([{"brand": "Chromium", "version": "142"}, {"brand": "Microsoft Edge", "version": "142"}]);
        assert_eq!(
            brands_header(&brands).as_deref(),
            Some("\"Chromium\";v=\"142\", \"Microsoft Edge\";v=\"142\"")
        );
        assert_eq!(brands_header(&Value::Null), None);
    }

    #[test]
    fn devtools_port_file_is_read() {
        // `target/`, not %TEMP%: the sandbox denies the latter (see oauth.rs)
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-scratch")
            .join(format!("muse-cdp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("DevToolsActivePort"),
            "9333\n/devtools/browser/abc\n",
        )
        .unwrap();
        assert_eq!(
            active_port(&dir),
            Some((9333, "/devtools/browser/abc".into()))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
