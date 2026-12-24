//! One agent turn, from user text to a stored assistant message.
//!
//! The whole harness lives here rather than in the CLI, because the same turn
//! has to run from the shell, from the desktop window and from a future RPC host.
//!
//! Two rules, both from the spec:
//!
//! 1. **A message the user saw is committed.** The user message is appended
//!    before the request goes out, so a crash mid-turn loses the answer, never
//!    the question.
//! 2. **Streaming does not write per delta.** Tokens are shown as they arrive
//!    and the assistant message is written once, whole, when the turn closes.
//!
//! The tool loop is in [`agent`]; the plain turn is that loop with tools off.

pub mod agent;
pub mod bili;
pub mod btw;
mod budget;
pub mod bundled;
mod case;
mod claims;
mod clock;
mod code_exec;
pub mod compact;
pub mod cost;
pub mod decision;
pub mod events;
mod fast_apply;
mod finish;
pub mod goal;
pub mod guards;
mod isolate;
mod lang;
pub mod learn;
pub mod memory_request;
mod network_mode;
mod picks;
pub mod pipeline;
pub mod plan;
pub mod playbook;
pub mod question;
pub mod review;
pub mod routines;
pub mod spill;
mod stuck;
pub mod subagent;
mod tasks;
pub mod tokensaver;
mod verify;
pub mod vision;

pub use agent::{
    approval_channel, approval_channel_with_grants, approval_grant_key, inbox_channel,
    run_agent_turn, AgentOptions, Approval, ApprovalGate, ApprovalSender, InboxReceiver,
    InboxSender, PromptGuard, SharedGrants, DEFAULT_MAX_PARALLEL_TOOLS, DEFAULT_MAX_STEPS,
};
pub use compact::{compact_now, CompactReport, Summarizer};
pub use events::{cancel_with, CancelCause, CauseSlot};
pub use pipeline::{Flow, Middleware, NoopMiddleware, ToolInvocation, ToolOutcome};
pub use question::{question_channel, QuestionGate, QuestionSender};
pub use subagent::{Gate, SubagentOptions};

use std::collections::HashSet;
use std::sync::mpsc;
use zerith_core::{secrets, settings::WireProtocol, AccountEntry, Settings};
use zerith_memory::{MemoryBackend, Scope};
use zerith_providers::{
    infer_provider, Client, Gateway, ModelSpec, Protocol, ProviderConfig, ProviderError,
    ProviderKind, RouteCandidate,
};
use zerith_sessions::Store;

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("store: {0}")]
    Store(#[from] zerith_sessions::store::StoreError),
    #[error("provider: {0}")]
    Provider(#[from] ProviderError),
    #[error("no such session: {0}")]
    NoSession(String),
    #[error("blocked by hook: {0}")]
    Blocked(String),
}

pub type Result<T> = std::result::Result<T, RunError>;

/// Where the turn's output goes while it is being produced.
#[derive(Debug, Clone, PartialEq)]
pub enum RunEvent {
    Delta(String),
    Reasoning(String),
    Done {
        stored: Option<i64>,
    },
    /// A model request is about to go out; `n` starts at 1.
    Step {
        n: usize,
    },
    /// The model asked for a tool. `args` is the raw JSON the model wrote.
    ToolCall {
        id: String,
        name: String,
        args: String,
    },
    /// The call finished (or was refused); the full output is in the store.
    ToolResult {
        id: String,
        name: String,
        ok: bool,
        output_preview: String,
    },
    /// The turn is blocked until `ApprovalSender::answer(id, ..)` is called.
    ApprovalNeeded {
        id: u64,
        tool: String,
        summary: String,
        /// The allow rule `Approval::AllowProject` would save for the
        /// project. `None`: "sempre neste projeto" is not offered.
        always: Option<String>,
    },
    /// A line for the person (not the model): an allow rule was saved, and
    /// where, so it can be undone.
    Notice {
        text: String,
    },
    /// Token counts of one model request, as the provider reported them.
    Usage {
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        ttft_ms: u64,
        /// The context window the turn works against (account
        /// `context_limit`, else the model catalog), for the window gauge.
        window: u64,
    },
    /// Tokens subagents spent since the last such event: for budget caps,
    /// not the window gauge (their windows are not this one).
    SubagentUsage {
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
    },
    /// The history was summarized to fit the context window (token estimates).
    Compacted {
        before: usize,
        after: usize,
    },
    /// The session's task list changed; `items` is the whole live list (the
    /// UI replaces its checklist, it does not merge).
    Tasks {
        items: Vec<zerith_sessions::Todo>,
    },
    /// A subagent started, finished or failed. `state` is `running`, `done`,
    /// `limited`, `failed` or `cancelled`; `summary` describes progress or the result.
    Subagent {
        id: String,
        name: String,
        state: String,
        summary: String,
        /// The model the child runs on: the window shows who is doing the work.
        model: String,
    },
    SubagentChange {
        id: String,
        change: zerith_tools::AgentFileChange,
    },
    /// The turn is blocked until `QuestionSender::answer(id, ..)` is called.
    Question {
        id: u64,
        questions: Vec<zerith_tools::Question>,
    },
    /// The local gateway chose an account/provider/model route for a step.
    Route {
        account_id: String,
        provider: String,
        model: String,
        attempts: usize,
    },
    /// Token Saver RTK compressed a tool output before sending it to the model.
    TokenSaved {
        tool: String,
        before_bytes: usize,
        after_bytes: usize,
        filter: Option<String>,
    },
    /// Live incremental stdout/stderr or terminal output while a tool runs.
    ToolProgress {
        tool_call_id: Option<String>,
        tool: String,
        chunk: String,
    },
    /// A user steering message sent mid-turn was folded into history.
    Steered {
        text: String,
    },
    /// Skills preloaded into this turn's context because the request matched
    /// them (the model follows them without calling `skill`).
    SkillsLoaded {
        names: Vec<String>,
    },
}

/// How many past messages are replayed to the model, newest first, when no
/// profile says otherwise (`AgentOptions::history`). Further trimming to the
/// context window happens in `agent::fit_context`.
pub const HISTORY_LIMIT: usize = 40;

/// How much of the prompt may be spent on recalled facts. A rough 4 chars per
/// token, so the number stays predictable without a tokenizer dependency.
pub const MEMORY_BUDGET_CHARS: usize = 10_000;
/// The per-turn `<system-reminder>`, at most (whole parts are dropped).
pub const REMINDER_MAX_CHARS: usize = 16_000;

/// Confirmed preferences (how the person wants to be served) always ride,
/// even when the request does not mention them: they are the "user profile"
/// the Hermes USER.md carries in every session. Entities and plain facts stay
/// subject to the FTS match, so a printer in a project note is not noise in a
/// switch turn.
pub const PROFILE_BUDGET_CHARS: usize = 800;

/// How many facts one turn asks the backend for. Recall is a ranking, not a
/// dump; the budget trims what the ranking offered.
pub const MEMORY_HITS: usize = 24;

/// Facts read when building a turn's memory block: every active one in any
/// real library, so no rule falls out by age.
const MEMORY_SCAN: usize = 2000;

/// A fact brought by an importer (another agent's memory files or
/// sessions), not saved by Zerith itself.
fn is_imported_source(source: &str) -> bool {
    ["hermes:", "hermes-", "claude-code:", "import:"]
        .iter()
        .any(|p| source.starts_with(p))
}

/// The search hits worth a place in the prompt. A hit is about the request
/// when it matches two of its subject words, or half of them in a short
/// request ("gato"), or it is the best match and matches one; a hit with a
/// single word joins otherwise only when the request has a strong topic in
/// memory and the hit scores close to the best. Before, every hit joined:
/// "fix the failing test in the Rust parser" brought seven unrelated facts
/// (a WireGuard tunnel, a VPS, how to open a URL) on "teste" and "falha".
fn relevant_hits(
    query: &str,
    hits: Vec<zerith_memory::RecallHit>,
) -> Vec<zerith_memory::RecallHit> {
    let terms: std::collections::HashSet<String> = memory_words(query).collect();
    let matched = |text: &str| {
        memory_words(text)
            .collect::<std::collections::HashSet<_>>()
            .intersection(&terms)
            .count()
    };
    let Some(best) = hits.first() else {
        return hits;
    };
    let best_score = best.score;
    let best_matched = matched(&best.fact.text);
    // bm25 / fused score: lower is better; -4 is a solid multi-arm match.
    let strong = best_matched >= 2 || best_score <= -4.0;
    hits.into_iter()
        .enumerate()
        .filter(|(i, h)| {
            if h.hybrid_match {
                return true;
            }
            let m = matched(&h.fact.text);
            m >= 2
                || (m >= 1 && m * 2 >= terms.len())
                || (*i == 0 && m >= 1)
                || (m >= 1 && strong && h.score <= best_score * 0.45)
        })
        .map(|(_, h)| h)
        .collect()
}

/// Lowercased, accent-free words of 3+ letters, as the memory search sees
/// them (FTS5's unicode61 folds case and accents).
fn memory_words(text: &str) -> impl Iterator<Item = String> + '_ {
    /// Words that say nothing about the subject (accents already folded).
    const FILLER: &[&str] = &[
        "que",
        "com",
        "para",
        "por",
        "uma",
        "uns",
        "umas",
        "das",
        "dos",
        "nas",
        "nos",
        "sem",
        "ser",
        "seu",
        "sua",
        "como",
        "qual",
        "quando",
        "esta",
        "estao",
        "isso",
        "esse",
        "essa",
        "este",
        "foi",
        "tem",
        "ter",
        "nao",
        "mais",
        "muito",
        "pra",
        "pro",
        "meu",
        "minha",
        "voce",
        "faca",
        "faz",
        "fazer",
        "crie",
        "criar",
        "corrija",
        "corrigir",
        "verifique",
        "veja",
        "ver",
        "agora",
        "aqui",
        "tudo",
        "todo",
        "toda",
        "todos",
        "todas",
        "teste",
        "testes",
        "falha",
        "falhando",
        "erro",
        "erros",
        "problema",
        "the",
        "and",
        "for",
        "from",
        "how",
        "are",
        "was",
        "were",
        "what",
        "when",
        "where",
        "which",
        "who",
        "will",
        "with",
        "this",
        "that",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .map(|w| zerith_skills::search::tokens(w).concat())
        .filter(|w| !w.is_empty() && !FILLER.contains(&w.as_str()))
}

/// How much of the per-turn ranked list may occupy, for libraries past
/// [`SKILLS_FULL_MAX`] (and for [`skills_index`] / [`skills_block`] callers).
///
/// ponytail: 4000 chars ≈ 1000 tokens at the same 4-chars-per-token rule as
/// memory. The ranked list was the default until a 127-skill library left the
/// right MikroTik skill out of the top 12; now every skill is listed (10.7k
/// chars ≈ 2.7k tokens for 116 active) and this only covers huge libraries.
pub const SKILLS_BUDGET_CHARS: usize = 4000;

/// How many skills a library too big for the budget shows: the ones the
/// request names, then the best BM25 matches.
pub const SKILLS_TOP_K: usize = 12;

/// What the model reads above the skill list, in two tiers.
///
/// Networks and infrastructure: a skill for the device, system, service or
/// protocol involved MUST be loaded before the first command. In the
/// benchmarks the model called a skill once in 13 runs, and on 2026-11-25 a
/// softer "carregue" got no call in a whole MikroTik turn; a mistake on a
/// production network takes customers down, and the skill carries the right
/// commands and the known traps.
///
/// Everything else, as in Claude Code: the skill for the kind of work about
/// to be done (an interface, a chart, a document, a file format) is loaded
/// before that part. In the benchmark Claude Code loaded its chart skill
/// before drawing the chart and the Zerith model, with design skills
/// installed but only "suggested", loaded none. Method skills (planning,
/// debugging, review, TDD, brainstorming) are optional: the old "even in
/// part, MUST; when in doubt, load" for every skill made the model follow
/// their rituals over its own judgment.
const SKILLS_HEADER: &str = "# Skills disponíveis\nRede e infraestrutura (MikroTik, Huawei, Cisco, OLT, \
Proxmox, BGP…): DEVE carregá-la com `skill` antes do primeiro comando.\nOutras: carregue skills \
aprendidas (`ai-created`) ou em \"Skills mais prováveis\" antes de agir; as de método são opcionais.";

/// A request about networks or infrastructure: two network words, one
/// platform, vendor or protocol name (MikroTik, OLT, BGP, Proxmox…), or a
/// device of the inventory by name or address. Its skills are loaded before
/// acting. Building software whose subject is networks is not acting on the
/// gear: "crie um app que monitora roteadores e OLTs" names them as data.
/// A task on networks or infrastructure (a delegated child's prompt), by
/// the same rule as a network turn, without the inventory.
pub(crate) fn is_network_task(task: &str) -> bool {
    is_network_turn(task, &[])
}

fn is_network_turn(prompt: &str, devices: &[zerith_tools::network::DeviceEntry]) -> bool {
    devices
        .iter()
        .any(|d| names_skill(prompt, &d.name) || names_skill(prompt, &d.host))
        || ((zerith_skills::search::is_network_request(prompt)
            || zerith_skills::search::names_platform(prompt))
            && !builds_software(prompt))
}

/// A request to build an interface (a site, an app, a screen, a desktop
/// GUI): its skills are design ones, whatever the app is about.
fn builds_software(prompt: &str) -> bool {
    zerith_skills::search::is_ui_request(prompt)
        || zerith_skills::search::is_desktop_ui_request(prompt)
}

/// A ranked line's description is cut here, so twelve fit in the budget.
const SKILL_DESC_CHARS: usize = 160;

/// Up to this many skills the static prompt lists every one (name + short
/// description), like Hermes and Claude Code do. With 127 skills the top-K
/// ranking left out `mikrotik-routeros-cli` on a MikroTik firewall request;
/// the full list cannot. Past it the section falls back to top-K +
/// `skill_search`.
// ponytail: 400 × ~100 chars would pass the char target even at the shortest
// width; raise only with a measured miss rate on a bigger library.
pub const SKILLS_FULL_MAX: usize = 400;

/// Target size of the full catalog. Over it, descriptions get shorter (see
/// [`CATALOG_DESC_WIDTHS`]); no skill is dropped.
pub const SKILLS_FULL_CHARS: usize = 20_000;

/// Description widths tried in order until the catalog fits
/// [`SKILLS_FULL_CHARS`]; the last one is used even if it does not.
const CATALOG_DESC_WIDTHS: &[usize] = &[120, 100, 80, 60, 40];

/// Everything a turn may consult besides the conversation itself.
///
/// Grouped rather than passed one by one: the turn already took seven
/// arguments, and each new capability (memory, skills, later tools) would add
/// another.
#[derive(Default, Clone, Copy)]
pub struct TurnContext<'a> {
    pub memory: Option<&'a dyn MemoryBackend>,
    pub scope: Option<&'a Scope>,
    pub skills: Option<&'a zerith_skills::Library>,
    /// The agent this turn runs as. `None` is the default agent; a named one
    /// adds its instructions after the project's.
    pub agent: Option<&'a zerith_core::agents::AgentDef>,
    pub settings: Option<&'a zerith_core::Settings>,
    /// Where to look for `AGENTS.md` / `CLAUDE.md`. `None` uses the process
    /// working directory, which is what a person running the app wants. A
    /// host that runs turns for somewhere else (and the tests, whose working
    /// directory is the repository) names the folder, or turns the lookup off
    /// with [`TurnContext::no_project_instructions`].
    pub project_dir: Option<&'a std::path::Path>,
    /// Do not load project instructions at all.
    pub no_project_instructions: bool,
}

/// The turn's outcome, with the numbers a UI needs to show it honestly.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnReport {
    pub session_id: String,
    pub message_id: i64,
    pub user_message_id: Option<i64>,
    pub text: String,
    pub reasoning: Option<String>,
    /// Summed over every step: what the turn cost.
    pub prompt_tokens: u64,
    /// The last step's prompt alone: how full the context window is now.
    pub last_prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub saved_rtk_tokens: u64,
    pub saved_tokens: u64,
    pub account_id: Option<String>,
    pub model_used: Option<String>,
    /// Why the loop ended: `done`, `max_steps` when the step budget was spent,
    /// or `stuck` when the model ignored the loop warnings. The text alone
    /// cannot tell: on the last step the model is asked for a wrap-up, so a
    /// cut turn ends with a tidy summary.
    pub stop_reason: &'static str,
}

/// Runs one turn and appends the answer.
///
/// `on_event` receives deltas as they arrive; it is also the only chance to see
/// partial output, since nothing half-written is persisted.
pub fn run_turn(
    store: &Store,
    client: &Client,
    session_id: &str,
    model: &str,
    prompt: &str,
    on_event: impl FnMut(RunEvent),
) -> Result<TurnReport> {
    run_turn_with_memory(
        store, client, None, None, session_id, model, prompt, on_event,
    )
}

/// The same turn, with durable memory attached.
///
/// Recall happens once per turn, against the user's text, and the result lands
/// *after* the static system prompt: the provider's prefix cache stays warm
/// while the facts change.
#[allow(clippy::too_many_arguments)]
pub fn run_turn_with_memory(
    store: &Store,
    client: &Client,
    memory: Option<&dyn MemoryBackend>,
    scope: Option<&Scope>,
    session_id: &str,
    model: &str,
    prompt: &str,
    on_event: impl FnMut(RunEvent),
) -> Result<TurnReport> {
    let cancel = zerith_providers::Cancel::default();
    run_turn_cancellable(
        store, client, memory, scope, session_id, model, prompt, &cancel, on_event,
    )
}

/// The same turn, with a cancel token the host can pull from another thread —
/// a window needs a stop button, and the only honest stop is the one that
/// reaches the network loop.
#[allow(clippy::too_many_arguments)]
pub fn run_turn_cancellable(
    store: &Store,
    client: &Client,
    memory: Option<&dyn MemoryBackend>,
    scope: Option<&Scope>,
    session_id: &str,
    model: &str,
    prompt: &str,
    cancel: &zerith_providers::Cancel,
    on_event: impl FnMut(RunEvent),
) -> Result<TurnReport> {
    run_turn_in(
        store,
        client,
        TurnContext {
            memory,
            scope,
            ..TurnContext::default()
        },
        session_id,
        model,
        prompt,
        cancel,
        on_event,
    )
}

/// The execution profile in the merged settings (user, project, env). Read
/// per turn so a change in the window applies to the next turn, CLI included.
pub fn active_profile() -> zerith_core::settings::Profile {
    let cwd = std::env::current_dir().ok();
    zerith_core::Settings::load(&zerith_core::Paths::resolve(), cwd.as_deref())
        .settings
        .profile
}

/// The turn itself, without tools: one request, one stored answer. Every
/// entry point above funnels here; it is `run_agent_turn` with tools off, so
/// there is exactly one place that decides what the model sees.
#[allow(clippy::too_many_arguments)]
pub fn run_turn_in(
    store: &Store,
    client: &Client,
    ctx: TurnContext<'_>,
    session_id: &str,
    model: &str,
    prompt: &str,
    cancel: &zerith_providers::Cancel,
    on_event: impl FnMut(RunEvent),
) -> Result<TurnReport> {
    run_agent_turn(
        store,
        client,
        ctx,
        AgentOptions::for_profile(active_profile()),
        session_id,
        model,
        prompt,
        cancel,
        on_event,
    )
}

/// Prompt split between the invariant cacheable system prefix and the per-turn
/// dynamic context (recalled memory, prompt-matched skills).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptContext {
    pub static_system: String,
    pub dynamic_reminder: Option<String>,
}

/// Builds the static system prefix (cached across turns) and an optional
/// per-turn `<system-reminder>` block attached transiently to the user message
/// at inference time (never persisted in session history).
///
/// `_title` is intentionally omitted from `static_system` (and only omitted when
/// no dynamic reminder is needed) so renaming or generating a session title
/// never busts the provider's prefix cache.
/// What the model can generate with the models the user chose; empty when
/// none is set (the tools do not exist then either).
fn media_section(m: &zerith_core::settings::MediaSettings) -> String {
    let mut kinds = Vec::new();
    if m.image.configured() {
        kinds.push(format!(
            "imagens com `generate_image` ({})",
            m.image.model.trim()
        ));
    }
    if m.video.configured() {
        kinds.push(format!(
            "vídeos com `generate_video` ({})",
            m.video.model.trim()
        ));
    }
    if kinds.is_empty() {
        return String::new();
    }
    format!(
        "\n\n# Mídia\nVocê pode gerar {} usando o modelo que o usuário escolheu. Quando pedirem uma imagem ou um vídeo, use a ferramenta; não diga que não consegue gerar. O modelo é fixo, mas duração, proporção, resolução, áudio e os demais parâmetros são você quem escolhe a cada chamada, conforme o pedido do usuário (\"vídeo de 8 segundos em 16:9\" → duration=8, aspect_ratio=16:9) e dentro dos valores que a ferramenta lista; não diga que não consegue definir a duração.",
        kinds.join(" e ")
    )
}

