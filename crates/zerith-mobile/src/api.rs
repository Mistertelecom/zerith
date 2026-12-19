//! Route table and JSON handlers of the local `/v1/*` API. See
//! docs/mobile-protocol.md ("API do PC"). Handlers are synchronous and return
//! a [`RouteOutcome`]; the SSE route is streamed by [`crate::server`].

use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Map, Value};
use zerith_core::{Paths, Settings};
use zerith_sessions::{Message, Session, SessionFilter, SessionSource, Store};

use crate::extensions;
use crate::http::Request;
use crate::hub::{replay_after, MobileHub, StartTurnInput};
use crate::types::{ApiError, Event, TurnState, PROTOCOL_VERSION, SERVER_NAME};
use crate::util::{is_placeholder_title, now_ms, session_preview, truncate_chars};
use crate::voice;
use crate::wire;

/// What the connection layer must send for a routed request.
#[derive(Debug)]
pub enum RouteOutcome {
    /// A complete JSON response.
    Json { status: u16, body: Value },
    /// `GET /v1/turns/:id/events`: write the SSE head and stream the turn.
    Sse { turn_id: String, after: u64 },
    /// `204 No Content` (preflight).
    Empty(u16),
}

impl RouteOutcome {
    fn ok(body: Value) -> Self {
        RouteOutcome::Json { status: 200, body }
    }
    fn created(body: Value) -> Self {
        RouteOutcome::Json { status: 201, body }
    }
    fn accepted(body: Value) -> Self {
        RouteOutcome::Json { status: 202, body }
    }
    fn error(e: ApiError) -> Self {
        RouteOutcome::Json {
            status: e.status,
            body: e.to_json(),
        }
    }
}

/// Maximum number of messages returned by `GET /v1/sessions/:id` (the newest
/// `limit`, in chronological order).
pub const MAX_MESSAGES_LIMIT: usize = 1000;
/// Maximum number of sessions per list page.
pub const MAX_SESSIONS_LIMIT: usize = 200;

/// One `SessionSummary` of the contract.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_profile: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub archived: bool,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub workspace: String,
    pub preview: String,
    pub message_count: i64,
    pub running: bool,
}

/// One `MessageView` of the contract.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageView {
    pub id: i64,
    pub role: String,
    pub content: String,
    pub created_at: i64,
    pub reasoning: Option<String>,
    pub tool_name: Option<String>,
    pub tool_calls: Option<Value>,
    pub token_count: Option<i64>,
}

impl From<&Message> for MessageView {
    fn from(m: &Message) -> Self {
        Self {
            id: m.id,
            role: m.role.as_str().to_string(),
            content: m.content.clone(),
            created_at: m.created_at,
            reasoning: m.reasoning.clone(),
            tool_name: m.tool_name.clone(),
            tool_calls: m.tool_calls.clone(),
            token_count: m.token_count,
        }
    }
}

fn load_settings(hub: &MobileHub, workspace: &Path) -> Settings {
    let loaded = Settings::load(&hub.paths, Some(workspace));
    for e in &loaded.errors {
        eprintln!("zerith mobile: aviso de configuração: {e}");
    }
    loaded.settings
}

fn store(hub: &MobileHub) -> Result<Store, ApiError> {
    Store::open(hub.paths.db()).map_err(|e| {
        ApiError::new(
            500,
            "internal_error",
            format!("Não foi possível abrir o banco de sessões: {e}"),
        )
    })
}

/// Internal subagent sessions are not part of the app's surface.
fn find_app_session(store: &Store, id: &str) -> Result<Session, ApiError> {
    match store.session(id) {
        Ok(Some(s)) if s.source != SessionSource::Subagent => Ok(s),
        Ok(_) => Err(ApiError::not_found("Sessão não encontrada.")),
        Err(e) => Err(ApiError::new(
            500,
            "internal_error",
            format!("Não foi possível ler a sessão: {e}"),
        )),
    }
}

