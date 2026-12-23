//! Interactive terminal sessions: a program that keeps a prompt open (ssh,
//! telnet, a REPL, a router CLI) driven one input at a time.
//!
//! `shell` runs a command to completion with stdin closed, so anything that
//! asks a question (a password, `[y/n]`, a router's `>` prompt) hangs until
//! the timeout. Here the program runs under a pseudo-terminal (ConPTY on
//! Windows, `script` elsewhere), a thread buffers its output, and each call
//! sends one input and returns what came back since the last read.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};
use zerith_security::Action;

use crate::fntool::{make_with, opt_str, str_arg};
use crate::{CallCtx, Exec, Permission, Result, Tool, ToolError};

const MAX_OPEN: usize = 24;
const MAX_AUTO_PAGES: usize = 200;
const LOOP_TAIL_BYTES: usize = 4096;
/// Output past this without a prompt is treated as never-ending (below
/// `BUF_CAP`, so nothing is dropped before the interrupt).
const MAX_CMD_BYTES: usize = 3 * 1024 * 1024;
/// Same block of 1–6 lines this many times in a row, no prompt: a loop.
const REPEAT_STOP: usize = 5;
/// Lines handed back after a continuous command was cut (head + tail).
const CUT_HEAD_LINES: usize = 120;
const CUT_TAIL_LINES: usize = 30;
/// Marks output that went through the pager (the batch then turns paging off).
pub(crate) const PAGED_NOTE: &str = "[paginação automática:";
/// A terminal idle this long is closed (a pause in the conversation; the
/// next call reopens a `net_connect` session, see `Remembered`).
const IDLE_REAP: Duration = Duration::from_secs(30 * 60);
/// A tunnel is never "used": it forwards a port and prints nothing. With the
/// 30 min of [`IDLE_REAP`] the `ssh -N -L` a design turn had opened for its
/// screenshots was closed while the turn waited on a subagent, and every
/// later screenshot started by reopening it. A dead tunnel still goes at once.
const TUNNEL_IDLE_REAP: Duration = Duration::from_secs(6 * 60 * 60);

/// Whether `command` keeps a port forward open (`ssh -N -L 8080:host:80`,
/// `ssh -D 1080`, `autossh`, `kubectl port-forward`).
fn is_tunnel(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    if words
        .iter()
        .any(|w| *w == "port-forward" || w.ends_with("autossh") || w.ends_with("autossh.exe"))
    {
        return true;
    }
    let ssh = words.iter().any(|w| {
        let w = w.trim_matches(['"', '\'']);
        let base = w
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(w)
            .to_ascii_lowercase();
        base == "ssh" || base == "ssh.exe" || base == "plink" || base == "plink.exe"
    });
    ssh && words.iter().any(|w| {
        w.starts_with('-')
            && !w.starts_with("--")
            && w[1..].chars().all(|c| c.is_ascii_alphabetic())
            && w[1..].chars().any(|c| matches!(c, 'N' | 'L' | 'R' | 'D'))
    })
}
const BUF_CAP: usize = 4 * 1024 * 1024;
const BUF_SHRINK_THRESHOLD: usize = 64 * 1024;

type TermHook = Arc<dyn Fn() + Send + Sync>;

fn change_hook_slot() -> &'static Mutex<Option<TermHook>> {
    static H: OnceLock<Mutex<Option<TermHook>>> = OnceLock::new();
    H.get_or_init(Default::default)
}

/// Registers a callback fired whenever terminal liveness, busy state, or list changes.
pub fn set_terminal_change_hook(cb: TermHook) {
    if let Ok(mut guard) = change_hook_slot().lock() {
        *guard = Some(cb);
    }
}

fn notify_changed() {
    let cb = change_hook_slot().lock().ok().and_then(|g| g.clone());
    if let Some(f) = cb {
        f();
    }
}

fn ensure_reaper() {
    static REAPER: OnceLock<()> = OnceLock::new();
    REAPER.get_or_init(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(60));
            reap();
        });
    });
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSnapshot {
    pub id: String,
    pub command: String,
    pub alive: bool,
    pub busy: bool,
    pub vendor: Option<String>,
    pub device: Option<String>,
    pub host: Option<String>,
    pub role: Option<String>,
    pub client: Option<String>,
    pub vpn: Option<String>,
    pub transport: Option<String>,
    pub idle_secs: u64,
}

#[derive(Clone)]
struct TermMeta {
    id: String,
    command: String,
    vendor: Option<String>,
    device: Option<String>,
    host: Option<String>,
    role: Option<String>,
    client: Option<String>,
    vpn: Option<String>,
    transport: Option<String>,
    login_key: Option<String>,
    /// The session that opened it (see [`terminal_open_for`]).
    owner: Option<String>,
    buf: Arc<Mutex<VecDeque<u8>>>,
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    last_used: Arc<Mutex<Instant>>,
    alive: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    /// The prompt this session showed right after login (see
    /// [`learn_prompt`]) and the regex that matches it in any mode.
    prompt: Arc<Mutex<Option<(String, Regex)>>>,
    /// Last non-empty line a read handed back (see [`live_device_session`]).
    last_line: Arc<Mutex<String>>,
    /// Hidden background probe/summary sessions that must not appear in UI or crash notices.
    ephemeral: bool,
    /// Prevents reporting a manual close or reporting the same non-zero exit twice.
    crash_reported: Arc<AtomicBool>,
}

pub(crate) struct Term {
    meta: TermMeta,
    /// Output not yet handed to the model.
    buf: Arc<Mutex<VecDeque<u8>>>,
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    proc: Proc,
    owner: Option<String>,
    /// Vault values typed here: scrubbed from every read.
    secrets: Vec<String>,
    /// A command that must not be interrupted and has not come back to the
    /// prompt: nothing else is typed until it does.
    pending: Option<String>,
}

impl Drop for Term {
    fn drop(&mut self) {
        self.meta.alive.store(false, Ordering::SeqCst);
        self.meta.busy.store(false, Ordering::SeqCst);
        self.proc.kill();
        if let Ok(mut m) = meta_table().lock() {
            m.remove(&self.meta.id);
        }
    }
}

fn table() -> &'static Mutex<HashMap<String, Term>> {
    static T: OnceLock<Mutex<HashMap<String, Term>>> = OnceLock::new();
    T.get_or_init(Default::default)
}

fn meta_table() -> &'static Mutex<HashMap<String, TermMeta>> {
    static M: OnceLock<Mutex<HashMap<String, TermMeta>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

fn lock() -> std::sync::MutexGuard<'static, HashMap<String, Term>> {
    table().lock().unwrap_or_else(|e| e.into_inner())
}

/// What is kept of a terminal after it closes on its own (ssh dropped, idle
/// reap, app restart of the session's turn): who opened it, on what, and the
/// `net_connect` arguments that reopen it. Ids never repeat within a process,
/// so the id alone names it. Forgotten on `terminal_close` and when the
/// conversation is deleted. Idea from Hermes Agent's `process_registry.py`
/// (MIT), which keeps a session's processes findable after they exit.
/// The ones `net_connect` can reopen also live in `<root>/terminals.json`
/// (no secrets: the arguments carry the vault name, never a password), so
/// a conversation picks its device sessions up after the app restarts.
/// When a dropped session was last used: either a live session's `Instant`
/// clock or a wall-clock Unix timestamp restored from `terminals.json`.
#[derive(Clone)]
enum LastUsed {
    Live(Arc<Mutex<Instant>>),
    Saved(u64),
}

impl LastUsed {
    fn age(&self) -> Duration {
        match self {
            Self::Live(at) => at.lock().map_or(REOPEN_WINDOW, |t| t.elapsed()),
            Self::Saved(ts) => Duration::from_secs(unix_now().saturating_sub(*ts)),
        }
    }

    fn is_recent(&self) -> bool {
        self.age() < REOPEN_WINDOW
    }

    fn unix_secs(&self, now: u64) -> u64 {
        match self {
            Self::Live(at) => at
                .lock()
                .map_or(0, |t| now.saturating_sub(t.elapsed().as_secs())),
            Self::Saved(ts) => *ts,
        }
    }
}

#[derive(Clone)]
struct Remembered {
    owner: Option<String>,
    command: String,
    vendor: Option<String>,
    device: Option<String>,
    role: Option<String>,
    /// `net_connect` arguments; `None` for `terminal_open`, never reopened.
    reopen: Option<Value>,
    /// When the session was last used, across both live runs and restarts.
    last_used: LastUsed,
}

/// A dropped session is reopened only if it was used this recently: past
/// that the model is told to connect again (a router is not logged into
/// hours later behind the user's back).
const REOPEN_WINDOW: Duration = Duration::from_secs(2 * 3600);

/// One entry of `terminals.json`.
#[derive(Serialize, serde::Deserialize)]
struct SavedTerm {
    id: String,
    owner: Option<String>,
    command: String,
    vendor: Option<String>,
    device: Option<String>,
    role: Option<String>,
    reopen: Value,
    /// Seconds since the Unix epoch of the last use.
    last_used: u64,
}

/// Next `term-N`. Starts past the ids loaded from `terminals.json`: a new
/// session must not take the id of one the model may still reopen.
static NEXT_TERM: AtomicU64 = AtomicU64::new(1);

fn terminals_file() -> std::path::PathBuf {
    // Tests never touch the person's real registry.
    if cfg!(test) {
        return std::env::temp_dir()
            .join(format!("zerith-terminals-test-{}.json", std::process::id()));
    }
    zerith_core::Paths::resolve().root().join("terminals.json")
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn remembered() -> std::sync::MutexGuard<'static, HashMap<String, Remembered>> {
    static R: OnceLock<Mutex<HashMap<String, Remembered>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(load_saved(&terminals_file())))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The registry left by the previous run, within the reopen window.
fn load_saved(path: &std::path::Path) -> HashMap<String, Remembered> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let saved: Vec<SavedTerm> = serde_json::from_str(&raw).unwrap_or_default();
    let now = unix_now();
    let mut out = HashMap::new();
    for s in saved {
        let age = Duration::from_secs(now.saturating_sub(s.last_used));
        if age >= REOPEN_WINDOW {
            continue;
        }
        if let Some(n) =
            s.id.strip_prefix("term-")
                .and_then(|n| n.parse::<u64>().ok())
        {
            NEXT_TERM.fetch_max(n + 1, Ordering::Relaxed);
        }
        out.insert(
            s.id,
            Remembered {
                owner: s.owner,
                command: s.command,
                vendor: s.vendor,
                device: s.device,
                role: s.role,
                reopen: Some(s.reopen),
                last_used: LastUsed::Saved(s.last_used),
            },
        );
    }
    out
}

/// Writes the reopenable entries of `r` to `terminals.json`. `force`:
/// now; else at most every 30 s (the reaper calls it to refresh the clocks).
fn save_remembered(r: &HashMap<String, Remembered>, force: bool) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if let Ok(mut last) = LAST.lock() {
        if !force && last.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
            return;
        }
        *last = Some(Instant::now());
    }
    write_saved(&terminals_file(), r);
}

fn write_saved(path: &std::path::Path, r: &HashMap<String, Remembered>) {
    let now = unix_now();
    let saved: Vec<SavedTerm> = r
        .iter()
        .filter_map(|(id, e)| {
            Some(SavedTerm {
                id: id.clone(),
                owner: e.owner.clone(),
                command: e.command.clone(),
                vendor: e.vendor.clone(),
                device: e.device.clone(),
                role: e.role.clone(),
                reopen: e.reopen.clone()?,
                last_used: e.last_used.unix_secs(now),
            })
        })
        .collect();
    if saved.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(&saved) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// Records the `net_connect` arguments that reopen terminal `id`. Anything
/// named like a password is left out of what is kept.
pub(crate) fn remember_reopen(id: &str, mut args: Value) {
    if let Some(o) = args.as_object_mut() {
        // Vault references (`secret_ref`, `enable_secret_ref`) stay: they name
        // an entry, not its value. Anything else that smells of a secret goes.
        o.retain(|k, _| {
            let k = k.to_ascii_lowercase();
            k.ends_with("_ref")
                || ![
                    "password",
                    "secret",
                    "token",
                    "community",
                    "key",
                    "passphrase",
                ]
                .iter()
                .any(|w| k.contains(w))
        });
    }
    let mut r = remembered();
    if let Some(e) = r.get_mut(id) {
        e.reopen = Some(args);
        save_remembered(&r, true);
    }
}

/// The `net_connect` arguments for a dead terminal `id` of this conversation,
/// when it is gone and was opened by `net_connect`.
pub(crate) fn reopen_args(id: &str, session: Option<&str>) -> Option<Value> {
    // A session whose program just died is still in the table until reaped.
    reap();
    if lock().contains_key(id) {
        return None;
    }
    let r = remembered().get(id).cloned()?;
    let recent = r.last_used.is_recent();
    (recent && r.owner.as_deref() == session)
        .then_some(r.reopen)
        .flatten()
}

/// Gives the terminal `from` the id `to` (a reopened session keeps the id
/// the model knows).
pub(crate) fn rename_terminal(from: &str, to: &str) {
    let mut t = lock();
    let Some(mut term) = t.remove(from) else {
        return;
    };
    term.meta.id = to.to_string();
    if let Ok(mut m) = meta_table().lock() {
        m.remove(from);
        m.insert(to.to_string(), term.meta.clone());
    }
    let mut r = remembered();
    if let Some(entry) = r.remove(from) {
        r.insert(to.to_string(), entry);
    }
    save_remembered(&r, true);
    t.insert(to.to_string(), term);
    drop((t, r));
    notify_changed();
}

/// This conversation's open terminals, and what the model should do about a
/// dead `id`.
pub(crate) fn missing_terminal(id: &str, owner: Option<&str>) -> String {
    format!(
        "terminal {id} não existe mais (abertos: {}); a sessão caiu ou foi fechada: chame \
         net_connect de novo para abrir outra e use o id novo",
        open_list(&lock(), owner)
    )
}

/// Whether session `id` is open now; [`terminal_meta`] also answers for one
/// that dropped.
pub(crate) fn is_open(id: &str) -> bool {
    reap();
    lock().contains_key(id)
}

/// The last line session `id` showed: its prompt, once a command is done.
/// Empty when unknown.
pub(crate) fn last_line(id: &str) -> String {
    meta_table()
        .lock()
        .ok()
        .and_then(|m| Some(m.get(id)?.last_line.lock().ok()?.clone()))
        .unwrap_or_default()
}

/// The program a terminal session runs, for the approval rules (a session
/// on `ssh` is remote access; every input to it is approved on its own).
/// A terminal that closed on its own still answers: the next call may
/// reopen it, and must be judged as reaching that same device.
pub fn terminal_program(id: &str) -> Option<String> {
    meta_table()
        .lock()
        .ok()?
        .get(id)
        .map(|t| t.command.clone())
        .or_else(|| remembered().get(id).map(|r| r.command.clone()))
}

/// `(vendor, device, role)` metadata for an active terminal session, or for
/// one that closed on its own (see [`terminal_program`]).
pub fn terminal_meta(id: &str) -> Option<(Option<String>, Option<String>, Option<String>)> {
    meta_table()
        .lock()
        .ok()?
        .get(id)
        .map(|t| (t.vendor.clone(), t.device.clone(), t.role.clone()))
        .or_else(|| {
            remembered()
                .get(id)
                .map(|r| (r.vendor.clone(), r.device.clone(), r.role.clone()))
        })
}

/// Closes every terminal opened by conversation `session` and forgets them
/// (the conversation was deleted).
pub fn close_session_terminals(session: &str) {
    let ids: Vec<String> = remembered()
        .iter()
        .filter(|(_, r)| r.owner.as_deref() == Some(session))
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        let _ = close_terminal(&id);
    }
}

