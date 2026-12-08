//! One Muse side chat per Zerith session, and one reply per request.
//!
//! Flow and event vocabulary from manishkumar1601/muse-ai-api
//! `src/hatch/chat.ts` and its `memory/` notes (MIT): register the node,
//! register capabilities, open `/chat/subscribe`, then `POST /chat/stream`
//! with a client-chosen `session_id` (that UUID *is* the side chat: the first
//! message creates it). The reply streams as `delta.text_append` events and
//! ends with `delta.message_done`; replayed history is dropped by `ts_ms`.
//! A brand-new side chat does not push its first reply to a subscription
//! opened before it existed, so when the stream stays quiet the reply is read
//! from `/chat/history` until it is stable.
//!
//! Prompt layout (`[Role]` blocks and the closing `[Instruction]`) follows
//! DaBinBinah/muse-bridge `core/prompt.py` (MIT). The side chat remembers
//! earlier turns, so after the first request only what is new goes out.

use super::hatch::{HatchConn, Inbound};
use super::tools;
use super::ws::Socket;
use crate::{Cancel, ChatMessage, ChatRequest, ProviderError, Role, ToolDef};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const CAPABILITIES: [&str; 4] = [
    "chat_cancel",
    "delta_stream",
    "custom_reactions",
    "custom_reactions_facebook_thumbs_up_v1",
];

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// --- the side chat a session talks to --------------------------------------------

/// What was already said in a side chat. Committed only after a reply came
/// back, so a failed attempt is simply sent again.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ThreadState {
    pub session_id: String,
    pub node_id: String,
    /// Non-system messages of the request that last got a reply.
    pub sent: usize,
    pub digest: String,
    pub system_digest: String,
    pub tools_digest: String,
    pub updated_at: i64,
}

static THREADS: Mutex<Option<HashMap<String, ThreadState>>> = Mutex::new(None);
const MAX_THREADS: usize = 500;

fn threads_file() -> std::path::PathBuf {
    super::state_dir().join("muse-threads.json")
}

fn with_threads<T>(f: impl FnOnce(&mut HashMap<String, ThreadState>) -> T) -> T {
    let mut guard = THREADS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(|| {
        std::fs::read_to_string(threads_file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    });
    f(map)
}

/// Which side chat a request continues: the Zerith session (when the turn
/// set one on this thread) plus the conversation's first message. The
/// second part keeps a subagent or a compaction call on the same thread from
/// taking over the session's side chat, and gives calls without a session
/// (subagents run on their own threads) a side chat that lasts their loop.
pub fn thread_key(account: &str, conversation: Option<&str>, req: &ChatRequest) -> String {
    let first = req
        .messages
        .iter()
        .find(|m| m.role != Role::System)
        .map(|m| m.content.as_str())
        .unwrap_or("");
    let anchor = crate::sha256_hex(first.as_bytes());
    format!(
        "{account}:{}:{}",
        conversation.unwrap_or("-"),
        &anchor[..16.min(anchor.len())]
    )
}

pub fn load_thread(key: &str) -> Option<ThreadState> {
    with_threads(|m| m.get(key).cloned())
}

pub fn save_thread(key: &str, state: ThreadState) {
    with_threads(|m| {
        m.insert(key.to_string(), state);
        // pick up side chats another Zerith process started meanwhile
        let path = threads_file();
        super::merge_shared_map(&path, m, |a, b| a.updated_at > b.updated_at);
        if m.len() > MAX_THREADS {
            let mut by_age: Vec<(String, i64)> =
                m.iter().map(|(k, v)| (k.clone(), v.updated_at)).collect();
            by_age.sort_by_key(|(_, t)| *t);
            for (k, _) in by_age.into_iter().take(m.len() - MAX_THREADS) {
                m.remove(&k);
            }
        }
        super::write_shared_map(&path, m);
    });
}

// --- flattening ------------------------------------------------------------------

/// A tolerant fingerprint: replay from the database may re-mask arguments or
/// trim long tool output, which must not start a new side chat every turn.
fn fingerprint(msgs: &[ChatMessage]) -> String {
    let mut s = String::new();
    for m in msgs {
        match m.role {
            Role::Assistant => {
                s.push_str("A:");
                for c in &m.tool_calls {
                    s.push_str(&c.name);
                    s.push(',');
                }
            }
            role => {
                s.push_str(match role {
                    Role::User => "U:",
                    Role::Tool => "T:",
                    _ => "S:",
                });
                s.push_str(m.tool_call_id.as_deref().unwrap_or(""));
                s.push('|');
                s.extend(m.content.chars().take(200));
            }
        }
        s.push('\n');
    }
    crate::sha256_hex(s.as_bytes())
}

fn tools_fingerprint(tools: &[ToolDef]) -> String {
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    crate::sha256_hex(
        serde_json::to_string(&json!([names, tools]))
            .unwrap_or_default()
            .as_bytes(),
    )
}

/// Tools are offered unless the request says `none`.
pub fn offered(req: &ChatRequest) -> &[ToolDef] {
    if req.tool_choice.as_deref().map(str::trim) == Some("none") {
        &[]
    } else {
        &req.tools
    }
}

fn tool_name(all: &[ChatMessage], call_id: &str) -> Option<String> {
    all.iter()
        .flat_map(|m| m.tool_calls.iter())
        .find(|c| c.id == call_id)
        .map(|c| c.name.clone())
}

fn block(m: &ChatMessage, all: &[ChatMessage]) -> Option<String> {
    let text = m.content.trim();
    match m.role {
        Role::System => (!text.is_empty()).then(|| format!("[System]\n{text}")),
        Role::User => (!text.is_empty()).then(|| format!("[User]\n{text}")),
        Role::Assistant => {
            let calls = (!m.tool_calls.is_empty()).then(|| tools::render_calls(&m.tool_calls));
            match (text.is_empty(), calls) {
                (true, None) => None,
                (false, None) => Some(format!("[Assistant]\n{text}")),
                (true, Some(c)) => Some(format!("[Assistant]\n{c}")),
                (false, Some(c)) => Some(format!("[Assistant]\n{text}\n{c}")),
            }
        }
        Role::Tool => {
            let id = m.tool_call_id.as_deref().unwrap_or("");
            let name = tool_name(all, id).unwrap_or_else(|| "tool".into());
            Some(format!("[Tool result: {name} ({id})]\n{text}"))
        }
    }
}

const CONTINUE: &str = "[Instruction]\nContinue the conversation above and reply as the Assistant to the last message. Output only the reply.";

fn closing(last: Option<&ChatMessage>, tools_on: bool) -> &'static str {
    match last.map(|m| m.role) {
        Some(Role::Tool) if tools_on => tools::TOOL_CONTINUATION,
        _ => CONTINUE,
    }
}

