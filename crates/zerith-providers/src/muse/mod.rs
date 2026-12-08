//! Muse: Meta's personal agent at <https://muse.ai> (Hatch VM, Muse Spark
//! model), used through the person's **own** muse.ai login and weekly plan,
//! like the Claude and Codex subscriptions. This is not Meta's Model API
//! (dev.meta.ai, `api.meta.ai/v1`, `LLM|…` keys) and not the Graph API.
//!
//! The protocol is the web app's own and unofficial: cookies → session
//! bootstrap → a WebSocket to `hatch.metaaivm.com` carrying Noise XX, with
//! HTTP-shaped requests (protobuf) inside. Meta can change any of it at any
//! time; Meta's terms apply and the account can be limited.
//!
//! Module map: [`bootstrap`] (cookies → tokens), [`ws`] + [`noise`] +
//! [`proto`] + [`hatch`] (the transport), [`chat`] (side chat per session),
//! [`tools`] (tool calls through the prompt: Muse has no native tools),
//! [`quota`] (plan usage), [`cdp`] (the browser for login, fallback and
//! quota).
//!
//! Secrets: the vault entry is an [`OAuthCredential`] whose `access_token`
//! is this module's [`MuseSecret`] as JSON (cookies, browser identity, Noise
//! tokens). Every cookie and token value is registered for masking the moment
//! it is parsed ([`remember`]), and every error string built here goes
//! through [`redact`].

pub mod bootstrap;
pub mod cdp;
pub mod chat;
pub mod hatch;
pub mod noise;
pub mod proto;
pub mod quota;
pub mod tools;
pub mod ws;

use crate::oauth::{OAuthError, Quota};
use crate::{
    Cancel, ChatMessage, ChatRequest, Client, Completion, OAuthCredential, OAuthTool,
    ProviderError, Result, StreamEvent, Usage,
};
use bootstrap::BootError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::Duration;

/// The one model a Muse account serves.
pub const MODEL_ID: &str = "muse-spark";
/// What a logged-in session needs; `hatch_gw` / `hatch_vml` are optional and
/// minted later (muse-bridge, verified live by its author).
pub const REQUIRED_COOKIES: [&str; 2] = ["hatch_sess", "hatch_native_auth_device"];
/// Muse answers through the prompt only: no native tool calling, no vision
/// upload in this transport. Hosts that track capabilities read these.
pub const NATIVE_TOOLS: bool = false;
pub const USAGE_IS_ESTIMATED: bool = true;

/// What the vault holds for a Muse account.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuseSecret {
    pub cookies: BTreeMap<String, String>,
    /// The login browser's identity: the session is bound to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sec_ch_ua: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notary_token: Option<String>,
    /// Unix seconds; 0 = no tokens yet.
    #[serde(default)]
    pub tokens_expire_at: i64,
    /// `browser` once direct calls were refused: try the browser first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(default)]
    pub updated_at: i64,
}

/// Hand-written: a derived `Debug` would print cookies into any `{:?}`.
impl std::fmt::Debug for MuseSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuseSecret")
            .field("cookies", &self.cookies.keys().collect::<Vec<_>>())
            .field("user_agent", &self.user_agent)
            .field("vm_id", &self.vm_id)
            .field("auth_token", &self.auth_token.as_ref().map(|_| "***"))
            .field("notary_token", &self.notary_token.as_ref().map(|_| "***"))
            .field("tokens_expire_at", &self.tokens_expire_at)
            .field("via", &self.via)
            .finish()
    }
}

/// Muse tokens are re-minted this long before they expire.
const TOKEN_SKEW: i64 = 300;
/// When the auth token is not a JWT: Hatch's live "a few hours".
const TOKEN_LIFETIME: i64 = 3600;

