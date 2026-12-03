//! The tool loop: request → stream → tool calls → pipeline → persist →
//! request again, until the model answers without calling a tool, the user
//! cancels, or `max_steps` runs out.
//!
//! Durable records are written once each: one assistant row per step (with
//! its tool calls as JSON), one tool row per result. Deltas are never written.
//! Alongside the rows, every turn writes an audit trail to the `events` table
//! (see [`crate::events`]); a turn with no `turn/end` is a crash.
//!
//! The pieces live in their own files: [`crate::pipeline`] (what happens to
//! one tool call), [`crate::compact`] (keeping the history inside the context
//! window) and [`crate::spill`] (outputs too big for the model).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zerith_core::hooks::{run_hooks, HookEvent, HookOutcome, HookPayload};
use zerith_providers::{
    is_failover_error, Cancel, ChatMessage, ChatRequest, Client, Gateway, GatewayOutcome,
    ProviderError, RouteCandidate, StreamEvent, ToolCall, ToolDef, Usage,
};
use zerith_security::Policy;
use zerith_sessions::{checkpoints, migrations::now_ms, NewMessage, NewUsageRecord, Role, Store};
use zerith_tools::Registry;

use crate::compact::{replay_items, ClientSummarizer, History, Summarizer};
use crate::events::{CancelCause, CauseSlot, TurnLog};
use crate::pipeline::{Middleware, Pipeline};
use crate::question::{self, QuestionGate};
use crate::spill::{self, SPILL_MAX_AGE};
use crate::subagent::{self, SubagentOptions};
use crate::{Result, RunError, RunEvent, TurnContext, TurnReport, HISTORY_LIMIT};

pub use crate::compact::{estimate_tokens, fit_context, replay, DROPPED};

/// The user's answer to an `ApprovalNeeded` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    AllowOnce,
    /// Allow this tool for as long as the host keeps the same `ApprovalGate`.
    AllowSession,
    /// `AllowSession`, and save the event's `always` rule for the project.
    /// Without an `always` rule it is just `AllowSession`.
    AllowProject,
    Deny,
}

/// The UI's half: answers an `ApprovalNeeded { id, .. }` from any thread.
#[derive(Clone)]
pub struct ApprovalSender(mpsc::Sender<(u64, Approval)>);

impl ApprovalSender {
    /// Returns false when the turn is no longer listening (it ended or was
    /// cancelled); the answer is then moot.
    pub fn answer(&self, id: u64, approval: Approval) -> bool {
        self.0.send((id, approval)).is_ok()
    }
}

/// The turn's half. Keep one per conversation: `AllowSession` grants live
/// here, so a new gate starts asking again. Clones share everything: a
/// subagent holds a clone of its parent's gate, so its prompts reach the same
/// person through the parent's events (see [`ApprovalGate::relay`]).
pub type SharedGrants = Arc<Mutex<HashSet<String>>>;

#[derive(Clone)]
pub struct ApprovalGate {
    rx: Arc<Mutex<mpsc::Receiver<(u64, Approval)>>>,
    granted: SharedGrants,
    /// Answers that arrived for another waiter (parallel children).
    early: Arc<Mutex<HashMap<u64, Approval>>>,
    /// `ApprovalNeeded` events of subagents, for the parent loop to emit.
    relayed: Arc<Mutex<Vec<RunEvent>>>,
    /// Serializes interactive approval prompts across concurrent subagents/waiters.
    prompt_busy: Arc<(Mutex<bool>, Condvar)>,
}

/// RAII guard for an interactive approval prompt slot acquired via [`ApprovalGate::acquire_prompt_slot`].
pub struct PromptGuard<'a> {
    busy: &'a (Mutex<bool>, Condvar),
}

impl Drop for PromptGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut g) = self.busy.0.lock() {
            *g = false;
        }
        self.busy.1.notify_all();
    }
}

pub fn approval_channel() -> (ApprovalSender, ApprovalGate) {
    approval_channel_with_grants(Arc::default())
}

/// Like [`approval_channel`], sharing `AllowSession` grants across turns in a conversation.
pub fn approval_channel_with_grants(grants: SharedGrants) -> (ApprovalSender, ApprovalGate) {
    let (tx, rx) = mpsc::channel();
    (
        ApprovalSender(tx),
        ApprovalGate {
            rx: Arc::new(Mutex::new(rx)),
            granted: grants,
            early: Arc::default(),
            relayed: Arc::default(),
            prompt_busy: Arc::new((Mutex::new(false), Condvar::new())),
        },
    )
}

/// Computes the session grant key for a tool call. Simple `shell` commands get
/// a prefix scope (`shell:prefix:<prog> <subcmd> *` or `shell:prefix:<prog> *`),
/// whereas chained/piped/redirected commands require an exact normalized match
/// so `AllowSession` never widens to arbitrary suffixes.
pub fn approval_grant_key(tool: &str, args: &Value) -> String {
    if tool == "web_fetch" {
        return if args
            .get("allow_private")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            "web_fetch:private".to_string()
        } else {
            "web_fetch".to_string()
        };
    }
    if tool != "shell" && tool != "monitor" {
        return tool.to_string();
    }
    // `monitor` runs a shell command: the same grant covers both.
    let tool = "shell";
    let Some(raw) = args.get("command").and_then(Value::as_str) else {
        return tool.to_string();
    };
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    if tokens.is_empty() {
        return tool.to_string();
    }
    let normalized = tokens.join(" ");
    let unsafe_meta = raw
        .chars()
        .any(|c| matches!(c, ';' | '&' | '|' | '`' | '>' | '<' | '\n' | '\r'))
        || raw.contains("$(");
    if unsafe_meta {
        return format!("shell:exact:{normalized}");
    }
    let tok0 = tokens[0];
    // A shell, an interpreter or a package runner runs any code: approving
    // `python manage.py test` for the session must not grant `python *`
    // (then `python -c "..."` would run unasked). Those stay exact.
    let prog = tok0
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(tok0)
        .trim_end_matches(".exe")
        .to_ascii_lowercase();
    const RUNS_ANY_CODE: &[&str] = &[
        "bash",
        "sh",
        "zsh",
        "dash",
        "ksh",
        "fish",
        "cmd",
        "powershell",
        "pwsh",
        "python",
        "python3",
        "py",
        "pypy",
        "pypy3",
        "node",
        "nodejs",
        "deno",
        "bun",
        "perl",
        "ruby",
        "php",
        "lua",
        "julia",
        "rscript",
        "osascript",
        "env",
        "npx",
        "pnpx",
        "xargs",
        "eval",
        "exec",
        "source",
        "wsl",
        "runas",
    ];
    if RUNS_ANY_CODE.contains(&prog.as_str()) {
        // The program alone must not be granted (then `python -c "..."` runs
        // unasked), but the script or module it runs can be: approving
        // `python manage.py test` covers `python manage.py migrate`. Inline
        // code (`-c`, `-e`, `-Command`, `/c`) stays exact.
        let script = tokens.get(1).filter(|t| {
            let low = t.to_ascii_lowercase();
            !matches!(
                low.as_str(),
                "-c" | "-e" | "-p" | "-r" | "-command" | "-encodedcommand" | "-enc" | "/c" | "/k"
            ) && !low.starts_with("-c")
                && !low.starts_with("-e")
        });
        return match script {
            // `python -m pytest`: the module is the script.
            Some(&"-m") => match tokens.get(2) {
                Some(module) => format!("shell:prefix:{tok0} -m {module} *"),
                None => format!("shell:exact:{normalized}"),
            },
            Some(s) if !s.starts_with('-') => format!("shell:prefix:{tok0} {s} *"),
            _ => format!("shell:exact:{normalized}"),
        };
    }
    if let Some(tok1) = tokens.get(1) {
        let plain_subcmd = !tok1.starts_with('-')
            && !tok1.contains(['/', '\\', '.', '='])
            && tok1
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if plain_subcmd {
            return format!("shell:prefix:{tok0} {tok1} *");
        }
    }
    format!("shell:prefix:{tok0} *")
}

