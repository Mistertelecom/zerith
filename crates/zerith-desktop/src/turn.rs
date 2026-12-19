//! One agent turn, assembled the way the core expects it.
//!
//! This is the only place the window touches tools, policy, MCP, skills and
//! plugins. It runs on a worker thread: opening the store, reading settings and
//! loading MCP servers are all disk or network work.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use zerith_memory::{MemoryBackend, SqliteMemory};
use zerith_providers::{Cancel, Client};
use zerith_runtime::{
    run_agent_turn, AgentOptions, ApprovalGate, InboxReceiver, QuestionGate, RunEvent, TurnContext,
};
use zerith_security::{Mode, Policy};
use zerith_sessions::Store;
use zerith_tools::Registry;

use crate::types::QuestionView;

/// What the turn needs from the window, resolved before the thread starts.
pub struct Setup {
    pub root: PathBuf,
    pub db: PathBuf,
    /// The folder tools act on, and where project instructions are read.
    pub workspace: PathBuf,
    pub mode: Mode,
    pub memory_paused: bool,
    pub agent: Option<String>,
    pub reasoning_effort: Option<String>,
    pub orchestrator: bool,
    pub executor_model: Option<String>,
    pub mcp_cache: Option<Arc<crate::state::McpCache>>,
    /// Registers and returns a cancellable token when background pre-compaction spawns.
    pub register_precompact: Option<Arc<dyn Fn() -> Cancel + Send + Sync>>,
}

/// Terminal classification of [`run`] for desktop notifications and callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    Done,
    Cancelled,
    Failed(String),
}

/// One thing that happened during the turn, already shaped for the window.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TurnEvent {
    Delta {
        text: String,
    },
    Reasoning {
        text: String,
    },
    Step {
        n: usize,
    },
    ToolCall {
        id: String,
        name: String,
        args: String,
    },
    ToolResult {
        id: String,
        name: String,
        ok: bool,
        preview: String,
    },
    Approval {
        id: u64,
        tool: String,
        summary: String,
        /// The rule "sempre neste projeto" saves; absent: not offered.
        always: Option<String>,
    },
    /// A line for the person: an allow rule was saved, and where.
    Notice {
        text: String,
    },
    Usage {
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        ttft_ms: u64,
        window: u64,
    },
    Compacted {
        before: usize,
        after: usize,
    },
    /// The history was summarized before the turn because it neared the
    /// model's context window.
    AutoCompacted {
        before: usize,
        after: usize,
    },
    Tasks {
        items: Vec<zerith_sessions::Todo>,
    },
    Subagent {
        id: String,
        name: String,
        state: String,
        summary: String,
        model: String,
    },
    SubagentChange {
        id: String,
        change: zerith_tools::AgentFileChange,
    },
    Question {
        id: u64,
        questions: Vec<QuestionView>,
    },
    Route {
        account_id: String,
        provider: String,
        model: String,
        attempts: usize,
    },
    Saved {
        tool: String,
        before: u64,
        after: u64,
    },
    ToolProgress {
        tool_call_id: Option<String>,
        tool: String,
        chunk: String,
    },
    Steered {
        text: String,
    },
    SkillsLoaded {
        names: Vec<String>,
    },
    /// The permission mode changed mid-turn (the plan was approved, or the
    /// model entered plan). `mode` is spelled like `send_turn`'s `mode` arg,
    /// so the window stores it and sends it back on the next turn.
    ModeChanged {
        mode: String,
    },
    Done {
        stored: Option<i64>,
        user_message_id: Option<i64>,
        text: String,
        prompt_tokens: u64,
        completion_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        saved_tokens: u64,
        model_used: Option<String>,
    },
    Failed {
        message: String,
    },
    /// `/goal`: uma linha por rodada (`state` = `continue`) e o veredito
    /// final (`done`, `blocked`, `cancelled`, `failed`).
    Goal {
        state: String,
        text: String,
    },
}