/// What to send, and what to remember if it gets a reply.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub text: String,
    /// A new side chat (fresh `session_id`).
    pub fresh: bool,
    pub after: ThreadState,
}

pub fn plan(req: &ChatRequest, prev: Option<&ThreadState>) -> Plan {
    let offered = offered(req);
    let system: Vec<&ChatMessage> = req
        .messages
        .iter()
        .filter(|m| m.role == Role::System)
        .collect();
    let system_text = system
        .iter()
        .map(|m| m.content.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let convo: Vec<ChatMessage> = req
        .messages
        .iter()
        .filter(|m| m.role != Role::System)
        .cloned()
        .collect();
    let system_digest = crate::sha256_hex(system_text.as_bytes());
    let tools_digest = tools_fingerprint(offered);
    let choice = req.tool_choice.as_deref();

    let continued = prev.and_then(|p| {
        if p.session_id.is_empty()
            || p.sent > convo.len()
            || fingerprint(&convo[..p.sent]) != p.digest
        {
            return None;
        }
        let mut rest = &convo[p.sent..];
        // the side chat already holds its own reply to the last request
        while rest.first().is_some_and(|m| m.role == Role::Assistant) {
            rest = &rest[1..];
        }
        (!rest.is_empty()).then_some((p, rest))
    });

    let (text, fresh, session_id, node_id) = match continued {
        Some((p, rest)) => {
            let mut parts = Vec::new();
            if p.system_digest != system_digest && !system_text.is_empty() {
                parts.push(format!("[System instructions updated]\n{system_text}"));
            }
            let tools_changed = p.tools_digest != tools_digest;
            if !offered.is_empty() && tools_changed {
                parts.push(format!("[Tools]\n{}", tools::instructions(offered, choice)));
            }
            let lone_user = rest.len() == 1 && rest[0].role == Role::User && parts.is_empty();
            if lone_user {
                parts.push(rest[0].content.trim().to_string());
            } else {
                parts.extend(rest.iter().filter_map(|m| block(m, &req.messages)));
                parts.push(closing(rest.last(), !offered.is_empty()).to_string());
            }
            if !offered.is_empty() && !tools_changed {
                parts.push(tools::reminder(choice));
            }
            (
                parts.join("\n\n"),
                false,
                p.session_id.clone(),
                p.node_id.clone(),
            )
        }
        None => {
            let mut parts = Vec::new();
            if !system_text.is_empty() {
                parts.push(format!("[System]\n{system_text}"));
            }
            if !offered.is_empty() {
                parts.push(format!("[Tools]\n{}", tools::instructions(offered, choice)));
            }
            let lone_user = parts.is_empty() && convo.len() == 1 && convo[0].role == Role::User;
            if lone_user {
                parts.push(convo[0].content.trim().to_string());
            } else {
                parts.extend(convo.iter().filter_map(|m| block(m, &req.messages)));
                parts.push(closing(convo.last(), !offered.is_empty()).to_string());
            }
            (
                parts.join("\n\n"),
                true,
                super::uuid_v4(),
                prev.map(|p| p.node_id.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(super::uuid_v4),
            )
        }
    };
    Plan {
        text,
        fresh,
        after: ThreadState {
            session_id,
            node_id,
            sent: convo.len(),
            digest: fingerprint(&convo),
            system_digest,
            tools_digest,
            updated_at: now_ms() / 1000,
        },
    }
}

// --- events ----------------------------------------------------------------------

/// Words Muse (and its gateway) use when the plan is used up. Loose words such
/// as "limit" alone would bench healthy accounts (muse-gateway learned that).
pub fn mentions_quota(text: &str) -> bool {
    let low = text.to_lowercase();
    [
        "usage limit",
        "weekly limit",
        "rate limit",
        "ratelimit",
        "too many requests",
        "quota",
        "out of tokens",
        "upgrade your plan",
        "upgrade to pro",
    ]
    .iter()
    .any(|w| low.contains(w))
}

/// A reply that is only Muse saying the week is used up (not a long answer
/// that happens to mention limits).
pub fn is_quota_reply(text: &str) -> bool {
    let t = text.trim();
    t.chars().count() < 300 && {
        let low = t.to_lowercase();
        low.contains("reached your weekly")
            || low.contains("weekly limit reached")
            || low.contains("reached your usage limit")
            || low.contains("out of tokens")
    }
}

/// What one subscription event means.
#[derive(Debug, Clone, PartialEq)]
pub enum Fold {
    /// Not ours, replayed, or not text.
    Skip,
    /// Something happened (status, presentation): the reply is alive.
    Activity,
    Text(String),
    /// The reply ended; the full text when the event carries one.
    Done(Option<String>),
    QuotaError(String),
}

fn transcript_text(payload: &Value) -> String {
    payload["transcript"]["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            let role = m
                .get("role")
                .or_else(|| m.get("sender"))
                .or_else(|| m.get("author"));
            role.and_then(Value::as_str)
                .is_none_or(|r| r == "assistant")
        })
        .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str().map(str::to_string))
        .collect()
}