impl ApprovalGate {
    /// Blocks until the answer for `id` arrives. Fails closed: a cancel, or a
    /// sender that went away, is a Deny. Several waiters may share the gate:
    /// an answer meant for another one is parked for it, not dropped.
    // ponytail: parked answers to prompts nobody waits for anymore are never
    // pruned; a few bytes per stale answer.
    pub(crate) fn wait(&self, id: u64, cancel: &Cancel) -> Approval {
        loop {
            if cancel.is_cancelled() {
                return Approval::Deny;
            }
            if let Some(a) = self.early.lock().ok().and_then(|mut e| e.remove(&id)) {
                return a;
            }
            let Ok(rx) = self.rx.lock() else {
                return Approval::Deny;
            };
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok((got, a)) if got == id => return a,
                Ok((got, a)) => {
                    drop(rx);
                    if let Ok(mut e) = self.early.lock() {
                        e.insert(got, a);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Approval::Deny,
            }
        }
    }

    /// A subagent's prompt: queued here, emitted by the parent loop while it
    /// waits for the `agent` call (the child cannot reach the parent's
    /// `on_event`).
    pub(crate) fn relay(&self, e: RunEvent) {
        if let Ok(mut q) = self.relayed.lock() {
            q.push(e);
        }
    }

    pub(crate) fn take_relayed(&self) -> Vec<RunEvent> {
        self.relayed
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    // ponytail: grants are per tool name ("allow shell for the session"), not
    // per command prefix. Key on (tool, pattern) if users want finer grants.
    pub(crate) fn granted(&self, tool: &str) -> bool {
        self.granted
            .lock()
            .map(|g| g.contains(tool))
            .unwrap_or(false)
    }

    pub(crate) fn grant(&self, tool: &str) {
        if let Ok(mut g) = self.granted.lock() {
            g.insert(tool.to_string());
        }
    }

    /// Acquires the exclusive interactive-prompt slot, polling `cancel` while waiting.
    /// Returns `None` immediately if `cancel` is triggered before the slot is free.
    pub fn acquire_prompt_slot(&self, cancel: &Cancel) -> Option<PromptGuard<'_>> {
        self.acquire_prompt_slot_pumping(cancel, &mut || {})
    }

    /// Like [`Self::acquire_prompt_slot`], calling `pump` on every wait tick.
    /// The root turn pumps relayed child prompts here: a background child may
    /// hold the slot while its own `ApprovalNeeded` waits in `relayed`.
    pub(crate) fn acquire_prompt_slot_pumping(
        &self,
        cancel: &Cancel,
        pump: &mut dyn FnMut(),
    ) -> Option<PromptGuard<'_>> {
        let (lock, cv) = &*self.prompt_busy;
        let mut busy = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            if !*busy {
                *busy = true;
                return Some(PromptGuard {
                    busy: &self.prompt_busy,
                });
            }
            let (next, _) = cv
                .wait_timeout(busy, Duration::from_millis(50))
                .unwrap_or_else(|e| e.into_inner());
            drop(next);
            pump();
            busy = lock.lock().unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// The UI's half of the steering channel: say something to the agent while
/// it works.
#[derive(Clone)]
pub struct InboxSender(mpsc::Sender<String>);

impl InboxSender {
    /// Returns false when the receiver is gone.
    pub fn send(&self, text: impl Into<String>) -> bool {
        self.0.send(text.into()).is_ok()
    }
}

/// The turn's half. Messages sent while a turn runs are drained at the next
/// step boundary (before the next model request, or before the turn would
/// end) and appended as user messages, stored and logged like any other.
/// The third slot holds what was already relayed to a running subagent: the
/// turn still reads it, but it no longer counts as pending.
pub struct InboxReceiver(
    Mutex<Option<mpsc::Receiver<String>>>,
    Mutex<Vec<String>>,
    Mutex<Vec<String>>,
);

impl InboxReceiver {
    /// What arrived so far. `close` also drops the receiver, so a later
    /// [`InboxSender::send`] returns false (the UI keeps the draft) instead
    /// of being acked into a turn that will never read it.
    fn drain(&self, close: bool) -> Vec<String> {
        let Ok(mut slot) = self.0.lock() else {
            return Vec::new();
        };
        // What was relayed, then what `has_pending` pulled out: in order.
        let mut msgs: Vec<String> = self
            .2
            .lock()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default();
        msgs.extend(
            self.1
                .lock()
                .map(|mut b| std::mem::take(&mut *b))
                .unwrap_or_default(),
        );
        msgs.extend(
            slot.as_ref()
                .map(|rx| {
                    rx.try_iter()
                        .filter(|s| !s.trim().is_empty())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
        );
        if close {
            *slot = None;
        }
        msgs
    }
}

impl InboxReceiver {
    /// Whether the person said something the turn has not read yet. What it
    /// pulls out is kept for the next drain, so a `sleep` can wake on a
    /// message without losing it.
    pub(crate) fn has_pending(&self) -> bool {
        let fresh: Vec<String> = self
            .0
            .lock()
            .ok()
            .and_then(|slot| {
                slot.as_ref()
                    .map(|rx| rx.try_iter().filter(|s| !s.trim().is_empty()).collect())
            })
            .unwrap_or_default();
        let Ok(mut buf) = self.1.lock() else {
            return false;
        };
        buf.extend(fresh);
        !buf.is_empty()
    }

    /// Hands what the person wrote to `deliver` (the subagents running while
    /// the turn waits on them). `Some(notes)`: delivered; the notes reach the
    /// turn at its next step instead, and are not handed over twice.
    pub(crate) fn relay(&self, deliver: impl FnOnce(&[String]) -> Option<Vec<String>>) {
        if !self.has_pending() {
            return;
        }
        let Ok(mut buf) = self.1.lock() else { return };
        if let Some(notes) = deliver(&buf) {
            buf.clear();
            if let Ok(mut r) = self.2.lock() {
                r.extend(notes);
            }
        }
    }
}

pub fn inbox_channel() -> (InboxSender, InboxReceiver) {
    let (tx, rx) = mpsc::channel();
    (
        InboxSender(tx),
        InboxReceiver(Mutex::new(Some(rx)), Mutex::default(), Mutex::default()),
    )
}

/// What the loop may use besides the conversation. `Default` is "no tools":
/// one request, one answer, exactly the old turn.
pub struct AgentOptions<'a> {
    pub tools: Option<&'a Registry>,
    /// Required for tools to run; without it every call is refused.
    pub policy: Option<&'a Policy>,
    /// Without a gate, a call that needs approval is refused (fail closed).
    pub approvals: Option<&'a ApprovalGate>,
    pub max_steps: usize,
    /// Past messages replayed to the model. The execution profile sets it
    /// (`Profile::limits().history_window`); the default is `HISTORY_LIMIT`.
    pub history: usize,
    /// Run around every tool call, in order. The host puts hooks and
    /// permission rules here (see [`Middleware`]).
    pub middleware: Vec<Box<dyn Middleware + Send + Sync>>,
    /// Safe calls of one step that may run at once; 1 is serial.
    pub max_parallel_tools: usize,
    /// Where outputs over `OUTPUT_CAP_CHARS` are written
    /// (`<dir>/<session>/<call>.txt`). `None` truncates instead.
    pub spill_dir: Option<PathBuf>,
    /// Writes compaction summaries. `None`: the turn's own client and model.
    pub summarizer: Option<&'a dyn Summarizer>,
    /// Messages from the user, sent while the turn runs.
    pub inbox: Option<&'a InboxReceiver>,
    /// Where `cancel_with` recorded why; read into `turn/end`.
    pub cancel_cause: Option<&'a CauseSlot>,
    /// Where `ask_user` questions are answered. Without one the call fails
    /// closed ("o usuário não respondeu").
    pub questions: Option<&'a QuestionGate>,
    /// Optional dynamic reminder appended transiently to the latest user message
    /// (in addition to recalled memory and dynamic skill matches).
    pub dynamic_context: Option<String>,
    /// Optional reasoning effort hint (`"low"`, `"medium"`, `"high"`).
    pub reasoning_effort: Option<String>,
    /// Strict Orchestrator Mode: the root model thinks, plans, and coordinates
    /// via `agent` (which runs on `executor_model` or `routing.subagent_model`),
    /// while heavy execution tools are restricted to the subagents.
    pub orchestrator: bool,
    /// Explicit executor model selected for subagents in this turn.
    pub executor_model: Option<String>,
    /// Depth and concurrency of the subagents this turn may start.
    pub subagents: SubagentOptions,
    /// Parent turn's checkpoint when running inside a subagent so every child
    /// file write/shell mutation is backed up and undoable in the parent chat.
    pub parent_checkpoint: Option<Arc<checkpoints::Checkpoint>>,
}

pub const DEFAULT_MAX_STEPS: usize = 80;
pub const DEFAULT_MAX_PARALLEL_TOOLS: usize = 8;

impl Default for AgentOptions<'_> {
    fn default() -> Self {
        Self {
            tools: None,
            policy: None,
            approvals: None,
            max_steps: DEFAULT_MAX_STEPS,
            history: HISTORY_LIMIT,
            middleware: Vec::new(),
            max_parallel_tools: DEFAULT_MAX_PARALLEL_TOOLS,
            spill_dir: None,
            summarizer: None,
            inbox: None,
            cancel_cause: None,
            questions: None,
            dynamic_context: None,
            reasoning_effort: None,
            orchestrator: false,
            executor_model: None,
            subagents: SubagentOptions::default(),
            parent_checkpoint: None,
        }
    }
}

impl AgentOptions<'_> {
    /// No tools, with the history window and step limit of an execution profile.
    pub fn for_profile(p: zerith_core::settings::Profile) -> Self {
        let l = p.limits();
        Self {
            history: l.history_window,
            max_steps: l.max_steps,
            ..Self::default()
        }
    }
}

const PREVIEW_CHARS: usize = 4000;
/// Of a failed attempt's partial text, how much the audit log keeps.
const ATTEMPT_CHARS: usize = 2000;

/// Runs one agent turn with tools. See the module docs for the loop.
#[allow(clippy::too_many_arguments)]
pub fn run_agent_turn(
    store: &Store,
    client: &Client,
    ctx: TurnContext<'_>,
    agent: AgentOptions<'_>,
    session_id: &str,
    model: &str,
    prompt: &str,
    cancel: &Cancel,
    mut on_event: impl FnMut(RunEvent),
) -> Result<TurnReport> {
    let started = Instant::now();
    let hook_cwd = agent
        .policy
        .map(|p| p.workspace.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    // Notification hooks: the root turn sees every prompt for the person
    // (its children's are relayed through it).
    let notify_settings = ctx.settings.filter(|_| agent.subagents.depth == 0);
    let mut on_event = |e: RunEvent| {
        if let (Some(st), Some((kind, msg))) =
            (notify_settings, crate::events::notification_for(&e))
        {
            zerith_core::hooks::notify(st, session_id, &hook_cwd, kind, &msg);
        }
        on_event(e)
    };
    let on_event: &mut dyn FnMut(RunEvent) = &mut on_event;
    let mut agent = agent;
    // Subagents run their tools through the very same instances: a hook's
    // deny binds them as it binds this turn.
    let inherited = subagent::share(&mut agent.middleware);
    // billion-context keys its compression state on this id.
    let _conversation = zerith_providers::bili::conversation(session_id);
    let session = store
        .session(session_id)?
        .ok_or_else(|| RunError::NoSession(session_id.to_string()))?;
    let log = TurnLog::new(store, session_id);
    log.emit(
        "turn/start",
        json!({"model": model, "prompt_chars": prompt.chars().count()}),
    );

    let result = turn_body(
        store,
        client,
        ctx,
        &agent,
        &inherited,
        &session.title,
        session_id,
        model,
        prompt,
        cancel,
        on_event,
        &log,
    );
    // No child may outlive its turn unseen: whatever is still running in the
    // background (error, stop, step limit) is stopped and reported.
    for (id, name) in subagent::abandon(session_id) {
        on_event(RunEvent::Subagent {
            id,
            name,
            state: "cancelled".into(),
            summary: "parado: a conversa terminou antes dele".into(),
            model: String::new(),
        });
    }
    // Stopped by the person: its monitors stop too, or their next line would
    // start a new turn in the conversation that was just stopped.
    if matches!(result, Err(RunError::Provider(ProviderError::Cancelled))) {
        if let Some(r) = agent.tools {
            r.host().stop_monitors();
        }
    }
    match &result {
        Ok((_, reason)) => log.end(reason, None, None),
        Err(RunError::Provider(ProviderError::Cancelled)) => {
            let cause = agent
                .cancel_cause
                .and_then(|s| s.get())
                .unwrap_or(CancelCause::User);
            log.end("cancelled", Some(cause), None);
        }
        Err(e) => log.end("error", None, Some(e.to_string())),
    }
    if let (Some(st), Ok(_)) = (notify_settings, &result) {
        if started.elapsed() >= crate::events::LONG_TURN {
            let msg = format!(
                "Zerith terminou ({}s) e espera a próxima mensagem",
                started.elapsed().as_secs()
            );
            zerith_core::hooks::notify(st, session_id, &hook_cwd, "idle_prompt", &msg);
        }
    }
    result.map(|(report, _)| report)
}

/// The loop proper. Returns the report and why it stopped (`done` or
/// `max_steps`); errors are classified by the caller.
#[allow(clippy::too_many_arguments)]
fn turn_body(
    store: &Store,
    client: &Client,
    ctx: TurnContext<'_>,
    agent: &AgentOptions<'_>,
    inherited: &[subagent::SharedMiddleware],
    title: &str,
    session_id: &str,
    model: &str,
    prompt: &str,
    cancel: &Cancel,
    on_event: &mut dyn FnMut(RunEvent),
    log: &TurnLog<'_>,
) -> Result<(TurnReport, &'static str)> {
    if let Some(dir) = agent.spill_dir.clone() {
        std::thread::spawn(move || spill::prune(&dir, SPILL_MAX_AGE));
    }
    // hooks run where the turn's tools act: the session's folder, not the
    // process's (the desktop starts from anywhere)
    let cwd = agent
        .policy
        .map(|p| p.workspace.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let mut prompt_context = Vec::new();
    if let Some(st) = ctx.settings {
        if store.message_count(session_id).unwrap_or(1) == 0 {
            let start_out = run_hooks(
                HookEvent::SessionStart,
                &HookPayload {
                    session_id: session_id.to_string(),
                    cwd: cwd.clone(),
                    ..Default::default()
                },
                st,
            );
            log_hook_errors(log, HookEvent::SessionStart, &start_out.errors);
        }
        let prompt_out = run_hooks(
            HookEvent::UserPromptSubmit,
            &HookPayload {
                session_id: session_id.to_string(),
                prompt: Some(prompt.to_string()),
                cwd: cwd.clone(),
                ..Default::default()
            },
            st,
        );
        log_hook_errors(log, HookEvent::UserPromptSubmit, &prompt_out.errors);
        if prompt_out.blocked() {
            return Err(RunError::Blocked(hook_reason(
                &prompt_out,
                "UserPromptSubmit",
            )));
        }
        prompt_context = prompt_out.additional_context;
    }
    // Checkpoint first: its boundary is the newest message *before* this
    // prompt, so a conversation rewind removes the prompt too. Storage and
    // SQLite row creation stay lazy until the first mutating file/shell tool.
    let prompt_row_id = store.append(session_id, &NewMessage::new(Role::User, prompt))?;
    let mut turn_checkpoint = agent.parent_checkpoint.clone();
    if turn_checkpoint.is_none() {
        if let (Some(_), Some(db_path)) = (
            agent.tools,
            store
                .conn()
                .path()
                .filter(|p| !p.is_empty())
                .map(std::path::PathBuf::from),
        ) {
            if let Some(root) = db_path.parent().map(Path::to_path_buf) {
                turn_checkpoint = Some(Arc::new(checkpoints::Checkpoint::begin_lazy(
                    db_path,
                    root,
                    session_id,
                    prompt_row_id.saturating_sub(1),
                )));
            }
        }
    }
    if let (Some(r), Some(cp)) = (agent.tools, turn_checkpoint.as_ref()) {
        // Pure file edits record per-file undo copies without a heavy
        // `git add -A`; shell/apply_patch still trigger workspace snapshots.
        let cp_w = Arc::clone(cp);
        r.host()
            .on_before_write(move |p| cp_w.record_file(p).map_err(|e| e.to_string()));
        let cp_s = Arc::clone(cp);
        r.host().on_before_shell(move |ws| cp_s.snapshot(ws));
    }

    let kids_saved = if let (Some(r), Some(p)) = (agent.tools, agent.policy) {
        Some(subagent::bind(
            r,
            p,
            store,
            client,
            &ctx,
            model,
            agent.executor_model.as_deref(),
            session_id,
            &agent.subagents,
            agent.approvals,
            inherited,
            turn_checkpoint.clone(),
        ))
    } else {
        None
    };

    // The model has the skill tool exactly when the registry offers it.
    let skill_tool = agent.tools.is_some_and(|r| r.get("skill").is_some());
    // Pull recent user messages so short follow-ups ("continue", "travou") keep
    // matching the conversation's relevant skills.
    let prior_user_msgs: Vec<String> = store
        .history_rows(session_id, 16)
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.role == Role::User && m.id != prompt_row_id)
        .filter(|m| {
            m.raw.as_ref().is_none_or(|r| {
                r.get("dynamic_reminder").is_none()
                    && r.get("tool_context").is_none()
                    && r.get("hook_context").is_none()
            })
        })
        .map(|m| m.content)
        .collect();
    let skill_query = crate::effective_skill_query(prompt, &prior_user_msgs);
    let mut prompt_ctx = crate::build_prompt_context_with_skill_query(
        title,
        ctx,
        skill_tool,
        session_id,
        prompt,
        &skill_query,
    );
    if let Some(r) = prompt_ctx.dynamic_reminder.as_deref() {
        let names = crate::preloaded_skill_names(r);
        if !names.is_empty() {
            on_event(RunEvent::SkillsLoaded { names });
        }
    }
    if let Some(r) = agent.tools {
        prompt_ctx.static_system.push_str(&crate::tool_guidance(r));
    }
    let is_root_orchestrator = agent.orchestrator
        && agent.subagents.depth == 0
        && agent.tools.is_some_and(|r| r.get("agent").is_some());
    let exec_label = agent
        .executor_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            ctx.settings
                .and_then(|st| st.routing.subagent_model.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(model);
    let orch_block = is_root_orchestrator.then(|| orchestrator_block(model, exec_label));
    let merged_dyn = match (
        agent
            .dynamic_context
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        orch_block.as_deref(),
    ) {
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
        (Some(a), None) => Some(a.to_string()),
        (None, Some(b)) => Some(b.to_string()),
        (None, None) => None,
    };
    let dynamic_reminder = match (prompt_ctx.dynamic_reminder, merged_dyn.as_deref()) {
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
        (a, None) => a,
        (None, Some(b)) => Some(b.to_string()),
    };
    let system = vec![ChatMessage::system(prompt_ctx.static_system)];
    // Resolve Gateway once per turn (instead of hitting settings/keyring on
    // every tool step). Its first candidate sets the context window and folding.
    let mut gateway = match ctx.settings {
        Some(st) => crate::resolve_gateway(st, model, client.config()).0,
        None => default_gateway(client, model),
    };
    gateway.final_retry = Some(client.retry_policy());
    let first = gateway.candidates.first();
    let routed_cfg = first.map_or(client.config(), |c| &c.config);
    let window = first
        .and_then(|c| c.config.context_limit)
        .or(client.config().context_limit)
        .or_else(|| zerith_providers::models::context_window(first.map_or(model, |c| &c.model)))
        .filter(|&l| l > 0)
        .map_or(crate::compact::DEFAULT_CONTEXT, |l| l as usize);
    // billion-context folds the history on the wire: it gets the whole
    // conversation, and nothing here prunes or summarizes it (two compressors
    // over one history fight, and a rewritten prefix loses its cache).
    // Decided once from the routed config: an owned flag, so the gateway can
    // be renewed in place between steps.
    let folded_now = zerith_providers::bili::routes(routed_cfg);
    let folded = || folded_now;
    // A 1M window holds far more than the profile's 40 prompts.
    // ponytail: 2000 prompts through the proxy; the proxy's own store is the
    // real history past that.
    let replay = if folded() {
        2000
    } else {
        agent.history.max(1) * (window / crate::compact::DEFAULT_CONTEXT).clamp(1, 8)
    };
    // The newest rows, which include the prompt just appended.
    let rows = store.history_rows(session_id, replay)?;
    let mut hist = History::new(system, replay_items(&rows));
    for text in prompt_context {
        if text.trim().is_empty() {
            continue;
        }
        let cid = store.append(
            session_id,
            &NewMessage {
                raw: Some(json!({"hook_context": true})),
                ..NewMessage::new(Role::User, text.clone())
            },
        )?;
        hist.push(ChatMessage::synthetic_user(text), cid);
    }
    // Pinned instructions: skip appending a duplicate row when the exact same
    // note is already present in the active post-summary window, preserving
    // the provider KV/prompt cache prefix across turns.
    if let Some(note) = crate::pinned_note(ctx.settings, &cwd) {
        let post_summary_start = hist
            .items
            .iter()
            .rposition(|it| it.summary_row.is_some())
            .map_or(0, |i| i + 1);
        let already_active = hist.items[post_summary_start..]
            .iter()
            .any(|it| it.msg.content == note);
        if !already_active {
            let id = store.append(
                session_id,
                &NewMessage {
                    raw: Some(json!({"tool_context": true})),
                    ..NewMessage::new(Role::User, note.clone())
                },
            )?;
            hist.push(ChatMessage::synthetic_user(note), id);
        }
    }
    // Persist non-empty dynamic_reminder as a synthetic context message right
    // after User_N so Turn N+1 replays the exact same prefix without busting
    // the KV/prompt cache at User_N.
    if let Some(rem) = dynamic_reminder
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        let id = store.append(
            session_id,
            &NewMessage {
                raw: Some(json!({"dynamic_reminder": true})),
                ..NewMessage::new(Role::User, rem.to_string())
            },
        )?;
        hist.push(ChatMessage::synthetic_user(rem.to_string()), id);
    }

    let decision = crate::decision::DecisionClient::from_settings(ctx.settings, client.config());
    let active_model_id = first.map_or(model, |c| c.model.as_str());
    let active_supports_vision =
        crate::vision::model_supports_vision(routed_cfg.kind, active_model_id);
    let vision = (!active_supports_vision)
        .then(|| crate::vision::VisionClient::from_settings(ctx.settings, client.config()))
        .flatten();

    // If the user attached screenshot(s)/image(s) while chatting on a text-only
    // model (e.g. DeepSeek), analyze them via the configured fallback vision model.
    if !active_supports_vision && crate::vision::has_local_image_ref(prompt) {
        let note = match vision.as_ref() {
            Some(v) => match v.describe_images(prompt, prompt, cancel) {
                Some(desc) => {
                    log.emit(
                        "turn/vision",
                        json!({"source": "user_prompt", "vision_model": v.model()}),
                    );
                    format!("[Análise visual via {}]\n{desc}", v.model())
                }
                None => format!(
                    "[aviso: o modelo de visão ({}) não conseguiu analisar a imagem anexada]",
                    v.model()
                ),
            },
            None => "[aviso: o modelo principal atual não suporta visão nativa; configure um Modelo de visão (fallback) em Ajustes › Delegação para analisar imagens/prints automaticamente]".to_string(),
        };
        let id = store.append(
            session_id,
            &NewMessage {
                raw: Some(json!({"tool_context": true, "vision_fallback": true})),
                ..NewMessage::new(Role::User, note.clone())
            },
        )?;
        hist.push(ChatMessage::synthetic_user(note), id);
    }

    // What decides which tool groups ride along: the request and the last
    // turns. Not the dynamic reminder: it carries memory facts and skill
    // names (BGP, OLT, Zabbix…) whatever was asked, and it switched every
    // network group on, ~70 KB of schemas on a "reply ok".
    let context_probe = {
        let mut s = prompt.to_lowercase();
        for row in rows.iter().rev().take(6) {
            s.push(' ');
            s.push_str(&row.content.to_lowercase());
            if let Some(tn) = &row.tool_name {
                s.push(' ');
                s.push_str(&tn.to_lowercase());
            }
        }
        s
    };

    let mut defs: Vec<ToolDef> = agent
        .tools
        .map(|r| {
            let specs = r.specs();
            let large_registry = specs.len() > 20;
            // Groups that stay once offered, or that the session needs
            // whatever the last lines say (see `sticky_groups`).
            let mut sticky = if large_registry && !is_root_orchestrator {
                let devices = zerith_tools::network::load_inventory(
                    &cwd,
                    Some(zerith_core::Paths::resolve().root()),
                )
                .unwrap_or_default();
                sticky_groups(store, session_id, &context_probe, &devices)
            } else {
                HashSet::new()
            };
            if large_registry && !is_root_orchestrator {
                if let Some(d) = decision.as_ref() {
                    let already_matched = ["rede", "workflows", "browser"].iter().any(|g| {
                        sticky.contains(g)
                            || specs.iter().any(|s| {
                                tool_group(&s.name) == Some(*g)
                                    && should_include_tool_schema(&s.name, &context_probe)
                            })
                    });
                    if !already_matched {
                        if let Some(extra) = d.suggest_extra_tool_group(prompt, cancel) {
                            sticky.insert(extra);
                        }
                    }
                }
            }
            specs
                .into_iter()
                // Deferred tools run through `mcp_call`: no schema per request.
                .filter(|s| !s.source.starts_with(zerith_tools::DEFERRED_SOURCE))
                // Old names (`shell_output`) run but are not offered.
                .filter(|s| !s.source.starts_with(zerith_tools::ALIAS_SOURCE))
                .filter(|s| {
                    if is_root_orchestrator {
                        is_orchestrator_root_tool(&s.name)
                    } else if large_registry {
                        tool_group(&s.name).is_some_and(|g| sticky.contains(g))
                            || should_include_tool_schema(&s.name, &context_probe)
                    } else {
                        true
                    }
                })
                .map(|s| ToolDef {
                    name: s.name.clone(),
                    description: s.description.clone(),
                    parameters: s.parameters.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    // The tool schemas ride on every request: their share of the window is
    // not history's to use.
    // ponytail: floor at a quarter of the window so a huge non-deferred
    // toolset does not drop all history; a per-model window fixes it properly.
    let schema_tokens = serde_json::to_string(&defs).map_or(0, |s| s.len() / 4);
    // The window holds the answer too: Anthropic refuses prompt + max_tokens
    // over it, and OpenAI's 400k counts its 128k of output. Reserve the
    // output before taking 80% of what is left for history.
    let input_window = window.saturating_sub(OUTPUT_RESERVE.min(window / 4));
    let window_budget = (input_window * 8 / 10)
        .saturating_sub(schema_tokens)
        .max(window / 4);
    // A 1M window put the line at ~640k tokens: a long chat re-sent 300k a
    // step and slowed to 15-20 s a step long before. The comfort cap
    // (`[context] comfort_tokens`, 0 = off) keeps every step small; the
    // summary is cheap and runs on the compact/subagent model.
    let comfort = ctx.settings.map_or(0, |st| st.context.comfort_tokens);
    let budget = Some(if comfort > 0 {
        window_budget.min(comfort.max(MIN_COMFORT))
    } else {
        window_budget
    });
    let default_summarizer = ClientSummarizer { client, model };
    // With settings, the compact/subagent accounts summarize first and the
    // turn's own account is the last resort (it is the one rate-limited).
    let failover_summarizer = ctx
        .settings
        .map(|st| crate::compact::summarizer_for(st, model, client, model));
    let summarizer: &dyn Summarizer = match (agent.summarizer, failover_summarizer.as_ref()) {
        (Some(s), _) => s,
        (None, Some(f)) => f,
        (None, None) => &default_summarizer,
    };
    let mut summary_failed = false;
    let offered: Vec<String> = defs.iter().map(|d| d.name.clone()).collect();
    if !is_root_orchestrator {
        remember_groups(session_id, &offered);
    }

    let resolved_effort: Option<String> = match agent
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("off"))
    {
        Some(raw) if raw.eq_ignore_ascii_case("auto") => {
            let recent_summary = recent_turn_summary(&rows);
            let chosen = decision
                .as_ref()
                .map(|d| d.decide_effort(prompt, &recent_summary, cancel))
                .unwrap_or_else(|| crate::decision::heuristic_effort(prompt));
            log.emit(
                "turn/effort",
                json!({
                    "requested": "auto",
                    "resolved": chosen,
                    "decision_model": decision.as_ref().map(|d| d.model()),
                }),
            );
            Some(chosen.to_string())
        }
        Some(explicit) => Some(explicit.to_string()),
        None => None,
    };

    let pipe = Pipeline {
        core: agent.tools.zip(agent.policy),
        memory: ctx.memory,
        scope: ctx.scope,
        middleware: &agent.middleware,
        approvals: agent.approvals,
        relay: agent.subagents.depth == 0,
        inbox: agent.inbox,
        spill_dir: agent.spill_dir.as_deref(),
        session_id,
        cancel,
        orchestrator_root: is_root_orchestrator,
        offered: &offered,
        decision: decision.as_ref(),
    };

    let (mut prompt_tokens, mut completion_tokens) = (0u64, 0u64);
    let mut last_prompt_tokens = 0u64;
    // The estimate (history + tool schemas) of the request whose answer set
    // `last_prompt_tokens`.
    let mut last_estimate = 0usize;
    let (mut cache_read_tokens, mut cache_write_tokens) = (0u64, 0u64);
    let mut pending_rtk_tokens: u64 = 0;
    let mut total_saved_rtk_tokens: u64 = 0;
    let mut total_saved_ponytail_tokens: u64 = 0;
    let mut total_saved_caveman_tokens: u64 = 0;
    let mut last_account_id: Option<String> = None;
    let mut last_model_used: Option<String> = None;
    let mut last = (0i64, String::new(), None::<String>);
    let max_steps = agent.max_steps.max(1);
    let mut reason = "done";
    // Repetições, falhas idênticas, ciclos e texto repetido: avisa o modelo.
    let mut stuck = crate::stuck::Stuck::default();
    // Passos e contexto gastos, ditos ao modelo a 50/75/90%.
    let mut turn_budget = crate::budget::Budget::default();
    // What of the subagents' spend was already reported as Usage.
    let mut kids_reported = subagent::Saved::default();
    // Text answers the output cap cut that the turn resumed: a long plan or
    // file pasted as text would otherwise end the task mid-sentence.
    let mut cut_resumes = 0u8;
    // Skills already named to the model this turn (by the prompt's ranking or
    // by a hint below): each is suggested once.
    let mut skill_hinted = false;
    // AGENTS.md de subpasta tocada por uma ferramenta, uma vez por sessão:
    // o histórico diz quais já foram mostrados.
    let mut subdir_hints = (!ctx.no_project_instructions).then(|| {
        let start = ctx
            .project_dir
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok());
        let mut h = zerith_core::subdir_hints::SubdirHints::new(&cwd, start.as_deref());
        for row in &rows {
            h.seed(&row.content);
        }
        h
    });
    // Skills cujo corpo um `net_connect` já anexou nesta sessão.
    let mut device_skills = std::collections::HashSet::new();
    for row in &rows {
        crate::device_skills_seen(&row.content, &mut device_skills);
    }
    // Skills already loaded in the replayed history: a hint never suggests
    // one of them again ("already loaded" was the model's reply, twice).
    let mut loaded_skills: HashSet<String> = rows
        .iter()
        .filter_map(|r| r.raw.as_ref())
        .flat_map(|raw| raw["tool_calls"].as_array().cloned().unwrap_or_default())
        .filter(|tc| tc["name"] == "skill" || tc["function"]["name"] == "skill")
        .filter_map(|tc| {
            let args = tc["arguments"]
                .as_str()
                .or(tc["function"]["arguments"].as_str())
                .unwrap_or("{}");
            serde_json::from_str::<Value>(args).ok()?["name"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    // Code files the turn edited since its last check, and whether it was
    // already sent back once to verify them (verify-on-stop).
    let mut unverified: Vec<String> = Vec::new();
    let mut verify_nudged = false;

    // The person spoke while the turn ran: the next request answers them in
    // text (tool_choice none) instead of carrying on. One step only; a hint
    // alone still left the model running 8-18 more tools in live runs.
    let mut reply_now = false;
    for step in 1..=max_steps {
        on_event(RunEvent::Step { n: step });
        crate::renew_gateway_oauth(&mut gateway);
        reply_now |= steer(store, session_id, agent, &mut hist, log, on_event, false)? > 0;

        if let Some(b) = budget {
            // The estimate (4 chars a token) ran 2.3-4x under what Claude
            // billed (tool schemas, code and JSON tokenize denser): a
            // session at 230k real tokens read as 100k, the 120k comfort cap
            // never fired, and each step re-sent 300k with 25-81 s to the
            // first token. Once the provider has reported a prompt, scale the
            // estimate by real/estimated from that request.
            let real_scale = (last_prompt_tokens > 0 && last_estimate > 0)
                .then(|| last_prompt_tokens as f64 / last_estimate as f64)
                .filter(|r| *r > 1.0)
                .unwrap_or(1.0);
            let calibrated = (hist.tokens() as f64 * real_scale) as usize;
            if calibrated > shrink_at(window, schema_tokens, b, folded()) {
                let before = hist.tokens();
                // shrink measures in estimate units: the same cap, in them.
                // Only when calibrated; the floor keeps a wild ratio from
                // summarizing everything, and never raises a smaller cap.
                let b = if real_scale > 1.0 {
                    ((b as f64 / real_scale) as usize).max((MIN_COMFORT / 2).min(b))
                } else {
                    b
                };
                shrink(
                    store,
                    session_id,
                    &mut hist,
                    b,
                    summarizer,
                    &mut summary_failed,
                    cancel,
                    log,
                    on_event,
                    ctx.settings,
                    &cwd,
                );
                // Signed thinking blocks are bound to the history they were
                // made on; once shrink rewrote it, replaying them is a 400
                // that never clears. Without them the provider just sends
                // this loop without thinking.
                if hist.tokens() != before {
                    for item in &mut hist.items {
                        item.msg.thinking_blocks.clear();
                    }
                }
            }
        }

        // What this request carries, by the estimate: the reported prompt
        // tokens of its answer calibrate the next step's comfort check.
        last_estimate = hist.tokens() + schema_tokens;
        log.emit(
            "step/start",
            json!({
                "n": step,
                "tokens_estimate": hist.tokens(),
                "reasoning_effort": resolved_effort.as_deref(),
            }),
        );
        let mut chat_msgs = hist.chat();
        retire_old_tool_images(&mut chat_msgs, KEEP_TOOL_IMAGES);
        if !active_supports_vision {
            // Prevent text-only providers (e.g. DeepSeek) from rejecting user
            // messages that reference local images with HTTP 400.
            for m in &mut chat_msgs {
                if m.role == zerith_providers::Role::User
                    && !m.synthetic
                    && crate::vision::has_local_image_ref(&m.content)
                {
                    m.synthetic = true;
                }
            }
        }
        let mut req = ChatRequest::new(model, chat_msgs).prompt_cache_key(session_id);
        if let Some(effort) = resolved_effort.as_deref() {
            req = req.reasoning_effort(effort);
        }
        if !defs.is_empty() {
            let choice = if std::mem::take(&mut reply_now) && agent.subagents.depth == 0 {
                "none"
            } else {
                "auto"
            };
            req = req.tools(defs.clone()).tool_choice(choice);
        }
        let mut failed = Vec::new();
        // What this step painted, kept if the step dies (error or stop).
        let mut painted = String::new();
        // A transient provider error before anything reached the screen (no
        // tool ran, nothing painted): the same request is sent again after a
        // pause, instead of ending a long task on one overloaded answer.
        let mut step_retry = 0u32;
        let mut overflow_shrinks = 0usize;
        let out = loop {
            let out = request(
                store,
                &gateway,
                ctx,
                agent,
                session_id,
                step,
                &req,
                cancel,
                &mut |e: RunEvent| {
                    if let RunEvent::Delta(t) = &e {
                        painted.push_str(t);
                    }
                    on_event(e)
                },
                log,
                &mut failed,
                &mut pending_rtk_tokens,
            );
            // The prompt did not fit the model that answered (failover to a
            // smaller window, or an estimate that ran short): shrink the
            // request in steps without a model call, as OpenHands and
            // opencode do, instead of ending the turn on the same error.
            if let Err(RunError::Provider(e)) = &out {
                if painted.is_empty()
                    && zerith_providers::is_context_overflow(e)
                    && overflow_shrinks < OVERFLOW_STEPS.len()
                {
                    let before = crate::compact::estimate_tokens(&req.messages);
                    let budget = (before as f64 * OVERFLOW_STEPS[overflow_shrinks]) as usize;
                    overflow_shrinks += 1;
                    crate::compact::fit_context(&mut req.messages, budget);
                    for m in &mut req.messages {
                        m.thinking_blocks.clear();
                    }
                    let after = crate::compact::estimate_tokens(&req.messages);
                    log.emit(
                        "assistant/context_overflow",
                        json!({"step": step, "tokens_before": before, "tokens_after": after}),
                    );
                    if after < before {
                        continue;
                    }
                }
            }
            // OpenRouter refuses with 402 when the credit cannot cover the
            // max_tokens asked, and says what it can: ask for that once,
            // rather than failing a turn the balance could still answer.
            if let Err(RunError::Provider(ProviderError::Http { status: 402, body })) = &out {
                if painted.is_empty() && req.max_tokens.is_none() {
                    if let Some(n) = affordable_tokens(body) {
                        log.emit(
                            "assistant/low_credit",
                            json!({"step": step, "max_tokens": n}),
                        );
                        req = req.max_tokens(n);
                        continue;
                    }
                }
            }
            let wait = match &out {
                Err(RunError::Provider(e)) if painted.is_empty() => step_retry_wait(e, step_retry),
                _ => None,
            };
            let Some(wait) = wait else { break out };
            step_retry += 1;
            log.emit(
                "assistant/step_retry",
                json!({"step": step, "retry": step_retry, "wait_ms": wait.as_millis() as u64}),
            );
            if !sleep_unless_cancelled(wait, cancel) {
                break out;
            }
        };
        // A failed or abandoned attempt is evidence, not history: it goes to
        // the log and never to `messages`.
        for f in failed {
            log.emit("assistant/attempt", json!({"step": step, "attempt": f}));
        }
        let (mut out, mut gw_outcome, mut ttft_ms, mut step_savings) = match out {
            Ok(o) => o,
            Err(e) => {
                keep_partial(store, session_id, &painted, &e, log)?;
                return Err(e);
            }
        };
        // A provider's safety classifier declined before saying anything
        // (Claude's `refusal`, often a false positive on network work). The
        // same request goes once to the fallback model, as Anthropic's own
        // `fallbacks` does, instead of ending the turn on an empty answer.
        if out.calls.is_empty()
            && out.text.trim().is_empty()
            && is_refusal(
                &out.stop_reason
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase(),
            )
        {
            if let Some((fb_gateway, fb_spec)) = ctx
                .settings
                .and_then(|st| refusal_fallback(st, &gw_outcome, client))
            {
                let why = out.stop_reason.clone().unwrap_or_default();
                log.emit(
                    "assistant/refusal_fallback",
                    json!({"step": step, "stop": why, "model": fb_spec}),
                );
                on_event(RunEvent::Notice {
                    text: format!(
                        "{} recusou pelo filtro do provedor ({why}); refazendo em {fb_spec}",
                        gw_outcome.model
                    ),
                });
                let mut fb_req = req.clone();
                for m in &mut fb_req.messages {
                    m.thinking_blocks.clear();
                }
                let mut fb_failed = Vec::new();
                if let Ok(o) = request(
                    store,
                    &fb_gateway,
                    ctx,
                    agent,
                    session_id,
                    step,
                    &fb_req,
                    cancel,
                    on_event,
                    log,
                    &mut fb_failed,
                    &mut pending_rtk_tokens,
                ) {
                    (out, gw_outcome, ttft_ms, step_savings) = o;
                }
                for f in fb_failed {
                    log.emit("assistant/attempt", json!({"step": step, "attempt": f}));
                }
            }
        }
        // The output cap cut the answer: a call's JSON is incomplete and must
        // not run (half a file); a text answer is kept and says so.
        let cut = out
            .stop_reason
            .as_deref()
            .is_some_and(zerith_providers::is_cut_off);
        let cut_calls = cut && !out.calls.is_empty();
        if cut_calls {
            for c in &mut out.calls {
                c.arguments = "{}".into();
            }
        } else if cut {
            out.text.push_str(CUT_TEXT);
            on_event(RunEvent::Delta(CUT_TEXT.into()));
        }
        let stop = out
            .stop_reason
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        // A refusal or a content filter is not a finished task: say so
        // instead of ending as "done" with an empty answer.
        let refused = out.calls.is_empty() && is_refusal(&stop);
        // Nothing said and nothing called: read before the text moves on.
        let out_empty = out.calls.is_empty() && out.text.trim().is_empty();
        if refused && out_empty {
            let note =
                format!("[o modelo recusou ou foi bloqueado pelo filtro do provedor: {stop}]");
            on_event(RunEvent::Delta(note.clone()));
            out.text = note;
        }
        total_saved_ponytail_tokens += step_savings.ponytail;
        total_saved_caveman_tokens += step_savings.caveman;
        last_account_id = Some(gw_outcome.account_id);
        last_model_used = Some(gw_outcome.model);
        if let Some(u) = &out.usage {
            prompt_tokens += u.prompt_tokens;
            last_prompt_tokens = u.prompt_tokens;
            completion_tokens += u.completion_tokens;
            cache_read_tokens += u.cache_read_tokens;
            cache_write_tokens += u.cache_write_tokens;
            on_event(RunEvent::Usage {
                input: u.prompt_tokens,
                output: u.completion_tokens,
                cache_read: u.cache_read_tokens,
                cache_write: u.cache_write_tokens,
                ttft_ms,
                window: window as u64,
            });
        }

        let id = store.append(
            session_id,
            &NewMessage {
                reasoning: out.reasoning.clone(),
                token_count: out.usage.as_ref().map(|u| u.completion_tokens as i64),
                // Stored and replayed masked: a password typed into
                // net_connect must not sit in the session DB or ride every
                // later request; the call already ran with the real value.
                tool_calls: (!out.calls.is_empty())
                    .then(|| zerith_security::redact_json(&json!(out.calls))),
                ..NewMessage::new(Role::Assistant, out.text.clone())
            },
        )?;
        log.emit(
            "step/end",
            json!({"n": step, "message_id": id, "tool_calls": out.calls.len(),
                   "prompt_tokens": out.usage.as_ref().map(|u| u.prompt_tokens),
                   "completion_tokens": out.usage.as_ref().map(|u| u.completion_tokens)}),
        );
        last = (id, out.text.clone(), out.reasoning.clone());
        let text_loop = stuck.observe_text(&out.text);
        hist.push(
            ChatMessage::assistant(out.text, out.calls.clone())
                .with_thinking_blocks(out.thinking_blocks),
            id,
        );
        if out.calls.is_empty() && cut && !cut_calls && step < max_steps && cut_resumes < 2 {
            cut_resumes += 1;
            let note = "[Limite de saída] Sua última resposta foi cortada no limite de tokens e o                         trabalho não terminou. Não repita o que já escreveu: continue de onde parou.                         Para arquivos grandes, crie com write_file em partes (um arquivo curto e                         depois edit_file) em vez de colar tudo no texto."
                .to_string();
            let id = store.append(
                session_id,
                &NewMessage {
                    raw: Some(json!({"cut_resume": true})),
                    ..NewMessage::new(Role::User, note.clone())
                },
            )?;
            hist.push(ChatMessage::synthetic_user(note), id);
            continue;
        }
        // Gemini gave up on a tool call it could not form: nothing ran and
        // nothing was said. One more try, bounded like the output-cut resume.
        if out_empty && stop.contains("malformed") && step < max_steps && cut_resumes < 2 {
            cut_resumes += 1;
            let note = "[The previous tool call was malformed and did not run. Call the tool again with valid JSON arguments.]".to_string();
            let id = store.append(
                session_id,
                &NewMessage {
                    raw: Some(json!({"malformed_resume": true})),
                    ..NewMessage::new(Role::User, note.clone())
                },
            )?;
            hist.push(ChatMessage::synthetic_user(note), id);
            continue;
        }
        if out.calls.is_empty() {
            // The answer to the wrap-up asked one step ago: the step limit cut
            // the task, however finished the summary reads.
            if step == max_steps && max_steps > 1 {
                reason = "max_steps";
            }
            if refused {
                reason = "refused";
            }
            // Told something while the answer streamed: the turn is not over.
            if step < max_steps
                && steer(store, session_id, agent, &mut hist, log, on_event, false)? > 0
            {
                reply_now = true;
                continue;
            }
            // Background children the model never collected: the turn waits
            // for them (showing their progress) and hands the results back,
            // instead of ending with work still running unseen.
            if step < max_steps {
                let joined = subagent::join_background(session_id, cancel, || {
                    if let Some(i) = agent.inbox {
                        subagent::relay_steer(session_id, i, true);
                    }
                    subagent::flush(store, session_id, agent.tools, on_event);
                    if let (0, Some(g)) = (agent.subagents.depth, agent.approvals) {
                        for e in g.take_relayed() {
                            on_event(e);
                        }
                    }
                });
                // Stopped while waiting: the turn was stopped, not answered.
                if cancel.is_cancelled() {
                    return Err(ProviderError::Cancelled.into());
                }
                if !joined.is_empty() {
                    let text = background_report(&joined);
                    let id = store.append(
                        session_id,
                        &NewMessage {
                            raw: Some(json!({"subagents_joined": true})),
                            ..NewMessage::new(Role::User, text.clone())
                        },
                    )?;
                    log.emit(
                        "subagent/joined",
                        json!({"n": joined.len(), "message_id": id}),
                    );
                    hist.push(ChatMessage::synthetic_user(text), id);
                    continue;
                }
                // A monitor still running: the turn does not end with it
                // unseen. It waits for the next lines and hands them over;
                // a message from the person ends the wait too (the next step
                // reads it), so the chat is never stuck behind a monitor.
                if let Some(text) = agent.tools.and_then(|r| wait_monitor(r, agent, cancel)) {
                    if cancel.is_cancelled() {
                        return Err(ProviderError::Cancelled.into());
                    }
                    if text.is_empty() {
                        continue;
                    }
                    let id = store.append(
                        session_id,
                        &NewMessage {
                            raw: Some(json!({"monitor": true})),
                            ..NewMessage::new(Role::User, text.clone())
                        },
                    )?;
                    log.emit("monitor/notice", json!({"message_id": id}));
                    if let (Some(st), 0) = (ctx.settings, agent.subagents.depth) {
                        let msg: String = text.chars().take(300).collect();
                        zerith_core::hooks::notify(st, session_id, &cwd, "monitor_wake", &msg);
                    }
                    hist.push(ChatMessage::synthetic_user(text), id);
                    continue;
                }
            }
            // Edited code and checked nothing: back once to run the tests or
            // say why not (after Hermes Agent's verify-on-stop, MIT).
            if step < max_steps
                && !verify_nudged
                && ctx.settings.is_none_or(|s| s.context.verify_on_stop)
            {
                retain_existing_unverified(&cwd, &mut unverified);
            }
            if step < max_steps
                && !verify_nudged
                && !unverified.is_empty()
                && ctx.settings.is_none_or(|s| s.context.verify_on_stop)
            {
                verify_nudged = true;
                let msg = verify_nudge(
                    &unverified,
                    &crate::verify::affected_tests(&cwd, &unverified),
                );
                let id = store.append(
                    session_id,
                    &NewMessage {
                        raw: Some(json!({"tool_context": true})),
                        ..NewMessage::new(Role::User, msg.clone())
                    },
                )?;
                log.emit(
                    "verify/nudge",
                    json!({"message_id": id, "files": unverified.len()}),
                );
                hist.push(ChatMessage::synthetic_user(msg), id);
                continue;
            }
            if step < max_steps {
                if let Some(st) = ctx.settings {
                    let stop_out = run_hooks(
                        HookEvent::Stop,
                        &HookPayload {
                            session_id: session_id.to_string(),
                            cwd: cwd.clone(),
                            ..Default::default()
                        },
                        st,
                    );
                    log_hook_errors(log, HookEvent::Stop, &stop_out.errors);
                    if stop_out.blocked() {
                        let msg = stop_message(&stop_out);
                        let cid = store.append(
                            session_id,
                            &NewMessage {
                                raw: Some(json!({"hook_stop": true})),
                                ..NewMessage::new(Role::User, msg.clone())
                            },
                        )?;
                        hist.push(ChatMessage::synthetic_user(msg), cid);
                        continue;
                    }
                }
            }
            // The turn is about to end: close the inbox so a late steer is
            // refused (not acked and lost), and answer what slipped in.
            if steer(store, session_id, agent, &mut hist, log, on_event, true)? > 0
                && step < max_steps
            {
                reply_now = true;
                continue;
            }
            break;
        }

        let mut context: Vec<String> = text_loop.into_iter().collect();
        // Images `view_image` checked this step: sent as a real (non-synthetic)
        // message so the provider attaches them; only this exact text is.
        let mut images: Vec<String> = Vec::new();
        let mut i = 0;
        if cut_calls {
            for c in &out.calls {
                on_event(RunEvent::ToolCall {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    args: c.arguments.clone(),
                });
                record(store, session_id, c, CUT_CALL, &mut hist)?;
                log.emit(
                    "tool/result",
                    json!({"id": c.id, "name": c.name, "ok": false, "cut": true}),
                );
                on_event(RunEvent::ToolResult {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    ok: false,
                    output_preview: CUT_CALL.chars().take(PREVIEW_CHARS).collect(),
                });
            }
            i = out.calls.len();
        }
        while i < out.calls.len() {
            if cancel.is_cancelled() {
                // Close every open call so the stored history stays paired.
                close_cancelled(store, session_id, &out.calls[i..], &mut hist, log)?;
                return Err(ProviderError::Cancelled.into());
            }
            // Consecutive parallelizable calls form a group (stateless safe
            // tools plus target-disjoint terminal_batch/terminal_send/net_connect);
            // anything else stands alone and is a barrier.
            let j = i + pipe.plan_batch(&out.calls[i..]);
            let group = &out.calls[i..j];
            let mut prepared = Vec::with_capacity(group.len());
            for call in group {
                if cancel.is_cancelled() {
                    break;
                }
                on_event(RunEvent::ToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    args: call.arguments.clone(),
                });
                log.emit(
                    "tool/call",
                    zerith_security::redact_json(
                        &json!({"id": call.id, "name": call.name, "arguments": call.arguments}),
                    ),
                );
                // Já falhou idêntica vezes demais: não executa (nem pede
                // aprovação) e diz ao modelo para mudar de abordagem.
                if let Some(msg) = stuck.blocked(&call.name, &call.arguments) {
                    log.emit("tool/stuck", json!({"id": call.id, "name": call.name}));
                    prepared.push(crate::pipeline::Prepared {
                        inv: crate::ToolInvocation {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            args: p_args(&call.arguments),
                            session_id: session_id.to_string(),
                            cwd: cwd.clone(),
                        },
                        settled: Some(crate::pipeline::ToolOutcome::new(false, msg)),
                        rewritten_from: None,
                    });
                    continue;
                }
                let p = pipe.prepare(call, on_event);
                if let Some(from) = &p.rewritten_from {
                    log.emit(
                        "tool/rewritten",
                        json!({"id": call.id, "name": p.inv.name, "from": from, "to": p.inv.args}),
                    );
                }
                prepared.push(p);
            }
            let prepared_len = prepared.len();
            // `ask_user` blocks on the person, so the loop answers it itself,
            // on this thread, before the rest of the group runs.
            for p in prepared.iter_mut() {
                if cancel.is_cancelled() {
                    break;
                }
                if p.settled.is_none() && p.inv.name == "ask_user" {
                    let (ok, text) =
                        question::settle(agent.questions, &p.inv.args, cancel, on_event);
                    p.settled = Some(crate::pipeline::ToolOutcome::new(ok, text));
                }
                if p.settled.is_none() && p.inv.name == "sleep" {
                    let secs = p.inv.args["seconds"].as_u64().unwrap_or(60);
                    let text = sleep_until_woken(secs, agent, cancel);
                    p.settled = Some(crate::pipeline::ToolOutcome::new(true, text));
                }
                // A script's tool calls go through this same pipeline (and may
                // ask the person): it runs here, on the turn's thread.
                if p.settled.is_none() && p.inv.name == "execute_code" && pipe.core.is_some() {
                    let code = p.inv.args["code"].as_str().unwrap_or("");
                    let out = if code.trim().is_empty() {
                        crate::code_exec::Outcome {
                            ok: false,
                            output: "erro: `code` precisa ter o script Python".into(),
                        }
                    } else {
                        let mut out = crate::code_exec::run(
                            &pipe, &p.inv.id, &p.inv.cwd, code, cancel, on_event,
                        );
                        // A script that logs in to an inventory device by hand.
                        if let Some(hint) = zerith_tools::inventory_ssh_hint(code, &p.inv.cwd) {
                            out.output.push('\n');
                            out.output.push_str(&hint);
                        }
                        out
                    };
                    p.settled = Some(crate::pipeline::ToolOutcome::new(out.ok, out.output));
                }
            }
            let ran = if cancel.is_cancelled() {
                vec![None; prepared.len()]
            } else {
                pipe.run_group(&prepared, agent.max_parallel_tools.max(1), on_event)
            };
            subagent::flush(store, session_id, agent.tools, on_event);
            // ponytail: a background child's prompt is shown at the next tool
            // group; pump between stream chunks if that wait ever matters.
            if let (0, Some(g)) = (agent.subagents.depth, agent.approvals) {
                for e in g.take_relayed() {
                    on_event(e);
                }
            }
            // Commit in the model's order, whatever order they finished in.
            for ((call, p), ran) in group[..prepared_len].iter().zip(prepared).zip(ran) {
                if p.settled.is_none() && ran.is_none() && cancel.is_cancelled() {
                    record(store, session_id, call, "[cancelado]", &mut hist)?;
                    log.emit(
                        "tool/result",
                        json!({"id": call.id, "name": call.name, "ok": false, "cancelled": true}),
                    );
                    on_event(RunEvent::ToolResult {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        ok: false,
                        output_preview: "[cancelado]".into(),
                    });
                    continue;
                }
                let ran = ran.or_else(|| {
                    cancel
                        .is_cancelled()
                        .then(|| (false, "[cancelado]".to_string()))
                });
                let (mut outcome, spilled) = pipe.finish(p, ran);
                if ctx.settings.is_some_and(|s| s.token_saver.rtk_enabled) {
                    let before_bytes = outcome.output.len();
                    let compressed =
                        crate::tokensaver::compress_tool_output(&call.name, &outcome.output);
                    if compressed.saved_bytes > 0 {
                        let after_bytes = compressed.text.len();
                        // What RTK dropped stays readable: a cut `show run` or
                        // build log the model cannot get back makes it guess.
                        let kept = spilled
                            .is_none()
                            .then_some(agent.spill_dir.as_deref())
                            .flatten()
                            .and_then(|root| {
                                let p = crate::spill::spill_path(root, session_id, &call.id);
                                std::fs::create_dir_all(p.parent()?).ok()?;
                                std::fs::write(&p, &outcome.output).ok()?;
                                Some(p)
                            });
                        outcome.output = match kept {
                            Some(p) => format!(
                                "{}\n[resumido; saída completa: {}; use read_file com offset/limit ou grep]",
                                compressed.text,
                                p.display()
                            ),
                            None => compressed.text,
                        };
                        pending_rtk_tokens += compressed.saved_tokens;
                        total_saved_rtk_tokens += compressed.saved_tokens;
                        log.emit(
                            "tool/rtk",
                            json!({
                                "tool": call.name,
                                "before": before_bytes,
                                "after": after_bytes,
                                "saved_tokens": compressed.saved_tokens,
                                "filter": compressed.filter,
                            }),
                        );
                        on_event(RunEvent::TokenSaved {
                            tool: call.name.clone(),
                            before_bytes,
                            after_bytes,
                            filter: compressed.filter.map(str::to_string),
                        });
                    }
                }
                if let Some(h) = subdir_hints.as_mut().filter(|_| outcome.ok) {
                    let paths = zerith_core::subdir_hints::tool_paths(
                        &call.name,
                        &p_args(&call.arguments),
                        &cwd,
                    );
                    if let Some(text) = h.on_paths(&paths) {
                        outcome.output.push_str(&text);
                    }
                }
                // Equipamento aberto: as skills do vendor dele, da biblioteca.
                if outcome.ok && call.name == "net_connect" {
                    if let Some(note) = ctx.skills.and_then(|lib| {
                        crate::device_skills_note(lib, &outcome.output, &mut device_skills)
                    }) {
                        outcome.output.push_str(&note);
                    }
                }
                // A skill loaded mid-turn may name a tool the keywords left
                // out (gui-engineering asks for `browser`): offer it from the
                // next step on. One prompt-cache miss, then the group stays.
                // ponytail: `schema_tokens` keeps the start-of-turn size; the
                // 20% history margin absorbs a group or two.
                if outcome.ok && call.name == "skill" && !is_root_orchestrator {
                    if let Some(r) = agent.tools {
                        let added = skill_tool_defs(&r.specs(), &defs, &outcome.output);
                        if !added.is_empty() {
                            let names: Vec<String> = added.iter().map(|d| d.name.clone()).collect();
                            log.emit("turn/tools_added", json!({"by": "skill", "tools": names}));
                            remember_groups(session_id, &names);
                            defs.extend(added);
                            // Said in the result: the model sees the tool is
                            // there from the next step, by its exact name.
                            outcome.output.push_str(&format!(
                                "

[tools now available: {}]",
                                names.join(", ")
                            ));
                        }
                    }
                }
                record(store, session_id, call, &outcome.output, &mut hist)?;
                if outcome.ok || call.name == "shell" {
                    track_verification(
                        &call.name,
                        &p_args(&call.arguments),
                        &outcome.output,
                        outcome.ok,
                        &cwd,
                        &mut unverified,
                    );
                }
                if outcome.ok && call.name == "view_image" {
                    if let Some(msg) = image_message(&outcome.output) {
                        images.push(msg);
                    }
                } else if outcome.ok
                    && ((matches!(call.name.as_str(), "browser" | "desktop_inspect")
                        && p_args(&call.arguments)["action"].as_str() == Some("screenshot"))
                        || (call.name == "blender"
                            && matches!(
                                p_args(&call.arguments)["action"].as_str(),
                                Some("render_views" | "batch")
                            )))
                {
                    if let Some(msg) = outcome.output.lines().next().and_then(image_message) {
                        images.push(msg);
                    }
                }
                // "Read TASK.md and do it": the request names no subject, so
                // the skill ranking at the start found nothing. The first
                // file the model reads is the task: rank the skills on it.
                if outcome.ok && call.name == "skill" {
                    if let Some(n) = p_args(&call.arguments)["name"].as_str() {
                        loaded_skills.insert(n.to_string());
                    }
                }
                if !skill_hinted && outcome.ok && call.name == "read_file" && skill_tool {
                    if let Some(hint) = ctx.skills.and_then(|lib| {
                        crate::skill_hint(lib, &outcome.output, prompt, &loaded_skills)
                    }) {
                        skill_hinted = true;
                        context.push(hint);
                    }
                }
                // Edit, then rerun the same test: that is the fix loop, not a
                // stuck one (the detector resets on a successful edit).
                context.extend(stuck.observe(&call.name, &call.arguments, outcome.ok));
                context.extend(stuck.observe_login(&call.name, &outcome.output));
                let preview: String = outcome.output.chars().take(PREVIEW_CHARS).collect();
                log.emit(
                    "tool/result",
                    json!({"id": call.id, "name": call.name, "ok": outcome.ok,
                           "chars": outcome.output.chars().count(),
                           "spill": spilled.as_ref().map(|p| p.display().to_string()),
                           "preview": preview}),
                );
                on_event(RunEvent::ToolResult {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    ok: outcome.ok,
                    output_preview: preview,
                });
                context.extend(outcome.context);
            }
            if prepared_len < group.len() {
                close_cancelled(
                    store,
                    session_id,
                    &out.calls[i + prepared_len..],
                    &mut hist,
                    log,
                )?;
                return Err(ProviderError::Cancelled.into());
            }
            i = j;
        }
        // Lines the turn's monitors printed meanwhile: after every result of
        // the step, like any extra context, so tool pairing stays intact.
        if let Some(r) = agent.tools {
            context.extend(monitor_report(r.host().monitor_notices()));
        }
        // Steps and window spent, told once per threshold; the schemas ride
        // on every request, so they count as used.
        context.extend(turn_budget.note(step, max_steps, hist.tokens() + schema_tokens, window));
        // One request left: ask for a wrap-up instead of stopping mid-sentence.
        if step + 1 == max_steps && max_steps > 1 {
            context.push(format!(
                "[Limite] Resta 1 passo de {max_steps}. Não chame mais ferramentas: resuma o que fez, o que falta e como continuar."
            ));
        }
        // Extra context comes after every result of the step: a user message
        // between two tool results would break their pairing.
        for text in context {
            let id = store.append(
                session_id,
                &NewMessage {
                    raw: Some(json!({"tool_context": true})),
                    ..NewMessage::new(Role::User, text.clone())
                },
            )?;
            log.emit(
                "tool/context",
                json!({"message_id": id, "chars": text.chars().count()}),
            );
            hist.push(ChatMessage::synthetic_user(text), id);
        }
        for text in images {
            if active_supports_vision {
                let id = store.append(
                    session_id,
                    &NewMessage {
                        raw: Some(json!({"view_image": true})),
                        ..NewMessage::new(Role::User, text.clone())
                    },
                )?;
                log.emit("tool/image", json!({"message_id": id}));
                hist.push(ChatMessage::user(text), id);
            } else {
                let note = match vision.as_ref() {
                    Some(v) => match v.describe_images(prompt, &text, cancel) {
                        Some(desc) => {
                            log.emit(
                                "tool/vision",
                                json!({"vision_model": v.model(), "chars": desc.chars().count()}),
                            );
                            format!("[Análise visual via {}]\n{desc}", v.model())
                        }
                        None => format!(
                            "[aviso: o modelo de visão ({}) não conseguiu analisar a captura anexada]",
                            v.model()
                        ),
                    },
                    None => "[aviso: captura gerada, mas o modelo atual não tem visão nativa e nenhum Modelo de visão (fallback) está configurado em Ajustes › Delegação]".to_string(),
                };
                let id = store.append(
                    session_id,
                    &NewMessage {
                        raw: Some(json!({"tool_context": true, "vision_fallback": true})),
                        ..NewMessage::new(Role::User, note.clone())
                    },
                )?;
                hist.push(ChatMessage::synthetic_user(note), id);
            }
        }
        // Subagents that finished in this step spent tokens the parent never
        // saw: report the increase now as their own event (not Usage, which
        // the UI reads as this window's size), so a --max-budget-usd cap
        // counts them while the turn runs, not only in the final report.
        if let Some(now) = kids_saved.as_ref().and_then(|k| k.lock().ok().map(|k| *k)) {
            let d = |a: u64, b: u64| a.saturating_sub(b);
            let input = d(now.prompt, kids_reported.prompt);
            let output = d(now.completion, kids_reported.completion);
            if input + output > 0 {
                on_event(RunEvent::SubagentUsage {
                    input,
                    output,
                    cache_read: d(now.cache_read, kids_reported.cache_read),
                    cache_write: d(now.cache_write, kids_reported.cache_write),
                });
                kids_reported = now;
            }
        }
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled.into());
        }
        if step == max_steps {
            // Said out loud and stored: a turn that silently stops mid-task
            // reads as a finished one.
            let note = format!("[parado: limite de {max_steps} passos atingido]");
            on_event(RunEvent::Delta(note.clone()));
            let id = store.append(session_id, &NewMessage::new(Role::Assistant, note.clone()))?;
            last = (id, note, None);
            reason = "max_steps";
        }
    }
    // Every way out of the loop closes the inbox; what slipped in after the
    // last drain is stored (the next turn reads it), never acked and lost.
    steer(store, session_id, agent, &mut hist, log, on_event, true)?;

    // What the subagents saved and spent counts for the turn that delegated;
    // their own usage rows already hold it, so only the report adds it up.
    // `last_prompt_tokens` stays the root's: it measures this window.
    if let Some(k) = kids_saved.and_then(|k| k.lock().ok().map(|k| *k)) {
        total_saved_rtk_tokens += k.rtk;
        total_saved_ponytail_tokens += k.ponytail;
        total_saved_caveman_tokens += k.caveman;
        prompt_tokens += k.prompt;
        completion_tokens += k.completion;
        cache_read_tokens += k.cache_read;
        cache_write_tokens += k.cache_write;
    }
    on_event(RunEvent::Done {
        stored: Some(last.0),
    });
    let total_saved_tokens = total_saved_rtk_tokens
        .saturating_add(total_saved_ponytail_tokens)
        .saturating_add(total_saved_caveman_tokens);
    Ok((
        TurnReport {
            session_id: session_id.to_string(),
            message_id: last.0,
            user_message_id: Some(prompt_row_id),
            text: last.1,
            reasoning: last.2,
            prompt_tokens,
            last_prompt_tokens,
            completion_tokens,
            cache_read_tokens,
            cache_write_tokens,
            saved_rtk_tokens: total_saved_rtk_tokens,
            saved_ponytail_tokens: total_saved_ponytail_tokens,
            saved_caveman_tokens: total_saved_caveman_tokens,
            saved_tokens: total_saved_tokens,
            account_id: last_account_id,
            model_used: last_model_used,
            stop_reason: reason,
        },
        reason,
    ))
}

/// Brings the history under `budget`: prune tool bodies, then summarize the
/// oldest span, then drop whole old turns. Never fails the turn.
#[allow(clippy::too_many_arguments)]
/// Tokens of history past which the turn shrinks it. With billion-context
/// folding on the wire Zerith stays out of the way and steps in only near
/// the window's edge, where the provider would refuse the request.
fn shrink_at(window: usize, schema_tokens: usize, budget: usize, folded: bool) -> usize {
    if folded {
        (window * 95 / 100)
            .saturating_sub(schema_tokens)
            .max(budget)
    } else {
        budget
    }
}

#[allow(clippy::too_many_arguments)]
fn shrink(
    store: &Store,
    session_id: &str,
    hist: &mut History,
    budget: usize,
    summarizer: &dyn Summarizer,
    summary_failed: &mut bool,
    cancel: &Cancel,
    log: &TurnLog<'_>,
    on_event: &mut dyn FnMut(RunEvent),
    settings: Option<&zerith_core::Settings>,
    cwd: &Path,
) {
    let before = hist.tokens();
    let (deduped, demoted) = hist.cheap_passes(budget);
    if deduped + demoted > 0 {
        log.emit(
            "compaction/cheap",
            json!({"deduped": deduped, "demoted": demoted, "tokens_before": before,
                   "tokens_after": hist.tokens()}),
        );
    }
    hist.prune_tools(budget);
    let mut summary = None;
    if hist.tokens() > budget && !*summary_failed {
        let blocked = if let Some(st) = settings {
            let out = run_hooks(
                HookEvent::PreCompact,
                &HookPayload {
                    session_id: session_id.to_string(),
                    cwd: cwd.to_path_buf(),
                    subject: Some("auto".into()),
                    extra: json!({"trigger": "auto"})
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                    ..Default::default()
                },
                st,
            );
            log_hook_errors(log, HookEvent::PreCompact, &out.errors);
            if out.blocked() {
                log.emit("hook/pre_compact_blocked", json!({"reasons": out.reasons}));
                true
            } else {
                false
            }
        } else {
            false
        };
        if !blocked {
            match crate::compact::summarize_into(
                store,
                session_id,
                hist,
                budget / 2,
                summarizer,
                cancel,
                log,
                "pressure",
            ) {
                Ok(Some(r)) => {
                    on_event(RunEvent::Compacted {
                        before: r.tokens_before,
                        after: r.tokens_after,
                    });
                    summary = Some(r);
                }
                Ok(None) => {}
                // A failed summary must not fail the turn: drop instead, and do
                // not retry it on every step.
                Err(_) => *summary_failed = true,
            }
        }
    }
    let dropped = hist.drop_oldest(budget);
    if dropped > 0 {
        log.emit(
            "compaction/fallback",
            json!({"dropped_items": dropped, "tokens_before": before,
                   "tokens_after": hist.tokens()}),
        );
    }
    // The task list the model wrote may have gone with the summarized or
    // dropped turns: put the open items back once, right after (Cline
    // re-reads its list for the same reason).
    if summary.is_some() || dropped > 0 {
        if let Some(note) = open_tasks_note(store, session_id) {
            if let Ok(id) = store.append(
                session_id,
                &NewMessage {
                    raw: Some(json!({"tool_context": true})),
                    ..NewMessage::new(Role::User, note.clone())
                },
            ) {
                hist.push(ChatMessage::synthetic_user(note), id);
            }
        }
    }
    if let (Some(st), true) = (
        settings,
        deduped + demoted + dropped > 0 || summary.is_some(),
    ) {
        let done = crate::compact::CompactDone {
            trigger: "auto",
            tokens_before: before,
            tokens_after: hist.tokens(),
            deduped,
            demoted,
            dropped,
            summary: summary.as_ref(),
        };
        crate::compact::post_compact(st, log, session_id, cwd, &done);
    }
}

/// The session's unfinished tasks as one note for the model, or `None`
/// when there are none.
fn open_tasks_note(store: &Store, session_id: &str) -> Option<String> {
    use zerith_sessions::tasks::TodoStatus;
    let open: Vec<String> = store
        .todo_list(session_id)
        .ok()?
        .into_iter()
        .filter(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress))
        .map(|t| format!("- #{} [{}] {}", t.id, t.status.as_str(), t.subject))
        .collect();
    (!open.is_empty()).then(|| {
        format!(
            "[The conversation was compacted. Open tasks still on your list:\n{}\nUpdate them with task_update as you go.]",
            open.join("\n")
        )
    })
}

fn log_hook_errors(log: &TurnLog<'_>, event: HookEvent, errors: &[String]) {
    for err in errors {
        log.emit("hook/error", json!({"event": event.as_str(), "error": err}));
    }
}

fn hook_reason(out: &HookOutcome, fallback: &str) -> String {
    let parts: Vec<&str> = out
        .reasons
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        fallback.to_string()
    } else {
        parts.join("\n")
    }
}

pub(crate) fn stop_message(out: &HookOutcome) -> String {
    let parts: Vec<&str> = out
        .reasons
        .iter()
        .chain(&out.additional_context)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        "continue".to_string()
    } else {
        parts.join("\n")
    }
}

/// Room kept in the window for the model's answer (the 32k max_tokens the
/// Claude 4+ requests carry; GPT-5's 128k output is mostly unused).
const OUTPUT_RESERVE: usize = 32_000;
/// The comfort cap's floor: below this a turn summarizes its own tool output
/// before it can use it.
const MIN_COMFORT: usize = 60_000;

/// The output budget a 402 says the credit still covers (OpenRouter: "You
/// requested up to 32768 tokens, but can only afford 3391"), kept a little
/// under it. `None` when the body does not say, or too little is left to
/// answer anything.
fn affordable_tokens(body: &str) -> Option<u32> {
    let at = body.find("can only afford ")? + "can only afford ".len();
    let n: u32 = body[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()?;
    let n = n.saturating_sub(64);
    (n >= 512).then_some(n)
}

/// How long to wait before re-sending a step that failed before anything was
/// shown, or `None` to give up. Only what the HTTP layer's own retry
/// (`retry.rs`, statuses before the body) never sees: an error the server
/// put inside a 200 stream (overload, 5xx, rate limit, marked by its JSON
/// body) and a connection that dropped mid-stream.
fn step_retry_wait(e: &ProviderError, done: u32) -> Option<Duration> {
    const MAX: u32 = 3;
    const MAX_WAIT_MS: u64 = 60_000;
    if done >= MAX {
        return None;
    }
    let backoff = 2_000u64 << done; // 2, 4, 8 s
    let in_stream = |body: &str| body.starts_with("{\"error\"");
    let ms = match e {
        ProviderError::RateLimited {
            retry_after_ms,
            body,
        } if in_stream(body) => retry_after_ms.unwrap_or(backoff).min(MAX_WAIT_MS),
        ProviderError::Http { status, body } if matches!(*status, 500..=599) && in_stream(body) => {
            backoff
        }
        ProviderError::Transport(_) => backoff,
        _ => return None,
    };
    Some(Duration::from_millis(ms))
}

/// Sleeps `wait`, waking early to return false when the turn is cancelled.
fn sleep_unless_cancelled(wait: Duration, cancel: &Cancel) -> bool {
    let end = std::time::Instant::now() + wait;
    while std::time::Instant::now() < end {
        if cancel.is_cancelled() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50).min(end - std::time::Instant::now()));
    }
    !cancel.is_cancelled()
}