/// Per-session numbers needed by `SessionSummary`, in a single index-backed
/// round trip: `(messageCount, last non-empty user/assistant text)`.
///
/// The real database can hold hundreds of sessions and hundreds of MB of
/// messages; listing must not load whole message bodies. Both subqueries use
/// the `messages(session_id, id)` index, so a page costs a few milliseconds per
/// session instead of reading the newest 50 messages of each one.
fn session_stats(store: &Store, session_id: &str) -> (i64, Option<String>) {
    let row = store
        .conn()
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM messages WHERE session_id = ?1 AND superseded = 0),
                (SELECT content FROM messages
                  WHERE session_id = ?1 AND superseded = 0
                    AND role IN ('user', 'assistant') AND trim(content) != ''
                  ORDER BY id DESC LIMIT 1)",
            params![session_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .ok()
        .flatten();
    row.unwrap_or((0, None))
}

fn workspace_of(hub: &MobileHub, store: &Store, session_id: &str) -> PathBuf {
    store
        .workspace(session_id)
        .ok()
        .flatten()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| hub.default_workspace.clone())
}

fn summary_of(
    hub: &MobileHub,
    store: &Store,
    settings: &Settings,
    session: &Session,
    last: Option<&str>,
    message_count: i64,
) -> SessionSummary {
    let default = wire::default_model(settings);
    let model = session
        .model
        .clone()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .or(default);
    let provider = session
        .provider
        .clone()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .or_else(|| {
            let m = model.as_deref()?;
            wire::provider_for_model(settings, m).or_else(|| {
                settings
                    .routing
                    .combos
                    .iter()
                    .any(|c| c.name == m)
                    .then(|| "combo".to_string())
            })
        })
        .or_else(|| Some("zerith".to_string()));
    let workspace = store
        .workspace(&session.id)
        .ok()
        .flatten()
        .filter(|w| !w.trim().is_empty())
        .unwrap_or_else(|| hub.default_workspace.to_string_lossy().into_owned());
    SessionSummary {
        id: session.id.clone(),
        title: session.title.clone(),
        source: session.source.as_str().to_string(),
        source_profile: session.source_profile.clone(),
        created_at: session.created_at,
        updated_at: session.updated_at,
        archived: session.archived,
        model,
        provider,
        workspace,
        preview: last.map(session_preview).unwrap_or_default(),
        message_count,
        running: hub.is_session_running(&session.id),
    }
}

fn summary_for(hub: &MobileHub, store: &Store, session: &Session) -> SessionSummary {
    let ws = workspace_of(hub, store, &session.id);
    let settings = load_settings(hub, &ws);
    let (count, last) = session_stats(store, &session.id);
    summary_of(hub, store, &settings, session, last.as_deref(), count)
}

// ---------------------------------------------------------------------------
// Request body helpers
// ---------------------------------------------------------------------------

fn body_object(req: &Request, allow_empty: bool) -> Result<Map<String, Value>, ApiError> {
    if req.body.is_empty() {
        if allow_empty {
            return Ok(Map::new());
        }
        return Err(ApiError::bad_request("corpo JSON obrigatório."));
    }
    match req.json() {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(ApiError::bad_request("o corpo deve ser um objeto JSON.")),
        Err(e) => Err(ApiError::bad_request(format!("corpo inválido: {e}"))),
    }
}

/// Optional string field: absent or `null` -> `None`; non-string -> 400.
fn opt_string(map: &Map<String, Value>, key: &str) -> Result<Option<String>, ApiError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ApiError::bad_request(format!(
            "campo {key} deve ser string."
        ))),
    }
}

fn req_string(map: &Map<String, Value>, key: &str) -> Result<String, ApiError> {
    opt_string(map, key)?
        .ok_or_else(|| ApiError::bad_request(format!("campo {key} é obrigatório.")))
}

/// Required non-negative integer; a numeric string is accepted too.
fn req_u64(map: &Map<String, Value>, key: &str) -> Result<u64, ApiError> {
    match map.get(key) {
        Some(Value::Number(n)) => n.as_u64().ok_or_else(|| {
            ApiError::bad_request(format!("campo {key} deve ser um inteiro não negativo."))
        }),
        Some(Value::String(s)) => s.trim().parse::<u64>().map_err(|_| {
            ApiError::bad_request(format!("campo {key} deve ser um inteiro não negativo."))
        }),
        _ => Err(ApiError::bad_request(format!(
            "campo {key} é obrigatório e deve ser um inteiro."
        ))),
    }
}