/// Builds the effective query used for skill discovery: short follow-up
/// messages (`"continue"`, `"travou"`, `"tenta de novo"`) inherit the last
/// two substantive user messages from the session so BM25 skill matching does
/// not drop to zero on continuation turns.
pub fn effective_skill_query(prompt: &str, prior_user_msgs: &[String]) -> String {
    let trimmed = prompt.trim();
    let word_count = trimmed.split_whitespace().count();
    let lower = trimmed.to_ascii_lowercase();
    let is_short_followup = word_count <= 6
        || matches!(
            lower.as_str(),
            "continue"
                | "continua"
                | "continuar"
                | "prossegue"
                | "prossiga"
                | "sim"
                | "ok"
                | "faz"
                | "faça"
                | "faca"
                | "tenta de novo"
                | "tente de novo"
                | "travou"
                | "mesmo erro"
        );
    if !is_short_followup || prior_user_msgs.is_empty() {
        return trimmed.to_string();
    }
    let mut parts: Vec<&str> = Vec::new();
    for msg in prior_user_msgs.iter().rev() {
        let m = msg.trim();
        if m.is_empty() || m.starts_with("<system-reminder>") {
            continue;
        }
        if m.split_whitespace().count() <= 2 && m.len() < 16 {
            continue;
        }
        parts.push(m);
        if parts.len() >= 2 {
            break;
        }
    }
    if parts.is_empty() {
        return trimmed.to_string();
    }
    parts.reverse();
    let mut out = String::new();
    for p in parts {
        if !out.is_empty() {
            out.push(' ');
        }
        let clip: String = p.chars().take(200).collect();
        out.push_str(&clip);
    }
    if !trimmed.is_empty() {
        out.push(' ');
        out.push_str(trimmed);
    }
    out
}

static SESSION_SKILLS: std::sync::Mutex<Option<std::collections::HashMap<String, Vec<String>>>> =
    std::sync::Mutex::new(None);

/// Compares the currently enabled skill names against the snapshot recorded on
/// the previous turn of `session_id`. Returns a concise delta note only when
/// skills were added/enabled or removed/disabled mid-conversation (inspired by
/// OpenCode's `SkillInstructions` delta), keeping the static system prompt
/// cache intact.
pub fn skill_delta_note(session_id: &str, current_sorted: &[String]) -> Option<String> {
    if session_id.trim().is_empty() {
        return None;
    }
    let mut guard = SESSION_SKILLS.lock().ok()?;
    let map = guard.get_or_insert_with(std::collections::HashMap::new);
    let prev = match map.get(session_id) {
        Some(p) => p.clone(),
        None => {
            map.insert(session_id.to_string(), current_sorted.to_vec());
            return None;
        }
    };
    if prev == current_sorted {
        return None;
    }
    let added: Vec<&str> = current_sorted
        .iter()
        .filter(|s| !prev.contains(s))
        .map(String::as_str)
        .collect();
    let removed: Vec<&str> = prev
        .iter()
        .filter(|s| !current_sorted.contains(s))
        .map(String::as_str)
        .collect();
    map.insert(session_id.to_string(), current_sorted.to_vec());
    let mut parts = Vec::new();
    if !added.is_empty() {
        parts.push(format!(
            "Novas skills disponíveis nesta sessão: {} (use `skill(name=\"...\")` quando aplicável).",
            added.join(", ")
        ));
    }
    if !removed.is_empty() {
        parts.push(format!(
            "Skills removidas/desativadas nesta sessão (não chame mais): {}.",
            removed.join(", ")
        ));
    }
    (!parts.is_empty()).then(|| format!("[Skills atualizadas]\n{}", parts.join("\n")))
}

pub fn build_prompt_context(
    _title: &str,
    ctx: TurnContext<'_>,
    skill_tool: bool,
    session_id: &str,
    prompt: &str,
) -> PromptContext {
    build_prompt_context_with_skill_query(
        _title,
        ctx,
        skill_tool,
        session_id,
        prompt,
        prompt,
        &picks::Picks::default(),
    )
}

fn env_summary() -> &'static str {
    static SUMMARY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SUMMARY
        .get_or_init(|| {
            let os = if cfg!(windows) {
                "Windows"
            } else if cfg!(target_os = "macos") {
                "macOS"
            } else {
                "Linux"
            };
            // The shell the `shell` tool really runs. Saying "Git Bash" on a
            // machine without it had the model write `ls`, `&&` chains and
            // `/tmp` paths that cmd rejected, one failed call at a time.
            let shell_name = if !cfg!(windows) {
                "bash/sh"
            } else if zerith_core::shellparse::windows_bash().is_some() {
                "Git Bash (use caminhos Windows ou /c/...; evite /tmp em scripts Python)"
            } else {
                "cmd.exe (sem bash: use `dir`, `type`, `copy`, `set VAR=x`, `if exist`; `&&` encadeia; \
                 para algo mais rico, `powershell -NoProfile -Command \"...\"`; caminhos com `\\`)"
            };
            let candidates = ["python", "python3", "node", "cargo", "go", "git", "ruff", "biome"];
            let path_var = std::env::var_os("PATH");
            let found: Vec<&str> = candidates
                .into_iter()
                .filter(|bin| {
                    path_var.as_ref().is_some_and(|pv| {
                        std::env::split_paths(pv).any(|d| {
                            d.join(bin).is_file()
                                || (cfg!(windows)
                                    && (d.join(format!("{bin}.exe")).is_file()
                                        || d.join(format!("{bin}.cmd")).is_file()))
                        })
                    })
                })
                .collect();
            let tools_str = if found.is_empty() {
                "nenhuma detectada".to_string()
            } else {
                found.join(", ")
            };
            format!(
                "[Ambiente] SO: {os} | Shell: {shell_name} | PATH: {tools_str}. \
                 Não gaste turnos checando versão/pwd; agrupe leituras, edições ou passos independentes em paralelo."
            )
        })
        .as_str()
}

/// The folder the work happens in, by its absolute path. Without it, an
/// orchestrator whose `list_dir .` came back empty took the only absolute
/// path it had seen, a skill under the Zerith config folder, for the
/// workspace, and its subagents built the whole app there.
fn workspace_line(dir: &std::path::Path, home: &std::path::Path) -> String {
    let mut line = format!(
        "[Pasta de trabalho] {}: caminhos relativos partem daqui e é aqui que os arquivos do usuário ficam; ao delegar, passe este caminho.",
        dir.display()
    );
    if !dir.starts_with(home) {
        line.push_str(&format!(
            " A pasta do Zerith ({}) guarda skills, memória e sessões: nunca crie arquivos do projeto nela.",
            home.display()
        ));
    }
    line
}

/// What the code workspace says about verifying itself, as a stable prompt
/// section: the commands come from the project's own files, so "run the tests"
/// means the same for the model and the stop nudge. Empty outside a code
/// project, so a plain chat folder adds nothing.
fn coding_workspace_block(dir: &std::path::Path) -> Option<String> {
    let commands = crate::verify::root_commands(dir);
    if commands.is_empty() {
        return None;
    }
    let shown: Vec<String> = commands.iter().take(6).map(|c| format!("`{c}`")).collect();
    Some(format!(
        "# Workspace de código\nEste diretório é um projeto de software. Localize o código com `read_file`, `grep` ou `repo_map` antes de mudar; depois de mudar, rode a verificação do próprio projeto e corrija o que falhar. Comandos detectados: {}.\nNão pare em stub, plano ou um único comando: entregue o artefato funcionando e diga o que rodou e o resultado.",
        shown.join(", ")
    ))
}

pub(crate) fn build_prompt_context_with_skill_query(
    _title: &str,
    ctx: TurnContext<'_>,
    skill_tool: bool,
    session_id: &str,
    prompt: &str,
    skill_query: &str,
    picks: &picks::Picks,
) -> PromptContext {
    let paths = zerith_core::Paths::resolve();
    let dir = ctx
        .project_dir
        .map(std::path::Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok());
    let mut static_system = match &dir {
        Some(cwd) if !ctx.no_project_instructions => {
            zerith_core::system_prompt_base_with_instructions(&zerith_core::load_instructions(
                &paths, cwd,
            ))
        }
        _ => zerith_core::system_prompt_base(),
    };
    static_system.push_str("\n\n");
    static_system.push_str(env_summary());
    if let Some(d) = &dir {
        static_system.push('\n');
        static_system.push_str(&workspace_line(d, &paths.root));
        if let Some(block) = coding_workspace_block(d) {
            static_system.push_str("\n\n");
            static_system.push_str(&block);
        }
    }
    if let Some(a) = ctx.agent {
        static_system.push_str(&format!("\n\n# Agente: {}\n\n{}", a.name, a.instructions));
    }
    // Asked for a picture with a model configured, the model said it had no
    // way to make one. The section changes only with the settings, so the
    // prompt cache holds.
    let media = &ctx
        .settings
        .cloned()
        .unwrap_or_else(|| zerith_core::Settings::load(&paths, None).settings)
        .media;
    static_system.push_str(&media_section(media));
    let mut dyn_parts: Vec<String> = Vec::new();

    if decision::is_analysis_only(prompt) {
        dyn_parts.push(
            "This request asks for analysis only. Read what is needed (git status/diff/log, read_file, grep) and answer with your findings. Do not edit, create or delete files, and do not run builds, full test suites or long jobs unless the user asks for them. Keep the scope to what was asked and report back early rather than auditing everything."
                .to_string(),
        );
    }

    if let (Some(mem), Some(scope)) = (ctx.memory, ctx.scope) {
        if let Some(f) = zerith_memory::extract_allowed(mem, session_id, prompt) {
            let _ = mem.remember(scope, f.kind, &f.text, f.confidence, Some(session_id));
        }
        let budget = ctx
            .settings
            .map_or(MEMORY_BUDGET_CHARS, |s| s.memory.budget_chars);
        let known = recall_block_within(mem, scope, prompt, budget, &picks.facts);
        if !known.is_empty() {
            dyn_parts.push(known);
        }
    }

    // Routines live beside the skills, in the same data folder.
    if let Some(data) = ctx
        .skills
        .and_then(|l| l.root().parent())
        .filter(|_| skill_tool)
    {
        let routines = routines::prompt_block(&data.join("routines"));
        if !routines.is_empty() {
            dyn_parts.push(routines);
        }
    }

    if let Some(lib) = ctx.skills {
        let pinned = ctx.agent.map_or(&[][..], |a| a.skills.as_slice());
        if let Ok(mut catalog) = lib.catalog() {
            catalog.sort_by(|a, b| a.0.cmp(&b.0));
            let names_sorted: Vec<String> = catalog.iter().map(|(n, _)| n.clone()).collect();
            if let Some(delta) = skill_delta_note(
                &format!("{session_id}\0{}", lib.root().display()),
                &names_sorted,
            ) {
                dyn_parts.push(delta);
            }
            if !catalog.is_empty() {
                let header = if skill_tool {
                    SKILLS_HEADER
                } else {
                    "# Skills disponíveis"
                };
                if catalog.len() <= SKILLS_FULL_MAX {
                    // Every skill, in a fixed order: the section depends only
                    // on the library, so it stays in the cached prefix. What
                    // varies with the request goes in the reminder below.
                    static_system.push_str("\n\n");
                    static_system.push_str(header);
                    static_system.push_str(&full_catalog(lib));
                    let devices = dir
                        .as_deref()
                        .and_then(|d| {
                            zerith_tools::network::load_inventory(d, Some(paths.root())).ok()
                        })
                        .unwrap_or_default();
                    let likely = picks::merge(
                        &picks.skills,
                        likely_skills(lib, skill_query, &devices),
                        LIKELY_SKILLS,
                    );
                    if !likely.is_empty() {
                        // On a network turn the skill is the procedure: loaded
                        // before acting. Elsewhere the list is a hint.
                        let how = if is_network_turn(skill_query, &devices) {
                            "Pedido de rede/infraestrutura: antes do primeiro comando, configuração ou diagnóstico, carregue com `skill` as skills acima que correspondem ao equipamento, sistema ou protocolo envolvido."
                        } else {
                            "Antes de executar comandos ou editar código, carregue com `skill` as que se aplicarem diretamente ao pedido (especialmente skills aprendidas em sessões anteriores)."
                        };
                        dyn_parts.push(format!(
                            "Skills mais prováveis para este pedido: {}\n{how}",
                            likely.join(", ")
                        ));
                    }
                    let inlined = auto_inline_skills(lib, &catalog, prompt, pinned, 3600);
                    if !inlined.is_empty() {
                        dyn_parts.push(inlined);
                    }
                } else if skill_tool {
                    // Static pointer stays in the cached system prompt; BM25
                    // hits for this turn travel in the transient reminder.
                    static_system.push_str(&format!(
                        "\n\n{header}\nHá {} skills instaladas; use `skill_search` para achar ou consulte as mais relevantes no lembrete da mensagem.",
                        catalog.len()
                    ));
                    let ranked = skills_index(lib, skill_query, SKILLS_BUDGET_CHARS);
                    if !ranked.is_empty() {
                        dyn_parts.push(ranked);
                    }
                    let inlined = auto_inline_skills(lib, &catalog, prompt, pinned, 3600);
                    if !inlined.is_empty() {
                        dyn_parts.push(inlined);
                    }
                } else {
                    let block = skills_block(lib, skill_query, SKILLS_BUDGET_CHARS);
                    if !block.is_empty() {
                        dyn_parts.push(block);
                    }
                }
            }
            // Which thinking skill to load, named only when it is installed:
            // a domain-heavy library otherwise buries the procedure under a
            // hundred device skills and BM25 never surfaces it on "corrija isso".
            // It depends only on the library, so it rides in the cached
            // system prompt instead of every turn's reminder.
            let routes = skill_routes(&names_sorted);
            if !routes.is_empty() {
                static_system.push_str("\n\n");
                static_system.push_str(&routes);
            }
        }
    }

    // The reminder is stored and replayed with every later request of the
    // turn: past the cap, the lowest parts (inlined skills, rankings) go
    // first, whole, so what stays reads complete.
    let mut used = 0usize;
    dyn_parts.retain(|p| {
        let fits = used + p.len() <= REMINDER_MAX_CHARS || used == 0;
        if fits {
            used += p.len() + 2;
        }
        fits
    });
    let dynamic_reminder = (!dyn_parts.is_empty()).then(|| {
        format!(
            "<system-reminder>\n{}\n</system-reminder>",
            dyn_parts.join("\n\n")
        )
    });
    PromptContext {
        static_system,
        dynamic_reminder,
    }
}

/// Attaches transient dynamic context to the originating user message in an
/// outgoing `ChatRequest` slice without mutating persisted history or
/// hook/steer user injections.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn inject_dynamic_reminder(
    messages: &mut [zerith_providers::ChatMessage],
    target_idx: Option<usize>,
    reminder: Option<&str>,
) {
    let Some(reminder) = reminder.map(str::trim).filter(|r| !r.is_empty()) else {
        return;
    };
    let slot = match target_idx.and_then(|i| messages.get_mut(i)) {
        Some(m) if m.role == zerith_providers::Role::User => Some(m),
        _ => messages
            .iter_mut()
            .rev()
            .find(|m| m.role == zerith_providers::Role::User),
    };
    if let Some(user_msg) = slot {
        if user_msg.content.is_empty() {
            user_msg.content = reminder.to_string();
        } else {
            user_msg.content = format!("{}\n\n{reminder}", user_msg.content);
        }
    }
}

/// A helper for hosts that drive a turn on a worker thread and read events on
/// the UI thread: a turn must never block a frame.
/// Renders the recalled facts as a prompt section, trimmed to the budget.
///
/// A failed recall is not a failed turn: memory is an aid, and losing it must
/// degrade the answer, not block it.
#[cfg(test)]
pub(crate) fn recall_block(memory: &dyn MemoryBackend, scope: &Scope, query: &str) -> String {
    recall_block_within(memory, scope, query, MEMORY_BUDGET_CHARS, &[])
}

/// [`recall_block`] within `budget` characters (`[memory] budget_chars`).
pub(crate) fn recall_block_within(
    memory: &dyn MemoryBackend,
    scope: &Scope,
    query: &str,
    budget: usize,
    picked: &[i64],
) -> String {
    // Instructions (the person's rules) apply to every turn, whatever was
    // asked. Decisions, entities (clients, hosts, IPs), facts and project
    // notes join when the search matches the request, or when the person
    // asks a profile/memory question: a project's decision in a "fix this
    // Rust test" turn is noise. Every active fact is read here, not the 50
    // most recently updated: past 50 facts the oldest rules ("never run
    // commands on production gear without asking") silently stopped riding.
    let recent = memory.list(scope, MEMORY_SCAN).unwrap_or_default();
    let q_low = query.to_lowercase();
    let asks_profile = [
        "quem sou",
        "meu nome",
        "minha empresa",
        "meus clientes",
        "minha memória",
        "minha memoria",
        "o que você sabe",
        "o que voce sabe",
        "lembra de mim",
        "who am i",
        "what do you know",
        "my name",
        "my memory",
    ]
    .iter()
    .any(|kw| q_low.contains(kw));
    // Confirmed rules always ride first so the user's explicit guardrails are
    // never starved. Query-matched hits come next (before inferred rules), so
    // a handful of long inferred instructions can never crowd out facts about
    // the exact client/device the user is asking for (e.g. how to access a
    // specific OLT). Inferred rules and profile preferences fill the rest.
    let confirmed_rules = recent.iter().filter(|f| {
        f.confidence == zerith_memory::Confidence::Confirmed
            && (asks_profile || matches!(f.kind, zerith_memory::FactKind::Instruction))
    });
    let inferred_rules = recent.iter().filter(|f| {
        f.confidence != zerith_memory::Confidence::Confirmed
            && (asks_profile || matches!(f.kind, zerith_memory::FactKind::Instruction))
    });
    // Preferences (confirmed first, then inferred learned by Zerith) are the
    // user profile: short, stable and worth every turn, after what the request
    // matched. Imported profile notes stay gated on matching the request,
    // because other agents' notes mixed unrelated hobbies with work style.
    let mut profile: Vec<&zerith_memory::Fact> = recent
        .iter()
        .filter(|f| {
            matches!(f.kind, zerith_memory::FactKind::Preference)
                && !f.source.as_deref().is_some_and(is_imported_source)
        })
        .collect();
    profile.sort_by_key(|f| f.confidence != zerith_memory::Confidence::Confirmed);
    let hits = relevant_hits(
        query,
        memory.recall(scope, query, MEMORY_HITS).unwrap_or_default(),
    );
    let mut seen = std::collections::HashSet::new();
    let mut block = String::from("# O que você já sabe sobre o usuário\n");
    let mut used = block.len();

    // O(1) living memory pages (Mental Models): refresh stale dirty pages
    // deterministically first, prioritize client/topic pages matching the
    // query, and trim on a line boundary instead of skipping the whole page.
    let _ = memory.refresh_dirty_pages(scope);
    let pages_cap = (budget / 3).min(3000);
    let mut pages_used = 0usize;
    let mut pages = memory.live_pages(scope).unwrap_or_default();
    let q_words: std::collections::HashSet<String> = memory_words(query).collect();
    pages.sort_by_key(|p| {
        let hit = !q_words.is_empty()
            && memory_words(&format!("{} {} {}", p.slug, p.title, p.source_query))
                .any(|w| q_words.contains(&w));
        let is_client = p.slug.starts_with("client-");
        // Matching client/topic pages first, then default `perfil`, then rest.
        if hit && is_client {
            0
        } else if hit {
            1
        } else if p.slug == "perfil" {
            2
        } else {
            3
        }
    });
    let mut injected_pages = false;
    for page in &pages {
        let remaining = pages_cap
            .saturating_sub(pages_used)
            .min(budget.saturating_sub(used));
        if remaining < 80 {
            break;
        }
        // Only inject client dossier pages when the query actually mentions them.
        if page.slug.starts_with("client-") {
            let client_hit = !q_words.is_empty()
                && memory_words(&format!("{} {}", page.slug, page.source_query))
                    .any(|w| q_words.contains(&w));
            if !client_hit {
                continue;
            }
        }
        let full = format!("## {}\n{}\n", page.title.trim(), page.content.trim());
        let section = if full.len() <= remaining {
            full
        } else {
            let mut clipped = String::new();
            for line in full.lines() {
                if clipped.len() + line.len() + 5 > remaining {
                    break;
                }
                clipped.push_str(line);
                clipped.push('\n');
            }
            if clipped.trim().is_empty() {
                continue;
            }
            clipped.push_str("...\n");
            clipped
        };
        pages_used += section.len();
        used += section.len();
        block.push_str(&section);
        injected_pages = true;
    }

    let mut profile_used = 0usize;
    let mut injected = Vec::new();
    let facts = confirmed_rules
        .cloned()
        .map(|f| (f, false))
        // What the decision model chose leads the word matches.
        .chain(
            picked
                .iter()
                .filter_map(|id| recent.iter().find(|f| f.id == *id))
                .cloned()
                .map(|f| (f, false)),
        )
        .chain(hits.into_iter().map(|h| (h.fact, false)))
        .chain(inferred_rules.cloned().map(|f| (f, false)))
        .chain(profile.into_iter().cloned().map(|f| (f, true)));
    for (fact, is_profile) in facts {
        if fact.superseded_by.is_some() || !seen.insert(fact.id) {
            continue;
        }
        let line = format!("- [{}] {}\n", fact.confidence.as_str(), fact.text.trim());
        if is_profile {
            if profile_used + line.len() > PROFILE_BUDGET_CHARS {
                continue;
            }
            profile_used += line.len();
        }
        // A long fact that does not fit leaves room for the shorter ones.
        if used + line.len() > budget {
            continue;
        }
        used += line.len();
        block.push_str(&line);
        injected.push(fact.id);
    }
    // A curadoria arquiva o que não chega ao prompt há muito tempo.
    let _ = memory.touch(&injected);
    if !injected.is_empty() || injected_pages {
        block
    } else {
        String::new()
    }
}

