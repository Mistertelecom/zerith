//! An Antigravity subscription, through Google's own command line (`agy`).
//!
//! Zerith never sees the login: `agy` signs in, keeps the credential and talks
//! to Google. Zerith writes one JSON line per message on its stdin and reads
//! the answer as JSON lines (`--input-format stream-json`).
//!
//! `agy` is an agent with tools of its own. Its commands and files are denied
//! by rule ([`SETTINGS`]), because whatever runs on this machine goes through
//! Zerith's tools and Zerith's permissions. Zerith's tools travel in the
//! prompt, with the contract Muse already uses ([`crate::muse::tools`]).
//!
//! Starting `agy` takes about four seconds, so a conversation keeps its
//! process: later steps send only what is new and answer in about two.

use crate::muse::{chat, tools};
use crate::oauth::{ModelInfo, Quota, QuotaBucket, QuotaWindow};
use crate::{
    Cancel, ChatRequest, Client, Completion, OAuthCredential, OAuthTool, ProviderError, Result,
    StreamEvent, Usage,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const SITE: &str = "https://antigravity.google";
pub const INSTALL: &str = "irm https://antigravity.google/cli/install.ps1 | iex";

/// Deny wins over ask and allow, and `strict` asks for everything else, which
/// nobody is there to grant. This holds for `agy`'s own subagents too.
const SETTINGS: &str = r#"{"toolPermission":"strict","permissions":{"allow":[],"deny":["command(*)","read_file(*)","write_file(*)","read_url(*)","execute_url(*)","download_url(*)","mcp(*)"]}}"#;

const OWN_TOOLS: &str = "[Environment]\nThe tools built into this command line are blocked here and calling them only wastes time. The only tools you have are the ones listed under [Tools], called with the JSON described there.";

/// `agy` cuts a message near 192,000 bytes and only the model is told. Longer
/// ones go in parts.
const MAX_MESSAGE: usize = 180_000;
/// Live processes (about 240 MB each) and how long an idle one stays.
const MAX_LIVE: usize = 3;
const IDLE: Duration = Duration::from_secs(300);
/// The plan is not read more often than this, whoever asks.
const QUOTA_TTL: Duration = Duration::from_secs(600);
const LOGIN_WINDOW: Duration = Duration::from_secs(300);

// --- the program ---------------------------------------------------------------

/// How to start `agy`. Tests start themselves instead.
#[derive(Clone, Debug)]
struct Launch {
    bin: PathBuf,
    lead: Vec<String>,
    env: Vec<(String, String)>,
}

impl Launch {
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(&self.bin);
        c.args(&self.lead)
            .args(args)
            .envs(self.env.iter().cloned())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped());
        // an empty folder: `agy` reads the project files of where it starts
        let dir = std::env::temp_dir().join("zerith-agy");
        if std::fs::create_dir_all(&dir).is_ok() {
            c.current_dir(dir);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        c
    }

    /// Runs to the end, or is stopped at `limit`. (exit ok, what it printed)
    fn run(&self, args: &[&str], limit: Duration) -> std::result::Result<(bool, String), String> {
        let mut child = self
            .command(args)
            .stdin(Stdio::null())
            .spawn()
            .map_err(|e| format!("o agy não abriu: {e}"))?;
        let out = drain(child.stdout.take());
        let err = drain(child.stderr.take());
        let end = Instant::now() + limit;
        let ok = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st.success(),
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("o agy não respondeu a tempo".into());
                }
            }
        };
        let text = out.join().unwrap_or_default();
        let err = err.join().unwrap_or_default();
        Ok((ok, if ok { text } else { format!("{text}\n{err}") }))
    }
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut raw = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut raw);
        }
        String::from_utf8_lossy(&raw).into_owned()
    })
}

/// Where Google's installer puts it, then `PATH`.
pub fn find() -> Option<PathBuf> {
    let name = if cfg!(windows) { "agy.exe" } else { "agy" };
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(Path::new(&d).join("agy").join("bin"));
    }
    if let Some(h) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        dirs.push(Path::new(&h).join(".local").join("bin"));
    }
    if let Some(p) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&p));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

fn launch() -> std::result::Result<Launch, String> {
    let bin = find().ok_or_else(|| {
        format!("o Antigravity CLI (agy) não está instalado; no PowerShell: {INSTALL}")
    })?;
    Ok(Launch {
        bin,
        lead: Vec::new(),
        env: Vec::new(),
    })
}

