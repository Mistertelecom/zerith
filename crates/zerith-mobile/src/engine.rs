//! The turn engine: one agent turn, wired the way `zerith-desktop/src/turn.rs`
//! wires it (Store, SqliteMemory, skills, plugins, MCP, policy, tools, guards,
//! approvals, questions, inbox, cancel) but without Tauri. Providers and
//! accounts resolve through [`crate::wire::configured_providers_from`], copied
//! from `zerith-desktop/src/wire.rs`.
//!
//! [`TurnExecutor`] is the seam the HTTP layer talks to. The real
//! implementation is [`RuntimeExecutor`]; tests inject a scripted executor and
//! exercise the whole HTTP/SSE surface without calling a model.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use serde_json::{json, Value};
use zerith_memory::{MemoryBackend, SqliteMemory};
use zerith_providers::{explain, Cancel, Client, ProviderError};
use zerith_runtime::{
    run_agent_turn, AgentOptions, ApprovalGate, InboxReceiver, QuestionGate, RunError, RunEvent,
    TurnContext,
};
use zerith_security::{Mode, ModeHandle, Policy};
use zerith_sessions::Store;
use zerith_tools::Registry;

/// Everything the engine needs from the request, resolved by the hub.
#[derive(Debug, Clone)]
pub struct TurnJob {
    pub turn_id: String,
    pub session_id: String,
    /// User text as received (trimmed by the hub).
    pub text: String,
    /// Effective model spec (`account:model`, `provider/model`, combo name,
    /// bare model). Empty when nothing is configured: the engine then falls
    /// back to the provider's default or fails with a readable message.
    pub model: String,
    /// Effective permission mode. The hub guarantees this is never `Bypass`
    /// for a mobile request; `Plan` / `AcceptEdits` / `Default` / `DontAsk`
    /// (the last only when the local configuration chose it).
    pub mode: Mode,
    pub reasoning_effort: Option<String>,
    /// Zerith data root: `zerith.db`, `settings.toml`, `skills/`, `plugins/`.
    pub root: PathBuf,
    /// Workspace for sessions without a folder of their own.
    pub default_workspace: PathBuf,
}

/// The channels a running turn exposes to the host: cancel, approval answers,
/// question answers and steering messages. Created by the hub for each turn.
pub struct TurnIo {
    pub cancel: Cancel,
    pub approvals: ApprovalGate,
    pub questions: QuestionGate,
    pub inbox: Option<InboxReceiver>,
}

/// How a turn ended. The hub turns this into the single terminal SSE event.
#[derive(Debug, Clone, PartialEq)]
pub enum ExecOutcome {
    Done(crate::types::DoneReport),
    Failed(String),
    Cancelled,
}

/// Executes one turn, emitting non-terminal events as `(type, data)` pairs in
/// the order they happen. The executor must not emit `done`, `failed` or
/// `cancelled`; it returns the outcome and the hub publishes the terminal
/// event exactly once.
pub trait TurnExecutor: Send + Sync {
    fn execute(&self, job: &TurnJob, io: &TurnIo, emit: &mut dyn FnMut(&str, Value))
        -> ExecOutcome;
}

/// The production executor: the real Zerith runtime with tools, providers and
/// persistence.
#[derive(Debug, Default, Clone, Copy)]
pub struct RuntimeExecutor;

impl TurnExecutor for RuntimeExecutor {
    fn execute(
        &self,
        job: &TurnJob,
        io: &TurnIo,
        emit: &mut dyn FnMut(&str, Value),
    ) -> ExecOutcome {
        run_runtime_turn(job, io, emit)
    }
}

/// Mobile permission modes accepted from the app. `bypass` (and `dontAsk`)
/// remain refused: the phone may ask for `default`, `acceptEdits`, `plan` or
/// guarded `autoSafe`.
pub const APP_MODES: [&str; 4] = ["default", "acceptEdits", "plan", "autoSafe"];

/// Resolves the effective mode of a turn.
///
/// - `requested` present: must be one of [`APP_MODES`] (plus `auto-safe` alias);
///   everything else is an error (the HTTP layer answers 400 `bad_request`).
/// - `requested` absent: the mode configured in the local permissions
///   (`Policy::from_settings`), clamped so the mobile backend never runs in
///   unrestricted `Bypass`. `DontAsk` and `AutoSafe` are preserved.
pub fn resolve_mode(requested: Option<&str>, configured: Mode) -> Result<Mode, String> {
    match requested {
        Some(raw) => match raw {
            "default" => Ok(Mode::Default),
            "acceptEdits" => Ok(Mode::AcceptEdits),
            "plan" => Ok(Mode::Plan),
            "autoSafe" | "auto-safe" => Ok(Mode::AutoSafe),
            "bypass" | "bypassPermissions" | "dontAsk" | "dont-ask" => Err(format!(
                "modo {raw:?} não é permitido no app móvel; use default, acceptEdits, plan ou autoSafe"
            )),
            other => Err(format!(
                "modo inválido {other:?}; use default, acceptEdits, plan ou autoSafe"
            )),
        },
        None => Ok(match configured {
            Mode::Bypass => Mode::Default,
            other => other,
        }),
    }
}

/// `reasoningEffort` accepts `low`, `medium`, `high` (or absent/empty).
pub fn validate_reasoning_effort(raw: Option<&str>) -> Result<Option<String>, String> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(v @ ("low" | "medium" | "high")) => Ok(Some(v.to_string())),
        Some(other) => Err(format!(
            "reasoningEffort inválido {other:?}; use low, medium ou high"
        )),
    }
}