/// Appended to a message the person sent while the turn ran.
const STEER_HINT: &str = "

[Sent by the user while you were working. Reply to it now, in text: say where you are and what you will do about it. Do not resume the previous plan unless the user asks.]";

/// Appends what the user said while the turn ran. Returns how many messages.
fn steer(
    store: &Store,
    session_id: &str,
    agent: &AgentOptions<'_>,
    hist: &mut History,
    log: &TurnLog<'_>,
    on_event: &mut dyn FnMut(RunEvent),
    close: bool,
) -> Result<usize> {
    let Some(inbox) = agent.inbox else {
        return Ok(0);
    };
    let msgs = inbox.drain(close);
    for text in &msgs {
        let id = store.append(
            session_id,
            &NewMessage {
                raw: Some(json!({"steer": true})),
                ..NewMessage::new(Role::User, text.clone())
            },
        )?;
        log.emit(
            "user/steer",
            json!({"message_id": id, "chars": text.chars().count()}),
        );
        on_event(RunEvent::Steered { text: text.clone() });
        // A child's inbox carries notes from the runtime (orchestrator or
        // relayed person), not a real user turn: synthetic, like a monitor's.
        // The person interrupted: the model reads it as a correction to act
        // on now, not one more note while it carries on with its plan. Only
        // the request carries the hint; the stored message stays verbatim.
        hist.push(
            if agent.subagents.depth > 0 {
                ChatMessage::synthetic_user(text.clone())
            } else {
                ChatMessage::user(format!("{text}{STEER_HINT}"))
            },
            id,
        );
    }
    Ok(msgs.len())
}

