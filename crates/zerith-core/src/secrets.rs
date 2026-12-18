//! API keys in the OS credential store, service name `zerith`.
//!
//! Windows Credential Manager, macOS Keychain, Linux kernel keyutils (the
//! `keyring` crate's native backends). There is no plaintext fallback: when
//! the store is unavailable the caller gets an error saying so, never a key
//! silently written to disk.
//!
//! Servers (systemd, no login session) can opt into [`file::FileStore`]; the
//! choice is made in one place, [`choose_with`], and only when asked for.

use std::collections::HashMap;
use std::fmt;
use std::sync::{OnceLock, RwLock};

pub mod file;
pub use file::FileStore;

pub const SERVICE: &str = "zerith";

/// Env var that overrides every stored key (kept for compatibility).
pub const API_KEY_ENV: &str = "ZERITH_API_KEY";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// The store answered: there is no such entry.
    NotFound(String),
    /// The store could not be used at all.
    Unavailable(String),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretError::NotFound(n) => {
                write!(f, "segredo '{n}' não encontrado no cofre")
            }
            SecretError::Unavailable(why) => write!(
                f,
                "cofre de credenciais indisponível ({why}); \
                 defina {API_KEY_ENV}, habilite o cofre ou, num servidor, {BACKEND_ENV}=file \
                 — nada foi gravado em texto puro"
            ),
        }
    }
}

impl std::error::Error for SecretError {}

/// Where secrets live. The real one is `OsKeyring`; tests inject a map.
pub trait SecretStore {
    fn get(&self, name: &str) -> Result<String, SecretError>;
    fn set(&self, name: &str, value: &str) -> Result<(), SecretError>;
    fn delete(&self, name: &str) -> Result<(), SecretError>;
    /// Names only, never values. The OS vaults cannot enumerate one service.
    fn list(&self) -> Result<Vec<String>, SecretError> {
        Err(SecretError::Unavailable(
            "o cofre do sistema não lista nomes".into(),
        ))
    }
}

pub struct OsKeyring;

impl OsKeyring {
    fn entry(name: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(SERVICE, name).map_err(|e| map_err(name, e))
    }
}

fn map_err(name: &str, e: keyring::Error) -> SecretError {
    match e {
        keyring::Error::NoEntry => SecretError::NotFound(name.to_string()),
        other => SecretError::Unavailable(other.to_string()),
    }
}

/// In-memory cache for [`OsKeyring`] reads (`None` caches `NotFound`; transient
/// `Unavailable` errors are never cached). Kept coherent on `set`/`delete`.
static SECRET_CACHE: OnceLock<RwLock<HashMap<String, Option<String>>>> = OnceLock::new();

fn secret_cache() -> &'static RwLock<HashMap<String, Option<String>>> {
    SECRET_CACHE.get_or_init(Default::default)
}

/// Clears the process-wide in-memory secret cache.
pub fn clear_secret_cache() {
    if let Ok(mut guard) = secret_cache().write() {
        guard.clear();
    }
}

/// Wraps any [`SecretStore`] with a read-through/write-through in-memory cache.
/// `Unavailable` errors are never cached so a transient OS lock can recover.
pub struct CachedSecretStore<S> {
    inner: S,
    cache: RwLock<HashMap<String, Option<String>>>,
}

impl<S> CachedSecretStore<S> {
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            cache: RwLock::new(HashMap::new()),
        }
    }
}

impl<S: SecretStore> SecretStore for CachedSecretStore<S> {
    fn get(&self, name: &str) -> Result<String, SecretError> {
        if let Ok(guard) = self.cache.read() {
            if let Some(hit) = guard.get(name) {
                return hit
                    .clone()
                    .ok_or_else(|| SecretError::NotFound(name.to_string()));
            }
        }
        match self.inner.get(name) {
            Ok(v) => {
                if let Ok(mut guard) = self.cache.write() {
                    guard.insert(name.to_string(), Some(v.clone()));
                }
                Ok(v)
            }
            Err(SecretError::NotFound(n)) => {
                if let Ok(mut guard) = self.cache.write() {
                    guard.insert(name.to_string(), None);
                }
                Err(SecretError::NotFound(n))
            }
            Err(e) => Err(e),
        }
    }

    fn set(&self, name: &str, value: &str) -> Result<(), SecretError> {
        self.inner.set(name, value)?;
        if let Ok(mut guard) = self.cache.write() {
            guard.insert(name.to_string(), Some(value.to_string()));
        }
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), SecretError> {
        let res = self.inner.delete(name);
        if matches!(res, Ok(()) | Err(SecretError::NotFound(_))) {
            if let Ok(mut guard) = self.cache.write() {
                guard.insert(name.to_string(), None);
            }
        }
        res
    }
}