/// Maps the runtime's [`RunEvent`] to the mobile protocol's `(type, data)`.
/// `Done` and `SubagentUsage` are internal and have no SSE event; the hub
/// publishes the terminal `done`/`failed`/`cancelled` from the real report.
pub fn run_event_to_mobile(ev: RunEvent) -> Option<(&'static str, Value)> {
    Some(match ev {
        RunEvent::Delta(text) => ("delta", json!({ "text": text })),
        RunEvent::Reasoning(text) => ("reasoning", json!({ "text": text })),
        RunEvent::Done { .. } | RunEvent::SubagentUsage { .. } => return None,
        RunEvent::Step { n } => ("step", json!({ "n": n })),
        RunEvent::ToolCall { id, name, args } => {
            ("tool_call", json!({ "id": id, "name": name, "args": args }))
        }
        RunEvent::ToolResult {
            id,
            name,
            ok,
            output_preview,
        } => (
            "tool_result",
            json!({
                "id": id,
                "name": name,
                "ok": ok,
                // The runtime caps previews at 4000 chars; the contract lets the
                // backend cap at 8000 so it always fits the relay.
                "preview": crate::util::truncate_chars(&output_preview, 8000),
            }),
        ),
        RunEvent::ApprovalNeeded {
            id,
            tool,
            summary,
            always,
        } => (
            "approval",
            json!({ "id": id, "tool": tool, "summary": summary, "always": always }),
        ),
        RunEvent::Notice { text } => ("notice", json!({ "text": text })),
        RunEvent::Usage {
            input,
            output,
            cache_read,
            cache_write,
            ttft_ms,
            window,
        } => (
            "usage",
            json!({
                "input": input,
                "output": output,
                "cacheRead": cache_read,
                "cacheWrite": cache_write,
                "ttftMs": ttft_ms,
                "window": window,
            }),
        ),
        RunEvent::Compacted { before, after } => {
            ("compacted", json!({ "before": before, "after": after }))
        }
        RunEvent::Tasks { items } => {
            let items: Vec<Value> = items
                .iter()
                .map(|t| {
                    json!({
                        "id": t.id,
                        "sessionId": t.session_id,
                        "subject": t.subject,
                        "description": t.description,
                        "status": t.status.as_str(),
                        "blocks": t.blocks,
                        "blockedBy": t.blocked_by,
                        "createdAt": t.created_at,
                        "updatedAt": t.updated_at,
                    })
                })
                .collect();
            ("tasks", json!({ "items": items }))
        }
        RunEvent::Subagent {
            id,
            name,
            state,
            summary,
            model,
        } => (
            "subagent",
            json!({
                "id": id,
                "name": name,
                "state": state,
                "summary": summary,
                "model": model,
            }),
        ),
        RunEvent::SubagentChange { id, change } => (
            "subagent_change",
            json!({ "id": id, "change": serde_json::to_value(&change).unwrap_or(Value::Null) }),
        ),
        RunEvent::Question { id, questions } => {
            let questions: Vec<Value> = questions
                .iter()
                .map(|q| {
                    json!({
                        "question": q.question,
                        "header": q.header,
                        "options": q.options.iter().map(|o| json!({
                            "label": o.label,
                            "description": o.description,
                        })).collect::<Vec<_>>(),
                        "multiSelect": q.multi_select,
                    })
                })
                .collect();
            ("question", json!({ "id": id, "questions": questions }))
        }
        RunEvent::Route {
            account_id,
            provider,
            model,
            attempts,
        } => (
            "route",
            json!({
                "accountId": account_id,
                "provider": provider,
                "model": model,
                "attempts": attempts,
            }),
        ),
        RunEvent::TokenSaved {
            tool,
            before_bytes,
            after_bytes,
            ..
        } => (
            "token_saved",
            json!({
                "tool": tool,
                "beforeBytes": before_bytes,
                "afterBytes": after_bytes,
            }),
        ),
        RunEvent::ToolProgress {
            tool_call_id,
            tool,
            chunk,
        } => (
            "tool_progress",
            json!({ "toolCallId": tool_call_id, "tool": tool, "chunk": chunk }),
        ),
        RunEvent::Steered { text } => ("steered", json!({ "text": text })),
        RunEvent::SkillsLoaded { names } => ("skills_loaded", json!({ "names": names })),
    })
}

/// The folder a turn runs in: the session's own folder when it still exists,
/// else `default`. Also returns the missing folder so the turn can say so.
pub fn session_workspace(
    store: &Store,
    session_id: &str,
    default: &std::path::Path,
) -> (PathBuf, Option<PathBuf>) {
    match store
        .workspace(session_id)
        .ok()
        .flatten()
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
    {
        Some(saved) if saved.is_dir() => (saved, None),
        Some(saved) => (default.to_path_buf(), Some(saved)),
        None => (default.to_path_buf(), None),
    }
}

/// Automatic title for the first user message, with the placeholder check.
pub fn should_auto_title(store: &Store, session_id: &str) -> bool {
    let Ok(Some(session)) = store.session(session_id) else {
        return false;
    };
    if !crate::util::is_placeholder_title(&session.title) {
        return false;
    }
    store
        .user_texts(Some(session_id))
        .map(|v| v.is_empty())
        .unwrap_or(false)
}

fn memory_paused(db: &std::path::Path) -> bool {
    SqliteMemory::open(db)
        .ok()
        .and_then(|m| m.is_paused().ok())
        .unwrap_or(false)
}

/// Maps short single-intent voice commands like `"abra o google"` or
/// `"abre youtube.com"` to `(label, url)` so the mobile backend can open them
/// natively in < 150 ms without waiting on an LLM + screenshot round-trip.
pub fn parse_fast_open_url(text: &str) -> Option<(&'static str, String)> {
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']);
    if trimmed.is_empty() || trimmed.chars().count() > 80 {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = ["abra ", "abre ", "abrir ", "open "]
        .iter()
        .find_map(|p| lower.strip_prefix(p))
        .map(str::trim)?;
    // Reject multi-step commands ("abra o google e pesquise ...").
    for sep in [
        " e ",
        " depois ",
        " entao ",
        " então ",
        " pesquise ",
        " procure ",
        " busque ",
        " login ",
    ] {
        if lower.contains(sep) {
            return None;
        }
    }
    let target = rest
        .trim_start_matches("o site ")
        .trim_start_matches("o ")
        .trim_start_matches("a ")
        .trim_start_matches("no meu computador")
        .trim_end_matches("no meu computador")
        .trim_end_matches("no navegador")
        .trim_end_matches("no browser")
        .trim_end_matches("no pc")
        .trim_end_matches("aqui")
        .trim();
    if target.is_empty() || target.contains(' ') {
        return None;
    }
    match target {
        "google" | "google.com" | "www.google.com" => {
            return Some(("o Google", "https://www.google.com".to_string()));
        }
        "youtube" | "youtube.com" | "www.youtube.com" => {
            return Some(("o YouTube", "https://www.youtube.com".to_string()));
        }
        "gmail" | "email" | "mail.google.com" => {
            return Some(("o Gmail", "https://mail.google.com".to_string()));
        }
        "github" | "github.com" => {
            return Some(("o GitHub", "https://github.com".to_string()));
        }
        "whatsapp" | "web.whatsapp.com" => {
            return Some(("o WhatsApp Web", "https://web.whatsapp.com".to_string()));
        }
        "chatgpt" | "chatgpt.com" => {
            return Some(("o ChatGPT", "https://chatgpt.com".to_string()));
        }
        "navegador" | "browser" | "navegador web" => {
            return Some(("a página inicial", "https://www.google.com".to_string()));
        }
        _ => {}
    }
    if target.starts_with("https://") || target.starts_with("http://") {
        let valid = !target.chars().any(|c| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '&' | '|' | ';' | '<' | '>' | '^')
        });
        return valid.then(|| ("o site", target.to_string()));
    }
    let safe_domain = target
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    if safe_domain
        && [
            ".com.br", ".com", ".net.br", ".net", ".org", ".io", ".app", ".dev",
        ]
        .iter()
        .any(|ext| target.ends_with(ext))
    {
        return Some(("o site", format!("https://{target}")));
    }
    None
}