/// Screenshots a tool attached that still go to the model as images; older
/// ones go as a line naming the file.
const KEEP_TOOL_IMAGES: usize = 2;

/// Every request re-sent every screenshot of the turn: the Parks ONT session
/// carried 16 (3 MB each) on each of its 42 steps. Only the last `keep`
/// image messages a tool produced stay images; earlier ones become text, so
/// the provider no longer loads them. Images the user attached are kept.
fn retire_old_tool_images(msgs: &mut [ChatMessage], keep: usize) {
    let marker = zerith_tools::IMAGE_MARKER;
    let mut seen = 0;
    for m in msgs.iter_mut().rev() {
        if m.role != zerith_providers::Role::User || !m.content.starts_with(marker) {
            continue;
        }
        seen += 1;
        if seen > keep {
            let path = m
                .content
                .split_once("](<")
                .and_then(|(_, r)| r.strip_suffix(">)"))
                .unwrap_or("");
            m.content = format!("[older screenshot, no longer attached: {path}]");
            m.synthetic = true;
        }
    }
}

/// The message that makes the provider attach a `view_image` result: only
/// the exact one-line shape the tool writes (`<marker> kind, N KB:
/// ![imagem](<path>)`), so a hook-rewritten or odd output never turns into a
/// message that loads arbitrary local files.
fn image_message(output: &str) -> Option<String> {
    let rest = output.strip_prefix(zerith_tools::IMAGE_MARKER)?;
    if output.contains('\n') {
        return None;
    }
    let at = rest.find("![imagem](<")?;
    let path = rest[at + 11..].strip_suffix(">)")?;
    if path.is_empty() || path.contains(['<', '>']) {
        return None;
    }
    Some(format!(
        "{} ![imagem](<{path}>)",
        zerith_tools::IMAGE_MARKER
    ))
}