fn parse_limit(raw: Option<String>, default: usize, max: usize) -> Result<usize, ApiError> {
    match raw {
        None => Ok(default),
        Some(s) => {
            let n: i64 = s
                .trim()
                .parse()
                .map_err(|_| ApiError::bad_request(format!("limit inválido: {s:?}")))?;
            Ok(n.clamp(1, max as i64) as usize)
        }
    }
}

fn parse_offset(raw: Option<String>) -> Result<usize, ApiError> {
    match raw {
        None => Ok(0),
        Some(s) => {
            let n: i64 = s
                .trim()
                .parse()
                .map_err(|_| ApiError::bad_request(format!("offset inválido: {s:?}")))?;
            Ok(n.max(0) as usize)
        }
    }
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// Routes one request. `OPTIONS` is answered with `204` (kept for local
/// scripts and the `OPTIONS *` probe); browser preflights never get that far
/// because [`crate::http::validate_local_request`] refuses any request carrying
/// `Origin`, and no `Access-Control-*` header is emitted.
pub fn handle(hub: &MobileHub, req: &Request) -> RouteOutcome {
    if req.method == "OPTIONS" {
        return RouteOutcome::Empty(204);
    }
    let segments: Vec<String> = req
        .path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(crate::util::percent_decode)
        .collect();
    let seg: Vec<&str> = segments.iter().map(String::as_str).collect();
    let method = req.method.as_str();
    let outcome = match (method, seg.as_slice()) {
        ("GET", ["v1", "health"]) => Ok(RouteOutcome::ok(health(hub))),
        ("GET", ["v1", "bootstrap"]) => Ok(RouteOutcome::ok(bootstrap(hub))),
        ("GET", ["v1", "connector"]) => Ok(RouteOutcome::ok(hub.connector_view())),
        ("GET", ["v1", "inventory"]) => extensions::inventory_view(hub).map(RouteOutcome::ok),
        ("GET", ["v1", "memory"]) => {
            extensions::memory_from_query(hub, req.query_param("limit")).map(RouteOutcome::ok)
        }
        ("GET", ["v1", "usage"]) => {
            extensions::usage_from_query(hub, req.query_param("hours")).map(RouteOutcome::ok)
        }
        ("GET", ["v1", "quotas"]) => extensions::quotas(hub).map(RouteOutcome::ok),
        ("GET", ["v1", "voice", "models"]) => Ok(RouteOutcome::ok(voice::models_view(hub))),
        ("POST", ["v1", "voice", "tts"]) => voice_tts(hub, req),
        ("POST", ["v1", "voice", "stt"]) => voice_stt(hub, req),
        ("POST", ["v1", "voice", "concierge"]) => voice_concierge(hub, req),
        ("POST", ["v1", "voice", "live-token"]) => voice_live_token(hub, req),
        ("POST", ["v1", "pairing"]) => hub.create_pairing().map(RouteOutcome::ok),
        ("GET", ["v1", "paired-devices"]) => hub.list_paired_devices().map(RouteOutcome::ok),
        ("GET", ["v1", "sessions"]) => list_sessions(hub, req),
        ("POST", ["v1", "sessions"]) => create_session(hub, req),
        ("GET", ["v1", "sessions", id]) => get_session(hub, id, req),
        ("PATCH", ["v1", "sessions", id]) => patch_session(hub, id, req),
        ("DELETE", ["v1", "sessions", id]) => delete_session(hub, id),
        ("POST", ["v1", "sessions", id, "turns"]) => start_turn(hub, id, req),
        ("GET", ["v1", "turns", id]) => turn_view(hub, id),
        ("GET", ["v1", "turns", id, "events"]) => events_stream(hub, id, req),
        ("POST", ["v1", "turns", id, "cancel"]) => hub.cancel_turn(id).map(RouteOutcome::ok),
        ("POST", ["v1", "turns", id, "approvals"]) => answer_approval(hub, id, req),
        ("POST", ["v1", "turns", id, "questions"]) => answer_question(hub, id, req),
        ("POST", ["v1", "turns", id, "steer"]) => steer(hub, id, req),
        _ => {
            if known_path(seg.as_slice()) {
                Err(ApiError::new(
                    405,
                    "method_not_allowed",
                    format!("método {method} não permitido nesta rota."),
                ))
            } else {
                Err(ApiError::not_found("Rota não encontrada."))
            }
        }
    };
    match outcome {
        Ok(o) => o,
        Err(e) => RouteOutcome::error(e),
    }
}

/// Whether any method serves this path shape (for `405` vs `404`).
fn known_path(seg: &[&str]) -> bool {
    matches!(
        seg,
        ["v1", "health"]
            | ["v1", "bootstrap"]
            | ["v1", "connector"]
            | ["v1", "inventory"]
            | ["v1", "memory"]
            | ["v1", "usage"]
            | ["v1", "quotas"]
            | ["v1", "voice", "live-token"]
            | ["v1", "pairing"]
            | ["v1", "sessions"]
            | ["v1", "sessions", _]
            | ["v1", "sessions", _, "turns"]
            | ["v1", "turns", _]
            | [
                "v1",
                "turns",
                _,
                "events" | "cancel" | "approvals" | "questions" | "steer"
            ]
    )
}

// ---------------------------------------------------------------------------
// Health / bootstrap
// ---------------------------------------------------------------------------

/// `GET /v1/health`.
pub fn health(hub: &MobileHub) -> Value {
    json!({
        "ok": true,
        "name": SERVER_NAME,
        "version": zerith_core::VERSION,
        "protocol": PROTOCOL_VERSION,
        "time": now_ms(),
        "hostname": crate::config::hostname(),
        "os": crate::config::os_name(),
        "workspace": hub.default_workspace.to_string_lossy(),
    })
}

fn workspace_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| path.to_string())
}