/// Translates the runtime's event into the window's shape. `None` means the
/// window does not care (it never does for an unknown event).
fn shape(ev: RunEvent) -> Option<TurnEvent> {
    Some(match ev {
        RunEvent::Delta(text) => TurnEvent::Delta { text },
        RunEvent::Reasoning(text) => TurnEvent::Reasoning { text },
        RunEvent::Done { .. } | RunEvent::SubagentUsage { .. } => return None,
        RunEvent::Step { n } => TurnEvent::Step { n },
        RunEvent::ToolCall { id, name, args } => TurnEvent::ToolCall { id, name, args },
        RunEvent::ToolResult {
            id,
            name,
            ok,
            output_preview,
        } => TurnEvent::ToolResult {
            id,
            name,
            ok,
            preview: output_preview,
        },
        RunEvent::ApprovalNeeded {
            id,
            tool,
            summary,
            always,
        } => TurnEvent::Approval {
            id,
            tool,
            summary,
            always,
        },
        RunEvent::Notice { text } => TurnEvent::Notice { text },
        RunEvent::Usage {
            input,
            output,
            cache_read,
            cache_write,
            ttft_ms,
            window,
        } => TurnEvent::Usage {
            input,
            output,
            cache_read,
            cache_write,
            ttft_ms,
            window,
        },
        RunEvent::Compacted { before, after } => TurnEvent::Compacted { before, after },
        RunEvent::Tasks { items } => TurnEvent::Tasks { items },
        RunEvent::Subagent {
            id,
            name,
            state,
            summary,
            model,
        } => TurnEvent::Subagent {
            id,
            name,
            state,
            summary,
            model,
        },
        RunEvent::SubagentChange { id, change } => TurnEvent::SubagentChange { id, change },
        RunEvent::Question { id, questions } => TurnEvent::Question {
            id,
            questions: questions.iter().map(QuestionView::of).collect(),
        },
        RunEvent::Route {
            account_id,
            provider,
            model,
            attempts,
        } => TurnEvent::Route {
            account_id,
            provider,
            model,
            attempts,
        },
        RunEvent::TokenSaved {
            tool,
            before_bytes,
            after_bytes,
            ..
        } => TurnEvent::Saved {
            tool,
            before: before_bytes as u64,
            after: after_bytes as u64,
        },
        RunEvent::ToolProgress {
            tool_call_id,
            tool,
            chunk,
        } => TurnEvent::ToolProgress {
            tool_call_id,
            tool,
            chunk,
        },
        RunEvent::Steered { text } => TurnEvent::Steered { text },
        RunEvent::SkillsLoaded { names } => TurnEvent::SkillsLoaded { names },
    })
}

/// Summarizes a conversation in the background before its next turn, the
/// way the turn itself would (same settings, account and comfort cap).
/// For an imported chat opened in the window: its first turn in Zerith no
/// longer waits for the summary of months of history. Returns whether a
/// summary was written. Never fails loudly: the turn still compacts.
pub fn warm(root: &Path, db: &Path, session_id: &str, model: &str, cancel: &Cancel) -> bool {
    let Ok(store) = Store::open(db) else {
        return false;
    };
    if !zerith_runtime::compact::is_imported(&store, session_id) {
        return false;
    }
    let paths = zerith_core::Paths::with_root(root);
    let workspace = session_workspace(db, session_id);
    let cfg = zerith_core::Settings::load(&paths, Some(&workspace)).settings;
    let Some(provider) = crate::wire::configured_providers_from(&cfg, root)
        .into_iter()
        .next()
    else {
        return false;
    };
    let Ok(client) = Client::new(provider) else {
        return false;
    };
    let history = cfg.profile.limits().history_window;
    matches!(
        zerith_runtime::compact::auto_compact_routed(
            &store, &cfg, &client, session_id, model, history, cancel,
        ),
        Ok(Some(_))
    )
}