impl MuseSecret {
    pub fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn missing_cookies(&self) -> Vec<&'static str> {
        REQUIRED_COOKIES
            .iter()
            .copied()
            .filter(|c| self.cookies.get(*c).is_none_or(|v| v.is_empty()))
            .collect()
    }

    pub fn tokens_fresh(&self, now: i64) -> bool {
        self.vm_id.is_some()
            && self.auth_token.is_some()
            && self.notary_token.is_some()
            && self.tokens_expire_at - now > TOKEN_SKEW
    }

    /// A stable, non-secret id for caches: the VM, else a hash of the device
    /// cookie.
    pub fn key(&self) -> String {
        if let Some(vm) = &self.vm_id {
            return format!("vm-{vm}");
        }
        let device = self
            .cookies
            .get("hatch_native_auth_device")
            .or_else(|| self.cookies.get("hatch_sess"))
            .map(String::as_str)
            .unwrap_or("");
        format!("dev-{}", &crate::sha256_hex(device.as_bytes())[..16])
    }

    fn set_tokens(&mut self, t: bootstrap::Tokens, now: i64) {
        let exp = bootstrap::jwt_exp(&t.auth_token)
            .filter(|e| *e > now)
            .unwrap_or(now + TOKEN_LIFETIME);
        self.vm_id = Some(t.vm_id);
        self.gateway_url = Some(t.gateway_url);
        self.auth_token = Some(t.auth_token);
        self.notary_token = Some(t.notary_token);
        self.tokens_expire_at = exp;
        self.updated_at = now;
        remember(self);
    }

    pub fn to_credential(&self) -> OAuthCredential {
        OAuthCredential {
            access_token: serde_json::to_string(self).unwrap_or_default(),
            refresh_token: None,
            expires_at: self.tokens_expire_at,
            account_id: self.vm_id.clone(),
            tool: OAuthTool::Muse,
            imported: Some(false),
        }
    }

    pub fn from_credential(cred: &OAuthCredential) -> std::result::Result<Self, String> {
        let s: Self = serde_json::from_str(&cred.access_token)
            .map_err(|_| "credencial Muse ilegível no cofre; entre de novo".to_string())?;
        remember(&s);
        Ok(s)
    }

    /// Every value that must never reach a transcript, log or error.
    pub fn sensitive_values(&self) -> Vec<String> {
        let mut v: Vec<String> = self.cookies.values().cloned().collect();
        v.extend(self.auth_token.clone());
        v.extend(self.notary_token.clone());
        v.retain(|s| s.len() >= 6);
        v
    }
}

/// Values to mask for a stored credential (empty for other tools). Hosts
/// register them in their own secret registry when they load the vault.
pub fn secret_values(cred: &OAuthCredential) -> Vec<String> {
    if cred.tool != OAuthTool::Muse {
        return Vec::new();
    }
    MuseSecret::from_credential(cred)
        .map(|s| s.sensitive_values())
        .unwrap_or_default()
}

// --- masking -----------------------------------------------------------------------

static KNOWN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Registers a secret's values for [`redact`].
pub fn remember(secret: &MuseSecret) {
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    for v in secret.sensitive_values() {
        if !known.contains(&v) {
            known.push(v);
        }
    }
    // longest first, so a value never leaves a tail of a longer one
    known.sort_by_key(|v| std::cmp::Reverse(v.len()));
}

/// Masks every registered cookie/token value, plus anything shaped like a
/// muse cookie pair (`hatch_*=…`), a token query parameter, or a `Cookie:`
/// header, in `text`.
pub fn redact(text: &str) -> String {
    let mut out = text.to_string();
    for v in KNOWN.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        if out.contains(v.as_str()) {
            out = out.replace(v.as_str(), "***");
        }
    }
    mask_cookie_headers(&mut out);
    mask_pairs(&mut out);
    out
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `name=value` where the name is a muse cookie or a token parameter.
fn mask_pairs(out: &mut String) {
    let mut i = 0;
    while i < out.len() {
        let rest = &out[i..];
        let at_word_start = out[..i].chars().next_back().is_none_or(|c| !is_word(c));
        let sensitive = rest.starts_with("hatch_")
            || rest.starts_with("auth_token=")
            || rest.starts_with("notary_token=");
        if at_word_start && sensitive {
            let name_len = rest.find(|c: char| !is_word(c)).unwrap_or(rest.len());
            if rest[name_len..].starts_with('=') {
                let start = i + name_len + 1;
                let end = out[start..]
                    .find([';', '&', '"', '\'', ' ', '\n', '\r', ','])
                    .map_or(out.len(), |e| start + e);
                if end > start && &out[start..end] != "***" {
                    out.replace_range(start..end, "***");
                }
                // past the mask; an empty value leaves `start` on whatever
                // character follows, which may be wider than one byte
                i = if end > start { start + 3 } else { start };
                continue;
            }
            i += name_len.max(1);
            continue;
        }
        i += rest.chars().next().map_or(1, char::len_utf8);
    }
}