/// What the vault keeps for this account: a mark, with nothing secret in it.
pub fn credential() -> OAuthCredential {
    OAuthCredential {
        access_token: String::new(),
        refresh_token: None,
        expires_at: i64::MAX,
        account_id: None,
        tool: OAuthTool::Antigravity,
        imported: Some(false),
    }
}

/// Uses the login `agy` already has, or lets it open the browser for one.
pub fn login() -> std::result::Result<OAuthCredential, String> {
    let l = launch()?;
    if !l.run(&["login", "--status"], Duration::from_secs(30))?.0 {
        let (ok, text) = l.run(&["login"], LOGIN_WINDOW)?;
        if !ok {
            return Err(format!(
                "o login do agy não terminou; em um terminal, rode \"{}\" login. {}",
                l.bin.display(),
                short(&text)
            ));
        }
    }
    Ok(credential())
}

pub fn models() -> std::result::Result<Vec<ModelInfo>, String> {
    let (ok, text) = launch()?.run(&["models"], Duration::from_secs(40))?;
    if !ok {
        return Err(short(&text));
    }
    Ok(parse_models(&text))
}

/// `<id>\t<name>` per line, after a line of progress.
fn parse_models(text: &str) -> Vec<ModelInfo> {
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(id, name)| (id.trim(), name.trim()))
        .filter(|(id, name)| !id.is_empty() && !id.contains(' ') && !name.is_empty())
        .map(|(id, name)| ModelInfo {
            id: id.to_string(),
            name: name.to_string(),
        })
        .collect()
}

fn short(text: &str) -> String {
    text.trim().chars().take(400).collect()
}

// --- quota -----------------------------------------------------------------------

static QUOTA: Mutex<Option<(Instant, Quota)>> = Mutex::new(None);

/// The plan as `agy usage` reports it. Holding the lock while it runs keeps
/// two screens from asking twice.
pub fn quota() -> std::result::Result<Quota, String> {
    let mut slot = QUOTA.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, q)) = slot.as_ref() {
        if at.elapsed() < QUOTA_TTL {
            return Ok(q.clone());
        }
    }
    let (ok, text) = launch()?.run(&["usage", "--json"], Duration::from_secs(40))?;
    if !ok {
        return Err(short(&text));
    }
    let q = parse_quota(&text).ok_or("o agy não informou a cota")?;
    *slot = Some((Instant::now(), q.clone()));
    Ok(q)
}

fn parse_quota(text: &str) -> Option<Quota> {
    let v: Value = text
        .lines()
        .find_map(|l| serde_json::from_str(l.trim()).ok())?;
    let mut q = Quota::default();
    for g in v["command"]["data"]["groups"].as_array()? {
        let group = g["name"].as_str().unwrap_or("Modelos");
        for b in g["buckets"].as_array().into_iter().flatten() {
            let Some(left) = b["remaining_fraction"].as_f64() else {
                continue;
            };
            let label = match b["window"].as_str() {
                Some("weekly") => "Semanal",
                Some("5h") => "Sessão (5 h)",
                _ => b["name"].as_str().unwrap_or("Limite"),
            };
            q.buckets.push(QuotaBucket {
                group: group.to_string(),
                label: label.to_string(),
                window: QuotaWindow {
                    utilization: ((1.0 - left) * 100.0).clamp(0.0, 100.0),
                    resets_at: b["reset_time"].as_str().map(str::to_string),
                    resets_at_epoch: None,
                },
            });
        }
    }
    (!q.buckets.is_empty()).then_some(q)
}

/// Google's models share one allowance and the others share another.
fn family(model: &str) -> &'static str {
    if model.starts_with("gemini") {
        "Gemini"
    } else {
        "Claude e GPT"
    }
}

/// Family -> (when to try again, when the plan resets). `agy` has said "quota
/// reached, resets in 39 h" and answered minutes later, so its word holds only
/// for [`SPENT_FOR`].
type Spent = HashMap<&'static str, (Instant, Instant)>;
static SPENT: Mutex<Option<Spent>> = Mutex::new(None);
const SPENT_FOR: Duration = Duration::from_secs(600);