/// Recent workspaces: the default first, then the newest folders still on
/// disk, up to 8, without duplicates.
fn recent_workspaces(hub: &MobileHub, store: &Store) -> Vec<Value> {
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<Value> = Vec::new();
    let push = |path: String, seen: &mut Vec<String>, out: &mut Vec<Value>| {
        if out.len() >= 8 || path.trim().is_empty() {
            return;
        }
        let key = path.to_ascii_lowercase();
        if seen.contains(&key) || !Path::new(&path).is_dir() {
            return;
        }
        seen.push(key);
        out.push(json!({"path": path, "name": workspace_name(&path)}));
    };
    push(
        hub.default_workspace.to_string_lossy().into_owned(),
        &mut seen,
        &mut out,
    );
    for folder in store.recent_workspaces(32).unwrap_or_default() {
        push(folder, &mut seen, &mut out);
    }
    out
}

/// `GET /v1/bootstrap`.
pub fn bootstrap(hub: &MobileHub) -> Value {
    let settings = load_settings(hub, &hub.default_workspace);
    let (models, default) = wire::build_models(&settings);
    let workspaces = match store(hub) {
        Ok(st) => recent_workspaces(hub, &st),
        Err(_) => vec![json!({
            "path": hub.default_workspace.to_string_lossy(),
            "name": workspace_name(&hub.default_workspace.to_string_lossy()),
        })],
    };
    let ws = hub.default_workspace.to_string_lossy().into_owned();
    json!({
        "server": {
            "name": SERVER_NAME,
            "version": zerith_core::VERSION,
            "hostname": crate::config::hostname(),
            "os": crate::config::os_name(),
            "arch": crate::config::arch_name(),
        },
        "agent": {
            "name": hub.config.agent_name(),
            "workspace": ws,
        },
        "defaultWorkspace": ws,
        "workspaces": workspaces,
        "models": models,
        "defaultModel": default,
        "capabilities": {
            "tools": true,
            "approvals": true,
            "questions": true,
            "steer": true,
            "attachments": false,
        },
    })
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

fn list_sessions(hub: &MobileHub, req: &Request) -> Result<RouteOutcome, ApiError> {
    let limit = parse_limit(req.query_param("limit"), 50, MAX_SESSIONS_LIMIT)?;
    let offset = parse_offset(req.query_param("offset"))?;
    let query = req
        .query_param("query")
        .map(|q| q.trim().to_lowercase())
        .filter(|q| !q.is_empty());
    let st = store(hub)?;
    let settings = load_settings(hub, &hub.default_workspace);
    let sessions = st
        .list_sessions_filtered(&SessionFilter {
            exclude_source: Some(SessionSource::Subagent),
            limit: 0,
            ..SessionFilter::default()
        })
        .map_err(|e| {
            ApiError::new(
                500,
                "internal_error",
                format!("Não foi possível listar as sessões: {e}"),
            )
        })?;
    // `query` filters title AND the last text, so in that case every session's
    // last text has to be read; without a query only the requested page is
    // summarized. Either way the heavy columns are never loaded for sessions
    // the caller did not ask for.
    let (total, page): (usize, Vec<SessionSummary>) = match &query {
        Some(q) => {
            let mut matched: Vec<(&Session, Option<String>)> = Vec::new();
            for s in &sessions {
                let (_, last) = session_stats(&st, &s.id);
                let in_title = s.title.to_lowercase().contains(q);
                let in_last = last
                    .as_deref()
                    .is_some_and(|t| t.to_lowercase().contains(q));
                if in_title || in_last {
                    matched.push((s, last));
                }
            }
            let total = matched.len();
            let page = matched
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(s, last)| {
                    let (count, _) = session_stats(&st, &s.id);
                    summary_of(hub, &st, &settings, s, last.as_deref(), count)
                })
                .collect();
            (total, page)
        }
        None => {
            let total = sessions.len();
            let page = sessions
                .iter()
                .skip(offset)
                .take(limit)
                .map(|s| {
                    let (count, last) = session_stats(&st, &s.id);
                    summary_of(hub, &st, &settings, s, last.as_deref(), count)
                })
                .collect();
            (total, page)
        }
    };
    Ok(RouteOutcome::ok(json!({"sessions": page, "total": total})))
}