/// The value of any `Cookie:` / `Set-Cookie:` header, to the end of its line.
fn mask_cookie_headers(out: &mut String) {
    let mut from = 0;
    loop {
        let lower = out.to_ascii_lowercase();
        let Some(i) = lower[from..].find("cookie:") else {
            return;
        };
        let start = from + i + "cookie:".len();
        let end = out[start..]
            .find(['\n', '\r', '"'])
            .map_or(out.len(), |e| start + e);
        let value = out[start..end].trim();
        if value != "***" && !value.is_empty() {
            out.replace_range(start..end, " ***");
            from = start + 4;
        } else {
            // nothing replaced: resume where the value ended, a char boundary
            from = end;
        }
    }
}

// --- paths and ids -------------------------------------------------------------------

/// A map every Zerith process on this machine shares (the CLI and the
/// desktop at once): merges in what another process wrote since we loaded,
/// `newer(theirs, ours)` deciding which copy of a key wins.
pub(crate) fn merge_shared_map<V: serde::de::DeserializeOwned>(
    path: &Path,
    map: &mut HashMap<String, V>,
    newer: impl Fn(&V, &V) -> bool,
) {
    let Some(on_disk) = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<HashMap<String, V>>(&s).ok())
    else {
        return;
    };
    for (k, theirs) in on_disk {
        match map.get(&k) {
            Some(ours) if !newer(&theirs, ours) => {}
            _ => {
                map.insert(k, theirs);
            }
        }
    }
}

/// Replaces a shared map's file by a rename, so a reader in another process
/// never sees half of it.
pub(crate) fn write_shared_map<V: serde::Serialize>(path: &Path, map: &HashMap<String, V>) {
    let Ok(text) = serde_json::to_string(map) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        hex(&noise::random::<4>())
    ));
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

static STATE_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Where the side-chat map and the quota cache live (no secrets): the
/// host's data folder when it set one, else Zerith's default (`ZERITH_HOME`,
/// then the OS convention, as `zerith_core::paths` resolves it).
pub fn state_dir() -> PathBuf {
    if let Some(p) = STATE_DIR.read().unwrap_or_else(|e| e.into_inner()).clone() {
        return p;
    }
    if let Some(home) = std::env::var_os("ZERITH_HOME") {
        return PathBuf::from(home);
    }
    let home = || {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    };
    if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Zerith")
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support/Zerith")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".local/share"))
            .join("zerith")
    }
}