/// Folds one `/chat/subscribe` event. `since_ms` drops replayed history
/// (with 5 s of slack for clock skew, as the reference does).
pub fn fold_event(obj: &Value, since_ms: i64, session_id: &str) -> Fold {
    if let Some(ts) = obj["ts_ms"].as_i64() {
        if ts < since_ms - 5_000 {
            return Fold::Skip;
        }
    }
    let payload = &obj["payload"];
    for key in ["session_id", "thread_id"] {
        if let Some(sid) = payload[key].as_str().or_else(|| obj[key].as_str()) {
            if !sid.is_empty() && sid != session_id {
                return Fold::Skip;
            }
        }
    }
    let event = obj["event"].as_str().unwrap_or("");
    match event {
        "delta.text_append" => {
            let t = payload["text"]
                .as_str()
                .or_else(|| payload["delta"].as_str())
                .unwrap_or("");
            if t.is_empty() {
                Fold::Activity
            } else {
                Fold::Text(t.to_string())
            }
        }
        "delta.message_done" => {
            let t = transcript_text(payload);
            Fold::Done((!t.is_empty()).then_some(t))
        }
        "message.assistant" => {
            let t = payload["display_text"]
                .as_str()
                .or_else(|| payload["content"].as_str())
                .unwrap_or("");
            Fold::Done((!t.is_empty()).then(|| t.to_string()))
        }
        "message.user" | "chat.seen" | "reactions.updated" => Fold::Skip,
        e if e.ends_with("error") || e.contains(".error") => {
            let msg = payload.to_string();
            if mentions_quota(&msg) {
                Fold::QuotaError(super::redact(&msg))
            } else {
                Fold::Activity
            }
        }
        _ => Fold::Activity,
    }
}

/// The assistant's text after our message in a `/chat/history` answer:
/// `(text, finished)`. `finished` is the event's own status when it has one.
pub fn history_reply(body: &Value, message_id: &str) -> Option<(String, bool)> {
    let events = body["result"]["chat_events"]
        .as_array()
        .or_else(|| body["chat_events"].as_array())?;
    let ours = events.iter().position(|e| e["message_id"] == message_id)?;
    let last = events[ours + 1..]
        .iter()
        .rfind(|e| e["event_name"] == "message.assistant" && e["display_text"].is_string())?;
    let text = last["display_text"].as_str().unwrap_or("").to_string();
    let finished = match last["status"].as_str() {
        Some(s) => matches!(s, "completed" | "complete" | "done" | "finished"),
        None => true,
    };
    Some((text, finished))
}

// --- one request -------------------------------------------------------------------

pub struct Turn<'a> {
    pub message: &'a str,
    pub session_id: &'a str,
    pub node_id: &'a str,
    pub timezone: &'a str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub text: String,
    pub message_id: Option<String>,
    pub via_history: bool,
}

pub struct Limits {
    /// No sign of life for this long ends the wait.
    pub idle: Duration,
    /// Nothing waits longer than this.
    pub total: Duration,
    /// History poll cadence once the stream is quiet.
    pub poll_every: Duration,
    pub quiet_before_poll: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(180),
            total: Duration::from_secs(20 * 60),
            poll_every: Duration::from_millis(1500),
            quiet_before_poll: Duration::from_millis(2500),
        }
    }
}

/// How long the subscription must stay quiet before the replay of the side
/// chat counts as over and our message goes out.
const REPLAY_QUIET: Duration = Duration::from_millis(400);