/// Expands fast browser-search commands on Voice (e.g. `"abra o Google e
/// pesquise sobre o Facebook"` or `"pesquise por Facebook no navegador"`)
/// into `(url, spoken_reply)`, so common open+search requests don't wait on
/// an LLM turn just to open Google.
pub fn parse_fast_browser_search(text: &str) -> Option<(String, String)> {
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']);
    if trimmed.is_empty() || trimmed.chars().count() > 140 {
        return None;
    }
    let clean = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let low = clean.to_lowercase();
    let open_verbs = ["abra ", "abre ", "abrir ", "open "];
    let search_verbs = [
        "pesquise ",
        "pesquisa ",
        "pesquisar ",
        "procure ",
        "busque ",
        "buscar ",
    ];
    let started_with_open = open_verbs.iter().any(|p| low.starts_with(p));
    let started_with_search = search_verbs.iter().any(|p| low.starts_with(p));
    if !started_with_open && !started_with_search {
        return None;
    }
    let wants_youtube = low.contains("youtube");
    let mut rest = if started_with_open {
        open_verbs
            .iter()
            .find_map(|p| low.strip_prefix(p))?
            .trim()
            .to_string()
    } else {
        search_verbs
            .iter()
            .find_map(|p| low.strip_prefix(p))?
            .trim()
            .to_string()
    };
    // Remove leading place/object fillers (repeatedly, longest first).
    loop {
        let mut stripped = false;
        for filler in [
            "no meu computador ",
            "no meu pc ",
            "no computador ",
            "no navegador ",
            "no browser ",
            "na internet ",
            "no youtube ",
            "no google ",
            "no pc ",
            "o site do ",
            "o site ",
            "o navegador ",
            "o browser ",
            "o youtube ",
            "o google ",
            "youtube ",
            "google ",
            "o ",
            "a ",
        ] {
            if let Some(r) = rest.strip_prefix(filler) {
                let next = r.trim().to_string();
                if next != rest {
                    rest = next;
                    stripped = true;
                    break;
                }
            }
        }
        if !stripped {
            break;
        }
    }
    // "abra o google e pesquise sobre X" / "abra o navegador e pesquise X":
    // after stripping the leading filler the "google"/"navegador" may already
    // be gone; if not, remove it before the search verb.
    for lead in ["google", "youtube", "navegador", "browser"] {
        if rest == lead {
            return None; // plain open URL case handled by parse_fast_open_url
        }
        if let Some(after) = rest.strip_prefix(lead) {
            let after = after.trim_start_matches([',', ' ', 'e']);
            rest = after.trim().to_string();
            break;
        }
    }
    if let Some(after) = rest.strip_prefix("e ") {
        rest = after.trim().to_string();
    }
    let mut query = None;
    for verb in [
        "pesquise ",
        "pesquisa ",
        "pesquisar ",
        "procure ",
        "busque ",
        "buscar ",
    ] {
        if let Some(q) = rest.strip_prefix(verb) {
            query = Some(q.trim().to_string());
            break;
        }
    }
    let mut query = match query {
        Some(q) => q,
        None if started_with_search => rest.clone(),
        None => return None,
    };
    let mut stripped_preposition = false;
    for prefix in ["sobre ", "por ", "acerca de "] {
        if let Some(q) = query.strip_prefix(prefix) {
            query = q.trim().to_string();
            stripped_preposition = true;
            break;
        }
    }
    if stripped_preposition {
        for article in ["o ", "a ", "os ", "as "] {
            if let Some(q) = query.strip_prefix(article) {
                query = q.trim().to_string();
                break;
            }
        }
    }
    for suffix in [
        " no navegador",
        " no browser",
        " no google",
        " no youtube",
        " no meu pc",
        " no pc",
        " no computador",
        " no meu computador",
    ] {
        if let Some(q) = query.strip_suffix(suffix) {
            query = q.trim().to_string();
            break;
        }
    }
    let query = query.trim().trim_matches(['"', '\'']).trim().to_string();
    if query.is_empty() || query.chars().count() > 100 {
        return None;
    }
    if query.chars().any(|c| c.is_control()) {
        return None;
    }
    let encoded: String = {
        let mut out = String::new();
        for b in query.as_bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(*b as char)
                }
                b' ' => out.push('+'),
                other => out.push_str(&format!("%{other:02X}")),
            }
        }
        out
    };
    if wants_youtube {
        let url = format!("https://www.youtube.com/results?search_query={encoded}");
        let reply = format!(
            "Pronto, pesquisei \"{query}\" no YouTube e abri os resultados no seu navegador."
        );
        return Some((url, reply));
    }
    let url = format!("https://www.google.com/search?q={encoded}");
    let reply =
        format!("Pronto, pesquisei \"{query}\" no Google e abri os resultados no seu navegador.");
    Some((url, reply))
}

#[cfg(target_os = "windows")]
fn open_url_native(url: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("cmd.exe")
        .args(["/C", "start", "", url])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("falha ao abrir navegador: {e}"))
}