/// Runs the turn to completion. Blocking: call it on a worker thread.
#[allow(clippy::too_many_arguments)]
pub fn run(
    setup: &Setup,
    session_id: &str,
    model: &str,
    prompt: &str,
    cancel: &Cancel,
    approvals: &ApprovalGate,
    questions: &QuestionGate,
    inbox: Option<&InboxReceiver>,
    on: &mut dyn FnMut(TurnEvent),
) -> Result<TurnOutcome, String> {
    let store = Store::open(&setup.db).map_err(|e| e.to_string())?;
    if let Some(payload) = zerith_runtime::memory_request::payload(prompt) {
        if cancel.is_cancelled() {
            return Ok(TurnOutcome::Cancelled);
        }
        let memory = (!setup.memory_paused)
            .then(|| SqliteMemory::open(&setup.db).ok())
            .flatten();
        let scope = zerith_memory::Scope::workspace(&setup.workspace);
        let report = zerith_runtime::memory_request::save_turn(
            &store,
            memory.as_ref().map(|m| m as &dyn MemoryBackend),
            Some(&scope),
            session_id,
            prompt,
            payload,
        )
        .map_err(|e| e.to_string())?;
        on(TurnEvent::Done {
            stored: Some(report.message_id),
            user_message_id: report.user_message_id,
            text: report.text,
            prompt_tokens: 0,
            completion_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            saved_tokens: 0,
            model_used: None,
        });
        return Ok(TurnOutcome::Done);
    }
    // The chat's folder is gone: the turn runs in another one (commands,
    // project memory and the undo snapshot follow it), so say which.
    if let Some(gone) = missing_workspace(&setup.db, session_id) {
        on(TurnEvent::Notice {
            text: format!(
                "A pasta desta conversa ({}) não existe mais: este turno roda em {}. Se não for essa, escolha a pasta certa para a conversa.",
                gone.display(),
                setup.workspace.display()
            ),
        });
    }
    let paths = zerith_core::Paths::with_root(&setup.root);
    let cfg = zerith_core::Settings::load(&paths, Some(&setup.workspace)).settings;
    // Usually already up (started with the app). One that died restarts in the
    // background; this turn goes direct instead of waiting for the boot.
    zerith_runtime::bili::ensure(&setup.root, cfg.context.billion_context, false);
    // `configured_providers_from` reuses the already-loaded `Settings` so we
    // never parse settings.toml twice per turn.
    let provider = crate::wire::configured_providers_from(&cfg, &setup.root)
        .into_iter()
        .next()
        .ok_or_else(|| "Nenhum provedor configurado".to_string())?;
    let client = Client::new(provider).map_err(|e| zerith_providers::explain::headline(&e))?;
    run_with_loaded(
        &store, &paths, cfg, &client, setup, session_id, model, prompt, cancel, approvals,
        questions, inbox, on,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_with_loaded(
    store: &Store,
    paths: &zerith_core::Paths,
    cfg: zerith_core::Settings,
    client: &Client,
    setup: &Setup,
    session_id: &str,
    model: &str,
    prompt: &str,
    cancel: &Cancel,
    approvals: &ApprovalGate,
    questions: &QuestionGate,
    inbox: Option<&InboxReceiver>,
    on: &mut dyn FnMut(TurnEvent),
) -> Result<TurnOutcome, String> {
    // User messages replayed per turn: the execution profile's, as in the CLI.
    let limits = cfg.profile.limits();
    let history = limits.history_window;

    let memory = if setup.memory_paused {
        None
    } else {
        SqliteMemory::open(&setup.db).ok()
    };
    let scope = zerith_memory::Scope::workspace(&setup.workspace);
    if let Some(mem) = &memory {
        if let Ok(devs) = zerith_tools::network::load_inventory(&setup.workspace, Some(&setup.root))
        {
            let user_scope = scope
                .as_str()
                .rsplit(zerith_memory::SEP)
                .next()
                .unwrap_or(scope.as_str());
            let mut seen_clients = std::collections::HashSet::new();
            for d in devs {
                if let Some(c) = d.client.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if seen_clients.insert(c.to_lowercase()) {
                        let _ = mem.ensure_entity_page(user_scope, c);
                    }
                }
            }
        }
    }
    let contrib = zerith_plugins::Library::open(&setup.root.join("plugins"))
        .and_then(|l| l.contributions())
        .ok();
    let mut settings = cfg;
    if let Some(c) = &contrib {
        c.apply_hooks(&mut settings);
    }
    if let Some(exec_m) = setup
        .executor_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        settings.routing.subagent_model = Some(exec_m.to_string());
    }
    // A broken rule fails the turn out loud: dropping it would run the turn
    // with no tools and no word why.
    let mut policy = Some(
        Policy::from_settings(&settings, &setup.workspace)
            .map_err(|e| format!("Permissões inválidas nas configurações: {e}"))?
            .with_handle(zerith_security::ModeHandle::new(setup.mode)),
    );

    let mut tools = Registry::new();
    let build_mcp = || {
        let mut reg = zerith_mcp::McpRegistry::load(paths, Some(&setup.workspace));
        if let Some(c) = &contrib {
            reg.extend(c.mcp.iter().map(|(_, s)| s.clone()).collect());
        }
        reg
    };
    let mcp: Arc<zerith_mcp::McpRegistry> = match &setup.mcp_cache {
        Some(cache) => {
            let fp = crate::state::mcp_config_fingerprint(&setup.root, &setup.workspace);
            cache.get_or_build(&setup.workspace, fp, limits.cache_entries, build_mcp)
        }
        None => Arc::new(build_mcp()),
    };
    let _ = mcp.register_into(&mut tools);
    let prompt = if mcp.is_empty() {
        prompt.to_string()
    } else {
        let (expanded, errors) = mcp.expand_mentions(prompt);
        for e in &errors {
            eprintln!("zerith-desktop: {e}");
        }
        expanded
    };
    let prompt = zerith_tools::expand_file_mentions(&prompt, &setup.workspace);

    let guards = policy
        .as_mut()
        .map(|p| zerith_runtime::guards::Guards::new(settings.clone(), p, session_id.to_string()));
    if let Some(g) = &guards {
        tools.register(g.enter_plan_mode_tool());
        tools.register(g.exit_plan_mode_tool());
    }
    if let Some(p) = policy.as_ref() {
        let have: Vec<String> = tools.specs().iter().map(|s| s.name.clone()).collect();
        for t in zerith_tools::authoring_tools(zerith_tools::Authoring {
            paths: paths.clone(),
            project_dir: Some(setup.workspace.clone()),
            tools: have,
            mode: p.mode().settings_name().to_string(),
        }) {
            tools.register(t);
        }
    }

    let skills = zerith_skills::Library::open(setup.root.join("skills"))
        .ok()
        .map(|l| match &contrib {
            Some(c) => l.with_extra(c.skill_dirs()),
            None => l,
        });
    let extra = contrib.as_ref().map(|c| c.agents.as_slice()).unwrap_or(&[]);
    let agent = setup.agent.as_ref().and_then(|n| {
        zerith_core::agents::find_with_extra(paths, Some(&setup.workspace), extra, n)
    });

    if cancel.is_cancelled() {
        return Ok(TurnOutcome::Cancelled);
    }

    let routed_ctx_limit = zerith_runtime::resolve_gateway(&settings, model, client.config())
        .0
        .candidates
        .into_iter()
        .next()
        .and_then(|c| c.config.context_limit);
    auto_compact(
        store, &settings, client, session_id, model, history, cancel, on,
    );

    if cancel.is_cancelled() {
        return Ok(TurnOutcome::Cancelled);
    }

    let mut mode_watch = policy.as_mut().map(|p| {
        let h = p.mode_handle();
        let now = h.get();
        (h, now)
    });
    let mut digest = zerith_runtime::learn::TurnDigest::new(&prompt);
    let mut subagent_activity = std::collections::BTreeMap::<String, serde_json::Value>::new();
    let result = run_agent_turn(
        store,
        client,
        TurnContext {
            memory: memory.as_ref().map(|m| m as &dyn MemoryBackend),
            scope: Some(&scope),
            skills: skills.as_ref(),
            agent: agent.as_ref(),
            settings: Some(&settings),
            project_dir: Some(&setup.workspace),
            no_project_instructions: false,
        },
        AgentOptions {
            tools: policy.is_some().then_some(&tools),
            policy: policy.as_ref(),
            approvals: Some(approvals),
            questions: Some(questions),
            middleware: guards
                .into_iter()
                .map(|g| Box::new(g) as Box<dyn zerith_runtime::Middleware + Send + Sync>)
                .collect(),
            spill_dir: Some(setup.root.join("spill")),
            history,
            max_steps: limits.max_steps,
            inbox,
            reasoning_effort: setup.reasoning_effort.clone(),
            orchestrator: setup.orchestrator,
            executor_model: setup.executor_model.clone(),
            ..AgentOptions::default()
        },
        session_id,
        model,
        &prompt,
        cancel,
        |ev| {
            digest.observe(&ev);
            match &ev {
                RunEvent::Subagent {
                    id,
                    name,
                    model,
                    state,
                    summary,
                } => {
                    let entry = subagent_activity
                        .entry(id.clone())
                        .or_insert_with(|| serde_json::json!({"id": id, "changes": []}));
                    entry["name"] = name.as_str().into();
                    if !model.is_empty() {
                        entry["model"] = model.as_str().into();
                    }
                    entry["state"] = state.as_str().into();
                    entry["summary"] = summary.as_str().into();
                }
                RunEvent::SubagentChange { id, change } => {
                    let entry = subagent_activity
                        .entry(id.clone())
                        .or_insert_with(|| serde_json::json!({"id": id, "changes": []}));
                    if let Some(changes) = entry["changes"].as_array_mut() {
                        changes.push(serde_json::json!(change));
                    }
                }
                _ => {}
            }
            if let Some(ev) = shape(ev) {
                on(ev);
            }
            // Tools (exit/enter_plan_mode) switch the handle while they run;
            // tell the window, or its next turn sends the old mode again.
            if let Some((h, seen)) = mode_watch.as_mut() {
                let now = h.get();
                if now != *seen {
                    *seen = now;
                    on(TurnEvent::ModeChanged {
                        mode: mode_name(now).into(),
                    });
                }
            }
        },
    );

    match result {
        Ok(r) => {
            digest.answer = r.text.clone();
            if !subagent_activity.is_empty() {
                let cards: Vec<_> = subagent_activity.into_values().collect();
                if let Err(error) =
                    store.set_subagent_activity(session_id, r.message_id, &serde_json::json!(cards))
                {
                    eprintln!("zerith-desktop: subagent activity could not be saved: {error}");
                }
            }
            // The sidebar draws the provider's logo from these columns.
            let provider = r
                .account_id
                .as_deref()
                .and_then(|id| settings.account(id))
                .map(|a| a.provider.clone());
            let _ =
                store.set_session_model(session_id, r.model_used.as_deref(), provider.as_deref());
            on(TurnEvent::Done {
                stored: Some(r.message_id),
                user_message_id: r.user_message_id,
                text: r.text,
                prompt_tokens: r.prompt_tokens,
                completion_tokens: r.completion_tokens,
                cache_read_tokens: r.cache_read_tokens,
                cache_write_tokens: r.cache_write_tokens,
                saved_tokens: r.saved_tokens,
                model_used: r.model_used.clone(),
            });
            // Best-effort background pre-compaction when context usage sits in [70%, 85%).
            let model_for_win = r.model_used.as_deref().unwrap_or(model);
            let ctx_limit = routed_ctx_limit
                .or(client.config().context_limit)
                .or_else(|| zerith_providers::models::context_window(model_for_win));
            if let Some(win) = ctx_limit.filter(|&w| w > 0) {
                // The last request's prompt is the window's fill; the
                // turn's sum counts the same history once per step.
                let pct = r.last_prompt_tokens.saturating_mul(100) / u64::from(win);
                // Past the comfort cap too: on a 1M window 70% is never met,
                // and the next turn paid the summary before it could start.
                // Done here, between turns, the next one starts small.
                let comfort = settings.context.comfort_tokens as u64;
                let over_comfort = comfort > 0 && r.last_prompt_tokens > comfort;
                if (70..85).contains(&pct) || over_comfort {
                    let db_bg = setup.db.clone();
                    let settings_bg = settings.clone();
                    let cfg_bg = client.config().clone();
                    let sid_bg = session_id.to_string();
                    let model_bg = model.to_string();
                    let bg_cancel = setup
                        .register_precompact
                        .as_ref()
                        .map_or_else(Cancel::default, |f| f());
                    std::thread::spawn(move || {
                        if bg_cancel.is_cancelled() {
                            return;
                        }
                        if let (Ok(bg_store), Ok(bg_client)) =
                            (Store::open(&db_bg), Client::new(cfg_bg))
                        {
                            let _ = zerith_runtime::compact::pre_compact_routed(
                                &bg_store,
                                &settings_bg,
                                &bg_client,
                                &sid_bg,
                                &model_bg,
                                history,
                                &bg_cancel,
                            );
                        }
                    });
                }
            }
            // After Done, on its own thread: the answer never waits for it.
            crate::learn::spawn(crate::learn::Job {
                root: setup.root.clone(),
                db: setup.db.clone(),
                fallback: client.config().clone(),
                settings,
                session_id: session_id.to_string(),
                model: model.to_string(),
                memory_paused: setup.memory_paused,
                scope: scope.clone(),
                digest,
            });
            Ok(TurnOutcome::Done)
        }
        Err(zerith_runtime::RunError::Provider(zerith_providers::ProviderError::Cancelled)) => {
            Ok(TurnOutcome::Cancelled)
        }
        Err(e) => {
            let msg = match &e {
                zerith_runtime::RunError::Provider(p) => zerith_providers::explain::headline(p),
                other => other.to_string(),
            };
            on(TurnEvent::Failed {
                message: msg.clone(),
            });
            Ok(TurnOutcome::Failed(msg))
        }
    }
}