/// Lists all open terminal sessions with live liveness/busy/idle status.
pub fn list_active_terminals() -> Vec<TerminalSnapshot> {
    reap();
    let entries: Vec<TermMeta> = meta_table()
        .lock()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    let mut out: Vec<TerminalSnapshot> = entries
        .into_iter()
        .filter(|m| !m.ephemeral)
        .map(|m| {
            let idle_secs = m
                .last_used
                .lock()
                .map(|t| t.elapsed().as_secs())
                .unwrap_or(0);
            TerminalSnapshot {
                id: m.id,
                command: m.command,
                alive: m.alive.load(Ordering::SeqCst),
                busy: m.busy.load(Ordering::SeqCst),
                vendor: m.vendor,
                device: m.device,
                host: m.host,
                role: m.role,
                client: m.client,
                vpn: m.vpn,
                transport: m.transport,
                idle_secs,
            }
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Whether `session` has a live terminal open (in use or idle): the turn
/// keeps the network tools offered while it does.
pub fn terminal_open_for(session: &str) -> bool {
    meta_table().lock().is_ok_and(|m| {
        m.values().any(|t| {
            !t.ephemeral && t.owner.as_deref() == Some(session) && t.alive.load(Ordering::SeqCst)
        })
    })
}

/// Reads the trailing output buffer of `id` without consuming it.
pub fn terminal_tail(id: &str, max_bytes: usize) -> std::result::Result<String, String> {
    let buf = meta_table()
        .lock()
        .ok()
        .and_then(|m| m.get(id).map(|t| t.buf.clone()))
        .ok_or_else(|| format!("terminal {id} não encontrado"))?;
    let bytes: Vec<u8> = buf
        .lock()
        .map(|b| {
            let cap = max_bytes.clamp(64, 65536);
            let start = b.len().saturating_sub(cap);
            b.range(start..).copied().collect()
        })
        .unwrap_or_default();
    Ok(clean(&bytes))
}

/// Sends a single manual command line directly from the Desktop Active Terminals
/// drawer to an open session `id`.
pub fn send_terminal_input(id: &str, input: &str) -> std::result::Result<(), String> {
    let meta = meta_table()
        .lock()
        .ok()
        .and_then(|m| m.get(id).cloned())
        .ok_or_else(|| format!("terminal {id} não encontrado"))?;
    if !meta.alive.load(Ordering::SeqCst) {
        return Err(format!("terminal {id} já encerrou"));
    }
    let mut payload = input.to_string();
    if !payload.ends_with('\r') && !payload.ends_with('\n') {
        payload.push('\r');
    }
    {
        let mut w = meta
            .input
            .lock()
            .map_err(|e| format!("falha ao travar stdin: {e}"))?;
        w.write_all(payload.as_bytes())
            .and_then(|_| w.flush())
            .map_err(|e| format!("falha ao enviar comando para {id}: {e}"))?;
    }
    if let Ok(mut lu) = meta.last_used.lock() {
        *lu = Instant::now();
    }
    // Typed by hand, answer unread: may now sit at `[confirm]`, so
    // `net_connect` does not reuse it until a read sees a prompt.
    if let Ok(mut l) = meta.last_line.lock() {
        l.clear();
    }
    notify_changed();
    Ok(())
}

/// Sends `Ctrl+C` (`0x03`) to `id`, even if a command is currently running.
pub fn interrupt_terminal(id: &str) -> std::result::Result<(), String> {
    let input = meta_table()
        .lock()
        .ok()
        .and_then(|m| m.get(id).map(|t| t.input.clone()))
        .ok_or_else(|| format!("terminal {id} não encontrado"))?;
    let mut w = input
        .lock()
        .map_err(|e| format!("falha ao travar stdin: {e}"))?;
    w.write_all(b"\x03")
        .and_then(|_| w.flush())
        .map_err(|e| format!("falha ao enviar Ctrl+C para {id}: {e}"))?;
    notify_changed();
    Ok(())
}

/// Closes terminal session `id` and terminates its child process.
pub fn close_terminal(id: &str) -> std::result::Result<(), String> {
    // Closed on purpose: never reopened behind the user's back.
    let forgot = {
        let mut r = remembered();
        let gone = r.remove(id).is_some();
        if gone {
            save_remembered(&r, true);
        }
        gone
    };
    let removed = {
        let mut t = lock();
        if let Some(term) = t.get(id) {
            term.meta.crash_reported.store(true, Ordering::SeqCst);
        }
        t.remove(id)
    };
    if let Some(term) = removed {
        let eph = term.meta.ephemeral;
        drop(term);
        if !eph {
            notify_changed();
        }
        return Ok(());
    }
    // If currently in flight inside send/batch, mark dead so it drops on return.
    if let Ok(m) = meta_table().lock() {
        if let Some(meta) = m.get(id) {
            let eph = meta.ephemeral;
            meta.crash_reported.store(true, Ordering::SeqCst);
            meta.alive.store(false, Ordering::SeqCst);
            if let Ok(mut w) = meta.input.lock() {
                let _ = w.write_all(b"\x03\nexit\n");
                let _ = w.flush();
            }
            drop(m);
            if !eph {
                notify_changed();
            }
            return Ok(());
        }
    }
    if forgot {
        return Ok(());
    }
    Err(format!("terminal {id} não existe"))
}

/// Closes all open interactive PTY/ConPTY sessions (used on app exit).
pub fn close_all_terminals() {
    let drained: Vec<Term> = {
        let mut t = lock();
        for term in t.values() {
            term.meta.crash_reported.store(true, Ordering::SeqCst);
        }
        t.drain().map(|(_, term)| term).collect()
    };
    let had_drained = !drained.is_empty();
    drop(drained);

    let in_flight: Vec<TermMeta> = meta_table()
        .lock()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    let had_in_flight = !in_flight.is_empty();
    for meta in in_flight {
        meta.crash_reported.store(true, Ordering::SeqCst);
        meta.alive.store(false, Ordering::SeqCst);
        if let Ok(mut w) = meta.input.lock() {
            let _ = w.write_all(b"\x03\nexit\n");
            let _ = w.flush();
        }
    }

    if had_drained || had_in_flight {
        notify_changed();
    }
}

/// Closes open terminals belonging to a different client or different VPN
/// before switching an exclusive WireGuard tunnel.
pub fn close_other_vpn_terminals(active_vpn: &str) -> Vec<String> {
    let ids_to_close: Vec<String> = meta_table()
        .lock()
        .map(|m| {
            m.values()
                .filter_map(|meta| {
                    let other_vpn = meta
                        .vpn
                        .as_deref()
                        .is_some_and(|v| !v.eq_ignore_ascii_case(active_vpn));
                    if other_vpn {
                        Some(meta.id.clone())
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let mut closed = Vec::new();
    for id in ids_to_close {
        if close_terminal(&id).is_ok() {
            closed.push(id);
        }
    }
    closed
}

/// The terminals `owner` may use, by id and command. Another conversation's
/// are only counted: one chat was shown another chat's tunnel (host, user,
/// forwarded port) in a "terminal no longer exists" error.
fn open_list(t: &HashMap<String, Term>, owner: Option<&str>) -> String {
    let mut v: Vec<String> = t
        .iter()
        .filter(|(_, s)| s.owner.is_none() || s.owner.as_deref() == owner)
        .map(|(id, s)| format!("{id} ({})", s.meta.command))
        .collect();
    v.sort();
    let others = t.len() - v.len();
    let mut out = if v.is_empty() {
        "nenhum".to_string()
    } else {
        v.join(", ")
    };
    if others > 0 {
        out.push_str(&format!("; mais {others} de outras conversas"));
    }
    out
}

pub(crate) fn all() -> Vec<Box<dyn Tool>> {
    vec![
        make_with(
            "terminal_open",
            "Abre um programa interativo num terminal que fica aberto entre chamadas: ssh, telnet, \
             plink, um REPL (python, node), um CLI que pergunta coisas. Devolve um id e o que o \
             programa mostrou até parar num prompt. Use terminal_send para cada comando seguinte. \
             Prefira `shell` para comandos que terminam sozinhos.",
            json!({"type": "object", "properties": {
                "command": {"type": "string", "description": "o programa e argumentos, ex.: ssh admin@10.0.0.1"},
                "expect": {"type": "string", "description": "regex: espera até isso aparecer (ex.: \"[Pp]assword:\")"},
                "auto_page": {"type": "boolean", "description": "envia espaço automaticamente em prompts de paginação (--More--), padrão true"},
                "timeout_secs": {"type": "integer", "description": "padrão 20, máximo 120"}
            }, "required": ["command"]}),
            "id do terminal e a saída inicial",
            Permission::Shell,
            130,
            false,
            |args, _| Ok(Some(Action::Shell(str_arg(args, "command")?.to_string()))),
            open,
        ),
        make_with(
            "terminal_send",
            "Digita no terminal `id` e devolve a saída nova até o próximo prompt. `input` é o \
             texto (Enter no fim, a menos que enter=false); sem input e sem secret só lê o que \
             chegou. `secret`: nome de uma entrada do cofre do sistema (o usuário grava com \
             `zerith secret set <nome>`); o valor é digitado sem você ver e some da saída. \
             Paginação (---- More ----): input \" \" com enter=false, ou desligue antes \
             (`screen-length 0 temporary`, `terminal length 0`). Ctrl+C: input \"\\u0003\" com enter=false.",
            json!({"type": "object", "properties": {
                "id": {"type": "string"},
                "input": {"type": "string"},
                "secret": {"type": "string", "description": "nome no cofre; nunca o valor"},
                "enter": {"type": "boolean", "description": "padrão true"},
                "auto_page": {"type": "boolean", "description": "envia espaço automaticamente em prompts de paginação (--More--), padrão true"},
                "expect": {"type": "string", "description": "regex do que esperar"},
                "parse": {"type": "boolean", "description": "device session: return a show/display table as JSON rows (TextFSM, ntc-templates or the user's own) instead of the screen; raw output when no template fits"},
                "timeout_secs": {"type": "integer", "description": "padrão 15, máximo 600"}
            }, "required": ["id"]}),
            "a saída nova do terminal",
            Permission::Shell,
            610,
            false,
            send_action,
            send,
        ),
        make_with(
            "terminal_close",
            "Fecha o terminal `id` e encerra o programa.",
            json!({"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}),
            "confirmação",
            Permission::Shell,
            10,
            false,
            |_, _| Ok(None),
            close,
        ),
    ]
}

/// What the approval shows: the text typed into the terminal (raw when
/// non-empty so shell policy rules see the real command). Reading only (no
/// input) needs no approval.
fn send_action(args: &Value, _: &CallCtx<'_>) -> Result<Option<Action>> {
    let what = match (opt_str(args, "secret"), args["input"].as_str()) {
        (Some(n), _) => format!("[digita o segredo `{n}` do cofre]"),
        (None, Some(i)) if !i.trim().is_empty() => i.to_string(),
        _ => return Ok(None),
    };
    // A device session: what is typed reaches a router, judged by its own
    // vendor rules, not the local shell's (`hostname CORE-X` in config mode
    // read as the harmless `hostname`). The prefix makes the policy ask, and
    // the network classifier then decides, as for `terminal_batch`.
    let id = args["id"].as_str().unwrap_or("");
    let device = terminal_meta(id).is_some_and(|m| m.0.is_some());
    if device {
        let prog = terminal_program(id).unwrap_or_else(|| "terminal".into());
        return Ok(Some(Action::Shell(format!("[{id}: {prog}] {what}"))));
    }
    Ok(Some(Action::Shell(what)))
}

fn timeout(args: &Value, default: u64, max: u64) -> Duration {
    Duration::from_secs(
        args["timeout_secs"]
            .as_u64()
            .unwrap_or(default)
            .clamp(1, max),
    )
}

fn expect(args: &Value) -> Result<Option<Regex>> {
    opt_str(args, "expect")
        .map(|p| Regex::new(p).map_err(|e| ToolError::BadArguments(format!("expect: {e}"))))
        .transpose()
}

fn crash_notices_table() -> &'static Mutex<HashMap<String, Vec<String>>> {
    static C: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn format_terminal_crash_notice(term: &Term, code: i32) -> String {
    let raw: Vec<u8> = term
        .buf
        .lock()
        .map(|b| {
            let start = b.len().saturating_sub(16_384);
            b.range(start..).copied().collect()
        })
        .unwrap_or_default();
    let mut text = clean(&raw);
    for s in &term.secrets {
        if !s.is_empty() {
            text = text.replace(s.as_str(), "[segredo]");
        }
    }
    for s in zerith_core::secrets::known_secrets() {
        if !s.is_empty() {
            text = text.replace(&s, "[segredo]");
        }
    }

    let non_empty: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let mut tail: Vec<&str> = Vec::new();
    let mut chars = 0usize;
    for l in non_empty.iter().rev().take(crate::jobs::MONITOR_LINES) {
        if chars + l.len() > crate::jobs::MONITOR_CHARS {
            break;
        }
        chars += l.len() + 1;
        tail.push(l);
    }
    tail.reverse();

    let label = term
        .meta
        .device
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&term.meta.command);
    let short: String = label.chars().take(80).collect();
    let mut out = format!(
        "[Terminal {}: {short}] encerrou com erro (exit {code}).",
        term.meta.id
    );
    if tail.is_empty() {
        out.push_str(" Sem saída capturada.");
    } else {
        out.push_str(" Últimas linhas:\n");
        out.push_str(&tail.join("\n"));
    }
    out
}

/// A session on a device (or any `ssh`/`telnet`) that was sitting at its
/// prompt, with nothing running and nothing half typed.
fn idle_device(term: &Term) -> bool {
    let m = &term.meta;
    let remote = m.device.is_some()
        || m.vendor.is_some()
        || matches!(
            m.command.split_whitespace().next(),
            Some("ssh" | "ssh.exe" | "telnet")
        );
    remote
        && term.pending.is_none()
        && !m.busy.load(Ordering::SeqCst)
        && m.last_line.lock().is_ok_and(|l| at_prompt(&l))
}

fn capture_terminal_crashes(t: &mut HashMap<String, Term>) {
    let mut queued: Vec<(String, String)> = Vec::new();
    for term in t.values() {
        let Some(session) = term.owner.as_deref() else {
            continue;
        };
        if term.meta.ephemeral || term.meta.crash_reported.load(Ordering::SeqCst) {
            continue;
        }
        let Some(code) = term.proc.exit_code() else {
            continue;
        };
        if term
            .meta
            .crash_reported
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            continue;
        }
        // A device that hung up on an idle prompt (Cisco's exec timeout) lost
        // nothing: the next command opens it again.
        if code != 0 && !idle_device(term) {
            queued.push((
                session.to_string(),
                format_terminal_crash_notice(term, code),
            ));
        }
    }
    if !queued.is_empty() {
        if let Ok(mut map) = crash_notices_table().lock() {
            for (session, msg) in queued {
                map.entry(session).or_default().push(msg);
            }
        }
    }
}

/// Sessions that have at least one unconsumed terminal crash notice.
pub(crate) fn sessions_with_terminal_crash_news() -> Vec<String> {
    {
        let mut t = lock();
        capture_terminal_crashes(&mut t);
    }
    crash_notices_table()
        .lock()
        .map(|m| {
            m.iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Drains automatic crash notices for `session` (once per terminal failure).
pub(crate) fn take_terminal_crash_notices(session: &str) -> Vec<String> {
    {
        let mut t = lock();
        capture_terminal_crashes(&mut t);
    }
    crash_notices_table()
        .lock()
        .ok()
        .and_then(|mut m| m.remove(session))
        .unwrap_or_default()
}

fn reap() {
    let mut dropped = Vec::new();
    {
        let mut t = lock();
        capture_terminal_crashes(&mut t);
        let dead: Vec<String> = t
            .iter()
            .filter_map(|(id, term)| {
                let limit = if is_tunnel(&term.meta.command) {
                    TUNNEL_IDLE_REAP
                } else {
                    IDLE_REAP
                };
                let expired = term
                    .meta
                    .last_used
                    .lock()
                    .map(|lu| lu.elapsed() >= limit)
                    .unwrap_or(false);
                (expired || !term.proc.alive() || !term.meta.alive.load(Ordering::SeqCst))
                    .then(|| id.clone())
            })
            .collect();
        for id in dead {
            if let Some(term) = t.remove(&id) {
                dropped.push(term);
            }
        }
    }
    let removed_visible = dropped.iter().any(|t| !t.meta.ephemeral);
    drop(dropped);
    if removed_visible {
        notify_changed();
    }
    // Past the reopen window a closed session is only an error message.
    let live: Vec<String> = lock().keys().cloned().collect();
    let mut r = remembered();
    let before = r.len();
    r.retain(|id, r| live.contains(id) || r.last_used.is_recent());
    let dropped = r.len() != before;
    save_remembered(&r, dropped);
}

pub(crate) struct OpenSpec<'a> {
    pub command: &'a str,
    pub cwd: &'a std::path::Path,
    pub expect: Option<&'a Regex>,
    pub timeout_dur: Duration,
    pub auto_page: bool,
    pub secrets: Vec<String>,
    pub vendor: Option<String>,
    pub device: Option<String>,
    pub host: Option<String>,
    pub role: Option<String>,
    pub client: Option<String>,
    pub vpn: Option<String>,
    pub transport: Option<String>,
    /// `net_connect` only: the device endpoint (transport, host, port, user,
    /// jump host, client, VPN, vendor). A later `net_connect` with the same
    /// key reuses the session (see [`live_device_session`]).
    pub login_key: Option<String>,
    /// True for internal short-lived probes/live summaries hidden from UI/history.
    pub ephemeral: bool,
}

/// A `net_connect` terminal of this conversation opened with the same
/// `login_key` (see [`OpenSpec::login_key`]), still running and answering
/// an Enter with a prompt: its id and what the Enter brought back (the
/// prompt shows the CLI mode it was left in). Only a session whose last
/// read ended at a prompt gets the Enter: one left at `[confirm]` or
/// `Password:` would take it as the answer. One in use by another call is
/// out of the table and is not taken. Idea from OpenSSH `ControlMaster` /
/// `ControlPersist` and the per-host connection of netmiko / scrapli /
/// Nornir: one session per device, kept between tasks.
/// Whether the conversation running `exec` may type in terminal `id`.
pub(crate) fn usable_by(id: &str, exec: &Exec<'_>) -> bool {
    let me = exec.host.session();
    meta_table()
        .lock()
        .is_ok_and(|m| m.get(id).is_none_or(|t| t.owner.is_none() || t.owner == me))
}

pub(crate) fn live_device_session(login_key: &str, exec: &Exec<'_>) -> Option<(String, String)> {
    reap();
    let owner = exec.host.session();
    let ids: Vec<String> = lock()
        .iter()
        .filter(|(_, t)| {
            t.owner == owner
                && t.meta.login_key.as_deref() == Some(login_key)
                && t.meta.last_line.lock().is_ok_and(|l| at_prompt(&l))
        })
        .map(|(id, _)| id.clone())
        .collect();
    ids.into_iter().find_map(|id| {
        let (out, alive) = send_session_command(
            "net_connect",
            &id,
            Some(""),
            None,
            true,
            None,
            Duration::from_secs(3),
            false,
            exec,
        )
        .ok()?;
        let last = out.lines().last().unwrap_or("");
        (alive && at_prompt(last)).then_some((id, out))
    })
}

/// `line` is a CLI prompt waiting for a command: not a question
/// (`Password:`, `Continue? [Y/N]`, `Proceed with reload? [confirm]`) nor
/// one of the reader's notes (`[sem saída ainda; ...]`, unlike `[HW]`).
fn at_prompt(line: &str) -> bool {
    let l = line.trim();
    let low = l.to_ascii_lowercase();
    let note = l.starts_with('[') && l.ends_with(']') && l.contains(' ');
    looks_like_prompt(l)
        && !l.ends_with(':')
        && !l.contains('?')
        && !low.contains("y/n")
        && !low.ends_with("[confirm]")
        && !note
}

pub(crate) fn open_with_meta(
    spec: OpenSpec<'_>,
    exec: &Exec<'_>,
) -> Result<(String, String, bool)> {
    ensure_reaper();
    reap();
    {
        let t = lock();
        if t.len() >= MAX_OPEN {
            return Err(ToolError::Failed(format!(
                "já há {MAX_OPEN} terminais abertos; feche um com terminal_close ({})",
                open_list(&t, exec.host.session().as_deref())
            )));
        }
    }
    let spawned = spawn(spec.command, spec.cwd)
        .map_err(|e| ToolError::Failed(format!("não abriu `{}`: {e}", spec.command)))?;
    open_with_spawned(spec, spawned, exec)
}

pub(crate) fn open_native_ssh(
    spec: OpenSpec<'_>,
    native: crate::network::ssh_native::NativeSshStream,
    exec: &Exec<'_>,
) -> Result<(String, String, bool)> {
    ensure_reaper();
    reap();
    {
        let t = lock();
        if t.len() >= MAX_OPEN {
            return Err(ToolError::Failed(format!(
                "já há {MAX_OPEN} terminais abertos; feche um com terminal_close ({})",
                open_list(&t, exec.host.session().as_deref())
            )));
        }
    }
    let spawned: Spawned = (
        Proc::Ssh {
            alive: native.alive,
            exit_code: native.exit_code,
            shutdown: Some(native.shutdown),
        },
        native.writer,
        native.reader,
    );
    let (id, mut text, alive) = open_with_spawned(spec, spawned, exec)?;
    if let Some(note) = native.banner_note {
        if !note.trim().is_empty() && !text.contains(note.trim()) {
            text = if text.is_empty() {
                note
            } else {
                format!("{note}\n{text}")
            };
        }
    }
    Ok((id, text, alive))
}

fn open_with_spawned(
    spec: OpenSpec<'_>,
    spawned: Spawned,
    exec: &Exec<'_>,
) -> Result<(String, String, bool)> {
    let (proc, input_w, mut out) = spawned;
    let buf = Arc::new(Mutex::new(VecDeque::new()));
    let fill = buf.clone();
    let alive = Arc::new(AtomicBool::new(true));
    let alive_reader = alive.clone();
    let ephemeral_reader = spec.ephemeral;
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = out.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let mut v = fill.lock().unwrap_or_else(|e| e.into_inner());
            v.extend(&chunk[..n]);
            let overflow = v.len().saturating_sub(BUF_CAP);
            if overflow > 0 {
                v.drain(..overflow);
            }
        }
        alive_reader.store(false, Ordering::SeqCst);
        if !ephemeral_reader {
            notify_changed();
        }
    });
    if spec.vendor.is_some() {
        crate::textfsm::warm();
    }
    // Loads `terminals.json` first, so `NEXT_TERM` starts past its ids.
    drop(remembered());
    let id = format!("term-{}", NEXT_TERM.fetch_add(1, Ordering::Relaxed));
    let input = Arc::new(Mutex::new(input_w));
    let last_used = Arc::new(Mutex::new(Instant::now()));
    let busy = Arc::new(AtomicBool::new(true));
    let meta = TermMeta {
        id: id.clone(),
        command: spec.command.to_string(),
        vendor: spec.vendor,
        device: spec.device,
        host: spec.host,
        role: spec.role,
        client: spec.client,
        vpn: spec.vpn,
        transport: spec.transport,
        login_key: spec.login_key,
        owner: exec.host.session(),
        buf: buf.clone(),
        input: input.clone(),
        last_used,
        alive,
        busy,
        prompt: Arc::default(),
        last_line: Arc::default(),
        ephemeral: spec.ephemeral,
        crash_reported: Arc::default(),
    };
    if let Ok(mut m) = meta_table().lock() {
        m.insert(id.clone(), meta.clone());
    }
    if !meta.ephemeral {
        remembered().insert(
            id.clone(),
            Remembered {
                owner: exec.host.session(),
                command: meta.command.clone(),
                vendor: meta.vendor.clone(),
                device: meta.device.clone(),
                role: meta.role.clone(),
                reopen: None,
                last_used: LastUsed::Live(meta.last_used.clone()),
            },
        );
        notify_changed();
    }
    let term = Term {
        meta: meta.clone(),
        owner: exec.host.session(),
        input,
        buf,
        proc,
        secrets: spec.secrets,
        pending: None,
    };
    let deadline = exec.deadline.min(Instant::now() + spec.timeout_dur);
    let (text, note) = collect(
        "terminal_open",
        &term,
        spec.expect,
        deadline,
        spec.auto_page,
        None,
        false,
        exec,
    );
    let text = with_note(text, note);
    term.meta.busy.store(false, Ordering::SeqCst);
    if let Ok(mut u) = term.meta.last_used.lock() {
        *u = Instant::now();
    }
    let still_alive = term.proc.alive() && term.meta.alive.load(Ordering::SeqCst);
    if still_alive {
        lock().insert(id.clone(), term);
    }
    if !meta.ephemeral {
        notify_changed();
    }
    Ok((id, text, still_alive))
}

fn open(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    if ctx.policy.preset.sandbox == zerith_security::Sandbox::ReadOnly {
        return Err(ToolError::Denied(
            "terminal bloqueado no sandbox somente-leitura".into(),
        ));
    }
    let command = str_arg(args, "command")?;
    exec.host.before_shell(command, ctx.workspace);
    let re = expect(args)?;
    let auto_page = args["auto_page"].as_bool().unwrap_or(true);
    let (id, text, alive) = open_with_meta(
        OpenSpec {
            command,
            cwd: ctx.workspace,
            expect: re.as_ref(),
            timeout_dur: timeout(args, 20, 120),
            auto_page,
            secrets: Vec::new(),
            vendor: None,
            device: None,
            host: None,
            role: None,
            client: None,
            vpn: None,
            transport: None,
            login_key: None,
            ephemeral: false,
        },
        exec,
    )?;
    Ok(format!(
        "{id} ({command}){}\n{text}",
        if alive {
            ""
        } else {
            " — o programa já encerrou"
        }
    ))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn send_session_command(
    tool_name: &str,
    id: &str,
    input_str: Option<&str>,
    secret_val: Option<String>,
    enter: bool,
    re: Option<&Regex>,
    timeout_dur: Duration,
    auto_page: bool,
    exec: &Exec<'_>,
) -> Result<(String, bool)> {
    send_session_command_with(
        tool_name,
        id,
        input_str,
        secret_val,
        enter,
        re,
        timeout_dur,
        auto_page,
        false,
        exec,
    )
}

/// `send_session_command`, plus `batch`: at the deadline the running command
/// gets `q`/Ctrl+C so the session is back at a prompt (the batch moves on to
/// its next command instead of typing into a monitor); an end marker is
/// typed after it (`sync_end`), so late output stays with its command; the
/// echo and the closing prompt are left out (the batch header has the
/// command).
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_session_command_with(
    tool_name: &str,
    id: &str,
    input_str: Option<&str>,
    secret_val: Option<String>,
    enter: bool,
    re: Option<&Regex>,
    timeout_dur: Duration,
    auto_page: bool,
    batch: bool,
    exec: &Exec<'_>,
) -> Result<(String, bool)> {
    let started = Instant::now();
    // `?` without Enter only asks the CLI for help: nothing was run, so
    // there is nothing to wait for.
    let help_only = !enter && input_str.is_some_and(|i| i.ends_with('?'));
    let typed_cmd = input_str.filter(|_| secret_val.is_none() && !help_only);
    let mut t = {
        let mut table = lock();
        let Some(t) = table.remove(id) else {
            drop(table);
            return Err(ToolError::Failed(missing_terminal(
                id,
                exec.host.session().as_deref(),
            )));
        };
        if t.owner.is_some() && t.owner != exec.host.session() {
            let err = format!("terminal {id} é de outra conversa");
            table.insert(id.to_string(), t);
            return Err(ToolError::Failed(err));
        }
        t
    };
    let mut late = None;
    if let Some(running) = t.pending.clone() {
        let typed = input_str.is_some() || secret_val.is_some();
        if back_at_rest(&t) {
            t.pending = None;
            // The rest of that command's output goes out ahead of the new
            // one; a plain read picks it up by itself.
            if typed {
                late = Some((running, drain_output(&t)));
            }
        } else if typed && !input_str.is_some_and(is_single_key) {
            let alive = t.proc.alive() && t.meta.alive.load(Ordering::SeqCst);
            lock().insert(id.to_string(), t);
            return Ok((
                format!(
                    "[não enviado pelo Zerith: `{running}` ainda está em execução neste \
                     equipamento; acompanhe com terminal_send sem input até o prompt voltar]"
                ),
                alive,
            ));
        }
    }
    t.meta.busy.store(true, Ordering::SeqCst);
    notify_changed();
    let mut data = String::new();
    if let Some(v) = secret_val {
        data.push_str(&v);
        t.secrets.push(v);
    } else if let Some(i) = input_str {
        data.push_str(i);
    }
    let typed = !data.is_empty() || input_str.is_some();
    if typed && enter {
        data.push('\r');
    }
    if !data.is_empty() {
        let write_res = t
            .input
            .lock()
            .map_err(|e| ToolError::Failed(format!("terminal {id} travado: {e}")))
            .and_then(|mut w| {
                w.write_all(data.as_bytes())
                    .and_then(|_| w.flush())
                    .map_err(|e| ToolError::Failed(format!("terminal {id} fechado: {e}")))
            });
        write_res?;
    }
    let deadline = exec.deadline.min(Instant::now() + timeout_dur);
    let (mut text, mut note) = collect(
        tool_name, &t, re, deadline, auto_page, typed_cmd, batch, exec,
    );
    let held = note
        .as_deref()
        .is_some_and(|n| n.starts_with(STILL_RUNNING_NOTE));
    let hold = typed_cmd.is_some_and(|c| must_finish(&t, c));
    if held {
        let running = t.pending.take().or_else(|| typed_cmd.map(shown_command));
        t.pending = Some(running.unwrap_or_default());
    } else {
        t.pending = None;
    }
    if batch {
        let prompt = session_prompt(&t);
        // Whether the prompt is already in what was read.
        let back = text.lines().last().is_some_and(|l| {
            prompt
                .as_ref()
                .map_or(looks_like_prompt(&text), |re| re.is_match(l.trim()))
        });
        text = without_echo(&without_prompt_tail(&text, prompt.as_ref()), typed_cmd);
        // The program asks something (`Password:`, `[y/N]?`): no marker.
        let asking = text
            .lines()
            .last()
            .is_some_and(|l| l.trim_end().ends_with([':', '?']));
        // No marker is typed at a command that is still running, nor into
        // the program it left open (`python3`, `mysql`): a command that had
        // to finish ended on a prompt, and not on this device's.
        let synced = if held || hold && !back {
            None
        } else {
            sync_end(&t, note.is_some(), back, asking, hold, deadline, exec)
        };
        if let Some((late, synced)) = synced {
            let late = without_prompt_tail(&late, prompt.as_ref());
            if !late.is_empty() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&late);
            }
            match synced {
                Synced::Clean => {}
                Synced::AfterStop => {
                    note.get_or_insert_with(|| Stop::Timeout(started).note(0));
                }
                Synced::Lost => {
                    note = Some(match note {
                        Some(n) => format!("{n}\n{UNSYNCED_NOTE}"),
                        None => UNSYNCED_NOTE.into(),
                    })
                }
            }
        }
    }
    // Where the management address lives and what went down, for the
    // approval of the next change.
    crate::network::impact::observe(
        id,
        t.meta.vendor.as_deref(),
        t.meta.host.as_deref(),
        t.meta.device.as_deref(),
        typed_cmd.filter(|_| !held),
        &text,
    );
    let mut text = with_note(text, note);
    if let Some((running, earlier)) = late.filter(|(_, out)| !out.trim().is_empty()) {
        text = format!(
            "[saída de `{running}` que chegou depois]\n{}\n{text}",
            earlier.trim_end()
        );
    }
    t.meta.busy.store(false, Ordering::SeqCst);
    if let Ok(mut u) = t.meta.last_used.lock() {
        *u = Instant::now();
    }
    let alive = t.proc.alive() && t.meta.alive.load(Ordering::SeqCst);
    if alive {
        lock().insert(id.to_string(), t);
    }
    notify_changed();
    Ok((text, alive))
}

fn send(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let id = str_arg(args, "id")?;
    let re = expect(args)?;
    let reopened = crate::network::reopen_if_dropped(id, ctx, exec)?.unwrap_or_default();
    let auto_page = args["auto_page"].as_bool().unwrap_or(true);
    let enter = args["enter"].as_bool().unwrap_or(true);
    // The vault read happens before the session is taken: an unknown name
    // must not leave the session out of the table.
    let secret = opt_str(args, "secret")
        .map(|n| {
            zerith_core::secrets::get_secret(n).map_err(|e| {
                ToolError::Failed(format!(
                    "segredo `{n}` não está no cofre ({e}); peça ao usuário: zerith secret set {n}"
                ))
            })
        })
        .transpose()?;
    // A device session (net_connect) knows its vendor: commands that never
    // end get their stop parameter, or are refused, before being typed.
    let vendor = terminal_meta(id)
        .and_then(|(v, _, _)| v)
        .and_then(|v| crate::network::Vendor::parse(&v));
    let (input, adjusted) = match (args["input"].as_str(), vendor) {
        (Some(i), Some(v)) if enter && secret.is_none() && !i.trim().is_empty() => {
            match crate::network::prepare_network_command(v, i) {
                Ok((c, n)) => (Some(c), n),
                Err(why) => return Ok(format!("{id}\n[não enviado pelo Zerith: {why}]")),
            }
        }
        (i, _) => (i.map(str::to_string), None),
    };
    // `parse`: the command is read as a batch reads it (no echo, no closing
    // prompt, stopped at the deadline), so the template sees only its output.
    let parse = args["parse"].as_bool() == Some(true)
        && secret.is_none()
        && input.as_deref().is_some_and(|i| !i.trim().is_empty());
    let (text, alive) = send_session_command_with(
        "terminal_send",
        id,
        input.as_deref(),
        secret,
        enter,
        re.as_ref(),
        timeout(args, 15, 600),
        auto_page,
        parse,
        exec,
    )?;
    let mut note = adjusted.map(|n| format!("{n}\n")).unwrap_or_default();
    // A device session: remember what it refused, and say so on a repeat.
    if let (Some(cmd), Some(_)) = (input.as_deref(), vendor) {
        if let Some(why) = crate::network::has_cli_error(&text) {
            if let Some(before) = crate::network::refused_before(id, cmd) {
                note.push_str(&format!(
                    "[repetido: um equipamento deste fabricante já recusou este comando ({before}); \
                     consulte a skill do fabricante ou troque o comando em vez de reenviar]\n"
                ));
            }
            crate::network::remember_refused(id, cmd, why);
        } else {
            crate::network::forget_refused(id, cmd);
        }
    }
    let text = match args["input"].as_str().filter(|_| parse) {
        Some(typed) => crate::textfsm::render(vendor.unwrap_or_default().as_str(), typed, &text),
        None => text,
    };
    Ok(format!(
        "{reopened}{id}{}\n{note}{text}",
        if alive {
            ""
        } else {
            " — o programa encerrou; sessão fechada"
        }
    ))
}

fn close(args: &Value, _: &CallCtx<'_>, _: &Exec<'_>) -> Result<String> {
    let id = str_arg(args, "id")?;
    close_terminal(id)
        .map(|()| format!("{id} fechado"))
        .map_err(ToolError::Failed)
}

/// Waits for the program to settle, then hands over (and drops) everything
/// unread. Settled: the `expect` pattern showed up, or the output went quiet
/// on what looks like a prompt, or quiet for 2 s.
///
/// Output that never settles (monitor footer, a block repeating, too many
/// bytes, too many pages) is stopped with `q`/Ctrl+C and condensed. `cmd`
/// is what was typed: a monitor footer on a command with `count=`,
/// `duration=` or `once` is left to finish. `interrupt_on_timeout` (batch):
/// at the deadline the command is stopped too, so the next one finds a prompt.
#[allow(clippy::too_many_arguments)]
fn collect(
    tool: &str,
    t: &Term,
    expect: Option<&Regex>,
    deadline: Instant,
    auto_page: bool,
    cmd: Option<&str>,
    interrupt_on_timeout: bool,
    exec: &Exec<'_>,
) -> (String, Option<String>) {
    let len = || t.buf.lock().map(|b| b.len()).unwrap_or(0);
    let (mut last, mut changed) = (len(), Instant::now());
    let (mut progress_at, mut last_emit) = (0usize, Instant::now());
    let (mut pages, mut page_at) = (0usize, 0usize);
    let started = Instant::now();
    let watch_footer = !cmd.is_some_and(has_stop_param);
    let mut footer_at: Option<Instant> = None;
    // A prompt only ends the read once the device echoed what was typed:
    // RouterOS redraws the prompt in the middle of its own echo
    // (`/ip fir[admin@MK] > /ip firewall filter print`), and stopping there
    // handed each command the output of the one before, while the next
    // command got typed into the pager. No echo seen: a prompt needs 600 ms
    // of quiet. Idea from Hermes Agent's `terminal_tool.py` (MIT), which
    // waits on a known prompt instead of a fixed sleep.
    // Only a read may be cut short or taken as finished on silence alone: a
    // save or an upgrade goes quiet for longer than any pause, and what is
    // typed or interrupted then lands on a busy device.
    let hold = t.pending.is_some() || cmd.is_some_and(|c| must_finish(t, c));
    let (mut question, mut percent, mut waiting) = (false, false, false);
    let mut saving = false;
    let echo = cmd.map(echo_tail).filter(|e| !e.is_empty());
    let mut echo_seen = echo.is_none();
    let strict = session_prompt(t);
    let mut analyzed = false;
    let mut pager_like = false;
    let mut strict_hit: Option<bool> = None;
    let mut has_newline = false;
    let mut prompt_like = false;
    let mut expect_hit = false;
    let mut monitor: Option<&'static [u8]> = None;
    let mut repeating_hit = false;
    let note = loop {
        std::thread::sleep(Duration::from_millis(12));
        let now = len();
        let buf_changed = now != last || !analyzed;
        if now != last {
            (last, changed) = (now, Instant::now());
        }
        if now > progress_at && last_emit.elapsed() >= Duration::from_millis(250) {
            if now.saturating_sub(progress_at) > LOOP_TAIL_BYTES {
                progress_at = now - LOOP_TAIL_BYTES;
            }
            let chunk_bytes: Vec<u8> = t
                .buf
                .lock()
                .map(|b| {
                    let start = progress_at.min(b.len());
                    let end = b.len().min(start + 1024);
                    b.range(start..end).copied().collect()
                })
                .unwrap_or_default();
            if !chunk_bytes.is_empty() {
                progress_at = (progress_at + chunk_bytes.len()).min(now);
                let mut text = clean(&chunk_bytes);
                for s in &t.secrets {
                    text = text.replace(s.as_str(), "[segredo]");
                }
                // A streamed `show run` / `/export` carries communities, keys
                // and PPP secrets that were never typed here; the final result
                // is redacted, the live view must be too.
                let text = zerith_security::redact(&text);
                if !text.is_empty() {
                    exec.host.sink().push(crate::HostEvent::ToolProgress {
                        tool: tool.to_string(),
                        chunk: text,
                    });
                }
            }
            last_emit = Instant::now();
        }
        let quiet = changed.elapsed();
        if buf_changed {
            let tail_bytes: Vec<u8> = t
                .buf
                .lock()
                .map(|b| {
                    let start = b.len().saturating_sub(LOOP_TAIL_BYTES);
                    b.range(start..).copied().collect()
                })
                .unwrap_or_default();
            let tail_clean = clean(&tail_bytes);
            pager_like = looks_like_pager(&tail_clean);
            if auto_page && pages < MAX_AUTO_PAGES && now > page_at && pager_like {
                if let Ok(mut w) = t.input.lock() {
                    if w.write_all(b" ").and_then(|_| w.flush()).is_ok() {
                        pages += 1;
                        page_at = now;
                        changed = Instant::now();
                        analyzed = true;
                        continue;
                    }
                }
            }
            if !echo_seen {
                let head: Vec<u8> = t
                    .buf
                    .lock()
                    .map(|b| b.range(..b.len().min(ECHO_SCAN_BYTES)).copied().collect())
                    .unwrap_or_default();
                echo_seen = echo.as_deref().is_some_and(|e| clean(&head).contains(e));
            }
            strict_hit = strict.as_ref().map(|re| {
                !tail_bytes.ends_with(b"\n")
                    && tail_clean.lines().last().is_some_and(|l| re.is_match(l))
            });
            has_newline = tail_clean.contains('\n');
            prompt_like = looks_like_prompt(&tail_clean);
            let last_line = tail_clean.lines().rev().find(|l| !l.trim().is_empty());
            question = last_line.is_some_and(is_question);
            percent = last_line.is_some_and(is_progress);
            saving = hold && save_running(&tail_clean);
            // `>>> `, `mysql> `, `postgres=# `: a cursor left after a prompt.
            waiting = [&b"> "[..], b"# ", b"$ "]
                .iter()
                .any(|end| tail_bytes.ends_with(end));
            expect_hit = expect.is_some_and(|re| re.is_match(&tail_clean));
            monitor = monitor_key(&tail_clean);
            repeating_hit = !prompt_like && repeating_tail(&tail_clean).is_some();
            analyzed = true;
        }
        let pager_waiting = auto_page && pages < MAX_AUTO_PAGES && pager_like;
        // The vendor's own prompt alone on the last line, after the echo:
        // the command is over, no need to wait for quiet (30 ms only so a
        // line split by the network is not taken for one). The redrawn
        // prompt inside an echo (`/ip fir[admin@MK] >`) is not alone.
        let at_vendor_prompt =
            echo_seen && strict_hit == Some(true) && quiet >= Duration::from_millis(30);
        // Anything else that ends like a prompt waits a little for quiet;
        // longer before the echo, or when it is not the vendor's shape.
        let prompt_settle = match (echo_seen && strict_hit != Some(false), has_newline) {
            (false, _) => Duration::from_millis(600),
            (true, true) => Duration::from_millis(80),
            (true, false) => Duration::from_millis(120),
        };
        // A monitor footer keeps output flowing, so "quiet for 2 s" never
        // comes and the footer is not a prompt.
        let done = !pager_waiting
            && match expect {
                Some(_) => expect_hit,
                None if hold => {
                    // A prompt the pattern misses (a new hostname) is
                    // accepted only after a long silence.
                    let unsure = if strict.is_some() {
                        HOLD_SETTLE
                    } else {
                        prompt_settle
                    };
                    now > 0
                        && !saving
                        && (at_vendor_prompt
                            // Alone on the last line, the echo not found.
                            || strict_hit == Some(true) && quiet >= Duration::from_millis(600)
                            || question && quiet >= Duration::from_millis(600)
                            || waiting && quiet >= Duration::from_secs(1)
                            || prompt_like && !percent && quiet >= unsure)
                }
                None => {
                    now > 0
                        && (at_vendor_prompt
                            || quiet >= Duration::from_secs(2) && monitor.is_none()
                            || (quiet >= prompt_settle && prompt_like))
                }
            };
        if done {
            break None;
        }
        // Never-ending output: stop the command instead of waiting for a
        // prompt that won't come (RouterOS `/ip route check` filled 12k lines
        // in 86 s). Footer: the first frame is drawn, give it 2 s to settle.
        if monitor.is_some() && watch_footer {
            let seen = *footer_at.get_or_insert_with(Instant::now);
            if seen.elapsed() >= Duration::from_secs(2) {
                break Some(Err(stop_continuous(t, monitor, Stop::Monitor)));
            }
        }
        // Progress lines of an upgrade repeat too.
        if repeating_hit && !hold {
            break Some(Err(stop_continuous(t, monitor, Stop::Monitor)));
        }
        if now >= MAX_CMD_BYTES {
            break Some(Err(stop_continuous(t, monitor, Stop::Bytes)));
        }
        if auto_page && pages >= MAX_AUTO_PAGES && pager_like {
            break Some(Err(stop_continuous(t, Some(b"q"), Stop::Pages)));
        }
        if !t.proc.alive() || !t.meta.alive.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
            break Some(Ok("[o programa encerrou]".to_string()));
        }
        let at_rest = !saving
            && (strict_hit == Some(true)
                || question
                || waiting
                || strict.is_none() && prompt_like && !percent);
        let unfinished = hold && !at_rest;
        if exec.cancel.is_cancelled() {
            break Some(Ok(if unfinished {
                still_running(t, cmd, started)
            } else {
                "[cancelado; a sessão continua aberta]".into()
            }));
        }
        if Instant::now() >= deadline {
            if unfinished {
                break Some(Ok(still_running(t, cmd, started)));
            }
            if interrupt_on_timeout && now > 0 {
                break Some(Err(stop_continuous(t, monitor, Stop::Timeout(started))));
            }
            break Some(Ok(match expect {
                Some(re) => format!(
                    "[tempo esgotado esperando /{}/; a sessão continua aberta]",
                    re.as_str()
                ),
                None if now == 0 => "[sem saída ainda; a sessão continua aberta — chame \
                                     terminal_send sem input para ler de novo]"
                    .into(),
                None => {
                    "[ainda chegando saída; chame terminal_send sem input para ler o resto]".into()
                }
            }));
        }
    };
    let raw: Vec<u8> = {
        let mut guard = t.buf.lock().unwrap_or_else(|e| e.into_inner());
        let drained: Vec<u8> = guard.drain(..).collect();
        if guard.capacity() > BUF_SHRINK_THRESHOLD {
            guard.shrink_to(BUF_SHRINK_THRESHOLD);
        }
        drained
    };
    let mut text = clean(&raw);
    for s in &t.secrets {
        text = text.replace(s.as_str(), "[segredo]");
    }
    // Nothing back is not "at a prompt": a command may still be answering.
    if let Ok(mut g) = t.meta.last_line.lock() {
        *g = text.lines().last().unwrap_or("").trim().to_string();
    }
    let note = note.map(|n| match n {
        Ok(n) => n,
        Err(stop) => {
            let (short, runs) = condense_continuous(&text);
            text = short;
            stop.note(runs)
        }
    });
    let paged = (pages > 0).then(|| format!("{PAGED_NOTE} {pages} páginas]"));
    let note = match (paged, note) {
        (Some(p), Some(n)) => Some(format!("{p}\n{n}")),
        (p, n) => p.or(n),
    };
    (text, note)
}

/// Start of the note for a command left running past its deadline. It opens
/// like the other timeout notes so a half-read backup is refused too.
pub(crate) const STILL_RUNNING_NOTE: &str = "[tempo esgotado, ainda em execução:";
/// Silence after which a prompt-like line the vendor pattern does not match
/// still ends a command that must finish.
const HOLD_SETTLE: Duration = Duration::from_secs(5);

/// Whether `cmd` on this session has to run to its end: a device session and
/// a command not known to only read.
fn must_finish(t: &Term, cmd: &str) -> bool {
    !cmd.trim().is_empty()
        // Ctrl+U after a `?` edits the line: nothing is left running by it.
        && !cmd.chars().all(char::is_control)
        && t.meta
            .vendor
            .as_deref()
            .and_then(crate::network::Vendor::parse)
            .is_some_and(|v| !crate::network::interruptible(v, cmd))
}

/// The last line asks for something, so the next move is the operator's.
fn is_question(line: &str) -> bool {
    let l = line.trim_end().to_ascii_lowercase();
    l.ends_with([':', '?'])
        || ["y/n", "yes/no", "<return>", "press any key"]
            .iter()
            .any(|q| l.contains(q))
}

/// Parks prints its prompt before the save is over: `Building Configuration`
/// comes, the prompt returns, and `Configuration saved` only seconds later.
fn save_running(text: &str) -> bool {
    text.rfind("%SYS-6-BUILDCFG")
        .is_some_and(|i| !text[i..].contains("Configuration saved"))
}

/// `40%` ends like a prompt; Huawei's `%%` is one.
fn is_progress(line: &str) -> bool {
    let l = line.trim_end();
    l.ends_with('%') && !l.ends_with("%%")
}

/// One key (`q`, `y`, space) or control characters: answering or stopping
/// what runs, not a new command.
fn is_single_key(input: &str) -> bool {
    input.chars().count() == 1 || !input.is_empty() && input.chars().all(char::is_control)
}

/// Whether the command left running has come back to a prompt or a question.
fn back_at_rest(t: &Term) -> bool {
    let tail: Vec<u8> = t
        .buf
        .lock()
        .map(|b| b.range(b.len().saturating_sub(512)..).copied().collect())
        .unwrap_or_default();
    let text = clean(&tail);
    let Some(last) = text.lines().rev().find(|l| !l.trim().is_empty()) else {
        return false;
    };
    !save_running(&text)
        && (session_prompt(t).is_some_and(|re| re.is_match(last))
            || is_question(last)
            || looks_like_prompt(&text) && !is_progress(last))
}

/// Output waiting in the session, without the closing prompt.
fn drain_output(t: &Term) -> String {
    let raw: Vec<u8> = t
        .buf
        .lock()
        .map(|mut b| b.drain(..).collect())
        .unwrap_or_default();
    let mut text = clean(&raw);
    for s in &t.secrets {
        text = text.replace(s.as_str(), "[segredo]");
    }
    without_prompt_tail(&text, session_prompt(t).as_ref())
}

fn shown_command(cmd: &str) -> String {
    zerith_security::redact(cmd.trim())
}

fn still_running(t: &Term, cmd: Option<&str>, started: Instant) -> String {
    let running = t
        .pending
        .clone()
        .or_else(|| cmd.map(shown_command))
        .unwrap_or_default();
    format!(
        "{STILL_RUNNING_NOTE} `{running}` não voltou ao prompt em {}s e não foi interrompido; \
         não envie outro comando, acompanhe com terminal_send sem input; para encerrar de \
         propósito, mande só Ctrl+C (input \"\\u0003\")]",
        started.elapsed().as_secs()
    )
}

/// Output with the reader's note (`[tempo esgotado…]`) on its own last line.
fn with_note(text: String, note: Option<String>) -> String {
    match note {
        Some(n) if text.is_empty() => n,
        Some(n) => format!("{text}\n{n}"),
        None => text,
    }
}

/// Batch command whose end marker never came back (the batch stops there).
pub(crate) const UNSYNCED_NOTE: &str =
    "[o equipamento não respondeu ao marcador de fim nem a q/Ctrl+C: a \
                             saída deste comando pode continuar no próximo]";

/// How the batch's end marker went (see [`sync_end`]).
enum Synced {
    /// Came back on the first try.
    Clean,
    /// Came back only after `q`/Ctrl+C.
    AfterStop,
    /// Never came back.
    Lost,
}

/// End marker for one batch command: a cheap read-only command and the
/// line it prints, which nothing else prints (the echo has the quotes or
/// `echo`). RouterOS `:put` writes its argument to the console and changes
/// no configuration (the `read` policy allows every console command that
/// does not change it). Cisco/Huawei/Junos/FortiOS exec modes have no echo
/// command: `None`, the prompt heuristic stays.
fn end_marker(vendor: &str, n: u64) -> Option<(String, String)> {
    let mark = format!("__ZB_END_{n}__");
    let cmd = crate::network::Vendor::parse(vendor)?.end_marker_cmd(&mark)?;
    Some((cmd, mark))
}

/// After a batch command: types an end marker and keeps reading until its
/// line comes back, so whatever the command still prints (a slow
/// `connection print` that answered after a 2 s silence or after the
/// deadline) stays with it and the next command starts on a clean session.
/// Waits until the command's `deadline` (3 s when it was already stopped),
/// then `q` + Ctrl+C, a new marker and 5 s more. Vendors without a marker:
/// after a stop only, waits up to 3 s for the prompt. Nothing is typed when
/// the output ends on a question (`Password:`, `[y/N]?`): the marker would
/// be the answer. Returns the late output (markers out) and how it went;
/// `None` when there was nothing to wait for.
// Idea from netmiko's `send_command` (MIT), which reads until a known
// pattern instead of trusting the prompt, and from pexpect's sentinel.
fn sync_end(
    t: &Term,
    stopped: bool,
    back: bool,
    asking: bool,
    hold: bool,
    deadline: Instant,
    exec: &Exec<'_>,
) -> Option<(String, Synced)> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let vendor = t.meta.vendor.as_deref()?;
    let alive = || t.proc.alive() && t.meta.alive.load(Ordering::SeqCst);
    if asking || exec.cancel.is_cancelled() || !alive() {
        return None;
    }
    let send = |k: &[u8]| {
        if let Ok(mut w) = t.input.lock() {
            let _ = w.write_all(k).and_then(|_| w.flush());
        }
    };
    let seen = || {
        let raw: Vec<u8> = t
            .buf
            .lock()
            .map(|b| b.iter().copied().collect())
            .unwrap_or_default();
        clean(&raw)
    };
    let take = |upto: Option<usize>| {
        let raw: Vec<u8> = t
            .buf
            .lock()
            .map(|mut b| b.drain(..).collect())
            .unwrap_or_default();
        let mut s = clean(&raw);
        for x in &t.secrets {
            s = s.replace(x.as_str(), "[segredo]");
        }
        s.lines()
            .take(upto.unwrap_or(usize::MAX))
            .filter(|l| !l.contains("__ZB_END_"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let prompt = session_prompt(t);
    if end_marker(vendor, 0).is_none() {
        if !stopped || back {
            return None;
        }
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until && alive() {
            std::thread::sleep(Duration::from_millis(50));
            let s = seen();
            let last = s.lines().last().unwrap_or("");
            if prompt
                .as_ref()
                .map_or(looks_like_prompt(&s), |re| re.is_match(last))
            {
                return Some((take(None), Synced::Clean));
            }
        }
        // No prompt after the stop: the next command would be typed blind.
        let how = if alive() { Synced::Lost } else { Synced::Clean };
        return Some((take(None), how));
    }
    let first_wait = if stopped {
        Instant::now() + Duration::from_secs(3)
    } else {
        deadline.max(Instant::now() + Duration::from_secs(2))
    };
    // The second round types `q` and Ctrl+C: never at a command that must
    // finish.
    for round in 0..if hold { 1 } else { 2 } {
        if round == 1 {
            if !alive() {
                break;
            }
            send(b"q");
            std::thread::sleep(Duration::from_millis(100));
            send(b"\x03");
        }
        let (cmd, mark) = end_marker(vendor, NEXT.fetch_add(1, Ordering::Relaxed))?;
        send(format!("{cmd}\r").as_bytes());
        let until = if round == 0 {
            first_wait
        } else {
            Instant::now() + Duration::from_secs(5)
        };
        let (mut size, mut changed) = (0usize, Instant::now());
        while Instant::now() < until && alive() && !exec.cancel.is_cancelled() {
            std::thread::sleep(Duration::from_millis(12));
            let s = seen();
            if s.len() != size {
                (size, changed) = (s.len(), Instant::now());
            }
            // Only the last marker typed: an earlier one may come back
            // before what `q`/Ctrl+C left on the screen.
            let lines: Vec<&str> = s.lines().collect();
            let Some(at) = lines.iter().rposition(|l| l.trim() == mark) else {
                // Echoed, answered and back at the prompt without the
                // marker line (`:put` refused): it will not come.
                let echoed = s.lines().any(|l| l.contains(&mark));
                let last = s.lines().last().unwrap_or("");
                let at_prompt = prompt
                    .as_ref()
                    .map_or(looks_like_prompt(&s), |re| re.is_match(last));
                if echoed && at_prompt && changed.elapsed() >= Duration::from_secs(1) {
                    return Some((take(None), Synced::Clean));
                }
                continue;
            };
            // The marker's own prompt follows; it is not the next command's.
            let settle = Instant::now() + Duration::from_millis(500);
            while Instant::now() < settle && seen().lines().count() <= at + 1 {
                std::thread::sleep(Duration::from_millis(12));
            }
            let how = if round == 0 {
                Synced::Clean
            } else {
                Synced::AfterStop
            };
            return Some((take(Some(at)), how));
        }
    }
    let how = if alive() { Synced::Lost } else { Synced::Clean };
    Some((take(None), how))
}

/// Batch output without the device's echo of `cmd` at the top: the plain
/// echo, or the one RouterOS redraws with the prompt in the middle and cut
/// at the terminal width (`/ip firewall connection [joao@MK] > /ip firewall
/// connection print count-only where d6"`). An echo line starts with the
/// command, maybe after a prompt, sharing the command's first 10 characters (all of
/// a shorter one); only lines at the top, at most 3.
fn without_echo(text: &str, cmd: Option<&str>) -> String {
    let Some(cmd) = cmd.map(str::trim).filter(|c| !c.is_empty()) else {
        return text.to_string();
    };
    let need = cmd.chars().count().min(10);
    let shares = |l: &str| {
        let n = l
            .chars()
            .zip(cmd.chars())
            .take_while(|(a, b)| a == b)
            .count();
        n >= need
    };
    let is_echo = |l: &str| {
        let l = l.trim();
        // `[admin@MK] > /ip ...`, `R1#show run`: prompt then the command.
        shares(l)
            || l.match_indices(['>', '#', '$', '%', ']'])
                .any(|(i, _)| shares(l[i + 1..].trim_start()))
    };
    // RouterOS reads the `q` that stopped the previous command as a typed
    // line and answers `no such item (4)` before the next echo (seen on a
    // CCR1036); it is the stop's leftover, not this command's output.
    let leftover = |l: &str| l.trim().starts_with("no such item (");
    let lines: Vec<&str> = text.lines().collect();
    let mut skip = 0;
    while skip < lines.len().min(4)
        && (lines[skip].trim().is_empty() || is_echo(lines[skip]) || leftover(lines[skip]))
    {
        skip += 1;
    }
    lines[skip..].join("\n")
}

/// Batch output without bare prompt lines (the one closing the command,
/// those Ctrl+C left) and blank edges.
fn without_prompt_tail(text: &str, prompt: Option<&Regex>) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !prompt.is_some_and(|re| re.is_match(l.trim())))
        .collect();
    lines.join("\n").trim_matches('\n').trim_end().to_string()
}

/// Why `collect` cut a command short.
enum Stop {
    Monitor,
    Bytes,
    Pages,
    Timeout(Instant),
}

impl Stop {
    fn note(&self, runs: usize) -> String {
        match self {
            Self::Monitor => format!(
                "[saída contínua interrompida pelo Zerith após {runs} repetições: o comando é um \
                 monitor; use count=/duration=/once ou o equivalente]"
            ),
            Self::Bytes => format!(
                "[saída contínua interrompida pelo Zerith após {} MB sem voltar o prompt; \
                 filtre (where/include/| no-more) ou limite com count=/duration=/once]",
                MAX_CMD_BYTES / (1024 * 1024)
            ),
            Self::Pages => format!(
                "[paginação interrompida pelo Zerith após {MAX_AUTO_PAGES} páginas; desligue a \
                 paginação (terminal length 0 / screen-length 0 temporary) ou filtre a saída]"
            ),
            Self::Timeout(t) => format!(
                "[tempo esgotado após {}s: o Zerith interrompeu o comando (q/Ctrl+C) e seguiu; \
                 aumente timeout_secs se ele é só lento]",
                t.elapsed().as_secs()
            ),
        }
    }
}

/// Stops a running command: `key` (RouterOS monitor footer → `q`), else
/// Ctrl+C; then waits briefly for the prompt, with Ctrl+C as a second try.
// Idea from Hermes (MIT), which sets PAGER=cat because a PTY makes pagers
// wait for `q`; network CLIs have no env, so the key is sent instead.
fn stop_continuous(t: &Term, key: Option<&'static [u8]>, why: Stop) -> Stop {
    let send = |k: &[u8]| {
        if let Ok(mut w) = t.input.lock() {
            let _ = w.write_all(k).and_then(|_| w.flush());
        }
    };
    let prompt_back = |wait: Duration| {
        let until = Instant::now() + wait;
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
            let tail: Vec<u8> = t
                .buf
                .lock()
                .map(|b| b.range(b.len().saturating_sub(512)..).copied().collect())
                .unwrap_or_default();
            if looks_like_prompt(&clean(&tail)) {
                return true;
            }
        }
        false
    };
    send(key.unwrap_or(b"\x03"));
    if !prompt_back(Duration::from_secs(3)) && key != Some(b"\x03") {
        send(b"\x03");
        prompt_back(Duration::from_secs(2));
    }
    why
}

/// Detects CLI pagination prompts at the tail of terminal output.
pub(crate) fn looks_like_pager(text: &str) -> bool {
    let tail = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();
    if tail.is_empty() {
        return false;
    }
    tail.contains("--more--")
        || tail.contains("-- more --")
        || tail.contains("---- more ----")
        // Huawei SmartAX: `---- More ( Press 'Q' to break ) ----`.
        || tail.contains("---- more (")
        || tail.contains("--- more ---")
        || tail.contains("---(more")
        || tail.contains("press any key")
        // RouterOS pager on a long `print`: `-- [Q quit|D dump|down]`.
        || (tail.contains("[q quit") && !is_monitor_line(&tail))
}

/// Footer of a command that never ends on its own. RouterOS monitors
/// (`/ip route check`, `/ping` without count, `/tool torch`,
/// `monitor-traffic`, `/interface ethernet monitor`) draw
/// `-- [Q quit|D dump|C-z pause]`; `print follow` draws `-- Ctrl-C to quit`.
fn is_monitor_line(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    (l.contains("[q quit") && l.contains("c-z pause")) || l.contains("ctrl-c to quit")
}

/// The key that stops the monitor whose footer is in `text`, if any.
fn monitor_key(text: &str) -> Option<&'static [u8]> {
    let line = text.lines().rev().find(|l| is_monitor_line(l))?;
    Some(if line.to_ascii_lowercase().contains("q quit") {
        b"q"
    } else {
        b"\x03"
    })
}

/// `count=`, `duration=`, `once`: the command says when it stops, so a
/// monitor footer on screen is not a reason to cut it.
fn has_stop_param(cmd: &str) -> bool {
    let l = cmd.to_ascii_lowercase();
    l.contains("count=")
        || l.contains("duration=")
        || l.split_whitespace().any(|w| w == "once" || w == "once=yes")
}

/// Size of a block of 1–6 lines repeated `REPEAT_STOP` times in a row at
/// the end of `text` (the last line, maybe half-written, left out). Blocks
/// with under 6 visible characters (`!` separators) don't count.
fn repeating_tail(text: &str) -> Option<usize> {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let lines = &lines[..lines.len().saturating_sub(1)];
    (1..=6).find(|&k| {
        // One line alone repeats legitimately more often (`Request timed out.`).
        let need = k * if k == 1 { 4 * REPEAT_STOP } else { REPEAT_STOP };
        if lines.len() < need {
            return false;
        }
        let tail = &lines[lines.len() - need..];
        let visible: usize = tail[..k].iter().map(|l| l.trim().len()).sum();
        visible >= 6 && tail.chunks(k).all(|c| c == &tail[..k])
    })
}

/// Collapses each run of the same 1–6 line block (3+ copies in a row) to one
/// copy, drops monitor footers, and keeps head + tail when still long.
/// Returns the text and the longest run collapsed.
fn condense_continuous(text: &str) -> (String, usize) {
    let lines: Vec<&str> = text.lines().filter(|l| !is_monitor_line(l)).collect();
    let (mut out, mut longest, mut i) = (Vec::new(), 1usize, 0usize);
    while i < lines.len() {
        let best = (1..=6)
            .filter(|&k| i + 2 * k <= lines.len())
            .map(|k| {
                let block = &lines[i..i + k];
                let runs = lines[i..]
                    .chunks_exact(k)
                    .take_while(|c| *c == block)
                    .count();
                (runs, k)
            })
            .filter(|&(runs, _)| runs >= 3)
            .max_by_key(|&(runs, k)| (runs * k, std::cmp::Reverse(k)));
        match best {
            Some((runs, k)) => {
                out.extend_from_slice(&lines[i..i + k]);
                longest = longest.max(runs);
                i += runs * k;
            }
            None => {
                out.push(lines[i]);
                i += 1;
            }
        }
    }
    if out.len() > CUT_HEAD_LINES + CUT_TAIL_LINES {
        let cut = out.len() - CUT_HEAD_LINES - CUT_TAIL_LINES;
        let tail = out.split_off(out.len() - CUT_TAIL_LINES);
        out.truncate(CUT_HEAD_LINES);
        out.push("");
        let mut s = out.join("\n");
        s.push_str(&format!("[… {cut} linhas omitidas …]\n"));
        s.push_str(&tail.join("\n"));
        return (s, longest);
    }
    (out.join("\n"), longest)
}

/// How far into a command's output its echo is looked for.
const ECHO_SCAN_BYTES: usize = 4096;

/// The part of a typed command its echo must show: the last 24 characters
/// (a long line may wrap or scroll at the start, never at the end).
fn echo_tail(cmd: &str) -> String {
    let c: Vec<char> = cmd.trim().chars().collect();
    c[c.len().saturating_sub(24)..].iter().collect()
}

/// A line that is exactly the vendor's prompt (after `clean`, trailing
/// space gone): RouterOS `[admin@MK] >` / `[admin@MK] /ip/route>`, Cisco
/// `R1#` / `R1(config-if)#`, Huawei `<HW>` / `[~HW-Gi0/0/1]`, Junos
/// `user@mx>`, FortiOS `FGT60E #`, Linux `user@host:~$`, the OLTs. `None`:
/// no known shape, the read waits for quiet. The shapes live in
/// [`crate::network::VENDOR_PROFILES`].
fn vendor_prompt(vendor: &str) -> Option<&'static Regex> {
    crate::network::Vendor::parse(vendor)?.prompt_regex()
}

/// What ends a command on this session: the prompt learned at login when
/// the vendor has no end marker (OLTs, Cisco, Huawei, generic), else the
/// vendor's own shape. RouterOS/Linux keep the vendor regex: their prompt
/// changes with the path (`/ip/route>`, `:/etc$`) and the marker settles
/// the end anyway.
fn session_prompt(t: &Term) -> Option<Regex> {
    let vendor = t.meta.vendor.as_deref();
    if !vendor.is_some_and(|v| end_marker(v, 0).is_some()) {
        let learned = t.meta.prompt.lock().ok().and_then(|g| g.clone());
        if let Some((_, re)) = learned {
            return Some(re);
        }
    }
    vendor.and_then(vendor_prompt).cloned()
}

/// A regex for every mode of a prompt seen once: `R1#` also matches `R1>`
/// and `R1(config-if)#`; `<HW>` also `[HW]`, `[~HW-GigabitEthernet0/0/1]`;
/// `MA5800-X7>` also `MA5800-X7(diagnose)%%`; `ubnt@erx:~$` also
/// `ubnt@erx#`. `None`: does not look like a prompt (too long, ends in
/// `:`/`?`, a line of `#` from a banner). Idea from netmiko's
/// `find_prompt`/`set_base_prompt` (MIT): the prompt without its last
/// character is the base the other modes share.
pub(crate) fn learned_prompt_regex(prompt: &str) -> Option<Regex> {
    let p = prompt.trim();
    if p.is_empty() || p.chars().count() > 64 {
        return None;
    }
    if let Some(inner) = p.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
        if inner.is_empty() || inner.contains(char::is_whitespace) {
            return None;
        }
        let re = format!(r"^(<|\[~?\*?){}([\-.:/\w~]*)?(>|\])$", regex::escape(inner));
        return Regex::new(&re).ok();
    }
    let body = p.trim_end_matches(['>', '#', '$', '%']).trim_end();
    // A banner line (`Welcome to router #`, `#######`) is not a prompt.
    if body.len() == p.len()
        || body.is_empty()
        || body.contains(char::is_whitespace)
        || !body.chars().any(char::is_alphanumeric)
    {
        return None;
    }
    // Fiberhome `Admin\service#` → `Admin`: the directory changes with `cd`.
    let body = body.split('\\').next().unwrap_or(body);
    // `user@host:~` → `user@host`: the path after `:` changes with `cd`.
    let base = match body.split_once('@') {
        Some((user, rest)) => match rest.split_once(':') {
            Some((host, _)) => format!("{user}@{host}"),
            None => body.to_string(),
        },
        None => body.to_string(),
    };
    let re = format!(
        r"^{}(\s?\([^)]*\)|:\S*|\s?/\S*|\\[\w\\]+)?\s?(>|#|\$|%{{1,2}})$",
        regex::escape(&base)
    );
    Regex::new(&re).ok()
}

/// After login: an Enter, and the last line that comes back is the
/// session's exact prompt, kept for [`session_prompt`]. Returns it, or
/// `None` when what came back is not a prompt (still at `Password:`, a
/// banner). Idea from netmiko's `find_prompt` (MIT).
pub(crate) fn learn_prompt(id: &str, exec: &Exec<'_>) -> Result<Option<String>> {
    let (out, _) = send_session_command(
        "net_connect",
        id,
        Some(""),
        None,
        true,
        None,
        Duration::from_secs(4),
        true,
        exec,
    )?;
    let Some(line) = out
        .lines()
        .rev()
        .map(str::trim)
        // The reader's own notes (`[sem saída ainda; ...]`), not `[HW]`.
        .find(|l| !l.is_empty() && !(l.starts_with('[') && l.ends_with(']') && l.contains(' ')))
    else {
        return Ok(None);
    };
    let Some(re) = learned_prompt_regex(line) else {
        return Ok(None);
    };
    if let Some(slot) = meta_table()
        .lock()
        .ok()
        .and_then(|m| m.get(id).map(|t| t.prompt.clone()))
    {
        if let Ok(mut g) = slot.lock() {
            *g = Some((line.to_string(), re));
        }
    }
    Ok(Some(line.to_string()))
}

#[cfg(test)]
/// The prompt [`learn_prompt`] kept for terminal `id`.
pub(crate) fn learned_prompt(id: &str) -> Option<String> {
    let slot = meta_table().lock().ok()?.get(id)?.prompt.clone();
    let g = slot.lock().ok()?;
    g.as_ref().map(|(p, _)| p.clone())
}

/// The last line ends like a prompt: `Router#`, `<Huawei>`, `[admin@MikroTik] >`,
/// `$`, `Password:`, `(yes/no)?`. A pager or monitor footer is not one.
fn looks_like_prompt(text: &str) -> bool {
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .is_some_and(|l| {
            l.trim_end().ends_with(['>', '#', '$', '%', ']', ':', '?'])
                && !is_monitor_line(l)
                && !looks_like_pager(l)
        })
}

/// Applies VT100 column-0 carriage-return overwrites while preserving blank-safe
/// tails and partial line-wrapping echoes (e.g. RouterOS).
fn apply_cr(line: &str) -> String {
    let line = line.trim_end_matches('\r');
    if !line.contains('\r') {
        return line.to_string();
    }
    let mut buf: Vec<char> = Vec::new();
    for seg in line.split('\r') {
        if seg.trim().is_empty() && !buf.is_empty() {
            continue;
        }
        for (i, ch) in seg.chars().enumerate() {
            if i < buf.len() {
                buf[i] = ch;
            } else {
                buf.push(ch);
            }
        }
    }
    buf.into_iter().collect()
}

/// Terminal output as text: escape sequences (colors, cursor moves, titles)
/// removed, carriage-return (`\r`) column-0 overwrites applied, and trailing
/// padding trimmed.
fn clean(raw: &[u8]) -> String {
    static ANSI: OnceLock<Regex> = OnceLock::new();
    let re = ANSI.get_or_init(|| {
        Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[()][0-9A-Za-z]|\x1b[=>78DEHMNOZc]")
            .expect("static regex")
    });
    let s = String::from_utf8_lossy(raw);
    let s = re.replace_all(&s, "");
    s.split('\n')
        .map(|l| {
            apply_cr(l)
                .chars()
                .filter(|c| !c.is_control() || *c == '\t')
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_string()
}

type Spawned = (Proc, Box<dyn Write + Send>, Box<dyn Read + Send>);

enum Proc {
    Os(OsProc),
    Socket {
        alive: Arc<AtomicBool>,
        stream: std::net::TcpStream,
    },
    /// A program on pipes (telnet over `ssh -W`).
    Child {
        alive: Arc<AtomicBool>,
        child: Mutex<std::process::Child>,
    },
    /// Native pure-Rust SSH session (`russh`).
    Ssh {
        alive: Arc<AtomicBool>,
        exit_code: Arc<AtomicI32>,
        shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    },
}

impl Proc {
    fn alive(&self) -> bool {
        match self {
            Self::Os(p) => p.alive(),
            Self::Socket { alive, .. } | Self::Ssh { alive, .. } => alive.load(Ordering::SeqCst),
            Self::Child { alive, child } => {
                alive.load(Ordering::SeqCst)
                    && child
                        .lock()
                        .is_ok_and(|mut c| matches!(c.try_wait(), Ok(None)))
            }
        }
    }

    fn exit_code(&self) -> Option<i32> {
        match self {
            Self::Os(p) => p.exit_code(),
            Self::Socket { alive, .. } => (!alive.load(Ordering::SeqCst)).then_some(-1),
            Self::Ssh {
                alive, exit_code, ..
            } => (!alive.load(Ordering::SeqCst)).then(|| {
                let c = exit_code.load(Ordering::SeqCst);
                if c >= 0 {
                    c
                } else {
                    0
                }
            }),
            Self::Child { child, .. } => child.lock().ok().and_then(|mut c| match c.try_wait() {
                Ok(Some(st)) => Some(st.code().unwrap_or(-1)),
                _ => None,
            }),
        }
    }

    fn kill(&mut self) {
        match self {
            Self::Os(p) => p.kill(),
            Self::Socket { alive, stream } => {
                alive.store(false, Ordering::SeqCst);
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            Self::Ssh {
                alive, shutdown, ..
            } => {
                alive.store(false, Ordering::SeqCst);
                if let Some(tx) = shutdown.take() {
                    let _ = tx.send(());
                }
            }
            Self::Child { alive, child } => {
                alive.store(false, Ordering::SeqCst);
                if let Ok(c) = child.get_mut() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        }
    }
}

/// Stateful Telnet RFC 854 IAC parser that buffers incomplete IAC or
/// subnegotiation (`IAC SB ... IAC SE`) byte sequences across TCP chunk reads.
#[derive(Default)]
pub struct TelnetIacParser {
    pending: Vec<u8>,
}

impl TelnetIacParser {
    pub fn process(&mut self, chunk: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let buf: std::borrow::Cow<'_, [u8]> = if self.pending.is_empty() {
            std::borrow::Cow::Borrowed(chunk)
        } else {
            let mut combined = std::mem::take(&mut self.pending);
            combined.extend_from_slice(chunk);
            std::borrow::Cow::Owned(combined)
        };
        let raw = buf.as_ref();
        let mut clean_out = Vec::with_capacity(raw.len());
        let mut replies = Vec::new();
        let mut i = 0;
        while i < raw.len() {
            if raw[i] != 0xFF {
                clean_out.push(raw[i]);
                i += 1;
                continue;
            }
            if i + 1 >= raw.len() {
                self.pending.extend_from_slice(&raw[i..]);
                break;
            }
            let cmd = raw[i + 1];
            match cmd {
                0xFF => {
                    clean_out.push(0xFF);
                    i += 2;
                }
                // IAC DO <opt>
                0xFD => {
                    if i + 2 >= raw.len() {
                        self.pending.extend_from_slice(&raw[i..]);
                        break;
                    }
                    let opt = raw[i + 2];
                    if opt == 0x03 {
                        // SUPPRESS-GO-AHEAD -> IAC WILL SGA
                        replies.extend_from_slice(&[0xFF, 0xFB, 0x03]);
                    } else if opt == 0x1F {
                        // NAWS -> IAC WILL NAWS + subnegotiation 250x60
                        replies.extend_from_slice(&[
                            0xFF, 0xFB, 0x1F, 0xFF, 0xFA, 0x1F, 0x00, 250, 0x00, 60, 0xFF, 0xF0,
                        ]);
                    } else {
                        // IAC WONT <opt>
                        replies.extend_from_slice(&[0xFF, 0xFC, opt]);
                    }
                    i += 3;
                }
                // IAC WILL <opt>
                0xFB => {
                    if i + 2 >= raw.len() {
                        self.pending.extend_from_slice(&raw[i..]);
                        break;
                    }
                    let opt = raw[i + 2];
                    if opt == 0x01 || opt == 0x03 {
                        // ECHO or SGA -> IAC DO <opt>
                        replies.extend_from_slice(&[0xFF, 0xFD, opt]);
                    } else {
                        // IAC DONT <opt>
                        replies.extend_from_slice(&[0xFF, 0xFE, opt]);
                    }
                    i += 3;
                }
                // IAC WONT / IAC DONT
                0xFC | 0xFE => {
                    if i + 2 >= raw.len() {
                        self.pending.extend_from_slice(&raw[i..]);
                        break;
                    }
                    i += 3;
                }
                // IAC SB ... IAC SE
                0xFA => {
                    let mut j = i + 2;
                    let mut closed = false;
                    while j + 1 < raw.len() {
                        if raw[j] == 0xFF {
                            if raw[j + 1] == 0xF0 {
                                j += 2;
                                closed = true;
                                break;
                            } else if raw[j + 1] == 0xFF {
                                j += 2;
                                continue;
                            }
                        }
                        j += 1;
                    }
                    if !closed {
                        if raw.len() - i <= 4096 {
                            self.pending.extend_from_slice(&raw[i..]);
                        }
                        break;
                    }
                    i = j;
                }
                _ => {
                    i += 2;
                }
            }
        }
        (clean_out, replies)
    }
}

/// Telnet bytes in: IAC negotiation answered on `reply`, the rest handed
/// on. Over a socket, or over an `ssh -W` tunnel's stdout.
struct TelnetReader {
    stream: Box<dyn Read + Send>,
    reply: Box<dyn Write + Send>,
    alive: Arc<AtomicBool>,
    iac: TelnetIacParser,
    pending_clean: Vec<u8>,
}

impl Read for TelnetReader {
    fn read(&mut self, out_buf: &mut [u8]) -> std::io::Result<usize> {
        if out_buf.is_empty() {
            return Ok(0);
        }
        if !self.pending_clean.is_empty() {
            let copy_len = self.pending_clean.len().min(out_buf.len());
            out_buf[..copy_len].copy_from_slice(&self.pending_clean[..copy_len]);
            self.pending_clean.drain(..copy_len);
            return Ok(copy_len);
        }
        let mut raw = [0u8; 4096];
        loop {
            let n = match self.stream.read(&mut raw) {
                Ok(0) => {
                    self.alive.store(false, Ordering::SeqCst);
                    return Ok(0);
                }
                Ok(n) => n,
                Err(e) => {
                    self.alive.store(false, Ordering::SeqCst);
                    return Err(e);
                }
            };
            let (clean_bytes, reply) = self.iac.process(&raw[..n]);
            if !reply.is_empty() {
                let _ = self.reply.write_all(&reply);
                let _ = self.reply.flush();
            }
            if !clean_bytes.is_empty() {
                let copy_len = clean_bytes.len().min(out_buf.len());
                out_buf[..copy_len].copy_from_slice(&clean_bytes[..copy_len]);
                if copy_len < clean_bytes.len() {
                    self.pending_clean
                        .extend_from_slice(&clean_bytes[copy_len..]);
                }
                return Ok(copy_len);
            }
        }
    }
}

struct TelnetWriter {
    stream: Box<dyn Write + Send>,
}

/// A writer several owners share (an `ssh -W` stdin: typed input and the
/// IAC replies).
struct SharedWrite<W>(Arc<Mutex<W>>);

impl<W: Write> Write for SharedWrite<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("poisoned"))?
            .write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("poisoned"))?
            .flush()
    }
}