pub fn run_turn_async(
    store: Store,
    client: Client,
    session_id: String,
    model: String,
    prompt: String,
) -> (
    mpsc::Receiver<RunEvent>,
    std::thread::JoinHandle<Result<TurnReport>>,
) {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        run_turn(&store, &client, &session_id, &model, &prompt, |e| {
            let _ = tx.send(e);
        })
    });
    (rx, handle)
}

fn map_protocol(p: WireProtocol) -> Protocol {
    match p {
        WireProtocol::OpenAi => Protocol::OpenAi,
        WireProtocol::Anthropic => Protocol::Anthropic,
    }
}

fn canonical_provider(raw: &str) -> String {
    let kind = ProviderKind::parse(raw);
    if kind == ProviderKind::Custom {
        raw.trim().to_string()
    } else {
        kind.as_str().to_string()
    }
}

fn same_provider(provider: &str, cfg: &ProviderConfig) -> bool {
    if provider.eq_ignore_ascii_case(&cfg.name) {
        return true;
    }
    let kind = ProviderKind::parse(provider);
    kind != ProviderKind::Custom && kind == cfg.kind
}

fn compatible_provider(
    acc_provider: &str,
    target_provider: Option<&str>,
    fallback_cfg: &ProviderConfig,
) -> bool {
    match target_provider {
        Some(tp) => {
            if acc_provider.eq_ignore_ascii_case(tp) {
                return true;
            }
            let tk = ProviderKind::parse(tp);
            let ak = ProviderKind::parse(acc_provider);
            tk != ProviderKind::Custom && tk == ak
        }
        None => same_provider(acc_provider, fallback_cfg),
    }
}

/// Keeps the last account entry per non-empty `id` so project/local layers
/// override user-layer accounts with the same id.
fn effective_accounts(settings: &Settings) -> Vec<&AccountEntry> {
    let mut seen = HashSet::new();
    let mut rev = Vec::new();
    for acc in settings.accounts.iter().rev() {
        if !acc.id.is_empty() && seen.insert(acc.id.as_str()) {
            rev.push(acc);
        }
    }
    rev.reverse();
    rev
}

fn resolve_account_key(
    acc: &AccountEntry,
    base_url: &str,
    fallback_cfg: &ProviderConfig,
    store: &dyn zerith_core::secrets::SecretStore,
) -> Option<String> {
    let key_ref = acc.api_key_ref.as_deref().or(Some(acc.id.as_str()));
    let read = |r: Option<&str>| {
        zerith_core::secrets::resolve_api_key_with(
            store,
            |k| std::env::var(k).ok(),
            &acc.provider,
            r,
        )
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty())
    };
    if let Some(k) = read(key_ref) {
        return Some(k);
    }
    let uses_default_ref =
        acc.api_key_ref.is_none() || acc.api_key_ref.as_deref() == Some(acc.id.as_str());
    if uses_default_ref {
        if let Some(k) = read(None) {
            return Some(k);
        }
        let same_url = !base_url.trim().is_empty()
            && base_url.trim_end_matches('/') == fallback_cfg.base_url.trim_end_matches('/');
        if same_provider(&acc.provider, fallback_cfg) || same_url {
            return fallback_cfg.api_key.clone();
        }
    }
    None
}

fn candidate_from_account(
    settings: &Settings,
    acc: &AccountEntry,
    spec_model: &str,
    fallback_cfg: &ProviderConfig,
) -> RouteCandidate {
    candidate_from_account_with(
        settings,
        acc,
        spec_model,
        fallback_cfg,
        &zerith_core::secrets::Configured,
    )
}

/// Reads the account's OAuth credential and renews it when inside the skew.
///
/// A failed refresh returns the stale credential on purpose: the provider then
/// answers 401 and the gateway fails over to the next account — the same end
/// state as any dead account, with no extra retry path to keep alive.
///
/// ponytail: renews only pre-emptively (300 s before expiry). If that ever
/// proves tight, the upgrade is a refresher callback injected into `Gateway`.
pub fn hydrate_oauth(
    acc: &AccountEntry,
    store: &dyn zerith_core::secrets::SecretStore,
) -> Option<zerith_providers::OAuthCredential> {
    hydrate_oauth_with(acc, store, &|c| {
        zerith_providers::oauth::renew(c).map_err(|e| e.to_string())
    })
}

/// Same as `hydrate_oauth`, with the refresh call injected. Test seam.
pub fn hydrate_oauth_with(
    acc: &AccountEntry,
    store: &dyn zerith_core::secrets::SecretStore,
    refresh: &dyn Fn(
        &zerith_providers::OAuthCredential,
    ) -> std::result::Result<zerith_providers::OAuthCredential, String>,
) -> Option<zerith_providers::OAuthCredential> {
    // `agy` keeps its own login: there is nothing to look up or renew.
    if acc.oauth_tool.as_deref() == Some("antigravity") {
        return Some(zerith_providers::antigravity::credential());
    }
    let load = || {
        zerith_core::secrets::load_oauth(store, &acc.id)
            .ok()
            .flatten()
    };
    let cred = load()?;
    // `oauth::renew` never refreshes a credential imported from a CLI's file:
    // it re-reads that file, since a refresh would rotate the CLI's token and
    // log it out.
    if !cred.needs_refresh(oauth_now()) {
        return Some(cred);
    }
    // Parallel turns and subagents hit this together; a rotating refresh
    // token used twice loses the login. One refresh per account at a time,
    // and whoever waited reads what the first one saved.
    let lock = refresh_lock(&acc.id);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    let cred = load()?;
    if !cred.needs_refresh(oauth_now()) {
        return Some(cred);
    }
    let renew_or_fallback = |c: &zerith_providers::OAuthCredential| match refresh(c) {
        Ok(fresh) => Ok(fresh),
        Err(e)
            if c.is_imported()
                && c.expires_at > 0
                && c.expires_at <= oauth_now()
                && c.refresh_token.is_some() =>
        {
            zerith_providers::oauth::refresh(c.tool, c).map_err(|re| format!("{e}; {re}"))
        }
        Err(e) => Err(e),
    };
    match renew_or_fallback(&cred) {
        Ok(fresh) => {
            // ponytail: a failed write only costs one extra refresh next turn.
            let _ = zerith_core::secrets::save_oauth(store, &acc.id, &fresh);
            Some(fresh)
        }
        // Another process (the desktop, a `zerith -p`, the Telegram worker)
        // may have just used the same rotating refresh token: ours is then
        // refused, but its fresh credential is already in the vault.
        Err(_) => Some(
            load()
                .filter(|c| !c.needs_refresh(oauth_now()))
                .unwrap_or(cred),
        ),
    }
}

/// Loads `account`'s OAuth credential from the OS keyring and renews it if
/// stale, holding the same per-account `refresh_lock` as [`hydrate_oauth`].
pub fn fresh_oauth(
    account: &str,
) -> std::result::Result<zerith_providers::OAuthCredential, String> {
    fresh_oauth_with(account, &zerith_core::secrets::Configured, &|c| {
        zerith_providers::oauth::renew(c).map_err(|e| e.to_string())
    })
}

/// Same as [`fresh_oauth`], with secret store and refresh injected. Test seam.
pub fn fresh_oauth_with(
    account: &str,
    store: &dyn zerith_core::secrets::SecretStore,
    refresh: &dyn Fn(
        &zerith_providers::OAuthCredential,
    ) -> std::result::Result<zerith_providers::OAuthCredential, String>,
) -> std::result::Result<zerith_providers::OAuthCredential, String> {
    let load = || -> std::result::Result<zerith_providers::OAuthCredential, String> {
        zerith_core::secrets::load_oauth(store, account)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "sem credencial no cofre para esta conta".to_string())
    };
    let cred = load()?;
    if !cred.needs_refresh(oauth_now()) {
        return Ok(cred);
    }
    let lock = refresh_lock(account);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    let cred = load()?;
    if !cred.needs_refresh(oauth_now()) {
        return Ok(cred);
    }
    let fresh = match refresh(&cred) {
        Ok(fresh) => fresh,
        // An imported credential that expired and whose external CLI has not
        // refreshed yet can fall back to our refresh_token if available.
        Err(e)
            if cred.is_imported()
                && cred.expires_at > 0
                && cred.expires_at <= oauth_now()
                && cred.refresh_token.is_some() =>
        {
            match zerith_providers::oauth::refresh(cred.tool, &cred) {
                Ok(f) => f,
                Err(_) => return Err(e),
            }
        }
        // An imported credential the CLI has not renewed yet (and not known expired) is used as is.
        Err(_) if cred.is_imported() => return Ok(cred),
        // Lost the race to another process: it saved a fresh one.
        Err(e) => {
            return match load() {
                Ok(c) if !c.needs_refresh(oauth_now()) => Ok(c),
                _ => Err(e),
            }
        }
    };
    zerith_core::secrets::save_oauth(store, account, &fresh).map_err(|e| e.to_string())?;
    Ok(fresh)
}

/// Forces OAuth renewal even before `expires_at` elapses (e.g. after a 401
/// from an early-revoked access token).
pub fn force_refresh_oauth(
    account: &str,
) -> std::result::Result<zerith_providers::OAuthCredential, String> {
    force_refresh_oauth_with(
        account,
        &zerith_core::secrets::Configured,
        &|c| zerith_providers::oauth::renew(c).map_err(|e| e.to_string()),
        &|c| zerith_providers::oauth::refresh(c.tool, c).map_err(|e| e.to_string()),
    )
}

pub fn force_refresh_oauth_with(
    account: &str,
    store: &dyn zerith_core::secrets::SecretStore,
    renew_fn: &dyn Fn(
        &zerith_providers::OAuthCredential,
    ) -> std::result::Result<zerith_providers::OAuthCredential, String>,
    refresh_fn: &dyn Fn(
        &zerith_providers::OAuthCredential,
    ) -> std::result::Result<zerith_providers::OAuthCredential, String>,
) -> std::result::Result<zerith_providers::OAuthCredential, String> {
    let lock = refresh_lock(account);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    let cred = zerith_core::secrets::load_oauth(store, account)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "sem credencial no cofre para esta conta".to_string())?;
    let fresh = match renew_fn(&cred) {
        Ok(f) if f.access_token != cred.access_token => f,
        _ if cred.refresh_token.is_some() => refresh_fn(&cred)?,
        Ok(f) => f,
        Err(e) => return Err(e),
    };
    zerith_core::secrets::save_oauth(store, account, &fresh).map_err(|e| e.to_string())?;
    Ok(fresh)
}

/// A Muse account's plan, for the Cotas screen and `zerith quota`: cached
/// for 15 min, past that a headless browser reads muse.ai's Settings. Saves
/// the cookies that visit rotated, and puts an exhausted account on cooldown
/// until its weekly reset so routing skips it without a failed turn first.
pub fn muse_plan_quota(
    account: &str,
    cred: &zerith_providers::OAuthCredential,
    store: Option<&zerith_sessions::Store>,
) -> std::result::Result<zerith_providers::oauth::Quota, String> {
    let q = zerith_providers::oauth::fetch_quota_for(cred)
        .map_err(|e| zerith_providers::muse::redact(&e.to_string()));
    if let Some(newer) = zerith_providers::muse::newer_credential(cred) {
        let lock = refresh_lock(account);
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ =
            zerith_core::secrets::save_oauth(&zerith_core::secrets::Configured, account, &newer);
    }
    if let (Some(until), Some(store)) = (zerith_providers::muse::exhausted_until(cred), store) {
        let _ = store.set_account_cooldown(
            account,
            until.saturating_mul(1000),
            Some("muse: limite semanal do plano esgotado"),
        );
    }
    q
}

/// Muse renews its Noise tokens inside the provider, right before it
/// connects, and muse.ai rotates the session cookies on each bootstrap: this
/// writes what the provider renewed back to the OS vault. Once per process.
pub fn install_muse_persistence() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        zerith_providers::muse::set_persist_hook(|account, cred| {
            let lock = refresh_lock(account);
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            // ponytail: a failed write only costs one more bootstrap later
            let _ =
                zerith_core::secrets::save_oauth(&zerith_core::secrets::Configured, account, cred);
        });
    });
}

fn refresh_lock(account: &str) -> std::sync::Arc<std::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(account.to_string())
        .or_default()
        .clone()
}

/// Renews, in place, every OAuth credential of the turn's gateway that is
/// about to expire. The gateway is built once per turn; a tool loop that
/// outlives an access token (Google's last an hour) would otherwise get a 401
/// on every step after that. A failed renew keeps the old one (failover).
pub(crate) fn renew_gateway_oauth(gateway: &mut zerith_providers::gateway::Gateway) {
    let now = oauth_now();
    for cand in &mut gateway.candidates {
        if cand
            .config
            .oauth
            .as_ref()
            .is_some_and(|c| c.needs_refresh(now))
        {
            if let Ok(fresh) = fresh_oauth(&cand.account_id) {
                cand.config.oauth = Some(fresh);
            }
        }
    }
}

fn oauth_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Same as `candidate_from_account`, with the cofre injected. Test seam.
pub fn candidate_from_account_with(
    settings: &Settings,
    acc: &AccountEntry,
    spec_model: &str,
    fallback_cfg: &ProviderConfig,
    store: &dyn zerith_core::secrets::SecretStore,
) -> RouteCandidate {
    let prov_name = canonical_provider(&acc.provider);
    let entry = settings
        .provider_entry(&acc.provider)
        .or_else(|| settings.provider_entry(&prov_name));
    let kind = ProviderKind::parse(&acc.provider);
    let same_fb = same_provider(&acc.provider, fallback_cfg);

    let protocol = acc
        .protocol
        .map(map_protocol)
        .or_else(|| entry.and_then(|e| e.protocol).map(map_protocol))
        .unwrap_or_else(|| {
            if kind == ProviderKind::Custom && same_fb {
                fallback_cfg.protocol
            } else {
                kind.default_protocol()
            }
        });

    let base_url = acc
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            entry
                .and_then(|e| e.base_url.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
        .unwrap_or_else(|| {
            if same_fb && !fallback_cfg.base_url.trim().is_empty() {
                fallback_cfg.base_url.clone()
            } else {
                kind.default_base_url().to_string()
            }
        });

    let api_key = resolve_account_key(acc, &base_url, fallback_cfg, store);
    let default_model = acc
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            entry
                .and_then(|e| e.default_model.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            same_fb
                .then(|| fallback_cfg.default_model.clone())
                .flatten()
        });

    let model = if !spec_model.trim().is_empty() {
        spec_model.trim().to_string()
    } else {
        default_model.clone().unwrap_or_default()
    };

    let mut cfg = ProviderConfig::new(kind);
    cfg.name = prov_name.clone();
    cfg.protocol = protocol;
    cfg.base_url = base_url;
    cfg.api_key = api_key;
    cfg.default_model = default_model;
    cfg.timeout_ms = entry
        .and_then(|e| e.timeout_ms)
        .unwrap_or(fallback_cfg.timeout_ms);
    cfg.context_limit = entry
        .and_then(|e| e.context_limit)
        .or(fallback_cfg.context_limit)
        .or_else(|| zerith_providers::models::context_window(&model));
    cfg.account_id = Some(acc.id.clone());

    // An OAuth account carries no key: the credential replaces it, and a stale
    // credential is left in place so the gateway fails over instead of the turn
    // dying here.
    if acc.auth == zerith_core::settings::AuthMode::Oauth {
        cfg.auth = zerith_providers::AuthMode::Oauth;
        cfg.oauth = hydrate_oauth(acc, store);
        cfg.api_key = None;
        if cfg
            .oauth
            .as_ref()
            .is_some_and(|c| c.tool == zerith_providers::OAuthTool::Muse)
        {
            install_muse_persistence();
        }
    }

    RouteCandidate {
        account_id: acc.id.clone(),
        provider: prov_name,
        model,
        config: cfg,
        priority: acc.priority,
        quota_tokens: acc.quota_tokens,
        quota_requests: acc.quota_requests,
        window_hours: acc.window_hours,
    }
}

fn candidate_from_provider(
    settings: &Settings,
    provider: &str,
    spec_model: &str,
    fallback_cfg: &ProviderConfig,
) -> RouteCandidate {
    let prov_name = canonical_provider(provider);
    let entry = settings
        .provider_entry(provider)
        .or_else(|| settings.provider_entry(&prov_name));
    let kind = ProviderKind::parse(provider);
    let mut cfg = ProviderConfig::new(kind);
    cfg.name = prov_name.clone();
    cfg.timeout_ms = fallback_cfg.timeout_ms;
    cfg.context_limit = fallback_cfg.context_limit;
    if let Some(e) = entry {
        if let Some(p) = e.protocol {
            cfg.protocol = map_protocol(p);
        }
        if let Some(u) = e
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.base_url = u.to_string();
        }
        cfg.default_model = e.default_model.clone();
        if let Some(t) = e.timeout_ms {
            cfg.timeout_ms = t;
        }
        if e.context_limit.is_some() {
            cfg.context_limit = e.context_limit;
        }
    }
    let key_ref = entry.and_then(|e| e.api_key_ref.as_deref());
    cfg.api_key = secrets::resolve_api_key(&prov_name, key_ref).ok().flatten();
    let model = if !spec_model.trim().is_empty() {
        spec_model.trim().to_string()
    } else {
        cfg.default_model.clone().unwrap_or_default()
    };
    RouteCandidate {
        account_id: prov_name.clone(),
        provider: prov_name,
        model,
        config: cfg,
        priority: 0,
        quota_tokens: None,
        quota_requests: None,
        window_hours: 5,
    }
}

fn candidate_from_fallback(spec_model: &str, fallback_cfg: &ProviderConfig) -> RouteCandidate {
    let provider = if fallback_cfg.name.trim().is_empty() {
        fallback_cfg.kind.as_str().to_string()
    } else {
        fallback_cfg.name.clone()
    };
    let account_id = fallback_cfg
        .account_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| provider.clone());
    let model = if !spec_model.trim().is_empty() {
        spec_model.trim().to_string()
    } else {
        fallback_cfg.default_model.clone().unwrap_or_default()
    };
    RouteCandidate {
        account_id,
        provider,
        model,
        config: fallback_cfg.clone(),
        priority: 0,
        quota_tokens: None,
        quota_requests: None,
        window_hours: 5,
    }
}

/// Two accounts that serve the same models the same way: same provider, auth,
/// OAuth tool, endpoint and protocol. A custom endpoint under another account
/// is not a twin, its model list may differ.
fn same_account_kind(a: &AccountEntry, b: &AccountEntry) -> bool {
    a.provider.eq_ignore_ascii_case(&b.provider)
        && a.auth == b.auth
        && a.oauth_tool == b.oauth_tool
        && a.base_url == b.base_url
        && a.protocol == b.protocol
}