impl SecretStore for OsKeyring {
    fn get(&self, name: &str) -> Result<String, SecretError> {
        // Only values are served from the cache. A miss is asked again: the
        // desktop app and a `zerith` CLI are separate processes, and a
        // password saved in one stayed "not found" in the other until restart.
        if let Ok(guard) = secret_cache().read() {
            if let Some(Some(hit)) = guard.get(name) {
                return Ok(hit.clone());
            }
        }
        match Self::entry(name)?
            .get_password()
            .map_err(|e| map_err(name, e))
        {
            Ok(v) => {
                if let Ok(mut guard) = secret_cache().write() {
                    guard.insert(name.to_string(), Some(v.clone()));
                }
                Ok(v)
            }
            Err(SecretError::NotFound(n)) => {
                if let Ok(mut guard) = secret_cache().write() {
                    guard.insert(name.to_string(), None);
                }
                Err(SecretError::NotFound(n))
            }
            Err(e) => Err(e),
        }
    }
    fn set(&self, name: &str, value: &str) -> Result<(), SecretError> {
        Self::entry(name)?
            .set_password(value)
            .map_err(|e| map_err(name, e))?;
        if let Ok(mut guard) = secret_cache().write() {
            guard.insert(name.to_string(), Some(value.to_string()));
        }
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<(), SecretError> {
        let res = Self::entry(name)?
            .delete_credential()
            .map_err(|e| map_err(name, e));
        if matches!(res, Ok(()) | Err(SecretError::NotFound(_))) {
            if let Ok(mut guard) = secret_cache().write() {
                guard.insert(name.to_string(), None);
            }
        }
        res
    }
}

/// `os` (default) or `file`; wins over `secrets.backend` in `settings.toml`.
pub const BACKEND_ENV: &str = "ZERITH_SECRETS_BACKEND";
/// Set by systemd for a unit with `LoadCredential*=`.
pub const CREDENTIALS_ENV: &str = "CREDENTIALS_DIRECTORY";

/// Which store the process uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    Os,
    File(FileStore),
    /// A backend name nobody knows: every call fails, nothing falls back.
    Invalid(String),
}

/// The backend and why it was picked (`zerith secret backend`, doctor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub backend: Backend,
    pub reason: String,
}

impl Backend {
    pub fn label(&self) -> &'static str {
        match self {
            Backend::Os => "os",
            Backend::File(_) => "file",
            Backend::Invalid(_) => "inválido",
        }
    }

    fn inner(&self) -> Result<&dyn SecretStore, SecretError> {
        match self {
            Backend::Os => Ok(&OsKeyring),
            Backend::File(f) => Ok(f),
            Backend::Invalid(why) => Err(SecretError::Unavailable(why.clone())),
        }
    }
}

impl SecretStore for Backend {
    fn get(&self, name: &str) -> Result<String, SecretError> {
        self.inner()?.get(name)
    }
    fn set(&self, name: &str, value: &str) -> Result<(), SecretError> {
        self.inner()?.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), SecretError> {
        self.inner()?.delete(name)
    }
    fn list(&self) -> Result<Vec<String>, SecretError> {
        self.inner()?.list()
    }
}

/// The one place the backend is decided. Explicit beats automatic: env
/// `ZERITH_SECRETS_BACKEND`, then `secrets.backend` (user layer), then
/// `$CREDENTIALS_DIRECTORY` only where `auto_ok` (Linux/BSD: Windows and macOS
/// have a vault that works for services). Nothing asked: the OS vault, never
/// a file.
pub fn choose_with(
    env: impl Fn(&str) -> Option<String>,
    setting: Option<&str>,
    root: &std::path::Path,
    auto_ok: bool,
) -> Choice {
    let nonempty = |v: Option<String>| v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let creds = nonempty(env(CREDENTIALS_ENV)).map(std::path::PathBuf::from);
    let file = || Backend::File(FileStore::new(root.join("secrets"), creds.clone()));
    let pick = |raw: &str, from: &str| match raw.to_ascii_lowercase().as_str() {
        "file" => Choice {
            backend: file(),
            reason: format!("{from} = file"),
        },
        "os" => Choice {
            backend: Backend::Os,
            reason: format!("{from} = os"),
        },
        other => Choice {
            backend: Backend::Invalid(format!(
                "{from} = '{other}' não é um backend de segredos (use os ou file)"
            )),
            reason: format!("{from} = '{other}'"),
        },
    };
    if let Some(v) = nonempty(env(BACKEND_ENV)) {
        return pick(&v, BACKEND_ENV);
    }
    if let Some(v) = setting.map(str::trim).filter(|v| !v.is_empty()) {
        return pick(v, "secrets.backend");
    }
    match &creds {
        Some(_) if auto_ok => Choice {
            backend: file(),
            reason: format!("{CREDENTIALS_ENV} definido (serviço systemd)"),
        },
        Some(_) => Choice {
            backend: Backend::Os,
            reason: format!(
                "padrão; {CREDENTIALS_ENV} ignorado neste SO (peça {BACKEND_ENV}=file)"
            ),
        },
        None => Choice {
            backend: Backend::Os,
            reason: "padrão (cofre do sistema)".into(),
        },
    }
}

/// [`choose_with`] for this process: real env, the user's `settings.toml`.
pub fn choose(paths: &crate::Paths) -> Choice {
    let loaded = crate::Settings::load(paths, None);
    choose_with(
        |k| std::env::var(k).ok(),
        loaded.settings.secrets.backend.as_deref(),
        paths.root(),
        cfg!(all(unix, not(target_os = "macos"))),
    )
}

/// The process-wide choice, decided once.
pub fn active() -> &'static Choice {
    static ACTIVE: OnceLock<Choice> = OnceLock::new();
    ACTIVE.get_or_init(|| choose(&crate::Paths::resolve()))
}

/// The configured store (see [`active`]): use it wherever `OsKeyring` was the
/// default, so a server on the file backend reads the same place everywhere.
pub struct Configured;