fn create_session(hub: &MobileHub, req: &Request) -> Result<RouteOutcome, ApiError> {
    let map = body_object(req, true)?;
    let profile = opt_string(&map, "profile")?
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty());
    let is_voice = match profile.as_deref() {
        None => false,
        Some("voice") => true,
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "profile inválido: {other:?} (aceito: \"voice\")"
            )))
        }
    };
    let title_raw = opt_string(&map, "title")?.unwrap_or_default();
    let title = {
        let t = title_raw.trim();
        let t = if t.is_empty() {
            if is_voice {
                "Voz"
            } else {
                "Nova conversa"
            }
        } else {
            t
        };
        truncate_chars(t, 120).trim_end().to_string()
    };
    let workspace = match opt_string(&map, "workspace")?
        .map(|w| w.trim().to_string())
        .filter(|w| !w.is_empty())
    {
        Some(raw) => {
            let p = PathBuf::from(&raw);
            if !p.is_dir() {
                return Err(ApiError::bad_request(format!(
                    "workspace não existe ou não é um diretório: {raw}"
                )));
            }
            p
        }
        None => hub.default_workspace.clone(),
    };
    let model = opt_string(&map, "model")?
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    let settings = load_settings(hub, &workspace);

    let st = store(hub)?;
    let (session, created) = if is_voice {
        st.ensure_tagged_session(&title, SessionSource::Native, "ios-voice", "voice")
    } else {
        st.create_session(&title, SessionSource::Native)
            .map(|s| (s, true))
    }
    .map_err(|e| {
        ApiError::new(
            500,
            "internal_error",
            format!("Não foi possível criar a sessão: {e}"),
        )
    })?;
    let workspace_text = workspace.to_string_lossy().into_owned();
    if created {
        if let Err(e) = st.set_workspace(&session.id, &workspace_text) {
            let _ = st.delete_session(&session.id);
            return Err(ApiError::new(
                500,
                "internal_error",
                format!("Não foi possível gravar o workspace da sessão: {e}"),
            ));
        }
    }
    if let Some(m) = &model {
        let provider = wire::provider_for_model(&settings, m);
        if let Err(e) = st.set_session_model(&session.id, Some(m), provider.as_deref()) {
            if created {
                let _ = st.delete_session(&session.id);
            }
            return Err(ApiError::new(
                500,
                "internal_error",
                format!("Não foi possível gravar o modelo da sessão: {e}"),
            ));
        }
    }
    let fresh = st.session(&session.id).ok().flatten().unwrap_or(session);
    let (count, last) = if created {
        (0, None)
    } else {
        session_stats(&st, &fresh.id)
    };
    let summary = summary_of(hub, &st, &settings, &fresh, last.as_deref(), count);
    let payload = json!({ "session": summary });
    Ok(if created {
        RouteOutcome::created(payload)
    } else {
        RouteOutcome::ok(payload)
    })
}

