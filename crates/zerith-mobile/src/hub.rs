//! Turn hub: sessions' active turns, their event buffers, approvals,
//! questions, steering, cancellation, SSE fan-out and the outbox the gateway
//! connector drains.
//!
//! One `MobileHub` lives per `zerith mobile serve`. A turn runs on its own
//! thread; everything the HTTP handlers need to reach it (cancel token,
//! approval/question/inbox senders) is stored in its [`TurnRecord`] before the
//! thread starts, so a request arriving right after the `202` never races the
//! channel setup.

use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use zerith_core::Paths;
use zerith_providers::Cancel;
use zerith_runtime::{
    approval_channel, inbox_channel, question_channel, Approval, ApprovalGate, ApprovalSender,
    InboxReceiver, InboxSender, QuestionGate, QuestionSender,
};
use zerith_security::{Mode, Policy};
use zerith_sessions::{ActiveTurnLease, Session, SessionSource, Store};

use crate::config::MobileConfig;
use crate::engine::{
    resolve_mode, validate_reasoning_effort, ExecOutcome, TurnExecutor, TurnIo, TurnJob,
};
use crate::gateway::ConnectorStatus;
use crate::types::{is_terminal_kind, ApiError, DoneReport, Event, TurnState};
use crate::util::{auto_title, new_turn_id, now_ms};

/// How many finished turns stay in memory for `GET /v1/turns/:id`, SSE replay
/// and late approval answers. Oldest terminal turns are evicted first; a
/// running turn is never evicted.
pub const MAX_TRACKED_TURNS: usize = 256;
/// How many events the gateway outbox holds while the gateway is unreachable.
/// When full, the oldest non-critical event is dropped; terminal, approval,
/// question and notice events are never the first to go.
pub const MAX_OUTBOX_EVENTS: usize = 10_000;
/// How many events a single turn's replay buffer keeps. The terminal event is
/// always kept; if a huge turn overflows, the oldest non-terminal events are
/// dropped (the final `done.text` still carries the whole answer).
pub const MAX_TURN_EVENTS: usize = 20_000;

/// A hook notified when a person answers an approval/question, steers or
/// cancels a turn. Production uses none; tests use it to observe exactly what
/// the handlers delivered to the turn without changing the runtime channels.
pub trait TurnObserver: Send + Sync {
    fn approval(&self, _turn_id: &str, _approval_id: u64, _decision: &str) {}
    fn question(&self, _turn_id: &str, _question_id: u64, _answers: &[String]) {}
    fn steer(&self, _turn_id: &str, _text: &str) {}
    fn cancel(&self, _turn_id: &str) {}
}

/// One event waiting to be published to the gateway, in local `seq` order.
#[derive(Debug, Clone)]
pub struct PublishedEvent {
    pub turn_id: String,
    pub event: Event,
    pub at_ms: i64,
}

fn is_critical_kind(kind: &str) -> bool {
    is_terminal_kind(kind) || matches!(kind, "approval" | "question" | "notice")
}

/// Bounded in-memory queue between the turn threads and the gateway event
/// publisher. Ordering is global FIFO, which preserves per-turn `seq` order.
#[derive(Default)]
pub struct EventOutbox {
    inner: Mutex<OutboxInner>,
    cv: Condvar,
}

#[derive(Default)]
struct OutboxInner {
    queue: VecDeque<PublishedEvent>,
    closed: bool,
}