/// Resolves a model string (plain model, `provider/model`, `account:model`, or
/// combo name) into an ordered [`Gateway`] of [`RouteCandidate`]s plus the
/// primary display model name. A pinned account keeps first place and its
/// twins ([`same_account_kind`]) follow as failover.
pub fn resolve_gateway(
    settings: &Settings,
    requested_model: &str,
    fallback_cfg: &ProviderConfig,
) -> (Gateway, String) {
    let trimmed = requested_model.trim();
    let combo_models = settings
        .routing
        .combo(trimmed)
        .filter(|c| !c.models.is_empty())
        .map(|c| c.models.as_slice());
    let targets: Vec<&str> = match combo_models {
        Some(ms) => ms.iter().map(String::as_str).collect(),
        None => vec![trimmed],
    };

    let accounts = effective_accounts(settings);
    let known_account_ids: Vec<&str> = accounts.iter().map(|a| a.id.as_str()).collect();

    let mut candidates: Vec<RouteCandidate> = Vec::new();
    let mut saw_explicit_disabled = false;

    for target in targets {
        let spec = ModelSpec::parse_with_accounts(target, &known_account_ids);
        if let Some(ref acc_id) = spec.account_id {
            if let Some(acc) = accounts.iter().copied().find(|a| a.id == *acc_id) {
                if acc.enabled {
                    candidates.push(candidate_from_account(
                        settings,
                        acc,
                        &spec.model,
                        fallback_cfg,
                    ));
                    // The pinned account first, then the other enabled accounts
                    // of the same provider (a second subscription), so a 429 on
                    // one moves to the next instead of failing the turn.
                    let mut twins: Vec<&AccountEntry> = accounts
                        .iter()
                        .copied()
                        .filter(|a| a.enabled && a.id != acc.id && same_account_kind(a, acc))
                        .collect();
                    twins.sort_by_key(|a| a.priority);
                    for twin in twins {
                        candidates.push(candidate_from_account(
                            settings,
                            twin,
                            &spec.model,
                            fallback_cfg,
                        ));
                    }
                } else {
                    saw_explicit_disabled = true;
                }
            }
            continue;
        }

        let (target_provider, provider_explicit_or_configured) = if let Some(ref p) = spec.provider
        {
            (Some(p.clone()), true)
        } else if let Some(inferred) = infer_provider(&spec.model) {
            let name = inferred.as_str();
            let has_entry = settings.provider_entry(name).is_some();
            if !settings.accounts.is_empty() || has_entry {
                (Some(name.to_string()), has_entry)
            } else {
                (None, false)
            }
        } else {
            (None, false)
        };

        let mut matched: Vec<&AccountEntry> = accounts
            .iter()
            .copied()
            .filter(|a| {
                a.enabled
                    && compatible_provider(&a.provider, target_provider.as_deref(), fallback_cfg)
            })
            .collect();
        matched.sort_by_key(|a| a.priority);

        if !matched.is_empty() {
            for acc in matched {
                candidates.push(candidate_from_account(
                    settings,
                    acc,
                    &spec.model,
                    fallback_cfg,
                ));
            }
        } else if let Some(ref tp) = target_provider {
            if provider_explicit_or_configured && !same_provider(tp, fallback_cfg) {
                candidates.push(candidate_from_provider(
                    settings,
                    tp,
                    &spec.model,
                    fallback_cfg,
                ));
            } else {
                candidates.push(candidate_from_fallback(&spec.model, fallback_cfg));
            }
        } else {
            candidates.push(candidate_from_fallback(&spec.model, fallback_cfg));
        }
    }

    if candidates.is_empty() && !saw_explicit_disabled {
        let parsed = ModelSpec::parse_with_accounts(trimmed, &known_account_ids);
        candidates.push(candidate_from_fallback(&parsed.model, fallback_cfg));
    }

    let display_model = candidates
        .first()
        .map(|c| c.model.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let parsed = ModelSpec::parse_with_accounts(trimmed, &known_account_ids);
            if parsed.model.is_empty() {
                trimmed.to_string()
            } else {
                parsed.model
            }
        });

    (Gateway::new(candidates), display_model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zerith_memory::backend::{Fact, FactKind, MemoryError, RecallHit, Result as MemResult};

    /// A backend that answers from a fixed list, so the prompt rendering can be
    /// tested without a database or a network.
    pub(crate) struct Fixed(pub(crate) Vec<String>);

    impl MemoryBackend for Fixed {
        fn remember(
            &self,
            _scope: &Scope,
            _kind: FactKind,
            _text: &str,
            _confidence: zerith_memory::Confidence,
            _source: Option<&str>,
        ) -> MemResult<i64> {
            Ok(1)
        }

        fn recall(&self, _s: &Scope, _q: &str, limit: usize) -> MemResult<Vec<RecallHit>> {
            Ok(self
                .0
                .iter()
                .take(limit)
                .enumerate()
                .map(|(i, text)| RecallHit {
                    fact: Fact {
                        id: i as i64 + 1,
                        scope: "user:test".into(),
                        kind: FactKind::Fact,
                        text: text.clone(),
                        source: None,
                        session_id: None,
                        confidence: zerith_memory::Confidence::Confirmed,
                        created_at: 0,
                        updated_at: 0,
                        superseded_by: None,
                        proof_count: 1,
                        occurred_at: None,
                    },
                    score: 0.0,
                    hybrid_match: false,
                })
                .collect())
        }

        fn list(&self, _s: &Scope, _l: usize) -> MemResult<Vec<Fact>> {
            Err(MemoryError::Empty)
        }
        fn get(&self, id: i64) -> MemResult<Fact> {
            Err(MemoryError::NotFound(id))
        }
        fn update(&self, _id: i64, _t: &str) -> MemResult<()> {
            Ok(())
        }
        fn forget(&self, _id: i64) -> MemResult<()> {
            Ok(())
        }
        fn supersede(&self, _o: i64, _b: i64) -> MemResult<()> {
            Ok(())
        }
        fn export(&self, _s: &Scope) -> MemResult<Vec<Fact>> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn facts_are_rendered_with_their_confidence() {
        let mem = Fixed(vec!["o projeto usa Rust".into()]);
        let block = recall_block(&mem, &Scope::user("t"), "qual a linguagem? Rust?");
        assert!(block.contains("[confirmed] o projeto usa Rust"), "{block}");
    }

    /// A rule the model saved rides on every turn, marked inferred so its
    /// origin shows; one the person confirmed is marked confirmed.
    #[test]
    fn model_saved_rules_ride_marked_inferred() {
        let mem = zerith_memory::SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("t");
        mem.remember(
            &s,
            FactKind::Instruction,
            "o usuário quer respostas curtas",
            zerith_memory::Confidence::Inferred,
            None,
        )
        .unwrap();
        let block = recall_block(&mem, &s, "qual o status do servidor?");
        assert!(
            block.contains("[inferred] o usuário quer respostas curtas"),
            "{block}"
        );
    }

    /// The person's real library on 2026-12-08: past 50 facts the oldest
    /// rules stopped riding, a project decision rode on every turn, and a
    /// bug-fix request brought facts that only shared "teste" or "falha".
    #[test]
    fn rules_ride_past_fifty_facts_and_unrelated_facts_stay_out() {
        let mem = zerith_memory::SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("t");
        let (c, i) = (
            zerith_memory::Confidence::Confirmed,
            zerith_memory::Confidence::Inferred,
        );
        let rule = "Regra: se o equipamento estiver EM PRODUÇÃO, nunca executar comandos sem perguntar antes.";
        mem.remember(&s, FactKind::Instruction, rule, c, Some("hermes:MEMORY.md"))
            .unwrap();
        // Imported "preferences" that are really side projects.
        mem.remember(
            &s,
            FactKind::Preference,
            "Impressora 3D: Elegoo Centauri Carbon.",
            c,
            Some("hermes:USER.md"),
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Preference,
            "prefere respostas curtas e diretas",
            c,
            None,
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Decision,
            "Container do Orion no Proxmox da Globenet usa IP privado.",
            i,
            None,
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Fact,
            "Win (MSYS): abrir URL com rundll32, cmd start falha.",
            i,
            None,
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Fact,
            "O backup do Orion fica em D:\\PROJETOS TESTE\\orion\\backup.tgz.",
            i,
            None,
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Fact,
            "O Rust do PC fica em D:\\DEV\\.cargo, fora do PATH.",
            i,
            None,
        )
        .unwrap();
        // 60 newer facts push the rule out of the 50 most recently updated.
        for n in 0..60 {
            mem.remember(
                &s,
                FactKind::Entity,
                &format!("Cliente{n} tem o concentrador CCR{n} na VLAN {n}."),
                i,
                None,
            )
            .unwrap();
        }

        let fix = recall_block(&mem, &s, "corrija o teste que falha no parser em Rust");
        assert!(
            fix.contains("EM PRODUÇÃO"),
            "the rule rides past 50 facts: {fix}"
        );
        assert!(
            fix.contains("fora do PATH"),
            "the Rust toolchain is about this: {fix}"
        );
        assert!(!fix.contains("rundll32"), "only shares 'falha': {fix}");
        assert!(
            !fix.contains("backup.tgz"),
            "only shares 'teste' (a path): {fix}"
        );
        assert!(
            !fix.contains("Container do Orion"),
            "a project decision, unrelated: {fix}"
        );
        assert!(!fix.contains("Elegoo"), "an imported side project: {fix}");
        assert!(
            fix.contains("respostas curtas"),
            "a preference confirmed in Zerith: {fix}"
        );

        let orion = recall_block(&mem, &s, "suba o container do Orion no Proxmox");
        assert!(orion.contains("Container do Orion"), "{orion}");
        assert!(orion.contains("EM PRODUÇÃO"), "{orion}");
        let printer = recall_block(&mem, &s, "fatie a peça para a impressora Elegoo");
        assert!(
            printer.contains("Elegoo"),
            "joins when asked about: {printer}"
        );
    }

    #[test]
    fn confirmed_preferences_always_join_and_rules_always() {
        let mem = zerith_memory::SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("t");
        let c = zerith_memory::Confidence::Confirmed;
        mem.remember(
            &s,
            FactKind::Preference,
            "prefere respostas curtas",
            c,
            None,
        )
        .unwrap();
        mem.remember(&s, FactKind::Fact, "o gato se chama Rex", c, None)
            .unwrap();
        mem.remember(
            &s,
            FactKind::Entity,
            "VPS 192.0.2.234: servidor Minecraft",
            c,
            None,
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Fact,
            "Impressora 3D: Elegoo Centauri Carbon",
            c,
            None,
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Instruction,
            "nunca execute em produção sem aprovação",
            c,
            None,
        )
        .unwrap();
        let block = recall_block(&mem, &s, "acesse o switch cisco");
        assert!(block.contains("nunca execute em produção"), "{block}");
        // The confirmed preference is the user profile: it rides even when the
        // request is about something else.
        assert!(block.contains("prefere respostas curtas"), "{block}");
        assert!(!block.contains("Elegoo"), "{block}");
        assert!(!block.contains("Rex"), "{block}");
        assert!(!block.contains("VPS"), "{block}");
        assert!(
            recall_block(&mem, &s, "fatiar no orcaslicer para a impressora 3d").contains("Elegoo")
        );
        assert!(recall_block(&mem, &s, "gato").contains("Rex"));
        assert!(recall_block(&mem, &s, "reinicie o minecraft na vps").contains("192.0.2.234"));
    }

    #[test]
    fn inferred_preferences_ride_in_profile_after_confirmed() {
        let mem = zerith_memory::SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("t");
        mem.remember(
            &s,
            FactKind::Preference,
            "prefere respostas em tópicos",
            zerith_memory::Confidence::Inferred,
            Some("session-1"),
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Preference,
            "sempre responda em português",
            zerith_memory::Confidence::Confirmed,
            Some("user"),
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Preference,
            "gosta de impressora 3d",
            zerith_memory::Confidence::Inferred,
            Some("hermes:USER.md"),
        )
        .unwrap();
        let block = recall_block(&mem, &s, "acesse o switch cisco");
        let c_pos = block
            .find("sempre responda em português")
            .expect("confirmed preference must ride");
        let i_pos = block
            .find("prefere respostas em tópicos")
            .expect("inferred Zerith preference must ride");
        assert!(c_pos < i_pos, "confirmed must precede inferred: {block}");
        assert!(
            !block.contains("impressora 3d"),
            "imported preferences stay gated on matching: {block}"
        );
    }

    #[test]
    fn an_empty_memory_adds_no_section_at_all() {
        let mem = Fixed(vec![]);
        assert_eq!(recall_block(&mem, &Scope::user("t"), "x"), "");
    }

    #[test]
    fn the_block_stops_at_the_budget_instead_of_growing_forever() {
        let big = "x".repeat(500);
        let mem = Fixed(vec![big; 20]);
        let block = recall_block(&mem, &Scope::user("t"), "x");
        assert!(block.len() <= MEMORY_BUDGET_CHARS + 128, "{}", block.len());
    }

    #[test]
    fn confirmed_rules_and_query_hits_are_never_starved_by_inferred_rules() {
        let mem = zerith_memory::SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("t");
        mem.remember(
            &s,
            FactKind::Instruction,
            "regra confirmada global",
            zerith_memory::Confidence::Confirmed,
            Some("user"),
        )
        .unwrap();
        for i in 0..12 {
            mem.remember(
                &s,
                FactKind::Instruction,
                &format!("regra inferida numero {i}: {}", "detalhe ".repeat(40)),
                zerith_memory::Confidence::Inferred,
                Some("session-x"),
            )
            .unwrap();
        }
        mem.remember(
            &s,
            FactKind::Entity,
            "OLT Parks do Amauri alcançada por telnet via túnel SSH no jump 192.0.2.10:9090",
            zerith_memory::Confidence::Inferred,
            Some("session-y"),
        )
        .unwrap();
        let block = recall_block(&mem, &s, "autenticar ont na parks do cliente amauri");
        assert!(block.contains("regra confirmada global"), "{block}");
        assert!(
            block.contains("OLT Parks do Amauri alcançada por telnet"),
            "query hit must not be starved by inferred rules: {block}"
        );
    }
}

/// At most this many routes go in the prompt.
const MAX_SKILL_ROUTES: usize = 5;

/// Hints for the method and fact skills a task may call for, named only when
/// installed: a library with a hundred device skills would otherwise bury
/// them. At most [`MAX_SKILL_ROUTES`], in this order: tools that give facts
/// (a calculator, a rule analyzer, the RFC text) and the checks before
/// "done" first. Never a route to a skill that imposes a ritual on every
/// task: `brainstorming` (stops until a person approves a design),
/// `test-driven-development`, `writing-plans`, `rust-best-practices` (30k
/// characters) or the thinking frameworks; the model chooses its process.
fn skill_routes(installed: &[String]) -> String {
    let has = |n: &str| installed.iter().any(|x| x == n);
    let candidates: [(bool, &str); 8] = [
        (
            has("systematic-debugging"),
            "- Bug difícil, teste falhando sem causa clara: `systematic-debugging`.",
        ),
        (
            has("verification-before-completion"),
            "- Antes de dizer que terminou: `verification-before-completion` (rodar a verificação e ler a saída).",
        ),
        (
            has("subnet-calculator"),
            "- Sub-rede, wildcard, VLSM ou \u{201c}mesma rede?\u{201d}: `subnet-calculator` (números da ferramenta, não de memória).",
        ),
        (
            has("fwrule-analyzer"),
            "- Regras de firewall sombreadas ou conflitantes: `fwrule-analyzer`.",
        ),
        (
            has("thinking-pre-mortem"),
            "- Mudança de rede em produção, deploy ou migração cara de reverter: `thinking-pre-mortem`.",
        ),
        (
            has("rfc-lookup"),
            "- Citar RFC ou seção: `rfc-lookup`, não de memória.",
        ),
        (
            has("bgp-registry-intel"),
            "- RPKI, RDAP, prefixos anunciados, PeeringDB: `bgp-registry-intel`.",
        ),
        (
            has("pg-indexing") || has("pg-query-patterns") || has("pg-online-migrations"),
            "- Postgres (consulta lenta, índice, migração, lock): a skill `pg-*` correspondente.",
        ),
    ];
    let lines: Vec<&str> = candidates
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, l)| *l)
        .take(MAX_SKILL_ROUTES)
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "[Skills de apoio] Quando a tarefa for de um destes tipos, a skill indicada ajuda:\n{}",
        lines.join("\n")
    )
}

/// What to tell the model about the working-method tools it was given. Only
/// the tools present are mentioned; static text, so the prompt cache stays warm.
pub(crate) fn tool_guidance(tools: &zerith_tools::Registry) -> String {
    let has = |n: &str| tools.get(n).is_some();
    let mut out = String::new();
    if has("task_plan") {
        out.push_str(
            "\n\n# Lista de tarefas\nEm tarefas com 3 ou mais passos, prefira `task_plan` para criar e atualizar o checklist ordenado em uma única chamada (`steps: [{title, status}]`), chamando-o em paralelo com as ferramentas de trabalho para não adicionar turnos extras. Em geral, mantenha exatamente uma tarefa `in_progress` por vez (ou as etapas paralelas em andamento) e marque as finalizadas como `completed` (ou `skipped`/`failed` quando aplicável), sem acumular.",
        );
        if has("task_create") {
            out.push_str(
                " Use `task_create`/`task_update` apenas se precisar gerenciar itens individuais com dependências.",
            );
        }
    } else if has("task_create") {
        out.push_str(
            "\n\n# Lista de tarefas\nEm trabalho com vários passos, crie as tarefas com `task_create` antes de começar e atualize-as com `task_update` conforme avança. Mantenha exatamente uma tarefa `in_progress` por vez; marque `completed` assim que terminar, sem acumular.",
        );
    }
    if has("agent") {
        out.push_str(
            "\n\n# Subagentes\nUse `agent` para explorar o código ou pesquisar sem encher o seu contexto: só a resposta final volta. Para trabalho independente, chame vários `agent` na mesma mensagem. O prompt precisa bastar sozinho.",
        );
        if has("agent_manage") {
            out.push_str(
                " Vários `agent` na mesma mensagem já rodam em paralelo; `run_in_background` só quando você tem outro trabalho enquanto isso. Um subagente em segundo plano é recolhido com uma chamada `agent_manage action=result` (espera ele terminar), corrigido com `send` e parado com `stop` (devolve o que ele já fez). Não faça `list`/`sleep` em loop esperando.",
            );
        }
    }
    if has("skill") {
        out.push_str(
            "\n\n# Skills\nQuando uma skill relevante já vier pré-carregada em `<system-reminder>`, siga as instruções dela diretamente sem chamar `skill` de novo. Para outra tarefa especializada (equipamento de rede, Proxmox, WireGuard, OLT, Zabbix, Linux ou procedimento), carregue a skill listada com `skill` (ou busque com `skill_search`) no primeiro passo antes de executar comandos.",
        );
    }
    if has("ask_user") {
        out.push_str(
            "\n\n# Perguntas\nSe falta uma decisão que só o usuário pode tomar, use `ask_user` em vez de adivinhar. O usuário pode escolher uma das opções sugeridas ou escrever uma resposta livre diferente delas — entenda e siga exatamente o que ele respondeu.",
        );
    }
    if has("memory") {
        out.push_str(
            "\n\n# Memória\nQuando o usuário revelar uma preferência, instrução, entidade (nome, empresa, cliente, servidor, IP, ASN), decisão ou fato durável, salve com `memory` `action: save` na hora, sem pedir (usando `kind`: `instruction`, `preference`, `entity`, `decision`, `project` ou `fact`). Use `recall` para listar/buscar fatos salvos, `update` para atualizar um fato que mudou e `forget` para apagar um fato obsoleto. Não salve progresso de tarefa nem segredos.",
        );
    }
    if has("edit_file") {
        out.push_str(
            "\n\n# Edição\nLeia um arquivo com `read_file` antes de alterá-lo com `edit_file` ou `write_file`. Se algum comando `shell`, formatter ou subagente modificar um arquivo já lido, releia com `read_file` antes da próxima edição. Para 2 ou mais edições no mesmo arquivo, agrupe em uma única chamada `multi_edit`.",
        );
    }
    if has("create_skill") || has("create_agent") {
        out.push_str(
            "\n\n# Criar skills e agentes\nSó crie uma skill ou um agente quando a pessoa pedir, ou quando um procedimento claramente se repetir; nunca por conta própria em silêncio. O que você cria nasce desativado e a pessoa precisa revisar e ativar. Skill: a descrição é UMA frase dizendo QUANDO usar; o corpo traz passos numerados, armadilhas e como verificar; detalhes longos vão em references/. Agente: um papel focado, o mínimo de ferramentas, um critério de parada e o formato da resposta. Nunca coloque chaves, senhas nem caminhos da pasta pessoal.",
        );
    }
    out
}

/// First line of the pinned-instructions note.
pub const PINNED_HEADER: &str = "[instruções fixas do usuário]";
/// Pinned instructions past this many bytes are cut, with a warning.
const PINNED_MAX: usize = 8 * 1024;

/// The note a turn appends after the prompt: `[context] pinned_instructions`
/// plus the workspace's `.zerith/PINNED.md`, read again every turn so an edit
/// counts at once and a compaction never loses it. A synthetic user note,
/// never the system prompt (that would break the provider's prefix cache).
/// Concept after Goose `platform_extensions/tom.rs` ("top of mind" text and
/// file re-sent every turn, Apache-2.0) and Claude Code's re-injection after
/// compaction.
pub fn pinned_note(settings: Option<&Settings>, workspace: &std::path::Path) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(workspace.join(".zerith").join("PINNED.md"))
        .ok()
        .and_then(|f| {
            let mut b = Vec::new();
            f.take(PINNED_MAX as u64 + 4).read_to_end(&mut b).ok()?;
            Some(String::from_utf8_lossy(&b).into_owned())
        });
    let parts: Vec<&str> = [
        settings.and_then(|s| s.context.pinned_instructions.as_deref()),
        file.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .collect();
    if parts.is_empty() {
        return None;
    }
    let mut body = parts.join("\n\n");
    if body.len() > PINNED_MAX {
        let mut cut = PINNED_MAX;
        while !body.is_char_boundary(cut) {
            cut -= 1;
        }
        body.truncate(cut);
        body.push_str("\n[cortado: as instruções fixas passam de 8 KB]");
    }
    Some(format!("{PINNED_HEADER}\n{body}"))
}

/// The skills index for a turn with the `skill` tool: name and description of
/// each enabled skill when they all fit `budget`, otherwise the ones relevant
/// to `prompt` plus a pointer to `skill_search`. Bodies are never inlined; that
/// is what the tool is for.
///
/// The section changes with the request only for libraries past the budget;
/// recalled memory already varies per turn just above it, so the provider's
/// prefix cache is not made worse.
/// Skills that fit a task the model just read from a file, as one reminder
/// line, or `None` when nothing fits better than the prompt already did.
/// Requires at least 4 distinct matching tokens, a BM25 floor >= 4.0, and
/// score >= 50% of the top hit so common English/config words never surface
/// unrelated skills (e.g. `earnings-preview` on an OLT file).
pub fn skill_hint(
    lib: &zerith_skills::Library,
    text: &str,
    prompt: &str,
    loaded: &std::collections::HashSet<String>,
) -> Option<String> {
    let head: String = text.chars().take(6000).collect();
    let already: Vec<String> = zerith_skills::search::search(lib, prompt, 3)
        .into_iter()
        .map(|h| h.name)
        .chain(loaded.iter().cloned())
        .collect();
    let hits = zerith_skills::search::search(lib, &head, 4);
    let best = hits.first()?.score;
    let names: Vec<String> = hits
        .into_iter()
        .filter(|h| {
            h.matched.len() >= 4
                && h.score >= 4.0
                && h.score >= best * 0.5
                && !already.contains(&h.name)
        })
        .take(3)
        .map(|h| format!("`{}`", h.name))
        .collect();
    (!names.is_empty()).then(|| {
        format!(
            "[Skills] O que você acabou de ler descreve a tarefa. Skills ligadas a ela: {}. Carregue com a ferramenta `skill` as que se aplicam antes de agir.",
            names.join(", ")
        )
    })
}