fn p_args(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or(Value::Null)
}

/// Files whose edit has nothing to run: prose, data, config text.
fn is_prose(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    [
        ".md",
        ".markdown",
        ".mdx",
        ".rst",
        ".txt",
        ".adoc",
        ".log",
        ".csv",
        ".tsv",
        ".json",
        ".toml",
        ".yaml",
        ".yml",
        ".ini",
        ".cfg",
        ".conf",
        ".rsc",
        ".html",
        ".css",
        ".svg",
        ".png",
        ".jpg",
    ]
    .iter()
    .any(|e| name.ends_with(e))
        || matches!(
            name,
            "license" | "licence" | "notice" | "authors" | "changelog" | "codeowners"
        )
}

/// Updates the list of code files edited since the last check. A shell line
/// clears it only when [`crate::verify::is_verification`] says it checked the
/// code (a project command or an edited script, its own exit status, 0).
fn track_verification(
    tool: &str,
    args: &Value,
    output: &str,
    ok: bool,
    cwd: &std::path::Path,
    unverified: &mut Vec<String>,
) {
    match tool {
        "write_file" | "edit_file" if ok => {
            if let Some(p) = args["path"].as_str().filter(|p| !is_prose(p)) {
                if !unverified.iter().any(|u| u == p) {
                    unverified.push(p.to_string());
                }
            }
        }
        "multi_edit" if ok => {
            if let Some(p) = args["path"].as_str().filter(|p| !is_prose(p)) {
                if !unverified.iter().any(|u| u == p) {
                    unverified.push(p.to_string());
                }
            }
            if !unverified.is_empty() {
                if let Some(cmd) = args["verify_cmd"].as_str().filter(|s| !s.trim().is_empty()) {
                    if let Some(exit) = crate::verify::multi_edit_verification_exit(cmd, output) {
                        let project = crate::verify::project_root(cwd)
                            .map(|r| crate::verify::project_commands(&r))
                            .unwrap_or_default();
                        if crate::verify::is_verification(cmd, exit, &project, unverified) {
                            unverified.clear();
                        }
                    }
                }
            }
        }
        "apply_patch" if ok => {
            for l in args["patch"].as_str().unwrap_or("").lines() {
                let p = ["*** Add File: ", "*** Update File: ", "*** Move to: "]
                    .iter()
                    .find_map(|h| l.strip_prefix(h))
                    .map(str::trim);
                if let Some(p) = p.filter(|p| !is_prose(p)) {
                    if !unverified.iter().any(|u| u == p) {
                        unverified.push(p.to_string());
                    }
                }
            }
        }
        "ast_grep" if ok && output.starts_with("ast_grep rewrote ") => {
            for p in output.lines().skip(1).take_while(|l| !l.is_empty()) {
                let p = p.trim();
                if !is_prose(p) && !unverified.iter().any(|u| u == p) {
                    unverified.push(p.to_string());
                }
            }
        }
        "shell" if !unverified.is_empty() => {
            let (Some(line), Some(exit)) =
                (args["command"].as_str(), crate::verify::exit_of(output))
            else {
                return;
            };
            let project = crate::verify::project_root(cwd)
                .map(|r| crate::verify::project_commands(&r))
                .unwrap_or_default();
            if crate::verify::is_verification(line, exit, &project, unverified) {
                unverified.clear();
            }
        }
        // Diagnostics read the code itself: a check of its own.
        "lsp_diagnostics" | "diagnostics" if ok => unverified.clear(),
        "lsp" if ok && args["action"] == "diagnostics" => unverified.clear(),
        _ => {}
    }
}

/// Drops files that no longer exist on disk (e.g. temporary helper scripts
/// deleted later in the same turn) before firing verify-on-stop.
fn retain_existing_unverified(cwd: &Path, unverified: &mut Vec<String>) {
    unverified.retain(|raw| {
        let p = Path::new(raw);
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        resolved.exists()
    });
}