impl EventOutbox {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, ev: PublishedEvent) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.closed {
            return;
        }
        if g.queue.len() >= MAX_OUTBOX_EVENTS {
            if let Some(pos) = g
                .queue
                .iter()
                .position(|e| !is_critical_kind(&e.event.kind))
            {
                g.queue.remove(pos);
            } else {
                g.queue.pop_front();
            }
        }
        g.queue.push_back(ev);
        drop(g);
        self.cv.notify_all();
    }

    /// Peeks the oldest pending event, waiting up to `timeout` for one to
    /// arrive. `None` on timeout or after [`EventOutbox::close`].
    pub fn front_wait(&self, timeout: Duration) -> Option<PublishedEvent> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.closed {
            return None;
        }
        let (g, _) = self
            .cv
            .wait_timeout_while(g, timeout, |g| g.queue.is_empty() && !g.closed)
            .unwrap_or_else(|e| e.into_inner());
        if g.closed {
            return None;
        }
        g.queue.front().cloned()
    }

    /// Removes the event returned by [`EventOutbox::front_wait`].
    pub fn pop(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.queue.pop_front();
    }

    /// Peeks the oldest pending event, coalescing consecutive `delta` or
    /// `reasoning` chunks of the same `turn_id` up to `max_text_len` bytes, and
    /// returns `(event, count_merged)` so `pop_n(count)` can remove them all
    /// once delivered.
    pub fn front_wait_coalesced(
        &self,
        timeout: Duration,
        max_text_len: usize,
    ) -> Option<(PublishedEvent, usize)> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.closed {
            return None;
        }
        let (g, _) = self
            .cv
            .wait_timeout_while(g, timeout, |g| g.queue.is_empty() && !g.closed)
            .unwrap_or_else(|e| e.into_inner());
        if g.closed {
            return None;
        }
        let mut first = g.queue.front()?.clone();
        let mut merged_count = 1usize;
        if matches!(first.event.kind.as_str(), "delta" | "reasoning") {
            if let Some(base_text) = first.event.data.get("text").and_then(Value::as_str) {
                let mut combined = base_text.to_string();
                for next in g.queue.iter().skip(1) {
                    if next.turn_id != first.turn_id || next.event.kind != first.event.kind {
                        break;
                    }
                    let Some(next_text) = next.event.data.get("text").and_then(Value::as_str)
                    else {
                        break;
                    };
                    if combined.len() + next_text.len() > max_text_len {
                        break;
                    }
                    combined.push_str(next_text);
                    merged_count += 1;
                }
                if merged_count > 1 {
                    if let Some(obj) = first.event.data.as_object_mut() {
                        obj.insert("text".into(), Value::String(combined));
                    }
                }
            }
        }
        Some((first, merged_count))
    }

    /// Peeks a batch of pending events in order without removing them.
    /// Consecutive `delta`/`reasoning` chunks of the same turn are coalesced up
    /// to `max_delta_len` bytes. Returns `(items, total_raw_events)` where each
    /// item is `(published_event, raw_count_to_pop_when_delivered)`.
    pub fn front_batch(
        &self,
        timeout: Duration,
        max_events: usize,
        max_bytes: usize,
        max_delta_len: usize,
    ) -> Option<(Vec<(PublishedEvent, usize)>, usize)> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.closed {
            return None;
        }
        let (g, _) = self
            .cv
            .wait_timeout_while(g, timeout, |g| g.queue.is_empty() && !g.closed)
            .unwrap_or_else(|e| e.into_inner());
        if g.closed || g.queue.is_empty() {
            return None;
        }
        let max_events = max_events.max(1);
        let mut items: Vec<(PublishedEvent, usize)> = Vec::new();
        let mut total_raw = 0usize;
        let mut total_bytes = 0usize;
        let mut idx = 0usize;
        let queue = &g.queue;
        while idx < queue.len() && total_raw < max_events && total_bytes < max_bytes {
            let first = queue[idx].clone();
            let mut merged_count = 1usize;
            let mut ev = first;
            let mut est = serde_json::to_string(&ev.event.data)
                .map(|s| s.len())
                .unwrap_or(0)
                + ev.event.kind.len()
                + ev.turn_id.len()
                + 64;
            let mut next_idx = idx + 1;
            if matches!(ev.event.kind.as_str(), "delta" | "reasoning") {
                if let Some(base_text) = ev.event.data.get("text").and_then(Value::as_str) {
                    let mut combined = base_text.to_string();
                    while next_idx < queue.len() && total_raw + merged_count < max_events {
                        let next = &queue[next_idx];
                        if next.turn_id != ev.turn_id || next.event.kind != ev.event.kind {
                            break;
                        }
                        let Some(next_text) = next.event.data.get("text").and_then(Value::as_str)
                        else {
                            break;
                        };
                        if combined.len() + next_text.len() > max_delta_len {
                            break;
                        }
                        let next_est =
                            next_text.len() + next.event.kind.len() + next.turn_id.len() + 64;
                        if !items.is_empty() && total_bytes + est + next_est > max_bytes {
                            break;
                        }
                        combined.push_str(next_text);
                        merged_count += 1;
                        est = est.saturating_add(next_est);
                        next_idx += 1;
                    }
                    if merged_count > 1 {
                        if let Some(obj) = ev.event.data.as_object_mut() {
                            obj.insert("text".into(), Value::String(combined));
                        }
                    }
                }
            }
            if !items.is_empty() && total_bytes + est > max_bytes {
                break;
            }
            total_raw += merged_count;
            total_bytes += est;
            items.push((ev, merged_count));
            idx = next_idx;
        }
        if items.is_empty() {
            return None;
        }
        Some((items, total_raw))
    }

    /// Removes `count` events from the front of the outbox.
    pub fn pop_n(&self, count: usize) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..count {
            if g.queue.pop_front().is_none() {
                break;
            }
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.queue.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Wakes every waiter; no further events are accepted.
    pub fn close(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.closed = true;
        drop(g);
        self.cv.notify_all();
    }
}

/// Gates owned by the turn thread (the HTTP side keeps only the senders).
pub struct TurnGates {
    pub approvals: ApprovalGate,
    pub questions: QuestionGate,
    pub inbox: Option<InboxReceiver>,
}

struct TurnInner {
    state: TurnState,
    ended_at: Option<i64>,
    report: Option<DoneReport>,
    error: Option<String>,
    events: Vec<Event>,
}

/// One turn: its buffer, lifecycle and control channels.
pub struct TurnRecord {
    pub turn_id: String,
    pub session_id: String,
    pub started_at: i64,
    cancel: Cancel,
    approval_tx: ApprovalSender,
    question_tx: QuestionSender,
    inbox_tx: InboxSender,
    inner: Mutex<TurnInner>,
    cv: Condvar,
    outbox: Option<Arc<EventOutbox>>,
}

/// Result of waiting for new events of a turn stream.
#[derive(Debug)]
pub enum SseStep {
    Events(Vec<Event>),
    Heartbeat,
    /// No more events will come (terminal state already fully replayed).
    Ended,
}