fn get_session(hub: &MobileHub, id: &str, req: &Request) -> Result<RouteOutcome, ApiError> {
    let limit = parse_limit(req.query_param("limit"), 200, MAX_MESSAGES_LIMIT)?;
    let st = store(hub)?;
    let session = find_app_session(&st, id)?;
    let messages: Vec<MessageView> = st
        .recent_messages(id, limit)
        .map_err(|e| {
            ApiError::new(
                500,
                "internal_error",
                format!("Não foi possível ler as mensagens: {e}"),
            )
        })?
        .iter()
        .map(MessageView::from)
        .collect();
    let summary = summary_for(hub, &st, &session);
    Ok(RouteOutcome::ok(
        json!({"session": summary, "messages": messages}),
    ))
}

fn patch_session(hub: &MobileHub, id: &str, req: &Request) -> Result<RouteOutcome, ApiError> {
    let map = body_object(req, true)?;
    let title = opt_string(&map, "title")?
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .map(|t| truncate_chars(&t, 120).trim_end().to_string())
        .filter(|t| !t.is_empty());
    let model = opt_string(&map, "model")?
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    let st = store(hub)?;
    let session = find_app_session(&st, id)?;
    let ws = workspace_of(hub, &st, id);
    let settings = load_settings(hub, &ws);
    if let Some(t) = &title {
        st.rename_session(id, t).map_err(|e| {
            ApiError::new(
                500,
                "internal_error",
                format!("Não foi possível renomear a sessão: {e}"),
            )
        })?;
    }
    if let Some(m) = &model {
        let provider = wire::provider_for_model(&settings, m);
        st.set_session_model(id, Some(m), provider.as_deref())
            .map_err(|e| {
                ApiError::new(
                    500,
                    "internal_error",
                    format!("Não foi possível gravar o modelo da sessão: {e}"),
                )
            })?;
    }
    let _ = session;
    let fresh = find_app_session(&st, id)?;
    let (count, last) = session_stats(&st, id);
    let summary = summary_of(hub, &st, &settings, &fresh, last.as_deref(), count);
    Ok(RouteOutcome::ok(json!({"session": summary})))
}

fn delete_session(hub: &MobileHub, id: &str) -> Result<RouteOutcome, ApiError> {
    hub.delete_session(id)?;
    Ok(RouteOutcome::ok(json!({"ok": true})))
}

// ---------------------------------------------------------------------------
// Turns
// ---------------------------------------------------------------------------

fn start_turn(hub: &MobileHub, session_id: &str, req: &Request) -> Result<RouteOutcome, ApiError> {
    let map = body_object(req, false)?;
    let text = req_string(&map, "text")?;
    let input = StartTurnInput {
        text,
        model: opt_string(&map, "model")?,
        mode: opt_string(&map, "mode")?,
        reasoning_effort: opt_string(&map, "reasoningEffort")?,
    };
    let body = hub.start_turn(session_id, input)?;
    Ok(RouteOutcome::accepted(body))
}

fn turn_view(hub: &MobileHub, id: &str) -> Result<RouteOutcome, ApiError> {
    hub.turn_view(id)
        .map(RouteOutcome::ok)
        .ok_or_else(|| ApiError::not_found("Turno não encontrado."))
}

fn events_stream(hub: &MobileHub, id: &str, req: &Request) -> Result<RouteOutcome, ApiError> {
    let after = replay_after(
        req.query_param("after").as_deref(),
        req.header("last-event-id"),
    )
    .map_err(ApiError::bad_request)?;
    if !hub.has_turn(id) {
        return Err(ApiError::stream_not_found(
            "Stream do turno não encontrado ou expirado.",
        ));
    }
    Ok(RouteOutcome::Sse {
        turn_id: id.to_string(),
        after,
    })
}