/// Summarizes the history before the turn when it passed 75% of the model's
/// window, with the model and account the turn is routed to. Never fails the
/// turn: the runtime still trims under pressure if this did not run.
#[allow(clippy::too_many_arguments)]
fn auto_compact(
    store: &Store,
    settings: &zerith_core::Settings,
    client: &Client,
    session_id: &str,
    model: &str,
    history: usize,
    cancel: &Cancel,
    on: &mut dyn FnMut(TurnEvent),
) {
    match zerith_runtime::compact::auto_compact_routed(
        store, settings, client, session_id, model, history, cancel,
    ) {
        Ok(Some(r)) => on(TurnEvent::AutoCompacted {
            before: r.tokens_before,
            after: r.tokens_after,
        }),
        Ok(None) => {}
        Err(e) => eprintln!("zerith-desktop: resumo automático falhou: {e}"),
    }
}

/// The inverse of [`parse_mode`]: the spelling the window sends.
pub fn mode_name(m: Mode) -> &'static str {
    match m {
        Mode::Default => "default",
        Mode::AcceptEdits => "acceptEdits",
        Mode::Plan => "plan",
        Mode::AutoSafe => "autoSafe",
        Mode::DontAsk | Mode::Bypass => "bypass",
    }
}

/// The mode a stored value means. Unknown strings fall back to the safest one.
pub fn parse_mode(s: &str) -> Mode {
    match s {
        "acceptEdits" | "accept_edits" => Mode::AcceptEdits,
        "plan" => Mode::Plan,
        "autoSafe" | "auto_safe" | "auto-safe" => Mode::AutoSafe,
        // The window no longer offers `dontAsk`; an old saved value keeps its
        // meaning: never ask, deny what would ask. Mapping it to Bypass made
        // the strictest automatic mode run everything.
        "dontAsk" | "dont_ask" => Mode::DontAsk,
        "bypass" => Mode::Bypass,
        _ => Mode::Default,
    }
}

