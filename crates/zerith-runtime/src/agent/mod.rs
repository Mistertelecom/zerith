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
use zerith_sessions::{
    checkpoints, migrations::now_ms, Message, NewMessage, NewUsageRecord, Role, Store,
};
use zerith_tools::Registry;

use crate::compact::{replay_items, ClientSummarizer, History, Summarizer};
use crate::events::{CancelCause, CauseSlot, TurnLog};
use crate::pipeline::{Middleware, Pipeline};
use crate::question::{self, QuestionGate};
use crate::spill::{self, SPILL_MAX_AGE};
use crate::subagent::{self, SubagentOptions};
use crate::{Result, RunError, RunEvent, TurnContext, TurnReport, HISTORY_LIMIT};

pub use crate::compact::{estimate_tokens, fit_context, replay, DROPPED};

mod approval;
mod gating;
#[cfg(test)]
mod tests;

pub use approval::*;
#[cfg(test)]
use gating::inventory_mentioned;
pub(crate) use gating::{
    child_always_tool, is_orchestrator_root_tool, should_include_tool_schema, tool_group,
};
use gating::{
    orchestrator_block, recent_turn_summary, remember_groups, skill_tool_defs, sticky_groups,
};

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

/// Extra grants a turn gets when it reaches its step budget while still doing
/// work: the limit is a soft budget, not a guillotine. Two grants keep a
/// runaway loop bounded (at most 1.5x the configured steps).
const MAX_STEP_EXTENSIONS: u8 = 2;
/// A productive tool this recently keeps the turn eligible for an extension.
const STEP_EXTENSION_WINDOW: usize = 12;