impl SecretStore for Configured {
    fn get(&self, name: &str) -> Result<String, SecretError> {
        active().backend.get(name)
    }
    fn set(&self, name: &str, value: &str) -> Result<(), SecretError> {
        active().backend.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), SecretError> {
        active().backend.delete(name)
    }
    fn list(&self) -> Result<Vec<String>, SecretError> {
        active().backend.list()
    }
}

/// Rejects masked/placeholder tokens that sometimes leak back from logs or
/// prompt redaction so they never overwrite a real credential in the vault.
pub fn validate_secret_value(name: &str, value: &str) -> Result<(), SecretError> {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    let blocked = lower.contains("[redacted]")
        || lower.contains(TYPED_LABEL_PREFIX)
        || lower.contains("{{secret:")
        || matches!(lower.as_str(), "****" | "<redacted>" | "[masked]");
    if blocked {
        return Err(SecretError::Unavailable(format!(
            "o valor de '{name}' contém marcador mascarado (`[redacted]`, `[credencial digitada #...]`, `{{secret:...}}` ou `****`), não a senha real; nada foi gravado"
        )));
    }
    Ok(())
}

pub fn set_secret(name: &str, value: &str) -> Result<(), SecretError> {
    // A masked/placeholder marker read back from a log is never a password:
    // storing it would turn every later login into a silent failure.
    validate_secret_value(name, value)?;
    remember_known(value);
    Configured.set(name, value)
}

pub fn get_secret(name: &str) -> Result<String, SecretError> {
    let v = Configured.get(name)?;
    remember_known(&v);
    Ok(v)
}

/// Shortest value masked by exact match: below this a password would also
/// hit ordinary words and numbers in output ("admin", "1234").
const KNOWN_MIN: usize = 6;

fn known() -> &'static RwLock<Vec<String>> {
    static K: OnceLock<RwLock<Vec<String>>> = OnceLock::new();
    K.get_or_init(Default::default)
}

/// A secret value this process has seen (read from or written to the
/// vault, or typed for a device): masked wherever it appears afterwards,
/// whatever it looks like. How CI masks secrets (GitHub `::add-mask::`);
/// the keyword heuristics miss a password that reads like a word.
pub fn remember_known(value: &str) {
    let v = value.trim();
    if v.chars().count() < KNOWN_MIN || v.contains('\n') {
        return;
    }
    let mut k = known().write().unwrap_or_else(|e| e.into_inner());
    if !k.iter().any(|x| x == v) {
        k.push(v.to_string());
        // Longest first: a value that contains another is masked whole.
        k.sort_by_key(|x| std::cmp::Reverse(x.len()));
    }
}

/// Every known secret, longest first.
pub fn known_secrets() -> Vec<String> {
    known().read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// How a password the person typed in the chat reads to the model when
/// Zerith already masks that value (the vault handed it out, or a device
/// login used it): `[credencial digitada #k3f9q]`. The model passes the label on
/// as it is, and Zerith puts the value back only when a device tool runs.
/// With a bare `[redacted]` the model had nothing to pass: adding a device
/// whose password the person had just typed failed every time.
pub const TYPED_LABEL_PREFIX: &str = "[credencial digitada #";

/// Label id → the typed value, for as long as this process runs.
fn typed() -> &'static RwLock<HashMap<String, String>> {
    static T: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();
    T.get_or_init(Default::default)
}

/// The label for `value`: the same one for as long as this process runs.
/// Ids come from a hash keyed at random per process, so after a restart an
/// old label names nothing, never another password.
pub fn typed_label(value: &str) -> String {
    use std::hash::BuildHasher;
    static SEED: OnceLock<std::collections::hash_map::RandomState> = OnceLock::new();
    let seed = SEED.get_or_init(Default::default);
    let mut map = typed().write().unwrap_or_else(|e| e.into_inner());
    if let Some((id, _)) = map.iter().find(|(_, v)| v.as_str() == value) {
        return format!("{TYPED_LABEL_PREFIX}{id}]");
    }
    let mut salt = 0u32;
    loop {
        let id = base36(seed.hash_one((value, salt)), 5);
        if !map.contains_key(&id) {
            map.insert(id.clone(), value.to_string());
            return format!("{TYPED_LABEL_PREFIX}{id}]");
        }
        salt += 1;
    }
}

fn base36(mut n: u64, len: usize) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    (0..len)
        .map(|_| {
            let d = DIGITS[(n % 36) as usize] as char;
            n /= 36;
            d
        })
        .collect()
}

/// Each typed label in `text`, as (label, id), in order.
pub fn typed_labels(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(TYPED_LABEL_PREFIX) {
        let tail = &rest[at + TYPED_LABEL_PREFIX.len()..];
        let id: String = tail
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if !id.is_empty() && tail[id.len()..].starts_with(']') {
            out.push((format!("{TYPED_LABEL_PREFIX}{id}]"), id.clone()));
        }
        rest = &tail[id.len()..];
    }
    out
}

/// `text` is one typed label and nothing else (a `password` argument).
pub fn is_typed_label(text: &str) -> bool {
    let t = text.trim();
    matches!(typed_labels(t).as_slice(), [(label, _)] if label == t)
}