/// Where a conversation with no folder of its own starts: the folder the app
/// was launched from, unless that folder means nothing (the exe's own folder or
/// System32, which is what the Start menu hands a process), then the home.
pub fn default_workspace() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(".").to_path_buf());
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    launch_dir(std::env::current_dir().ok(), exe_dir.as_deref(), home)
}

fn launch_dir(cwd: Option<PathBuf>, exe_dir: Option<&Path>, home: PathBuf) -> PathBuf {
    let meaningless = |d: &Path| {
        let s = d.to_string_lossy().to_ascii_lowercase();
        Some(d) == exe_dir || s.ends_with("system32") || s.ends_with("syswow64")
    };
    match cwd {
        Some(d) if !meaningless(&d) => d,
        _ => home,
    }
}

/// The folder a new conversation gets: the newest one still on disk, else
/// [`default_workspace`].
pub fn last_workspace(db: &Path) -> PathBuf {
    // Never create a database just to read a folder name.
    if !db.is_file() {
        return default_workspace();
    }
    Store::open(db)
        .and_then(|st| st.recent_workspaces(10))
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.is_dir())
        .unwrap_or_else(default_workspace)
}

/// The folder a turn of `session` runs in: its own; else the same path on
/// another drive letter (a disk that came back as another letter, a project
/// copied from F: to D:), which becomes the session's folder; else
/// [`last_workspace`] (sessions made before folders existed, or whose folder
/// was deleted), which [`missing_workspace`] lets the turn say out loud.
pub fn session_workspace(db: &Path, session: &str) -> PathBuf {
    let Ok(st) = Store::open(db) else {
        return last_workspace(db);
    };
    match st.workspace(session).ok().flatten().map(PathBuf::from) {
        Some(p) if p.is_dir() => p,
        Some(p) => match relocated(&p, |c| c.is_dir()) {
            Some(found) => {
                let _ = st.set_workspace(session, &found.to_string_lossy());
                // The project's memory is keyed by its folder: it moves too.
                if let Ok(mem) = SqliteMemory::open(db) {
                    let _ = mem.move_project(&p, &found);
                }
                found
            }
            None => last_workspace(db),
        },
        None => last_workspace(db),
    }
}