pub fn skills_index(lib: &zerith_skills::Library, prompt: &str, budget: usize) -> String {
    let Ok(catalog) = lib.catalog() else {
        return String::new();
    };
    if catalog.is_empty() {
        return String::new();
    }
    let total = catalog.len();
    let mut out = String::from(SKILLS_HEADER);
    let footer = format!(
        "\nHá {total} skills instaladas; use skill_search para achar outras (palavras-chave em inglês e português)."
    );
    let (picked, partial) = pick_skills(lib, catalog, prompt, budget.saturating_sub(out.len()));
    let reserve = if partial { footer.len() } else { 0 };
    // The intro only with room for it and at least one line: a tiny budget
    // keeps the header and the footer, nothing more.
    const INTRO: &str = "\nAs mais ligadas a este pedido:";
    let lines = skill_lines(&picked, partial);
    let first = lines.first().map_or(0, String::len);
    let intro = partial && !picked.is_empty();
    if intro && out.len() + INTRO.len() + first + reserve > budget {
        return format!("{out}{footer}");
    }
    if intro {
        out.push_str(INTRO);
    }
    for line in lines {
        if out.len() + line.len() + reserve > budget {
            break;
        }
        out.push_str(&line);
    }
    if partial {
        out.push_str(&footer);
    }
    out
}

/// The skills section of the system prompt for a turn without the `skill`
/// tool.
///
/// The spec is specific: do not load every skill body into context. So this
/// lists name and description for enabled skills only (the relevant ones when
/// the library is past the budget), and inlines the body of a skill only when
/// the user named it, the only way a tool-less turn can use one.
pub fn skills_block(lib: &zerith_skills::Library, prompt: &str, budget: usize) -> String {
    let catalog = match lib.catalog() {
        Ok(c) => c,
        Err(_) => return String::new(),
    };
    if catalog.is_empty() {
        return String::new();
    }
    let total = catalog.len();
    let mut out = String::from("# Skills disponíveis");
    let (picked, partial) = pick_skills(lib, catalog, prompt, budget);
    let mut spent = 0usize;
    for line in skill_lines(&picked, partial) {
        if spent + line.len() > budget {
            break;
        }
        spent += line.len();
        out.push_str(&line);
    }
    if partial {
        out.push_str(&format!(
            "\nHá {total} skills instaladas; cite o nome de uma no pedido para carregá-la."
        ));
    }
    // Named in the request: the body is what the user is asking for.
    for (name, _) in picked.iter().filter(|(n, _)| names_skill(prompt, n)) {
        if let Ok(body) = lib.load_body(name) {
            let room = budget.saturating_sub(spent);
            let take: String = body.chars().take(room).collect();
            if !take.is_empty() {
                out.push_str("\n\n## ");
                out.push_str(name);
                out.push('\n');
                out.push_str(&take);
                spent += take.len();
            }
        }
    }
    out
}

/// Header of the preloaded-skills block in the turn reminder.
const PRELOADED_SKILLS_HEADER: &str =
    "# Skills pré-carregadas para este pedido (siga diretamente; só chame `skill` para a que estiver marcada como CORTADA)";

/// The skills [`auto_inline_skills`] put in `reminder` (its `## name` lines).
/// A skill's own `## Section` headings are not names: a name is one word.
pub fn preloaded_skill_names(reminder: &str) -> Vec<String> {
    let Some((_, block)) = reminder.split_once(PRELOADED_SKILLS_HEADER) else {
        return Vec::new();
    };
    block
        .lines()
        .take_while(|l| !l.starts_with("# ") && !l.starts_with("</system-reminder>"))
        .filter_map(|l| l.strip_prefix("## "))
        .map(|n| n.trim().to_string())
        .filter(|n| {
            !n.is_empty()
                && !n.starts_with(|c: char| c.is_uppercase())
                && !n.contains(char::is_whitespace)
        })
        .collect()
}

/// Pre-loads, into the transient `<system-reminder>`, up to 2 skills the
/// prompt names (`use a skill X`, the `/` popup). Like Hermes Agent, nothing
/// is pre-loaded by keyword guess: the model sees the catalog (or the BM25
/// shortlist) and loads what fits with `skill`. A guess cost a 22 KB
/// `security-audit` body on every "fix the failing tests".
///
/// The skills the active agent pins (`skills:` in its definition) come first:
/// Hermes' `skills.auto_load` and `hermes -s` (agent/skill_commands.py
/// `build_auto_load_prompt` / `build_preloaded_skills_prompt`, MIT) load a
/// body only because someone chose it, never by guess; this is that.
// ponytail: pinned bodies share the 3.6 KB budget with named ones; give them
// their own if an agent pins a long skill and the cut hurts.
fn auto_inline_skills(
    lib: &zerith_skills::Library,
    catalog: &[(String, String)],
    prompt: &str,
    pinned: &[String],
    budget: usize,
) -> String {
    let mut chosen: Vec<(String, usize)> = pinned
        .iter()
        .filter(|n| catalog.iter().any(|(c, _)| c == *n))
        .cloned()
        .map(|n| (n, budget))
        .collect();
    let named: Vec<(String, usize)> = catalog
        .iter()
        .filter(|(n, _)| names_skill(prompt, n) && !chosen.iter().any(|(c, _)| c == n))
        .take(2)
        .map(|(n, _)| (n.clone(), budget))
        .collect();
    chosen.extend(named);
    // Learned (`ai-created:`) skills rarely get called manually once a library
    // grows past ~100 entries. Preload at most ONE strongly matching learned
    // skill with a compact body cap, without ever auto-inlining bundled skills
    // (like a 22 KB `security-audit` on every "fix the failing tests").
    const AI_PRELOAD_MAX_CHARS: usize = 1400;
    const AI_PRELOAD_MIN_SCORE: f64 = 4.0;
    if let Ok(enabled) = lib.enabled() {
        let ai_names: HashSet<String> = enabled
            .into_iter()
            .filter(|s| s.source.starts_with(zerith_skills::author::AI_SOURCE))
            .map(|s| s.name)
            .collect();
        if !ai_names.is_empty() && !chosen.iter().any(|(c, _)| ai_names.contains(c)) {
            if let Some(hit) = zerith_skills::search::search(lib, prompt, 5)
                .into_iter()
                .find(|h| {
                    ai_names.contains(&h.name)
                        && h.matched.len() >= 2
                        && h.score >= AI_PRELOAD_MIN_SCORE
                })
            {
                chosen.push((hit.name, AI_PRELOAD_MAX_CHARS));
            }
        }
    }
    if chosen.is_empty() {
        return String::new();
    }
    let mut out = String::from(PRELOADED_SKILLS_HEADER);
    let mut spent = out.len();
    let mut added = false;
    for (name, cap) in &chosen {
        if let Some(body) = lib.skill_body(name) {
            let room = budget.saturating_sub(spent).min(*cap);
            if room < 160 {
                break;
            }
            let take: String = body.chars().take(room).collect();
            if !take.trim().is_empty() {
                out.push_str("\n\n## ");
                out.push_str(name);
                out.push('\n');
                if let Some(dir) = lib.skill_dir(name) {
                    let line = format!("[Pasta da skill: {}]\n", dir.display());
                    spent += line.len();
                    out.push_str(&line);
                }
                out.push_str(take.trim());
                spent += take.len() + name.len() + 6;
                if take.len() < body.trim_end().len() {
                    let note = cut_skill_note(name, &body[take.len()..]);
                    spent += note.len();
                    out.push_str(&note);
                }
                let _ = lib.record_use(name);
                added = true;
            }
        }
    }
    if added {
        out
    } else {
        String::new()
    }
}

/// Says that a preloaded body was cut and what is missing. Without it the
/// header ("follow it, do not call `skill`") hid the rest of every long skill
/// the user asked for by name: its checks at the end never ran.
fn cut_skill_note(name: &str, rest: &str) -> String {
    let titles: Vec<&str> = rest
        .lines()
        .filter_map(|l| l.strip_prefix("## "))
        .map(str::trim)
        .take(12)
        .collect();
    let missing = if titles.is_empty() {
        String::new()
    } else {
        format!(" Faltam: {}.", titles.join("; "))
    };
    format!(
        "\n[CORTADA AQUI: este é só o começo. Antes de agir, chame `skill` com name \"{name}\" e siga o texto inteiro.{missing}]"
    )
}

/// Which skills a section lists, and whether that is only part of them.
/// All of them when every `- name: description` line fits `room`; else the
/// ones `prompt` names, then the best BM25 matches, up to [`SKILLS_TOP_K`].
fn pick_skills(
    lib: &zerith_skills::Library,
    catalog: Vec<(String, String)>,
    prompt: &str,
    room: usize,
) -> (Vec<(String, String)>, bool) {
    let full: usize = catalog.iter().map(|(n, d)| n.len() + d.len() + 5).sum();
    if full <= room {
        return (catalog, false);
    }
    let mut picked: Vec<(String, String)> = catalog
        .into_iter()
        .filter(|(n, _)| names_skill(prompt, n))
        .take(SKILLS_TOP_K)
        .collect();
    let hits = zerith_skills::search::search(lib, prompt, SKILLS_TOP_K);
    // ponytail: a hit under a fifth of the best one matched only a common
    // word; listing it costs tokens and points the model the wrong way.
    let floor = hits.first().map_or(0.0, |h| h.score / 5.0);
    for h in hits.into_iter().filter(|h| h.score >= floor) {
        if picked.len() >= SKILLS_TOP_K {
            break;
        }
        if !picked.iter().any(|(n, _)| *n == h.name) {
            picked.push((h.name, h.description));
        }
    }
    (picked, true)
}

/// Every enabled skill as `- name: description`, grouped under `## category`
/// (frontmatter, Hermes folder or plugin; `geral` when none), categories and
/// names in alphabetical order so the text is the same every turn. The
/// descriptions get as short as needed to fit [`SKILLS_FULL_CHARS`].
///
/// Like Hermes' `<available_skills>` index (agent/prompt_builder.py,
/// `_render_skills_index`, MIT) and the name + description list Claude Code and
/// opencode (MIT) show for every skill.
pub fn full_catalog(lib: &zerith_skills::Library) -> String {
    let mut rows: Vec<(String, String, String)> = zerith_skills::search::entries(lib)
        .into_iter()
        .map(|(c, n, d)| {
            let c = c.trim().to_lowercase();
            let c = if c.is_empty() { "geral".to_string() } else { c };
            (c, n, d.split_whitespace().collect::<Vec<_>>().join(" "))
        })
        .collect();
    rows.sort();
    let render = |width: usize| {
        let mut out = String::new();
        let mut last: Option<&str> = None;
        for (c, n, d) in &rows {
            if last != Some(c.as_str()) {
                out.push_str("\n## ");
                out.push_str(c);
                last = Some(c);
            }
            out.push_str(&format!("\n- {n}: {}", clip_words(d, width)));
        }
        out
    };
    let mut out = String::new();
    for &w in CATALOG_DESC_WIDTHS {
        out = render(w);
        if out.len() <= SKILLS_FULL_CHARS {
            break;
        }
    }
    out
}

/// How many skills the per-turn highlight names.
const LIKELY_SKILLS: usize = 5;

/// Words that find a vendor's skills: what their names and descriptions say.
/// Empty for `generic`/`linux` (any skill says "linux").
pub fn vendor_terms(v: zerith_tools::network::Vendor) -> &'static [&'static str] {
    use zerith_tools::network::Vendor::*;
    match v {
        MikrotikRouterOs => &["mikrotik", "routeros"],
        CiscoIos => &["cisco", "ios"],
        CiscoIosXe => &["cisco", "iosxe", "asr", "bng"],
        CiscoNxos => &["cisco", "nexus", "nxos"],
        CiscoXr => &["cisco", "iosxr"],
        HuaweiVrp => &["huawei", "vrp"],
        HuaweiOlt => &["huawei", "olt", "smartax", "gpon"],
        ZteOlt => &["zte", "olt", "gpon"],
        FiberHomeOlt => &["fiberhome", "olt", "gpon"],
        ParksOlt => &["parks", "olt", "gpon"],
        VsolOlt => &["vsol", "olt", "gpon"],
        Datacom => &["datacom", "dmos", "olt"],
        DatacomDmos => &["datacom", "dmos"],
        DatacomDmswitch => &["datacom", "dmswitch"],
        UbiquitiAirOs => &["ubiquiti", "airos", "airmax", "rf"],
        UbiquitiUnifi => &["ubiquiti", "unifi", "uisp"],
        VyOS => &["vyos", "router"],
        AristaEos => &["arista", "eos"],
        Proxmox => &["proxmox", "pve"],
        JuniperJunos => &["juniper", "junos"],
        FortinetFortiOs => &["fortinet", "fortigate", "fortios"],
        // A Linux server got no skill on connect: the Orion VM's deploy ran
        // with none. Matched by name only (see `device_skills_note`).
        Linux => &["linux"],
        Generic => &[],
    }
}

/// Platform words implied by the inventory devices `prompt` names (by name or
/// host as a whole word; when a client is named too, only that client's).
/// "concentrador da Globenet" → the device's vendor → `mikrotik routeros`.
/// A `generic` device contributes the platform words in its name and tags
/// (`olt-parks` → `olt parks`).
fn device_terms(prompt: &str, devices: &[zerith_tools::network::DeviceEntry]) -> Vec<String> {
    let named: Vec<_> = devices
        .iter()
        .filter(|d| names_skill(prompt, &d.name) || names_skill(prompt, &d.host))
        .collect();
    let of_client: Vec<_> = named
        .iter()
        .filter(|d| d.client.as_deref().is_some_and(|c| names_skill(prompt, c)))
        .copied()
        .collect();
    let picked = if of_client.is_empty() {
        named
    } else {
        of_client
    };
    let mut out: Vec<String> = Vec::new();
    for d in picked {
        let words: Vec<String> = match vendor_terms(d.vendor) {
            [] => zerith_skills::search::tokens(&format!("{} {}", d.name, d.tags.join(" ")))
                .into_iter()
                .filter(|t| zerith_skills::search::PLATFORM.contains(&t.as_str()))
                .collect(),
            v => v.iter().map(|s| s.to_string()).collect(),
        };
        for w in words {
            if !out.contains(&w) {
                out.push(w);
            }
        }
    }
    out
}

/// The skills that best fit this request, for one line in the turn reminder
/// (the full list is in the cached prompt). BM25 with platform words weighed
/// up, the vendor of a named inventory device added, and the same floor as
/// the ranked list.
/// Skills about how a screen looks: none of them helps a backend task.
const DESIGN_SKILLS: &[&str] = &[
    "impeccable",
    "frontend-design",
    "claude-design",
    "ui-ux-pro-max",
    "native-feel-cross-platform-desktop",
    "apple-design",
    "network-map-ui",
];

pub fn likely_skills(
    lib: &zerith_skills::Library,
    prompt: &str,
    devices: &[zerith_tools::network::DeviceEntry],
) -> Vec<String> {
    let boost = device_terms(prompt, devices);
    let boost: Vec<&str> = boost.iter().map(String::as_str).collect();
    let hits = zerith_skills::search::search_boosted(lib, prompt, &boost, LIKELY_SKILLS);
    let floor = hits.first().map_or(0.0, |h| h.score / 5.0);
    let mut out: Vec<String> = hits
        .into_iter()
        .filter(|h| h.score >= floor)
        .map(|h| h.name)
        .collect();
    // Analysing or changing a device: reading its whole configuration first
    // comes before any vendor or protocol recipe (the cause usually sits
    // outside the block that looks obvious). First in the list when the
    // request is about the network and the skill is installed.
    const WHOLE_CONFIG: &str = "config-completa-primeiro";
    let network = (zerith_skills::search::is_network_request(prompt) && !builds_software(prompt))
        || !boost.is_empty();
    if network
        && !out.iter().any(|n| n == WHOLE_CONFIG)
        && lib
            .catalog()
            .is_ok_and(|c| c.iter().any(|(n, _)| n == WHOLE_CONFIG))
    {
        out.insert(0, WHOLE_CONFIG.to_string());
        out.truncate(LIKELY_SKILLS);
    }
    // A backend task inside a UI project ("fix db.rs and commands.rs in
    // src-tauri"): no design skill, neither boosted nor ranked in by the
    // word "desktop".
    if zerith_skills::search::is_backend_only(prompt) {
        out.retain(|n| !DESIGN_SKILLS.contains(&n.as_str()));
        return out;
    }
    // Building a screen: a visual direction before the code. Word ranking
    // never brought one ("site" matched a downloader), and the page came out
    // as the generic template. The first design skill installed leads:
    // impeccable (playbooks and a detector), then the lighter ones.
    const DESIGN: [&str; 3] = ["impeccable", "frontend-design", "claude-design"];
    let installed = || lib.catalog().unwrap_or_default();
    if zerith_skills::search::is_ui_request(prompt) {
        let installed = installed();
        if let Some(d) = DESIGN
            .iter()
            .find(|d| installed.iter().any(|(n, _)| n == *d))
        {
            out.retain(|n| n != d);
            out.insert(0, d.to_string());
            out.truncate(LIKELY_SKILLS);
        }
    }
    // Building or reviewing a desktop app's interface: the desktop design
    // skills lead, in this order, ahead of the agent-desktop ones that the
    // word "desktop" in their name ranked first (those operate a finished
    // GUI, they do not design one). Only the installed ones.
    const DESKTOP_DESIGN: [&str; 3] = [
        "ui-ux-pro-max",
        "native-feel-cross-platform-desktop",
        "apple-design",
    ];
    if zerith_skills::search::is_desktop_ui_request(prompt) {
        let installed = installed();
        let lead: Vec<String> = DESKTOP_DESIGN
            .iter()
            .filter(|d| installed.iter().any(|(n, _)| n == *d))
            .map(|d| d.to_string())
            .collect();
        out.retain(|n| !lead.contains(n));
        out.splice(0..0, lead);
        out.truncate(LIKELY_SKILLS);
    }
    // A network map's screen: its own rules (status color, contrast,
    // legibility at zoom) lead the generic design ones.
    const MAP_UI: &str = "network-map-ui";
    if zerith_skills::search::is_network_map_request(prompt)
        && installed().iter().any(|(n, _)| n == MAP_UI)
    {
        out.retain(|n| n != MAP_UI);
        out.insert(0, MAP_UI.to_string());
        out.truncate(LIKELY_SKILLS);
    }
    // A chart in the request: the chart skill right after the lead design
    // skill. The design boosts above filled all five slots, so an app with a
    // latency chart never saw it (3 of 4 runs lost the visual point there).
    const CHART: &str = "chart-design";
    if zerith_skills::search::is_chart_request(prompt)
        && installed().iter().any(|(n, _)| n == CHART)
    {
        out.retain(|n| n != CHART);
        out.insert(out.len().min(1), CHART.to_string());
        out.truncate(LIKELY_SKILLS);
    }
    out
}

/// Header of a device skill body in a tool result; [`device_skills_seen`]
/// reads it back from the history so the body enters once per session.
const DEVICE_SKILL_BODY_TAG: &str = "[corpo da skill do equipamento: ";

/// Skills whose bodies an earlier `net_connect` already appended.
pub fn device_skills_seen(text: &str, seen: &mut std::collections::HashSet<String>) {
    for rest in text.split(DEVICE_SKILL_BODY_TAG).skip(1) {
        if let Some(name) = rest.split(']').next() {
            seen.insert(name.trim().to_string());
        }
    }
}

/// Words that make a skill the vendor's command-line one (`*-routeros-cli`,
/// "Huawei VRP", "Cisco IOS"), not a topic skill that merely names it.
const CLI_WORDS: &[&str] = &[
    "cli", "routeros", "vrp", "ios", "iosxe", "iosxr", "nxos", "junos", "fortios",
];

/// Section titles of reference material: a lookup, not the how-to.
const REFERENCE_SECTIONS: &[&str] = &[
    "reference",
    "references",
    "referencia",
    "referencias",
    "support",
    "apoio",
    "links",
    "anexo",
    "anexos",
    "appendix",
];

/// How much of a device skill's body rides on `net_connect`.
const DEVICE_SKILL_BODY_MAX: usize = 8 * 1024;
/// A section longer than this keeps only its start in the digest.
const DEVICE_SKILL_SECTION_MAX: usize = 2_500;

/// Rank of a vendor skill as the device's main CLI skill: CLI words and
/// vendor words in the name count double, in the description once, and the
/// `networking` category once. Ties go to the search score (the caller
/// sorts stably).
fn cli_rank(h: &zerith_skills::search::Hit, terms: &[&str]) -> usize {
    let name = zerith_skills::search::tokens(&h.name);
    let desc = zerith_skills::search::tokens(&h.description);
    let has = |toks: &[String], set: &[&str]| toks.iter().any(|t| set.contains(&t.as_str()));
    2 * has(&name, CLI_WORDS) as usize
        + has(&desc, CLI_WORDS) as usize
        + 2 * has(&name, terms) as usize
        + h.category.eq_ignore_ascii_case("networking") as usize
}

/// `body` cut to about `max` bytes by section: reference sections go, long
/// sections keep their start, and sections past the budget are named at the
/// end so the model knows to load the rest with `skill`.
fn skill_digest(body: &str, max: usize) -> String {
    let clip = |s: &str, n: usize| {
        let mut cut = s.len().min(n);
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s[..cut].to_string()
    };
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0;
    for (i, _) in body.match_indices("\n## ") {
        parts.push(&body[start..=i]);
        start = i + 1;
    }
    parts.push(&body[start..]);
    let mut out = String::new();
    let mut left_out: Vec<String> = Vec::new();
    for part in parts {
        let title = part
            .strip_prefix("## ")
            .and_then(|p| p.lines().next())
            .unwrap_or("")
            .trim();
        // The first word says what the section is: "Support files" goes,
        // "RouterOS pitfalls (deep dives in references/)" stays.
        let first = zerith_skills::search::tokens(title).into_iter().next();
        if first.is_some_and(|w| REFERENCE_SECTIONS.contains(&w.as_str())) {
            left_out.push(title.to_string());
            continue;
        }
        let text = if part.len() > DEVICE_SKILL_SECTION_MAX {
            format!(
                "{}\n[seção cortada; o resto com `skill`]\n",
                clip(part, DEVICE_SKILL_SECTION_MAX).trim_end()
            )
        } else {
            part.to_string()
        };
        if out.len() + text.len() > max {
            if !title.is_empty() {
                left_out.push(title.to_string());
            }
            continue;
        }
        out.push_str(&text);
    }
    let mut out = out.trim_end().to_string();
    let mut once = std::collections::HashSet::new();
    left_out.retain(|t| once.insert(t.clone()));
    if !left_out.is_empty() {
        out.push_str(&format!(
            "\n[seções fora deste resumo: {}; leia com `skill` se precisar]",
            left_out.join("; ")
        ));
    }
    out
}