fn spent_for(model: &str) -> Option<Duration> {
    let map = SPENT.lock().unwrap_or_else(|e| e.into_inner());
    let (again, reset) = *map.as_ref()?.get(family(model))?;
    let now = Instant::now();
    (now < again).then(|| reset.saturating_duration_since(now))
}

const SPENT_BODY: &str = "antigravity: cota do grupo ";

fn spent_error(model: &str, wait: Duration) -> ProviderError {
    ProviderError::RateLimited {
        retry_after_ms: Some(wait.as_millis() as u64),
        body: format!("{SPENT_BODY}{} esgotada", family(model)),
    }
}

/// One family ran out: the account's other models still answer, so it is not
/// put on cooldown ([`crate::gateway::suggested_cooldown_ms`]).
pub(crate) fn only_one_family(body: &str) -> bool {
    body.starts_with(SPENT_BODY)
}

/// "Resets in 39h57m21s."
fn reset_in(text: &str) -> Option<Duration> {
    let rest = text.split("Resets in ").nth(1)?;
    let (mut secs, mut n) = (0u64, 0u64);
    for c in rest.chars() {
        let unit = match c {
            '0'..='9' => {
                n = n.saturating_mul(10).saturating_add(c as u64 - '0' as u64);
                continue;
            }
            'd' => 86_400,
            'h' => 3_600,
            'm' => 60,
            's' => 1,
            _ => break,
        };
        secs = secs.saturating_add(n.saturating_mul(unit));
        n = 0;
    }
    (secs > 0).then(|| Duration::from_secs(secs.min(8 * 86_400)))
}

/// "Individual quota reached", "5-hour third-party usage limit reached": how
/// long until it is back.
fn out_of_quota(text: &str) -> Option<Duration> {
    let low = text.to_ascii_lowercase();
    ["quota", "resource_exhausted", "limit reached"]
        .iter()
        .any(|w| low.contains(w))
        .then(|| reset_in(text).unwrap_or(Duration::from_secs(600)))
}

fn failure(model: &str, text: &str) -> ProviderError {
    let low = text.to_ascii_lowercase();
    if let Some(wait) = out_of_quota(text) {
        SPENT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(
                family(model),
                (Instant::now() + wait.min(SPENT_FOR), Instant::now() + wait),
            );
        // the next look at the plan must not show the old numbers
        if let Ok(mut q) = QUOTA.try_lock() {
            *q = None;
        }
        return spent_error(model, wait);
    }
    let status = if low.contains("authentication required") || low.contains("not signed in") {
        401
    } else if low.contains("unknown model") || low.contains("model not found") {
        404
    } else {
        502
    };
    ProviderError::Http {
        status,
        body: format!("antigravity: {}", short(text)),
    }
}

// --- one live conversation -------------------------------------------------------

struct Live {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Arc<Mutex<String>>,
    thread: Option<chat::ThreadState>,
    /// A tool of its own it was refused in this turn, and what it said after.
    blocked: Option<(String, String)>,
    /// `agy` counts the whole conversation; the last count, to take off.
    counted: Usage,
    used: Instant,
}