pub fn set_state_dir(dir: Option<PathBuf>) {
    *STATE_DIR.write().unwrap_or_else(|e| e.into_inner()) = dir;
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn uuid_v4() -> String {
    let mut b = noise::random::<16>();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex(&b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

fn now_secs() -> i64 {
    crate::oauth::now_secs()
}

// --- pasted login ------------------------------------------------------------------

/// The pasted fallback for login: a `Cookie:` header (or just its value), a
/// DevTools/extension cookie export (JSON array), a Playwright
/// `storage_state.json`, or a `{name: value}` object. A `User-Agent: …` line
/// may come with it; without one, a current Chrome UA is assumed.
pub fn parse_pasted(raw: &str) -> std::result::Result<MuseSecret, String> {
    let mut secret = MuseSecret::default();
    let text = raw.trim();
    let take_cookie = |secret: &mut MuseSecret, name: &str, value: &str, domain: Option<&str>| {
        let domain_ok = domain.is_none_or(|d| {
            let d = d.trim_start_matches('.');
            d == "muse.ai" || d.ends_with(".muse.ai")
        });
        if domain_ok && !name.trim().is_empty() && !value.trim().is_empty() {
            secret
                .cookies
                .insert(name.trim().to_string(), value.trim().to_string());
        }
    };
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
        let list = v
            .get("cookies")
            .and_then(|c| c.as_array())
            .or_else(|| v.as_array());
        if let Some(list) = list {
            for c in list {
                if let (Some(n), Some(val)) = (c["name"].as_str(), c["value"].as_str()) {
                    take_cookie(&mut secret, n, val, c["domain"].as_str());
                }
            }
        } else if let Some(obj) = v.as_object() {
            for (k, val) in obj {
                if k.eq_ignore_ascii_case("user-agent") || k == "userAgent" {
                    secret.user_agent = val.as_str().map(str::to_string);
                } else if let Some(s) = val.as_str() {
                    take_cookie(&mut secret, k, s, None);
                }
            }
        }
    } else {
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let lower = line.to_ascii_lowercase();
            if let Some(ua) = lower.strip_prefix("user-agent:") {
                let start = line.len() - ua.len();
                secret.user_agent = Some(line[start..].trim().to_string());
                continue;
            }
            let value = if lower.starts_with("cookie:") {
                &line["cookie:".len()..]
            } else {
                line
            };
            for pair in value.split(';') {
                if let Some((k, v)) = pair.split_once('=') {
                    take_cookie(&mut secret, k, v.trim().trim_matches('"'), None);
                }
            }
        }
    }
    remember(&secret);
    let missing = secret.missing_cookies();
    if !missing.is_empty() {
        return Err(format!(
            "faltam os cookies {} do muse.ai (copie o cabeçalho Cookie de uma requisição a muse.ai, com os HttpOnly)",
            missing.join(", ")
        ));
    }
    if secret.user_agent.as_deref().is_none_or(str::is_empty) {
        secret.user_agent = Some(bootstrap::default_user_agent().to_string());
    }
    secret.updated_at = now_secs();
    Ok(secret)
}

// --- tokens -----------------------------------------------------------------------

fn boot_to_provider(e: BootError) -> ProviderError {
    match e {
        BootError::LoginLost(m) => ProviderError::Http {
            status: 401,
            body: format!("muse: login expirou ({m}); entre de novo em Contas"),
        },
        BootError::Refused { status, body } => ProviderError::Http {
            status,
            body: format!("muse: {body}"),
        },
        BootError::Transport(m) => ProviderError::Transport(format!("muse: {m}")),
        BootError::Malformed(m) => ProviderError::Malformed(format!("muse: {m}")),
    }
}

/// Mints fresh Noise tokens: direct first, the browser when muse.ai refuses
/// the direct calls (or first, when that already happened before).
pub fn refresh_tokens(
    secret: &mut MuseSecret,
    timeout: Duration,
) -> std::result::Result<(), BootError> {
    let prefer_browser = secret.via.as_deref() == Some("browser");
    let direct = |s: &mut MuseSecret| bootstrap::bootstrap_direct(s, timeout);
    let first = if prefer_browser {
        cdp::bootstrap_in_browser(secret)
    } else {
        direct(secret)
    };
    let tokens = match first {
        Ok(t) => t,
        Err(BootError::Refused { .. }) if !prefer_browser => {
            let t = cdp::bootstrap_in_browser(secret)?;
            secret.via = Some("browser".into());
            t
        }
        // no browser here (or it failed): the direct route may still work
        Err(BootError::Transport(_)) if prefer_browser => direct(secret)?,
        Err(e) => return Err(e),
    };
    secret.set_tokens(tokens, now_secs());
    Ok(())
}

/// The runtime renews through this (`oauth::refresh`): new tokens, rotated
/// cookies.
pub fn renew(cred: &OAuthCredential) -> std::result::Result<OAuthCredential, OAuthError> {
    let mut secret = MuseSecret::from_credential(cred).map_err(OAuthError::Parse)?;
    let before = secret.cookies.clone();
    let renewed = refresh_tokens(&mut secret, Duration::from_secs(30));
    if renewed.is_err() && secret.cookies != before {
        // rotated before the failure: this process keeps the live copy
        secret.updated_at = now_secs();
        remember(&secret);
        cache_session(&secret);
    }
    renewed.map_err(|e| match e {
        BootError::LoginLost(_) => OAuthError::LoginLost,
        BootError::Refused { status, body } => OAuthError::Http(status, body),
        BootError::Transport(m) => OAuthError::Io(m),
        BootError::Malformed(m) => OAuthError::Parse(m),
    })?;
    cache_session(&secret);
    Ok(secret.to_credential())
}

/// Logs in through a visible browser window and validates the session.
pub fn login_with_browser(
    on_status: &dyn Fn(&str),
) -> std::result::Result<OAuthCredential, String> {
    let mut secret = cdp::login(Duration::from_secs(600), on_status)?;
    secret.updated_at = now_secs();
    on_status("Login capturado; conferindo a sessão no muse.ai…");
    refresh_tokens(&mut secret, Duration::from_secs(30)).map_err(|e| e.to_string())?;
    Ok(secret.to_credential())
}

/// The pasted fallback: parses and validates (one bootstrap).
pub fn import_pasted(raw: &str) -> std::result::Result<OAuthCredential, String> {
    let mut secret = parse_pasted(raw)?;
    refresh_tokens(&mut secret, Duration::from_secs(30)).map_err(|e| e.to_string())?;
    Ok(secret.to_credential())
}

// --- process-wide session cache and persistence --------------------------------------

static SESSIONS: Mutex<Option<HashMap<String, MuseSecret>>> = Mutex::new(None);

type PersistHook = Box<dyn Fn(&str, &OAuthCredential) + Send + Sync>;
static PERSIST: OnceLock<PersistHook> = OnceLock::new();

/// The host saves credentials that the provider renewed mid-request (new
/// tokens, rotated cookies) back to its vault. Set once per process.
pub fn set_persist_hook(f: impl Fn(&str, &OAuthCredential) + Send + Sync + 'static) {
    let _ = PERSIST.set(Box::new(f));
}

fn cache_session(secret: &MuseSecret) {
    let mut g = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    map.insert(secret.key(), secret.clone());
    // a credential saved before its first bootstrap has no VM yet: same
    // account, keyed by its device cookie
    let mut no_vm = secret.clone();
    no_vm.vm_id = None;
    map.insert(no_vm.key(), secret.clone());
}

/// The newest copy this process has of the same account.
fn newest(secret: MuseSecret) -> MuseSecret {
    let g = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_ref().and_then(|m| m.get(&secret.key())) {
        Some(c) if c.updated_at > secret.updated_at => c.clone(),
        _ => secret,
    }
}

fn persist(account: Option<&str>, secret: &MuseSecret) {
    cache_session(secret);
    if let (Some(acc), Some(hook)) = (account, PERSIST.get()) {
        hook(acc, &secret.to_credential());
    }
}

// --- the transport ---------------------------------------------------------------

type Conn = hatch::HatchConn<ws::TlsStream>;

fn connect(secret: &MuseSecret, timeout: Duration) -> Result<Conn> {
    let (Some(vm), Some(auth), Some(notary)) = (
        secret.vm_id.as_deref(),
        secret.auth_token.as_deref(),
        secret.notary_token.as_deref(),
    ) else {
        return Err(ProviderError::Malformed("muse: sessão sem tokens".into()));
    };
    let tls = ws::tls_connect(hatch::LB_HOST, 443, timeout)
        .map_err(|e| ProviderError::Transport(redact(&format!("muse: {e}"))))?;
    let path = hatch::noise_path(vm, auth, notary, &uuid_v4());
    let mut headers = bootstrap::browser_headers(secret);
    headers.push(("Cache-Control", "no-cache".into()));
    headers.push(("Pragma", "no-cache".into()));
    headers.push(("Accept-Language", "en-US,en;q=0.9".into()));
    let socket = ws::WebSocket::connect(tls, hatch::LB_HOST, &path, &headers, timeout)
        .map_err(hatch::ws_error)?;
    hatch::HatchConn::handshake(socket, timeout)
}

/// An open Noise connection, minting tokens when they are missing or stale,
/// and once more when the WebSocket refuses the ones we had.
fn open(secret: &mut MuseSecret, account: Option<&str>, timeout: Duration) -> Result<Conn> {
    for attempt in 0..2 {
        if attempt == 1 || !secret.tokens_fresh(now_secs()) {
            let before = secret.cookies.clone();
            let renewed = refresh_tokens(secret, timeout);
            // `/api/session` rotates the cookies first: keep them even when a
            // later step failed, or the vault holds values muse.ai retired
            if renewed.is_err() && secret.cookies != before {
                secret.updated_at = now_secs();
                remember(secret);
            }
            if renewed.is_ok() || secret.cookies != before {
                persist(account, secret);
            }
            renewed.map_err(boot_to_provider)?;
        }
        match connect(secret, timeout) {
            Ok(c) => return Ok(c),
            Err(ProviderError::Http {
                status: 401 | 403, ..
            }) if attempt == 0 => continue,
            Err(e) => return Err(e),
        }
    }
    Err(ProviderError::Transport("muse: conexão recusada".into()))
}

fn timezone() -> String {
    std::env::var("TZ")
        .ok()
        .filter(|t| t.contains('/') || t == "UTC")
        .unwrap_or_else(|| "UTC".into())
}

/// Marks the cached usage as exhausted after Muse said so mid-chat.
fn note_exhausted(key: &str) -> u64 {
    let now = now_secs();
    let mut usage = quota::cached(key).map(|c| c.usage).unwrap_or_default();
    usage.found = true;
    usage.weekly_used_pct = Some(100.0);
    if usage.extra_used_pct.is_some() {
        usage.extra_used_pct = Some(100.0);
    }
    quota::store(key, &usage, now);
    usage.retry_after_ms(now)
}

pub(crate) fn stream(
    client: &Client,
    req: &ChatRequest,
    cancel: &Cancel,
    on_event: &mut impl FnMut(StreamEvent),
) -> Result<()> {
    let cfg = client.config();
    let cred = cfg
        .oauth
        .as_ref()
        .filter(|c| c.tool == OAuthTool::Muse)
        .ok_or(ProviderError::NoKey)?;
    let mut secret = newest(MuseSecret::from_credential(cred).map_err(ProviderError::Malformed)?);
    let key = secret.key();
    if let Some(until) = exhausted_until_key(&key) {
        return Err(ProviderError::RateLimited {
            retry_after_ms: Some(((until - now_secs()).max(1) as u64) * 1000),
            body: "muse: limite semanal do plano esgotado".into(),
        });
    }
    let timeout = Duration::from_millis(cfg.timeout_ms.clamp(10_000, 120_000));
    let mut conn = open(&mut secret, cfg.account_id.as_deref(), timeout)?;
    // the first bootstrap gives the account its VM, and its key with it
    let key = secret.key();

    let thread_key = chat::thread_key(&key, crate::bili::conversation_id().as_deref(), req);
    let prev = chat::load_thread(&thread_key);
    let plan = chat::plan(req, prev.as_ref());
    let offered = chat::offered(req).to_vec();
    let tz = timezone();
    let mut gate = tools::Gate::new();
    let mut visible = String::new();
    let limits = chat::Limits {
        idle: Duration::from_millis(cfg.timeout_ms.max(60_000)),
        ..Default::default()
    };
    let result = {
        let mut on_text = |t: &str| {
            let out = if offered.is_empty() {
                t.to_string()
            } else {
                gate.feed(t, &offered)
            };
            if !out.is_empty() {
                visible.push_str(&out);
                on_event(StreamEvent::Delta(out));
            }
        };
        chat::converse(
            &mut conn,
            &chat::Turn {
                message: &plan.text,
                session_id: &plan.after.session_id,
                node_id: &plan.after.node_id,
                timezone: &tz,
            },
            cancel,
            &limits,
            &mut on_text,
        )
    };
    conn.close();
    match result {
        Ok(_) => {}
        Err(ProviderError::RateLimited { body, .. }) => {
            return Err(ProviderError::RateLimited {
                retry_after_ms: Some(note_exhausted(&key)),
                body,
            });
        }
        Err(e) => return Err(e),
    }
    chat::save_thread(&thread_key, plan.after.clone());
    let (rest, calls) = if offered.is_empty() {
        (String::new(), Vec::new())
    } else {
        gate.finish(&offered)
    };
    if !rest.is_empty() {
        visible.push_str(&rest);
        on_event(StreamEvent::Delta(rest));
    }
    let prompt = crate::estimate_tokens(&req.messages) as u64;
    let completion =
        crate::estimate_tokens(&[ChatMessage::assistant(visible, calls.clone())]) as u64;
    let usage = Usage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
        estimated: true,
        ..Default::default()
    };
    let stop = if calls.is_empty() {
        "stop"
    } else {
        "tool_calls"
    };
    if !calls.is_empty() {
        on_event(StreamEvent::ToolCalls(calls));
    }
    on_event(StreamEvent::Done {
        usage: Some(usage),
        stop_reason: Some(stop.into()),
    });
    Ok(())
}