impl TurnRecord {
    #[allow(clippy::too_many_arguments)]
    fn new(
        turn_id: String,
        session_id: String,
        started_at: i64,
        cancel: Cancel,
        approval_tx: ApprovalSender,
        question_tx: QuestionSender,
        inbox_tx: InboxSender,
        outbox: Option<Arc<EventOutbox>>,
    ) -> Self {
        Self {
            turn_id,
            session_id,
            started_at,
            cancel,
            approval_tx,
            question_tx,
            inbox_tx,
            inner: Mutex::new(TurnInner {
                state: TurnState::Running,
                ended_at: None,
                report: None,
                error: None,
                events: Vec::new(),
            }),
            cv: Condvar::new(),
            outbox,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TurnInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn state(&self) -> TurnState {
        self.lock().state
    }

    fn push_outbox(&self, ev: &Event) {
        if let Some(outbox) = &self.outbox {
            outbox.push(PublishedEvent {
                turn_id: self.turn_id.clone(),
                event: ev.clone(),
                at_ms: now_ms(),
            });
        }
    }

    /// Appends a non-terminal event: assigns the next local `seq`, stores it in
    /// the replay buffer, wakes SSE readers and queues it for the gateway.
    /// Returns the stored event, or `None` when the turn already ended (or the
    /// kind is terminal: only [`TurnRecord::finish`] may publish those).
    pub fn publish(&self, kind: &str, data: Value) -> Option<Event> {
        if is_terminal_kind(kind) {
            return None;
        }
        let ev = {
            let mut g = self.lock();
            if g.state != TurnState::Running {
                return None;
            }
            let seq = g.events.last().map_or(0, |e| e.seq) + 1;
            let ev = Event {
                seq,
                kind: kind.to_string(),
                data,
            };
            if g.events.len() >= MAX_TURN_EVENTS {
                // Drop the oldest non-terminal event to make room.
                if let Some(pos) = g.events.iter().position(|e| !is_terminal_kind(&e.kind)) {
                    g.events.remove(pos);
                }
            }
            g.events.push(ev.clone());
            ev
        };
        self.cv.notify_all();
        self.push_outbox(&ev);
        Some(ev)
    }

    /// Publishes the one terminal event and moves the turn to its final state,
    /// atomically under the buffer lock. Returns `false` if the turn had
    /// already finished (a second terminal is never published).
    #[allow(clippy::too_many_arguments)]
    pub fn finish(
        &self,
        kind: &str,
        data: Value,
        state: TurnState,
        report: Option<DoneReport>,
        error: Option<String>,
    ) -> bool {
        let ev = {
            let mut g = self.lock();
            if g.state != TurnState::Running || !is_terminal_kind(kind) {
                return false;
            }
            let seq = g.events.last().map_or(0, |e| e.seq) + 1;
            let ev = Event {
                seq,
                kind: kind.to_string(),
                data,
            };
            g.events.push(ev.clone());
            g.state = state;
            g.ended_at = Some(now_ms());
            g.report = report;
            g.error = error;
            ev
        };
        self.cv.notify_all();
        self.push_outbox(&ev);
        true
    }

    /// Waits up to `timeout` for events with `seq > after`.
    pub fn next_events(&self, after: u64, timeout: Duration) -> SseStep {
        let g = self.lock();
        let collect = |g: &TurnInner| -> Vec<Event> {
            g.events.iter().filter(|e| e.seq > after).cloned().collect()
        };
        let batch = collect(&g);
        if !batch.is_empty() {
            return SseStep::Events(batch);
        }
        if g.state.is_terminal() {
            return SseStep::Ended;
        }
        let (g, _) = self
            .cv
            .wait_timeout(g, timeout)
            .unwrap_or_else(|e| e.into_inner());
        let batch = collect(&g);
        if !batch.is_empty() {
            SseStep::Events(batch)
        } else if g.state.is_terminal() {
            SseStep::Ended
        } else {
            SseStep::Heartbeat
        }
    }

    fn view(&self) -> Value {
        let g = self.lock();
        let report = g
            .report
            .as_ref()
            .and_then(|r| serde_json::to_value(r).ok())
            .unwrap_or(Value::Null);
        json!({
            "turnId": self.turn_id,
            "sessionId": self.session_id,
            "state": g.state.as_str(),
            "startedAt": self.started_at,
            "endedAt": g.ended_at,
            "report": report,
            "error": g.error,
        })
    }
}

/// Input of `POST /v1/sessions/:id/turns`, raw from the JSON body.
#[derive(Debug, Clone, Default)]
pub struct StartTurnInput {
    pub text: String,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub reasoning_effort: Option<String>,
    /// Set by the app: the same id in the same session is the same turn.
    pub client_request_id: Option<String>,
}

/// The `202` body of a started turn.
fn started_body(turn_id: &str, session_id: &str, request_id: Option<&str>) -> Value {
    let mut body = json!({
        "turnId": turn_id,
        "sessionId": session_id,
        "userMessageId": Value::Null,
    });
    if let Some(id) = request_id {
        body["clientRequestId"] = json!(id);
    }
    body
}

struct TurnsMap {
    by_id: HashMap<String, Arc<TurnRecord>>,
    active: HashMap<String, String>,
    order: VecDeque<String>,
    /// `(session, clientRequestId)` to the turn it started.
    requests: HashMap<(String, String), String>,
}

/// The shared backend state: paths, config, executor and every live turn.
#[derive(Clone)]
pub struct MobileHub {
    pub paths: Paths,
    pub config: MobileConfig,
    pub default_workspace: PathBuf,
    pub executor: Arc<dyn TurnExecutor>,
    pub outbox: Option<Arc<EventOutbox>>,
    pub connector: Arc<ConnectorStatus>,
    turns: Arc<Mutex<TurnsMap>>,
    observer: Option<Arc<dyn TurnObserver>>,
    started_at_ms: i64,
    /// Number of turns started since boot (diagnostics/tests).
    started_turns: Arc<AtomicUsize>,
}

impl MobileHub {
    /// Builds the hub state. No socket is opened and no thread is started
    /// here: [`crate::server::MobileServer`] does that.
    pub fn new(paths: Paths, config: MobileConfig, executor: Arc<dyn TurnExecutor>) -> Self {
        let default_workspace =
            crate::config::default_workspace(config.workspace.as_deref(), &paths.db());
        let outbox = if config.connector_configured() {
            Some(Arc::new(EventOutbox::new()))
        } else {
            None
        };
        let connector = Arc::new(ConnectorStatus::new(&config));
        Self {
            paths,
            config,
            default_workspace,
            executor,
            outbox,
            connector,
            turns: Arc::new(Mutex::new(TurnsMap {
                by_id: HashMap::new(),
                active: HashMap::new(),
                order: VecDeque::new(),
                requests: HashMap::new(),
            })),
            observer: None,
            started_at_ms: now_ms(),
            started_turns: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Test seam: observe approval/question/steer/cancel deliveries.
    pub fn with_observer(mut self, observer: Arc<dyn TurnObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    pub fn started_at_ms(&self) -> i64 {
        self.started_at_ms
    }

    pub fn started_turns(&self) -> usize {
        self.started_turns.load(Ordering::SeqCst)
    }

    /// The session row, hiding internal subagent sessions from the app.
    fn app_session(store: &Store, session_id: &str) -> Result<Option<Session>, ApiError> {
        let session = store
            .session(session_id)
            .map_err(|e| internal_error("não foi possível ler a sessão", &e))?;
        Ok(session.filter(|s| s.source != SessionSource::Subagent))
    }

    /// `POST /v1/sessions/:id/turns`: validates, registers the turn and spawns
    /// its thread. Returns the `202` body. The HTTP layer does not wait for the
    /// model.
    pub fn start_turn(&self, session_id: &str, input: StartTurnInput) -> Result<Value, ApiError> {
        let text = input.text.trim().to_string();
        if text.is_empty() {
            return Err(ApiError::bad_request(
                "text é obrigatório e não pode ser vazio.",
            ));
        }
        if text.chars().count() > 100_000 {
            return Err(ApiError::bad_request(
                "text excede o limite de 100 000 caracteres.",
            ));
        }
        let request_id = input.client_request_id.filter(|id| !id.is_empty());
        if request_id.as_ref().is_some_and(|id| id.len() > 128) {
            return Err(ApiError::bad_request("clientRequestId longo demais."));
        }
        let reasoning_effort = validate_reasoning_effort(input.reasoning_effort.as_deref())
            .map_err(ApiError::bad_request)?;

        let loaded = zerith_core::Settings::load(&self.paths, Some(&self.default_workspace));
        let settings = loaded.settings;
        let configured_mode = Policy::from_settings(&settings, &self.default_workspace)
            .map(|p| p.mode())
            .unwrap_or(Mode::Default);
        let mode =
            resolve_mode(input.mode.as_deref(), configured_mode).map_err(ApiError::bad_request)?;
        let model = match input
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            Some(m) => m.to_string(),
            None => crate::wire::default_model(&settings).unwrap_or_default(),
        };

        let store = Store::open(self.paths.db())
            .map_err(|e| internal_error("não foi possível abrir o banco de sessões", &e))?;
        let session = Self::app_session(&store, session_id)?
            .ok_or_else(|| ApiError::not_found("Sessão não encontrada."))?;

        // Placeholder title + no user message yet: the first message names the
        // conversation (first line, up to 60 chars).
        let title_to_apply = if crate::engine::should_auto_title(&store, session_id) {
            let title = auto_title(&text, 60);
            (!title.is_empty()).then_some(title)
        } else {
            None
        };
        let _ = &session;

        let (approval_tx, approval_gate) = approval_channel();
        let (question_tx, question_gate) = question_channel();
        let (inbox_tx, inbox_rx) = inbox_channel();
        let cancel = Cancel::default();
        let turn_id = new_turn_id();
        let started_at = now_ms();
        let record = Arc::new(TurnRecord::new(
            turn_id.clone(),
            session_id.to_string(),
            started_at,
            cancel,
            approval_tx,
            question_tx,
            inbox_tx,
            self.outbox.clone(),
        ));
        {
            let mut map = self.turns.lock().unwrap_or_else(|e| e.into_inner());
            // The app lost the answer and asked again: same turn, running or
            // already over.
            let key = request_id
                .as_ref()
                .map(|id| (session_id.to_string(), id.clone()));
            if let Some(known) = key.as_ref().and_then(|k| map.requests.get(k)) {
                if map.by_id.contains_key(known) {
                    return Ok(started_body(known, session_id, request_id.as_deref()));
                }
            }
            if let Some(active) = map.active.get(session_id) {
                return Err(ApiError::new(
                    409,
                    "turn_in_progress",
                    "Já existe um turno em andamento nesta sessão.",
                )
                .with_extra("activeTurnId", json!(active)));
            }
            // Re-check under the turns lock: a concurrent DELETE may have
            // removed the session between the lookup above and this point.
            if Self::app_session(&store, session_id)?.is_none() {
                return Err(ApiError::not_found("Sessão não encontrada."));
            }
            // Cross-device guard: the Desktop window (or another connector
            // process) may be running a turn in this same SQLite database.
            if let Some(existing) = store
                .claim_active_turn(session_id, &turn_id, "mobile")
                .map_err(|e| internal_error("não foi possível reservar o turno da sessão", &e))?
            {
                let where_ = if existing.owner == "desktop" {
                    " no PC"
                } else {
                    " em outro dispositivo"
                };
                return Err(ApiError::new(
                    409,
                    "turn_in_progress",
                    format!(
                        "Já existe um turno em andamento nesta sessão{where_}. Aguarde ele terminar para enviar outra mensagem."
                    ),
                ));
            }
            map.active.insert(session_id.to_string(), turn_id.clone());
            map.by_id.insert(turn_id.clone(), record.clone());
            map.order.push_back(turn_id.clone());
            if let Some(key) = key {
                map.requests.insert(key, turn_id.clone());
            }
        }
        // Keeps the cross-device lease alive until the turn thread exits (or
        // releases it immediately if spawning fails).
        let active_lease = ActiveTurnLease::start(self.paths.db(), session_id, &turn_id);
        self.started_turns.fetch_add(1, Ordering::SeqCst);

        if let Some(title) = title_to_apply {
            if let Err(e) = store.rename_session(session_id, &title) {
                eprintln!("zerith mobile: não foi possível renomear a sessão automaticamente: {e}");
            }
        }
        drop(store);

        let job = TurnJob {
            turn_id: turn_id.clone(),
            session_id: session_id.to_string(),
            text,
            model,
            mode,
            reasoning_effort,
            root: self.paths.root().to_path_buf(),
            default_workspace: self.default_workspace.clone(),
        };
        let hub = self.clone();
        let rec = record.clone();
        let gates = TurnGates {
            approvals: approval_gate,
            questions: question_gate,
            inbox: Some(inbox_rx),
        };
        let spawned = std::thread::Builder::new()
            .name(format!("zerith-turn-{}", &turn_id[..8.min(turn_id.len())]))
            .spawn(move || hub.run_turn(rec, job, gates, active_lease));
        if let Err(e) = spawned {
            let msg = format!("Não foi possível iniciar a thread do turno: {e}");
            record.finish(
                "failed",
                json!({"turnId": turn_id, "sessionId": session_id, "message": msg}),
                TurnState::Failed,
                None,
                Some(msg.clone()),
            );
            self.finish_cleanup(&turn_id, session_id);
            return Err(ApiError::new(500, "internal_error", msg));
        }

        Ok(started_body(&turn_id, session_id, request_id.as_deref()))
    }

    /// Body of the turn thread: run the executor, guarantee exactly one
    /// terminal event, release the session, log the outcome.
    fn run_turn(
        &self,
        rec: Arc<TurnRecord>,
        job: TurnJob,
        gates: TurnGates,
        active_lease: ActiveTurnLease,
    ) {
        let io = TurnIo {
            cancel: rec.cancel.clone(),
            approvals: gates.approvals,
            questions: gates.questions,
            inbox: gates.inbox,
        };
        let started = std::time::Instant::now();
        eprintln!(
            "zerith mobile: turno {} iniciado (sessão {}, modelo {})",
            job.turn_id,
            job.session_id,
            if job.model.is_empty() {
                "(padrão do provedor)"
            } else {
                job.model.as_str()
            }
        );
        let outcome = {
            let rec_ref = &rec;
            let mut emit = |kind: &str, data: Value| {
                rec_ref.publish(kind, data);
            };
            let executor = self.executor.clone();
            // A panicking executor must not leave a turn "running" forever:
            // catch it and turn it into a readable `failed` terminal event.
            std::panic::catch_unwind(AssertUnwindSafe(|| executor.execute(&job, &io, &mut emit)))
        };
        // Drop the gates before publishing the terminal state so a late
        // answer/steer sees a closed channel instead of a silent success.
        drop(io);
        let outcome = match outcome {
            Ok(o) => o,
            Err(payload) => {
                let msg = panic_text(payload.as_ref());
                eprintln!(
                    "zerith mobile: turno {} falhou internamente: {msg}",
                    job.turn_id
                );
                ExecOutcome::Failed(format!("Erro interno ao executar o turno: {msg}"))
            }
        };
        let (kind, data, state, report, error) = match outcome {
            ExecOutcome::Done(report) => {
                let data = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
                ("done", data, TurnState::Done, Some(report), None)
            }
            ExecOutcome::Failed(message) => {
                let message = zerith_security::redact(&message);
                let data = json!({
                    "turnId": job.turn_id,
                    "sessionId": job.session_id,
                    "message": message,
                });
                ("failed", data, TurnState::Failed, None, Some(message))
            }
            ExecOutcome::Cancelled => (
                "cancelled",
                json!({"turnId": job.turn_id, "sessionId": job.session_id}),
                TurnState::Cancelled,
                None,
                None,
            ),
        };
        // Free the cross-device lease before publishing the terminal event so
        // a device that immediately reacts to `done` never sees a stale
        // "running" flag for this turn.
        drop(active_lease);
        let published = rec.finish(kind, data, state, report, error.clone());
        if !published {
            eprintln!(
                "zerith mobile: turno {} já havia terminado; terminal duplicado ignorado",
                job.turn_id
            );
        }
        self.finish_cleanup(&job.turn_id, &job.session_id);
        let secs = started.elapsed().as_secs_f32();
        match state {
            TurnState::Done => eprintln!(
                "zerith mobile: turno {} concluído em {:.1}s (sessão {})",
                job.turn_id, secs, job.session_id
            ),
            TurnState::Cancelled => eprintln!(
                "zerith mobile: turno {} cancelado em {:.1}s (sessão {})",
                job.turn_id, secs, job.session_id
            ),
            TurnState::Failed => eprintln!(
                "zerith mobile: turno {} falhou em {:.1}s (sessão {}): {}",
                job.turn_id,
                secs,
                job.session_id,
                error.as_deref().unwrap_or("erro desconhecido")
            ),
            TurnState::Running => {}
        }
    }

    /// Releases the session and evicts the oldest terminal turns over the cap.
    fn finish_cleanup(&self, turn_id: &str, session_id: &str) {
        let mut map = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        if map.active.get(session_id).map(String::as_str) == Some(turn_id) {
            map.active.remove(session_id);
        }
        while map.by_id.len() > MAX_TRACKED_TURNS {
            let victim = map
                .order
                .iter()
                .find(|id| map.by_id.get(*id).is_some_and(|r| r.state().is_terminal()))
                .cloned();
            let Some(victim) = victim else { break };
            map.order.retain(|id| id != &victim);
            map.by_id.remove(&victim);
        }
        let TurnsMap {
            requests, by_id, ..
        } = &mut *map;
        requests.retain(|_, turn| by_id.contains_key(turn));
    }

    /// A turn by id (running or retained terminal).
    pub fn find_turn(&self, turn_id: &str) -> Option<Arc<TurnRecord>> {
        let map = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        map.by_id.get(turn_id).cloned()
    }

    pub fn has_turn(&self, turn_id: &str) -> bool {
        self.find_turn(turn_id).is_some()
    }

    /// `GET /v1/turns/:turnId`.
    pub fn turn_view(&self, turn_id: &str) -> Option<Value> {
        self.find_turn(turn_id).map(|r| r.view())
    }

    /// Whether any process/device is running a turn in this session.
    pub fn is_session_running(&self, session_id: &str) -> bool {
        if self.is_session_running_local(session_id) {
            return true;
        }
        Store::open(self.paths.db())
            .ok()
            .and_then(|st| st.active_turn(session_id).ok().flatten())
            .is_some()
    }

    /// Only the turns owned by this connector process (no SQLite open).
    pub fn is_session_running_local(&self, session_id: &str) -> bool {
        let map = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        map.active.contains_key(session_id)
    }

    /// Session ids with a turn running in this connector process.
    pub fn local_running_session_ids(&self) -> HashSet<String> {
        let map = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        map.active.keys().cloned().collect()
    }

    pub fn active_turn_for_session(&self, session_id: &str) -> Option<String> {
        let map = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        map.active.get(session_id).cloned()
    }

    /// `DELETE /v1/sessions/:id`: removes the session and its messages. A
    /// running turn answers `409 turn_in_progress` (with `activeTurnId`); the
    /// check and the delete happen under the same turns lock that `start_turn`
    /// takes, so a turn cannot slip in between.
    pub fn delete_session(&self, session_id: &str) -> Result<(), ApiError> {
        let store = Store::open(self.paths.db())
            .map_err(|e| internal_error("não foi possível abrir o banco de sessões", &e))?;
        Self::app_session(&store, session_id)?
            .ok_or_else(|| ApiError::not_found("Sessão não encontrada."))?;
        let mut map = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = map.active.get(session_id) {
            return Err(ApiError::new(
                409,
                "turn_in_progress",
                "Não é possível remover uma sessão com um turno em andamento.",
            )
            .with_extra("activeTurnId", json!(active)));
        }
        if let Ok(Some(active)) = store.active_turn(session_id) {
            let where_ = if active.owner == "desktop" {
                " no PC"
            } else {
                " em outro dispositivo"
            };
            return Err(ApiError::new(
                409,
                "turn_in_progress",
                format!("Não é possível remover uma sessão com um turno em andamento{where_}."),
            ));
        }
        store.delete_session(session_id).map_err(|e| match e {
            zerith_sessions::store::StoreError::NotFound(_) => {
                ApiError::not_found("Sessão não encontrada.")
            }
            other => internal_error("não foi possível remover a sessão", &other),
        })?;
        // Terminal turn records of a removed session are no longer reachable.
        let gone: Vec<String> = map
            .by_id
            .iter()
            .filter(|(_, r)| r.session_id == session_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            map.by_id.remove(&id);
        }
        let TurnsMap { order, by_id, .. } = &mut *map;
        order.retain(|id| by_id.contains_key(id));
        Ok(())
    }

    /// `POST /v1/turns/:turnId/cancel`. Idempotent: signalling a running turn
    /// returns `ok: true`; a turn that already ended returns `ok: false` with
    /// its terminal state. `state` is the state when the answer is built: the
    /// turn publishes `cancelled` (or `done` if it finished first) on its
    /// stream.
    pub fn cancel_turn(&self, turn_id: &str) -> Result<Value, ApiError> {
        let rec = self
            .find_turn(turn_id)
            .ok_or_else(|| ApiError::not_found("Turno não encontrado."))?;
        let before = rec.state();
        if before == TurnState::Running {
            rec.cancel.cancel();
            if let Some(obs) = &self.observer {
                obs.cancel(&rec.turn_id);
            }
        }
        let after = rec.state();
        Ok(json!({"ok": before == TurnState::Running, "state": after.as_str()}))
    }

    /// `POST /v1/turns/:turnId/approvals`.
    pub fn answer_approval(
        &self,
        turn_id: &str,
        approval_id: u64,
        decision: &str,
    ) -> Result<Value, ApiError> {
        let rec = self
            .find_turn(turn_id)
            .ok_or_else(|| ApiError::not_found("Turno não encontrado."))?;
        let approval = match decision {
            "allow" => Approval::AllowOnce,
            "allow_session" => Approval::AllowSession,
            "allow_project" => Approval::AllowProject,
            "deny" => Approval::Deny,
            other => {
                return Err(ApiError::bad_request(format!(
                    "decision inválida {other:?}; use allow, allow_session, allow_project ou deny"
                )))
            }
        };
        let ok = rec.state() == TurnState::Running && rec.approval_tx.answer(approval_id, approval);
        if ok {
            if let Some(obs) = &self.observer {
                obs.approval(&rec.turn_id, approval_id, decision);
            }
        }
        Ok(json!({"ok": ok}))
    }

    /// `POST /v1/turns/:turnId/questions`.
    pub fn answer_question(
        &self,
        turn_id: &str,
        question_id: u64,
        answers: Vec<String>,
    ) -> Result<Value, ApiError> {
        let rec = self
            .find_turn(turn_id)
            .ok_or_else(|| ApiError::not_found("Turno não encontrado."))?;
        let ok = rec.state() == TurnState::Running
            && rec.question_tx.answer(question_id, answers.clone());
        if ok {
            if let Some(obs) = &self.observer {
                obs.question(&rec.turn_id, question_id, &answers);
            }
        }
        Ok(json!({"ok": ok}))
    }

    /// `POST /v1/turns/:turnId/steer`: folds a message into the running turn
    /// through the runtime's `InboxSender`. `ok: false` when the turn no longer
    /// accepts messages.
    pub fn steer_turn(&self, turn_id: &str, text: &str) -> Result<Value, ApiError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(ApiError::bad_request(
                "text é obrigatório e não pode ser vazio.",
            ));
        }
        if text.chars().count() > 100_000 {
            return Err(ApiError::bad_request(
                "text excede o limite de 100 000 caracteres.",
            ));
        }
        let rec = self
            .find_turn(turn_id)
            .ok_or_else(|| ApiError::not_found("Turno não encontrado."))?;
        let ok = rec.state() == TurnState::Running && rec.inbox_tx.send(text);
        if ok {
            if let Some(obs) = &self.observer {
                obs.steer(&rec.turn_id, text);
            }
        }
        Ok(json!({"ok": ok}))
    }

    /// Waits for the next SSE step of a turn (used by the local SSE endpoint).
    /// `None` when the turn is unknown/evicted.
    pub fn next_sse(&self, turn_id: &str, after: u64, timeout: Duration) -> Option<SseStep> {
        let rec = self.find_turn(turn_id)?;
        Some(rec.next_events(after, timeout))
    }

    /// `POST /v1/pairing` (local only): asks the gateway for a pairing code
    /// and wraps it with the deep link.
    pub fn list_paired_devices(&self) -> Result<Value, ApiError> {
        if !self.config.connector_configured() {
            return Ok(json!({ "devices": [], "supported": false }));
        }
        crate::gateway::list_devices(&self.config).map_err(ApiError::gateway_unavailable)
    }

    pub fn create_pairing(&self) -> Result<Value, ApiError> {
        if !self.config.connector_configured() {
            return Err(ApiError::gateway_unavailable(
                "Conector de gateway não configurado. Inicie `zerith mobile serve` com --gateway e --token (ou mobile.toml).",
            ));
        }
        match crate::gateway::request_pairing(&self.config) {
            Ok(p) => {
                let deep_link = crate::util::pairing_deep_link(&p.gateway_url, &p.code);
                Ok(json!({
                    "code": p.code,
                    "expiresAt": p.expires_at,
                    "expiresIn": p.expires_in,
                    "gatewayUrl": p.gateway_url,
                    "deepLink": deep_link,
                }))
            }
            Err(e) => Err(ApiError::gateway_unavailable(format!(
                "Não foi possível gerar o código de pareamento no gateway: {e}"
            ))),
        }
    }

    /// Local-only diagnostics for `zerith mobile status`: health of the
    /// connector and of the event outbox. Never includes the agent token.
    pub fn connector_view(&self) -> Value {
        let s = self.connector.snapshot();
        json!({
            "configured": s.configured,
            "online": s.online,
            "gateway": s.gateway,
            "agentName": s.agent_name,
            "lastOkAt": s.last_ok_at,
            "lastError": s.last_error,
            "lastEventAt": s.last_event_at,
            "eventsSent": s.events_sent,
            "reconnects": s.reconnects,
            "pendingEvents": self.outbox.as_ref().map_or(0, |o| o.len()),
            "time": now_ms(),
        })
    }
}

fn internal_error(context: &str, e: &dyn std::fmt::Display) -> ApiError {
    ApiError::new(500, "internal_error", format!("{context}: {e}"))
}

fn panic_text(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "pânico desconhecido".to_string()
    }
}

/// `Get /v1/turns/:turnId/events` replay rules, kept pure so they can be
/// unit-tested: `?after=` wins over `Last-Event-ID`, absent means 0.
pub fn replay_after(query_after: Option<&str>, last_event_id: Option<&str>) -> Result<u64, String> {
    // `?after=` empty (or absent) falls back to `Last-Event-ID`; both absent = 0.
    let query = query_after.map(str::trim).filter(|s| !s.is_empty());
    let header = last_event_id.map(str::trim).filter(|s| !s.is_empty());
    match query.or(header) {
        None => Ok(0),
        Some(v) => v
            .parse::<u64>()
            .map_err(|_| format!("after inválido: {v:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_after_prefers_the_query_and_defaults_to_zero() {
        assert_eq!(replay_after(None, None), Ok(0));
        assert_eq!(replay_after(Some(""), Some("4")), Ok(4));
        assert_eq!(replay_after(Some("3"), Some("4")), Ok(3));
        assert_eq!(replay_after(None, Some("12")), Ok(12));
        assert!(replay_after(Some("abc"), None).is_err());
        assert!(replay_after(None, Some("-1")).is_err());
    }

    #[test]
    fn outbox_is_fifo_and_drops_oldest_noncritical_when_full() {
        let outbox = EventOutbox::new();
        for i in 0..5u64 {
            outbox.push(PublishedEvent {
                turn_id: "t".into(),
                event: Event {
                    seq: i + 1,
                    kind: "delta".into(),
                    data: json!({"text": i.to_string()}),
                },
                at_ms: 0,
            });
        }
        assert_eq!(outbox.len(), 5);
        let first = outbox.front_wait(Duration::from_millis(1)).unwrap();
        assert_eq!(first.event.seq, 1);
        outbox.pop();
        assert_eq!(
            outbox
                .front_wait(Duration::from_millis(1))
                .unwrap()
                .event
                .seq,
            2
        );
        outbox.close();
        assert!(outbox.front_wait(Duration::from_millis(1)).is_none());
    }

    #[test]
    fn a_record_publishes_one_terminal_and_stops_accepting_events() {
        let (atx, _ag) = approval_channel();
        let (qtx, _qg) = question_channel();
        let (itx, _ir) = inbox_channel();
        let rec = TurnRecord::new(
            "t1".into(),
            "s1".into(),
            10,
            Cancel::default(),
            atx,
            qtx,
            itx,
            None,
        );
        let a = rec.publish("delta", json!({"text": "oi"})).unwrap();
        assert_eq!(a.seq, 1);
        // Executors cannot inject a terminal through publish.
        assert!(rec.publish("done", json!({})).is_none());
        let b = rec.publish("reasoning", json!({"text": "hm"})).unwrap();
        assert_eq!(b.seq, 2);
        assert!(rec.finish(
            "cancelled",
            json!({"turnId": "t1", "sessionId": "s1"}),
            TurnState::Cancelled,
            None,
            None
        ));
        assert!(!rec.finish("done", json!({}), TurnState::Done, None, None));
        assert!(rec.publish("delta", json!({"text": "tarde"})).is_none());
        assert_eq!(rec.state(), TurnState::Cancelled);
        let view = rec.view();
        assert_eq!(view["state"], "cancelled");
        assert!(view["endedAt"].is_number());
        assert!(view["report"].is_null());
        // Buffer: delta, reasoning, cancelled — exactly one terminal.
        let mut seen = Vec::new();
        let mut after = 0;
        loop {
            match rec.next_events(after, Duration::from_millis(5)) {
                SseStep::Events(batch) => {
                    for e in &batch {
                        assert!(e.seq > after);
                        after = e.seq;
                        seen.push(e.kind.clone());
                    }
                }
                SseStep::Heartbeat => panic!("terminal turn should not heartbeat"),
                SseStep::Ended => break,
            }
        }
        assert_eq!(seen, vec!["delta", "reasoning", "cancelled"]);
        assert_eq!(after, 3);
        // after beyond the last seq of a finished turn: ended immediately.
        assert!(matches!(
            rec.next_events(99, Duration::from_millis(1)),
            SseStep::Ended
        ));
    }

    #[test]
    fn a_running_record_waits_then_replays_after_a_cursor() {
        let (atx, _ag) = approval_channel();
        let (qtx, _qg) = question_channel();
        let (itx, _ir) = inbox_channel();
        let rec = Arc::new(TurnRecord::new(
            "t2".into(),
            "s2".into(),
            10,
            Cancel::default(),
            atx,
            qtx,
            itx,
            None,
        ));
        assert!(matches!(
            rec.next_events(0, Duration::from_millis(5)),
            SseStep::Heartbeat
        ));
        let writer = rec.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            writer.publish("delta", json!({"text": "a"}));
            writer.publish("delta", json!({"text": "b"}));
            writer.finish(
                "done",
                json!({"turnId": "t2", "sessionId": "s2"}),
                TurnState::Done,
                None,
                None,
            );
        });
        // Replay from after=1 should skip seq 1 and deliver 2 and 3.
        let mut got = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut after = 1;
        while std::time::Instant::now() < deadline {
            match rec.next_events(after, Duration::from_millis(50)) {
                SseStep::Events(batch) => {
                    for e in batch {
                        assert_eq!(e.seq, after + 1);
                        after = e.seq;
                        got.push(e.kind.clone());
                    }
                }
                SseStep::Heartbeat => continue,
                SseStep::Ended => break,
            }
        }
        t.join().unwrap();
        assert_eq!(got, vec!["delta", "done"]);
    }

    #[test]
    fn event_outbox_coalesces_consecutive_deltas_for_same_turn() {
        let outbox = EventOutbox::new();
        let mk = |turn_id: &str, seq: u64, kind: &str, data: Value| PublishedEvent {
            turn_id: turn_id.to_string(),
            event: Event {
                seq,
                kind: kind.to_string(),
                data,
            },
            at_ms: 0,
        };
        outbox.push(mk("t1", 1, "delta", json!({"text": "Ol"})));
        outbox.push(mk("t1", 2, "delta", json!({"text": "á "})));
        outbox.push(mk("t1", 3, "delta", json!({"text": "mundo"})));
        // Different turn does not merge.
        outbox.push(mk("t2", 1, "delta", json!({"text": "x"})));
        // Non-delta separates subsequent deltas.
        outbox.push(mk("t2", 2, "tool_call", json!({"name": "read_file"})));
        outbox.push(mk("t2", 3, "delta", json!({"text": "y"})));

        assert_eq!(outbox.len(), 6);
        let (first, n1) = outbox
            .front_wait_coalesced(Duration::from_millis(1), 4096)
            .unwrap();
        assert_eq!(first.turn_id, "t1");
        assert_eq!(n1, 3);
        assert_eq!(first.event.data["text"], "Olá mundo");
        outbox.pop_n(n1);

        let (second, n2) = outbox
            .front_wait_coalesced(Duration::from_millis(1), 4096)
            .unwrap();
        assert_eq!(second.turn_id, "t2");
        assert_eq!(n2, 1);
        assert_eq!(second.event.data["text"], "x");
    }
}