/// What sends the model back to verify. Shown once per turn.
fn verify_nudge(files: &[String], affected: &[String]) -> String {
    let mut list: Vec<String> = files.iter().take(8).map(|f| format!("- `{f}`")).collect();
    if files.len() > 8 {
        list.push(format!("- ... e mais {}", files.len() - 8));
    }
    // Model-facing text: English (docs/i18n-plan.md), the rest migrates later.
    let hint = if affected.is_empty() {
        String::new()
    } else {
        format!(
            "\nNarrowest tests for these files (start here, widen if they pass and the change reaches further): {}",
            affected
                .iter()
                .map(|c| format!("`{c}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "[Verificação] Você editou código neste turno e não rodou nada para conferir:\n{}{hint}\nRode agora o teste, build ou lint que cobre essa mudança (ou execute o programa), leia o resultado e corrija o que falhar. Se não for possível verificar, diga o motivo concreto em vez de dar o trabalho como pronto. Sua próxima resposta substitui a anterior para o usuário: depois de verificar, repita o relatório completo (o que fez, decisões, o que ficou de fora) com o resultado novo, não só a verificação.\n[aviso automático do Zerith, não escrito pelo usuário]",
        list.join("\n")
    )
}

/// Longest a `sleep` may wait.
pub const SLEEP_MAX_SECS: u64 = 3600;

/// `sleep`: waits without spending model turns, and wakes early when the
/// person writes, a monitor prints, or the turn is stopped. Concept after
/// Codex `sleep` (Apache-2.0) and Claude Code's wake-up idea; no code copied.
fn sleep_until_woken(secs: u64, agent: &AgentOptions<'_>, cancel: &Cancel) -> String {
    let secs = secs.clamp(1, SLEEP_MAX_SECS);
    let start = Instant::now();
    let end = start + Duration::from_secs(secs);
    let why = loop {
        if cancel.is_cancelled() {
            break "cancelado";
        }
        if agent.inbox.is_some_and(|i| i.has_pending()) {
            break "chegou mensagem do usuário";
        }
        if agent.tools.is_some_and(|r| r.host().monitors_have_news()) {
            break "um monitor tem linhas novas";
        }
        if Instant::now() >= end {
            break "tempo cumprido";
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    format!("esperou {}s de {secs}s ({why})", start.elapsed().as_secs())
}

/// Monitor notices as one context block, marked as coming from the system.
fn monitor_report(notices: Vec<String>) -> Option<String> {
    (!notices.is_empty()).then(|| {
        format!(
            "{}\n[aviso automático do Zerith, não escrito pelo usuário]",
            notices.join("\n\n")
        )
    })
}

/// Waits (up to the monitors' own deadlines) until a monitor of `tools` has
/// something new or the person writes. `Some("")` for a message (the next
/// step drains it), `None` once no monitor is left or the turn was stopped.
fn wait_monitor(
    tools: &zerith_tools::Registry,
    agent: &AgentOptions<'_>,
    cancel: &Cancel,
) -> Option<String> {
    while tools.host().monitors_pending() {
        if cancel.is_cancelled() {
            return None;
        }
        // The person wrote: stop waiting; empty means "read the inbox".
        if agent.inbox.is_some_and(|i| i.has_pending()) {
            return Some(String::new());
        }
        if let Some(r) = monitor_report(tools.host().monitor_notices()) {
            return Some(r);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    monitor_report(tools.host().monitor_notices())
}

/// What the model reads when background children finish after its answer.
fn background_report(joined: &[subagent::Joined]) -> String {
    let mut s = String::from(
        "[Os subagentes em segundo plano terminaram. Use os resultados abaixo e conclua a resposta.]",
    );
    for (id, name, r) in joined {
        match r {
            Ok(t) => s.push_str(&format!("\n\n## {id} ({name})\n{t}")),
            Err(e) => s.push_str(&format!("\n\n## {id} ({name}) falhou\n{e}")),
        }
    }
    s
}

fn record(
    store: &Store,
    session_id: &str,
    call: &ToolCall,
    output: &str,
    hist: &mut History,
) -> Result<()> {
    let id = store.append(
        session_id,
        &NewMessage {
            tool_name: Some(call.name.clone()),
            tool_calls: Some(json!({"tool_call_id": call.id})),
            ..NewMessage::new(Role::Tool, output)
        },
    )?;
    hist.push(ChatMessage::tool(call.id.clone(), output), id);
    Ok(())
}

/// A step that died after painting text keeps it: the person saw it, and a
/// conversation must not end on an unanswered prompt. Text only, no calls,
/// so replay stays paired.
fn keep_partial(
    store: &Store,
    session_id: &str,
    painted: &str,
    err: &RunError,
    log: &TurnLog<'_>,
) -> Result<()> {
    if painted.trim().is_empty() {
        return Ok(());
    }
    let why = match err {
        RunError::Provider(ProviderError::Cancelled) => "parada pelo usuário".to_string(),
        RunError::Provider(e) => zerith_providers::explain::headline(e),
        e => e.to_string(),
    };
    let text = format!("{painted}\n\n_[resposta interrompida: {why}]_");
    let id = store.append(
        session_id,
        &NewMessage {
            raw: Some(json!({"partial": true})),
            ..NewMessage::new(Role::Assistant, text)
        },
    )?;
    log.emit(
        "assistant/partial",
        json!({"message_id": id, "chars": painted.chars().count()}),
    );
    Ok(())
}

fn close_cancelled(
    store: &Store,
    session_id: &str,
    calls: &[ToolCall],
    hist: &mut History,
    log: &TurnLog<'_>,
) -> Result<()> {
    for c in calls {
        record(store, session_id, c, "[cancelado]", hist)?;
        log.emit(
            "tool/result",
            json!({"id": c.id, "name": c.name, "ok": false, "cancelled": true}),
        );
    }
    Ok(())
}

#[derive(Default)]
struct StepOut {
    text: String,
    reasoning: Option<String>,
    thinking_blocks: Vec<Value>,
    calls: Vec<ToolCall>,
    usage: Option<Usage>,
    stop_reason: Option<String>,
}

/// What the model reads instead of running a call cut by the output cap: its
/// JSON is incomplete, and running it would write half a file.
const CUT_CALL: &str = "erro: resposta cortada pelo limite de saída antes de terminar esta \
chamada; nada foi executado. Divida o conteúdo: escreva o arquivo em partes menores \
(um arquivo curto e depois edições) e chame de novo.";
/// Appended to a text answer the output cap cut short.
const CUT_TEXT: &str = "\n\n_[resposta cortada pelo limite de saída do modelo]_";

/// Fractions of the request's own size it is shrunk to, one per retry,
/// when a provider says it does not fit (opencode's steps).
const OVERFLOW_STEPS: [f64; 3] = [0.85, 0.7, 0.5];

/// A stop reason (lowercase) that is a refusal or a content filter, from any
/// provider: Claude `refusal[:category]`, OpenAI `content_filter`, Gemini
/// `SAFETY`/`RECITATION`/`BLOCKLIST`.
fn is_refusal(stop: &str) -> bool {
    [
        "refusal",
        "content_filter",
        "safety",
        "recitation",
        "blocklist",
    ]
    .iter()
    .any(|r| stop.contains(r))
}

/// Where a step Claude's safety filter refused is sent again: Claude Opus
/// 5.5 on the same account (same subscription, same provider path), or the
/// model in `routing.role_models.refusal`. Anthropic's own server-side
/// fallback ran first; this is the second chance. Other providers' content
/// filters get no retry unless `refusal` names a model.
// ponytail: one model for every category; a per-category table when a
// category keeps failing on Opus too.
fn refusal_fallback(
    settings: &zerith_core::Settings,
    refused: &GatewayOutcome<()>,
    client: &Client,
) -> Option<(Gateway, String)> {
    let spec = match settings.routing.role_models.get("refusal") {
        Some(m) if !m.trim().is_empty() => m.trim().to_string(),
        _ => {
            if !refused.model.contains("claude") {
                return None;
            }
            // `anthropic/claude-sonnet-5-5` on OpenRouter keeps its prefix.
            let prefix = refused
                .model
                .rfind('/')
                .map_or("", |i| &refused.model[..=i]);
            format!("{}:{prefix}claude-opus-5-5", refused.account_id)
        }
    };
    let bare = |m: &str| m.rsplit([':', '/']).next().unwrap_or(m).to_string();
    if bare(&spec) == bare(&refused.model) {
        return None;
    }
    let (gw, _) = crate::resolve_gateway(settings, &spec, client.config());
    (!gw.candidates.is_empty()).then_some((gw, spec))
}

pub(crate) fn default_gateway(client: &Client, model: &str) -> Gateway {
    let cfg = client.config();
    let provider = if cfg.name.trim().is_empty() {
        cfg.kind.as_str().to_string()
    } else {
        cfg.name.clone()
    };
    let account_id = cfg
        .account_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| provider.clone());
    Gateway::new(vec![RouteCandidate {
        account_id,
        provider,
        model: model.to_string(),
        config: cfg.clone(),
        priority: 0,
        quota_tokens: None,
        quota_requests: None,
        window_hours: 5,
    }])
}

fn record_failover(
    store: &Store,
    session_id: &str,
    role_kind: &str,
    cand: &RouteCandidate,
    err: &ProviderError,
    cooldown_ms: u64,
    failed: &mut Vec<Value>,
) {
    // 0 = the error is about the model, not the account (404): no cooldown
    if cooldown_ms > 0 {
        let until_ms = now_ms().saturating_add(i64::try_from(cooldown_ms).unwrap_or(i64::MAX));
        let _ = store.set_account_cooldown(&cand.account_id, until_ms, Some(&err.to_string()));
    }
    let status = if matches!(
        err,
        ProviderError::RateLimited { .. } | ProviderError::Http { status: 429, .. }
    ) {
        "rate_limited"
    } else {
        "error"
    };
    let _ = store.record_usage(&NewUsageRecord {
        session_id: Some(session_id.to_string()),
        account_id: cand.account_id.clone(),
        provider: cand.provider.clone(),
        model: cand.model.clone(),
        role_kind: role_kind.to_string(),
        prompt_tokens: 0,
        completion_tokens: 0,
        saved_rtk_tokens: 0,
        saved_ponytail_tokens: 0,
        saved_caveman_tokens: 0,
        saved_tokens: 0,
        status: status.to_string(),
        latency_ms: 0,
        ..NewUsageRecord::default()
    });
    failed.push(json!({
        "mode": "gateway_failover",
        "account": cand.account_id,
        "model": cand.model,
        "error": err.to_string(),
    }));
}

fn apply_stream_event(
    event: StreamEvent,
    out: &mut StepOut,
    painted: &mut bool,
    on_event: &mut dyn FnMut(RunEvent),
) {
    match event {
        StreamEvent::Delta(t) => {
            *painted = true;
            out.text.push_str(&t);
            on_event(RunEvent::Delta(t));
        }
        StreamEvent::Reasoning(r) => {
            *painted = true;
            out.reasoning.get_or_insert_with(String::new).push_str(&r);
            on_event(RunEvent::Reasoning(r));
        }
        StreamEvent::ThinkingBlocks(b) => out.thinking_blocks = b,
        StreamEvent::ToolCalls(c) => out.calls = c,
        // A trailing chunk without usage must not erase earlier counts.
        StreamEvent::Done { usage, stop_reason } => {
            if usage.is_some() {
                out.usage = usage;
            }
            if stop_reason.is_some() {
                out.stop_reason = stop_reason;
            }
        }
    }
}

/// Runs a single candidate preserving detailed `assistant/attempt` diagnostics
/// when streaming falls back to blocking `complete` on HTTP 400.
/// The only account is never cooled down (cooldown 0 below): with nothing to
/// fail over to, a cooldown just refuses the next turns unsent.
#[allow(clippy::too_many_arguments)]
fn request_single(
    store: &Store,
    gateway: &Gateway,
    cand: &RouteCandidate,
    session_id: &str,
    role_kind: &str,
    req: &ChatRequest,
    cancel: &Cancel,
    on_event: &mut dyn FnMut(RunEvent),
    failed: &mut Vec<Value>,
) -> Result<(StepOut, GatewayOutcome<()>)> {
    if cancel.is_cancelled() {
        return Err(ProviderError::Cancelled.into());
    }
    // The only account: a cooldown would refuse the request without sending
    // it, and blame a rate limit that may never have happened. Only the quota
    // the user set still holds; the real error of each attempt is shown.
    let over_quota = store
        .account_window_stats(&cand.account_id, cand.window_hours)
        .is_ok_and(|s| {
            cand.quota_tokens.is_some_and(|q| s.total_tokens >= q)
                || cand.quota_requests.is_some_and(|q| s.requests >= q)
        });
    if over_quota {
        return Err(ProviderError::RateLimited {
            retry_after_ms: None,
            body: format!(
                "a conta {} atingiu a cota configurada para a janela de {} h",
                cand.account_id, cand.window_hours
            ),
        }
        .into());
    }

    let started = Instant::now();
    let mut cfg = cand.config.clone();
    cfg.account_id = Some(cand.account_id.clone());
    let mut cand_client = match Client::new(cfg) {
        Ok(c) => c,
        Err(err) => {
            if is_failover_error(&err) {
                record_failover(store, session_id, role_kind, cand, &err, 0, failed);
            }
            return Err(err.into());
        }
    };
    if let Some(retry) = gateway.final_retry {
        cand_client = cand_client.with_retry(retry);
    }

    let mut cand_req = req.clone();
    cand_req.model = cand.model.clone();

    let mut out = StepOut::default();
    let mut painted = false;
    let streamed = cand_client.stream(&cand_req, cancel, |event| {
        apply_stream_event(event, &mut out, &mut painted, on_event);
    });
    let Err(e) = streamed else {
        return Ok((
            out,
            GatewayOutcome {
                value: (),
                account_id: cand.account_id.clone(),
                provider: cand.provider.clone(),
                model: cand.model.clone(),
                latency_ms: started.elapsed().as_millis() as u64,
                attempts: 1,
            },
        ));
    };

    if !matches!(e, ProviderError::Cancelled) {
        failed.push(json!({
            "mode": "stream",
            "error": e.to_string(),
            "partial": out.text.chars().take(ATTEMPT_CHARS).collect::<String>(),
            "partial_chars": out.text.chars().count(),
        }));
    }
    if painted
        || !matches!(e, ProviderError::Http { status: 400, .. })
        || zerith_providers::is_context_overflow(&e)
    {
        if !painted && is_failover_error(&e) {
            record_failover(store, session_id, role_kind, cand, &e, 0, failed);
        }
        return Err(e.into());
    }

    let c = match cand_client.complete(&cand_req, cancel) {
        Ok(c) => c,
        Err(e2) => {
            if !matches!(e2, ProviderError::Cancelled) {
                failed.push(json!({"mode": "complete", "error": e2.to_string()}));
            }
            if is_failover_error(&e2) {
                record_failover(store, session_id, role_kind, cand, &e2, 0, failed);
            }
            return Err(e2.into());
        }
    };
    if let Some(r) = &c.reasoning {
        on_event(RunEvent::Reasoning(r.clone()));
    }
    if !c.text.is_empty() {
        on_event(RunEvent::Delta(c.text.clone()));
    }
    Ok((
        StepOut {
            text: c.text,
            reasoning: c.reasoning,
            thinking_blocks: c.thinking_blocks,
            calls: c.tool_calls,
            usage: c.usage,
            stop_reason: c.finish_reason,
        },
        GatewayOutcome {
            value: (),
            account_id: cand.account_id.clone(),
            provider: cand.provider.clone(),
            model: cand.model.clone(),
            latency_ms: started.elapsed().as_millis() as u64,
            attempts: 1,
        },
    ))
}

#[derive(Default, Clone, Copy)]
struct StepSavings {
    ponytail: u64,
    caveman: u64,
}

/// One model request routed through the local [`Gateway`].
///
/// Streaming runs first; HTTP 400 falls back once to blocking completion.
/// Multi-account failover, cooldowns, and usage telemetry are recorded per
/// attempt against `store`.
#[allow(clippy::too_many_arguments)]
fn request(
    store: &Store,
    gateway: &Gateway,
    ctx: TurnContext<'_>,
    agent: &AgentOptions<'_>,
    session_id: &str,
    step: usize,
    req: &ChatRequest,
    cancel: &Cancel,
    on_event: &mut dyn FnMut(RunEvent),
    log: &TurnLog<'_>,
    failed: &mut Vec<Value>,
    pending_rtk_tokens: &mut u64,
) -> Result<(StepOut, GatewayOutcome<()>, u64, StepSavings)> {
    let role_kind = if agent.subagents.depth > 0 {
        "subagent"
    } else {
        "main"
    };

    let req_started = Instant::now();
    let mut first_token_ms: Option<u64> = None;
    let mut record_ev = |event: StreamEvent,
                         out: &mut StepOut,
                         painted: &mut bool,
                         on_event: &mut dyn FnMut(RunEvent)| {
        if first_token_ms.is_none()
            && matches!(
                event,
                StreamEvent::Delta(_) | StreamEvent::Reasoning(_) | StreamEvent::ToolCalls(_)
            )
        {
            first_token_ms = Some(req_started.elapsed().as_millis() as u64);
        }
        apply_stream_event(event, out, painted, on_event);
    };

    let (out, gw_outcome) = if gateway.candidates.len() == 1 {
        let cand = &gateway.candidates[0];
        let (out, outcome) = request_single(
            store,
            gateway,
            cand,
            session_id,
            role_kind,
            req,
            cancel,
            &mut |e| {
                if first_token_ms.is_none()
                    && matches!(e, RunEvent::Delta(_) | RunEvent::Reasoning(_))
                {
                    first_token_ms = Some(req_started.elapsed().as_millis() as u64);
                }
                on_event(e);
            },
            failed,
        )?;
        (out, outcome)
    } else {
        let mut out = StepOut::default();
        let mut painted = false;
        let gw_outcome = gateway.stream_with(
            req,
            cancel,
            |cand| {
                store
                    .is_account_available(
                        &cand.account_id,
                        cand.window_hours,
                        cand.quota_tokens,
                        cand.quota_requests,
                    )
                    .unwrap_or(true)
            },
            |cand, err, cooldown_ms| {
                record_failover(store, session_id, role_kind, cand, err, cooldown_ms, failed);
            },
            |event| record_ev(event, &mut out, &mut painted, on_event),
        )?;
        (out, gw_outcome)
    };
    let ttft_ms = first_token_ms.unwrap_or(gw_outcome.latency_ms);

    on_event(RunEvent::Route {
        account_id: gw_outcome.account_id.clone(),
        provider: gw_outcome.provider.clone(),
        model: gw_outcome.model.clone(),
        attempts: gw_outcome.attempts,
    });
    if ctx.settings.is_some() || gw_outcome.attempts > 1 {
        log.emit(
            "step/route",
            json!({
                "step": step,
                "account": gw_outcome.account_id,
                "provider": gw_outcome.provider,
                "model": gw_outcome.model,
                "attempts": gw_outcome.attempts,
                "latency_ms": gw_outcome.latency_ms,
                "ttft_ms": ttft_ms,
            }),
        );
    }

    let (prompt_tokens, completion_tokens, cache_read_tokens, cache_write_tokens) = out
        .usage
        .as_ref()
        .map(|u| {
            (
                u.prompt_tokens,
                u.completion_tokens,
                u.cache_read_tokens,
                u.cache_write_tokens,
            )
        })
        .unwrap_or((0, 0, 0, 0));
    let tool_args_bytes: usize = out.calls.iter().map(|c| c.arguments.len()).sum();
    let step_rtk = std::mem::take(pending_rtk_tokens);
    let (step_ponytail, step_caveman) = match ctx.settings {
        Some(st) => (
            crate::tokensaver::estimate_ponytail_saved_tokens(
                st.token_saver.ponytail,
                &out.text,
                tool_args_bytes,
                completion_tokens,
            ),
            crate::tokensaver::estimate_caveman_saved_tokens(
                st.token_saver.caveman,
                &out.text,
                completion_tokens,
            ),
        ),
        None => (0, 0),
    };
    let step_saved_tokens = step_rtk
        .saturating_add(step_ponytail)
        .saturating_add(step_caveman);

    let _ = store.record_usage(&NewUsageRecord {
        session_id: Some(session_id.to_string()),
        account_id: gw_outcome.account_id.clone(),
        provider: gw_outcome.provider.clone(),
        model: gw_outcome.model.clone(),
        role_kind: role_kind.to_string(),
        prompt_tokens,
        completion_tokens,
        cache_read_tokens,
        cache_write_tokens,
        saved_rtk_tokens: step_rtk,
        saved_ponytail_tokens: step_ponytail,
        saved_caveman_tokens: step_caveman,
        saved_tokens: step_saved_tokens,
        status: "ok".to_string(),
        latency_ms: gw_outcome.latency_ms,
        ttft_ms,
    });

    Ok((
        out,
        gw_outcome,
        ttft_ms,
        StepSavings {
            ponytail: step_ponytail,
            caveman: step_caveman,
        },
    ))
}

/// The rules the orchestrator root reads each turn: what it may touch and
/// how to hand work to its executors.
fn orchestrator_block(model: &str, exec_label: &str) -> String {
    format!(
    "# Modo Orquestrador Ativo (Pensamento: `{model}` → Execução: `{exec_label}`)\n\
     Você é o **Modelo de Pensamento (Arquiteto/Orquestrador)**. Você tem acesso direto somente-leitura (`list_dir`, `read_file`, `grep`, `glob`, `repo_map`, `lsp`, `diagnostics`, `view_image`, `web_search`, `web_fetch`, `skill`, `net_inventory`, `net_audit`, `net_zabbix`, `net_grafana`) para inspecionar o projeto antes de agir; as ferramentas de mutação e execução (`shell`, `edit_file`, `write_file`, `multi_edit`, `net_connect`, `terminal_batch`) rodam nos subagentes executores (**`{exec_label}`**).\n\
     Regras obrigatórias de segurança e fluxo:\n\
     1. **Inspecione antes de delegar:** Use `list_dir`/`read_file` para verificar se já existem arquivos do usuário no destino. NUNCA mande sobrescrever um arquivo existente sem antes ler o atual e pedir ao Executor para preservá-lo/fazer backup ou editar incrementalmente.\n\
     2. **Delegue o objetivo, não o conteúdo:** Chame `agent` (`\"executor\"`, `\"explore\"`, etc.) com um `prompt` autossuficiente que diga o que fazer, quais arquivos ler, as regras e como saber que terminou (ex.: o comando de teste que deve passar). NÃO escreva no prompt o código, o documento ou o diagnóstico prontos: o executor lê os arquivos e escreve. Pensar tudo aqui e ditar gasta sua saída inteira e o executor só copia. Para tarefas independentes, dispare em paralelo.\n\
     3. **Abrir apps GUI ou servidores contínuos:** Instrua explicitamente o Executor a chamar `shell` com `run_in_background: true` **uma única vez** e encerrar sem esperar nem repetir.\n\
     4. **Audite e Conclua:** Revise o resultado do subagente, atualize `task_update` e entregue uma resposta clara ao usuário."
    )
}

/// Tools the root Thinking/Brain model retains in Strict Orchestrator Mode.
/// All operational execution tools (`shell`, `edit_file`, `write_file`,
/// `net_connect`, `terminal_batch`, `net_broadcast`, `read_file`, `grep`, etc.)
/// remain bound in the subagent runtime (`rt.base`) so the Executor model gets
/// 100% of them, while the Brain model is physically restricted to planning,
/// inventory lookup, skill reading, and dispatching `agent`.
pub(crate) fn is_orchestrator_root_tool(name: &str) -> bool {
    matches!(
        name,
        "agent"
            | "agent_manage"
            | "read_file"
            | "list_dir"
            | "glob"
            | "grep"
            | "repo_map"
            | "lsp"
            | "diagnostics"
            | "view_image"
            | "web_search"
            | "web_fetch"
            | "task_plan"
            | "task_create"
            | "task_update"
            | "task_list"
            | "task_get"
            | "ask_user"
            | "skill"
            | "skill_search"
            | "memory"
            | "session_search"
            | "net_inventory"
            | "net_audit"
            | "net_zabbix"
            | "net_grafana"
            | "workflow_list"
            | "channel_list"
            | "enter_plan_mode"
            | "exit_plan_mode"
            | "generate_image"
            | "generate_video"
    )
}

/// The filtered group a tool belongs to (see [`should_include_tool_schema`]);
/// `None` for tools offered on every turn.
pub(crate) fn tool_group(name: &str) -> Option<&'static str> {
    if name.starts_with("net_") || name.starts_with("terminal_") || name == "serial_ports" {
        Some("rede")
    } else if name == "blender" {
        Some("blender")
    } else if name == "browser" || name.starts_with("browser_") {
        Some("browser")
    } else if name == "desktop_inspect" {
        Some("desktop")
    } else if name == "lsp" || name.starts_with("lsp_") {
        Some("lsp")
    } else if name.starts_with("workflow_") || name == "channel_list" {
        Some("workflows")
    } else if matches!(
        name,
        "generate_image" | "generate_video" | "image_generate" | "tts_speak" | "audio_transcribe"
    ) {
        Some("midia")
    } else if matches!(name, "create_skill" | "create_agent" | "delete_ai_item") {
        Some("autoria")
    } else {
        None
    }
}

/// The gated tools (see [`tool_group`]) a loaded skill's text names by their
/// exact name (`browser{...}`, `net_backup`) that `offered` lacks. The name
/// and not the group keywords: a GUI skill saying "console" must not bring
/// the network group.
fn skill_tool_defs(
    specs: &[&zerith_tools::ToolSpec],
    offered: &[ToolDef],
    text: &str,
) -> Vec<ToolDef> {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let names = |name: &str| {
        text.match_indices(name).any(|(i, _)| {
            !text[..i].chars().next_back().is_some_and(ident)
                && !text[i + name.len()..].chars().next().is_some_and(ident)
        })
    };
    specs
        .iter()
        .filter(|s| {
            tool_group(&s.name).is_some()
                && !s.source.starts_with(zerith_tools::DEFERRED_SOURCE)
                && !s.source.starts_with(zerith_tools::ALIAS_SOURCE)
                && !offered.iter().any(|d| d.name == s.name)
                && names(&s.name)
        })
        .map(|s| ToolDef {
            name: s.name.clone(),
            description: s.description.clone(),
            parameters: s.parameters.clone(),
        })
        .collect()
}

/// Compact excerpt of the last few prior user/assistant turns for auxiliary
/// `"auto"` effort scoring (never includes the current prompt itself).
fn recent_turn_summary(rows: &[zerith_sessions::Message]) -> String {
    let prior = rows.len().saturating_sub(1);
    let mut parts: Vec<String> = rows[..prior]
        .iter()
        .rev()
        .filter(|r| matches!(r.role, Role::User | Role::Assistant))
        .filter(|r| !r.content.trim().is_empty())
        .take(3)
        .map(|r| {
            let role = match r.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                _ => "msg",
            };
            let snippet: String = r.content.trim().chars().take(160).collect();
            format!("{role}: {snippet}")
        })
        .collect();
    parts.reverse();
    parts.join("\n")
}

/// Groups offered once in a session, by session id: a group stays for the
/// rest of the conversation, so the tool list does not change between turns
/// (and the prompt cache with it) and a device session never loses its
/// tools mid-operation because the last lines stopped saying "ssh".
/// ponytail: a few bytes per session, never pruned; after a restart the
/// history query in `sticky_groups` recovers the groups whose tools were used.
static STICKY_GROUPS: Mutex<Option<HashMap<String, HashSet<&'static str>>>> = Mutex::new(None);

/// The groups this turn must offer whatever the keywords say: those already
/// offered in the session (this process), those whose tools the session
/// ever used (any process: the history says), the network group while the
/// session has a terminal open, and the network group when `probe` names a
/// device, host, client or site of the inventory.
fn sticky_groups(
    store: &Store,
    session_id: &str,
    probe: &str,
    devices: &[zerith_tools::network::DeviceEntry],
) -> HashSet<&'static str> {
    let mut out: HashSet<&'static str> = STICKY_GROUPS
        .lock()
        .ok()
        .and_then(|m| m.as_ref()?.get(session_id).cloned())
        .unwrap_or_default();
    if let Ok(mut st) = store.conn().prepare(
        "SELECT DISTINCT tool_name FROM messages WHERE session_id = ?1 AND tool_name IS NOT NULL",
    ) {
        if let Ok(rows) = st.query_map([session_id], |r| r.get::<_, String>(0)) {
            out.extend(rows.flatten().filter_map(|n| tool_group(&n)));
        }
    }
    if zerith_tools::terminal_open_for(session_id) || inventory_mentioned(devices, probe) {
        out.insert("rede");
    }
    out
}

/// Remembers the groups offered this turn (see [`STICKY_GROUPS`]).
fn remember_groups(session_id: &str, names: &[String]) {
    let groups: HashSet<&'static str> = names.iter().filter_map(|n| tool_group(n)).collect();
    if groups.is_empty() {
        return;
    }
    if let Ok(mut m) = STICKY_GROUPS.lock() {
        m.get_or_insert_with(HashMap::new)
            .entry(session_id.to_string())
            .or_default()
            .extend(groups);
    }
}

/// Whether `text_lower` names a device, host, client or site of the
/// inventory ("olha o core-01 da TelecomSul"). Names shorter than 3
/// characters are skipped: "pe" would match half the language.
fn inventory_mentioned(devices: &[zerith_tools::network::DeviceEntry], text_lower: &str) -> bool {
    devices.iter().any(|d| {
        [
            Some(d.name.as_str()),
            Some(d.host.as_str()),
            d.client.as_deref(),
            d.site.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(|s| s.trim().to_lowercase())
        .any(|s| s.chars().count() >= 3 && text_lower.contains(&s))
    })
}

/// Contextual tool-schema filter for large built-in registries (> 20 tools).
/// Keeps all core file, shell, task, subagent, skill, memory, diagnostics,
/// terminal, and network tools on every turn, and only includes bulky niche
/// schemas (`browser_*`, `lsp_*`, media generation, skill/agent authoring)
/// when the prompt or recent conversation mentions them.
pub(crate) fn should_include_tool_schema(name: &str, context_lower: &str) -> bool {
    // Network/terminal tools: ~3.8k tokens of schema, useless while coding.
    // Any sign of a device, a client network or a live session brings them.
    if name.starts_with("net_") || name.starts_with("terminal_") || name == "serial_ports" {
        return [
            "ssh",
            "telnet",
            "serial",
            "console",
            "roteador",
            "router",
            "switch",
            "olt",
            "onu",
            "mikrotik",
            "routeros",
            "huawei",
            "cisco",
            "juniper",
            "zte",
            "fiberhome",
            "parks",
            "vsol",
            "fortigate",
            "ubiquiti",
            "proxmox",
            "pve",
            "bgp",
            "ospf",
            "mpls",
            "vlan",
            "pppoe",
            "cgnat",
            "gpon",
            "equipamento",
            "inventário",
            "inventario",
            "vpn",
            "wireguard",
            "rede do",
            "ping",
            "traceroute",
            "mtr",
            "latência",
            "latencia",
            "perda de pacote",
            "net_",
            "terminal_",
            "term-",
            "vm ",
            "máquina virtual",
            "noc",
            "zabbix",
            "grafana",
            "snmp",
            "netflow",
            "datacom",
            "dmos",
            "dmswitch",
            "asr",
            "asr1001",
            "ios-xe",
            "iosxe",
            "qfp",
            "copp",
            "airos",
            "airmax",
            "uisp",
            "unifi",
            "eaps",
            "erps",
            "qinq",
            "topologia",
            "topology",
            "conntrack",
            "systemd",
            "firewall",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw))
            || (name == "net_grafana"
                && ["dashboard", "painel"]
                    .iter()
                    .any(|kw| context_lower.contains(kw)));
    }
    if name == "blender" {
        return [
            "blender",
            "bpy",
            "bmesh",
            "3d",
            "stl",
            "3mf",
            "glb",
            "gltf",
            "fbx",
            "cad",
            "mesh",
            "malha",
            "modelagem",
            "peça",
            "peca",
            "impressão 3d",
            "impressao 3d",
            "manifold",
            "render",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if name == "desktop_inspect" {
        return [
            "desktop_inspect",
            "tela",
            "screen",
            "janela",
            "window",
            "gui",
            "tkinter",
            "pyqt",
            "pyside",
            "wpf",
            "winforms",
            "tauri",
            "electron",
            "qt",
            "gtk",
            "flutter",
            "avalonia",
            "instalador",
            "nsis",
            "tray",
            "bandeja",
            "desktop",
            "print",
            "screenshot",
            "captura",
            "dialog",
            "diálogo",
            "dialogo",
            "modal",
            "messagebox",
            "travou",
            "interface",
            ".exe",
            "pyinstaller",
            "programa",
            "aplicativo",
            "abra o",
            "abrir o",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if name == "browser" || name.starts_with("browser_") {
        return [
            "browser",
            "navegador",
            "site",
            "página",
            "pagina",
            "web",
            "http://",
            "https://",
            "click",
            "clicar",
            "clique",
            "screenshot",
            "chrome",
            "kitesurf",
            "playwright",
            "painel",
            "dashboard",
            "grafana",
            "browser_",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if name == "lsp" || name.starts_with("lsp_") {
        return [
            "lsp",
            "definição",
            "definicao",
            "definition",
            "referência",
            "referencia",
            "references",
            "símbolo",
            "simbolo",
            "symbol",
            "hover",
            ".rs",
            ".ts",
            ".tsx",
            ".py",
            ".go",
            "struct ",
            "trait ",
            "impl ",
            "fn ",
            "class ",
            "function",
            "refator",
            "compil",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if matches!(
        name,
        "generate_image" | "generate_video" | "image_generate" | "tts_speak" | "audio_transcribe"
    ) {
        return [
            "imagem",
            "image",
            "vídeo",
            "video",
            "desenh",
            "ilustr",
            "foto",
            "banner",
            "logo",
            "poster",
            "pôster",
            "thumbnail",
            "miniatura",
            "animaç",
            "animac",
            "gerar imagem",
            "gerar vídeo",
            "gerar video",
            "generate_image",
            "generate_video",
            "image_generate",
            "tts",
            "voz",
            "falar",
            "narrar",
            "áudio",
            "audio",
            "transcrev",
            "whisper",
            ".mp3",
            ".wav",
            ".ogg",
            ".m4a",
            ".flac",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if matches!(name, "create_skill" | "create_agent" | "delete_ai_item") {
        return [
            "criar skill",
            "crie uma skill",
            "nova skill",
            "salvar skill",
            "create_skill",
            "criar agente",
            "crie um agente",
            "novo agente",
            "create_agent",
            "delete_ai_item",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if matches!(
        name,
        "workflow_list"
            | "channel_list"
            | "workflow_create_or_update"
            | "workflow_toggle"
            | "workflow_delete"
            | "workflow_run"
    ) {
        return [
            "workflow",
            "automação",
            "automacao",
            "automatiz",
            "automate",
            "fluxo",
            "rotina",
            "routine",
            "schedule",
            "agend",
            "cron",
            "whatsapp",
            "evolution",
            "waha",
            "telegram",
            "discord",
            "slack",
            "webhook",
            "alerta",
            "notifica",
            "relatório",
            "relatorio",
            "monitor",
            "channel_list",
            "workflow_",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    true
}

#[cfg(test)]
mod sticky_group_tests {
    use super::*;
    use zerith_sessions::SessionSource;
    use zerith_tools::network::DeviceEntry;

    fn device() -> DeviceEntry {
        DeviceEntry {
            name: "core-01".into(),
            client: Some("TelecomSul".into()),
            host: "10.20.0.1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_network_group_comes_from_the_inventory_history_and_stays() {
        let store = Store::open_in_memory().unwrap();
        let sid = store.create_session("t", SessionSource::Native).unwrap().id;
        let devices = [device()];
        let wants = |probe: &str| sticky_groups(&store, &sid, probe, &devices).contains("rede");

        // No keyword of the list, but the inventory names the device/client.
        let probe = "olha o core-01 da telecomsul";
        assert!(!should_include_tool_schema("net_connect", probe));
        assert!(wants(probe));
        assert!(wants("e o 10.20.0.1?"));
        assert!(!wants("corrija os testes do parser"));
        assert!(!inventory_mentioned(
            &[DeviceEntry {
                name: "pe".into(),
                ..Default::default()
            }],
            "pede um café"
        ));

        // A session that used a terminal tool keeps the group (any process).
        store
            .append(
                &sid,
                &NewMessage {
                    tool_name: Some("terminal_send".into()),
                    ..NewMessage::new(Role::Tool, "ok")
                },
            )
            .unwrap();
        assert!(wants("agora corrija os testes do parser"));

        // Once offered in a session, a group stays (browser here).
        let other = store.create_session("u", SessionSource::Native).unwrap().id;
        let groups = |p: &str| sticky_groups(&store, &other, p, &[]);
        assert!(!groups("resuma o readme").contains("browser"));
        remember_groups(&other, &["browser_open".into(), "read_file".into()]);
        let g = groups("resuma o readme");
        assert!(g.contains("browser") && !g.contains("rede"), "{g:?}");
        assert_eq!(tool_group("workflow_run"), Some("workflows"));
        assert_eq!(tool_group("lsp"), Some("lsp"));
        assert_eq!(tool_group("lsp_hover"), Some("lsp"));
        assert_eq!(tool_group("generate_image"), Some("midia"));
        assert_eq!(tool_group("generate_video"), Some("midia"));
        assert_eq!(tool_group("shell"), None);

        // A loaded skill brings the gated tools it names, by exact name only.
        let reg = Registry::new();
        let specs = reg.specs();
        let body = "Rode `browser{action: \"eval\"}` e cheque o `console`; nada de browser_like.";
        let added: Vec<String> = skill_tool_defs(&specs, &[], body)
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(added, ["browser"], "{added:?}");
        let have = [ToolDef {
            name: "browser".into(),
            description: String::new(),
            parameters: json!({}),
        }];
        assert!(skill_tool_defs(&specs, &have, body).is_empty());
        assert!(skill_tool_defs(&specs, &[], "use o shell e read_file").is_empty());

        // Once media tools are offered in a session, "midia" stays sticky.
        let media_sid = store.create_session("m", SessionSource::Native).unwrap().id;
        assert!(!sticky_groups(&store, &media_sid, "corrija o bug", &[]).contains("midia"));
        remember_groups(&media_sid, &["generate_image".into()]);
        assert!(sticky_groups(&store, &media_sid, "corrija o bug", &[]).contains("midia"));
    }
}

#[cfg(test)]
mod shrink_tests {
    use super::shrink_at;

    #[test]
    fn with_billion_context_zerith_only_shrinks_near_the_edge() {
        // 1M window, 20k of tool schemas, the usual 80% budget.
        let budget = 1_000_000 * 8 / 10 - 20_000;
        assert_eq!(shrink_at(1_000_000, 20_000, budget, false), budget);
        assert_eq!(shrink_at(1_000_000, 20_000, budget, true), 930_000);
        // Never below the normal budget, even when the schemas eat the window.
        assert_eq!(shrink_at(100_000, 90_000, 25_000, true), 25_000);
    }
}

#[cfg(test)]
mod approval_grant_tests {
    use super::*;

    /// A message wakes `sleep` early and is not lost: the next drain still
    /// returns it, in order.
    #[test]
    fn sleep_wakes_on_a_message_and_keeps_it() {
        let (tx, rx) = inbox_channel();
        let agent = AgentOptions {
            inbox: Some(&rx),
            ..AgentOptions::default()
        };
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            tx.send("pare e veja o log");
            tx
        });
        let started = Instant::now();
        let text = sleep_until_woken(30, &agent, &Cancel::default());
        assert!(started.elapsed() < Duration::from_secs(5), "woke early");
        assert!(text.contains("mensagem do usuário"), "{text}");
        let _tx = sender.join().unwrap();
        assert_eq!(rx.drain(false), vec!["pare e veja o log".to_string()]);
        // Time runs out when nothing happens; a stop ends it at once.
        let quiet = AgentOptions::default();
        assert!(sleep_until_woken(1, &quiet, &Cancel::default()).contains("tempo cumprido"));
        let c = Cancel::default();
        c.cancel();
        assert!(sleep_until_woken(30, &quiet, &c).contains("cancelado"));
    }

    /// Only the exact line `view_image` writes becomes an attaching message.
    #[test]
    fn only_the_view_image_line_becomes_an_image_message() {
        let m = zerith_tools::IMAGE_MARKER;
        assert_eq!(
            image_message(&format!("{m} png, 3 KB: ![imagem](<C:/x/a.png>)")),
            Some(format!("{m} ![imagem](<C:/x/a.png>)"))
        );
        assert_eq!(image_message("![imagem](<C:/x/a.png>)"), None, "no marker");
        assert_eq!(
            image_message(&format!("{m} png, 3 KB: ![imagem](<a.png>)\n![b](<c.png>)")),
            None,
            "one line only"
        );
        assert_eq!(image_message(&format!("{m} x: ![imagem](<a<b.png>)")), None);
    }

    /// The last two tool screenshots stay images; older ones become a line,
    /// and an image the user attached is never touched.
    #[test]
    fn only_the_latest_tool_screenshots_stay_attached() {
        let m = zerith_tools::IMAGE_MARKER;
        let shot = |n: u8| ChatMessage::user(format!("{m} ![imagem](<C:/s/{n}.png>)"));
        let mut msgs = vec![
            ChatMessage::user("veja ![print](<C:/u/meu.png>)"),
            shot(1),
            shot(2),
            ChatMessage::synthetic_user("ok"),
            shot(3),
        ];
        retire_old_tool_images(&mut msgs, 2);
        assert_eq!(msgs[0].content, "veja ![print](<C:/u/meu.png>)");
        assert_eq!(
            msgs[1].content,
            "[older screenshot, no longer attached: C:/s/1.png]"
        );
        assert!(msgs[1].synthetic);
        assert!(msgs[2].content.starts_with(m) && !msgs[2].synthetic);
        assert!(msgs[4].content.starts_with(m));
    }

    /// `monitor` runs a shell command: the grant the user gave `shell` for
    /// `git status *` covers it, and one given to the monitor covers shell.
    #[test]
    fn a_monitor_shares_the_shell_grant() {
        assert_eq!(
            approval_grant_key("monitor", &json!({"command": "git status -s"})),
            approval_grant_key("shell", &json!({"command": "git status -s"}))
        );
        assert_ne!(
            approval_grant_key("monitor", &json!({"command": "git status && rm -rf /"})),
            approval_grant_key("monitor", &json!({"command": "git status"}))
        );
    }

    #[test]
    fn shell_prefix_scopes_simple_commands_and_isolates_chained_ones() {
        assert_eq!(
            approval_grant_key("shell", &json!({"command": "git status -s"})),
            "shell:prefix:git status *"
        );
        assert_eq!(
            approval_grant_key("shell", &json!({"command": "cargo test --lib"})),
            "shell:prefix:cargo test *"
        );
        assert_eq!(
            approval_grant_key("shell", &json!({"command": "ping -c 4 8.8.8.8"})),
            "shell:prefix:ping *"
        );
        assert_eq!(
            approval_grant_key("shell", &json!({"command": "git status && rm -rf /"})),
            "shell:exact:git status && rm -rf /"
        );
        assert_eq!(
            approval_grant_key("shell", &json!({"command": "ls | xargs rm"})),
            "shell:exact:ls | xargs rm"
        );
        // An interpreter is granted per script or module, never as a whole:
        // `python manage.py test` covers `python manage.py migrate`, while
        // inline code stays exact.
        for (cmd, key) in [
            ("python manage.py test", "shell:prefix:python manage.py *"),
            ("node x.js --port 3", "shell:prefix:node x.js *"),
            ("python -m pytest -q", "shell:prefix:python -m pytest *"),
        ] {
            assert_eq!(
                approval_grant_key("shell", &json!({ "command": cmd })),
                key,
                "{cmd}"
            );
        }
        for cmd in [
            "python -c print(1)",
            "powershell -Command Get-Process",
            "powershell -enc ZQBjAGgAbwA=",
            "cmd /c dir",
            "node -e 1",
        ] {
            assert_eq!(
                approval_grant_key("shell", &json!({ "command": cmd })),
                format!("shell:exact:{cmd}"),
                "{cmd}"
            );
        }
        assert_eq!(
            approval_grant_key("write_file", &json!({"path": "a.txt"})),
            "write_file"
        );
        assert_eq!(
            approval_grant_key("web_fetch", &json!({"url": "https://example.com"})),
            "web_fetch"
        );
        assert_eq!(
            approval_grant_key(
                "web_fetch",
                &json!({"url": "http://127.0.0.1", "allow_private": true})
            ),
            "web_fetch:private"
        );
    }

    #[test]
    fn shared_grants_persist_across_approval_channels() {
        let shared: SharedGrants = Arc::default();
        let (_tx1, gate1) = approval_channel_with_grants(shared.clone());
        gate1.grant("shell:prefix:git commit *");
        let (_tx2, gate2) = approval_channel_with_grants(shared);
        assert!(gate2.granted("shell:prefix:git commit *"));
        assert!(!gate2.granted("shell:exact:git commit -m x && rm -rf ."));
    }

    /// In the network benchmark the orchestrator spent ~30k output tokens
    /// writing the diagnosis and the plan into its `agent` prompts (12k chars)
    /// and the executor only copied them. It must hand over the goal.
    #[test]
    fn the_orchestrator_hands_over_the_goal_not_the_finished_content() {
        let b = orchestrator_block("claude-sonnet-5-5", "claude-sonnet-5-5");
        assert!(b.contains("Delegue o objetivo, não o conteúdo"), "{b}");
        assert!(b.contains("NÃO escreva no prompt o código"), "{b}");
        assert!(b.contains("como saber que terminou"), "{b}");
    }

    #[test]
    fn orchestrator_root_keeps_brain_tools_and_delegates_execution_tools() {
        for allowed in [
            "agent",
            "agent_manage",
            "read_file",
            "list_dir",
            "glob",
            "grep",
            "repo_map",
            "lsp",
            "diagnostics",
            "view_image",
            "web_search",
            "web_fetch",
            "task_plan",
            "task_create",
            "skill",
            "memory",
            "net_inventory",
            "net_audit",
            "net_zabbix",
            "net_grafana",
            "generate_image",
            "generate_video",
        ] {
            assert!(
                is_orchestrator_root_tool(allowed),
                "expected root tool: {allowed}"
            );
        }
        for excluded in [
            "shell",
            "edit_file",
            "write_file",
            "net_connect",
            "terminal_batch",
            // Dead legacy aliases removed from root whitelist:
            "agent_result",
            "agent_list",
            "agent_send",
            "agent_stop",
            "memory_save",
            "memory_recall",
            "memory_update",
            "memory_forget",
            "memory_search",
            "memory_delete",
        ] {
            assert!(
                !is_orchestrator_root_tool(excluded),
                "unexpected root tool: {excluded}"
            );
        }
    }

    #[test]
    fn contextual_schema_pruning_drops_unrelated_niche_tools_and_keeps_relevant_ones() {
        let netops_ctx = "conecte por ssh na mikrotik do cliente acme e veja o bgp";
        assert!(should_include_tool_schema("net_connect", netops_ctx));
        assert!(should_include_tool_schema("terminal_batch", netops_ctx));
        assert!(should_include_tool_schema("shell", netops_ctx));
        assert!(!should_include_tool_schema("browser_click", netops_ctx));
        assert!(!should_include_tool_schema("lsp_hover", netops_ctx));
        assert!(!should_include_tool_schema("image_generate", netops_ctx));
        assert!(!should_include_tool_schema("generate_image", netops_ctx));
        assert!(!should_include_tool_schema("generate_video", netops_ctx));
        assert!(!should_include_tool_schema("create_skill", netops_ctx));

        // Real tool names: `browser` and `generate_image`/`generate_video` are
        // pruned on pure coding/networking turns to save schema tokens.
        let code_ctx = "os testes estão falhando, corrija o código em netcalc/";
        for t in [
            "net_connect",
            "net_inventory",
            "terminal_send",
            "browser",
            "generate_image",
            "generate_video",
        ] {
            assert!(!should_include_tool_schema(t, code_ctx), "{t}");
        }
        // Generic programming prompts mentioning server/backup/client must not inject ~3.5k tokens of net_* schemas.
        for generic in [
            "o servidor http falhou no endpoint /health",
            "faca backup do sqlite antes da migracao",
            "o cliente http retornou 502",
        ] {
            assert!(
                !should_include_tool_schema("net_connect", generic),
                "{generic}"
            );
        }
        assert!(should_include_tool_schema("read_file", code_ctx));
        assert!(should_include_tool_schema(
            "net_inventory",
            "cadastre o roteador do cliente acme"
        ));
        assert!(should_include_tool_schema(
            "browser",
            "abra o painel do grafana"
        ));
        // Media tools unlock immediately on media-intent prompts and stay sticky
        // via `tool_group(...) == Some("midia")`.
        for p in [
            "gere a imagem de um gato segurando uma espaço nave",
            "crie um vídeo curto do pôr do sol",
            "faça um vídeo curto do pôr do sol",
            "crie uma imagem de um gato",
            "desenhe um logo para o projeto",
        ] {
            assert!(should_include_tool_schema("generate_image", p), "{p}");
            assert!(should_include_tool_schema("generate_video", p), "{p}");
        }
        assert_eq!(tool_group("generate_image"), Some("midia"));
        assert_eq!(tool_group("generate_video"), Some("midia"));
        assert!(is_orchestrator_root_tool("generate_image"));

        let browser_ctx = "abra o navegador em https://10.0.0.1 e tire um screenshot";
        assert!(should_include_tool_schema("browser_open", browser_ctx));
        assert!(should_include_tool_schema(
            "browser_screenshot",
            browser_ctx
        ));
    }

    #[test]
    fn desktop_inspect_unlocks_for_modern_desktop_stacks_only() {
        for prompt in [
            "compile o app tauri e confira se abriu",
            "o cliente electron travou ao abrir",
            "ajuste o layout qt da janela principal",
            "verifique o dialogo gtk na inicializacao",
            "teste o app flutter no windows",
            "avalonia nao renderizou a lista",
            "teste o instalador nsis gerado",
            "o icone na tray nao aparece",
            "o app minimizou para a bandeja",
        ] {
            assert!(should_include_tool_schema("desktop_inspect", prompt), "{prompt}");
        }
        for generic in [
            "corrija o parser sql em src/db.rs",
            "verifique bgp no roteador core-01",
        ] {
            assert!(
                !should_include_tool_schema("desktop_inspect", generic),
                "{generic}"
            );
        }
    }
}

#[cfg(test)]
mod runtime_hardening_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zerith_providers::{Protocol, ProviderConfig, ProviderKind, RetryPolicy};
    use zerith_security::{preset, Mode};
    use zerith_sessions::SessionSource;
    use zerith_tools::{CallCtx, Exec, Permission, Tool, ToolSpec};

    fn serve_raw(responses: Vec<String>) -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for resp in responses {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut first = String::new();
                r.read_line(&mut first).unwrap();
                let mut len = 0;
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                log.lock()
                    .unwrap()
                    .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
                let _ = sock.write_all(resp.as_bytes());
            }
        });
        (url, seen)
    }

    fn anthropic_sse(events: &[(&str, Value)]) -> String {
        let mut s = String::from(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        );
        for (ev, data) in events {
            s.push_str(&format!("event: {ev}\ndata: {data}\n\n"));
        }
        s
    }

    #[test]
    fn apply_stream_event_captures_thinking_blocks_and_replays_in_multi_step_turn() {
        let mut step_out = StepOut::default();
        let mut painted = false;
        let blocks = vec![json!({
            "type": "thinking",
            "thinking": "passo interno",
            "signature": "sig-abc"
        })];
        apply_stream_event(
            StreamEvent::ThinkingBlocks(blocks.clone()),
            &mut step_out,
            &mut painted,
            &mut |_| {},
        );
        assert_eq!(step_out.thinking_blocks, blocks);

        let step1 = anthropic_sse(&[
            (
                "message_start",
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 10, "output_tokens": 1}}}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "analisando"}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig-123"}}),
            ),
            (
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 0}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "t1", "name": "list_dir", "input": {}}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"path\":\".\"}"}}),
            ),
            (
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 1}),
            ),
            (
                "message_delta",
                json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 5}}),
            ),
            ("message_stop", json!({"type": "message_stop"})),
        ]);
        let step2 = anthropic_sse(&[
            (
                "message_start",
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 20, "output_tokens": 1}}}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "concluido"}}),
            ),
            (
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 0}),
            ),
            (
                "message_delta",
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 3}}),
            ),
            ("message_stop", json!({"type": "message_stop"})),
        ]);

        let (url, seen) = serve_raw(vec![step1, step2]);
        let mut cfg = ProviderConfig::new(ProviderKind::Anthropic).with_key("k");
        cfg.base_url = url;
        cfg.protocol = Protocol::Anthropic;
        cfg.timeout_ms = 5_000;
        let client = Client::new(cfg).unwrap().with_retry(RetryPolicy {
            max_retries: 0,
            base_ms: 1,
            max_ms: 5,
            max_retry_after_ms: 1_000,
        });
        let store = Store::open_in_memory().unwrap();
        let sid = store
            .create_session("thinking", SessionSource::Native)
            .unwrap()
            .id;
        let reg = Registry::new();
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let ws = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
        let policy = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, ws.path());
        let report = run_agent_turn(
            &store,
            &client,
            TurnContext {
                no_project_instructions: true,
                ..Default::default()
            },
            AgentOptions {
                tools: Some(&reg),
                policy: Some(&policy),
                ..Default::default()
            },
            &sid,
            "claude-sonnet-4",
            "liste",
            &Cancel::default(),
            |_| {},
        )
        .unwrap();
        assert_eq!(report.text, "concluido");

        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let step2_msgs = reqs[1]["messages"].as_array().unwrap();
        let assistant_msg = step2_msgs
            .iter()
            .find(|m| m["role"] == "assistant")
            .expect("step 2 must replay assistant message");
        let content = assistant_msg["content"].as_array().unwrap();
        assert!(
            content.iter().any(|b| b["type"] == "thinking"
                && b["thinking"] == "analisando"
                && b["signature"] == "sig-123"),
            "step 2 assistant message must preserve signed thinking block: {content:?}"
        );
    }

    #[test]
    fn cancelling_during_tool_group_skips_unstarted_calls_and_hooks() {
        struct CountingTool {
            spec: ToolSpec,
            cancel_on_run: Cancel,
            runs: Arc<AtomicUsize>,
        }
        impl Tool for CountingTool {
            fn spec(&self) -> &ToolSpec {
                &self.spec
            }
            fn action(
                &self,
                _args: &Value,
                _ctx: &CallCtx<'_>,
            ) -> zerith_tools::Result<Option<zerith_security::Action>> {
                Ok(None)
            }
            fn run(
                &self,
                _args: &Value,
                _ctx: &CallCtx<'_>,
                _exec: &Exec<'_>,
            ) -> zerith_tools::Result<String> {
                self.runs.fetch_add(1, Ordering::SeqCst);
                self.cancel_on_run.cancel();
                Ok("ran-first".into())
            }
            fn concurrency_safe(&self, _args: &Value) -> bool {
                true
            }
        }
        struct CountMiddleware {
            before_calls: Arc<AtomicUsize>,
            after_calls: Arc<AtomicUsize>,
            cancel_on_second_before: Option<Cancel>,
        }
        impl Middleware for CountMiddleware {
            fn before(&self, _call: &mut crate::ToolInvocation) -> crate::Flow {
                let n = self.before_calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    if let Some(c) = &self.cancel_on_second_before {
                        c.cancel();
                    }
                }
                crate::Flow::Continue
            }
            fn after(&self, _call: &crate::ToolInvocation, _result: &mut crate::ToolOutcome) {
                self.after_calls.fetch_add(1, Ordering::SeqCst);
            }
        }

        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
             data: {}\n\n\
             data: [DONE]\n\n",
            json!({"choices":[{"delta":{"tool_calls":[
                {"index": 0, "id": "c1", "function": {"name": "t_safe", "arguments": "{}"}},
                {"index": 1, "id": "c2", "function": {"name": "t_safe", "arguments": "{}"}},
                {"index": 2, "id": "c3", "function": {"name": "t_safe", "arguments": "{}"}}
            ]}}]})
        );
        let (base, _) = serve_raw(vec![resp]);
        let mut cfg = ProviderConfig::new(ProviderKind::Custom).with_key("k");
        cfg.base_url = format!("{base}/v1");
        cfg.protocol = zerith_providers::Protocol::OpenAi;
        cfg.timeout_ms = 5_000;
        let client = Client::new(cfg).unwrap().with_retry(RetryPolicy {
            max_retries: 0,
            base_ms: 1,
            max_ms: 5,
            max_retry_after_ms: 1_000,
        });

        let cancel = Cancel::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let before_calls = Arc::new(AtomicUsize::new(0));
        let after_calls = Arc::new(AtomicUsize::new(0));
        let mut reg = Registry::empty();
        reg.register(Box::new(CountingTool {
            spec: ToolSpec {
                name: "t_safe".into(),
                description: "safe".into(),
                parameters: json!({"type": "object"}),
                returns: "text",
                permission: Permission::Read,
                timeout: Duration::from_secs(5),
                cancellable: true,
                local: true,
                source: "test".into(),
            },
            cancel_on_run: cancel.clone(),
            runs: Arc::clone(&runs),
        }));
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let ws = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
        let policy = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, ws.path());
        let store = Store::open_in_memory().unwrap();
        let sid = store
            .create_session("cancel-group", SessionSource::Native)
            .unwrap()
            .id;

        let err = run_agent_turn(
            &store,
            &client,
            TurnContext {
                no_project_instructions: true,
                ..Default::default()
            },
            AgentOptions {
                tools: Some(&reg),
                policy: Some(&policy),
                middleware: vec![Box::new(CountMiddleware {
                    before_calls: Arc::clone(&before_calls),
                    after_calls: Arc::clone(&after_calls),
                    cancel_on_second_before: Some(cancel.clone()),
                })],
                max_parallel_tools: 1,
                ..Default::default()
            },
            &sid,
            "m",
            "oi",
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, RunError::Provider(ProviderError::Cancelled)));
        assert_eq!(
            before_calls.load(Ordering::SeqCst),
            1,
            "c2 and c3 must not run PreToolUse"
        );
        assert_eq!(
            runs.load(Ordering::SeqCst),
            0,
            "c1 must not execute after cancel"
        );
        assert_eq!(
            after_calls.load(Ordering::SeqCst),
            0,
            "unstarted calls must not run PostToolUseFailure"
        );

        let msgs = store.messages(&sid, 20, 0).unwrap();
        let tool_msgs: Vec<_> = msgs.iter().filter(|m| m.role == Role::Tool).collect();
        assert_eq!(tool_msgs.len(), 3, "every tool call stays paired");
        assert!(tool_msgs.iter().all(|m| m.content == "[cancelado]"));
    }

    #[test]
    fn deleted_helper_files_are_pruned_before_verify_nudge() {
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let ws = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
        let keep = ws.path().join("app.py");
        let gone = ws.path().join("_front.ps1");
        std::fs::write(&keep, "print('ok')\n").unwrap();
        std::fs::write(&gone, "echo 1\n").unwrap();
        let mut unverified = vec!["_front.ps1".to_string(), "app.py".to_string()];
        std::fs::remove_file(&gone).unwrap();
        retain_existing_unverified(ws.path(), &mut unverified);
        assert_eq!(unverified, vec!["app.py".to_string()]);
    }
}