/// The vendor in the first line of a `net_connect` result.
pub(crate) fn connected_vendor(tool_output: &str) -> Option<zerith_tools::network::Vendor> {
    let head = tool_output.lines().find(|l| l.contains("vendor="))?;
    let raw = head
        .split("vendor=")
        .nth(1)?
        .split([',', ')', ' '])
        .next()?;
    zerith_tools::network::Vendor::parse(raw)
}

/// What `net_connect` output gains for a device of known vendor (`vendor=…`
/// in its first line): the body of the vendor's main CLI skill (the
/// candidate that names the vendor with the best [`cli_rank`], digest of at
/// most 8 KB) when its text is not in `seen`, the skills the model can read
/// right now ([`crate::compact::History::skills_in_context`]); then the
/// other vendor skills, to load if needed. Measured on 2026-11-25: with only a list of four names here the
/// model loaded none and got RouterOS commands wrong.
pub fn device_skills_note(
    lib: &zerith_skills::Library,
    tool_output: &str,
    seen: &mut std::collections::HashSet<String>,
) -> Option<String> {
    let vendor = connected_vendor(tool_output)?;
    let terms = vendor_terms(vendor);
    if terms.is_empty() {
        return None;
    }
    // "linux" is in the description of game, media and app servers alike:
    // for a Linux box only a skill named for it is the procedure.
    let by_name = vendor == zerith_tools::network::Vendor::Linux;
    let mut hits: Vec<_> = zerith_skills::search::search_boosted(lib, "", terms, 8)
        .into_iter()
        .filter(|h| {
            let hay = if by_name {
                h.name.clone()
            } else {
                format!("{} {}", h.name, h.description)
            };
            zerith_skills::search::tokens(&hay)
                .iter()
                .any(|t| terms.contains(&t.as_str()))
        })
        .collect();
    // Stable: equal ranks keep the search order.
    hits.sort_by_key(|h| std::cmp::Reverse(cli_rank(h, terms)));
    let (main, others) = hits.split_first()?;
    let others: Vec<&str> = others.iter().map(|h| h.name.as_str()).collect();
    let mut out = String::new();
    let body = seen
        .insert(main.name.clone())
        .then(|| lib.skill_body(&main.name))
        .flatten();
    match body {
        Some(body) => out.push_str(&format!(
            "\n\n[skill principal deste equipamento, já carregada: siga antes de mandar comandos]\n{DEVICE_SKILL_BODY_TAG}{}]\n{}",
            main.name,
            skill_digest(&body, DEVICE_SKILL_BODY_MAX)
        )),
        None => out.push_str(&format!(
            "\n\n[skill principal deste equipamento: {} (o texto dela já está nesta conversa)]",
            main.name
        )),
    }
    if !others.is_empty() {
        out.push_str(&format!(
            "\n[outras skills deste equipamento: {} — carregue com `skill` se precisar]",
            others.join(", ")
        ));
    }
    Some(out)
}

/// `text` cut to at most `max` chars at a word boundary, with `…` when cut.
fn clip_words(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max.saturating_sub(1)).collect();
    let cut = match head.rfind(' ') {
        Some(i) if i > max / 2 => &head[..i],
        _ => head.as_str(),
    };
    format!(
        "{}…",
        cut.trim_end_matches([' ', ',', ';', ':', '.', '(', '-'])
    )
}

fn skill_lines(picked: &[(String, String)], clip: bool) -> Vec<String> {
    picked
        .iter()
        .map(|(name, d)| {
            if clip && d.chars().count() > SKILL_DESC_CHARS {
                let cut: String = d.chars().take(SKILL_DESC_CHARS - 1).collect();
                format!("\n- {name}: {}…", cut.trim_end())
            } else {
                format!("\n- {name}: {d}")
            }
        })
        .collect()
}

/// `name` appears in `prompt` as a whole word (`ads` is not in `downloads`).
fn names_skill(prompt: &str, name: &str) -> bool {
    let p = prompt.to_lowercase();
    let n = name.to_lowercase();
    let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '-' || c == '_'));
    !n.is_empty()
        && p.match_indices(&n)
            .any(|(i, _)| edge(p[..i].chars().next_back()) && edge(p[i + n.len()..].chars().next()))
}

#[cfg(test)]
mod skills_tests {
    use super::*;

    /// With a model chosen, the prompt says the model can generate it; with
    /// none, nothing is said (the tool does not exist then).
    #[test]
    fn the_prompt_tells_the_model_which_media_it_can_generate() {
        let mut st = zerith_core::Settings::default();
        let ctx = |st: &zerith_core::Settings| {
            build_prompt_context(
                "t",
                TurnContext {
                    settings: Some(st),
                    no_project_instructions: true,
                    ..TurnContext::default()
                },
                false,
                "s",
                "gere a imagem de um gato",
            )
            .static_system
        };
        assert!(!ctx(&st).contains("# Mídia"));
        st.media.image.model = "recraft/recraft-v4".into();
        let s = ctx(&st);
        assert!(
            s.contains("# Mídia") && s.contains("`generate_image` (recraft/recraft-v4)"),
            "{s}"
        );
        assert!(!s.contains("generate_video"));
        st.media.video.model = "veo-3".into();
        let s = ctx(&st);
        assert!(s.contains("`generate_video` (veo-3)"));
        // The chat model, not the settings, picks duration and the rest.
        assert!(
            s.contains("duration=8") && s.contains("você quem escolhe"),
            "{s}"
        );
    }

    fn scratch() -> std::path::PathBuf {
        let p =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// The shipped skills plus the zerith-dev chart skill: an app with a
    /// chart gets chart-design among the five likely skills (the desktop
    /// design boosts used to take every slot), and a backend task in the
    /// same project gets no design skill at all.
    #[test]
    fn a_chart_gets_the_chart_skill_and_a_backend_task_no_design_skill() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = zerith_skills::Library::open(tmp.path().join("skills")).unwrap();
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let (added, failed) = lib.seed_disabled(&root.join("bundled-skills")).unwrap();
        assert!(failed.is_empty(), "{failed:?}");
        for n in &added {
            lib.set_status(n, zerith_skills::Status::Enabled).unwrap();
        }
        for n in ["chart-design", "gui-engineering"] {
            lib.install(&root.join("plugins/zerith-dev/skills").join(n), "t")
                .unwrap();
            lib.set_status(n, zerith_skills::Status::Enabled).unwrap();
        }
        let app = "Crie do zero um aplicativo desktop com Tauri 2 (backend Rust) e frontend \
            React + TypeScript. Interface em português, tema escuro. Painel com indicadores e \
            gráfico de latência do dispositivo selecionado em SVG próprio.";
        let got = likely_skills(&lib, app, &[]);
        assert!(got.iter().any(|n| n == "chart-design"), "{got:?}");
        assert!(got.len() <= LIKELY_SKILLS);
        let backend = "Edite SOMENTE `src-tauri/src/`: em `db.rs` ordene por id, em \
            `commands.rs` rode o Argon2 em spawn_blocking, em `monitor.rs` pule o dispositivo \
            excluído. Outro agente edita o frontend do app Tauri. Rode cargo test.";
        let got = likely_skills(&lib, backend, &[]);
        assert!(
            !got.iter().any(|n| DESIGN_SKILLS.contains(&n.as_str())),
            "{got:?}"
        );
    }

    /// Every skill the repository's plugins ship, and the shipped
    /// third-party ones, installed and enabled: a library as the app has it.
    fn shipped_library(tmp: &std::path::Path) -> zerith_skills::Library {
        let lib = zerith_skills::Library::open(tmp.join("skills")).unwrap();
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let (added, failed) = lib.seed_disabled(&root.join("bundled-skills")).unwrap();
        assert!(failed.is_empty(), "{failed:?}");
        for n in &added {
            lib.set_status(n, zerith_skills::Status::Enabled).unwrap();
        }
        for plugin in std::fs::read_dir(root.join("plugins")).unwrap().flatten() {
            let Ok(skills) = std::fs::read_dir(plugin.path().join("skills")) else {
                continue;
            };
            for dir in skills
                .flatten()
                .filter(|d| d.path().join("SKILL.md").is_file())
            {
                // A plugin may ship a skill also in `bundled-skills`
                // (systematic-debugging): one copy is enough here.
                match lib.install(&dir.path(), "t") {
                    Ok(row) => lib
                        .set_status(&row.name, zerith_skills::Status::Enabled)
                        .unwrap(),
                    Err(e) if e.to_string().contains("already installed") => {}
                    Err(e) => panic!("{}: {e}", dir.path().display()),
                }
            }
        }
        lib
    }