fn http_failure(path: &str, status: i32, body: &Value) -> ProviderError {
    let text = super::redact(&body.to_string().chars().take(400).collect::<String>());
    if status == 429 || mentions_quota(&text) {
        return ProviderError::RateLimited {
            retry_after_ms: None,
            body: format!("muse {path}: {text}"),
        };
    }
    ProviderError::Http {
        status: u16::try_from(status).unwrap_or(502),
        body: format!("muse {path}: {text}"),
    }
}

/// Sends one message on an open connection and collects the reply,
/// handing text to `on_text` as it arrives.
pub fn converse<S: Socket>(
    conn: &mut HatchConn<S>,
    turn: &Turn<'_>,
    cancel: &Cancel,
    limits: &Limits,
    on_text: &mut dyn FnMut(&str),
) -> crate::Result<Reply> {
    let platform = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    conn.request(
        "POST",
        "/api/nodes/register",
        Some(&json!({
            "node_id": turn.node_id, "display_name": "zerith", "platform": platform,
            "commands_v2": {"ping": {"description": "Connection liveness check"}},
        })),
    )?;
    conn.request(
        "POST",
        "/client/register-capabilities",
        Some(&json!({
            "client_id": turn.node_id, "platform": "web", "display_name": "zerith",
            "version": env!("CARGO_PKG_VERSION"),
            "capabilities": {
                "data_sources": {}, "device_commands": {}, "hatch_app_commands": {},
                "rendering": {
                    "supported_presentations": ["text_with_button", "generic_list"],
                    "supported_inline_presentations": ["option"],
                    "supported_text_entities": [],
                },
            },
        })),
    )?;
    let sub = conn.request(
        "POST",
        "/chat/subscribe",
        Some(&json!({
            "after_stream_seq": 0, "after_chat_event_seq": 0,
            "capabilities": CAPABILITIES, "session_id": turn.session_id,
        })),
    )?;

    let started = Instant::now();
    let mut last_life = Instant::now();
    let mut send_sid: Option<i64> = None;
    let mut send_start_ms = now_ms();
    let mut subscribed_at: Option<Instant> = None;
    let mut last_sub_event: Option<Instant> = None;
    // `subscribe` replays the whole side chat (after_chat_event_seq 0): the
    // previous turn's reply, ended a second ago, sits inside the 5 s ts_ms
    // slack. Its events all carry a `seq` no higher than the last one seen
    // before our message went out.
    let mut max_seq: Option<i64> = None;
    let mut seq_floor: Option<i64> = None;
    let mut sub_dead = false;
    let mut ack: Option<String> = None;
    let mut streamed = String::new();
    let mut diverged = false;
    let mut history_sid: Option<i64> = None;
    let mut last_poll: Option<Instant> = None;
    let mut last_history: Option<String> = None;

    let emit =
        |streamed: &mut String, diverged: &mut bool, full: &str, on: &mut dyn FnMut(&str)| {
            if *diverged {
                return;
            }
            match full.strip_prefix(streamed.as_str()) {
                Some(suffix) if !suffix.is_empty() => {
                    on(suffix);
                    streamed.push_str(suffix);
                }
                Some(_) => {}
                // a later snapshot rewrote shown text: stop streaming, the final
                // text still comes back whole
                None => *diverged = true,
            }
        };

    loop {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        if started.elapsed() > limits.total || last_life.elapsed() > limits.idle {
            if !streamed.is_empty() && ack.is_some() {
                return Ok(Reply {
                    text: streamed,
                    message_id: ack,
                    via_history: false,
                });
            }
            return Err(ProviderError::Transport(
                "muse: tempo esgotado esperando a resposta".into(),
            ));
        }
        // send once the subscription is live and its replay of the side chat
        // has gone quiet, or after 3 s regardless
        let replay_over = subscribed_at
            .is_some_and(|at| last_sub_event.map_or(at, |e| e.max(at)).elapsed() > REPLAY_QUIET);
        if send_sid.is_none()
            && (replay_over || sub_dead || started.elapsed() > Duration::from_secs(3))
        {
            seq_floor = max_seq;
            send_start_ms = now_ms();
            send_sid = Some(conn.request(
                "POST",
                "/chat/stream",
                Some(&json!({
                    "message": turn.message, "node_id": turn.node_id,
                    "capabilities": CAPABILITIES, "timezone": turn.timezone,
                    "session_id": turn.session_id,
                    "metadata": {"thread_is_dictation_used": false},
                })),
            )?);
            last_life = Instant::now();
        }
        // a quiet stream after the ack: ask the history
        let quiet = sub_dead || last_life.elapsed() > limits.quiet_before_poll;
        if let (Some(_), None, true) = (&ack, history_sid, quiet) {
            if last_poll.is_none_or(|t| t.elapsed() > limits.poll_every) {
                history_sid = Some(conn.request(
                    "GET",
                    &format!(
                        "/chat/history?limit=40&transcript_mode=messages&session_id={}",
                        super::hatch::enc(turn.session_id)
                    ),
                    None,
                )?);
                last_poll = Some(Instant::now());
            }
        }

        let Some(ev) = conn.poll(Duration::from_millis(200))? else {
            continue;
        };
        match ev {
            Inbound::Responded { sid, .. } if sid == sub => {
                subscribed_at.get_or_insert_with(Instant::now);
            }
            Inbound::Event { sid, obj } if sid == sub => {
                last_sub_event = Some(Instant::now());
                let seq = obj["seq"].as_i64();
                if let Some(s) = seq {
                    max_seq = Some(max_seq.map_or(s, |m| m.max(s)));
                }
                // before our message went out, everything is history
                if send_sid.is_none() {
                    continue;
                }
                if seq.zip(seq_floor).is_some_and(|(s, floor)| s <= floor) {
                    continue;
                }
                match fold_event(&obj, send_start_ms, turn.session_id) {
                    Fold::Skip => {}
                    Fold::Activity => last_life = Instant::now(),
                    Fold::Text(t) => {
                        last_life = Instant::now();
                        if send_sid.is_some() && !diverged {
                            let full = format!("{streamed}{t}");
                            emit(&mut streamed, &mut diverged, &full, on_text);
                        }
                    }
                    Fold::Done(full) => {
                        // A reply ends only after muse.ai took our message: an
                        // end that comes first is a late replay. If it was ours
                        // after all, the history poll below still reads it.
                        if ack.is_none() {
                            continue;
                        }
                        let text = match full {
                            Some(f) => {
                                emit(&mut streamed, &mut diverged, &f, on_text);
                                f
                            }
                            None => streamed.clone(),
                        };
                        if is_quota_reply(&text) {
                            return Err(ProviderError::RateLimited {
                                retry_after_ms: None,
                                body: format!("muse: {}", super::redact(text.trim())),
                            });
                        }
                        return Ok(Reply {
                            text,
                            message_id: ack,
                            via_history: false,
                        });
                    }
                    Fold::QuotaError(body) => {
                        return Err(ProviderError::RateLimited {
                            retry_after_ms: None,
                            body: format!("muse: {body}"),
                        })
                    }
                }
            }
            Inbound::Complete { sid, .. } | Inbound::Reset { sid, .. } if sid == sub => {
                sub_dead = true;
            }
            Inbound::Complete { sid, status, body } if Some(sid) == send_sid => {
                if !(200..300).contains(&status) {
                    return Err(http_failure("/chat/stream", status, &body));
                }
                last_life = Instant::now();
                ack = Some(
                    body["message_id"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_default(),
                );
            }
            Inbound::Reset { sid, code, reason } if Some(sid) == send_sid => {
                return Err(ProviderError::Transport(format!(
                    "muse recusou a mensagem (reset {code}: {})",
                    super::redact(&reason)
                )));
            }
            Inbound::Complete { sid, status, body } if Some(sid) == history_sid => {
                history_sid = None;
                if !(200..300).contains(&status) {
                    continue;
                }
                let Some(id) = ack.as_deref().filter(|id| !id.is_empty()) else {
                    continue;
                };
                let Some((text, finished)) = history_reply(&body, id) else {
                    continue;
                };
                if text.is_empty() {
                    continue;
                }
                if last_history.as_deref() != Some(text.as_str()) {
                    last_life = Instant::now();
                    emit(&mut streamed, &mut diverged, &text, on_text);
                }
                // the same text twice in a row: it stopped growing
                if finished && last_history.as_deref() == Some(text.as_str()) {
                    if is_quota_reply(&text) {
                        return Err(ProviderError::RateLimited {
                            retry_after_ms: None,
                            body: format!("muse: {}", super::redact(text.trim())),
                        });
                    }
                    return Ok(Reply {
                        text,
                        message_id: ack,
                        via_history: true,
                    });
                }
                last_history = Some(text);
            }
            Inbound::Reset { sid, .. } if Some(sid) == history_sid => history_sid = None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::muse::hatch::fake;
    use crate::ToolCall;

    fn req(msgs: Vec<ChatMessage>) -> ChatRequest {
        ChatRequest::new("muse-spark", msgs)
    }

    #[test]
    fn a_session_keeps_one_side_chat_and_others_get_their_own() {
        let turn1 = req(vec![
            ChatMessage::system("sys v1"),
            ChatMessage::user("fix the bug"),
        ]);
        let turn2 = req(vec![
            ChatMessage::system("sys v2, memory changed"),
            ChatMessage::user("fix the bug"),
            ChatMessage::assistant("done", vec![]),
            ChatMessage::user("now the tests"),
        ]);
        let k1 = thread_key("vm-1", Some("sess-a"), &turn1);
        // same session, same conversation: same side chat across turns
        assert_eq!(k1, thread_key("vm-1", Some("sess-a"), &turn2));
        // a subagent on the same thread starts its own
        let sub = req(vec![ChatMessage::user("explore src/")]);
        assert_ne!(k1, thread_key("vm-1", Some("sess-a"), &sub));
        // other session, other account, no session: all distinct
        assert_ne!(k1, thread_key("vm-1", Some("sess-b"), &turn1));
        assert_ne!(k1, thread_key("vm-2", Some("sess-a"), &turn1));
        let none = thread_key("vm-1", None, &sub);
        assert!(none.starts_with("vm-1:-:"), "{none}");
        assert_eq!(none, thread_key("vm-1", None, &sub));
    }

    #[test]
    fn subscription_events_fold_into_text_and_done() {
        let since = 1_000_000;
        let ev = |name: &str, payload: Value, ts: i64| json!({"event": name, "payload": payload, "ts_ms": ts, "seq": 1});
        assert_eq!(
            fold_event(
                &ev("delta.text_append", json!({"text": "oi"}), since),
                since,
                "s"
            ),
            Fold::Text("oi".into())
        );
        assert_eq!(
            fold_event(
                &ev("delta.text_append", json!({"delta": "x"}), since),
                since,
                "s"
            ),
            Fold::Text("x".into())
        );
        // replayed history is older than the send
        assert_eq!(
            fold_event(
                &ev("delta.text_append", json!({"text": "old"}), since - 60_000),
                since,
                "s"
            ),
            Fold::Skip
        );
        // another side chat's events
        assert_eq!(
            fold_event(
                &ev(
                    "delta.text_append",
                    json!({"text": "x", "session_id": "other"}),
                    since
                ),
                since,
                "s"
            ),
            Fold::Skip
        );
        let done = ev(
            "delta.message_done",
            json!({"transcript": {"messages": [
                {"role": "user", "content": [{"type": "text", "text": "pergunta"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "resposta"}, {"type": "image"}]},
            ]}}),
            since,
        );
        assert_eq!(
            fold_event(&done, since, "s"),
            Fold::Done(Some("resposta".into()))
        );
        assert_eq!(
            fold_event(&ev("delta.message_done", json!({}), since), since, "s"),
            Fold::Done(None)
        );
        assert_eq!(
            fold_event(
                &ev("message.assistant", json!({"display_text": "fim"}), since),
                since,
                "s"
            ),
            Fold::Done(Some("fim".into()))
        );
        assert_eq!(
            fold_event(
                &ev("agent.status", json!({"status": "thinking"}), since),
                since,
                "s"
            ),
            Fold::Activity
        );
        assert!(matches!(
            fold_event(
                &ev(
                    "chat.error",
                    json!({"message": "Weekly limit reached, upgrade your plan"}),
                    since
                ),
                since,
                "s"
            ),
            Fold::QuotaError(_)
        ));
        assert_eq!(
            fold_event(&ev("message.user", json!({}), since), since, "s"),
            Fold::Skip
        );
    }

    #[test]
    fn history_finds_the_reply_after_our_message() {
        let body = json!({"ok": true, "result": {"channel": "all", "chat_events": [
            {"event_name": "message.assistant", "display_text": "antiga", "message_id": "a0"},
            {"event_name": "message.user", "display_text": "oi", "message_id": "m-1"},
            {"event_name": "message.assistant", "display_text": "parcial", "message_id": "a1", "status": "streaming"},
            {"event_name": "message.assistant", "display_text": "SIDE-X-OK", "message_id": "a2"},
        ]}});
        assert_eq!(
            history_reply(&body, "m-1"),
            Some(("SIDE-X-OK".into(), true))
        );
        assert_eq!(history_reply(&body, "nope"), None);
        let streaming = json!({"result": {"chat_events": [
            {"event_name": "message.user", "message_id": "m-1"},
            {"event_name": "message.assistant", "display_text": "meio", "status": "in_progress"},
        ]}});
        assert_eq!(
            history_reply(&streaming, "m-1"),
            Some(("meio".into(), false))
        );
    }

    #[test]
    fn quota_words_are_strict() {
        assert!(mentions_quota("Too Many Requests"));
        assert!(!mentions_quota("the speed limit is 80"));
        assert!(is_quota_reply(
            "You've reached your weekly limit. It resets on Sep 30."
        ));
        assert!(!is_quota_reply(&format!(
            "{} reached your weekly limit",
            "x".repeat(400)
        )));
    }

    #[test]
    fn the_first_request_opens_a_side_chat_and_later_ones_send_only_whats_new() {
        let tools_list = vec![ToolDef {
            name: "read_file".into(),
            description: "Read".into(),
            parameters: json!({"type": "object"}),
        }];
        let mut msgs = vec![
            ChatMessage::system("Você é o Zerith."),
            ChatMessage::user("leia a.rs"),
        ];
        let first = plan(&req(msgs.clone()).tools(tools_list.clone()), None);
        assert!(first.fresh);
        assert!(first.text.starts_with("[System]\nVocê é o Zerith."));
        assert!(first.text.contains("[Tools]") && first.text.contains("\"read_file\""));
        assert!(first.text.contains("[User]\nleia a.rs"));
        assert!(first.text.ends_with(CONTINUE));
        assert_eq!(first.after.sent, 1);
        assert_eq!(first.after.session_id.len(), 36);

        // the model called a tool; the result comes back
        let call = ToolCall {
            id: "call_1".into(),
            name: "read_file".into(),
            arguments: "{\"path\":\"a.rs\"}".into(),
        };
        msgs.push(ChatMessage::assistant("", vec![call]));
        msgs.push(ChatMessage::tool("call_1", "fn main() {}"));
        let second = plan(
            &req(msgs.clone()).tools(tools_list.clone()),
            Some(&first.after),
        );
        assert!(!second.fresh);
        assert_eq!(second.after.session_id, first.after.session_id);
        assert!(second
            .text
            .starts_with("[Tool result: read_file (call_1)]\nfn main() {}"));
        assert!(second.text.contains(tools::TOOL_CONTINUATION));
        assert!(!second.text.contains("[System]") && !second.text.contains("[Tools]"));
        assert!(second.text.contains("Reminder"));

        // a plain follow-up goes verbatim (plus the reminder)
        msgs.push(ChatMessage::assistant("pronto", vec![]));
        msgs.push(ChatMessage::user("obrigado"));
        let third = plan(
            &req(msgs.clone()).tools(tools_list.clone()),
            Some(&second.after),
        );
        assert!(third.text.starts_with("obrigado"));

        // history rewritten (compaction): a new side chat with everything
        let rewritten = vec![
            ChatMessage::system("Você é o Zerith."),
            ChatMessage::user("resumo"),
            ChatMessage::user("e agora?"),
        ];
        let fourth = plan(&req(rewritten).tools(tools_list), Some(&third.after));
        assert!(fourth.fresh);
        assert_ne!(fourth.after.session_id, third.after.session_id);
        assert_eq!(fourth.after.node_id, third.after.node_id);
    }

    #[test]
    fn a_lone_message_without_system_or_tools_goes_verbatim() {
        let p = plan(&req(vec![ChatMessage::user("olá")]), None);
        assert_eq!(p.text, "olá");
        let none = plan(
            &req(vec![ChatMessage::user("olá")])
                .tools(vec![ToolDef {
                    name: "x".into(),
                    description: "".into(),
                    parameters: json!({}),
                }])
                .tool_choice("none"),
            None,
        );
        assert_eq!(none.text, "olá");
    }

    fn fast() -> Limits {
        Limits {
            idle: Duration::from_secs(10),
            total: Duration::from_secs(20),
            poll_every: Duration::from_millis(100),
            quiet_before_poll: Duration::from_millis(300),
        }
    }

    #[test]
    fn a_fake_subscribe_stream_ends_in_message_done() {
        let (port, h) = fake::spawn(|srv| {
            let (_, r1) = srv.next_request().unwrap();
            assert_eq!(r1.path, "/api/nodes/register");
            let node: Value = serde_json::from_slice(&r1.body).unwrap();
            let (_, r2) = srv.next_request().unwrap();
            assert_eq!(r2.path, "/client/register-capabilities");
            let caps: Value = serde_json::from_slice(&r2.body).unwrap();
            assert_eq!(caps["client_id"], node["node_id"], "one node id everywhere");
            let (sub, r3) = srv.next_request().unwrap();
            assert_eq!(r3.path, "/chat/subscribe");
            srv.open_stream(sub);
            let (send, r4) = srv.next_request().unwrap();
            assert_eq!(r4.path, "/chat/stream");
            let body: Value = serde_json::from_slice(&r4.body).unwrap();
            assert_eq!(body["message"], "oi");
            assert_eq!(body["node_id"], node["node_id"]);
            assert_eq!(body["session_id"], "side-1");
            let now = now_ms();
            // a replayed reply from an earlier turn must be ignored
            srv.event(sub, &json!({"event": "delta.text_append", "payload": {"text": "VELHO"}, "ts_ms": now - 3_600_000}));
            srv.complete(
                send,
                200,
                &json!({"message_id": "m-9", "session_id": "main"}),
            );
            srv.event(
                sub,
                &json!({"event": "agent.status", "payload": {"status": "thinking"}, "ts_ms": now}),
            );
            srv.event(
                sub,
                &json!({"event": "delta.text_append", "payload": {"text": "Olá"}, "ts_ms": now}),
            );
            srv.event(
                sub,
                &json!({"event": "delta.text_append", "payload": {"text": " mundo"}, "ts_ms": now}),
            );
            srv.event(sub, &json!({"event": "delta.message_done", "ts_ms": now, "payload": {"transcript": {"messages": [
                {"role": "assistant", "content": [{"type": "text", "text": "Olá mundo!"}]}]}}}));
            // keep the socket open until the client is done
            let _ = srv.next_request();
        });
        let mut conn = fake::connect(port);
        let mut chunks = Vec::new();
        let reply = converse(
            &mut conn,
            &Turn {
                message: "oi",
                session_id: "side-1",
                node_id: "node-1",
                timezone: "America/Sao_Paulo",
            },
            &Cancel::default(),
            &fast(),
            &mut |t| chunks.push(t.to_string()),
        )
        .unwrap();
        assert_eq!(reply.text, "Olá mundo!");
        assert_eq!(reply.message_id.as_deref(), Some("m-9"));
        assert!(!reply.via_history);
        assert_eq!(chunks, ["Olá", " mundo", "!"]);
        conn.close();
        h.join().unwrap();
    }

    /// A tool loop: the previous reply ended 2 s ago, and `subscribe` replays
    /// it (inside the 5 s ts_ms slack). Neither that replay nor a late replayed
    /// end before muse.ai acknowledged our message may become this reply.
    #[test]
    fn a_reply_replayed_from_the_last_turn_is_never_taken_for_the_new_one() {
        let (port, h) = fake::spawn(|srv| {
            let mut sub = 0;
            while let Some((sid, r)) = srv.next_request() {
                let recent = now_ms() - 2_000;
                match r.path.as_str() {
                    "/chat/subscribe" => {
                        sub = sid;
                        srv.open_stream(sid);
                        srv.event(sid, &json!({"event": "message.user", "payload": {"text": "antes"}, "ts_ms": recent, "seq": 7}));
                        srv.event(sid, &json!({"event": "delta.text_append", "payload": {"text": "RESPOSTA ANTERIOR"}, "ts_ms": recent, "seq": 8}));
                        srv.event(sid, &json!({"event": "delta.message_done", "ts_ms": recent, "seq": 9, "payload": {"transcript": {"messages": [
                            {"role": "assistant", "content": [{"type": "text", "text": "RESPOSTA ANTERIOR"}]}]}}}));
                    }
                    "/chat/stream" => {
                        // a replayed end that slips in before the ack
                        srv.event(sub, &json!({"event": "delta.message_done", "ts_ms": recent, "payload": {"transcript": {"messages": [
                            {"role": "assistant", "content": [{"type": "text", "text": "ATRASADA"}]}]}}}));
                        srv.complete(sid, 200, &json!({"message_id": "m-2"}));
                        let now = now_ms();
                        srv.event(sub, &json!({"event": "delta.text_append", "payload": {"text": "nova"}, "ts_ms": now, "seq": 11}));
                        srv.event(sub, &json!({"event": "delta.message_done", "ts_ms": now, "seq": 12, "payload": {"transcript": {"messages": [
                            {"role": "assistant", "content": [{"type": "text", "text": "nova resposta"}]}]}}}));
                    }
                    _ => {}
                }
            }
        });
        let mut conn = fake::connect(port);
        let mut shown = String::new();
        let reply = converse(
            &mut conn,
            &Turn {
                message: "resultado da ferramenta",
                session_id: "side-3",
                node_id: "n",
                timezone: "UTC",
            },
            &Cancel::default(),
            &fast(),
            &mut |t| shown.push_str(t),
        )
        .unwrap();
        assert_eq!(reply.text, "nova resposta");
        assert_eq!(shown, "nova resposta");
        assert_eq!(reply.message_id.as_deref(), Some("m-2"));
        conn.close();
        h.join().unwrap();
    }

    #[test]
    fn a_quiet_stream_falls_back_to_history_until_the_text_is_stable() {
        let (port, h) = fake::spawn(|srv| {
            let mut send = 0;
            let mut polls = 0;
            while let Some((sid, r)) = srv.next_request() {
                match r.path.as_str() {
                    "/chat/subscribe" => srv.open_stream(sid),
                    "/chat/stream" => {
                        send = sid;
                        srv.complete(sid, 200, &json!({"message_id": "m-1"}));
                    }
                    p if p.starts_with("/chat/history") => {
                        assert!(p.contains("session_id=side-2"));
                        polls += 1;
                        let text = if polls == 1 {
                            "Parcial"
                        } else {
                            "Parcial e completo"
                        };
                        srv.complete(
                            sid,
                            200,
                            &json!({"ok": true, "result": {"chat_events": [
                            {"event_name": "message.user", "message_id": "m-1"},
                            {"event_name": "message.assistant", "display_text": text}]}}),
                        );
                    }
                    _ => {}
                }
                let _ = send;
            }
        });
        let mut conn = fake::connect(port);
        let mut shown = String::new();
        let reply = converse(
            &mut conn,
            &Turn {
                message: "primeira",
                session_id: "side-2",
                node_id: "n",
                timezone: "UTC",
            },
            &Cancel::default(),
            &fast(),
            &mut |t| shown.push_str(t),
        )
        .unwrap();
        assert!(reply.via_history);
        assert_eq!(reply.text, "Parcial e completo");
        assert_eq!(shown, "Parcial e completo");
        conn.close();
        h.join().unwrap();
    }

    #[test]
    fn a_refused_send_and_a_cancel_end_the_wait() {
        let (port, h) = fake::spawn(|srv| {
            while let Some((sid, r)) = srv.next_request() {
                match r.path.as_str() {
                    "/chat/subscribe" => srv.open_stream(sid),
                    "/chat/stream" => {
                        srv.complete(sid, 429, &json!({"error": "Too many requests"}))
                    }
                    _ => {}
                }
            }
        });
        let mut conn = fake::connect(port);
        let err = converse(
            &mut conn,
            &Turn {
                message: "x",
                session_id: "s",
                node_id: "n",
                timezone: "UTC",
            },
            &Cancel::default(),
            &fast(),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, ProviderError::RateLimited { .. }), "{err}");
        conn.close();
        h.join().unwrap();

        let (port, h) = fake::spawn(|srv| while srv.next_request().is_some() {});
        let mut conn = fake::connect(port);
        let cancel = Cancel::default();
        cancel.cancel();
        let err = converse(
            &mut conn,
            &Turn {
                message: "x",
                session_id: "s",
                node_id: "n",
                timezone: "UTC",
            },
            &cancel,
            &fast(),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, ProviderError::Cancelled));
        conn.close();
        h.join().unwrap();
    }
}