/// The session's own folder when it is gone (and was not found on another
/// drive): the turn then runs elsewhere, and must say so.
pub fn missing_workspace(db: &Path, session: &str) -> Option<PathBuf> {
    let saved = Store::open(db)
        .and_then(|st| st.workspace(session))
        .ok()
        .flatten()
        .map(PathBuf::from)?;
    (!saved.is_dir()).then_some(saved)
}

/// `F:\a\b` as the first `<letter>:\a\b` that `exists` (C: to Z:).
fn relocated(p: &Path, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let s = p.to_str()?;
    let b = s.as_bytes();
    let drive = b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    if !drive || !matches!(b[2], b'\\' | b'/') {
        return None;
    }
    let own = b[0].to_ascii_uppercase();
    (b'C'..=b'Z')
        .filter(|&l| l != own)
        .map(|l| PathBuf::from(format!("{}{}", l as char, &s[1..])))
        .find(|c| exists(c))
}

/// `/goal <objetivo>`: [`run`] uma vez por rodada até o juiz de
/// [`zerith_runtime::goal`] dar o objetivo como cumprido ou bloqueado. O
/// corpo do turno não muda: cada rodada é um turno comum, com a instrução do
/// objetivo como prompt. Uma nota `Goal` por rodada e uma no fim; cancelar o
/// turno (botão de parar) cancela o objetivo.
#[allow(clippy::too_many_arguments)]
pub fn run_goal(
    setup: &Setup,
    session_id: &str,
    model: &str,
    objective: &str,
    cancel: &Cancel,
    approvals: &ApprovalGate,
    questions: &QuestionGate,
    inbox: Option<&InboxReceiver>,
    on: &mut dyn FnMut(TurnEvent),
) -> Result<TurnOutcome, String> {
    use zerith_runtime::goal;
    let store = Store::open(&setup.db).map_err(|e| e.to_string())?;
    let paths = zerith_core::Paths::with_root(&setup.root);
    let settings = zerith_core::Settings::load(&paths, Some(&setup.workspace)).settings;
    zerith_runtime::bili::ensure(&setup.root, settings.context.billion_context, false);
    let provider = crate::wire::configured_providers_from(&settings, &setup.root)
        .into_iter()
        .next()
        .ok_or_else(|| "Nenhum provedor configurado".to_string())?;
    let client = Client::new(provider).map_err(|e| zerith_providers::explain::headline(&e))?;
    let judge = goal::ClientJudge::new(Some(&settings), &client, model);
    on(TurnEvent::Goal {
        state: "start".into(),
        text: format!("Objetivo ativo (juiz: {}): {objective}", judge.model),
    });
    let mut last = TurnOutcome::Done;
    // `turn` e `note` emitem pelo mesmo `on`.
    let on = std::cell::RefCell::new(on);
    let out = goal::run(
        objective,
        &judge,
        cancel,
        goal::MAX_ROUNDS,
        |_, prompt| {
            let mut ev = goal::Evidence::new(&setup.workspace);
            let mut on = on.borrow_mut();
            // Só os eventos que o juiz lê; a janela recebe todos.
            let mut tap = |e: TurnEvent| {
                match &e {
                    TurnEvent::ToolCall { id, name, args } => ev.observe(&RunEvent::ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        args: args.clone(),
                    }),
                    TurnEvent::ToolResult {
                        id,
                        name,
                        ok,
                        preview,
                    } => ev.observe(&RunEvent::ToolResult {
                        id: id.clone(),
                        name: name.clone(),
                        ok: *ok,
                        output_preview: preview.clone(),
                    }),
                    _ => {}
                }
                (*on)(e);
            };
            let mut answer = String::new();
            let mut tap_done = |e: TurnEvent| {
                if let TurnEvent::Done { text, .. } = &e {
                    answer = text.clone();
                }
                tap(e);
            };
            last = run_with_loaded(
                &store,
                &paths,
                settings.clone(),
                &client,
                setup,
                session_id,
                model,
                prompt,
                cancel,
                approvals,
                questions,
                inbox,
                &mut tap_done,
            )?;
            match &last {
                TurnOutcome::Done => Ok(goal::Round {
                    answer,
                    evidence: ev,
                }),
                TurnOutcome::Cancelled => Err("cancelado".into()),
                TurnOutcome::Failed(e) => Err(e.clone()),
            }
        },
        |line| {
            (*on.borrow_mut())(TurnEvent::Goal {
                state: "continue".into(),
                text: line.to_string(),
            })
        },
    );
    (*on.borrow_mut())(TurnEvent::Goal {
        state: out.end.label().into(),
        text: out.line(),
    });
    Ok(match out.end {
        goal::End::Cancelled => TurnOutcome::Cancelled,
        // `run` já emitiu o `Failed` do turno.
        goal::End::Failed if matches!(last, TurnOutcome::Failed(_)) => last,
        // Erro antes do turno (provedor, store): quem chamou emite o `Failed`.
        goal::End::Failed => return Err(out.reason),
        goal::End::Done | goal::End::Blocked => TurnOutcome::Done,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zerith_sessions::SessionSource;

    fn scratch(tag: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-scratch")
            .join(tag);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Each conversation runs in its own folder; one without a folder (or
    /// whose folder is gone) takes the newest folder still on disk.
    #[test]
    fn a_turn_runs_in_its_sessions_folder() {
        let d = scratch("session-workspace");
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let db = d.join("zerith.db");
        let st = Store::open(&db).unwrap();
        let s1 = st.create_session("um", SessionSource::Native).unwrap();
        let s2 = st.create_session("dois", SessionSource::Native).unwrap();
        st.set_workspace(&s1.id, &a.to_string_lossy()).unwrap();
        assert_eq!(session_workspace(&db, &s1.id), a);
        assert_eq!(session_workspace(&db, &s2.id), a, "sem pasta: a última");
        st.set_workspace(&s2.id, &b.to_string_lossy()).unwrap();
        assert_eq!(session_workspace(&db, &s2.id), b);
        assert_eq!(session_workspace(&db, &s1.id), a, "cada uma a sua");
        std::fs::remove_dir_all(&b).unwrap();
        assert_eq!(session_workspace(&db, &s2.id), a, "pasta apagada");
        assert_eq!(missing_workspace(&db, &s2.id), Some(b), "e o turno avisa");
        assert_eq!(missing_workspace(&db, &s1.id), None);
    }

    /// A project on F: that is now on D: (same path, another letter) is
    /// found, not swapped for whatever chat ran last.
    #[test]
    fn a_folder_that_changed_drive_is_found() {
        let gone = Path::new(r"F:\PROJETOS TESTE\SAMPLE-APP");
        let on_d = |c: &Path| c == Path::new(r"D:\PROJETOS TESTE\SAMPLE-APP");
        assert_eq!(
            relocated(gone, on_d),
            Some(PathBuf::from(r"D:\PROJETOS TESTE\SAMPLE-APP"))
        );
        assert_eq!(relocated(gone, |_| false), None);
        assert_eq!(relocated(Path::new("/home/u/proj"), |_| true), None);
    }

    #[test]
    fn mode_names_round_trip_through_parse_mode() {
        for m in [Mode::Default, Mode::AcceptEdits, Mode::Plan, Mode::Bypass] {
            assert_eq!(parse_mode(mode_name(m)), m);
        }
        // An old saved "dontAsk" is the strictest automatic mode, not Bypass.
        assert_eq!(parse_mode("dontAsk"), Mode::DontAsk);
        let ev = TurnEvent::ModeChanged {
            mode: mode_name(Mode::AcceptEdits).into(),
        };
        assert_eq!(
            serde_json::to_value(&ev).unwrap(),
            serde_json::json!({"type": "modeChanged", "mode": "acceptEdits"})
        );
    }

    #[test]
    fn the_start_menu_folder_falls_back_to_home() {
        let home = PathBuf::from("home");
        let exe = PathBuf::from("app");
        let proj = PathBuf::from("proj");
        let sys = PathBuf::from("C:/Windows/System32");
        assert_eq!(
            launch_dir(Some(proj.clone()), Some(&exe), home.clone()),
            proj
        );
        assert_eq!(
            launch_dir(Some(exe.clone()), Some(&exe), home.clone()),
            home
        );
        assert_eq!(launch_dir(Some(sys), Some(&exe), home.clone()), home);
        assert_eq!(launch_dir(None, None, home.clone()), home);
    }

    #[test]
    fn done_event_serializes_user_message_id_in_camel_case() {
        let ev = TurnEvent::Done {
            stored: Some(42),
            user_message_id: Some(41),
            text: "ok".into(),
            prompt_tokens: 10,
            completion_tokens: 5,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            saved_tokens: 0,
            model_used: None,
        };
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "done");
        assert_eq!(v["stored"], 42);
        assert_eq!(v["userMessageId"], 41);
    }

    #[test]
    fn tool_progress_event_serializes_tool_call_id_in_camel_case() {
        let shaped = shape(RunEvent::ToolProgress {
            tool_call_id: Some("call_123".into()),
            tool: "net_broadcast".into(),
            chunk: "[ok] core-01 (142ms)\n".into(),
        })
        .unwrap();
        let v = serde_json::to_value(&shaped).unwrap();
        assert_eq!(v["type"], "toolProgress");
        assert_eq!(v["toolCallId"], "call_123");
        assert_eq!(v["tool"], "net_broadcast");
        assert_eq!(v["chunk"], "[ok] core-01 (142ms)\n");

        let unlinked = shape(RunEvent::ToolProgress {
            tool_call_id: None,
            tool: "shell".into(),
            chunk: "tick\n".into(),
        })
        .unwrap();
        let v2 = serde_json::to_value(&unlinked).unwrap();
        assert_eq!(v2["type"], "toolProgress");
        assert!(v2["toolCallId"].is_null());
    }
}