    /// Requests like a monitoring project's find the skills written for them, not the
    /// Postgres ones a Go server on SQLite got four times, nor a UPS skill
    /// for "golang go server sqlite monitoring icmp snmp".
    #[test]
    fn the_dude_go_requests_find_their_skills() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = shipped_library(tmp.path());
        for (prompt, want) in [
            (
                "o rollup do servidor Go dá database is locked no SQLite em produção",
                "sqlite-server",
            ),
            (
                "a taxa da interface pelo SNMP (ifHCInOctets) dá 0 bps e o ping do coletor marca queda",
                "noc-snmp-icmp-collector",
            ),
            (
                "servidor em Go com goroutines por coletor e parada limpa no SIGTERM",
                "go-backend-service",
            ),
            (
                "o gráfico ECharts fica em branco ao trocar o período de 6h para 24h",
                "chart-design",
            ),
        ] {
            let got = likely_skills(&lib, prompt, &[]);
            assert!(got.iter().any(|n| n == want), "{prompt}: {got:?}");
        }
    }

    /// The `linux-server-admin` the infra plugin ships is what `net_connect`
    /// to a Linux server attaches: whole (it is written to fit the digest),
    /// with its OpenRC table, its production rule and the pointer to
    /// `mudanca-segura`.
    #[test]
    fn the_shipped_linux_skill_rides_whole_on_a_linux_connect() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = shipped_library(tmp.path());
        let out = "term-3 conectado via ssh a globenet/orion (10.52.40.200, vendor=linux, role=server)\norion:~$";
        let note = device_skills_note(&lib, out, &mut std::collections::HashSet::new()).unwrap();
        assert!(
            note.contains("[corpo da skill do equipamento: linux-server-admin]"),
            "{note}"
        );
        assert!(note.contains("rc-service <s> status"), "{note}");
        assert!(note.contains("tag `producao`"), "{note}");
        assert!(note.contains("`mudanca-segura`"), "{note}");
        assert!(note.contains("## Não faça"), "the whole body: {note}");
    }

    /// The shipped `bundled-skills`, all enabled: the skills offered for a
    /// desktop or app UI request are the UI ones, and a network or plain
    /// code request does not get them.
    #[test]
    fn ui_requests_offer_the_bundled_ui_skills() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = zerith_skills::Library::open(tmp.path().join("skills")).unwrap();
        let bundle =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bundled-skills");
        let (added, failed) = lib.seed_disabled(&bundle).unwrap();
        assert!(failed.is_empty(), "{failed:?}");
        for n in &added {
            lib.set_status(n, zerith_skills::Status::Enabled).unwrap();
        }
        const UI_SKILLS: [&str; 4] = [
            "ui-ux-pro-max",
            "native-feel-cross-platform-desktop",
            "apple-design",
            "frontend-design",
        ];
        let pick = |p: &str| likely_skills(&lib, p, &[]);
        let map =
            pick("o design do mapa de rede ficou ruim: icones pequenos e cores que somem no fundo");
        assert_eq!(
            map.first().map(String::as_str),
            Some("network-map-ui"),
            "{map:?}"
        );
        let ui_cases = [
            (
                "crie uma interface desktop em PySide6 para monitorar OLTs",
                "ui-ux-pro-max",
            ),
            (
                "make a Tauri app that feels native on Windows and macOS",
                "native-feel-cross-platform-desktop",
            ),
            (
                "faça a tela de configurações do app em egui com tema escuro",
                "ui-ux-pro-max",
            ),
            (
                "review my desktop app menu bar, windows and keyboard shortcuts",
                "apple-design",
            ),
            (
                "melhore o visual da GUI do meu programa em Python Tkinter",
                "ui-ux-pro-max",
            ),
            (
                "crie um app desktop em Go com Wails e uma interface bonita",
                "ui-ux-pro-max",
            ),
        ];
        let mut report = Vec::new();
        let mut bad = Vec::new();
        for (prompt, want) in ui_cases {
            let got = pick(prompt);
            report.push(format!("{prompt}\n  -> {got:?}"));
            if !got.iter().any(|n| n == want) {
                bad.push(format!("{prompt}: expected {want} in {got:?}"));
            }
        }
        for prompt in [
            "verifique os vizinhos BGP do roteador MikroTik da globenet",
            "corrija o erro de compilação no parser em Rust",
        ] {
            let got = pick(prompt);
            report.push(format!("{prompt}\n  -> {got:?}"));
            if got.iter().any(|n| UI_SKILLS.contains(&n.as_str())) {
                bad.push(format!("{prompt}: UI skill offered in {got:?}"));
            }
        }
        eprintln!("{}", report.join("\n"));
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// Settings text and `.zerith/PINNED.md` join under the header; nothing
    /// set, no note; past 8 KB the text is cut and says so.
    #[test]
    fn pinned_instructions_join_settings_and_file_and_stop_at_8kb() {
        let dir = tempfile::Builder::new().tempdir_in(scratch()).unwrap();
        let ws = dir.path();
        let mut st = zerith_core::Settings::default();
        assert_eq!(pinned_note(Some(&st), ws), None);
        st.context.pinned_instructions = Some(" nunca salvar config em produção ".into());
        assert_eq!(
            pinned_note(Some(&st), ws).as_deref(),
            Some("[instruções fixas do usuário]\nnunca salvar config em produção")
        );
        std::fs::create_dir_all(ws.join(".zerith")).unwrap();
        std::fs::write(ws.join(".zerith/PINNED.md"), "use a VRF mgmt\n").unwrap();
        assert_eq!(
            pinned_note(Some(&st), ws).as_deref(),
            Some(
                "[instruções fixas do usuário]\nnunca salvar config em produção\n\nuse a VRF mgmt"
            )
        );
        std::fs::write(ws.join(".zerith/PINNED.md"), "é".repeat(10_000)).unwrap();
        let n = pinned_note(None, ws).unwrap();
        assert!(n.ends_with("[cortado: as instruções fixas passam de 8 KB]"));
        assert!(n.len() < PINNED_MAX + 200);
    }

    fn skill(dir: &std::path::Path, name: &str, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: d-{name}\nlicense: MIT\n---\n\n{body}\n"),
        )
        .unwrap();
    }

    #[test]
    fn only_names_and_descriptions_are_listed_by_default() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        skill(&src, "demo", "CORPO-SECRETO");
        let lib = zerith_skills::Library::open(tmp.path().join("skills")).unwrap();
        lib.install(&src, "t").unwrap();
        let block = skills_block(&lib, "nada a ver", 2000);
        assert!(block.contains("demo: d-demo"));
        assert!(!block.contains("CORPO-SECRETO"));
    }

    #[test]
    fn naming_the_skill_inlines_its_body() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        skill(&src, "demo", "CORPO-SECRETO");
        let lib = zerith_skills::Library::open(tmp.path().join("skills")).unwrap();
        lib.install(&src, "t").unwrap();
        let block = skills_block(&lib, "use a skill demo agora", 2000);
        assert!(block.contains("CORPO-SECRETO"));
    }

    #[test]
    fn disabled_skills_do_not_reach_the_prompt() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        skill(&src, "demo", "x");
        let lib = zerith_skills::Library::open(tmp.path().join("skills")).unwrap();
        lib.install(&src, "t").unwrap();
        lib.set_status("demo", zerith_skills::Status::Disabled)
            .unwrap();
        assert!(skills_block(&lib, "demo", 2000).is_empty());
    }

    /// 40 filler skills plus the ones a request should find: past the budget.
    fn big_library(tmp: &std::path::Path) -> zerith_skills::Library {
        let lib = zerith_skills::Library::open(tmp.join("skills")).unwrap();
        let add = |name: String, desc: &str| {
            let src = tmp.join("src").join(&name);
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(
                src.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: \"{desc}\"\n---\n\nCORPO-{name}\n"),
            )
            .unwrap();
            lib.install(&src, "t").unwrap();
        };
        for i in 0..40 {
            add(
                format!("filler-{i:02}"),
                "Use when doing a generic marketing chore that has nothing to do with anything else here, written long on purpose so the list overflows.",
            );
        }
        add(
            "mikrotik-routeros-cli".into(),
            "Use when accessing a MikroTik RouterOS device via SSH.",
        );
        add(
            "video-subtitles".into(),
            "Use when generating subtitles for video files.",
        );
        lib
    }

    #[test]
    fn a_small_library_is_listed_whole() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        skill(&src, "demo", "x");
        let lib = zerith_skills::Library::open(tmp.path().join("skills")).unwrap();
        lib.install(&src, "t").unwrap();
        let idx = skills_index(&lib, "qualquer coisa", SKILLS_BUDGET_CHARS);
        assert!(idx.contains("- demo: d-demo"), "{idx}");
        assert!(!idx.contains("skill_search"));
        // Networks: the skill MUST be loaded before the first command (a soft
        // wording got no call in a whole MikroTik turn). Method skills are
        // optional ("when in doubt, load" made every turn load them).
        assert!(idx.contains("Rede e infraestrutura"), "{idx}");
        assert!(idx.contains("DEVE carregá-la"), "{idx}");
        assert!(idx.contains("antes do primeiro comando"), "{idx}");
        assert!(idx.contains("são opcionais"), "{idx}");
        assert!(!idx.contains("Na dúvida, carregue"), "{idx}");
    }

    #[test]
    fn a_big_library_lists_what_the_request_needs_within_budget() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = big_library(tmp.path());
        let idx = skills_index(
            &lib,
            "Como entro numa MikroTik por SSH e listo as interfaces?",
            SKILLS_BUDGET_CHARS,
        );
        assert!(idx.len() <= SKILLS_BUDGET_CHARS, "{}", idx.len());
        let first = idx.lines().find(|l| l.starts_with("- ")).unwrap();
        assert!(first.starts_with("- mikrotik-routeros-cli:"), "{idx}");
        assert!(!idx.contains("video-subtitles"));
        assert!(idx.ends_with(
            "Há 42 skills instaladas; use skill_search para achar outras (palavras-chave em inglês e português)."
        ));
        // A prompt that matches nothing still says how to find them.
        let none = skills_index(&lib, "oi", SKILLS_BUDGET_CHARS);
        assert!(
            none.contains("Há 42 skills") && !none.contains("- filler"),
            "{none}"
        );
        // Tiny budgets are honoured too.
        assert!(skills_index(&lib, "mikrotik ssh", 600).len() <= 600);
    }

    #[test]
    fn a_big_library_without_the_tool_ranks_and_inlines_the_named_skill() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = big_library(tmp.path());
        let block = skills_block(&lib, "legenda de vídeo com video-subtitles", 3000);
        assert!(block.contains("- video-subtitles:"), "{block}");
        assert!(block.contains("CORPO-video-subtitles"), "{block}");
        assert!(!block.contains("filler-00"));
        assert!(block.contains("Há 42 skills instaladas"));
    }

    #[test]
    fn preloaded_skill_names_are_read_from_the_reminder() {
        let r = format!(
            "<system-reminder>
# Memória
- x

{PRELOADED_SKILLS_HEADER}

## mudanca-segura
corpo
## olt-gpon
corpo
</system-reminder>"
        );
        assert_eq!(preloaded_skill_names(&r), ["mudanca-segura", "olt-gpon"]);
        assert!(preloaded_skill_names(
            "<system-reminder>
## nada
</system-reminder>"
        )
        .is_empty());
    }

    #[test]
    fn a_relevant_skill_is_shortlisted_not_inlined_until_named() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = big_library(tmp.path());
        let ctx = TurnContext {
            skills: Some(&lib),
            no_project_instructions: true,
            ..TurnContext::default()
        };
        let built = build_prompt_context(
            "NetOps",
            ctx,
            true,
            "s1",
            "Como entro numa MikroTik RouterOS por SSH?",
        );
        assert!(
            built.static_system.contains("- mikrotik-routeros-cli:"),
            "{}",
            built.static_system
        );
        let rem = built.dynamic_reminder.unwrap_or_default();
        assert!(
            !rem.contains("CORPO-mikrotik-routeros-cli"),
            "o modelo carrega com `skill`; palavra-chave não injeta o corpo: {rem}"
        );
        let named = build_prompt_context(
            "NetOps",
            TurnContext {
                skills: Some(&lib),
                no_project_instructions: true,
                ..TurnContext::default()
            },
            true,
            "s1",
            "use a skill mikrotik-routeros-cli para entrar por SSH",
        );
        let rem = named.dynamic_reminder.unwrap();
        assert!(rem.contains("CORPO-mikrotik-routeros-cli"), "{rem}");
        assert!(
            !named.static_system.contains("CORPO-mikrotik-routeros-cli"),
            "o static_system deve permanecer invariável para preservar o prompt cache"
        );
    }

    #[test]
    fn only_a_named_skill_is_preloaded() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        let lib = zerith_skills::Library::open(tmp.path().join("skills")).unwrap();
        for (name, desc) in [
            (
                "security-audit",
                "Security review of codebases. Use for tests of APIs and vulnerability research.",
            ),
            (
                "mikrotik-routeros-cli",
                "Use when accessing a MikroTik RouterOS device via SSH.",
            ),
        ] {
            let d = src.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("SKILL.md"),
                format!(
                    "---
name: {name}
description: \"{desc}\"
---

CORPO-{name}
"
                ),
            )
            .unwrap();
            lib.install(&d, "t").unwrap();
        }
        let catalog: Vec<(String, String)> = lib
            .enabled()
            .unwrap()
            .into_iter()
            .map(|s| (s.name, s.description))
            .collect();
        let fix = auto_inline_skills(
            &lib,
            &catalog,
            "Os testes estão falhando, corrija o código",
            &[],
            3600,
        );
        assert!(!fix.contains("CORPO-security-audit"), "{fix}");
        let ssh = auto_inline_skills(
            &lib,
            &catalog,
            "Como entro numa MikroTik RouterOS por SSH?",
            &[],
            3600,
        );
        assert!(ssh.is_empty(), "só pelo nome: {ssh}");
        let named = auto_inline_skills(
            &lib,
            &catalog,
            "use a skill security-audit nos testes",
            &[],
            3600,
        );
        assert!(named.contains("CORPO-security-audit"), "{named}");
        assert!(!named.contains("CORTADA AQUI"), "{named}");
        // A long body says it was cut and names the sections that are missing.
        let long = src.join("long-skill");
        std::fs::create_dir_all(&long).unwrap();
        std::fs::write(
            long.join("SKILL.md"),
            format!(
                "---\nname: long-skill\ndescription: \"Long.\"\n---\n\n## Início\n{}\n## Verificação final\nção\n",
                "é ".repeat(3000)
            ),
        )
        .unwrap();
        lib.install(&long, "t").unwrap();
        let cut = auto_inline_skills(
            &lib,
            &[("long-skill".into(), "Long.".into())],
            "use a skill long-skill",
            &[],
            3600,
        );
        assert!(cut.contains("CORTADA AQUI"), "{cut}");
        assert!(cut.contains("Faltam: Verificação final."), "{cut}");
        assert_eq!(preloaded_skill_names(&cut), ["long-skill"]);
        // Pinned by the agent (`skills:`): loaded whatever the prompt says;
        // a pinned name not installed is skipped.
        let pinned = auto_inline_skills(
            &lib,
            &catalog,
            "Os testes estão falhando",
            &["security-audit".into(), "nao-existe".into()],
            3600,
        );
        assert!(pinned.contains("CORPO-security-audit"), "{pinned}");
        assert_eq!(preloaded_skill_names(&pinned), ["security-audit"]);
    }

    #[test]
    fn ai_created_skill_is_auto_preloaded_on_strong_match_only() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        let lib = zerith_skills::Library::open(tmp.path().join("skills")).unwrap();
        let d = src.join("sqlite-migration-unique-index");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("SKILL.md"),
            "---\nname: sqlite-migration-unique-index\ndescription: \"Use when fixing SQLite partial unique index migrations in Rust.\"\n---\n\nCORPO-AI-SQLITE\n",
        )
        .unwrap();
        lib.install(&d, "ai-created:test-session").unwrap();
        let catalog: Vec<(String, String)> = lib
            .enabled()
            .unwrap()
            .into_iter()
            .map(|s| (s.name, s.description))
            .collect();
        let hit = auto_inline_skills(
            &lib,
            &catalog,
            "Preciso corrigir a migration de partial unique index no SQLite",
            &[],
            3600,
        );
        assert!(hit.contains("CORPO-AI-SQLITE"), "{hit}");
        let miss = auto_inline_skills(&lib, &catalog, "mude a cor do botão", &[], 3600);
        assert!(miss.is_empty(), "{miss}");
    }

    /// Every skill, grouped and sorted, cut at a word, same text every turn.
    #[test]
    fn the_full_catalog_lists_every_skill_in_a_stable_order() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = big_library(tmp.path());
        let a = build_prompt_context(
            "t",
            TurnContext {
                skills: Some(&lib),
                no_project_instructions: true,
                ..TurnContext::default()
            },
            true,
            "s",
            "legenda de vídeo",
        );
        let b = build_prompt_context(
            "t",
            TurnContext {
                skills: Some(&lib),
                no_project_instructions: true,
                ..TurnContext::default()
            },
            true,
            "s",
            "mikrotik",
        );
        assert_eq!(a.static_system, b.static_system, "o prefixo não muda");
        let cat = full_catalog(&lib);
        assert_eq!(cat.matches("\n- ").count(), 42, "{cat}");
        assert!(cat.starts_with("\n## geral\n- filler-00: "), "{cat}");
        assert!(cat.contains("- video-subtitles: Use when generating subtitles for video files."));
        let filler = cat.lines().nth(2).unwrap();
        assert!(filler.ends_with('…') && filler.len() < 150, "{filler}");
        assert_eq!(clip_words("abc def ghi", 9), "abc def…");
        assert_eq!(clip_words("abc", 9), "abc");
    }

    /// Sizes with a real library: `ZERITH_SKILLS_ROOT=%APPDATA%\Zerith
    /// cargo test -p zerith-runtime real_catalog -- --nocapture`. Read only.
    #[test]
    fn real_catalog_size_when_pointed_at_one() {
        let Some(root) = std::env::var_os("ZERITH_SKILLS_ROOT").map(std::path::PathBuf::from)
        else {
            return;
        };
        let lib = zerith_skills::Library::open(root.join("skills"))
            .unwrap()
            .with_plugins(&root.join("plugins"));
        let cat = full_catalog(&lib);
        println!(
            "{cat}\n\n{} skills, {} chars, ~{} tokens",
            cat.matches("\n- ").count(),
            cat.len() + SKILLS_HEADER.len(),
            (cat.len() + SKILLS_HEADER.len()) / 4
        );
        let devices = zerith_tools::network::load_inventory(&root, Some(&root)).unwrap();
        println!(
            "destaques: {:?}",
            likely_skills(&lib, SYSLOG_DUDE_PROMPT, &devices)
        );
        for p in [
            "crie uma interface desktop em PySide6 para monitorar OLTs",
            "melhore o visual da GUI do meu programa em Python Tkinter",
            "make a Tauri app that feels native on Windows and macOS",
        ] {
            println!("{p}\n  -> {:?}", likely_skills(&lib, p, &devices));
        }
        let mut seen = std::collections::HashSet::new();
        println!(
            "net_connect: {:?}",
            device_skills_note(&lib, "t (h, vendor=mikrotik_router_os, role=x)", &mut seen).map(
                |n| {
                    let l: Vec<_> = n.lines().collect();
                    format!(
                        "{} bytes | {} | {}",
                        n.len(),
                        l[3],
                        l[l.len() - 2..].join(" | ")
                    )
                }
            )
        );
    }

    /// A named device brings its vendor; a client narrows same-named ones;
    /// a generic device brings the platform words of its name.
    #[test]
    fn a_named_inventory_device_brings_its_vendor_terms() {
        use zerith_tools::network::{DeviceEntry, Vendor};
        let dev = |name: &str, client: &str, vendor| DeviceEntry {
            name: name.into(),
            client: Some(client.into()),
            host: "10.0.0.1".into(),
            vendor,
            ..DeviceEntry::default()
        };
        let inv = [
            dev("concentrador", "globenet", Vendor::MikrotikRouterOs),
            dev("concentrador", "outro", Vendor::HuaweiVrp),
            dev("olt-parks", "globenet", Vendor::Generic),
        ];
        assert_eq!(
            device_terms("nat no concentrador da Globenet", &inv),
            ["mikrotik", "routeros"]
        );
        assert_eq!(
            device_terms("nat no concentrador", &inv),
            ["mikrotik", "routeros", "huawei", "vrp"]
        );
        assert_eq!(device_terms("onu na olt-parks", &inv), ["olt", "parks"]);
        assert!(device_terms("bolo de cenoura", &inv).is_empty());
    }

    /// A Linux server brings the skill named for Linux, not a game or media
    /// server skill whose description mentions Linux; with no such skill,
    /// nothing.
    #[test]
    fn net_connect_to_a_linux_server_brings_the_linux_skill() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = zerith_skills::Library::open(tmp.path().join("skills")).unwrap();
        let add = |name: &str, desc: &str| {
            let src = tmp.path().join("src").join(name);
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(
                src.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: \"{desc}\"\n---\n\nCORPO-{name}\n"),
            )
            .unwrap();
            lib.install(&src, "t").unwrap();
        };
        add(
            "minecraft-server-admin",
            "Run a Minecraft server on Linux with systemd and backups.",
        );
        let out = "term-3 conectado via ssh a globenet/orion (10.52.40.200, vendor=linux, role=server)\norion:~$";
        let mut seen = std::collections::HashSet::new();
        assert!(device_skills_note(&lib, out, &mut seen).is_none());

        add(
            "linux-server-admin",
            "Operar servidor Linux por SSH: serviços systemd e OpenRC, logs, deploy com volta.",
        );
        let note = device_skills_note(&lib, out, &mut seen).unwrap();
        assert!(note.contains("CORPO-linux-server-admin"), "{note}");
        assert!(!note.contains("minecraft"), "{note}");
    }

    /// `net_connect` to a MikroTik brings the MikroTik skill's body once per
    /// session; a generic device adds nothing.
    #[test]
    fn net_connect_output_names_the_device_vendor_skills() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = big_library(tmp.path());
        let out = "term-1 conectado via ssh a globenet/concentrador (10.50.40.1, vendor=mikrotik_router_os, role=border)\n[admin@MK] >";
        let mut seen = std::collections::HashSet::new();
        let note = device_skills_note(&lib, out, &mut seen).unwrap();
        assert!(note.contains("CORPO-mikrotik-routeros-cli"), "{note}");
        assert!(!note.contains("outras skills"), "{note}");
        // The history now carries the body: the next connect only names it.
        let mut again = std::collections::HashSet::new();
        device_skills_seen(&note, &mut again);
        let second = device_skills_note(&lib, out, &mut again).unwrap();
        assert!(!second.contains("CORPO-"), "{second}");
        assert!(
            second.contains("mikrotik-routeros-cli (o texto dela já está nesta conversa)"),
            "{second}"
        );
        assert!(device_skills_note(
            &lib,
            "term-2 conectado (h, vendor=generic, role=lab)",
            &mut seen
        )
        .is_none());
        assert!(
            device_skills_note(&lib, "term-3 (h, vendor=huawei_vrp, role=lab)", &mut seen)
                .is_none()
        );
    }

    /// The request that missed `mikrotik-routeros-cli` with the top-12 list.
    const SYSLOG_DUDE_PROMPT: &str = "liberar o envio de syslog do The Dude da Globenet para a \
        VPS: ajuste o firewall da VPS e /ip firewall filter e nat da Edgelink (concentrador MK \
        Edgelink, MikroTik) para a porta UDP 5514";

    /// The 12 skills the old top-12 listed for [`SYSLOG_DUDE_PROMPT`] plus the
    /// three it left out, names, categories and descriptions as in the user's
    /// library (2026-11-25).
    const SYSLOG_DUDE_LIBRARY: &[(&str, &str, &str)] = &[
        ("mikrotik-routeros-cli", "networking", "Use when accessing a MikroTik RouterOS device via SSH."),
        ("mikrotik-ssh-mkcli", "networking", "Consultar/validar MikroTik via SSH com a tool Go mkcli."),
        ("network-device-automation", "networking", "Automate read-only SSH/telnet to ISP gear; plan CGNAT."),
        ("remote-access-behind-cgnat", "networking", "Use when exposing a service behind CGNAT (no public IP)."),
        ("netflow-syslog-telemetry", "devops", "Análise de tráfego NetFlow v9, IPFIX, sFlow (Akvorado, Elastiflow, nfdump), detecção de ataques DDoS volumétricos, mitigação BGP FlowSpec/RTBH e consultas PromQL/LogQL."),
        ("linux-vps-remote-admin", "devops", "Use when configuring a remote Linux VPS via SSH/su/ufw."),
        ("netdesk-rdp-and-tasks", "devops", "Use when changing, deploying or testing the NetDesk panel."),
        ("noc-ai-filter", "devops", "Use when touching the NOC's AI false-positive filter."),
        ("windows-pc-troubleshooting", "devops", "Windows PC: console flashes, low FPS, CPU turbo stuck."),
        ("netdesk-panel-dev", "", "Use when changing, deploying or testing the NetDesk panel."),
        ("network-consulting", "", "Workflows profissionais de consultoria em redes (BGP, OSPF, MPLS, VRF, VLAN, firewall) usando inventário, SSH via cofre e lotes seguros."),
        ("windows-scheduled-task-hidden-console", "", "Use when a console window keeps popping up on Windows and the culprit is a scheduled task running a .cmd/.bat script."),
        ("zerith-harness", "software-development", "Use when working in the Zerith Rust agent harness."),
        ("minecraft-server-hosting", "gaming", "Use when hosting a Minecraft Java server on Linux."),
        ("game-server-hosting", "gaming", "Use when hosting a dedicated game server on Windows."),
        ("mudanca-segura", "zerith-infra", "Use antes de alterar configuração de roteador, switch, OLT, servidor Linux ou Proxmox, em produção, laboratório ou troubleshooting (corrigir defeito também é mudança)."),
    ];

    /// Regression for the 2026-11-25 miss: with the old top-12 list the
    /// MikroTik skill was not in the prompt and the model got RouterOS wrong.
    #[test]
    fn eval_syslog_dude_request_finds_the_mikrotik_skill() {
        use zerith_tools::network::{DeviceEntry, Vendor};
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = zerith_skills::Library::open(tmp.path().join("skills")).unwrap();
        for (name, cat, desc) in SYSLOG_DUDE_LIBRARY {
            let src = tmp.path().join("src").join(name);
            std::fs::create_dir_all(&src).unwrap();
            let cat = if cat.is_empty() {
                String::new()
            } else {
                format!("category: {cat}\n")
            };
            std::fs::write(
                src.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: \"{desc}\"\n{cat}---\n\n# {name}\n"),
            )
            .unwrap();
            lib.install(&src, "t").unwrap();
        }
        let built = build_prompt_context(
            "t",
            TurnContext {
                skills: Some(&lib),
                no_project_instructions: true,
                ..TurnContext::default()
            },
            true,
            "s",
            SYSLOG_DUDE_PROMPT,
        );
        for (name, _, _) in SYSLOG_DUDE_LIBRARY {
            assert!(
                built.static_system.contains(&format!("- {name}: ")),
                "{name}"
            );
        }
        assert!(
            built.static_system.contains("## networking\n"),
            "{}",
            built.static_system
        );
        let rem = built.dynamic_reminder.unwrap_or_default();
        let line = rem
            .lines()
            .find(|l| l.starts_with("Skills mais prováveis para este pedido: "))
            .unwrap_or_else(|| panic!("{rem}"));
        assert!(line.contains("mikrotik-routeros-cli"), "{line}");
        // A network turn: the skill is loaded before acting, not a hint.
        assert!(
            rem.contains("Pedido de rede/infraestrutura: antes do primeiro comando"),
            "{rem}"
        );
        assert!(!rem.contains("se ela de fato corresponder"), "{rem}");
        // The inventory names the device the request calls "concentrador".
        let inv = [DeviceEntry {
            name: "concentrador".into(),
            client: Some("globenet".into()),
            host: "10.50.40.1".into(),
            vendor: Vendor::MikrotikRouterOs,
            ..DeviceEntry::default()
        }];
        for devices in [&inv[..], &[]] {
            let top = likely_skills(&lib, SYSLOG_DUDE_PROMPT, devices);
            // With the device's vendor it leads; without, it is listed.
            let at = top.iter().position(|n| n == "mikrotik-routeros-cli");
            if devices.is_empty() {
                assert!(at.is_some(), "{top:?}");
            } else {
                assert_eq!(at, Some(0), "{top:?}");
            }
            assert!(top.len() <= LIKELY_SKILLS, "{top:?}");
            assert!(
                !top.iter()
                    .any(|n| n.contains("minecraft") || n.contains("game")),
                "{top:?}"
            );
        }
        // net_connect to the MikroTik: with four vendor skills (the
        // 2026-11-25 list), the CLI one is the body, the rest a list.
        for (name, desc) in [
            ("bgp-ospf-mpls-tshoot", "Use quando o usuário pedir diagnóstico de BGP, OSPF, MPLS em roteadores Cisco IOS-XE/XR, Huawei VRP, Juniper Junos ou MikroTik RouterOS."),
            ("mikrotik-bridge-vlan", "Use quando o assunto for VLAN em MikroTik RouterOS 7 com bridge."),
        ] {
            let src = tmp.path().join("src").join(name);
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(
                src.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: \"{desc}\"\n---\n\n# {name}\n"),
            )
            .unwrap();
            lib.install(&src, "t").unwrap();
        }
        let out = "term-1 conectado via ssh a globenet/concentrador (10.50.40.1, vendor=mikrotik_router_os, role=border)";
        let note = device_skills_note(&lib, out, &mut Default::default()).unwrap();
        assert!(
            note.contains(&format!(
                "{DEVICE_SKILL_BODY_TAG}mikrotik-routeros-cli]\n# mikrotik-routeros-cli"
            )),
            "{note}"
        );
        let others = note
            .lines()
            .find(|l| l.starts_with("[outras skills deste equipamento: "))
            .unwrap_or_else(|| panic!("{note}"));
        for n in [
            "mikrotik-ssh-mkcli",
            "mikrotik-bridge-vlan",
            "bgp-ospf-mpls-tshoot",
        ] {
            assert!(others.contains(n), "{others}");
        }
        assert!(!others.contains("mikrotik-routeros-cli"), "{others}");
    }

    /// The digest drops reference sections, keeps the start of a long one,
    /// stays under the budget, and names what it left out.
    #[test]
    fn a_device_skill_digest_cuts_by_section() {
        let long = "x ".repeat(3_000);
        let body = format!(
            "# T\nintro\n## Login\nssh admin@r\n## Pitfalls\n{long}\n## Support files\nreferences/a.md\n## Tail\n{}",
            "y".repeat(7_000)
        );
        let d = skill_digest(&body, 4 * 1024);
        assert!(d.starts_with("# T\nintro\n## Login\nssh admin@r"), "{d}");
        assert!(d.contains("[seção cortada; o resto com `skill`]"), "{d}");
        assert!(!d.contains("references/a.md"), "{d}");
        assert!(
            d.ends_with(
                "[seções fora deste resumo: Support files; Tail; leia com `skill` se precisar]"
            ),
            "{d}"
        );
        assert!(d.len() < 4 * 1024 + 200, "{}", d.len());
    }

    #[test]
    fn a_skill_is_named_only_as_a_whole_word() {
        assert!(names_skill("use a skill ads agora", "ads"));
        assert!(names_skill("rode video-subtitles.", "video-subtitles"));
        assert!(!names_skill("faça downloads", "ads"));
        assert!(!names_skill("my-ads-x", "ads"));
    }
}

#[cfg(test)]
mod gateway_tests {
    use super::*;
    use zerith_core::settings::ProviderEntry;
    use zerith_core::ComboEntry;