impl Write for TelnetWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut norm = Vec::with_capacity(buf.len() + 2);
        for (idx, &b) in buf.iter().enumerate() {
            if b == b'\r' && buf.get(idx + 1).copied() != Some(b'\n') {
                norm.extend_from_slice(b"\r\n");
            } else {
                norm.push(b);
            }
        }
        self.stream.write_all(&norm)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

fn spawn_telnet(target: &str) -> std::io::Result<Spawned> {
    use std::net::{TcpStream, ToSocketAddrs};
    let trimmed = target.trim();
    let (host, port) = match trimmed.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && !h.contains(':') => {
            let port = p.parse::<u16>().unwrap_or(23);
            (h, port)
        }
        _ => (trimmed, 23u16),
    };
    let addr = (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other(format!("DNS não resolveu {host}:{port}")))?;
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))?;
    let _ = stream.set_nodelay(true);
    let r_stream = stream.try_clone()?;
    let w_stream = stream.try_clone()?;
    let reply = stream.try_clone()?;
    let alive = Arc::new(AtomicBool::new(true));
    Ok((
        Proc::Socket {
            alive: alive.clone(),
            stream,
        },
        Box::new(TelnetWriter {
            stream: Box::new(w_stream),
        }),
        Box::new(TelnetReader {
            stream: Box::new(r_stream),
            reply: Box::new(reply),
            alive,
            iac: TelnetIacParser::default(),
            pending_clean: Vec::new(),
        }),
    ))
}