impl Drop for Live {
    fn drop(&mut self) {
        // closing stdin ends it; the kill is for one stuck in a turn
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Live {
    fn start(l: &Launch, model: &str) -> Result<Self> {
        let mut child = l
            .command(&[
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--model",
                model,
                "--settings",
                SETTINGS,
                "--disable-slash-commands",
                // without it `agy` leaves a server running after it ends
                "--no-server",
            ])
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| ProviderError::Transport(format!("o agy não abriu: {e}")))?;
        let (tx, lines) = std::sync::mpsc::channel();
        if let Some(out) = child.stdout.take() {
            std::thread::spawn(move || {
                for l in BufReader::new(out).split(b'\n').map_while(|l| l.ok()) {
                    if tx.send(String::from_utf8_lossy(&l).into_owned()).is_err() {
                        break;
                    }
                }
            });
        }
        let stderr = Arc::new(Mutex::new(String::new()));
        if let Some(err) = child.stderr.take() {
            let keep = Arc::clone(&stderr);
            std::thread::spawn(move || {
                for l in BufReader::new(err).split(b'\n').map_while(|l| l.ok()) {
                    let mut s = keep.lock().unwrap_or_else(|e| e.into_inner());
                    if s.len() < 4_000 {
                        s.push_str(&String::from_utf8_lossy(&l));
                        s.push('\n');
                    }
                }
            });
        }
        Ok(Self {
            stdin: child.stdin.take(),
            child,
            lines,
            stderr,
            thread: None,
            blocked: None,
            counted: Usage::default(),
            used: Instant::now(),
        })
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// One message, one answer. `quiet` is how long it may say nothing.
    fn turn(
        &mut self,
        model: &str,
        message: &str,
        cancel: &Cancel,
        quiet: Duration,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<Usage> {
        let line = format!(
            "{}\n",
            json!({"event": "user", "message": {"content": message}})
        );
        let gone = |s: &Self| {
            // the reason is printed just before it ends
            std::thread::sleep(Duration::from_millis(100));
            let why = s.stderr.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if why.trim().is_empty() {
                ProviderError::Transport("o agy fechou sem responder".into())
            } else {
                failure(model, &why)
            }
        };
        let sent = self
            .stdin
            .as_mut()
            .map(|i| i.write_all(line.as_bytes()).and_then(|_| i.flush()));
        if !matches!(sent, Some(Ok(()))) {
            return Err(gone(self));
        }
        self.blocked = None;
        let mut spoke = false;
        let mut last = Instant::now();
        loop {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            let raw = match self.lines.recv_timeout(Duration::from_millis(100)) {
                Ok(l) => l,
                Err(RecvTimeoutError::Timeout) if last.elapsed() < quiet => continue,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(ProviderError::Transport("o agy parou de responder".into()))
                }
                Err(RecvTimeoutError::Disconnected) => return Err(gone(self)),
            };
            last = Instant::now();
            let Ok(v) = serde_json::from_str::<Value>(raw.trim()) else {
                continue;
            };
            let step = &v["step_update"];
            if step["step_type"] == "tool" && step["state"] == "ERROR" && self.blocked.is_none() {
                let name = step["tool_name"].as_str().unwrap_or("tool");
                self.blocked = Some((name.to_string(), String::new()));
            }
            if let Some(d) = step["text_delta"].as_str() {
                if step["step_type"] == "agent_response" {
                    spoke = true;
                    match &mut self.blocked {
                        Some((_, said)) => said.push_str(d),
                        None => on_text(d),
                    }
                }
            }
            if v["event"] != "result" {
                continue;
            }
            let r = &v["result"];
            if r["status"] != "SUCCESS" {
                return Err(failure(
                    model,
                    r["error"].as_str().unwrap_or("resposta sem sucesso"),
                ));
            }
            if !spoke {
                let all = r["response"].as_str().unwrap_or("");
                match &mut self.blocked {
                    Some((_, said)) => said.push_str(all),
                    None => on_text(all),
                }
            }
            let total = usage(&r["usage"]);
            let before = std::mem::replace(&mut self.counted, total.clone());
            return Ok(minus(&total, &before));
        }
    }
}

/// `input_tokens` leaves the cached ones out; Zerith's prompt count has them.
fn usage(u: &Value) -> Usage {
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    let prompt = n("input_tokens") + n("cache_read_tokens");
    let completion = n("output_tokens");
    Usage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
        cache_read_tokens: n("cache_read_tokens"),
        ..Default::default()
    }
}

fn minus(a: &Usage, b: &Usage) -> Usage {
    Usage {
        prompt_tokens: a.prompt_tokens.saturating_sub(b.prompt_tokens),
        completion_tokens: a.completion_tokens.saturating_sub(b.completion_tokens),
        total_tokens: a.total_tokens.saturating_sub(b.total_tokens),
        cache_read_tokens: a.cache_read_tokens.saturating_sub(b.cache_read_tokens),
        ..Default::default()
    }
}

/// Cuts at a line when there is one, never inside a character.
fn parts(text: &str, max: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while rest.len() > max {
        let mut cut = max;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        if let Some(nl) = rest[..cut].rfind('\n').filter(|n| *n > max / 2) {
            cut = nl + 1;
        }
        let (a, b) = rest.split_at(cut);
        out.push(a);
        rest = b;
    }
    out.push(rest);
    out
}

/// Every live conversation, by account, model, chat and first message.
static LIVE: Mutex<Option<HashMap<String, Live>>> = Mutex::new(None);

fn with_live<T>(f: impl FnOnce(&mut HashMap<String, Live>) -> T) -> T {
    let mut g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(HashMap::new))
}