/// Tools whose success means work happened, not just inspection: file edits,
/// command execution and device operation. A turn that only reads is asking
/// for more of the same, so it stops at the budget.
pub(crate) fn step_progress_tool(name: &str) -> bool {
    matches!(
        name,
        "edit_file"
            | "write_file"
            | "multi_edit"
            | "replace_files"
            | "apply_patch"
            | "shell"
            | "execute_code"
            | "agent"
            | "remote_project"
    ) || name.starts_with("terminal_")
        || name.starts_with("net_")
}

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
    if agent.subagents.depth == 0 {
        if let Some(payload) = crate::memory_request::payload(prompt) {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled.into());
            }
            let report = crate::memory_request::save_turn(
                store, ctx.memory, ctx.scope, session_id, prompt, payload,
            )?;
            on_event(RunEvent::Delta(report.text.clone()));
            on_event(RunEvent::Done {
                stored: Some(report.message_id),
            });
            return Ok(report);
        }
    }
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
        json!({"model": model, "prompt_chars": prompt.chars().count(),
               "mode": agent.policy.map(|p| p.mode().as_str())}),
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
    // background (error, stop, step limit) is stopped and reported, and what
    // it left is written into the conversation for the next turn.
    let gone = subagent::abandon(store, session_id);
    if agent.subagents.depth == 0 {
        if let Some(text) = subagent::interrupted_report(&gone) {
            let stored = store.append(
                session_id,
                &NewMessage {
                    raw: Some(json!({"subagents_joined": true, "interrupted": true})),
                    ..NewMessage::new(Role::User, text)
                },
            );
            if let Ok(id) = stored {
                log.emit(
                    "subagent/interrupted",
                    json!({"n": gone.iter().filter(|a| a.left.is_some()).count(),
                           "message_id": id}),
                );
            }
        }
    }
    for a in gone {
        on_event(RunEvent::Subagent {
            id: a.id,
            name: a.name,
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
    // However the turn ends: a password typed here that it vaulted or used
    // for a device leaves the stored prompt (the model replays it masked
    // anyway, and reaches it through the vault).
    let _mask_typed = MaskTyped {
        store,
        session_id,
        message_id: prompt_row_id,
        prompt,
        root: agent.subagents.depth == 0,
    };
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
            is_orchestrator_parent(agent),
            agent.reasoning_effort.as_deref(),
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
    // matching the conversation's relevant skills. Only the person's words: a
    // summary or an attached screenshot is a user row too, and "serve
    // continue" was matched against them.
    let prior_user_msgs: Vec<String> = store
        .history_rows(session_id, 16)
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.role == Role::User && m.id != prompt_row_id)
        .filter(|m| {
            m.raw.as_ref().is_none_or(|r| {
                [
                    "dynamic_reminder",
                    "tool_context",
                    "hook_context",
                    "summary",
                    "view_image",
                    "nudge",
                ]
                .iter()
                .all(|k| r.get(k).is_none())
            })
        })
        .map(|m| m.content)
        .collect();
    let skill_query = crate::effective_skill_query(prompt, &prior_user_msgs);
    let decision = crate::decision::DecisionClient::from_settings(ctx.settings, client.config());
    // A child's task prompt names its skills already.
    let picks = match decision.as_ref().filter(|_| agent.subagents.depth == 0) {
        Some(d) => crate::picks::choose(
            d,
            &crate::picks::state(title, &prior_user_msgs, prompt),
            ctx.skills.filter(|_| skill_tool),
            ctx.memory.zip(ctx.scope),
            cancel,
        ),
        None => Default::default(),
    };
    if picks != Default::default() {
        log.emit(
            "turn/picks",
            json!({"skills": picks.skills, "facts": picks.facts}),
        );
    }
    let mut prompt_ctx = crate::build_prompt_context_with_skill_query(
        title,
        ctx,
        skill_tool,
        session_id,
        prompt,
        &skill_query,
        &picks,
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
    let is_root_orchestrator = is_orchestrator_parent(agent);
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
    // The orchestrator's rules are the same every turn of the session: in
    // the cached system prompt, not re-sent in each turn's reminder.
    if is_root_orchestrator {
        prompt_ctx.static_system.push_str("\n\n");
        prompt_ctx
            .static_system
            .push_str(&orchestrator_block(model, exec_label));
    }
    let network_mode =
        agent.subagents.depth == 0 && crate::network_mode::active(ctx.settings, model);
    if network_mode {
        prompt_ctx.static_system.push_str("\n\n");
        prompt_ctx
            .static_system
            .push_str(crate::network_mode::RULES);
    }
    let mut merged_dyn = agent
        .dynamic_context
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    // A turn that starts in plan mode is told what that mode is and what a
    // plan must hold: with nothing said, the model found out by having its
    // writes refused, and ended with a vague outline in the chat. Per turn,
    // not in the cached prompt: the mode changes between turns.
    if agent.subagents.depth == 0
        && agent
            .policy
            .is_some_and(|p| p.mode() == zerith_security::Mode::Plan)
        && agent
            .tools
            .is_some_and(|r| r.get(crate::guards::EXIT_PLAN_MODE).is_some())
    {
        merged_dyn = Some(match merged_dyn {
            Some(d) => format!("{}\n\n{d}", crate::guards::PLAN_MODE_RULES),
            None => crate::guards::PLAN_MODE_RULES.to_string(),
        });
    }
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
    let rows = replay_floor(
        store,
        session_id,
        prompt_row_id,
        store.history_rows(session_id, replay)?,
    );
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
    // The local time and zone, each turn of the person's own conversation:
    // times in a report ("the link dropped at 14:05") must be theirs, or say
    // which zone they are in. A host without settings (tests, embedders) gets
    // none, so its stored rows stay the same from run to run.
    if agent.subagents.depth == 0 && ctx.settings.is_some() {
        let note = crate::clock::note_now();
        let id = store.append(
            session_id,
            &NewMessage {
                raw: Some(json!({"tool_context": true, "clock": true})),
                ..NewMessage::new(Role::User, note.clone())
            },
        )?;
        hist.push(ChatMessage::synthetic_user(note), id);
    }
    // Persist non-empty dynamic_reminder as a synthetic context message right
    // after User_N so Turn N+1 replays the exact same prefix without busting
    // the KV/prompt cache at User_N. The same reminder as the last one still
    // in view says nothing new and is not stored again.
    let last_reminder = rows
        .iter()
        .rev()
        .find(|m| {
            m.raw
                .as_ref()
                .is_some_and(|r| r.get("dynamic_reminder").is_some())
        })
        .map(|m| m.content.trim().to_string());
    if let Some(rem) = dynamic_reminder
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .filter(|r| last_reminder.as_deref() != Some(*r))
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
            Some(v) => match v.describe_images(prompt, None, prompt, cancel) {
                Ok(desc) => {
                    log.emit(
                        "turn/vision",
                        json!({"source": "user_prompt", "vision_model": v.model()}),
                    );
                    format!("[Análise visual via {}]\n{desc}", v.model())
                }
                Err(error) => {
                    log.emit(
                        "turn/vision",
                        json!({"source": "user_prompt", "vision_model": v.model(), "error": error}),
                    );
                    format!(
                        "[aviso: o modelo de visão ({}) não conseguiu analisar a imagem anexada]",
                        v.model()
                    )
                }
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

    // `exit_plan_mode` only where it works: offered in every mode, a "vamos
    // planejar apenas" in the default mode went into it (two minutes of
    // plan), came back refused, and was written again as the answer. Added
    // mid-turn when `enter_plan_mode` switches to plan.
    let starts_in_plan = agent
        .policy
        .is_some_and(|p| p.mode() == zerith_security::Mode::Plan);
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
            if network_mode {
                sticky.insert("rede");
            } else if large_registry
                && !is_root_orchestrator
                && !crate::verify::root_commands(&cwd).is_empty()
            {
                // A code project: who uses a function is asked before changing it.
                sticky.insert("lsp");
            }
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
                .filter(|s| network_mode || s.name != "investigate")
                .filter(|s| starts_in_plan || s.name != crate::guards::EXIT_PLAN_MODE)
                .filter(|s| {
                    if is_root_orchestrator {
                        is_orchestrator_root_tool(&s.name)
                    } else if large_registry {
                        tool_group(&s.name).is_some_and(|g| sticky.contains(g))
                            || should_include_tool_schema(&s.name, &context_probe)
                            || (agent.subagents.depth > 0 && child_always_tool(&s.name))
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
        .map(|st| crate::compact::summarizer_for(st, model, client, model, Some(store)));
    let summarizer: &dyn Summarizer = match (agent.summarizer, failover_summarizer.as_ref()) {
        (Some(s), _) => s,
        (None, Some(f)) => f,
        (None, None) => &default_summarizer,
    };
    let mut summary_backoff = SummaryBackoff::default();
    // The summary the next cut will store, started before the line on a side
    // thread (`compact::Prefire`). Only with the failover chain: a summarizer
    // handed in by the host is borrowed and cannot leave this thread.
    let detached = match (agent.summarizer, failover_summarizer.as_ref()) {
        (None, Some(f)) => Some(std::sync::Arc::new(f.detach())),
        _ => None,
    };
    let mut prefire = crate::compact::Prefire::default();
    // Calibrated size below which no shrink runs, after one that gained little.
    let mut shrink_floor = 0usize;
    let offered: Vec<String> = defs.iter().map(|d| d.name.clone()).collect();
    if !is_root_orchestrator {
        remember_groups(session_id, &offered);
    }

    // The level the person set for this model (`routing.model_effort`, then
    // `routing.effort`), as Claude Code's `modelSettings`.
    let configured_effort = ctx
        .settings
        .and_then(|st| st.routing.effort_for(active_model_id));
    let resolved_effort: Option<String> = match turn_effort(
        agent.reasoning_effort.as_deref(),
        configured_effort.as_deref(),
        is_claude_route(model),
    ) {
        TurnEffort::Fixed(level) => level,
        TurnEffort::Auto => {
            let recent_summary = recent_turn_summary(&rows);
            let picked = decision
                .as_ref()
                .map(|d| d.decide_effort(prompt, &recent_summary, cancel))
                .unwrap_or_else(|| crate::decision::heuristic_effort(prompt));
            let chosen = auto_effort(picked, configured_effort.as_deref());
            log.emit(
                "turn/effort",
                json!({
                    "requested": "auto",
                    "picked": picked,
                    "resolved": chosen,
                    "decision_model": decision.as_ref().map(|d| d.model()),
                }),
            );
            Some(chosen)
        }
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
    let initial_scale = store
        .last_token_scale(session_id)
        .ok()
        .flatten()
        .unwrap_or(1.0);
    let (mut cache_read_tokens, mut cache_write_tokens) = (0u64, 0u64);
    let mut pending_rtk_tokens: u64 = 0;
    let mut total_saved_rtk_tokens: u64 = 0;
    let mut last_account_id: Option<String> = None;
    let mut last_model_used: Option<String> = None;
    let mut last = (0i64, String::new(), None::<String>);
    let base_steps = agent.max_steps.max(1);
    let mut max_steps = base_steps;
    // The budget grew because the turn kept producing work; two grants at most.
    let mut extensions = 0u8;
    let mut reason = "done";
    // Repetições, falhas idênticas, ciclos e texto repetido: avisa o modelo.
    let mut stuck = crate::stuck::Stuck::default();
    // Open steps from an earlier turn are still the plan; the detector must
    // not ask for a new one after twelve read-only calls.
    let (plan_open, plan_cleared) = crate::tasks::begin_turn(store, session_id);
    stuck.note_plan_exists(plan_open);
    if plan_cleared {
        on_event(RunEvent::Tasks { items: Vec::new() });
    }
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
    // Skills whose text the model has in context: a hint never suggests one
    // of them again ("already loaded" was the model's reply, twice). One
    // whose text a summary took out may be suggested again.
    let mut loaded_skills: HashSet<String> = hist.skills_in_context();
    // Code files the turn edited since its last check, and whether it was
    // already sent back once to verify them (verify-on-stop).
    let mut unverified: Vec<String> = Vec::new();
    let mut verify_nudged = false;
    // Code that types into network equipment was written and nobody compared
    // its commands with what the device takes.
    let (mut device_code, mut device_nudged) = (false, false);
    // Screen files edited since the last look, and whether the turn was
    // already sent back once to look at them.
    let mut unseen: Vec<String> = Vec::new();
    let mut look_nudged = false;
    // When the turn began, and whether it was already told to deliver.
    let turn_started = std::time::Instant::now();
    let mut delivery_noted = false;
    // Plan mode: whether this turn handed a plan to `exit_plan_mode`, and
    // whether it was already sent back once to do so.
    let mut plan_offered = false;
    let mut plan_nudged = false;
    // An answer that asked or offered went back to the model (`finish`), and
    // the note that is waiting for its reply.
    let mut finish_nudged = false;
    let mut finish_note: Option<i64> = None;
    // The same for a note asking to check the work (`verify_nudge`), and the
    // report that was on the screen when the latest note went out: the word
    // that keeps an answer (`finish::keeps`) stands for it, never replaces it.
    let mut check_note: Option<i64> = None;
    let mut report: Option<String> = None;
    // Times it went back over open steps, and whether it did anything since:
    // a model that stands by its answer is not asked the same thing again.
    let mut plan_pushes = 0u8;
    let mut worked = true;
    // The last note listed the open steps, and the model said they are done
    // (`finish::ticks`): the word ticks only steps it was shown.
    let (mut steps_shown, mut plan_ticked) = (false, false);
    // A wire-level compaction notice from the billion-context proxy: the
    // proxy wrote it, not the model. Its plan may have been folded away, so
    // re-anchor the open tasks after each notice, and never let the notice
    // end the turn.
    let mut acp_seen = false;
    let mut acp_resumes = 0u8;
    // The last step that actually changed something or ran a command: what
    // makes a turn eligible for extra steps past its budget.
    let mut last_progress_step = 0usize;

    // Network mode: the judge waits here while the executor answers a lookup.
    let mut main_gateway = None;
    let mut fast_failed = 0usize;
    if agent.subagents.depth == 0 && !folded_now {
        if let Some(mut fast) = crate::network_mode::pick(
            ctx.settings,
            model,
            decision.as_ref(),
            client.config(),
            &crate::network_mode::Request {
                prompt,
                recent: &recent_turn_summary(&rows),
                context: hist.tokens() + schema_tokens,
                main_sees_images: active_supports_vision,
            },
            cancel,
        ) {
            fast.final_retry = gateway.final_retry;
            log.emit(
                "turn/executor",
                json!({"model": fast.candidates.first().map(|c| c.model.as_str())}),
            );
            main_gateway = Some(std::mem::replace(&mut gateway, fast));
        }
    }

    let mut step = 0usize;
    while step < max_steps {
        step += 1;
        on_event(RunEvent::Step { n: step });
        if main_gateway.is_some() && crate::network_mode::spent(step, fast_failed) {
            if let Some(main) = main_gateway.take() {
                log.emit(
                    "turn/executor_end",
                    json!({"step": step, "failed": fast_failed, "why": "spent"}),
                );
                gateway = main;
            }
        }
        crate::renew_gateway_oauth(&mut gateway);
        // What the person said meanwhile joins the conversation as a request
        // like any other: the model takes it in and carries on, with its tools
        // (as Claude Code does). Forcing a text-only reply stopped the work
        // on every remark.
        steer(store, session_id, agent, &mut hist, log, on_event, false)?;

        if let Some(b) = budget {
            // The estimate (4 chars a token) ran 2.3-4x under what Claude
            // billed (tool schemas, code and JSON tokenize denser): a
            // session at 230k real tokens read as 100k, the 120k comfort cap
            // never fired, and each step re-sent 300k with 25-81 s to the
            // first token. Once the provider has reported a prompt, scale the
            // estimate by real/estimated from that request.
            // Before this turn's first answer, the session's last measured
            // ratio: the first step was the one sent uncalibrated.
            let real_scale = if last_prompt_tokens > 0 && last_estimate > 0 {
                (last_prompt_tokens as f64 / last_estimate as f64).max(1.0)
            } else {
                initial_scale
            };
            let calibrated = (hist.tokens() as f64 * real_scale) as usize;
            let line = shrink_at(window, schema_tokens, b, folded());
            // shrink measures in estimate units: the same cap, in them.
            // Only when calibrated; the floor keeps a wild ratio from
            // summarizing everything, and never raises a smaller cap.
            let b = if real_scale > 1.0 {
                ((b as f64 / real_scale) as usize).max((MIN_COMFORT / 2).min(b))
            } else {
                b
            };
            // Close to the line, the summary the cut will store starts on a
            // side thread, keeping what the cut keeps (`shrink` summarizes
            // with half its budget kept): at the line it is usually ready.
            if let Some(d) = detached.as_ref() {
                let near = calibrated > line * PREFIRE_PCT / 100 && calibrated <= line;
                if near && prefire.idle() && summary_backoff.ready(step) {
                    let d = d.clone();
                    let keep = b * SHRINK_TO_PCT / 100 / 2;
                    if let Some((lo, hi)) =
                        prefire.start(&hist, keep, move |t, c| d.summarize(&t, &c))
                    {
                        log.emit(
                            "compaction/prefire",
                            json!({"start_id": lo, "end_id": hi, "step": step}),
                        );
                    }
                }
            }
            if calibrated > line && calibrated >= shrink_floor {
                let before = hist.tokens();
                // Well under the line, not just under it: trimmed to the line
                // itself, the next step crossed it again and one more old
                // result went, every step. Each cut rewrites the cached
                // prefix: a 45-step turn re-wrote ~115k tokens of cache per
                // step (3.5x the input cost, +3 s to the first token).
                shrink(
                    store,
                    session_id,
                    &mut hist,
                    b * SHRINK_TO_PCT / 100,
                    summarizer,
                    &mut prefire,
                    &mut summary_backoff,
                    step,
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
                // A cut that bought little (one or two old results, when
                // nothing could be summarized) still rewrote the whole cached
                // prompt: a 100-step turn cut on almost every step, ~115k of
                // cache written each time to save ~1k. The next cut waits
                // until the history grew by a tenth of the line again; never
                // past the window's own budget.
                let gained = (before.saturating_sub(hist.tokens()) as f64 * real_scale) as usize;
                shrink_floor = if gained < line / 10 {
                    (calibrated + line / 10).min(window_budget)
                } else {
                    0
                };
            }
        }

        // The proxy can compact the wire context on its own, invisible to the
        // store. If it did, put the live checklist back so the model
        // continues from the plan instead of re-deriving it from scratch.
        if acp_seen {
            acp_seen = false;
            if let Some(note) = open_tasks_note(store, session_id) {
                if !hist.items.iter().any(|i| i.msg.content == note) {
                    let id = store.append(
                        session_id,
                        &NewMessage {
                            raw: Some(json!({"acp_reanchor": true})),
                            ..NewMessage::new(Role::User, note.clone())
                        },
                    )?;
                    hist.push(ChatMessage::synthetic_user(note), id);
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
            // Last step of the budget and no extension coming (nothing changed
            // recently): the answer must be text. A read-only reviewer that
            // spent its 40th step on one more read_file came back with only
            // "[parado: limite de 40 passos]" and no review at all.
            let extendable = extensions < MAX_STEP_EXTENSIONS
                && last_progress_step > 0
                && step.saturating_sub(last_progress_step) <= STEP_EXTENSION_WINDOW;
            let last_word = step == max_steps && max_steps > 1 && !extendable;
            let choice = if last_word { "none" } else { "auto" };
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
        // After a note, a text is held while it may be the bare word that
        // keeps the answer already on the screen.
        let mut holding = report.is_some();
        let mut held = String::new();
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
                    let e = match e {
                        RunEvent::Delta(t) if holding => {
                            held.push_str(&t);
                            if crate::finish::may_keep(&held) {
                                return;
                            }
                            holding = false;
                            RunEvent::Delta(std::mem::take(&mut held))
                        }
                        e => e,
                    };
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
        for f in failed.drain(..) {
            log.emit("assistant/attempt", json!({"step": step, "attempt": f}));
        }
        // Network mode: the executor failed, or wants to do more than read.
        // Nothing of it runs; the judge answers this step and stays.
        let hand_over = main_gateway.is_some()
            && match &out {
                Ok((o, _, _)) => crate::network_mode::needs_main(&o.calls),
                Err(RunError::Provider(ProviderError::Cancelled)) => false,
                Err(_) => painted.is_empty(),
            };
        let out = match main_gateway.take_if(|_| hand_over) {
            Some(main) => {
                log.emit(
                    "turn/executor_end",
                    json!({"step": step, "failed": fast_failed,
                           "why": if out.is_ok() { "change" } else { "error" }}),
                );
                gateway = main;
                for m in &mut req.messages {
                    m.thinking_blocks.clear();
                }
                request(
                    store,
                    &gateway,
                    ctx,
                    agent,
                    session_id,
                    step,
                    &req,
                    cancel,
                    on_event,
                    log,
                    &mut failed,
                    &mut pending_rtk_tokens,
                )
            }
            None => out,
        };
        for f in failed {
            log.emit("assistant/attempt", json!({"step": step, "attempt": f}));
        }
        let (mut out, mut gw_outcome, mut ttft_ms) = match out {
            Ok(o) => o,
            // The answer was complete before the note: a provider that fails
            // on its reply does not turn it into an error.
            Err(e) if finish_note.is_some() && painted.is_empty() && !cancel.is_cancelled() => {
                if let Some(note) = finish_note.take() {
                    store.supersede_message(session_id, note)?;
                }
                log.emit(
                    "finish/failed",
                    json!({"step": step, "error": e.to_string()}),
                );
                if steer(store, session_id, agent, &mut hist, log, on_event, true)? > 0
                    && step < max_steps
                {
                    continue;
                }
                break;
            }
            Err(e) => {
                keep_partial(store, session_id, &painted, &e, log, agent.subagents.depth)?;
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
                    (out, gw_outcome, ttft_ms) = o;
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
        // DeepSeek's own call markup (DSML) that its server left in the text:
        // a call there never ran, and a child ended its turn on it, handing the
        // markup to its parent as the report. With no real call, the markup's
        // calls run; with one, the leftover copy only leaves the text.
        if zerith_providers::dsml::present(&out.text) {
            let (text, calls) = zerith_providers::dsml::recover(&out.text, &req.tools);
            if text != out.text {
                let recovered = if out.calls.is_empty() { calls.len() } else { 0 };
                log.emit(
                    "assistant/dsml",
                    json!({"step": step, "recovered_calls": recovered,
                           "chars_removed": out.text.chars().count().saturating_sub(text.chars().count())}),
                );
                out.text = text;
                if out.calls.is_empty() {
                    out.calls = calls;
                }
            }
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

        // The model stands by its question: the note and this word leave the
        // conversation, and the turn ends on the answer it already gave.
        let checking = check_note.is_some();
        let noted = finish_note.take().or(check_note.take());
        let keeps =
            report.is_some() && out.calls.is_empty() && !cut && crate::finish::keeps(&out.text);
        let kept = noted.filter(|_| keeps);
        if let Some(note) = kept {
            store.supersede_message(session_id, note)?;
            // Left in the request, it was answered again: the next note (to
            // verify) got the word instead of a check.
            hist.items.retain(|i| (i.lo, i.hi) != (note, note));
            plan_ticked |= steps_shown && crate::finish::ticks(&out.text);
            log.emit("finish/kept", json!({"step": step, "ticked": plan_ticked}));
            out.text = last.1.clone();
            if checking && !unverified.is_empty() {
                on_event(RunEvent::Notice {
                    text: unverified_notice(&unverified),
                });
            }
        } else if let (true, Some(text)) = (keeps, &report) {
            // Said after more work: the report is given again, under it.
            log.emit("finish/kept", json!({"step": step, "restated": true}));
            out.text = text.clone();
            on_event(RunEvent::Delta(text.clone()));
        } else if !held.is_empty() {
            on_event(RunEvent::Delta(std::mem::take(&mut held)));
        }
        let id = if kept.is_some() {
            last.0
        } else {
            store.append(
                session_id,
                &NewMessage {
                    reasoning: out.reasoning.clone(),
                    token_count: out.usage.as_ref().map(|u| u.completion_tokens as i64),
                    // Stored and replayed masked: a password typed into
                    // net_connect must not sit in the session DB or ride every
                    // later request; the call already ran with the real value.
                    // Other calls keep the model's own text (code, vault names).
                    tool_calls: (!out.calls.is_empty())
                        .then(|| zerith_security::redact_calls(&json!(out.calls))),
                    ..NewMessage::new(Role::Assistant, out.text.clone())
                },
            )?
        };
        // Billed prompt over the estimate of the same request: the next
        // turn starts calibrated instead of at 1.0 (`Store::last_token_scale`).
        let token_scale = out
            .usage
            .as_ref()
            .filter(|u| u.prompt_tokens > 0 && last_estimate > 0)
            .map(|u| (u.prompt_tokens as f64 / last_estimate as f64 * 100.0).round() / 100.0);
        log.emit(
            "step/end",
            json!({"n": step, "message_id": id, "tool_calls": out.calls.len(),
                   "prompt_tokens": out.usage.as_ref().map(|u| u.prompt_tokens),
                   "completion_tokens": out.usage.as_ref().map(|u| u.completion_tokens),
                   "token_scale": token_scale}),
        );
        if !out.calls.is_empty() {
            worked = true;
            plan_ticked = false;
        }
        let acp_compacted = crate::compact::has_acp_notice(&out.text);
        // The notice is for the transcript, not for the model: replaying it
        // gives the model internal message ranges and turn-integrity warnings.
        let visible = crate::compact::strip_acp_notices(&out.text);
        acp_seen |= acp_compacted;
        if kept.is_none() {
            last = (id, visible.clone(), out.reasoning.clone());
        }
        let text_loop = kept
            .is_none()
            .then(|| stuck.observe_text(&visible))
            .flatten();
        let pace_note = stuck.observe_step(&out.calls, !visible.trim().is_empty());
        // A notice-only response has no model content and no call: keep it in
        // the transcript, but do not put an empty assistant turn on the wire.
        if kept.is_none() && (!visible.trim().is_empty() || !out.calls.is_empty() || !acp_compacted)
        {
            hist.push(
                ChatMessage::assistant(visible.clone(), out.calls.clone())
                    .with_thinking_blocks(out.thinking_blocks)
                    .with_reasoning(out.reasoning.clone()),
                id,
            );
        }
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
        // A proxy compaction notice is not an answer: the model may have said
        // nothing else. Continue (twice at most) so a wire compaction cannot
        // end the turn; the top of the loop re-anchors the open plan.
        if out.calls.is_empty()
            && acp_compacted
            && visible.trim().is_empty()
            && step < max_steps
            && acp_resumes < 2
        {
            acp_resumes += 1;
            continue;
        }
        if out.calls.is_empty() {
            if step == max_steps && (cut || out_empty) {
                reason = "max_steps";
            }
            if refused {
                reason = "refused";
            }
            // Told something while the answer streamed: the turn is not over.
            if step < max_steps
                && steer(store, session_id, agent, &mut hist, log, on_event, false)? > 0
            {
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
                // Not when the answer asks the person something: the turn
                // ends there, and the monitor's news reaches the next one.
                if let Some(text) = agent
                    .tools
                    .filter(|_| !asks_the_person(&visible))
                    .and_then(|r| wait_monitor(r, agent, cancel))
                {
                    if cancel.is_cancelled() {
                        return Err(ProviderError::Cancelled.into());
                    }
                    if text.is_empty() {
                        continue;
                    }
                    credit_finished_jobs(&text, &cwd, &mut unverified);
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
                retain_existing_unverified(&cwd, &mut unseen);
            }
            // An answer that asks the person (a question, "espero seu OK")
            // ends the turn: the note woke the model up and it went on
            // working while the person was being asked, and the reply they
            // typed meanwhile was lost when they pressed stop.
            let asked = asks_the_person(&visible);
            // Where nothing is asked, that ending is first checked against
            // the request: most of these were work left undone (`finish`).
            let on_its_own = step < max_steps
                && step > 1
                && worked
                && agent.subagents.depth == 0
                && agent.policy.is_some_and(|p| {
                    use zerith_security::Mode;
                    matches!(p.mode(), Mode::Bypass | Mode::AutoSafe)
                });
            // The checklist says it too, whatever the text ends on. Not while
            // a background job runs: its end wakes the conversation.
            let left = if on_its_own
                && !refused
                && plan_pushes < crate::finish::PLAN_PUSHES
                && stuck.plan_touched()
                && !has_running_job(session_id)
            {
                crate::tasks::left_open(store, session_id)
            } else {
                Vec::new()
            };
            let push_on = !left.is_empty()
                || (on_its_own && !finish_nudged && (asked || crate::finish::offers(&visible)));
            if asked
                && !push_on
                && !unverified.is_empty()
                && ctx.settings.is_none_or(|s| s.context.verify_on_stop)
            {
                log.emit("verify/skipped", json!({"why": "asks_person"}));
                // The person is told instead, so the gap is not silent.
                on_event(RunEvent::Notice {
                    text: unverified_notice(&unverified),
                });
            }
            // One note for both gaps, so they cost one extra request.
            let check = !verify_nudged && !unverified.is_empty();
            let look = !look_nudged && !unseen.is_empty();
            let device = !device_nudged && device_code;
            // Steps still open come first: what they edit is checked after.
            if step < max_steps
                && !asked
                && left.is_empty()
                && (check || look || device)
                && ctx.settings.is_none_or(|s| s.context.verify_on_stop)
            {
                let mut parts = Vec::new();
                if check {
                    verify_nudged = true;
                    parts.push(verify_nudge(
                        &unverified,
                        &crate::verify::affected_tests(&cwd, &unverified),
                    ));
                }
                if look {
                    look_nudged = true;
                    parts.push(look_nudge(&unseen));
                }
                if device {
                    device_nudged = true;
                    parts.push(DEVICE_NUDGE.to_string());
                }
                let msg = parts.join("\n\n");
                let id = store.append(
                    session_id,
                    &NewMessage {
                        raw: Some(json!({"tool_context": true, "nudge": true})),
                        ..NewMessage::new(Role::User, msg.clone())
                    },
                )?;
                log.emit(
                    "verify/nudge",
                    json!({"message_id": id, "files": unverified.len(), "unseen": unseen.len()}),
                );
                check_note = Some(id);
                report = Some(last.1.clone());
                steps_shown = false;
                hist.push(ChatMessage::synthetic_user(msg), id);
                continue;
            }
            if push_on {
                finish_nudged = true;
                worked = false;
                steps_shown = !left.is_empty();
                let note = if left.is_empty() {
                    crate::finish::NOTE.to_string()
                } else {
                    plan_pushes += 1;
                    crate::finish::plan_note(&left)
                };
                let id = store.append(
                    session_id,
                    &NewMessage {
                        raw: Some(json!({"tool_context": true, "nudge": true})),
                        ..NewMessage::new(Role::User, note.clone())
                    },
                )?;
                finish_note = Some(id);
                report = Some(last.1.clone());
                log.emit(
                    "finish/nudge",
                    json!({"message_id": id, "asked": asked, "open_steps": left.len()}),
                );
                hist.push(ChatMessage::synthetic_user(note), id);
                continue;
            }
            // Plan mode, and the plan only in the text: back once to hand it
            // to `exit_plan_mode`, the one way the person can approve it and
            // let the work start. Not when the answer asks them something.
            if step < max_steps
                && !plan_nudged
                && !plan_offered
                && !asked
                && agent.subagents.depth == 0
                && agent
                    .policy
                    .is_some_and(|p| p.mode() == zerith_security::Mode::Plan)
                && agent
                    .tools
                    .is_some_and(|r| r.get(crate::guards::EXIT_PLAN_MODE).is_some())
            {
                plan_nudged = true;
                let msg = crate::guards::PLAN_NUDGE.to_string();
                let id = store.append(
                    session_id,
                    &NewMessage {
                        raw: Some(json!({"tool_context": true, "nudge": true})),
                        ..NewMessage::new(Role::User, msg.clone())
                    },
                )?;
                log.emit("plan/nudge", json!({"message_id": id}));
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
                continue;
            }
            break;
        }

        let mut context: Vec<String> = text_loop.into_iter().collect();
        context.extend(pace_note);
        // The line before these calls left the person's language (English
        // tool output pulls long runs along): said right away, not at the end.
        context.extend(crate::lang::drift_note(&out.text, hist.person_texts()));
        // Images `view_image` checked this step: sent as a real (non-synthetic)
        // message so the provider attaches them; only this exact text is.
        let mut images: Vec<(String, Option<String>)> = Vec::new();
        let mut i = 0;
        if cut_calls {
            for c in &out.calls {
                on_event(RunEvent::ToolCall {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    args: c.arguments.clone(),
                });
                record(store, session_id, c, CUT_CALL, false, &mut hist)?;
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
                    zerith_security::redact_calls(
                        &json!({"id": call.id, "name": call.name, "arguments": call.arguments}),
                    ),
                );
                if call.name == crate::guards::EXIT_PLAN_MODE {
                    plan_offered = true;
                }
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
                    // The third wait in a row on the same job: wait for the
                    // job itself, not for one more slice of it.
                    let text = if secs >= JOB_WAIT_FROM
                        && stuck.waiting_again()
                        && has_running_job(session_id)
                    {
                        wait_on_job(secs, JOB_SILENCE, session_id, agent, cancel).1
                    } else {
                        sleep_until_woken(secs, session_id, agent, cancel)
                    };
                    p.settled = Some(crate::pipeline::ToolOutcome::new(true, text));
                }
                // `sleep N; tail log` while a job or child runs: wait here, where the
                // job's end wakes it, and hand the shell only what follows.
                if p.settled.is_none() && p.inv.name == "shell" {
                    wait_out_leading_sleep(&mut p.inv.args, session_id, agent, cancel);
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
                        crate::routines::after_run(
                            &crate::routines::dir(),
                            session_id,
                            &p.inv.args,
                            out.ok,
                            &mut out.output,
                        );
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
            let mut answered = Vec::new();
            // ponytail: a background child's prompt is shown at the next tool
            // group; pump between stream chunks if that wait ever matters.
            if let (0, Some(g)) = (agent.subagents.depth, agent.approvals) {
                for e in g.take_relayed() {
                    on_event(e);
                }
                // How long each prompt waited on the person: a slow turn may
                // be a slow answer, not a slow model.
                answered = g.take_waits();
                for w in &answered {
                    log.emit("approval/wait", w.clone());
                }
            }
            // Commit in the model's order, whatever order they finished in.
            for ((call, p), ran) in group[..prepared_len].iter().zip(prepared).zip(ran) {
                if p.settled.is_none() && ran.is_none() && cancel.is_cancelled() {
                    record(store, session_id, call, "[cancelado]", false, &mut hist)?;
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
                // Work happened (not just another read): this turn may earn
                // extra steps if it reaches the current budget.
                if outcome.ok && step_progress_tool(&call.name) {
                    last_progress_step = step;
                }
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
                // O corpo vai de novo quando o texto já saiu do contexto.
                if outcome.ok && call.name == "net_connect" {
                    // Read before the skill text below joins the output.
                    let route = crate::connected_vendor(&outcome.output)
                        .and_then(|v| crate::playbook::note(&skill_query, v, |t| hist.shows(t)));
                    let mut in_context = hist.skills_in_context();
                    if let Some(note) = ctx.skills.and_then(|lib| {
                        crate::device_skills_note(lib, &outcome.output, &mut in_context)
                    }) {
                        outcome.output.push_str(&note);
                    }
                    outcome.output.push_str(&route.unwrap_or_default());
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
                // Plan mode entered mid-turn: its way out, offered from the
                // next step on.
                if outcome.ok
                    && call.name == crate::guards::ENTER_PLAN_MODE
                    && !defs.iter().any(|d| d.name == crate::guards::EXIT_PLAN_MODE)
                {
                    if let Some(s) = agent
                        .tools
                        .and_then(|r| r.get(crate::guards::EXIT_PLAN_MODE))
                    {
                        defs.push(ToolDef {
                            name: s.name.clone(),
                            description: s.description.clone(),
                            parameters: s.parameters.clone(),
                        });
                        log.emit(
                            "turn/tools_added",
                            json!({"by": "enter_plan_mode", "tools": [crate::guards::EXIT_PLAN_MODE]}),
                        );
                    }
                }
                record(
                    store,
                    session_id,
                    call,
                    &outcome.output,
                    outcome.ok,
                    &mut hist,
                )?;
                // The orchestrator root runs nothing: an executor verifies its
                // edits (its rules say so), in a shell this loop never sees.
                if (outcome.ok || call.name == "shell") && !is_root_orchestrator {
                    track_verification(
                        &call.name,
                        &p_args(&call.arguments),
                        &outcome.output,
                        outcome.ok,
                        &cwd,
                        &mut unverified,
                    );
                }
                if outcome.ok && !is_root_orchestrator && !device_nudged {
                    let args = p_args(&call.arguments);
                    if call.name == "net_change" && args["dry_run"].as_bool() == Some(true) {
                        device_code = false;
                    } else if zerith_tools::network::writes_device_commands(&call.name, &args) {
                        device_code = true;
                    }
                }
                if outcome.ok && !is_root_orchestrator {
                    track_visual(&call.name, &p_args(&call.arguments), &mut unseen);
                }
                // What the model wants to check in the capture: a model that
                // cannot see gets an answer to it, not a generic description.
                let question = p_args(&call.arguments)["question"]
                    .as_str()
                    .map(str::to_string);
                if outcome.ok && call.name == "view_image" {
                    if let Some(msg) = image_message(&outcome.output) {
                        images.push((msg, question));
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
                        images.push((msg, question));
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
                // Only a document can be the task: on source code the ranking
                // matched words like query/lock/transaction and offered
                // Postgres skills for a Go file on SQLite (5 of 6 hints in
                // one session were turned down, a step each).
                let reads_document = p_args(&call.arguments)["path"]
                    .as_str()
                    .is_some_and(is_task_document);
                if !skill_hinted
                    && outcome.ok
                    && call.name == "read_file"
                    && skill_tool
                    && reads_document
                {
                    // A skill already suggested in this session is not
                    // suggested again: one session carried 67 of these.
                    let mut seen = loaded_skills.clone();
                    seen.extend(session_hinted_skills(session_id));
                    if let Some(hint) = ctx
                        .skills
                        .and_then(|lib| crate::skill_hint(lib, &outcome.output, prompt, &seen))
                    {
                        skill_hinted = true;
                        remember_hinted_skills(session_id, &hint);
                        context.push(hint);
                    }
                }
                // Edit, then rerun the same test: that is the fix loop, not a
                // stuck one (the detector resets on a successful edit).
                // A window app the shell already opened interactively needs
                // no "relaunch it with desktop_inspect" note.
                let gui_routed =
                    call.name == "shell" && outcome.output.contains(zerith_tools::GUI_ROUTED_MARK);
                context.extend(
                    stuck
                        .observe_output(&call.name, &call.arguments, outcome.ok, &outcome.output)
                        .into_iter()
                        .filter(|m| !(gui_routed && m.contains("foi iniciado pelo `shell`"))),
                );
                context.extend(stuck.observe_login(&call.name, &call.arguments, &outcome.output));
                let preview: String = outcome.output.chars().take(PREVIEW_CHARS).collect();
                // Time on the person, apart from the time the tool ran.
                let approval_ms: u64 = answered
                    .iter()
                    .filter(|w| w["call"] == call.id.as_str())
                    .filter_map(|w| w["waited_ms"].as_u64())
                    .sum();
                log.emit(
                    "tool/result",
                    json!({"id": call.id, "name": call.name, "ok": outcome.ok,
                           "approval_ms": approval_ms,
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
                fast_failed += usize::from(!outcome.ok);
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
            let notices = r.host().monitor_notices();
            for n in &notices {
                credit_finished_jobs(n, &cwd, &mut unverified);
            }
            context.extend(monitor_report(notices));
        }
        // Steps and window spent, told once per threshold; the schemas ride
        // on every request, so they count as used.
        context.extend(turn_budget.note(step, max_steps, hist.tokens() + schema_tokens, window));
        // The last request may complete the task normally. A tool call made
        // on it still spends the budget and is reported as a partial result,
        // but a turn that keeps producing work gets its budget extended below
        // instead of being cut mid-task.
        if step + 1 == max_steps && max_steps > 1 {
            context.push(format!(
                "[Orçamento] Resta 1 passo de {max_steps}. Se o trabalho estiver pronto, entregue a resposta agora; se ainda houver progresso real (edição ou execução recente), continue — o orçamento é estendido enquanto o trabalho avança. Sem progresso recente, a próxima resposta vem sem ferramentas: escreva nela o resumo final (o que fez, o que achou, o que falta). Não recomece o que já fez."
            ));
        }
        if !delivery_noted && agent.subagents.depth == 0 {
            if let Some(note) = delivery_note(step + 1, turn_started.elapsed()) {
                delivery_noted = true;
                context.push(note);
            }
        }
        // Extra context comes after every result of the step: a user message
        // between two tool results would break their pairing. Marked as a
        // nudge: it speaks to this step and leaves later replays
        // (`replay_floor`). One block, inside <system-reminder> and said to
        // be automatic: as plain user text these notes read as orders from
        // the person.
        if !context.is_empty() {
            let text = automatic_notes(&context);
            let id = store.append(
                session_id,
                &NewMessage {
                    raw: Some(json!({"tool_context": true, "nudge": true})),
                    ..NewMessage::new(Role::User, text.clone())
                },
            )?;
            log.emit(
                "tool/context",
                json!({"message_id": id, "chars": text.chars().count()}),
            );
            hist.push(ChatMessage::synthetic_user(text), id);
        }
        // Background children that finished meanwhile: their results come in
        // now, while the parent works, as Claude Code's completion notice
        // does. Asking with `agent_manage result` held the parent up to 4
        // minutes a time (three times in a row in one long chat, the chat still
        // on screen). Stored like the end-of-turn hand-over, not as a note
        // that later replays drop: it is the child's work.
        let finished = subagent::collect_finished(session_id);
        if !finished.is_empty() {
            subagent::flush(store, session_id, agent.tools, on_event);
            let text = finished_report(&finished);
            let id = store.append(
                session_id,
                &NewMessage {
                    raw: Some(json!({"subagents_joined": true})),
                    ..NewMessage::new(Role::User, text.clone())
                },
            )?;
            log.emit(
                "subagent/delivered",
                json!({"n": finished.len(), "message_id": id}),
            );
            hist.push(ChatMessage::synthetic_user(text), id);
        }
        for (text, question) in images {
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
                // A model that cannot see kept taking screenshots (9 in one
                // benchmark run) because the warning said what was missing,
                // not what to do instead.
                const BLIND: &str = "[aviso: captura gerada, mas este modelo não vê imagens e nenhum Modelo de visão (fallback) está configurado em Ajustes › Delegação. Não tire mais capturas: confira a tela por texto, com `desktop_inspect` action `read` para janelas (Tauri/WebView2 inclusive) ou o texto da página no `browser`.]";
                let (note, warning) = match vision.as_ref() {
                    Some(v) => {
                        match v.describe_images(prompt, question.as_deref(), &text, cancel) {
                            Ok(desc) => {
                                log.emit(
                                "tool/vision",
                                json!({"vision_model": v.model(), "chars": desc.chars().count()}),
                            );
                                (format!("[Análise visual via {}]\n{desc}", v.model()), false)
                            }
                            Err(error) => {
                                log.emit(
                                    "tool/vision",
                                    json!({"vision_model": v.model(), "error": error}),
                                );
                                (
                                format!(
                                    "[aviso: o modelo de visão ({}) não conseguiu analisar a captura anexada; confira a tela por texto com `desktop_inspect` action `read`]",
                                    v.model()
                                ),
                                true,
                            )
                            }
                        }
                    }
                    None => (BLIND.to_string(), true),
                };
                // A description is content and stays; a warning speaks to
                // this step only and leaves later replays like other nudges.
                let raw = if warning {
                    json!({"tool_context": true, "vision_fallback": true, "nudge": true})
                } else {
                    json!({"tool_context": true, "vision_fallback": true})
                };
                let id = store.append(
                    session_id,
                    &NewMessage {
                        raw: Some(raw),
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
        // The model ignored every "this is a loop" warning: stop turning the
        // crank. The person gets a clear stopping point and can say "continue"
        // with direction, instead of waiting an hour for no new result.
        let mut give_up = stuck.give_up();
        // Waiting on a job that is still working is not a loop.
        let on_job = give_up.is_some() && stuck.polled_out() && has_running_job(session_id);
        if on_job && stuck.waited_for_real() {
            let (moved, _) = wait_on_job(0, JOB_SILENCE, session_id, agent, cancel);
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled.into());
            }
            if moved {
                stuck.wait_paid_off();
                give_up = None;
            }
        }
        if let Some(why) = give_up {
            let note = if on_job {
                "[aguardando: o comando em segundo plano ainda está rodando e não foi interrompido. O resultado entra nesta conversa quando ele terminar.]".to_string()
            } else {
                format!(
                    "[parado: {why}. Interrompi para não repetir o mesmo ciclo sem resultado; diga como quer continuar ou o que mudar.]"
                )
            };
            on_event(RunEvent::Delta(note.clone()));
            let id = store.append(session_id, &NewMessage::new(Role::Assistant, note.clone()))?;
            log.emit("turn/stuck", json!({"note": note}));
            last = (id, note, None);
            reason = if on_job { "waiting" } else { "stuck" };
            break;
        }
        if step == max_steps {
            let grant = (base_steps / 4).max(8);
            let recent = last_progress_step > 0
                && step.saturating_sub(last_progress_step) <= STEP_EXTENSION_WINDOW;
            if extensions < MAX_STEP_EXTENSIONS && recent {
                // The model is still changing things: rather than cut it
                // mid-task, grant a measured extension and say so. Bounded by
                // `MAX_STEP_EXTENSIONS`, so a runaway loop still ends.
                extensions += 1;
                max_steps += grant;
                let note = format!(
                    "[Orçamento] +{grant} passos concedidos porque o trabalho segue avançando (limite agora {max_steps}). Conclua e verifique o que já fez; não recomece."
                );
                let id = store.append(
                    session_id,
                    &NewMessage {
                        raw: Some(
                            json!({"tool_context": true, "budget_extended": true, "grant": grant}),
                        ),
                        ..NewMessage::new(Role::User, note.clone())
                    },
                )?;
                log.emit(
                    "turn/extended",
                    json!({"grant": grant, "total": max_steps, "n": extensions}),
                );
                on_event(RunEvent::Notice {
                    text: format!("orçamento estendido: +{grant} passos"),
                });
                hist.push(ChatMessage::synthetic_user(note), id);
                continue;
            }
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
        prompt_tokens += k.prompt;
        completion_tokens += k.completion;
        cache_read_tokens += k.cache_read;
        cache_write_tokens += k.cache_write;
    }
    // A `TaskCompleted` hook decides what is done: nothing closes behind it.
    let hooked = ctx
        .settings
        .is_some_and(|s| !s.hooks.task_completed.is_empty());
    if reason == "done"
        && stuck.plan_touched()
        && !hooked
        && (plan_ticked && crate::tasks::tick_open(store, session_id)
            || crate::tasks::end_turn(store, session_id))
    {
        if let Ok(items) = store.todo_list(session_id) {
            on_event(RunEvent::Tasks { items });
        }
    }
    on_event(RunEvent::Done {
        stored: Some(last.0),
    });
    let total_saved_tokens = total_saved_rtk_tokens;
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

type HintedSkills = std::sync::Mutex<HashMap<String, HashSet<String>>>;

fn hinted_skills() -> &'static HintedSkills {
    static HINTED: std::sync::OnceLock<HintedSkills> = std::sync::OnceLock::new();
    HINTED.get_or_init(Default::default)
}

/// The skills a `[Skills]` hint already named in this session (this process).
fn session_hinted_skills(session_id: &str) -> HashSet<String> {
    hinted_skills()
        .lock()
        .ok()
        .and_then(|m| m.get(session_id).cloned())
        .unwrap_or_default()
}

/// Records the backtick-quoted names of a `[Skills]` hint.
fn remember_hinted_skills(session_id: &str, hint: &str) {
    if let Ok(mut m) = hinted_skills().lock() {
        m.entry(session_id.to_string())
            .or_default()
            .extend(hint.split('`').skip(1).step_by(2).map(str::to_string));
    }
}

/// Nudges and per-turn reminders of older turns leave the replay once the
/// provider cache that held them went cold (5 min without a turn) or a
/// summary rewrote the prefix anyway. While the cache is warm they stay:
/// replaying them is then nearly free, and dropping them would re-bill the
/// whole prefix. The floor is stored, so a later warm turn replays the same
/// rows as the turn that dropped them. One session carried 87 budget notes
/// and a 2.8k-char reminder per turn on every request until the end.
fn replay_floor(
    store: &Store,
    session_id: &str,
    prompt_row_id: i64,
    rows: Vec<Message>,
) -> Vec<Message> {
    const COLD_MS: i64 = 5 * 60_000;
    let key = format!("synthetic_floor:{session_id}");
    let mut floor: i64 = store
        .setting(&key)
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let raw_has = |m: &Message, k: &str| m.raw.as_ref().is_some_and(|r| r.get(k).is_some());
    let cold = store
        .last_event_at(session_id, "turn/end")
        .ok()
        .flatten()
        .is_some_and(|t| now_ms() - t > COLD_MS);
    let summarized = rows.iter().any(|m| m.id > floor && raw_has(m, "summary"));
    if (cold || summarized) && prompt_row_id > floor {
        floor = prompt_row_id;
        let _ = store.set_setting(&key, &floor.to_string());
    }
    if floor == 0 {
        return rows;
    }
    rows.into_iter()
        .filter(|m| {
            !(m.id < floor
                && m.role == Role::User
                && (raw_has(m, "nudge") || raw_has(m, "dynamic_reminder")))
        })
        .collect()
}

/// When the in-turn summary may be tried again after failing: 3, 6, then 12
/// steps later, at most 4 failures a turn. Giving up for the whole turn
/// after one 429 left a 300-step turn re-sending 250k tokens a step.
#[derive(Debug, Default)]
struct SummaryBackoff {
    fails: u32,
    next_step: usize,
}

impl SummaryBackoff {
    const MAX_FAILS: u32 = 4;

    fn ready(&self, step: usize) -> bool {
        self.fails < Self::MAX_FAILS && step >= self.next_step
    }

    fn failed(&mut self, step: usize) {
        self.fails += 1;
        self.next_step = step + (3usize << (self.fails - 1).min(2));
    }

    fn succeeded(&mut self) {
        *self = Self::default();
    }
}

#[allow(clippy::too_many_arguments)]
fn shrink(
    store: &Store,
    session_id: &str,
    hist: &mut History,
    budget: usize,
    summarizer: &dyn Summarizer,
    prefire: &mut crate::compact::Prefire,
    backoff: &mut SummaryBackoff,
    step: usize,
    cancel: &Cancel,
    log: &TurnLog<'_>,
    on_event: &mut dyn FnMut(RunEvent),
    settings: Option<&zerith_core::Settings>,
    cwd: &Path,
) {
    let before = hist.tokens();
    let (deduped, demoted) = hist.cheap_passes(budget);
    let pruned = hist.prune_tools(budget);
    if deduped + demoted + pruned > 0 {
        log.emit(
            "compaction/cheap",
            json!({"deduped": deduped, "demoted": demoted, "pruned": pruned,
                   "tokens_before": before, "tokens_after": hist.tokens()}),
        );
    }
    let mut summary = None;
    if hist.tokens() > budget && backoff.ready(step) {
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
            // The summary written ahead, when it is still for this history;
            // one still being written is waited for (less than starting over).
            let mut done = prefire.take(hist, cancel).and_then(|p| {
                crate::compact::summarize_prepared(
                    store, session_id, hist, p, cancel, log, "prefire",
                )
                .ok()
                .flatten()
            });
            // None ready, or not enough: the summary is written now.
            let now = if done.is_none() || hist.tokens() > budget {
                crate::compact::summarize_into(
                    store,
                    session_id,
                    hist,
                    budget / 2,
                    summarizer,
                    cancel,
                    log,
                    "pressure",
                )
            } else {
                Ok(None)
            };
            match now {
                Ok(Some(r)) => {
                    done = Some(match done {
                        Some(first) => crate::compact::CompactReport {
                            tokens_before: first.tokens_before,
                            ..r
                        },
                        None => r,
                    });
                }
                Ok(None) => {}
                // A failed summary must not fail the turn: drop instead, and
                // try again a few steps later (the 429 may have cleared).
                Err(_) if done.is_none() => backoff.failed(step),
                Err(_) => {}
            }
            if let Some(r) = done {
                on_event(RunEvent::Compacted {
                    before: r.tokens_before,
                    after: r.tokens_after,
                });
                backoff.succeeded();
                summary = Some(r);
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
        .unwrap_or_default()
        .into_iter()
        .filter(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress))
        .map(|t| format!("- #{} [{}] {}", t.id, t.status.as_str(), t.subject))
        .collect();
    let tasks = (!open.is_empty()).then(|| {
        format!(
            "[The conversation was compacted. Open tasks still on your list:\n{}\nUpdate them with task_update as you go.]",
            open.join("\n")
        )
    });
    // The open case (`investigate`) comes back the same way.
    match (tasks, crate::case::open_note(store, session_id)) {
        (Some(t), Some(c)) => Some(format!("{t}\n\n{c}")),
        (t, c) => t.or(c),
    }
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
/// Where a shrink brings the history, as a share of the line that set it
/// off: the room left lets ~10-20 steps append to a cached prefix before the
/// next cut.
const SHRINK_TO_PCT: usize = 60;

/// Share of the cut line at which the cut's summary starts on a side thread
/// ([`crate::compact::Prefire`]): late enough that a turn this long usually
/// reaches the line, early enough that the summary (14-30 s) is ready by then.
const PREFIRE_PCT: usize = 85;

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

[Sent by the user while you were working. Take it into account as you continue: if it changes the task, follow the new direction; if it asks something, answer it and carry on.]";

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
        // Only the request carries the hint; the stored message stays
        // verbatim.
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
        // Service and deploy configuration: nothing to run, and the nudge
        // listed `orion.service`, `orion.env` and `nftables.nft` as code.
        ".env",
        ".service",
        ".socket",
        ".timer",
        ".nft",
        ".rules",
        ".properties",
        ".confd",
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

/// Masks, when dropped, the known secrets the person typed in this turn's
/// prompt: a production root password stayed in clear text in `messages`
/// and in the search index after it went to the vault.
struct MaskTyped<'a> {
    store: &'a Store,
    session_id: &'a str,
    message_id: i64,
    prompt: &'a str,
    root: bool,
}

impl Drop for MaskTyped<'_> {
    fn drop(&mut self) {
        if !self.root {
            return;
        }
        // Stored as its label, not `[redacted]`: a later turn ("agora
        // cadastre ele") still has something to pass to a device tool.
        let typed: Vec<(String, String)> = zerith_core::secrets::known_secrets()
            .into_iter()
            .filter(|v| self.prompt.contains(v.as_str()))
            .map(|v| {
                let label = zerith_core::secrets::typed_label(&v);
                (v, label)
            })
            .collect();
        if !typed.is_empty() {
            let _ = self
                .store
                .replace_in_message(self.session_id, self.message_id, &typed);
        }
    }
}

/// What the person reads when a turn that asked them something leaves edited
/// code without a test run: the verification note is skipped then.
fn unverified_notice(files: &[String]) -> String {
    let names: Vec<String> = files
        .iter()
        .take(4)
        .map(|f| {
            let f = f.replace('\\', "/");
            format!("`{}`", f.rsplit('/').next().unwrap_or(&f))
        })
        .collect();
    let more = if files.len() > 4 {
        format!(" e mais {}", files.len() - 4)
    } else {
        String::new()
    };
    let n = files.len();
    let s = if n == 1 { "" } else { "s" };
    format!(
        "{n} arquivo{s} editado{s} sem teste neste turno: {}{more}. Peça a verificação na resposta, se quiser.",
        names.join(", ")
    )
}

/// Whether a final answer hands a decision to the person: it ends on a
/// question, or waits for their OK in its last lines. Such a turn ends there.
fn asks_the_person(text: &str) -> bool {
    let trimmed = text.trim_end();
    let start = trimmed.char_indices().rev().nth(299).map_or(0, |(i, _)| i);
    let tail = &trimmed[start..];
    let end = tail.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '*' | '_' | '`' | ')' | '"' | '\'' | '»' | '”')
    });
    if end.ends_with('?') {
        return true;
    }
    let lower = tail.to_lowercase();
    const WAITS: &[&str] = &[
        "seu ok",
        "ok seu",
        "sua aprovação",
        "sua aprovacao",
        "sua confirmação",
        "sua confirmacao",
        "sua autorização",
        "sua autorizacao",
        "sua decisão",
        "sua escolha",
        "me diga",
        "me avise",
        "me confirme",
        "your approval",
        "your confirmation",
        "your go-ahead",
        "your ok",
        "let me know",
    ];
    WAITS.iter().any(|w| lower.contains(w))
}

/// A file that can hold a task written for the agent: `TASK.md`, a spec in
/// text, a README; not code or data.
fn is_task_document(path: &str) -> bool {
    let lower = path.to_ascii_lowercase().replace('\\', "/");
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    match name.rsplit_once('.') {
        Some((_, ext)) => matches!(
            ext,
            "md" | "markdown" | "mdx" | "txt" | "rst" | "adoc" | "org"
        ),
        None => true,
    }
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
                        if crate::verify::is_verification(cmd, exit, "", &project, unverified) {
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
            if crate::verify::is_verification(line, exit, output, &project, unverified) {
                unverified.clear();
            } else {
                let done = crate::verify::checked_files(line, exit, unverified);
                unverified.retain(|u| !done.contains(u));
            }
        }
        // Diagnostics read the code itself: a check of its own.
        "lsp_diagnostics" | "diagnostics" if ok => unverified.clear(),
        "lsp" if ok && args["action"] == "diagnostics" => unverified.clear(),
        _ => {}
    }
}

/// A build or test run in the background counts as verification when its
/// job ends: the notice (`[Job job-2: cargo test 2>&1] terminou (exit 0).`)
/// carries the command and the exit code. Without it, a turn that built and
/// tested in background jobs was told at the end that it "ran nothing".
fn credit_finished_jobs(text: &str, cwd: &Path, unverified: &mut Vec<String>) {
    if unverified.is_empty() {
        return;
    }
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("[Job ") else {
            continue;
        };
        let Some((head, tail)) = rest.split_once("] terminou (") else {
            continue;
        };
        let Some((_, cmd)) = head.split_once(": ") else {
            continue;
        };
        // The notice cuts long commands: a cut one cannot be judged.
        if cmd.ends_with('…') {
            continue;
        }
        let Some(code) = tail.split(')').next() else {
            continue;
        };
        if crate::verify::exit_of(code).is_none() {
            continue;
        }
        track_verification(
            "shell",
            &json!({ "command": cmd }),
            code,
            true,
            cwd,
            unverified,
        );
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

/// A file that draws part of a screen.
fn is_visual(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    !low.contains(".test.")
        && !low.contains(".spec.")
        && [
            ".tsx", ".jsx", ".vue", ".svelte", ".css", ".scss", ".less", ".html",
        ]
        .iter()
        .any(|ext| low.ends_with(ext))
}

/// Screen files edited and not looked at yet: a capture of the screen (or of
/// an image the model opened) clears the list.
fn track_visual(tool: &str, args: &Value, unseen: &mut Vec<String>) {
    let captured = match tool {
        "view_image" => true,
        "browser" | "desktop_inspect" => {
            args["action"] == "screenshot"
                || args["steps"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|s| s["action"] == "screenshot"))
        }
        _ => false,
    };
    if captured {
        unseen.clear();
        return;
    }
    let edited: Vec<&str> = match tool {
        "write_file" | "edit_file" | "multi_edit" => args["path"].as_str().into_iter().collect(),
        "apply_patch" => args["patch"]
            .as_str()
            .unwrap_or("")
            .lines()
            .filter_map(|l| {
                ["*** Add File: ", "*** Update File: ", "*** Move to: "]
                    .iter()
                    .find_map(|h| l.strip_prefix(h))
                    .map(str::trim)
            })
            .collect(),
        _ => return,
    };
    for p in edited.into_iter().filter(|p| is_visual(p)) {
        if !unseen.iter().any(|u| u == p) {
            unseen.push(p.to_string());
        }
    }
}

/// What sends the model back to look at the screen it changed.
fn look_nudge(files: &[String]) -> String {
    let list: Vec<String> = files.iter().take(8).map(|f| format!("- `{f}`")).collect();
    format!(
        "[Tela] Você mudou a interface e não olhou o resultado depois da última edição:\n{}\nAbra a tela (`browser` com `batch`: navigate + viewport + screenshot, ou `desktop_inspect` no app nativo), nas larguras que importam (1440 e 390 px, ou só as da plataforma). Confira texto cortado, itens sobrepostos, alinhamento, contraste e se o que foi pedido mudou mesmo; corrija, olhe de novo e mostre a captura na entrega. Se não der para abrir a tela, diga o motivo. Sua próxima resposta substitui a anterior: repita o relatório completo.\n[aviso automático do Zerith, não escrito pelo usuário]",
        list.join("\n")
    )
}

/// Steps and minutes after which a turn is asked to hand over what works.
const DELIVER_STEPS: usize = 40;
const DELIVER_AFTER: std::time::Duration = std::time::Duration::from_secs(600);

/// Told once to a long turn. It stops nothing.
fn delivery_note(step: usize, elapsed: std::time::Duration) -> Option<String> {
    (step >= DELIVER_STEPS || elapsed >= DELIVER_AFTER).then(|| {
        format!(
            "[Entrega] Este pedido já leva {step} passos e {} min. Se já há algo que funciona, diga agora em uma ou duas frases o que está pronto e onde, e então continue. Se o objetivo é aberto (\"o melhor possível\"), fixe um critério de parada. Antes de repetir muitas vezes uma operação lenta, meça uma e procure modo em lote, cache ou paralelo. Se o trabalho repetiu um procedimento que vai voltar, salve-o como rotina (`execute_code` com `save_as`).",
            elapsed.as_secs() / 60
        )
    })
}

/// What the model reads after writing code that sends commands to network
/// equipment, once per turn. A fix was once delivered as tested with only the
/// provisioning tried: the removal beside it still spoke another family's
/// syntax, and the client found out.
const DEVICE_NUDGE: &str = "[Comandos de equipamento] O código deste pedido envia comandos a equipamentos de rede. Antes de entregar, confira com `net_change` (`dry_run: true`, `device`, `config_commands`) os comandos de TODAS as ações que ele oferece a cada modelo afetado (provisionar, desprovisionar, reprovisionar, consultar), inclusive os que já existiam em templates ou no banco, não só o que foi pedido. Nada é enviado ao equipamento. Corrija o que vier como recusado ou de escrita diferente; o que vier como nunca visto, confirme com uma leitura ou diga no relatório que não foi confirmado. Sua próxima resposta substitui a anterior: repita o relatório completo com o resultado.\n[aviso automático do Zerith, não escrito pelo usuário]";

/// What sends the model back to verify. Shown once per turn.
fn verify_nudge(files: &[String], affected: &[String]) -> String {
    let mut list: Vec<String> = files.iter().take(8).map(|f| format!("- `{f}`")).collect();
    if files.len() > 8 {
        list.push(format!("- ... e mais {}", files.len() - 8));
    }
    // In the language of the rest of the note: an English line in a
    // Portuguese chat pulled the model's next replies to English.
    let hint = if affected.is_empty() {
        String::new()
    } else {
        format!(
            "\nTestes mais estreitos para esses arquivos (comece por eles; amplie se passarem e a mudança for além): {}",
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

/// Whether this session has a background job still running.
fn has_running_job(session_id: &str) -> bool {
    zerith_tools::background_jobs()
        .iter()
        .any(|j| j.session.as_deref() == Some(session_id))
}

/// A `sleep` this long is a wait for something slow, not a pause before a
/// look at a server that is starting.
const JOB_WAIT_FROM: u64 = 60;
/// A job that prints nothing for this long may be hung: back to the model.
const JOB_SILENCE: Duration = Duration::from_secs(20 * 60);

/// Waits for the session's job without spending model steps: a deploy of 20
/// minutes took one step per slice of `sleep`, and was then cut as a loop.
/// Ends when the job does (or anything else wakes a `sleep`), or once it has
/// been silent for `silence` and at least `secs` have passed. True when
/// something happened, false when only time did.
fn wait_on_job(
    secs: u64,
    silence: Duration,
    session_id: &str,
    agent: &AgentOptions<'_>,
    cancel: &Cancel,
) -> (bool, String) {
    let tails = || -> Vec<Option<String>> {
        zerith_tools::background_jobs()
            .iter()
            .filter(|j| j.session.as_deref() == Some(session_id))
            .map(|j| zerith_tools::background_job_tail(&j.id, 3))
            .collect()
    };
    let start = Instant::now();
    let least = start + Duration::from_secs(secs.min(SLEEP_MAX_SECS));
    let most = start + Duration::from_secs(SLEEP_MAX_SECS);
    let (mut seen, mut printed) = (tails(), start);
    let mut moved = false;
    let slice = silence.as_secs().clamp(1, 5);
    let why = loop {
        let text = sleep_until_woken(slice, session_id, agent, cancel);
        if !text.contains(SLEPT_THROUGH) {
            moved = true;
            break text
                .split_once('(')
                .map_or("acordou", |(_, w)| w.trim_end_matches(')'))
                .to_string();
        }
        let now = tails();
        if now != seen {
            (seen, printed, moved) = (now, Instant::now(), true);
        }
        let t = Instant::now();
        if t >= most || (t >= least && (seen.is_empty() || printed.elapsed() >= silence)) {
            break if seen.is_empty() {
                "nenhum job em execução".into()
            } else {
                format!(
                    "o job segue rodando, sem saída nova há {}s",
                    printed.elapsed().as_secs()
                )
            };
        }
    };
    (
        moved,
        format!("esperou {}s pelo job ({why})", start.elapsed().as_secs()),
    )
}

/// `sleep N; rest` (or `&&`, or a new line): the wait and what follows it,
/// empty for a bare `sleep N`.
fn leading_sleep(cmd: &str) -> Option<(u64, &str)> {
    let cmd = cmd.trim_start().strip_prefix("sleep ")?.trim_start();
    let digits = cmd.find(|c: char| !c.is_ascii_digit()).unwrap_or(cmd.len());
    let secs = cmd[..digits].parse().ok()?;
    let rest = &cmd[digits..];
    let rest = rest
        .strip_prefix('s')
        .unwrap_or(rest)
        .trim_start_matches([' ', '\t', '\r']);
    if rest.is_empty() {
        return Some((secs, ""));
    }
    let rest = rest
        .strip_prefix("&&")
        .or_else(|| rest.strip_prefix(';'))
        .or_else(|| rest.strip_prefix('\n'))?;
    Some((secs, rest.trim()))
}

/// A shell `sleep` does not notice that the job it waits for has ended (about
/// 14 minutes of one turn went into that). With a job running, the loop does
/// the waiting itself and the command keeps only what comes after.
fn wait_out_leading_sleep(
    args: &mut serde_json::Value,
    session_id: &str,
    agent: &AgentOptions<'_>,
    cancel: &Cancel,
) {
    use zerith_core::shellparse::Dialect;
    if Dialect::NATIVE() != Dialect::Sh || args["run_in_background"].as_bool() == Some(true) {
        return;
    }
    let Some((secs, rest)) = args["command"].as_str().and_then(leading_sleep) else {
        return;
    };
    if !has_running_job(session_id) && !crate::subagent::background_running(session_id) {
        return;
    }
    let rest = rest.to_string();
    let waited = sleep_until_woken(secs, session_id, agent, cancel);
    // The note is printed by the command itself, so the model sees why the
    // wait was shorter than asked. It carries no quote character of its own.
    let note = format!("echo '[zerith: {waited}]'").replace('\n', " ");
    args["command"] = if rest.is_empty() {
        note.into()
    } else {
        format!("{note}\n{rest}").into()
    };
}

/// How [`sleep_until_woken`] says nothing woke it.
const SLEPT_THROUGH: &str = "tempo cumprido";

/// `sleep`: waits without spending model turns, and wakes early when the
/// person writes, a monitor prints, a background job or subagent finishes, or
/// the turn is stopped. Concept after Codex `sleep` (Apache-2.0) and Claude
/// Code's wake-up idea; no code copied.
fn sleep_until_woken(
    secs: u64,
    session_id: &str,
    agent: &AgentOptions<'_>,
    cancel: &Cancel,
) -> String {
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
        // A background job that ended is news on this channel too.
        if agent.tools.is_some_and(|r| r.host().monitors_have_news()) {
            break "um monitor tem linhas novas ou um job terminou";
        }
        if subagent::background_finished(session_id) {
            break "um subagente em segundo plano terminou; o resultado chega sozinho, como mensagem, neste passo";
        }
        if Instant::now() >= end {
            break SLEPT_THROUGH;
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
/// Children that finished while the parent kept working: their results, and
/// that the others are still running.
fn finished_report(done: &[subagent::Joined]) -> String {
    let mut s = String::from(
        "[Subagente em segundo plano terminou (mensagem automática do Zerith). O resumo é auto-relato: confira o essencial antes de dar como feito. Os que ainda rodam seguem; os resultados deles chegam do mesmo jeito.]",
    );
    for (id, name, r) in done {
        match r {
            Ok(t) => s.push_str(&format!("\n\n## {id} ({name})\n{t}")),
            Err(e) => s.push_str(&format!("\n\n## {id} ({name}) falhou\n{e}")),
        }
    }
    s
}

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

/// The notes the harness adds after a step's results (loop notes, budget,
/// monitors, hooks), as one `<system-reminder>` the model can tell apart
/// from what the person wrote.
fn automatic_notes(notes: &[String]) -> String {
    format!(
        "<system-reminder>\nNotas automáticas do Zerith sobre este passo (não são mensagens do usuário):\n\n{}\n</system-reminder>",
        notes.join("\n\n")
    )
}

/// The effort a turn sends, before `auto` picks one.
#[derive(Debug, PartialEq)]
enum TurnEffort {
    /// This level, or none (`off`).
    Fixed(Option<String>),
    /// `auto`: the picker decides.
    Auto,
}

/// The level the person chose wins as it is (`xhigh` in the chat is
/// `xhigh`); `off` sends none. Nothing chosen (CLI, headless, scripts): the
/// configured level, else Claude at high (it used to run with no effort and
/// so no thinking at all) and other providers at their own default, since
/// some reject a reasoning field.
fn turn_effort(requested: Option<&str>, configured: Option<&str>, claude: bool) -> TurnEffort {
    match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(off) if off.eq_ignore_ascii_case("off") => TurnEffort::Fixed(None),
        Some(auto) if auto.eq_ignore_ascii_case("auto") => TurnEffort::Auto,
        Some(level) => TurnEffort::Fixed(Some(level.to_ascii_lowercase())),
        None => TurnEffort::Fixed(
            configured
                .map(str::to_string)
                .or_else(|| claude.then(|| "high".to_string())),
        ),
    }
}

/// What `auto` sends: the picker's light tiers as they are, and for a heavy
/// task (`high`) the level configured for the model when it is higher. The
/// picker only knows low/medium/high, so before this a person who runs the
/// model at `xhigh` everywhere else never got it in the chat, not even for
/// building an app.
fn auto_effort(picked: &str, configured: Option<&str>) -> String {
    match configured {
        Some(c)
            if picked == "high"
                && zerith_core::settings::effort_rank(c)
                    > zerith_core::settings::effort_rank(picked) =>
        {
            c.to_string()
        }
        _ => picked.to_string(),
    }
}

/// The turn is an orchestrator root: it delegates with `agent` and keeps
/// only the brain tools (see `is_orchestrator_root_tool`).
fn is_orchestrator_parent(agent: &AgentOptions<'_>) -> bool {
    agent.orchestrator
        && agent.subagents.depth == 0
        && agent.tools.is_some_and(|r| r.get("agent").is_some())
}

/// Whether `model` (a route, a bare id or a combo name) runs a Claude model.
fn is_claude_route(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    ["claude", "opus", "sonnet", "haiku", "fable"]
        .iter()
        .any(|k| m.contains(k))
}

/// Stores one tool result and adds it to the turn's history. `ok: false` is
/// kept on the row too, so a later turn replays the same `is_error` and the
/// cached prefix still matches.
fn record(
    store: &Store,
    session_id: &str,
    call: &ToolCall,
    output: &str,
    ok: bool,
    hist: &mut History,
) -> Result<()> {
    let meta = if ok {
        json!({"tool_call_id": call.id})
    } else {
        json!({"tool_call_id": call.id, "is_error": true})
    };
    let id = store.append(
        session_id,
        &NewMessage {
            tool_name: Some(call.name.clone()),
            tool_calls: Some(meta),
            ..NewMessage::new(Role::Tool, output)
        },
    )?;
    let msg = if ok {
        ChatMessage::tool(call.id.clone(), output)
    } else {
        ChatMessage::tool_error(call.id.clone(), output)
    };
    hist.push(msg, id);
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
    depth: usize,
) -> Result<()> {
    if painted.trim().is_empty() {
        return Ok(());
    }
    let why = match err {
        // A subagent is stopped by its parent or its deadline, never by
        // the person typing: "pelo usuário" there was false.
        RunError::Provider(ProviderError::Cancelled) if depth > 0 => "interrompida".to_string(),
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
        record(store, session_id, c, "[cancelado]", false, hist)?;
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

/// The account reached the quota the user set for it.
fn over_quota(store: &Store, cand: &RouteCandidate) -> bool {
    store
        .account_window_stats(&cand.account_id, cand.window_hours)
        .is_ok_and(|s| {
            cand.quota_tokens.is_some_and(|q| s.total_tokens >= q)
                || cand.quota_requests.is_some_and(|q| s.requests >= q)
        })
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
    if over_quota(store, cand) {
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
) -> Result<(StepOut, GatewayOutcome<()>, u64)> {
    let role_kind = if agent.subagents.depth > 0 {
        "subagent"
    } else {
        "main"
    };

    let req_started = Instant::now();
    let mut first_token_ms: Option<u64> = None;
    // A child that finished while the parent waits on the model shows up as
    // the stream goes, not after the next tool call: the card kept spinning
    // for the whole of a long answer.
    let mut last_flush = Instant::now();
    let mut flush_children = |on_event: &mut dyn FnMut(RunEvent)| {
        if last_flush.elapsed() >= Duration::from_millis(500) {
            last_flush = Instant::now();
            subagent::flush(store, session_id, agent.tools, on_event);
        }
    };
    let mut record_ev = |event: StreamEvent,
                         out: &mut StepOut,
                         painted: &mut bool,
                         on_event: &mut dyn FnMut(RunEvent)| {
        flush_children(on_event);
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
                flush_children(&mut *on_event);
            },
            failed,
        )?;
        (out, outcome)
    } else {
        let mut out = StepOut::default();
        let mut painted = false;
        let ready = |cand: &RouteCandidate| {
            store
                .is_account_available(
                    &cand.account_id,
                    cand.window_hours,
                    cand.quota_tokens,
                    cand.quota_requests,
                )
                .unwrap_or(true)
        };
        // Every account waiting out an earlier error: refusing the request
        // unsent blamed a limit nobody had hit. Try them anyway, so it works
        // or shows the real error; only the quota the user set still holds.
        let all_waiting = !gateway.candidates.iter().any(&ready);
        let gw_outcome = gateway.stream_with(
            req,
            cancel,
            |cand| ready(cand) || (all_waiting && !over_quota(store, cand)),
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
    let step_rtk = std::mem::take(pending_rtk_tokens);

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
        saved_tokens: step_rtk,
        status: "ok".to_string(),
        latency_ms: gw_outcome.latency_ms,
        ttft_ms,
        ..NewUsageRecord::default()
    });

    Ok((out, gw_outcome, ttft_ms))
}