pub(crate) fn complete(client: &Client, req: &ChatRequest, cancel: &Cancel) -> Result<Completion> {
    let mut out = Completion {
        text: String::new(),
        reasoning: None,
        usage: None,
        finish_reason: None,
        tool_calls: Vec::new(),
        thinking_blocks: Vec::new(),
    };
    stream(client, req, cancel, &mut |ev| match ev {
        StreamEvent::Delta(t) => out.text.push_str(&t),
        StreamEvent::ToolCalls(c) => out.tool_calls = c,
        StreamEvent::Done { usage, stop_reason } => {
            out.usage = usage;
            out.finish_reason = stop_reason;
        }
        _ => {}
    })?;
    Ok(out)
}

// --- quota -------------------------------------------------------------------------

/// Plan usage for the Cotas screen and `zerith quota`: cached for
/// [`quota::CACHE_TTL_SECS`], since a read opens a browser.
pub fn fetch_quota(cred: &OAuthCredential, force: bool) -> std::result::Result<Quota, OAuthError> {
    let mut secret = newest(MuseSecret::from_credential(cred).map_err(OAuthError::Parse)?);
    let key = secret.key();
    let now = now_secs();
    if !force {
        if let Some(c) = quota::cached(&key) {
            if now - c.fetched_at < quota::CACHE_TTL_SECS {
                return Ok(c.usage.to_quota(now));
            }
        }
    }
    let read = cdp::read_usage_text(&mut secret);
    // cookies the visit rotated: hosts pick them up via `newer_credential`
    cache_session(&secret);
    let text = read.map_err(|e| OAuthError::Io(redact(&e)))?;
    let usage = quota::parse_usage(&text);
    quota::store(&key, &usage, now);
    Ok(usage.to_quota(now))
}