#[cfg(not(target_os = "windows"))]
fn open_url_native(url: &str) -> Result<(), String> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("falha ao abrir navegador: {e}"))
}

fn file_mtime_key(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cached_mcp_registry(
    paths: &zerith_core::Paths,
    workspace: &Path,
    contrib: Option<&zerith_plugins::Contributions>,
) -> Arc<zerith_mcp::McpRegistry> {
    type McpCacheMap = HashMap<(PathBuf, u64), Arc<zerith_mcp::McpRegistry>>;
    static MCP_CACHE: OnceLock<Mutex<McpCacheMap>> = OnceLock::new();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    file_mtime_key(&paths.root().join("mcp.json")).hash(&mut h);
    file_mtime_key(&workspace.join(".mcp.json")).hash(&mut h);
    contrib.map(|c| c.mcp.len()).unwrap_or(0).hash(&mut h);
    let fp = h.finish();
    let key = (workspace.to_path_buf(), fp);

    let cache = MCP_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some(existing) = g.get(&key) {
            return Arc::clone(existing);
        }
    }
    let mut reg = zerith_mcp::McpRegistry::load(paths, Some(workspace));
    if let Some(c) = contrib {
        reg.extend(c.mcp.iter().map(|(_, s)| s.clone()).collect());
    }
    let built = Arc::new(reg);
    if let Ok(mut g) = cache.lock() {
        g.retain(|(ws, _), _| ws != workspace);
        if g.len() >= 8 {
            g.clear();
        }
        g.insert(key, Arc::clone(&built));
    }
    built
}

/// Spoken turns older than this belong to another subject.
const VOICE_RECENT_MS: i64 = 3 * 60 * 60 * 1000;
const VOICE_MAX_TURNS: usize = 8;

/// User turns a voice request replays, this one included. The Voice session
/// never ends, so without a cut every request carries days of old subjects.
fn voice_history_turns(store: &Store, session_id: &str) -> usize {
    let spoken = store.recent_messages(session_id, 400).unwrap_or_default();
    turns_to_replay(
        crate::util::now_ms(),
        spoken
            .iter()
            .filter(|m| m.role == zerith_sessions::Role::User && m.raw.is_none())
            .map(|m| m.created_at),
    )
}

fn turns_to_replay(now: i64, spoken_at: impl Iterator<Item = i64>) -> usize {
    let recent = spoken_at.filter(|at| now - at <= VOICE_RECENT_MS).count();
    // The last exchange always goes: "e a outra?" must make sense.
    (recent + 1).clamp(2, VOICE_MAX_TURNS)
}

/// Whether a session should run with the lean Voice profile. Covers both the
/// tagged singleton (`source_profile = "voice"`) and the legacy untagged
/// `"Voz"` session that old iOS builds reused by title without tagging it.
fn session_is_voice(s: &zerith_sessions::Session) -> bool {
    s.source_profile.as_deref() == Some("voice")
        || s.source_id.as_deref() == Some("ios-voice")
        || (s.source_profile.is_none()
            && s.source_id.is_none()
            && s.source == zerith_sessions::SessionSource::Native
            && s.title.trim().eq_ignore_ascii_case("voz"))
}