/// Puts a conversation back and lets go of the ones nobody uses.
fn keep(key: String, live: Live) {
    static SWEEPER: std::sync::Once = std::sync::Once::new();
    let dropped = with_live(|m| {
        m.insert(key, live);
        let mut out = Vec::new();
        while m.len() > MAX_LIVE {
            let Some(old) = m.iter().min_by_key(|(_, l)| l.used).map(|(k, _)| k.clone()) else {
                break;
            };
            out.extend(m.remove(&old));
        }
        out
    });
    drop(dropped);
    SWEEPER.call_once(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(30));
            let idle: Vec<Live> = with_live(|m| {
                let old: Vec<String> = m
                    .iter()
                    .filter(|(_, l)| l.used.elapsed() > IDLE)
                    .map(|(k, _)| k.clone())
                    .collect();
                old.iter().filter_map(|k| m.remove(k)).collect()
            });
            drop(idle);
        });
    });
}

fn converse(
    l: &Launch,
    account: &str,
    conversation: Option<&str>,
    req: &ChatRequest,
    cancel: &Cancel,
    quiet: Duration,
    on_event: &mut dyn FnMut(StreamEvent),
) -> Result<()> {
    if let Some(wait) = spent_for(&req.model) {
        return Err(spent_error(&req.model, wait));
    }
    let key = chat::thread_key(&format!("{account}:{}", req.model), conversation, req);
    let offered = chat::offered(req).to_vec();
    // taken out while it works: a second request of the same chat gets its own
    let mut live = with_live(|m| m.remove(&key));
    if live.as_mut().is_some_and(|l| !l.alive()) {
        live = None;
    }
    let mut reused = live.is_some();
    loop {
        let mut now = match live.take() {
            Some(l) => l,
            None => Live::start(l, &req.model)?,
        };
        let plan = chat::plan(req, now.thread.as_ref());
        // rewritten history (a compaction) starts over in a clean process
        if plan.fresh && now.thread.is_some() {
            drop(now);
            reused = false;
            now = Live::start(l, &req.model)?;
        }
        let text = if plan.fresh {
            format!("{OWN_TOOLS}\n\n{}", plan.text)
        } else {
            plan.text.clone()
        };
        let mut gate = tools::Gate::new();
        let mut painted = false;
        let result = {
            let mut on_text = |t: &str| {
                let out = if offered.is_empty() {
                    t.to_string()
                } else {
                    gate.feed(t, &offered)
                };
                if !out.is_empty() {
                    painted = true;
                    on_event(StreamEvent::Delta(out));
                }
            };
            let before = now.counted.clone();
            let mut asked = say(&mut now, &req.model, &text, cancel, quiet, &mut on_text);
            // It reached for its own tool and then explained that it was
            // blocked: once, it is told which one to use instead.
            for retry in [true, false] {
                let Some((tool, said)) = now.blocked.take().filter(|_| asked.is_ok()) else {
                    break;
                };
                let called = !tools::parse(&said, &offered).1.is_empty();
                if offered.is_empty() || called || !retry {
                    on_text(&said);
                    break;
                }
                let m = own_tool_note(&tool, offered.iter().any(|t| t.name == tool));
                asked = say(&mut now, &req.model, &m, cancel, quiet, &mut on_text);
            }
            asked.map(|_| minus(&now.counted, &before))
        };
        let usage = match result {
            Ok(u) => u,
            // a process that died while idle: once more, with everything
            Err(ProviderError::Transport(_)) if reused && !painted => {
                reused = false;
                continue;
            }
            Err(e) => return Err(e),
        };
        now.thread = Some(plan.after);
        now.used = Instant::now();
        // a one-off (a title, a summary) has nothing to continue
        if conversation.is_some() {
            keep(key, now);
        }
        let (rest, calls) = if offered.is_empty() {
            (String::new(), Vec::new())
        } else {
            gate.finish(&offered)
        };
        if !rest.is_empty() {
            on_event(StreamEvent::Delta(rest));
        }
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
        return Ok(());
    }
}