/// The newest copy of this account the process holds, when it is newer than
/// `cred` (cookies muse.ai rotated, fresh tokens): hosts that read the quota
/// outside a turn save it back to the vault with this.
pub fn newer_credential(cred: &OAuthCredential) -> Option<OAuthCredential> {
    let old = MuseSecret::from_credential(cred).ok()?;
    let new = newest(old.clone());
    (new.updated_at > old.updated_at && new != old).then(|| new.to_credential())
}

/// The cached usage only (no browser): for list views that must stay fast.
pub fn cached_quota(cred: &OAuthCredential) -> Option<(Quota, i64)> {
    let secret = newest(MuseSecret::from_credential(cred).ok()?);
    let c = quota::cached(&secret.key())?;
    Some((c.usage.to_quota(now_secs()), c.fetched_at))
}

/// Until when (unix seconds) the account has no plan left, from the cached
/// read: the weekly reset when the dialog gave one, else an hour. `None`
/// while there is room (extra tokens count) or nothing was read. Hosts put
/// the account on cooldown until then.
pub fn exhausted_until(cred: &OAuthCredential) -> Option<i64> {
    let secret = newest(MuseSecret::from_credential(cred).ok()?);
    exhausted_until_key(&secret.key())
}

fn exhausted_until_key(key: &str) -> Option<i64> {
    let c = quota::cached(key)?;
    let until = c.fetched_at + (c.usage.retry_after_ms(c.fetched_at) / 1000) as i64;
    (c.usage.exhausted() && until > now_secs()).then_some(until)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "Cookie: hatch_sess=SESS-abcdef123456; hatch_native_auth_device=DEV-998877665544; hatch_gw=GW-001122334455; _ga=GA1.2.3";

    #[test]
    fn a_pasted_cookie_header_becomes_a_secret() {
        let s = parse_pasted(&format!(
            "{HEADER}\nUser-Agent: Mozilla/5.0 Test Chrome/142.0.0.0"
        ))
        .unwrap();
        assert_eq!(s.cookies["hatch_sess"], "SESS-abcdef123456");
        assert_eq!(s.cookies["hatch_native_auth_device"], "DEV-998877665544");
        assert_eq!(
            s.user_agent.as_deref(),
            Some("Mozilla/5.0 Test Chrome/142.0.0.0")
        );
        assert!(s.cookie_header().contains("hatch_gw=GW-001122334455"));
        // bare value, no UA: a default Chrome UA
        let bare =
            parse_pasted("hatch_sess=a1b2c3d4e5; hatch_native_auth_device=f6g7h8i9j0").unwrap();
        assert!(bare.user_agent.unwrap().contains("Chrome/"));
        // a DevTools export, with a foreign cookie that must be dropped
        let json = r#"[{"name":"hatch_sess","value":"x1x2x3x4x5","domain":".muse.ai"},
                       {"name":"hatch_native_auth_device","value":"y1y2y3y4y5","domain":"muse.ai"},
                       {"name":"c_user","value":"zzzzzz","domain":".facebook.com"}]"#;
        let s = parse_pasted(json).unwrap();
        assert_eq!(s.cookies.len(), 2);
        // storage_state shape
        let state = format!(r#"{{"cookies": {json}, "origins": []}}"#);
        assert_eq!(parse_pasted(&state).unwrap().cookies.len(), 2);
        // missing the device cookie
        let err = parse_pasted("hatch_sess=only-this-one").unwrap_err();
        assert!(err.contains("hatch_native_auth_device"));
    }

    #[test]
    fn masking_never_panics_on_empty_values_beside_accents() {
        for text in [
            "hatch_x=; é depois",
            "hatch_x=",
            "auth_token=&ção",
            "cookie:\"ção\"",
            "Cookie:\nSet-Cookie: hatch_sess=abc; ç",
            "erro: cookie: *** é",
            "çcookie:ç hatch_a=ã;hatch_b=;é",
        ] {
            let out = redact(text);
            assert!(!out.contains("abc"), "{out}");
        }
        assert_eq!(redact("hatch_x=; é depois"), "hatch_x=; é depois");
    }

    #[test]
    fn cookies_and_tokens_are_masked_everywhere() {
        let mut s = parse_pasted(HEADER).unwrap();
        s.auth_token = Some("eyJhbGciOiJFZERTQSJ9.payload.signature".into());
        s.notary_token = Some("endorsement.v1.NOTARY-SECRET-42".into());
        remember(&s);
        let leaked = format!(
            "GET /v1/noise?vm_id=v&auth_token={}&notary_token={} failed; cookie was hatch_sess={}; also {}",
            s.auth_token.as_deref().unwrap(),
            s.notary_token.as_deref().unwrap(),
            s.cookies["hatch_sess"],
            s.cookies["hatch_native_auth_device"],
        );
        let masked = redact(&leaked);
        for v in s.sensitive_values() {
            assert!(!masked.contains(&v), "vazou {v} em {masked}");
        }
        assert!(masked.contains("vm_id=v"), "{masked}");
        // shape-based: a cookie pair never seen before
        let fresh = redact("Set-Cookie: hatch_vml=NEWVALUE-never-registered; Path=/");
        assert!(!fresh.contains("NEWVALUE"), "{fresh}");
        let header = redact("headers: Cookie: a=b; c=d\nnext line");
        assert!(
            !header.contains("a=b") && header.contains("next line"),
            "{header}"
        );
        // Debug and the credential's Debug never print values
        let dbg = format!("{s:?} {:?}", s.to_credential());
        assert!(
            !dbg.contains("SESS-abcdef123456") && !dbg.contains("NOTARY-SECRET-42"),
            "{dbg}"
        );
        // the host registry gets every value
        let values = secret_values(&s.to_credential());
        assert!(values.contains(&"SESS-abcdef123456".to_string()));
        assert!(values.contains(&"endorsement.v1.NOTARY-SECRET-42".to_string()));
    }

    #[test]
    fn the_credential_round_trips_and_expires_with_its_tokens() {
        let mut s = parse_pasted(HEADER).unwrap();
        assert!(!s.tokens_fresh(1000));
        let before = s.key();
        s.set_tokens(
            bootstrap::Tokens {
                vm_id: "0f3a2b1c-aaaa-bbbb-cccc-0123456789ab".into(),
                gateway_url: bootstrap::gateway_for("0f3a2b1c-aaaa-bbbb-cccc-0123456789ab"),
                auth_token: "opaque-token-123".into(),
                notary_token: "notary-456789".into(),
            },
            1000,
        );
        assert!(s.tokens_fresh(1000));
        assert!(!s.tokens_fresh(1000 + TOKEN_LIFETIME - TOKEN_SKEW + 1));
        let cred = s.to_credential();
        assert_eq!(cred.tool, OAuthTool::Muse);
        assert_eq!(cred.expires_at, 1000 + TOKEN_LIFETIME);
        // the provider re-mints them itself on connect: the host never renews
        assert!(!cred.needs_refresh(1000 + TOKEN_LIFETIME + 10));
        assert_eq!(MuseSecret::from_credential(&cred).unwrap(), s);
        assert_ne!(before, s.key());
        assert!(s.key().starts_with("vm-"));
    }

    #[test]
    fn uuids_are_v4() {
        let u = uuid_v4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(u, uuid_v4());
    }
}