fn answer_approval(
    hub: &MobileHub,
    turn_id: &str,
    req: &Request,
) -> Result<RouteOutcome, ApiError> {
    let map = body_object(req, false)?;
    let approval_id = req_u64(&map, "approvalId")?;
    let decision = req_string(&map, "decision")?;
    let body = hub.answer_approval(turn_id, approval_id, decision.trim())?;
    Ok(RouteOutcome::ok(body))
}

fn answer_question(
    hub: &MobileHub,
    turn_id: &str,
    req: &Request,
) -> Result<RouteOutcome, ApiError> {
    let map = body_object(req, false)?;
    let question_id = req_u64(&map, "questionId")?;
    let answers = match map.get("answers") {
        Some(Value::Array(list)) => {
            let mut out = Vec::with_capacity(list.len());
            for item in list {
                match item {
                    Value::String(s) => out.push(s.clone()),
                    _ => {
                        return Err(ApiError::bad_request(
                            "campo answers deve ser uma lista de strings.",
                        ))
                    }
                }
            }
            out
        }
        _ => {
            return Err(ApiError::bad_request(
                "campo answers é obrigatório e deve ser uma lista de strings.",
            ))
        }
    };
    let body = hub.answer_question(turn_id, question_id, answers)?;
    Ok(RouteOutcome::ok(body))
}

fn steer(hub: &MobileHub, turn_id: &str, req: &Request) -> Result<RouteOutcome, ApiError> {
    let map = body_object(req, false)?;
    let text = req_string(&map, "text")?;
    let body = hub.steer_turn(turn_id, &text)?;
    Ok(RouteOutcome::accepted(body))
}

fn voice_tts(hub: &MobileHub, req: &Request) -> Result<RouteOutcome, ApiError> {
    let map = body_object(req, false)?;
    let text = req_string(&map, "text")?;
    let model = opt_string(&map, "model")?;
    let voice_name = opt_string(&map, "voice")?;
    let speed = map.get("speed").and_then(Value::as_f64);
    let body = voice::synthesize_tts(hub, &text, model.as_deref(), voice_name.as_deref(), speed)?;
    Ok(RouteOutcome::ok(body))
}

fn voice_stt(hub: &MobileHub, req: &Request) -> Result<RouteOutcome, ApiError> {
    let map = body_object(req, false)?;
    let audio_b64 = req_string(&map, "audioBase64")?;
    let format = opt_string(&map, "format")?;
    let model = opt_string(&map, "model")?;
    let language = opt_string(&map, "language")?;
    let body = voice::transcribe_stt(
        hub,
        &audio_b64,
        format.as_deref(),
        model.as_deref(),
        language.as_deref(),
    )?;
    Ok(RouteOutcome::ok(body))
}

fn voice_concierge(hub: &MobileHub, req: &Request) -> Result<RouteOutcome, ApiError> {
    let map = body_object(req, false)?;
    let mode = opt_string(&map, "mode")?.unwrap_or_else(|| "route".into());
    let text = req_string(&map, "text")?;
    let agent_reply = opt_string(&map, "agentReply")?;
    let history = map
        .get("history")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let body = voice::voice_concierge(hub, &mode, &text, agent_reply.as_deref(), history)?;
    Ok(RouteOutcome::ok(body))
}

fn voice_live_token(hub: &MobileHub, req: &Request) -> Result<RouteOutcome, ApiError> {
    let map = body_object(req, true)?;
    let voice_name = opt_string(&map, "voice")?;
    let body = voice::create_live_token(hub, voice_name.as_deref())?;
    Ok(RouteOutcome::ok(body))
}

/// Formats the SSE frame of one buffered event (small helper used by the
/// server; kept public for integration tests).
pub fn sse_frame(ev: &Event) -> String {
    ev.to_sse()
}

/// Ensures `state` is one of the terminal states (used in tests/assertions).
pub fn is_terminal_state(state: TurnState) -> bool {
    state.is_terminal()
}

/// Re-export so tests can build a placeholder-title check without touching
/// the engine internals.
pub fn placeholder_title(title: &str) -> bool {
    is_placeholder_title(title)
}

/// `Paths::with_root` convenience (tests build hubs with a temporary root).
pub fn paths_with_root(root: &Path) -> Paths {
    Paths::with_root(root)
}