/// `text` with each typed label replaced by its password. `Err` carries the
/// first label this process does not hold (typed before a restart).
pub fn resolve_typed(text: &str) -> Result<String, String> {
    let labels = typed_labels(text);
    if labels.is_empty() {
        return Ok(text.to_string());
    }
    let map = typed().read().unwrap_or_else(|e| e.into_inner());
    let mut out = text.to_string();
    for (label, id) in labels {
        match map.get(&id) {
            Some(v) => out = out.replace(&label, v),
            None => return Err(label),
        }
    }
    Ok(out)
}

pub fn delete_secret(name: &str) -> Result<(), SecretError> {
    Configured.delete(name)
}

pub fn list_secrets() -> Result<Vec<String>, SecretError> {
    Configured.list()
}

/// `<account>.oauth`: the cofre entry that holds an OAuth credential header.
/// Same cofre as the API keys — one place to look, one place to lock.
pub fn oauth_entry(account_id: &str) -> String {
    format!("{account_id}.oauth")
}

/// Windows Credential Manager caps one credential at 2560 chars, and a Codex
/// JWT pair is longer than that. So the JSON is stored in `n` chunks and the
/// `<id>.oauth` entry keeps only the count; a legacy single-JSON entry is still
/// read, so an older install keeps working.
// ponytail: fixed 1024-char chunks (Windows caps one credential at 2560 UTF-16
// bytes = 1280 chars), rewritten whole on every save. Add
// incremental writes only if a save ever gets slow enough to notice.
const OAUTH_CHUNK_CHARS: usize = 1024;

fn chunk_key(entry: &str, gen: u64, i: usize) -> String {
    if gen == 0 {
        format!("{entry}.{i}")
    } else {
        format!("{entry}.g{gen}.{i}")
    }
}

/// A Muse credential is a cookie jar plus session tokens: each value is a
/// secret on its own, so each one joins the exact-match mask. Empty for the
/// other tools, whose tokens the keyword heuristics already catch.
fn remember_oauth(cred: &zerith_providers::OAuthCredential) {
    for v in zerith_providers::muse::secret_values(cred) {
        remember_known(&v);
    }
}

pub fn save_oauth(
    store: &dyn SecretStore,
    account_id: &str,
    cred: &zerith_providers::OAuthCredential,
) -> Result<(), SecretError> {
    remember_oauth(cred);
    let json = serde_json::to_string(cred)
        .map_err(|e| SecretError::Unavailable(format!("credencial não serializável: {e}")))?;
    let chars: Vec<char> = json.chars().collect();
    let entry = oauth_entry(account_id);
    // The chunks go under a generation the header does not point at yet, and
    // the header flips last: a crash anywhere leaves the old credential or
    // the new one readable, never half of each.
    let old = store.get(&entry).ok();
    let gen = match old.as_deref().and_then(parse_header) {
        Some((g, _)) => g + 1,
        None => 1,
    };
    let mut n = 0;
    for chunk in chars.chunks(OAUTH_CHUNK_CHARS) {
        let piece: String = chunk.iter().collect();
        store.set(&chunk_key(&entry, gen, n), &piece)?;
        n += 1;
    }
    store.set(&entry, &format!("{gen}:{n}"))?;
    // Tail left by an earlier save of this generation that died midway.
    let mut i = n;
    while store.delete(&chunk_key(&entry, gen, i)).is_ok() {
        i += 1;
    }
    // Only now the previous generation is garbage.
    if let Some((g, count)) = old.as_deref().and_then(parse_header) {
        for i in 0..count {
            let _ = store.delete(&chunk_key(&entry, g, i));
        }
    }
    Ok(())
}

/// `gen:count`; a bare `count` is the layout before generations (gen 0).
fn parse_header(h: &str) -> Option<(u64, usize)> {
    let h = h.trim();
    match h.split_once(':') {
        Some((g, n)) => Some((g.parse().ok()?, n.parse().ok()?)),
        None => Some((0, h.parse().ok()?)),
    }
}