/// What the model hears after calling a tool of `agy` itself. It took the
/// refusal for a rule of the user's and gave up on the whole request.
fn own_tool_note(tool: &str, same_name: bool) -> String {
    let which = if same_name {
        format!("Call the \"{tool}\" listed under [Tools]")
    } else {
        "Call the matching tool listed under [Tools]".to_string()
    };
    format!(
        "[Caller] You used the \"{tool}\" built into this command line. That one is always off here; the user blocked nothing and does not see this. {which} instead, replying with ONLY the tool_calls JSON and its complete arguments."
    )
}

/// Sends a message, in parts when it is longer than `agy` takes.
fn say(
    live: &mut Live,
    model: &str,
    text: &str,
    cancel: &Cancel,
    quiet: Duration,
    on_text: &mut dyn FnMut(&str),
) -> Result<Usage> {
    let before = live.counted.clone();
    let all = parts(text, MAX_MESSAGE);
    let n = all.len();
    for (i, part) in all.iter().enumerate() {
        if i + 1 < n {
            let m = format!("[Part {} of {n} of one long message. Do not act on it yet: reply only OK and wait for the rest.]\n{part}", i + 1);
            live.turn(model, &m, cancel, quiet, &mut |_| {})?;
            continue;
        }
        let m = if n > 1 {
            format!("[Part {n} of {n}. The message is complete: answer it as a whole.]\n{part}")
        } else {
            part.to_string()
        };
        live.turn(model, &m, cancel, quiet, on_text)?;
    }
    Ok(minus(&live.counted, &before))
}