    /// An account with no `context_limit` gets its model's window, so a 1M
    /// model is not summarized at 96k as if it were the 128k default.
    #[test]
    fn an_account_without_a_context_limit_gets_its_models_window() {
        let settings = Settings {
            accounts: vec![AccountEntry {
                id: "or".into(),
                provider: "openrouter".into(),
                base_url: Some("http://127.0.0.1:2009/v1".into()),
                enabled: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let fb = ProviderConfig::new(ProviderKind::OpenRouter);
        let window = |m: &str| {
            resolve_gateway(&settings, m, &fb).0.candidates[0]
                .config
                .context_limit
        };
        assert_eq!(window("or:anthropic/claude-sonnet-4-6"), Some(1_000_000));
        assert_eq!(window("or:google/gemini-3.1-pro-preview"), Some(1_048_576));
        assert_eq!(window("or:anthropic/claude-haiku-4.5"), Some(200_000));
        assert_eq!(window("or:some/unknown-model"), None);
    }

    #[test]
    fn custom_fallback_is_preserved_when_accounts_and_provider_entries_are_empty() {
        let settings = Settings::default();
        let mut fb = ProviderConfig::new(ProviderKind::Custom).with_key("k");
        fb.base_url = "http://127.0.0.1:9999/v1".into();

        let (gw, model) = resolve_gateway(&settings, "claude-test", &fb);
        assert_eq!(model, "claude-test");
        assert_eq!(gw.candidates.len(), 1);
        assert_eq!(gw.candidates[0].config.kind, ProviderKind::Custom);
        assert_eq!(gw.candidates[0].config.base_url, "http://127.0.0.1:9999/v1");
    }

    #[test]
    fn accounts_sort_stably_by_priority_and_combos_expand_in_order() {
        let mut settings = Settings {
            accounts: vec![
                AccountEntry {
                    id: "openai-b".into(),
                    provider: "openai".into(),
                    base_url: Some("http://127.0.0.1:2002/v1".into()),
                    priority: 20,
                    enabled: true,
                    ..Default::default()
                },
                AccountEntry {
                    id: "openai-a".into(),
                    provider: "openai".into(),
                    base_url: Some("http://127.0.0.1:2001/v1".into()),
                    priority: 10,
                    enabled: true,
                    ..Default::default()
                },
                AccountEntry {
                    id: "openai-disabled".into(),
                    provider: "openai".into(),
                    base_url: Some("http://127.0.0.1:2003/v1".into()),
                    priority: 1,
                    enabled: false,
                    ..Default::default()
                },
                AccountEntry {
                    id: "ds-1".into(),
                    provider: "deepseek".into(),
                    base_url: Some("http://127.0.0.1:3001/v1".into()),
                    priority: 5,
                    enabled: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        settings.routing.combos.push(ComboEntry {
            name: "fast".into(),
            models: vec![
                "openai-b:gpt-4o-mini".into(),
                "deepseek/deepseek-chat".into(),
            ],
            subagent_model: None,
            ..Default::default()
        });

        let fb = ProviderConfig::new(ProviderKind::OpenAi).with_key("fb-key");

        // Bare openai model picks enabled openai accounts ordered by priority.
        let (gw, model) = resolve_gateway(&settings, "gpt-4o", &fb);
        assert_eq!(model, "gpt-4o");
        let ids: Vec<&str> = gw
            .candidates
            .iter()
            .map(|c| c.account_id.as_str())
            .collect();
        assert_eq!(ids, ["openai-a", "openai-b"]);
        assert_eq!(gw.candidates[0].config.api_key.as_deref(), Some("fb-key"));

        // Combo expands each target in declared order.
        let (gw, model) = resolve_gateway(&settings, "fast", &fb);
        assert_eq!(model, "gpt-4o-mini");
        assert_eq!(gw.candidates.len(), 2);
        assert_eq!(gw.candidates[0].account_id, "openai-b");
        assert_eq!(gw.candidates[0].model, "gpt-4o-mini");
        assert_eq!(gw.candidates[1].account_id, "ds-1");
        assert_eq!(gw.candidates[1].model, "deepseek-chat");

        // Explicitly targeting a disabled account leaves candidates empty.
        let (gw, _) = resolve_gateway(&settings, "openai-disabled:gpt-4o", &fb);
        assert!(gw.candidates.is_empty());
    }

    /// Two Claude subscriptions: `claude:model` (what the model picker saves)
    /// must fall over to `claude-2` when the first one is rate limited. A
    /// different provider is never pulled in by a pin.
    #[test]
    fn a_pinned_account_falls_over_to_its_twin_subscription() {
        let sub = |id: &str, priority| AccountEntry {
            id: id.into(),
            provider: "anthropic".into(),
            auth: zerith_core::settings::AuthMode::Oauth,
            oauth_tool: Some("claude-code".into()),
            priority,
            enabled: true,
            ..Default::default()
        };
        let or = AccountEntry {
            id: "openrouter".into(),
            provider: "openrouter".into(),
            enabled: true,
            ..Default::default()
        };
        let mut off = sub("claude-off", 0);
        off.enabled = false;
        let settings = Settings {
            accounts: vec![
                sub("claude", 0),
                or,
                sub("claude-3", 5),
                off,
                sub("claude-2", 1),
            ],
            ..Default::default()
        };
        let fb = ProviderConfig::new(ProviderKind::Anthropic);
        let ids = |m: &str| -> Vec<String> {
            resolve_gateway(&settings, m, &fb)
                .0
                .candidates
                .into_iter()
                .map(|c| c.account_id)
                .collect()
        };
        assert_eq!(
            ids("claude:claude-sonnet-5-5"),
            ["claude", "claude-2", "claude-3"]
        );
        assert_eq!(
            ids("claude-3:claude-sonnet-5-5"),
            ["claude-3", "claude", "claude-2"]
        );
        assert_eq!(ids("openrouter:anthropic/claude-haiku-4.5"), ["openrouter"]);
    }

    #[test]
    fn catalogue_account_is_reached_by_account_pin_not_by_bare_model() {
        // What the Contas card saves for a provider the core has no preset for.
        let groq = AccountEntry {
            id: "groq".into(),
            provider: "groq".into(),
            base_url: Some("https://api.groq.com/openai/v1".into()),
            protocol: Some(zerith_core::settings::WireProtocol::OpenAi),
            api_key_ref: Some("groq".into()),
            priority: 1,
            ..Default::default()
        };
        let claude = AccountEntry {
            id: "claude".into(),
            provider: "anthropic".into(),
            priority: 0,
            ..Default::default()
        };
        let settings = Settings {
            accounts: vec![claude, groq],
            ..Default::default()
        };
        let fb = ProviderConfig::new(ProviderKind::Anthropic);

        let (gw, model) = resolve_gateway(&settings, "groq:llama-3.3-70b-versatile", &fb);
        assert_eq!(model, "llama-3.3-70b-versatile");
        assert_eq!(gw.candidates.len(), 1);
        assert_eq!(gw.candidates[0].account_id, "groq");
        assert_eq!(
            gw.candidates[0].config.base_url,
            "https://api.groq.com/openai/v1"
        );
        assert_eq!(gw.candidates[0].config.protocol, Protocol::OpenAi);

        // A bare model has no provider prefix the core knows: it rides the
        // primary (anthropic). This is why the UI must send `account:model`.
        let (gw, _) = resolve_gateway(&settings, "llama-3.3-70b-versatile", &fb);
        assert_eq!(gw.candidates[0].account_id, "claude");
    }

    #[test]
    fn explicit_provider_entry_builds_config_when_no_account_matches() {
        let mut settings = Settings::default();
        settings.providers.push(ProviderEntry {
            name: "deepseek".into(),
            base_url: Some("http://127.0.0.1:4444/v1".into()),
            ..Default::default()
        });
        let fb = ProviderConfig::new(ProviderKind::Custom).with_key("fb-key");

        let (gw, model) = resolve_gateway(&settings, "deepseek-chat", &fb);
        assert_eq!(model, "deepseek-chat");
        assert_eq!(gw.candidates.len(), 1);
        assert_eq!(gw.candidates[0].provider, "deepseek");
        assert_eq!(gw.candidates[0].config.kind, ProviderKind::DeepSeek);
        assert_eq!(gw.candidates[0].config.base_url, "http://127.0.0.1:4444/v1");
    }

    /// The Ponytail and Caveman styles were removed: no turn, code or
    /// network, carries a prompt style that cuts code or answers short.
    #[test]
    fn no_token_saver_style_reaches_the_prompt() {
        let settings = Settings::default();
        let code = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for prompt in [
            "refatore o parser",
            "libere o syslog no firewall da MikroTik",
        ] {
            let ctx = build_prompt_context(
                "t",
                TurnContext {
                    settings: Some(&settings),
                    project_dir: Some(code),
                    no_project_instructions: true,
                    ..TurnContext::default()
                },
                false,
                "s",
                prompt,
            );
            let all = format!(
                "{}\n{}",
                ctx.static_system,
                ctx.dynamic_reminder.unwrap_or_default()
            );
            for word in ["Token Saver", "Ponytail", "Caveman", "lazy senior dev"] {
                assert!(!all.contains(word), "{word} in: {all}");
            }
        }
    }

    #[test]
    fn a_network_turn_is_any_network_platform_or_inventory_device() {
        // one platform, vendor or protocol name is enough
        for p in [
            "reinicie a OLT do cliente",
            "o túnel wireguard caiu",
            "confira a sessão BGP com a operadora",
            "ajuste a VM no Proxmox",
            "o Zabbix parou de coletar",
            "libere o syslog no firewall da MikroTik",
        ] {
            assert!(is_network_turn(p, &[]), "{p}");
        }
        // two generic network words, as before
        assert!(is_network_turn("o dhcp não entrega rota", &[]));
        // a device of the inventory by name
        let inv = [zerith_tools::network::DeviceEntry {
            name: "concentrador-norte".into(),
            host: "10.0.0.1".into(),
            ..Default::default()
        }];
        assert!(is_network_turn("veja o concentrador-norte", &inv));
        // code and screens are not, also when the app is about networks
        for p in [
            "crie um app Tauri com React",
            "corrija o teste do parser em Rust",
            "melhore o layout da tela de login",
            "Crie um aplicativo desktop com Tauri e interface em português: cadastro de dispositivos (roteador, switch, OLT), porta TCP e painel de latência.",
        ] {
            assert!(!is_network_turn(p, &[]), "{p}");
        }
        // a script that configures the gear is acting on it
        assert!(is_network_turn(
            "escreva um script python que cria a VLAN 20 no MikroTik",
            &[]
        ));
    }

    #[test]
    fn skill_routes_name_only_installed_skills_and_never_force_a_ritual() {
        let names = vec![
            "systematic-debugging".to_string(),
            "rust-best-practices".to_string(),
            "brainstorming".to_string(),
            "writing-plans".to_string(),
            "test-driven-development".to_string(),
            "pg-indexing".to_string(),
            "network-consulting".to_string(),
        ];
        let routes = skill_routes(&names);
        assert!(routes.contains("systematic-debugging"), "{routes}");
        assert!(routes.contains("pg-*"), "{routes}");
        for ritual in [
            "rust-best-practices",
            "brainstorming",
            "writing-plans",
            "test-driven-development",
            "network-consulting",
        ] {
            assert!(!routes.contains(ritual), "{ritual}: {routes}");
        }
        assert!(!routes.contains("ANTES"), "{routes}");
        assert!(skill_routes(&["network-consulting".to_string()]).is_empty());

        // every route skill installed: still at most five lines
        let all: Vec<String> = [
            "systematic-debugging",
            "verification-before-completion",
            "subnet-calculator",
            "fwrule-analyzer",
            "thinking-pre-mortem",
            "rfc-lookup",
            "bgp-registry-intel",
            "pg-indexing",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let routes = skill_routes(&all);
        assert_eq!(
            routes.lines().filter(|l| l.starts_with("- ")).count(),
            MAX_SKILL_ROUTES
        );
    }

    #[test]
    fn a_code_workspace_names_its_verification_commands() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let code = build_prompt_context(
            "t",
            TurnContext {
                project_dir: Some(dir),
                no_project_instructions: true,
                ..TurnContext::default()
            },
            false,
            "s",
            "oi",
        );
        assert!(
            code.static_system.contains("# Workspace de código"),
            "{}",
            code.static_system
        );
        assert!(
            code.static_system.contains("cargo test"),
            "{}",
            code.static_system
        );

        let plain = tempfile::tempdir().unwrap();
        let chat = build_prompt_context(
            "t",
            TurnContext {
                project_dir: Some(plain.path()),
                no_project_instructions: true,
                ..TurnContext::default()
            },
            false,
            "s",
            "oi",
        );
        assert!(!chat.static_system.contains("# Workspace de código"));
    }

    #[test]
    fn static_system_prompt_is_invariant_across_different_titles_and_prompts() {
        let mem = tests::Fixed(vec!["usa Cisco IOS".into()]);
        let scope = Scope::user("t");
        let a = build_prompt_context(
            "Titulo Um",
            TurnContext {
                memory: Some(&mem),
                scope: Some(&scope),
                no_project_instructions: true,
                ..TurnContext::default()
            },
            true,
            "s1",
            "primeiro pedido: configure o Cisco IOS",
        );
        let b = build_prompt_context(
            "Titulo Dois",
            TurnContext {
                memory: Some(&mem),
                scope: Some(&scope),
                no_project_instructions: true,
                ..TurnContext::default()
            },
            true,
            "s2",
            "segundo pedido completamente diferente",
        );
        assert_eq!(a.static_system, b.static_system);
        assert!(!a.static_system.contains("Titulo Um"));
        assert!(!a.static_system.contains("usa Cisco IOS"));
        let rem = a.dynamic_reminder.as_deref().unwrap();
        assert!(rem.contains("<system-reminder>"), "{rem}");
        assert!(rem.contains("usa Cisco IOS"), "{rem}");

        // Without dynamic memory or overflowing skills, no reminder is added.
        let plain = build_prompt_context(
            "Titulo Tres",
            TurnContext {
                no_project_instructions: true,
                ..TurnContext::default()
            },
            true,
            "s3",
            "oi",
        );
        assert_eq!(plain.static_system, a.static_system);
        assert_eq!(plain.dynamic_reminder, None);

        let mut msgs = vec![zerith_providers::ChatMessage::user("oi")];
        inject_dynamic_reminder(&mut msgs, Some(0), a.dynamic_reminder.as_deref());
        assert!(msgs[0].content.contains("<system-reminder>"));
    }

    #[test]
    fn fresh_oauth_and_hydrate_oauth_share_per_account_refresh_lock() {
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};
        use zerith_core::secrets::{self, SecretError, SecretStore};
        use zerith_providers::{OAuthCredential, OAuthTool};

        struct SyncMem(Mutex<HashMap<String, String>>);
        impl SecretStore for SyncMem {
            fn get(&self, n: &str) -> std::result::Result<String, SecretError> {
                self.0
                    .lock()
                    .unwrap()
                    .get(n)
                    .cloned()
                    .ok_or_else(|| SecretError::NotFound(n.into()))
            }
            fn set(&self, n: &str, v: &str) -> std::result::Result<(), SecretError> {
                self.0.lock().unwrap().insert(n.into(), v.into());
                Ok(())
            }
            fn delete(&self, n: &str) -> std::result::Result<(), SecretError> {
                self.0
                    .lock()
                    .unwrap()
                    .remove(n)
                    .map(|_| ())
                    .ok_or_else(|| SecretError::NotFound(n.into()))
            }
        }

        let store = SyncMem(Mutex::default());
        let expired = OAuthCredential {
            access_token: "old-tok".into(),
            refresh_token: Some("old-ref".into()),
            expires_at: 1,
            account_id: None,
            tool: OAuthTool::ClaudeCode,
            imported: None,
        };
        let acc_id = "shared-lock-acc";
        secrets::save_oauth(&store, acc_id, &expired).unwrap();
        let acc = AccountEntry {
            id: acc_id.into(),
            provider: "anthropic".into(),
            auth: zerith_core::settings::AuthMode::Oauth,
            oauth_tool: Some("claude-code".into()),
            ..Default::default()
        };

        let refreshes = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));

        std::thread::scope(|s| {
            let r1 = Arc::clone(&refreshes);
            let st1 = &store;
            let rel = Arc::clone(&release_rx);
            let h1 = s.spawn(move || {
                fresh_oauth_with(acc_id, st1, &|c| {
                    r1.fetch_add(1, Ordering::SeqCst);
                    let _ = entered_tx.send(());
                    let _ = rel.lock().unwrap().recv();
                    Ok(OAuthCredential {
                        access_token: "new-tok".into(),
                        refresh_token: Some("new-ref".into()),
                        expires_at: oauth_now() + 7200,
                        account_id: c.account_id.clone(),
                        tool: c.tool,
                        imported: c.imported,
                    })
                })
            });

            entered_rx.recv().unwrap();

            let r2 = Arc::clone(&refreshes);
            let st2 = &store;
            let acc_ref = &acc;
            let h2 = s.spawn(move || {
                hydrate_oauth_with(acc_ref, st2, &|c| {
                    r2.fetch_add(1, Ordering::SeqCst);
                    Ok(OAuthCredential {
                        access_token: "unexpected-second-refresh".into(),
                        refresh_token: None,
                        expires_at: oauth_now() + 7200,
                        account_id: c.account_id.clone(),
                        tool: c.tool,
                        imported: c.imported,
                    })
                })
            });

            std::thread::sleep(std::time::Duration::from_millis(40));
            assert_eq!(refreshes.load(Ordering::SeqCst), 1);
            release_tx.send(()).unwrap();

            let c1 = h1.join().unwrap().unwrap();
            let c2 = h2.join().unwrap().unwrap();
            assert_eq!(c1.access_token, "new-tok");
            assert_eq!(c2.access_token, "new-tok");
            assert_eq!(
                refreshes.load(Ordering::SeqCst),
                1,
                "hydrate_oauth must observe the saved fresh token instead of refreshing again"
            );
        });

        // Another process wins the race: it saves its fresh token while ours
        // is being refused (the refresh token already rotated). Both paths
        // then return what the vault holds, not an error or the stale one.
        let other_acc = "other-process-acc";
        secrets::save_oauth(&store, other_acc, &expired).unwrap();
        let theirs = OAuthCredential {
            access_token: "theirs".into(),
            expires_at: oauth_now() + 3600,
            ..expired.clone()
        };
        let lost = |_: &OAuthCredential| {
            secrets::save_oauth(&store, other_acc, &theirs).unwrap();
            Err("invalid_grant".to_string())
        };
        assert_eq!(
            fresh_oauth_with(other_acc, &store, &lost)
                .unwrap()
                .access_token,
            "theirs"
        );
        secrets::save_oauth(&store, other_acc, &expired).unwrap();
        let acc2 = AccountEntry {
            id: other_acc.into(),
            ..acc.clone()
        };
        assert_eq!(
            hydrate_oauth_with(&acc2, &store, &lost)
                .unwrap()
                .access_token,
            "theirs"
        );
    }

    #[test]
    fn skill_delta_note_reports_added_and_removed_skills_mid_session() {
        let key = "skill-delta-unit-test-unique";
        // First turn records baseline, emits nothing.
        assert!(skill_delta_note(key, &["alpha".into(), "beta".into()]).is_none());
        // Unchanged turn emits nothing.
        assert!(skill_delta_note(key, &["alpha".into(), "beta".into()]).is_none());
        // Mid-session add + remove emits concise delta.
        let note = skill_delta_note(key, &["alpha".into(), "gamma".into()]).unwrap();
        assert!(note.contains("[Skills atualizadas]"), "{note}");
        assert!(note.contains("gamma"), "{note}");
        assert!(note.contains("beta"), "{note}");
        // Next turn with same set emits nothing again.
        assert!(skill_delta_note(key, &["alpha".into(), "gamma".into()]).is_none());
    }

    #[test]
    fn workspace_line_names_the_folder_and_keeps_work_out_of_the_zerith_home() {
        let ws = std::path::Path::new(r"D:\PROJETOS TESTE\bench");
        let home = std::path::Path::new(r"D:\PROJETOS TESTE\homes\run");
        let line = workspace_line(ws, home);
        assert!(line.contains(r"D:\PROJETOS TESTE\bench:"), "{line}");
        assert!(line.contains(r"(D:\PROJETOS TESTE\homes\run)"), "{line}");
        // Working inside the Zerith folder itself (editing its own skills)
        // is fine and gets no warning against it.
        let inside = workspace_line(&home.join("skills"), home);
        assert!(!inside.contains("nunca crie"), "{inside}");
    }

    #[test]
    fn env_summary_mentions_os_and_skill_hint_ignores_weak_noise() {
        let env_line = env_summary();
        assert!(env_line.starts_with("[Ambiente] SO: "), "{env_line}");

        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("SKILL.md"),
            "---\nname: earnings-preview\ndescription: Use when analyzing quarterly stock earnings consensus preview ticker EPS.\n---\nBody\n",
        )
        .unwrap();
        let lib = zerith_skills::Library::open(tmp.path().join("skills")).unwrap();
        lib.install(&src, "t").unwrap();
        // Only 3 generic words overlapping should NOT trigger `earnings-preview`.
        let none = std::collections::HashSet::new();
        assert!(
            skill_hint(
                &lib,
                "check stock ticker config preview",
                "olt parks ont",
                &none
            )
            .is_none(),
            "weak 3-word overlap must not trigger noisy skill hint"
        );
        // A strong match is suggested, unless that skill is already loaded.
        let task = "analyzing quarterly stock earnings consensus preview ticker EPS";
        assert!(skill_hint(&lib, task, "olt parks ont", &none).is_some());
        let loaded: std::collections::HashSet<String> = ["earnings-preview".to_string()].into();
        assert!(skill_hint(&lib, task, "olt parks ont", &loaded).is_none());
    }

    #[test]
    fn openrouter_account_with_default_api_key_ref_falls_back_to_provider_key() {
        use std::collections::HashMap;
        use std::sync::Mutex;
        use zerith_core::secrets::{SecretError, SecretStore};

        struct MemStore(Mutex<HashMap<String, String>>);
        impl SecretStore for MemStore {
            fn get(&self, n: &str) -> std::result::Result<String, SecretError> {
                self.0
                    .lock()
                    .unwrap()
                    .get(n)
                    .cloned()
                    .ok_or_else(|| SecretError::NotFound(n.into()))
            }
            fn set(&self, n: &str, v: &str) -> std::result::Result<(), SecretError> {
                self.0.lock().unwrap().insert(n.into(), v.into());
                Ok(())
            }
            fn delete(&self, n: &str) -> std::result::Result<(), SecretError> {
                self.0
                    .lock()
                    .unwrap()
                    .remove(n)
                    .map(|_| ())
                    .ok_or_else(|| SecretError::NotFound(n.into()))
            }
        }

        let store = MemStore(Mutex::default());
        store.set("openrouter", "sk-or-provider-key").unwrap();

        let acc = AccountEntry {
            id: "openrouter-work".into(),
            provider: "openrouter".into(),
            api_key_ref: Some("openrouter-work".into()),
            ..Default::default()
        };
        let fb = ProviderConfig::new(ProviderKind::OpenAi);
        let cand = candidate_from_account_with(
            &Settings::default(),
            &acc,
            "anthropic/claude-sonnet-4",
            &fb,
            &store,
        );
        assert_eq!(cand.config.api_key.as_deref(), Some("sk-or-provider-key"));
    }
}