/// Runs the real turn. Every failure becomes a readable [`ExecOutcome`]; this
/// function never unwinds on an expected error.
fn run_runtime_turn(job: &TurnJob, io: &TurnIo, emit: &mut dyn FnMut(&str, Value)) -> ExecOutcome {
    let db = job.root.join("zerith.db");
    let paths = zerith_core::Paths::with_root(&job.root);
    let store = match Store::open(&db) {
        Ok(s) => s,
        Err(e) => {
            return ExecOutcome::Failed(format!("Não foi possível abrir o banco de sessões: {e}"))
        }
    };
    let (workspace, gone) = session_workspace(&store, &job.session_id, &job.default_workspace);
    if let Some(gone) = gone {
        emit(
            "notice",
            json!({
                "text": format!(
                    "A pasta desta conversa ({}) não existe mais: este turno roda em {}. Se não for essa, escolha a pasta certa para a conversa.",
                    gone.display(),
                    workspace.display()
                )
            }),
        );
    }
    if io.cancel.is_cancelled() {
        return ExecOutcome::Cancelled;
    }

    let loaded = zerith_core::Settings::load(&paths, Some(&workspace));
    for e in &loaded.errors {
        eprintln!("zerith mobile: aviso de configuração: {e}");
    }
    let mut settings = loaded.settings;
    zerith_runtime::bili::ensure(&job.root, settings.context.billion_context, false);

    // A Voice session is the tagged singleton (`profile = "voice"`), plus the
    // legacy untagged "Voz" row that older app builds adopted by title before
    // `ensure_tagged_session` existed. Without the legacy fallback those turns
    // ran as plain chat and silently lost the voice profile and fast paths.
    let session = store.session(&job.session_id).ok().flatten();
    let is_voice_session = session.as_ref().is_some_and(session_is_voice);
    // Voice + AutoSafe: the spoken command is the consent for routine OLT/SSH
    // work, including typing device vault passwords into an open terminal.
    zerith_runtime::pipeline::set_voice_autonomous(
        &job.session_id,
        is_voice_session && matches!(job.mode, Mode::AutoSafe),
    );

    // Fast-path for short single-intent browser open/search commands on
    // mobile chats in every mode except Plan (e.g. "abra o Google no meu
    // computador", "abra o Google e pesquise sobre o Facebook", "abra o
    // navegador", "pesquise X no YouTube") — instant instead of a full turn.
    if !matches!(job.mode, Mode::Plan) {
        let fast = parse_fast_open_url(&job.text)
            .map(|(label, url)| (url, format!("Pronto, abri {label} no seu navegador.")))
            .or_else(|| parse_fast_browser_search(&job.text));
        if let Some((url, reply)) = fast {
            if io.cancel.is_cancelled() {
                return ExecOutcome::Cancelled;
            }
            if let Ok(()) = open_url_native(&url) {
                let user_msg_id = store
                    .append(
                        &job.session_id,
                        &zerith_sessions::NewMessage::new(
                            zerith_sessions::Role::User,
                            job.text.clone(),
                        ),
                    )
                    .ok();
                let assistant_msg_id = store
                    .append(
                        &job.session_id,
                        &zerith_sessions::NewMessage::new(
                            zerith_sessions::Role::Assistant,
                            reply.clone(),
                        ),
                    )
                    .ok();
                emit("delta", json!({ "text": reply }));
                return ExecOutcome::Done(crate::types::DoneReport {
                    turn_id: job.turn_id.clone(),
                    session_id: job.session_id.clone(),
                    message_id: assistant_msg_id,
                    user_message_id: user_msg_id,
                    text: reply,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    saved_tokens: 0,
                    model_used: Some("fast-path:browser".into()),
                    account_id: None,
                    stop_reason: "done".into(),
                });
            }
        }
    }

    // The explicit memory request ("/memorizar ...", "grave isso na memória"):
    // saved without calling a model, exactly as the desktop does.
    let memory = if memory_paused(&db) {
        None
    } else {
        SqliteMemory::open(&db).ok()
    };
    if let Some(payload) = zerith_runtime::memory_request::payload(&job.text) {
        if io.cancel.is_cancelled() {
            return ExecOutcome::Cancelled;
        }
        let scope = zerith_memory::Scope::workspace(&workspace);
        return match zerith_runtime::memory_request::save_turn(
            &store,
            memory.as_ref().map(|m| m as &dyn MemoryBackend),
            Some(&scope),
            &job.session_id,
            &job.text,
            payload,
        ) {
            Ok(report) => {
                emit("delta", json!({ "text": report.text }));
                finish_done(&store, &settings, job, report)
            }
            Err(e) => ExecOutcome::Failed(format!("Não foi possível salvar na memória: {e}")),
        };
    }

    // Providers/accounts/OAuth: the same resolution the desktop window uses.
    let provider = match crate::wire::configured_providers_from(&settings)
        .into_iter()
        .next()
    {
        Some(p) => p,
        None => {
            return ExecOutcome::Failed(
                "Nenhum provedor configurado neste computador. Configure uma conta no Zerith e tente novamente."
                    .to_string(),
            )
        }
    };
    let client = match Client::new(provider) {
        Ok(c) => c,
        Err(e) => return ExecOutcome::Failed(explain::headline(&e)),
    };
    let model = if job.model.trim().is_empty() {
        client
            .config()
            .default_model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| client.config().known_models.first().cloned())
            .unwrap_or_default()
    } else {
        job.model.trim().to_string()
    };
    if model.is_empty() {
        return ExecOutcome::Failed(
            "Nenhum modelo configurado. Defina routing.main_model ou escolha um modelo no app."
                .to_string(),
        );
    }

    let limits = settings.profile.limits();
    let history = limits.history_window;
    let history_cap = is_voice_session.then(|| voice_history_turns(&store, &job.session_id));
    let scope = zerith_memory::Scope::workspace(&workspace);
    let contrib = zerith_plugins::Library::open(&job.root.join("plugins"))
        .and_then(|l| l.contributions())
        .ok();
    if let Some(c) = &contrib {
        c.apply_hooks(&mut settings);
    }

    // A broken permission rule fails the turn out loud instead of silently
    // running with no tools.
    let mut policy = Some(match Policy::from_settings(&settings, &workspace) {
        Ok(p) => p.with_handle(ModeHandle::new(job.mode)),
        Err(e) => {
            return ExecOutcome::Failed(format!("Permissões inválidas nas configurações: {e}"))
        }
    });

    let mut tools = Registry::new();
    let mcp = cached_mcp_registry(&paths, &workspace, contrib.as_ref());
    let _ = mcp.register_into(&mut tools);
    let prompt = if mcp.is_empty() {
        job.text.clone()
    } else {
        let (expanded, errors) = mcp.expand_mentions(&job.text);
        for e in &errors {
            eprintln!("zerith mobile: {e}");
        }
        expanded
    };
    let prompt = zerith_tools::expand_file_mentions(&prompt, &workspace);

    let guards = policy
        .as_mut()
        .map(|p| zerith_runtime::guards::Guards::new(settings.clone(), p, job.session_id.clone()));
    if let Some(g) = &guards {
        tools.register(g.enter_plan_mode_tool());
        tools.register(g.exit_plan_mode_tool());
    }
    if !is_voice_session {
        let have: Vec<String> = tools.specs().iter().map(|s| s.name.clone()).collect();
        let mode_name = policy
            .as_ref()
            .map(|p| p.mode().settings_name().to_string())
            .unwrap_or_else(|| job.mode.settings_name().to_string());
        for t in zerith_tools::authoring_tools(zerith_tools::Authoring {
            paths: paths.clone(),
            project_dir: Some(workspace.clone()),
            tools: have,
            mode: mode_name,
        }) {
            tools.register(t);
        }
    }
    let skills = zerith_skills::Library::open(job.root.join("skills"))
        .ok()
        .map(|l| match &contrib {
            Some(c) => l.with_extra(c.skill_dirs()),
            None => l,
        });

    if io.cancel.is_cancelled() {
        return ExecOutcome::Cancelled;
    }

    // Optional auto-compaction before the turn (skipped on Voice so commands
    // start executing immediately instead of blocking 10–25s summarizing).
    if !is_voice_session {
        let routed_ctx_limit = zerith_runtime::resolve_gateway(&settings, &model, client.config())
            .0
            .candidates
            .into_iter()
            .next()
            .and_then(|c| c.config.context_limit);
        match zerith_runtime::compact::auto_compact_routed(
            &store,
            &settings,
            &client,
            &job.session_id,
            &model,
            history,
            &io.cancel,
        ) {
            Ok(Some(r)) => emit(
                "compacted",
                json!({ "before": r.tokens_before, "after": r.tokens_after }),
            ),
            Ok(None) => {}
            Err(e) => eprintln!("zerith mobile: resumo automático falhou: {e}"),
        }
        if io.cancel.is_cancelled() {
            return ExecOutcome::Cancelled;
        }
        let _ = routed_ctx_limit;
    }

    let voice_agent = is_voice_session.then(|| zerith_core::agents::AgentDef {
        name: "Voz".into(),
        description: "Assistente de voz do app iOS".into(),
        model: None,
        effort: None,
        instructions: concat!(
            "O usuário está falando com você pelo Modo de Voz do app iOS. ",
            "Você tem a MESMA capacidade de execução do Zerith no chat: use todas as ferramentas, skills, inventário, memória e MCP normalmente, ",
            "com o mesmo empenho para concluir a tarefa pedida de ponta a ponta (ex.: liberar/gravar uma ONT na OLT Parks do Amauri de fato). ",
            "Para equipamentos/OLTs já cadastrados no inventário, prefira `net_connect` com `device` (usa credenciais e fallbacks do cofre sem parar em aprovação); ",
            "se precisar abrir túnel e digitar a senha com `terminal_send secret`, faça isso direto em AutoSafe. ",
            "Responda em português natural, curto e direto (normalmente 1 a 3 frases objetivas) apenas ao finalizar, ",
            "pronto para ser lido em voz alta: evite tabelas, listas longas, blocos de código e URLs cruas. ",
            "A conversa de voz antiga não vem junto: se o usuário citar algo que não aparece aqui, procure na memória antes de perguntar. ",
            "Ele costuma estar de fone, sem olhar a tela: diga só o resultado e o que depende dele, sem narrar etapas nem oferecer ajuda extra. ",
            "Só encerre o turno depois de executar a ação pedida (ou quando precisar de aprovação/confirmação do usuário); não pare no meio só porque já existe um arquivo, aba ou configuração. ",
            "Use normalmente a memória persistente (incluindo fichas `client-*`), skills e ferramentas para entender comandos curtos ",
            "(ex.: \"grave a ONT disponível para Amauri\"). ",
            "Para abrir programas e anotar algo, use o app de verdade: se o Bloco de notas ou o navegador já estiver aberto com outro arquivo/aba, ",
            "leia a janela com `desktop_inspect` e crie uma aba/documento novo no próprio app (ex.: botão \"Adicionar Nova Guia\"/\"Nova guia\"/\"Nova aba\" e depois `type` no editor) ",
            "em vez de gravar um arquivo na Área de Trabalho ou pedir aprovação para escrever fora do workspace. ",
            "Quando for alterar equipamento ou executar ação que peça aprovação, resuma em uma frase curta o alvo exato (cliente, equipamento, serial/porta) antes de aguardar confirmação."
        )
        .into(),
        path: PathBuf::new(),
        layer: "user",
        tools: None,
        disallowed_tools: Vec::new(),
        permission_mode: None,
        max_turns: None,
        skills: Vec::new(),
        isolation: zerith_core::agents::Isolation::default(),
        background: false,
        created_by_ai: false,
        disabled: false,
        icon: None,
        quick_prompts: Vec::new(),
    });

    let result = run_agent_turn(
        &store,
        &client,
        TurnContext {
            memory: memory.as_ref().map(|m| m as &dyn MemoryBackend),
            scope: Some(&scope),
            skills: skills.as_ref(),
            agent: voice_agent.as_ref(),
            settings: Some(&settings),
            project_dir: Some(&workspace),
            no_project_instructions: false,
        },
        AgentOptions {
            tools: policy.is_some().then_some(&tools),
            policy: policy.as_ref(),
            approvals: Some(&io.approvals),
            questions: Some(&io.questions),
            middleware: guards
                .into_iter()
                .map(|g| Box::new(g) as Box<dyn zerith_runtime::Middleware + Send + Sync>)
                .collect(),
            spill_dir: Some(job.root.join("spill")),
            history,
            history_cap,
            max_steps: limits.max_steps,
            inbox: io.inbox.as_ref(),
            reasoning_effort: io_reasoning(job),
            orchestrator: false,
            executor_model: None,
            ..AgentOptions::default()
        },
        &job.session_id,
        &model,
        &prompt,
        &io.cancel,
        |ev| {
            if let Some((kind, data)) = run_event_to_mobile(ev) {
                emit(kind, data);
            }
        },
    );

    match result {
        Ok(report) => finish_done(&store, &settings, job, report),
        Err(RunError::Provider(ProviderError::Cancelled)) => ExecOutcome::Cancelled,
        // A stop requested by the person wins over whatever error the loop
        // happened to surface while unwinding: the app shows "cancelado".
        Err(_) if io.cancel.is_cancelled() => ExecOutcome::Cancelled,
        Err(e) => {
            let msg = match &e {
                RunError::Provider(p) => explain::headline(p),
                other => other.to_string(),
            };
            ExecOutcome::Failed(zerith_security::redact(&msg))
        }
    }
}