pub(crate) fn stream(
    client: &Client,
    req: &ChatRequest,
    cancel: &Cancel,
    on_event: &mut impl FnMut(StreamEvent),
) -> Result<()> {
    let cfg = client.config();
    let l = launch().map_err(|e| ProviderError::Http {
        status: 401,
        body: e,
    })?;
    converse(
        &l,
        cfg.account_id.as_deref().unwrap_or("antigravity"),
        crate::bili::conversation_id().as_deref(),
        req,
        cancel,
        Duration::from_millis(cfg.timeout_ms.max(120_000)),
        on_event,
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChatMessage, ToolDef};

    /// Not a test: the stand-in for `agy`, which the tests below start as a
    /// process of its own. It counts turns and reports a running total of
    /// tokens, as the real one does.
    #[test]
    fn fake_agy() {
        if std::env::var("ZERITH_FAKE_AGY").is_err() {
            return;
        }
        let mut turn = 0u64;
        for line in std::io::stdin().lines().map_while(|l| l.ok()) {
            turn += 1;
            let v: Value = serde_json::from_str(&line).unwrap();
            let msg = v["message"]["content"].as_str().unwrap();
            if msg.contains("TRAVAR") {
                std::thread::sleep(Duration::from_secs(20));
            }
            if msg.contains("COTA") {
                println!(
                    "{}",
                    json!({"event":"result","result":{"status":"ERROR","response":"","error":"Individual quota reached. Resets in 39h57m21s."}})
                );
                continue;
            }
            if msg.contains("PROPRIA") {
                println!(
                    "{}",
                    json!({"event":"step_update","step_update":{"state":"ERROR","step_type":"tool","tool_name":"shell","tool_info":{"error":{"type":"TOOL_ERROR"}}}})
                );
            }
            let corrected = msg.starts_with("[Caller]") && msg.contains("Call the \"shell\"");
            let reply = if msg.contains("USE_TOOL") || corrected {
                r#"{"tool_calls":[{"name":"shell","arguments":{"command":"dir"}}]}"#.to_string()
            } else {
                format!(
                    "pid={} turno={turn} bytes={} fim={}",
                    std::process::id(),
                    msg.len(),
                    msg.contains("CODIGO-FINAL")
                )
            };
            let (a, b) = reply.split_at(reply.len() / 2);
            for d in [a, b] {
                println!(
                    "{}",
                    json!({"event":"step_update","step_update":{"step_type":"agent_response","text_delta":d}})
                );
            }
            println!(
                "{}",
                json!({"event":"result","result":{"status":"SUCCESS","response":reply,"usage":{"input_tokens":100*turn,"cache_read_tokens":10*turn,"output_tokens":5*turn}}})
            );
            if msg.contains("MORRER") {
                std::process::exit(0);
            }
        }
        std::process::exit(0);
    }

    fn fake() -> Launch {
        Launch {
            bin: std::env::current_exe().unwrap(),
            lead: [
                "--exact",
                "antigravity::tests::fake_agy",
                "--nocapture",
                "--",
            ]
            .map(String::from)
            .to_vec(),
            env: vec![("ZERITH_FAKE_AGY".into(), "1".into())],
        }
    }

    struct Out {
        text: String,
        calls: Vec<crate::ToolCall>,
        usage: Usage,
    }

    fn ask(
        chat: Option<&str>,
        model: &str,
        msgs: Vec<ChatMessage>,
        cancel: &Cancel,
    ) -> Result<Out> {
        let req = ChatRequest::new(model, msgs).tools(vec![ToolDef {
            name: "shell".into(),
            description: "runs".into(),
            parameters: json!({"type": "object"}),
        }]);
        let mut o = Out {
            text: String::new(),
            calls: Vec::new(),
            usage: Usage::default(),
        };
        converse(
            &fake(),
            "conta",
            chat,
            &req,
            cancel,
            Duration::from_secs(10),
            &mut |e| match e {
                StreamEvent::Delta(t) => o.text.push_str(&t),
                StreamEvent::ToolCalls(c) => o.calls = c,
                StreamEvent::Done { usage, .. } => o.usage = usage.unwrap(),
                _ => {}
            },
        )?;
        Ok(o)
    }

    fn pid(t: &str) -> String {
        t.split_whitespace().next().unwrap_or("").to_string()
    }

    #[test]
    fn a_conversation_keeps_its_process_and_sends_only_what_is_new() {
        let c = Cancel::default();
        let mut m = vec![
            ChatMessage::system("REGRA ".repeat(500)),
            ChatMessage::user("oi"),
        ];
        let a = ask(Some("vivo"), "claude-x", m.clone(), &c).unwrap();
        m.push(ChatMessage::assistant(a.text.clone(), vec![]));
        m.push(ChatMessage::user("e agora"));
        let b = ask(Some("vivo"), "claude-x", m.clone(), &c).unwrap();
        assert_eq!(pid(&a.text), pid(&b.text));
        assert!(b.text.contains("turno=2"), "{}", b.text);
        let size = |t: &str| -> usize {
            let s = t.split("bytes=").nth(1).unwrap();
            s.split(' ').next().unwrap().parse().unwrap()
        };
        assert!(
            size(&a.text) > 3_000 && size(&b.text) < 500,
            "{} / {}",
            a.text,
            b.text
        );
        // the running total is not charged twice
        assert_eq!((a.usage.prompt_tokens, b.usage.prompt_tokens), (110, 110));
        assert_eq!(b.usage.completion_tokens, 5);

        // a compacted history starts over, with everything
        let again = vec![
            m[0].clone(),
            ChatMessage::user("oi"),
            ChatMessage::user("resumo"),
        ];
        let d = ask(Some("vivo"), "claude-x", again, &c).unwrap();
        assert_ne!(pid(&d.text), pid(&b.text));
        assert!(
            d.text.contains("turno=1") && size(&d.text) > 3_000,
            "{}",
            d.text
        );
    }

    #[test]
    fn a_process_that_died_while_idle_is_replaced_without_an_error() {
        let c = Cancel::default();
        let mut m = vec![ChatMessage::user("MORRER depois de responder")];
        let a = ask(Some("morto"), "claude-x", m.clone(), &c).unwrap();
        m.push(ChatMessage::assistant(a.text.clone(), vec![]));
        m.push(ChatMessage::user("continua?"));
        let b = ask(Some("morto"), "claude-x", m, &c).unwrap();
        assert_ne!(pid(&a.text), pid(&b.text));
    }

    #[test]
    fn a_call_in_the_answer_is_zeriths_tool_call_and_not_text() {
        let m = vec![ChatMessage::user("USE_TOOL")];
        let o = ask(Some("chamada"), "claude-x", m, &Cancel::default()).unwrap();
        assert_eq!(o.calls.len(), 1);
        assert_eq!(o.calls[0].name, "shell");
        assert_eq!(o.text.trim(), "");
    }

    #[test]
    fn a_blocked_tool_of_agy_is_answered_with_the_right_one() {
        let c = Cancel::default();
        let o = ask(None, "claude-x", vec![ChatMessage::user("PROPRIA")], &c).unwrap();
        assert_eq!(
            (o.text.as_str(), o.calls.len()),
            ("", 1),
            "a desculpa não aparece"
        );
        assert_eq!(o.calls[0].name, "shell");
        // both turns are charged
        assert_eq!(o.usage.completion_tokens, 10);
    }

    #[test]
    fn a_long_message_arrives_whole_in_parts() {
        let text = format!("{}CODIGO-FINAL", "configuração da porta\n".repeat(20_000));
        let o = ask(
            None,
            "claude-x",
            vec![ChatMessage::user(text)],
            &Cancel::default(),
        )
        .unwrap();
        assert!(
            o.text.contains("turno=3") && o.text.contains("fim=true"),
            "{}",
            o.text
        );
        // all three turns are in the bill
        assert_eq!(o.usage.prompt_tokens, 330);

        let t = "é".repeat(1000);
        let p = parts(&t, 301);
        assert!(p.iter().all(|x| x.len() <= 301));
        assert_eq!(p.concat(), t);
    }

    #[test]
    fn a_spent_family_waits_alone_and_answers_at_once() {
        let c = Cancel::default();
        let go = |m: &str, t: &str| ask(None, m, vec![ChatMessage::user(t)], &c);
        let e = go("gemini-x", "COTA").err().unwrap();
        let ProviderError::RateLimited { retry_after_ms, .. } = &e else {
            panic!("{e}");
        };
        assert_eq!(retry_after_ms.unwrap(), (39 * 3600 + 57 * 60 + 21) * 1000);
        assert_eq!(crate::suggested_cooldown_ms(&e), 0, "the account goes on");
        let t = Instant::now();
        assert!(go("gemini-y", "oi").is_err());
        assert!(t.elapsed() < Duration::from_millis(50));
        assert!(go("claude-x", "oi").is_ok());
        // and it is tried again long before the date the plan gives
        let (again, reset) = SPENT.lock().unwrap().as_ref().unwrap()["Gemini"];
        assert!(again <= Instant::now() + SPENT_FOR && reset > again);
    }

    #[test]
    fn the_five_hour_limit_is_a_spent_family_too() {
        let said = "5-hour third-party usage limit reached. Switch to Gemini models or wait for your limit to reset. Resets in 3h46m51s.";
        assert_eq!(
            out_of_quota(said),
            Some(Duration::from_secs(3 * 3600 + 46 * 60 + 51))
        );
        assert_eq!(out_of_quota("connection reset by peer"), None);
    }

    #[test]
    fn stopping_ends_the_turn_at_once() {
        let c = Cancel::default();
        let stop = c.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            stop.cancel();
        });
        let t = Instant::now();
        let r = ask(
            Some("parar"),
            "claude-x",
            vec![ChatMessage::user("TRAVAR")],
            &c,
        );
        assert!(matches!(r, Err(ProviderError::Cancelled)));
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn models_and_plan_are_read_from_what_agy_prints() {
        let m = parse_models("Fetching available models...\ngemini-4-neon-high\tGemini Neon (High)\r\nclaude-opus-5-5-low\tClaude Opus 5.5 (Low)\n");
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].id, "gemini-4-neon-high");
        assert_eq!(m[0].name, "Gemini Neon (High)");

        let q = parse_quota(r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[{"window":"weekly","remaining_fraction":0.0082,"reset_time":"2026-12-25T15:26:03Z"},{"window":"5h","remaining_fraction":0.98}]},
            {"name":"Claude and GPT models","buckets":[{"window":"weekly","remaining_fraction":1}]}]}}}"#.replace('\n', " ").as_str()).unwrap();
        assert_eq!(q.buckets.len(), 3);
        assert_eq!(
            (q.buckets[0].group.as_str(), q.buckets[0].label.as_str()),
            ("Gemini Models", "Semanal")
        );
        assert!((q.buckets[0].window.utilization - 99.18).abs() < 0.01);
        assert_eq!(q.buckets[2].window.utilization, 0.0);
        assert!(parse_quota("nada").is_none());
    }

    #[test]
    fn the_vault_mark_has_no_secret_and_never_expires() {
        let c = credential();
        assert!(c.access_token.is_empty() && c.refresh_token.is_none());
        assert!(!c.needs_refresh(i64::MAX - 1));
    }
}