/// Words of a command line: blanks split, double quotes group (a key path
/// with spaces). No escapes: the builder never produces them.
fn split_words(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Telnet through an SSH bastion: `ssh -W host:port jump` carries the
/// session's bytes on its stdin/stdout (no PTY: the device's echo and the
/// IAC negotiation are the telnet ones). Idea from OpenSSH's `-W`
/// (stdio forwarding), the same that `ProxyJump` uses.
fn spawn_via_ssh(command: &str, cwd: &std::path::Path) -> std::io::Result<Spawned> {
    use std::process::{Command, Stdio};
    let words = split_words(command);
    let (prog, args) = words
        .split_first()
        .ok_or_else(|| std::io::Error::other("empty command"))?;
    let mut c = Command::new(prog);
    c.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // The desktop app has no console: no window for ssh.
        c.creation_flags(0x0800_0000);
    }
    let mut child = c.spawn()?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| std::io::Error::other("no stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("no stdout"))?;
    let stderr = child.stderr.take();
    let input = Arc::new(Mutex::new(stdin));
    let alive = Arc::new(AtomicBool::new(true));
    // ssh's own errors (`Permission denied`, `REMOTE HOST IDENTIFICATION
    // HAS CHANGED`) come on stderr: read into the session like output.
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    if let Some(mut err) = stderr {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut b = [0u8; 2048];
            while let Ok(n) = err.read(&mut b) {
                if n == 0 || tx.send(b[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
    }
    {
        let alive = alive.clone();
        let reply = SharedWrite(input.clone());
        std::thread::spawn(move || {
            let mut r = TelnetReader {
                stream: Box::new(stdout),
                reply: Box::new(reply),
                alive,
                iac: TelnetIacParser::default(),
                pending_clean: Vec::new(),
            };
            let mut b = [0u8; 4096];
            while let Ok(n) = r.read(&mut b) {
                if n == 0 || tx.send(b[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
    }
    Ok((
        Proc::Child {
            alive,
            child: Mutex::new(child),
        },
        Box::new(TelnetWriter {
            stream: Box::new(SharedWrite(input)),
        }),
        Box::new(ChannelReader {
            rx,
            pending: Vec::new(),
        }),
    ))
}

/// Bytes from several reader threads (stdout and stderr) as one stream.
struct ChannelReader {
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pending.is_empty() {
            match self.rx.recv() {
                Ok(v) => self.pending = v,
                Err(_) => return Ok(0),
            }
        }
        let n = self.pending.len().min(out.len());
        out[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
}

fn spawn(command: &str, cwd: &std::path::Path) -> std::io::Result<Spawned> {
    if let Some(target) = command.trim().strip_prefix("telnet://") {
        return spawn_telnet(target);
    }
    if let Some(ssh) = command.trim().strip_prefix(crate::network::TELNET_VIA_SSH) {
        return spawn_via_ssh(ssh, cwd);
    }
    spawn_os(command, cwd)
}

#[cfg(windows)]
struct OsProc {
    hpc: isize,
    process: windows_sys::Win32::Foundation::HANDLE,
    /// Kill-on-close: closing the terminal ends everything the program
    /// started (ssh's helpers, a REPL's children), not just the top process.
    job: Option<zerith_security::jail::JobHandle>,
}

// SAFETY: the handles are plain kernel handles, used from one thread at a time
// (a session is taken out of the table while a call works on it).
#[cfg(windows)]
unsafe impl Send for OsProc {}

#[cfg(windows)]
impl OsProc {
    fn alive(&self) -> bool {
        use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        !self.process.is_null() && unsafe { WaitForSingleObject(self.process, 0) } == WAIT_TIMEOUT
    }

    fn exit_code(&self) -> Option<i32> {
        use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        if self.process.is_null() {
            return None;
        }
        unsafe {
            if WaitForSingleObject(self.process, 0) == WAIT_TIMEOUT {
                return None;
            }
            let mut code: u32 = 1;
            if GetExitCodeProcess(self.process, &mut code) != 0 {
                Some(code as i32)
            } else {
                Some(-1)
            }
        }
    }

    fn kill(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Console::ClosePseudoConsole;
        use windows_sys::Win32::System::Threading::TerminateProcess;
        if let Some(job) = self.job.take() {
            job.terminate();
        }
        unsafe {
            if !self.process.is_null() {
                TerminateProcess(self.process, 1);
                CloseHandle(self.process);
                self.process = std::ptr::null_mut();
            }
            if self.hpc != 0 {
                ClosePseudoConsole(self.hpc);
                self.hpc = 0;
            }
        }
    }
}

/// The program under a ConPTY: it sees a real console (so ssh asks for the
/// password, a REPL shows its prompt) and we see the console's VT output.
#[cfg(windows)]
fn spawn_os(command: &str, cwd: &std::path::Path) -> std::io::Result<Spawned> {
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{ClosePseudoConsole, CreatePseudoConsole, COORD};
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
        ResumeThread, TerminateProcess, UpdateProcThreadAttribute, CREATE_SUSPENDED,
        CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES,
        STARTUPINFOEXW,
    };
    let last = std::io::Error::last_os_error;
    unsafe {
        let (mut in_r, mut in_w, mut out_r, mut out_w) =
            (null_mut(), null_mut(), null_mut(), null_mut());
        if CreatePipe(&mut in_r, &mut in_w, null(), 0) == 0 {
            return Err(last());
        }
        if CreatePipe(&mut out_r, &mut out_w, null(), 0) == 0 {
            let e = last();
            CloseHandle(in_r);
            CloseHandle(in_w);
            return Err(e);
        }
        // Wide enough that a router's long config lines do not wrap.
        let mut hpc = 0isize;
        let hr = CreatePseudoConsole(COORD { X: 250, Y: 60 }, in_r, out_w, 0, &mut hpc);
        // The console holds its own copies of these two ends.
        CloseHandle(in_r);
        CloseHandle(out_w);
        let fail = |e: std::io::Error| {
            CloseHandle(in_w);
            CloseHandle(out_r);
            e
        };
        if hr != 0 {
            return Err(fail(std::io::Error::other(format!(
                "CreatePseudoConsole falhou (0x{hr:08x})"
            ))));
        }
        let mut size = 0usize;
        InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size);
        let mut attrs = vec![0u8; size];
        let list = attrs.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0
            || UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                hpc as *const core::ffi::c_void,
                std::mem::size_of::<isize>(),
                null_mut(),
                null(),
            ) == 0
        {
            let e = last();
            ClosePseudoConsole(hpc);
            return Err(fail(e));
        }
        let mut si: STARTUPINFOEXW = std::mem::zeroed();
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.lpAttributeList = list;
        // Without this a child of a process whose stdio is redirected (the CLI
        // under a pipe) writes to those pipes instead of the console.
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let mut line: Vec<u16> = std::ffi::OsStr::new(command)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let dir: Vec<u16> = cwd.as_os_str().encode_wide().chain(Some(0)).collect();
        let ok = CreateProcessW(
            null(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
            null(),
            dir.as_ptr(),
            &si.StartupInfo,
            &mut pi,
        );
        DeleteProcThreadAttributeList(list);
        if ok == 0 {
            let e = last();
            ClosePseudoConsole(hpc);
            return Err(fail(e));
        }
        // Suspended until it sits in the job, so nothing it starts escapes.
        let job = match zerith_security::jail::contain(pi.hProcess) {
            Ok(j) => j,
            Err(e) => {
                TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                ClosePseudoConsole(hpc);
                return Err(fail(e));
            }
        };
        ResumeThread(pi.hThread);
        CloseHandle(pi.hThread);
        Ok((
            Proc::Os(OsProc {
                hpc,
                process: pi.hProcess,
                job: Some(job),
            }),
            Box::new(File::from_raw_handle(in_w as _)),
            Box::new(File::from_raw_handle(out_r as _)),
        ))
    }
}

#[cfg(not(windows))]
struct OsProc(Mutex<std::process::Child>);

#[cfg(not(windows))]
impl OsProc {
    fn alive(&self) -> bool {
        let mut child = self.0.lock().unwrap_or_else(|e| e.into_inner());
        matches!(child.try_wait(), Ok(None))
    }

    fn exit_code(&self) -> Option<i32> {
        let mut child = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match child.try_wait() {
            Ok(Some(st)) => Some(st.code().unwrap_or(-1)),
            _ => None,
        }
    }

    fn kill(&mut self) {
        let mut child = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        #[cfg(unix)]
        {
            let pgid = child.id();
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &format!("-{pgid}")])
                .status();
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(not(windows))]
impl Drop for OsProc {
    fn drop(&mut self) {
        self.kill();
    }
}

/// `script` gives the program a pseudo-terminal without a pty crate.
#[cfg(not(windows))]
fn spawn_os(command: &str, cwd: &std::path::Path) -> std::io::Result<Spawned> {
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let pty_cmd = format!("stty cols 250 rows 60 2>/dev/null; {command}");
    let mut c = Command::new("script");
    if cfg!(target_os = "macos") {
        c.args(["-q", "/dev/null", "sh", "-c", &pty_cmd]);
    } else {
        c.args(["-qfec", &pty_cmd, "/dev/null"]);
    }
    #[cfg(unix)]
    c.process_group(0);
    let mut child = c
        .env("COLUMNS", "250")
        .env("LINES", "60")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let input = child
        .stdin
        .take()
        .ok_or_else(|| std::io::Error::other("sem stdin"))?;
    let output = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("sem stdout"))?;
    Ok((
        Proc::Os(OsProc(Mutex::new(child))),
        Box::new(input),
        Box::new(output),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tunnel_is_told_apart_from_an_idle_shell() {
        for t in [
            "ssh -N -L 28443:10.0.0.5:8443 root@vm",
            "ssh -i ~/.ssh/k -NL 8080:guest:8080 user@vps",
            "\"C:\\Windows\\System32\\OpenSSH\\ssh.exe\" -D 1080 -N jump",
            "plink.exe -N -L 3389:host:3389 jump",
            "kubectl port-forward svc/web 8080:80",
            "autossh -M 0 -N -R 2222:localhost:22 vps",
        ] {
            assert!(is_tunnel(t), "{t}");
        }
        for t in [
            "ssh root@vm",
            "ssh -p 2222 admin@olt",
            "bash",
            "powershell -NoLogo",
            "ssh -o StrictHostKeyChecking=no root@vm",
            "npm run dev -- --host",
        ] {
            assert!(!is_tunnel(t), "{t}");
        }
    }

    #[test]
    fn escape_sequences_and_padding_are_dropped() {
        let raw = b"\x1b[?25l\x1b[2J\x1b[H\x1b]0;title\x07<Huawei>   \r\n\x1b[32mok\x1b[0m\r\n";
        assert_eq!(clean(raw), "<Huawei>\nok");
        assert!(looks_like_prompt("banner\n[admin@MikroTik] > "));
        assert!(looks_like_prompt("Password: "));
        assert!(!looks_like_prompt("carregando 50%... feito"));
        assert!(looks_like_pager("interface Eth0/0/1\n  ---- More ----"));
        assert!(looks_like_pager("show bgp\n--More--"));
        assert!(looks_like_pager("---(more 42%)---"));
        assert!(!looks_like_pager("Router#"));
        assert!(looks_like_pager(
            "ont 0/1/1\n---- More ( Press 'Q' to break ) ----"
        ));
    }

    #[test]
    fn reopenable_sessions_survive_a_restart_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminals.json");
        let entry = |reopen: Option<Value>, ago: Duration| Remembered {
            owner: Some("s1".into()),
            command: "ssh -tt noc@10.0.0.1".into(),
            vendor: Some("cisco_ios".into()),
            device: Some("core-1".into()),
            role: Some("core".into()),
            reopen,
            last_used: LastUsed::Live(Arc::new(Mutex::new(Instant::now() - ago))),
        };
        let mut r = HashMap::new();
        r.insert(
            "term-41".to_string(),
            entry(Some(json!({"device": "core-1"})), Duration::from_secs(60)),
        );
        // `terminal_open`: never reopened, never saved.
        r.insert("term-42".to_string(), entry(None, Duration::from_secs(1)));
        write_saved(&path, &r);
        let back = load_saved(&path);
        assert_eq!(back.len(), 1);
        let e = &back["term-41"];
        assert_eq!(e.reopen, Some(json!({"device": "core-1"})));
        assert_eq!(e.owner.as_deref(), Some("s1"));
        assert!(matches!(e.last_used, LastUsed::Saved(_)));
        assert!(NEXT_TERM.load(Ordering::Relaxed) > 41);

        // An entry older than REOPEN_WINDOW is dropped, while one inside it
        // survives regardless of system uptime.
        let now = unix_now();
        let saved_json = serde_json::to_string(&vec![
            SavedTerm {
                id: "term-43".into(),
                owner: None,
                command: "ssh host".into(),
                vendor: None,
                device: None,
                role: None,
                reopen: json!({"host": "10.0.0.2"}),
                last_used: now.saturating_sub(REOPEN_WINDOW.as_secs() - 60),
            },
            SavedTerm {
                id: "term-44".into(),
                owner: None,
                command: "ssh old".into(),
                vendor: None,
                device: None,
                role: None,
                reopen: json!({"host": "10.0.0.3"}),
                last_used: now.saturating_sub(REOPEN_WINDOW.as_secs() + 60),
            },
        ])
        .unwrap();
        std::fs::write(&path, saved_json).unwrap();
        let loaded = load_saved(&path);
        assert!(loaded.contains_key("term-43"));
        assert!(!loaded.contains_key("term-44"));

        // Nothing left to reopen: the file goes away.
        write_saved(&path, &HashMap::new());
        assert!(!path.exists());
    }

    #[test]
    fn clean_collapses_carriage_return_overwrites_without_breaking_crlf() {
        assert_eq!(clean(b"line1\r\nline2\r\n"), "line1\nline2");
        assert_eq!(clean(b"10% \r50% \r100% done\r\nnext"), "100% done\nnext");
        assert_eq!(clean(b"Router#\r"), "Router#");
        assert_eq!(clean(b"progress 100%\r   \nend"), "progress 100%\nend");
    }

    #[test]
    fn reopen_args_keep_vault_refs_and_drop_secret_values() {
        let id = "term-reopen-filter";
        remembered().insert(
            id.into(),
            Remembered {
                owner: None,
                command: String::new(),
                vendor: None,
                device: None,
                role: None,
                reopen: None,
                last_used: LastUsed::Live(Arc::new(Mutex::new(Instant::now()))),
            },
        );
        remember_reopen(
            id,
            json!({
                "host": "10.0.0.1",
                "secret_ref": "cofre/core",
                "enable_secret_ref": "cofre/core-en",
                "password": "x",
                "snmp_community": "public",
                "api_token": "t",
                "private_key": "k",
            }),
        );
        let kept = remembered().remove(id).unwrap().reopen.unwrap();
        assert_eq!(
            kept,
            json!({"host": "10.0.0.1", "secret_ref": "cofre/core", "enable_secret_ref": "cofre/core-en"})
        );
    }

    #[test]
    fn telnet_via_ssh_words_keep_a_quoted_key_path_whole() {
        assert_eq!(
            split_words(r#"ssh -i "C:\a b\k" -W h:23 j"#),
            ["ssh", "-i", r"C:\a b\k", "-W", "h:23", "j"]
        );
    }

    #[test]
    fn vendor_prompts_are_told_from_an_echo_with_the_prompt_inside() {
        let ok = |v: &str, l: &str| vendor_prompt(v).unwrap().is_match(l);
        let mk = "mikrotik_router_os";
        assert!(ok(mk, "[admin@MK] >"));
        assert!(ok(mk, "[admin@Borda SP-01] /ip/route>"));
        assert!(ok(mk, "[admin@MK] <SAFE>"));
        assert!(!ok(mk, "/ip fir[admin@MK] >"));
        assert!(!ok(mk, "[admin@MK] > /ip firewall filter print"));
        assert!(ok("cisco_ios", "R1(config-if)#"));
        assert!(!ok("cisco_ios", "R1#show run"));
        assert!(ok("huawei_vrp", "<HW-CORE>"));
        assert!(ok("huawei_vrp", "[~HW-CORE-GigabitEthernet0/0/1]"));
        assert!(ok("juniper_junos", "netops@mx480>"));
        assert!(ok("linux", "root@pve:~#"));

        // Prompt learned at login: every mode of the same device.
        let learned = |p: &str, l: &str| learned_prompt_regex(p).unwrap().is_match(l);
        assert!(learned("OLT-CENTRO#", "OLT-CENTRO#"));
        assert!(learned("OLT-CENTRO#", "OLT-CENTRO>"));
        assert!(learned("OLT-CENTRO#", "OLT-CENTRO(config-if-gpon-0/1)#"));
        assert!(!learned("OLT-CENTRO#", "Total: 3 #"));
        assert!(!learned("OLT-CENTRO#", "OLT-CENTRO#show run"));
        assert!(learned("<HW-CORE>", "[~HW-CORE-GigabitEthernet0/0/1]"));
        assert!(learned("<HW-CORE>", "<HW-CORE>"));
        assert!(learned("MA5800-X7>", "MA5800-X7(diagnose)%%"));
        assert!(learned("ubnt@erx:~$", "ubnt@erx#"));
        assert!(learned(r"Admin\service#", "Admin#"));
        assert!(learned(r"Admin#", r"Admin\vlan#"));
        for not_prompt in [
            "Password:",
            "#######",
            "Welcome #1 >",
            "",
            "[sem saída ainda]",
        ] {
            assert!(learned_prompt_regex(not_prompt).is_none(), "{not_prompt}");
        }
        assert!(vendor_prompt("generic").is_none());
        assert_eq!(
            echo_tail("/ip firewall filter print terse"),
            "ewall filter print terse"
        );
    }

    /// Echo lines taken from a CCR1036 (RouterOS 7.24.2) batch.
    #[test]
    fn a_broken_echo_is_dropped_from_the_top_of_a_batch_section() {
        let cut = |text: &str, cmd: &str| without_echo(text, Some(cmd));
        let c = r#"/ip firewall connection print count-only where dst-address~"203.0.113.6""#;
        assert_eq!(
            cut(
                &format!(
                    "{}[netops@Edgelink] > /ip firewall connection print count-only where dst-a\n1",
                    &c[..60]
                ),
                c
            ),
            "1"
        );
        let m = "/ip firewall mangle print terse without-paging";
        assert_eq!(
            cut(
                "/ip firewall mangle prin[netops@Edgelink] > /ip firewall mangle print terse without-pagingwithout-paging\n0 chain=prerouting",
                m
            ),
            "0 chain=prerouting"
        );
        // The previous command's stop left `no such item (4)` on top (real
        // CCR1036 output).
        assert_eq!(
            cut(
                "no such item (4)\n\n[netops@Edgelink] >/ip firewall connection print count-only where dst-address~\"203.0.113.6[netops@Edgelink] > /ip firewall connection print count-only where dst-address~\"203.0.113.6\"\n1",
                c
            ),
            "1"
        );
        // Output that only looks like the command stays.
        assert_eq!(
            cut("ok\n/ip firewall", "/ip firewall nat print"),
            "ok\n/ip firewall"
        );
        assert_eq!(cut("uptime: 1d", "/system resource print"), "uptime: 1d");
        assert_eq!(
            without_prompt_tail("1\n[joao@MK] >\n", vendor_prompt("mikrotik_router_os")),
            "1"
        );
    }

    #[test]
    fn monitor_footer_pager_and_repeats_are_told_apart() {
        let frame = "      status: ok\n   interface: sfp-sfpplus1\n     nexthop: 10.0.0.1\n";
        let footer = "-- [Q quit|D dump|C-z pause]";
        // RouterOS monitor: not a pager, not a prompt, stopped with `q`.
        assert!(!looks_like_pager(footer));
        assert!(!looks_like_prompt(&format!("{frame}{footer}")));
        assert_eq!(monitor_key(&format!("{frame}{footer}")), Some(&b"q"[..]));
        assert_eq!(monitor_key("x\n-- Ctrl-C to quit."), Some(&b"\x03"[..]));
        // RouterOS pager on a long print still pages.
        assert!(looks_like_pager("0 ether1\n-- [Q quit|D dump|down]"));
        assert!(has_stop_param("/ping 8.8.8.8 count=4"));
        assert!(has_stop_param("/interface monitor-traffic ether1 once"));
        assert!(!has_stop_param("/ip route check 1.1.1.1"));
        // Five copies of the 3-line frame, last line still being written.
        let looped = format!("{}      sta", frame.repeat(5));
        assert_eq!(repeating_tail(&looped), Some(3));
        assert_eq!(repeating_tail(&frame.repeat(4)), None);
        assert_eq!(repeating_tail("!\n!\n!\n!\n!\n!\n!\n"), None);
        let (short, runs) = condense_continuous(&format!(
            "[admin@MK] > /ip route check 1.1.1.1\n{}",
            format!("{frame}{footer}\n").repeat(400)
        ));
        assert_eq!(runs, 400);
        assert_eq!(short.matches("status: ok").count(), 1, "{short}");
        assert!(!short.contains("Q quit"), "{short}");
    }

    fn exec_ctx(f: impl FnOnce(&CallCtx<'_>, &Exec<'_>)) {
        let ws = std::env::current_dir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            &ws,
        );
        let ctx = CallCtx {
            workspace: &ws,
            policy: &policy,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: Instant::now() + Duration::from_secs(60),
            timeout: Duration::from_secs(60),
            host: &host,
        };
        f(&ctx, &exec);
    }

    /// A program that asks a question and waits: the case `shell` hangs on.
    /// Not on macOS: BSD `script` wants a terminal on stdin, which CI lacks.
    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn a_program_that_waits_for_input_gets_it_across_calls() {
        let cmd = if cfg!(windows) {
            "cmd /Q /K prompt $G"
        } else {
            "sh -c 'printf \"nome? \"; read n; echo \"oi $n\"; printf \"> \"; read x'"
        };
        exec_ctx(|ctx, exec| {
            let first = open(&json!({"command": cmd}), ctx, exec).unwrap();
            let id = first.split_whitespace().next().unwrap().to_string();
            assert!(id.starts_with("term-"), "{first}");
            let input = if cfg!(windows) {
                "echo oi zerith"
            } else {
                "zerith"
            };
            let out = send(&json!({"id": id, "input": input}), ctx, exec).unwrap();
            assert!(out.contains("oi zerith"), "{out}");
            assert!(terminal_program(&id).is_some());
            close(&json!({"id": id}), ctx, exec).unwrap();
            assert!(terminal_program(&id).is_none());
        });
    }

    #[test]
    fn send_action_passes_raw_command_and_open_enforces_readonly_and_before_shell() {
        let ws = std::env::current_dir().unwrap();
        let ro = zerith_security::Policy::new(
            zerith_security::preset("read-only").unwrap(),
            zerith_security::Mode::Bypass,
            &ws,
        );
        let ctx = CallCtx {
            workspace: &ws,
            policy: &ro,
            memory: None,
            scope: None,
        };
        // A local shell (no vendor): the raw text, for shell policy rules.
        // The id is one no parallel test opens with a vendor.
        assert_eq!(
            send_action(&json!({"id": "term-local-x", "input": "rm -rf /\n"}), &ctx).unwrap(),
            Some(Action::Shell("rm -rf /\n".into()))
        );
        assert_eq!(
            send_action(&json!({"id": "term-local-x", "input": "   "}), &ctx).unwrap(),
            None
        );
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: Instant::now() + Duration::from_secs(5),
            timeout: Duration::from_secs(5),
            host: &host,
        };
        assert!(matches!(
            open(&json!({"command": "sh"}), &ctx, &exec),
            Err(ToolError::Denied(_))
        ));

        let hook_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook_flag = hook_called.clone();
        host.on_before_shell(move |_| {
            hook_flag.store(true, Ordering::SeqCst);
        });
        let rw = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            &ws,
        );
        let rw_ctx = CallCtx {
            workspace: &ws,
            policy: &rw,
            memory: None,
            scope: None,
        };
        // Call open with an immediately failing command (or invalid binary) after checking before_shell:
        let _ = open(
            &json!({"command": "nonexistent_cmd_for_hook_check"}),
            &rw_ctx,
            &exec,
        );
        assert!(hook_called.load(Ordering::SeqCst));
    }

    #[test]
    fn telnet_iac_parser_buffers_incomplete_sequences_across_chunks() {
        let mut p = TelnetIacParser::default();

        // Chunk 1 ends right on 0xFF (IAC).
        let (clean1, rep1) = p.process(b"Hello\xff");
        assert_eq!(clean1, b"Hello");
        assert!(rep1.is_empty());

        // Chunk 2 completes IAC DO NAWS (0xFD 0x1F) and starts IAC WILL (0xFF 0xFB).
        let (clean2, rep2) = p.process(b"\xfd\x1f world\xff\xfb");
        assert_eq!(clean2, b" world");
        assert_eq!(
            rep2,
            vec![0xFF, 0xFB, 0x1F, 0xFF, 0xFA, 0x1F, 0x00, 250, 0x00, 60, 0xFF, 0xF0]
        );

        // Chunk 3 completes IAC WILL ECHO (0x01) and starts an unclosed IAC SB (with escaped 0xFF 0xFF inside).
        let (clean3, rep3) = p.process(b"\x01!\xff\xfa\x18\x00xterm\xff\xff");
        assert_eq!(clean3, b"!");
        assert_eq!(rep3, vec![0xFF, 0xFD, 0x01]);

        // Chunk 4 closes the subnegotiation with IAC SE (0xFF 0xF0) followed by prompt text.
        let (clean4, rep4) = p.process(b"-256color\xff\xf0Login:");
        assert_eq!(clean4, b"Login:");
        assert!(rep4.is_empty());
    }

    /// Live check of `zerith chat` asking s/n on a real console. Needs the
    /// built CLI and a model: `ZERITH_LIVE_CHAT=<ZERITH_HOME> cargo test -p
    /// zerith-tools live_chat -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs ZERITH_LIVE_CHAT=<home with a model> and target/debug/zerith"]
    fn live_chat_asks_on_the_terminal_and_obeys_the_answer() {
        let Ok(home) = std::env::var("ZERITH_LIVE_CHAT") else {
            return;
        };
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let ws = root.join("target/chat-live");
        std::fs::create_dir_all(&ws).unwrap();
        let _ = std::fs::remove_file(ws.join("ok.txt"));
        std::env::set_current_dir(&ws).unwrap();
        std::env::set_var("ZERITH_HOME", &home);
        std::env::set_var("ZERITH_MODE", "default");
        let exe = root
            .join("target/debug/zerith")
            .canonicalize()
            .unwrap_or(root.join("target/debug/zerith.exe"));
        let cmd = format!(
            "\"{}\" chat --model openrouter:anthropic/claude-haiku-4.5 \"Use write_file para criar ok.txt cujo conteudo e exatamente a palavra aprovado. Nao pergunte nada. Depois responda feito.\"",
            exe.display()
        );
        exec_ctx(|ctx, exec| {
            let out = open(
                &json!({"command": cmd, "expect": "Permitir\\?", "timeout_secs": 90}),
                ctx,
                exec,
            )
            .unwrap();
            eprintln!("--- open\n{out}");
            assert!(out.contains("[aprovação]"), "{out}");
            let id = out.split_whitespace().next().unwrap().to_string();
            let done = send(
                &json!({"id": id, "input": "s", "expect": "(?i)feito", "timeout_secs": 90}),
                ctx,
                exec,
            )
            .unwrap();
            eprintln!("--- after s\n{done}");
            let _ = close(&json!({"id": id}), ctx, exec);
        });
        assert_eq!(
            std::fs::read_to_string(ws.join("ok.txt")).unwrap().trim(),
            "aprovado"
        );
    }

    struct TestServices;

    impl crate::host::Services for TestServices {
        fn agent(
            &self,
            _: &str,
            _: crate::host::AgentRequest,
            _: &zerith_providers::Cancel,
            _: Instant,
            _: crate::host::EventSink,
        ) -> std::result::Result<String, String> {
            Err("unused".into())
        }
        fn agent_result(
            &self,
            _: &str,
            _: &str,
            _: &zerith_providers::Cancel,
            _: Instant,
        ) -> std::result::Result<String, String> {
            Err("unused".into())
        }
        fn tasks(&self, _: &str, _: &str, _: &Value) -> std::result::Result<String, String> {
            Err("unused".into())
        }
        fn skill(&self, _: &str) -> std::result::Result<crate::host::SkillLoad, String> {
            Err("unused".into())
        }
    }

    /// Opens a terminal that shows `last` and drops with exit 255 a moment
    /// later, and says what the conversation is told.
    fn notices_after_a_drop(session: &str, vendor: Option<&str>, last: &str) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let host = crate::Host::default();
        host.bind(session, Arc::new(TestServices));
        let cancel = zerith_providers::Cancel::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: Instant::now() + Duration::from_secs(10),
            timeout: Duration::from_secs(10),
            host: &host,
        };
        let command = if cfg!(windows) {
            format!("cmd /c \"echo {last}& ping -n 3 127.0.0.1 >nul & exit 255\"")
        } else {
            format!("sh -c 'echo \"{last}\"; sleep 1.5; exit 255'")
        };
        let expect = Regex::new(&regex::escape(last)).unwrap();
        let (id, _, _) = open_with_meta(
            OpenSpec {
                command: &command,
                cwd: dir.path(),
                expect: Some(&expect),
                timeout_dur: Duration::from_secs(5),
                auto_page: false,
                secrets: Vec::new(),
                vendor: vendor.map(str::to_string),
                device: vendor.map(|_| "core".to_string()),
                host: None,
                role: None,
                client: None,
                vpn: None,
                transport: None,
                login_key: None,
                ephemeral: false,
            },
            &exec,
        )
        .unwrap();
        let until = Instant::now() + Duration::from_secs(8);
        while lock()
            .get(&id)
            .is_some_and(|t| t.proc.exit_code().is_none())
        {
            assert!(Instant::now() < until, "still open");
            std::thread::sleep(Duration::from_millis(50));
        }
        crate::take_monitor_notices(session)
    }

    #[test]
    fn a_device_that_hangs_up_on_an_idle_prompt_is_not_news() {
        let me = std::process::id();
        let idle = notices_after_a_drop(&format!("idle-{me}"), Some("cisco_iosxe"), "CORE#");
        assert!(idle.is_empty(), "{idle:?}");
        // Dropped with something on the screen that is no prompt, and a
        // plain program: both are still reported.
        let mid = notices_after_a_drop(&format!("mid-{me}"), Some("cisco_iosxe"), "Building 40");
        assert_eq!(mid.len(), 1, "{mid:?}");
        let local = notices_after_a_drop(&format!("local-{me}"), None, "CORE#");
        assert_eq!(local.len(), 1, "{local:?}");
    }

    #[cfg(not(windows))]
    #[test]
    fn crashed_terminal_auto_reports_error_once_while_manual_close_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let pol = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Default,
            dir.path(),
        );
        let cancel = zerith_providers::Cancel::default();
        let session_id = format!("sess-term-crash-{}", std::process::id());
        let host = crate::Host::default();
        host.bind(&session_id, Arc::new(TestServices));
        let exec = Exec {
            cancel: &cancel,
            deadline: Instant::now() + Duration::from_secs(10),
            timeout: Duration::from_secs(10),
            host: &host,
        };
        let ctx = CallCtx {
            workspace: dir.path(),
            policy: &pol,
            memory: None,
            scope: None,
        };

        // 1. Terminal opens cleanly, waits briefly, then exits with code 42.
        let out = open(
            &json!({
                "command": "sh -c 'echo ready; sleep 0.35; echo fatal_boom >&2; exit 42'",
                "expect": "ready",
                "timeout_secs": 5
            }),
            &ctx,
            &exec,
        )
        .unwrap();
        let id = out.split_whitespace().next().unwrap().to_string();

        let deadline = Instant::now() + Duration::from_secs(5);
        while !crate::sessions_with_monitor_news().contains(&session_id) {
            if Instant::now() >= deadline {
                panic!("expected terminal crash notice for {session_id}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let notices = crate::take_monitor_notices(&session_id);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains("exit 42"), "{}", notices[0]);
        assert!(notices[0].contains("fatal_boom"), "{}", notices[0]);
        // Consumed once.
        assert!(crate::take_monitor_notices(&session_id).is_empty());
        let _ = close_terminal(&id);

        // 2. Manual close never triggers a crash notice even if process stops abnormally.
        let session_manual = format!("sess-term-manual-{}", std::process::id());
        let host_m = crate::Host::default();
        host_m.bind(&session_manual, Arc::new(TestServices));
        let exec_m = Exec {
            cancel: &cancel,
            deadline: Instant::now() + Duration::from_secs(10),
            timeout: Duration::from_secs(10),
            host: &host_m,
        };
        let out_m = open(
            &json!({
                "command": "sh -c 'echo ready2; sleep 5'",
                "expect": "ready2",
                "timeout_secs": 5
            }),
            &ctx,
            &exec_m,
        )
        .unwrap();
        let id_m = out_m.split_whitespace().next().unwrap().to_string();
        close_terminal(&id_m).unwrap();
        assert!(!crate::sessions_with_monitor_news().contains(&session_manual));
        assert!(crate::take_monitor_notices(&session_manual).is_empty());
    }
}