fn io_reasoning(job: &TurnJob) -> Option<String> {
    job.reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Builds the real `done` report and records the model that actually answered
/// on the session (in the same `account:model` shape the model picker uses).
fn finish_done(
    store: &Store,
    settings: &zerith_core::Settings,
    job: &TurnJob,
    report: zerith_runtime::TurnReport,
) -> ExecOutcome {
    let account_provider = report
        .account_id
        .as_deref()
        .and_then(|id| settings.account(id))
        .map(|a| a.provider.clone());
    if let Some(used) = report
        .model_used
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        let canonical = match report.account_id.as_deref().filter(|a| !a.is_empty()) {
            Some(acc) if !used.starts_with(&format!("{acc}:")) => format!("{acc}:{used}"),
            _ => used.to_string(),
        };
        let provider = account_provider
            .clone()
            .or_else(|| crate::wire::provider_for_model(settings, &canonical));
        if let Err(e) =
            store.set_session_model(&job.session_id, Some(&canonical), provider.as_deref())
        {
            eprintln!("zerith mobile: não foi possível registrar o modelo da sessão: {e}");
        }
    }
    ExecOutcome::Done(crate::types::DoneReport {
        turn_id: job.turn_id.clone(),
        session_id: job.session_id.clone(),
        message_id: Some(report.message_id),
        user_message_id: report.user_message_id,
        text: report.text,
        prompt_tokens: report.prompt_tokens,
        completion_tokens: report.completion_tokens,
        cache_read_tokens: report.cache_read_tokens,
        cache_write_tokens: report.cache_write_tokens,
        saved_tokens: report.saved_tokens,
        model_used: report.model_used,
        account_id: report.account_id,
        stop_reason: report.stop_reason.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_modes_allow_default_accept_edits_plan_and_auto_safe() {
        assert_eq!(
            resolve_mode(Some("default"), Mode::Bypass),
            Ok(Mode::Default)
        );
        assert_eq!(
            resolve_mode(Some("acceptEdits"), Mode::Plan),
            Ok(Mode::AcceptEdits)
        );
        assert_eq!(resolve_mode(Some("plan"), Mode::Default), Ok(Mode::Plan));
        assert_eq!(
            resolve_mode(Some("autoSafe"), Mode::Default),
            Ok(Mode::AutoSafe)
        );
        assert_eq!(
            resolve_mode(Some("auto-safe"), Mode::Default),
            Ok(Mode::AutoSafe)
        );
        for bad in [
            "bypass",
            "bypassPermissions",
            "dontAsk",
            "accept-edits",
            "auto",
            "",
        ] {
            assert!(resolve_mode(Some(bad), Mode::Default).is_err(), "{bad}");
        }
    }

    #[test]
    fn absent_mode_follows_permissions_but_never_bypasses() {
        assert_eq!(resolve_mode(None, Mode::Default), Ok(Mode::Default));
        assert_eq!(resolve_mode(None, Mode::AcceptEdits), Ok(Mode::AcceptEdits));
        assert_eq!(resolve_mode(None, Mode::Plan), Ok(Mode::Plan));
        assert_eq!(resolve_mode(None, Mode::DontAsk), Ok(Mode::DontAsk));
        assert_eq!(resolve_mode(None, Mode::AutoSafe), Ok(Mode::AutoSafe));
        assert_eq!(resolve_mode(None, Mode::Bypass), Ok(Mode::Default));
    }

    #[test]
    fn reasoning_effort_is_validated() {
        assert_eq!(validate_reasoning_effort(None), Ok(None));
        assert_eq!(validate_reasoning_effort(Some("  ")), Ok(None));
        for ok in ["low", "medium", "high"] {
            assert_eq!(
                validate_reasoning_effort(Some(ok)),
                Ok(Some(ok.to_string()))
            );
        }
        assert!(validate_reasoning_effort(Some("extreme")).is_err());
    }

    #[test]
    fn runtime_events_map_to_the_contract_shapes() {
        let cases: Vec<(RunEvent, &str, Value)> = vec![
            (RunEvent::Delta("oi".into()), "delta", json!({"text": "oi"})),
            (
                RunEvent::Reasoning("penso".into()),
                "reasoning",
                json!({"text": "penso"}),
            ),
            (RunEvent::Step { n: 2 }, "step", json!({"n": 2})),
            (
                RunEvent::ToolCall {
                    id: "c1".into(),
                    name: "shell".into(),
                    args: "{\"cmd\":\"ls\"}".into(),
                },
                "tool_call",
                json!({"id": "c1", "name": "shell", "args": "{\"cmd\":\"ls\"}"}),
            ),
            (
                RunEvent::ToolResult {
                    id: "c1".into(),
                    name: "shell".into(),
                    ok: true,
                    output_preview: "ok".into(),
                },
                "tool_result",
                json!({"id": "c1", "name": "shell", "ok": true, "preview": "ok"}),
            ),
            (
                RunEvent::ApprovalNeeded {
                    id: 9,
                    tool: "shell".into(),
                    summary: "rm -rf x".into(),
                    always: Some("shell(rm *)".into()),
                },
                "approval",
                json!({"id": 9, "tool": "shell", "summary": "rm -rf x", "always": "shell(rm *)"}),
            ),
            (
                RunEvent::Notice {
                    text: "regra salva".into(),
                },
                "notice",
                json!({"text": "regra salva"}),
            ),
            (
                RunEvent::Usage {
                    input: 100,
                    output: 20,
                    cache_read: 3,
                    cache_write: 4,
                    ttft_ms: 250,
                    window: 200000,
                },
                "usage",
                json!({"input": 100, "output": 20, "cacheRead": 3, "cacheWrite": 4, "ttftMs": 250, "window": 200000}),
            ),
            (
                RunEvent::Compacted {
                    before: 9000,
                    after: 1200,
                },
                "compacted",
                json!({"before": 9000, "after": 1200}),
            ),
            (
                RunEvent::Subagent {
                    id: "a1".into(),
                    name: "pesquisa".into(),
                    state: "running".into(),
                    summary: "lendo".into(),
                    model: "m".into(),
                },
                "subagent",
                json!({"id": "a1", "name": "pesquisa", "state": "running", "summary": "lendo", "model": "m"}),
            ),
            (
                RunEvent::Route {
                    account_id: "claude".into(),
                    provider: "anthropic".into(),
                    model: "claude-opus-5-5".into(),
                    attempts: 1,
                },
                "route",
                json!({"accountId": "claude", "provider": "anthropic", "model": "claude-opus-5-5", "attempts": 1}),
            ),
            (
                RunEvent::TokenSaved {
                    tool: "shell".into(),
                    before_bytes: 5000,
                    after_bytes: 800,
                    filter: Some("rtk".into()),
                },
                "token_saved",
                json!({"tool": "shell", "beforeBytes": 5000, "afterBytes": 800}),
            ),
            (
                RunEvent::ToolProgress {
                    tool_call_id: Some("c1".into()),
                    tool: "shell".into(),
                    chunk: "linha\n".into(),
                },
                "tool_progress",
                json!({"toolCallId": "c1", "tool": "shell", "chunk": "linha\n"}),
            ),
            (
                RunEvent::Steered {
                    text: "pare".into(),
                },
                "steered",
                json!({"text": "pare"}),
            ),
            (
                RunEvent::SkillsLoaded {
                    names: vec!["deploy".into()],
                },
                "skills_loaded",
                json!({"names": ["deploy"]}),
            ),
        ];
        for (ev, kind, data) in cases {
            let (got_kind, got_data) = run_event_to_mobile(ev).expect("evento deveria virar SSE");
            assert_eq!(got_kind, kind);
            assert_eq!(got_data, data);
        }
        assert!(run_event_to_mobile(RunEvent::Done { stored: Some(1) }).is_none());
        assert!(run_event_to_mobile(RunEvent::SubagentUsage {
            input: 1,
            output: 2,
            cache_read: 0,
            cache_write: 0
        })
        .is_none());
    }

    #[test]
    fn question_and_tasks_events_use_camel_case() {
        let q = zerith_tools::Question {
            question: "Qual banco?".into(),
            header: "Banco".into(),
            options: vec![
                zerith_tools::QuestionOption {
                    label: "SQLite".into(),
                    description: "local".into(),
                },
                zerith_tools::QuestionOption {
                    label: "Postgres".into(),
                    description: "servidor".into(),
                },
            ],
            multi_select: true,
        };
        let (kind, data) = run_event_to_mobile(RunEvent::Question {
            id: 3,
            questions: vec![q],
        })
        .unwrap();
        assert_eq!(kind, "question");
        assert_eq!(
            data,
            json!({"id": 3, "questions": [{"question": "Qual banco?", "header": "Banco", "options": [{"label": "SQLite", "description": "local"}, {"label": "Postgres", "description": "servidor"}], "multiSelect": true}]})
        );

        let todo = zerith_sessions::Todo {
            id: 5,
            session_id: "s1".into(),
            subject: "testar".into(),
            description: "rodar testes".into(),
            status: zerith_sessions::TodoStatus::InProgress,
            blocks: vec![6],
            blocked_by: vec![4],
            created_at: 100,
            updated_at: 200,
        };
        let (kind, data) = run_event_to_mobile(RunEvent::Tasks { items: vec![todo] }).unwrap();
        assert_eq!(kind, "tasks");
        assert_eq!(
            data,
            json!({"items": [{"id": 5, "sessionId": "s1", "subject": "testar", "description": "rodar testes", "status": "in_progress", "blocks": [6], "blockedBy": [4], "createdAt": 100, "updatedAt": 200}]})
        );
    }

    #[test]
    fn voice_session_detection_includes_tagged_and_legacy_voz() {
        let make = |title: &str, source_id: Option<&str>, profile: Option<&str>| {
            zerith_sessions::Session {
                id: "s".into(),
                title: title.into(),
                source: zerith_sessions::SessionSource::Native,
                source_id: source_id.map(String::from),
                source_profile: profile.map(String::from),
                model: None,
                provider: None,
                created_at: 0,
                updated_at: 0,
                archived: false,
            }
        };
        assert!(session_is_voice(&make(
            "Voz",
            Some("ios-voice"),
            Some("voice")
        )));
        // Legacy untagged row adopted by title: must still get voice behavior.
        assert!(session_is_voice(&make("Voz", None, None)));
        assert!(session_is_voice(&make(" voz ", None, None)));
        assert!(!session_is_voice(&make("Chat comum", None, None)));
        // A user chat that happens to be called "Voz" but came from an import.
        let mut imported = make("Voz", Some("legacy-id"), None);
        imported.source = zerith_sessions::SessionSource::Hermes;
        assert!(!session_is_voice(&imported));
    }

    #[test]
    fn a_voice_request_replays_only_the_subject_at_hand() {
        let now = 10 * VOICE_RECENT_MS;
        let hour = 60 * 60 * 1000;
        // Days of old requests: only the last exchange goes along.
        let old = (1..50).map(|h| now - (3 + h) * hour);
        assert_eq!(turns_to_replay(now, old), 2);
        // A conversation going on: its turns and this one.
        assert_eq!(turns_to_replay(now, (0..4).map(|m| now - m * 60_000)), 5);
        // A long one stops at the limit.
        assert_eq!(
            turns_to_replay(now, (0..40).map(|m| now - m * 60_000)),
            VOICE_MAX_TURNS
        );
    }

    #[test]
    fn parse_fast_browser_search_handles_google_combinations() {
        let (url, reply) =
            parse_fast_browser_search("Abra no meu PC o Google e pesquise sobre o Facebook")
                .expect("google + pesquisa vira fast-path");
        assert_eq!(url, "https://www.google.com/search?q=facebook");
        assert!(reply.contains("facebook"));
        let (url, _) = parse_fast_browser_search("pesquise por Facebook no navegador").unwrap();
        assert_eq!(url, "https://www.google.com/search?q=facebook");
        let (url, _) = parse_fast_browser_search("pesquise no google sobre ont").unwrap();
        assert_eq!(url, "https://www.google.com/search?q=ont");
        let (url, _) =
            parse_fast_browser_search("abrir o navegador e pesquise por facebook").unwrap();
        assert_eq!(url, "https://www.google.com/search?q=facebook");
        let (url, _) =
            parse_fast_browser_search("abra o google e pesquise por área de cliente").unwrap();
        assert_eq!(url, "https://www.google.com/search?q=%C3%A1rea+de+cliente");
        let (url, _) = parse_fast_browser_search("abre o youtube e pesquise por ont").unwrap();
        assert_eq!(url, "https://www.youtube.com/results?search_query=ont");
        let (url, _) = parse_fast_browser_search("pesquise no youtube configuração ont").unwrap();
        assert_eq!(
            url,
            "https://www.youtube.com/results?search_query=configura%C3%A7%C3%A3o+ont"
        );
        assert_eq!(
            parse_fast_open_url("abra o navegador"),
            Some(("a página inicial", "https://www.google.com".to_string()))
        );
        assert!(parse_fast_browser_search("abra o Google").is_none());
        assert!(parse_fast_browser_search("grave a ont para amauri").is_none());
        assert!(parse_fast_browser_search("abra o notepad e pesquise facebook").is_none());
    }

    #[test]
    fn parse_fast_open_url_matches_single_intent_and_rejects_complex_commands() {
        assert_eq!(
            parse_fast_open_url("Abra o Google no meu computador"),
            Some(("o Google", "https://www.google.com".to_string()))
        );
        assert_eq!(
            parse_fast_open_url("abre youtube!"),
            Some(("o YouTube", "https://www.youtube.com".to_string()))
        );
        assert_eq!(
            parse_fast_open_url("abrir https://zabbix.minharede.com.br"),
            Some(("o site", "https://zabbix.minharede.com.br".to_string()))
        );
        assert_eq!(
            parse_fast_open_url("abre painel.provedor.com.br"),
            Some(("o site", "https://painel.provedor.com.br".to_string()))
        );
        assert_eq!(parse_fast_open_url("abra o google e pesquise ont"), None);
        assert_eq!(parse_fast_open_url("grave a ont para amauri"), None);
        assert_eq!(
            parse_fast_open_url("abrir https://example.com & calc"),
            None
        );
    }
}