pub fn load_oauth(
    store: &dyn SecretStore,
    account_id: &str,
) -> Result<Option<zerith_providers::OAuthCredential>, SecretError> {
    let entry = oauth_entry(account_id);
    let header = match store.get(&entry) {
        Ok(h) => h,
        Err(SecretError::NotFound(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let json =
        if header.trim_start().starts_with('{') {
            header // legacy: the whole credential in one entry
        } else {
            let (gen, n) = parse_header(&header)
                .ok_or_else(|| SecretError::Unavailable("cabeçalho oauth inválido".into()))?;
            let mut buf = String::new();
            for i in 0..n {
                buf.push_str(&store.get(&chunk_key(&entry, gen, i)).map_err(|_| {
                    SecretError::Unavailable(format!("parte {i} da credencial sumiu"))
                })?);
            }
            buf
        };
    let cred: zerith_providers::OAuthCredential = serde_json::from_str(&json)
        .map_err(|e| SecretError::Unavailable(format!("credencial oauth corrompida: {e}")))?;
    remember_oauth(&cred);
    Ok(Some(cred))
}

pub fn clear_oauth(store: &dyn SecretStore, account_id: &str) -> Result<(), SecretError> {
    let entry = oauth_entry(account_id);
    if let Some((gen, n)) = store.get(&entry).ok().as_deref().and_then(parse_header) {
        for i in 0..n {
            let _ = store.delete(&chunk_key(&entry, gen, i));
        }
    }
    match store.delete(&entry) {
        Ok(()) | Err(SecretError::NotFound(_)) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Trims whitespace and removes an accidental `"Bearer "` prefix.
/// Returns `None` if nothing remains.
pub fn normalize_api_key(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if s.eq_ignore_ascii_case("bearer") {
        return None;
    }
    if s.as_bytes()
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"bearer "))
    {
        s = s[7..].trim();
    }
    (!s.is_empty()).then(|| s.to_string())
}

/// The key for a provider: for `openrouter`, `OPENROUTER_API_KEY` first, then
/// `ZERITH_API_KEY`, then the keyring entry named `key_ref` (defaults to the
/// provider name).
///
/// `Ok(None)`: no key anywhere — fine for local servers, the provider decides
/// whether that is an error. `Err`: the keyring itself failed.
pub fn resolve_api_key(
    provider: &str,
    key_ref: Option<&str>,
) -> Result<Option<String>, SecretError> {
    resolve_api_key_with(&Configured, |k| std::env::var(k).ok(), provider, key_ref)
}

pub fn resolve_api_key_with(
    store: &dyn SecretStore,
    env: impl Fn(&str) -> Option<String>,
    provider: &str,
    key_ref: Option<&str>,
) -> Result<Option<String>, SecretError> {
    if provider.eq_ignore_ascii_case(OPENROUTER_ENTRY) {
        if let Some(k) = env(OPENROUTER_ENV).and_then(|v| normalize_api_key(&v)) {
            return Ok(Some(k));
        }
    }
    if let Some(k) = env(API_KEY_ENV).and_then(|v| normalize_api_key(&v)) {
        return Ok(Some(k));
    }
    match store.get(key_ref.unwrap_or(provider)) {
        Ok(k) => Ok(normalize_api_key(&k)),
        Err(SecretError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Env var and keyring entry of the OpenRouter key used for image/video
/// generation. Deliberately not `resolve_api_key`: `ZERITH_API_KEY` belongs to
/// the chat provider and is the wrong key for OpenRouter.
pub const OPENROUTER_ENV: &str = "OPENROUTER_API_KEY";
pub const OPENROUTER_ENTRY: &str = "openrouter";

/// `OPENROUTER_API_KEY`, then the keyring entry `openrouter`. `Ok(None)`: no
/// key anywhere. `Err`: the keyring failed and the env var was not set.
pub fn resolve_openrouter_key() -> Result<Option<String>, SecretError> {
    resolve_openrouter_key_with(&Configured, |k| std::env::var(k).ok())
}

pub fn resolve_openrouter_key_with(
    store: &dyn SecretStore,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<String>, SecretError> {
    if let Some(k) = env(OPENROUTER_ENV).and_then(|v| normalize_api_key(&v)) {
        return Ok(Some(k));
    }
    match store.get(OPENROUTER_ENTRY) {
        Ok(k) => Ok(normalize_api_key(&k)),
        Err(SecretError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// `sk-a…wxyz`: enough to tell two keys apart, not enough to use one.
pub fn mask(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= 8 {
        return "****".into();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[test]
    fn a_typed_password_keeps_one_label_that_resolves_back() {
        let a = typed_label("Tp-label-Alpha#91");
        let b = typed_label("Tp-label-Bravo#92");
        assert_eq!(a, typed_label("Tp-label-Alpha#91"), "one label per value");
        assert_ne!(a, b);
        assert!(a.starts_with(TYPED_LABEL_PREFIX) && a.ends_with(']'), "{a}");
        assert!(is_typed_label(&a) && !is_typed_label(&format!("x {a}")));
        let cmd = format!("/user set admin password={a}; /user add pass={b}");
        assert_eq!(
            resolve_typed(&cmd).unwrap(),
            "/user set admin password=Tp-label-Alpha#91; /user add pass=Tp-label-Bravo#92"
        );
        assert_eq!(resolve_typed("sem marcador").unwrap(), "sem marcador");
    }

    #[test]
    fn a_label_from_before_a_restart_resolves_to_nothing() {
        let old = format!("{TYPED_LABEL_PREFIX}zzzzz]");
        assert_eq!(resolve_typed(&format!("pw {old}")), Err(old));
        // Not a label: no closing bracket right after the id.
        assert!(typed_labels("[credencial digitada #abc").is_empty());
    }

    struct Mem(RefCell<HashMap<String, String>>, bool);

    impl SecretStore for Mem {
        fn get(&self, n: &str) -> Result<String, SecretError> {
            if self.1 {
                return Err(SecretError::Unavailable("sem serviço".into()));
            }
            self.0
                .borrow()
                .get(n)
                .cloned()
                .ok_or_else(|| SecretError::NotFound(n.into()))
        }
        fn set(&self, n: &str, v: &str) -> Result<(), SecretError> {
            self.0.borrow_mut().insert(n.into(), v.into());
            Ok(())
        }
        fn delete(&self, n: &str) -> Result<(), SecretError> {
            self.0
                .borrow_mut()
                .remove(n)
                .map(|_| ())
                .ok_or_else(|| SecretError::NotFound(n.into()))
        }
    }

    /// A store that dies after `left` writes: what a crash mid-save leaves.
    struct Dying(Mem, std::cell::Cell<usize>);

    impl SecretStore for Dying {
        fn get(&self, n: &str) -> Result<String, SecretError> {
            self.0.get(n)
        }
        fn set(&self, n: &str, v: &str) -> Result<(), SecretError> {
            if self.1.get() == 0 {
                return Err(SecretError::Unavailable("caiu".into()));
            }
            self.1.set(self.1.get() - 1);
            self.0.set(n, v)
        }
        fn delete(&self, n: &str) -> Result<(), SecretError> {
            self.0.delete(n)
        }
    }

    #[test]
    fn a_save_that_dies_midway_leaves_the_old_credential_readable() {
        let cred = |tok: &str, len: usize| zerith_providers::OAuthCredential {
            access_token: format!("{tok}{}", "x".repeat(len)),
            refresh_token: Some("R".into()),
            expires_at: 42,
            account_id: None,
            tool: zerith_providers::OAuthTool::ClaudeCode,
            imported: None,
        };
        // Old layout (bare count, gen 0) is still read, then upgraded.
        let store = Dying(
            Mem(RefCell::default(), false),
            std::cell::Cell::new(usize::MAX),
        );
        store
            .set(
                "a.oauth.0",
                &serde_json::to_string(&cred("OLD", 10)).unwrap(),
            )
            .unwrap();
        store.set("a.oauth", "1").unwrap();
        assert!(load_oauth(&store, "a")
            .unwrap()
            .unwrap()
            .access_token
            .starts_with("OLD"));

        // 3 chunks needed, the store dies after 2 writes: old one still there.
        store.1.set(2);
        assert!(save_oauth(&store, "a", &cred("NEW", 2500)).is_err());
        assert!(load_oauth(&store, "a")
            .unwrap()
            .unwrap()
            .access_token
            .starts_with("OLD"));

        // A full save flips to the new one and leaves no old chunks behind.
        store.1.set(usize::MAX);
        save_oauth(&store, "a", &cred("NEW", 2500)).unwrap();
        assert!(load_oauth(&store, "a")
            .unwrap()
            .unwrap()
            .access_token
            .starts_with("NEW"));
        save_oauth(&store, "a", &cred("SHORT", 1)).unwrap();
        assert_eq!(
            load_oauth(&store, "a").unwrap().unwrap().access_token,
            "SHORTx"
        );
        let keys: Vec<String> = store.0 .0.borrow().keys().cloned().collect();
        assert_eq!(
            keys.len(),
            2,
            "header + 1 chunk, nothing left over: {keys:?}"
        );
        clear_oauth(&store, "a").unwrap();
        assert!(load_oauth(&store, "a").unwrap().is_none());
    }

    #[test]
    fn oauth_credential_round_trips_under_the_account_entry() {
        let store = Mem(RefCell::default(), false);
        let cred = zerith_providers::OAuthCredential {
            access_token: "A".into(),
            refresh_token: Some("R".into()),
            expires_at: 42,
            account_id: None,
            tool: zerith_providers::OAuthTool::Codex,
            imported: None,
        };
        save_oauth(&store, "codex-work", &cred).unwrap();
        let back = load_oauth(&store, "codex-work").unwrap().unwrap();
        assert_eq!(back.access_token, "A");
        assert_eq!(back.tool, zerith_providers::OAuthTool::Codex);
        assert_eq!(oauth_entry("codex-work"), "codex-work.oauth");

        clear_oauth(&store, "codex-work").unwrap();
        assert!(load_oauth(&store, "codex-work").unwrap().is_none());
        // clearing twice is not an error: logout must be idempotent
        clear_oauth(&store, "codex-work").unwrap();
    }

    #[test]
    fn a_muse_login_in_the_vault_masks_each_cookie_and_token() {
        let store = Mem(RefCell::default(), false);
        let jar = serde_json::json!({
            "cookies": {
                "hatch_sess": "SESS-muse-core-7f3a9c",
                "hatch_native_auth_device": "DEV-muse-core-41b2d8",
                "short": "abc"
            },
            "auth_token": "eyJhbGciOiJFZERTQSJ9.muse-core-token.sig"
        });
        let cred = zerith_providers::OAuthCredential {
            access_token: jar.to_string(),
            refresh_token: None,
            expires_at: 0,
            account_id: Some("vm-1".into()),
            tool: zerith_providers::OAuthTool::Muse,
            imported: Some(false),
        };
        save_oauth(&store, "muse-test", &cred).unwrap();
        let known = known_secrets();
        for v in [
            "SESS-muse-core-7f3a9c",
            "DEV-muse-core-41b2d8",
            "eyJhbGciOiJFZERTQSJ9.muse-core-token.sig",
        ] {
            assert!(known.iter().any(|k| k == v), "{v} not masked");
        }
        // values too short to mask safely stay out (they would hit words)
        assert!(!known.iter().any(|k| k == "abc"));
        assert_eq!(
            load_oauth(&store, "muse-test").unwrap().unwrap().tool,
            zerith_providers::OAuthTool::Muse
        );
    }

    #[test]
    fn a_corrupted_credential_is_an_error_not_a_panic() {
        let store = Mem(RefCell::default(), false);
        store.set(&oauth_entry("x"), "{not json").unwrap();
        assert!(matches!(
            load_oauth(&store, "x"),
            Err(SecretError::Unavailable(_))
        ));
    }

    /// Windows Credential Manager rejects anything over 2560 chars, and a Codex
    /// JWT pair is longer: the credential must survive in chunks.
    #[test]
    fn a_credential_bigger_than_one_keyring_entry_round_trips_in_chunks() {
        let store = Mem(RefCell::default(), false);
        let long = "x".repeat(6000);
        let cred = zerith_providers::OAuthCredential {
            access_token: long.clone(),
            refresh_token: Some(long.clone()),
            expires_at: 7,
            account_id: None,
            tool: zerith_providers::OAuthTool::Codex,
            imported: None,
        };
        save_oauth(&store, "big", &cred).unwrap();

        let header = store.get(&oauth_entry("big")).unwrap();
        let (gen, n) = parse_header(&header).expect("cabeçalho é geração:partes");
        assert!(n >= 3, "6000 chars não couberam em menos de 3 partes: {n}");
        for i in 0..n {
            let piece = store.get(&chunk_key(&oauth_entry("big"), gen, i)).unwrap();
            assert!(piece.chars().count() <= OAUTH_CHUNK_CHARS);
        }

        let back = load_oauth(&store, "big").unwrap().unwrap();
        assert_eq!(back.access_token, long);

        clear_oauth(&store, "big").unwrap();
        for i in 0..n {
            assert!(store.get(&chunk_key(&oauth_entry("big"), gen, i)).is_err());
        }
        assert!(load_oauth(&store, "big").unwrap().is_none());
    }

    /// An entry written by the older single-JSON format keeps being readable.
    #[test]
    fn a_legacy_single_json_entry_is_still_read() {
        let store = Mem(RefCell::default(), false);
        store
            .set(
                &oauth_entry("old"),
                r#"{"access_token":"A","expires_at":1,"tool":"codex"}"#,
            )
            .unwrap();
        assert_eq!(
            load_oauth(&store, "old").unwrap().unwrap().access_token,
            "A"
        );
    }

    #[test]
    fn env_wins_then_keyring_then_none_and_failure_is_an_error() {
        let store = Mem(RefCell::default(), false);
        store.set("openai", "from-keyring").unwrap();
        store.set("work", "from-ref").unwrap();
        let env = |k: &str| (k == API_KEY_ENV).then(|| "from-env".to_string());
        let none = |_: &str| None;

        assert_eq!(
            resolve_api_key_with(&store, env, "openai", None)
                .unwrap()
                .as_deref(),
            Some("from-env")
        );
        assert_eq!(
            resolve_api_key_with(&store, none, "openai", None)
                .unwrap()
                .as_deref(),
            Some("from-keyring")
        );
        assert_eq!(
            resolve_api_key_with(&store, none, "openai", Some("work"))
                .unwrap()
                .as_deref(),
            Some("from-ref")
        );
        assert_eq!(
            resolve_api_key_with(&store, none, "ollama", None).unwrap(),
            None
        );

        let broken = Mem(RefCell::default(), true);
        let err = resolve_api_key_with(&broken, none, "openai", None).unwrap_err();
        assert!(err.to_string().contains("texto puro"));
        // The env var still works when the keyring is down.
        assert!(resolve_api_key_with(&broken, env, "openai", None).is_ok());
    }

    #[test]
    fn openrouter_key_ignores_the_chat_key_and_prefers_env() {
        let store = Mem(RefCell::default(), false);
        let chat = |k: &str| (k == API_KEY_ENV).then(|| "chat-key".to_string());
        let none = |_: &str| None;
        // The chat provider's key must never be taken for OpenRouter's.
        assert_eq!(resolve_openrouter_key_with(&store, chat).unwrap(), None);
        store.set("openrouter", " from-keyring ").unwrap();
        assert_eq!(
            resolve_openrouter_key_with(&store, chat)
                .unwrap()
                .as_deref(),
            Some("from-keyring")
        );
        let env = |k: &str| (k == OPENROUTER_ENV).then(|| "from-env".to_string());
        assert_eq!(
            resolve_openrouter_key_with(&store, env).unwrap().as_deref(),
            Some("from-env")
        );
        let blank = |k: &str| (k == OPENROUTER_ENV).then(|| "  ".to_string());
        assert_eq!(
            resolve_openrouter_key_with(&store, blank)
                .unwrap()
                .as_deref(),
            Some("from-keyring")
        );
        let broken = Mem(RefCell::default(), true);
        assert!(resolve_openrouter_key_with(&broken, none).is_err());
        assert!(resolve_openrouter_key_with(&broken, env).is_ok());
    }

    #[test]
    fn normalize_api_key_strips_whitespace_and_bearer_prefix() {
        assert_eq!(normalize_api_key(""), None);
        assert_eq!(normalize_api_key("   \r\n\t "), None);
        assert_eq!(normalize_api_key("Bearer"), None);
        assert_eq!(normalize_api_key("Bearer   "), None);
        assert_eq!(
            normalize_api_key("  sk-or-v1-abc\n").as_deref(),
            Some("sk-or-v1-abc")
        );
        assert_eq!(
            normalize_api_key("Bearer sk-or-v1-abc").as_deref(),
            Some("sk-or-v1-abc")
        );
        assert_eq!(
            normalize_api_key("  bearer  sk-or-v1-abc  ").as_deref(),
            Some("sk-or-v1-abc")
        );
        assert_eq!(
            normalize_api_key("BEARER sk-or-v1-abc").as_deref(),
            Some("sk-or-v1-abc")
        );
    }

    #[test]
    fn resolve_api_key_prefers_openrouter_env_and_treats_blank_keyring_as_none() {
        let store = Mem(RefCell::default(), false);
        store.set("openrouter", "   ").unwrap();
        let none = |_: &str| None;
        assert_eq!(
            resolve_api_key_with(&store, none, "openrouter", None).unwrap(),
            None
        );

        store.set("openrouter", " Bearer sk-or-stored \n").unwrap();
        assert_eq!(
            resolve_api_key_with(&store, none, "openrouter", None)
                .unwrap()
                .as_deref(),
            Some("sk-or-stored")
        );

        let both_envs = |k: &str| match k {
            API_KEY_ENV => Some("sk-chat-other".to_string()),
            OPENROUTER_ENV => Some("  Bearer sk-or-env  ".to_string()),
            _ => None,
        };
        assert_eq!(
            resolve_api_key_with(&store, both_envs, "openrouter", None)
                .unwrap()
                .as_deref(),
            Some("sk-or-env")
        );
        assert_eq!(
            resolve_api_key_with(&store, both_envs, "openai", None)
                .unwrap()
                .as_deref(),
            Some("sk-chat-other")
        );
    }

    #[test]
    fn backend_choice_env_then_setting_then_systemd_never_silent() {
        let root = std::path::Path::new("/r");
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        let file = |c: Option<&str>| {
            Backend::File(FileStore::new(root.join("secrets"), c.map(Into::into)))
        };
        // Nada pedido: cofre do sistema.
        assert_eq!(choose_with(env(&[]), None, root, true).backend, Backend::Os);
        // Setting liga o arquivo, em qualquer SO.
        let c = choose_with(env(&[]), Some("file"), root, false);
        assert_eq!(c.backend, file(None));
        assert!(c.reason.contains("secrets.backend"));
        // Env vence o setting.
        let c = choose_with(env(&[(BACKEND_ENV, "os")]), Some("file"), root, true);
        assert_eq!(c.backend, Backend::Os);
        assert!(c.reason.contains(BACKEND_ENV));
        let c = choose_with(env(&[(BACKEND_ENV, "FILE")]), None, root, false);
        assert_eq!(c.backend, file(None));
        // systemd: automático só onde é permitido, e as credenciais vão junto.
        let sd = env(&[(CREDENTIALS_ENV, "/run/credentials/z.service")]);
        let c = choose_with(sd, None, root, true);
        assert_eq!(c.backend, file(Some("/run/credentials/z.service")));
        assert!(c.reason.contains(CREDENTIALS_ENV));
        assert_eq!(choose_with(sd, None, root, false).backend, Backend::Os);
        // Pedido explícito de os vence o systemd.
        let both = env(&[(CREDENTIALS_ENV, "/c"), (BACKEND_ENV, "os")]);
        assert_eq!(choose_with(both, None, root, true).backend, Backend::Os);
        // Nome desconhecido: erro, nunca cai em outro backend.
        let c = choose_with(env(&[(BACKEND_ENV, "plain")]), None, root, true);
        assert!(matches!(c.backend, Backend::Invalid(_)));
        assert!(c.backend.get("x").is_err());
        assert!(c.backend.set("x", "v").is_err());
    }

    #[test]
    fn masking_never_shows_the_middle() {
        assert_eq!(mask("short"), "****");
        assert_eq!(mask("sk-abcdefghijklmnop"), "sk-a…mnop");
    }

    #[test]
    fn cached_secret_store_hits_memory_and_invalidates_on_mutations() {
        use std::cell::Cell;
        struct Counting(Mem, Cell<usize>);
        impl SecretStore for Counting {
            fn get(&self, n: &str) -> Result<String, SecretError> {
                self.1.set(self.1.get() + 1);
                self.0.get(n)
            }
            fn set(&self, n: &str, v: &str) -> Result<(), SecretError> {
                self.0.set(n, v)
            }
            fn delete(&self, n: &str) -> Result<(), SecretError> {
                self.0.delete(n)
            }
        }

        let store = CachedSecretStore::new(Counting(Mem(RefCell::default(), false), Cell::new(0)));
        assert!(matches!(store.get("k"), Err(SecretError::NotFound(_))));
        assert!(matches!(store.get("k"), Err(SecretError::NotFound(_))));
        assert_eq!(
            store.inner.1.get(),
            1,
            "NotFound is cached after first miss"
        );

        store.set("k", "v1").unwrap();
        assert_eq!(store.get("k").unwrap(), "v1");
        assert_eq!(store.inner.1.get(), 1, "set populates cache");

        store.delete("k").unwrap();
        assert!(matches!(store.get("k"), Err(SecretError::NotFound(_))));
        assert_eq!(
            store.inner.1.get(),
            1,
            "delete clears cached value to NotFound"
        );
    }

    #[test]
    fn validate_secret_value_blocks_masked_placeholders_and_allows_real_values() {
        for bad in [
            "[redacted]",
            "tmp-fac-[redacted]",
            "[REDACTED]",
            "[credencial digitada #abcde]",
            "pw=[credencial digitada #12345]",
            "{{secret:tmp-fac-01973}}",
            "****",
            "<redacted>",
            "[masked]",
        ] {
            assert!(
                validate_secret_value("tmp-fac-01973", bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
        assert!(validate_secret_value("tmp-fac-01973", "01973").is_ok());
        assert!(validate_secret_value("tmp-fac-01973", "t-real-secret-01973").is_ok());
    }
}
