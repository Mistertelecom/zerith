//! Learning after a turn: memory and skills, only when something happened.
//!
//! Hermes reviews on a clock (every N tool calls / user turns) and tells the
//! reviewer that doing nothing is a missed opportunity; most of what that
//! writes to memory is noise. Here the trigger is the turn itself:
//!
//! 1. **Gate** ([`gate`]): cheap text and counter checks. A turn with no user
//!    correction/preference/personal fact and no real work (many tool calls,
//!    a failure that was recovered, a long multi-step run) costs nothing.
//! 2. **Review** ([`Reviewer`]): one model call with a compact digest, the
//!    existing facts (with ids) and the AI-created skills. Strict JSON back;
//!    "nothing to save" is the expected common answer.
//! 3. **Apply** ([`apply`]): Mem0-style ADD/UPDATE/NOOP against what is
//!    already stored (no duplicates), ACE-style deltas appended to an existing
//!    AI skill instead of a rewrite, and the ownership guard: only skills the
//!    model created may be patched.
//! 4. **Hindsight** ([`prior_turn`]): whether an answer worked is only known
//!    from what the person writes next, so each review also judges the turn
//!    before: the skills it loaded keep a score, a wrong line is corrected in
//!    place, and a skill that keeps failing is turned off.

use std::collections::HashSet;

use serde_json::{json, Value};
use zerith_core::Settings;
use zerith_memory::{Confidence, FactKind, MemoryBackend, Scope};
use zerith_providers::{Cancel, ChatMessage, ChatRequest, Client, ProviderConfig};
use zerith_sessions::{NewUsageRecord, Store};
use zerith_skills::author::{leaks_private_data, NewSkill, MAX_BODY_CHARS};
use zerith_skills::{Library, Status};

use crate::RunEvent;

// ponytail: fixed thresholds picked by hand; tune from `usage` rows with
// role_kind = 'learn' (how often the gate opens vs. how often it writes).
/// Tool calls in one turn that count as real work.
pub const MIN_TOOL_CALLS: usize = 5;
/// Model requests in one turn that count as a long multi-step run.
pub const MIN_STEPS: usize = 6;
/// Characters of the turn sent to the reviewer, at most.
pub const DIGEST_CHARS: usize = 9000;
/// How much of each successful tool output the reviewer sees.
const OUTPUT_CHARS: usize = 220;
/// Memory writes one review may make.
pub const MAX_MEMORY_OPS: usize = 5;
/// Longest fact the reviewer may store.
const MAX_FACT_CHARS: usize = 300;
/// Longest skill description.
const MAX_DESC_CHARS: usize = 160;

/// Phrases that mark a correction, a preference, a rule or a personal fact.
/// Matched on whole words of the lowercased message.
// ponytail: a phrase list, not a classifier; a false hit costs one cheap
// review that answers "nothing", a miss is covered by the `memory` tool (action save).
const USER_MARKERS: &[&str] = &[
    // pt
    "não faça",
    "não use",
    "não quero",
    "não gosto",
    "está errado",
    "está errada",
    "tá errado",
    "você errou",
    "na verdade",
    "prefiro",
    "sempre use",
    "sempre faça",
    "nunca use",
    "nunca faça",
    "pare de",
    "lembre",
    "lembra",
    "lembre-se",
    "meu",
    "minha",
    "meus",
    "minhas",
    "me chamo",
    "eu sou",
    "eu uso",
    "eu moro",
    "eu trabalho",
    "daqui pra frente",
    "de agora em diante",
    // en
    "don't",
    "do not",
    "always",
    "never",
    "i prefer",
    "actually",
    "remember",
    "stop",
    "wrong",
    "my",
    "i am",
    "i'm",
    "i use",
    "from now on",
];

/// Phrases that say the previous answer did not do it. Only opens the review;
/// the reviewer decides what they mean.
const FAILED_MARKERS: &[&str] = &[
    "não funcionou",
    "nao funcionou",
    "não funciona",
    "nao funciona",
    "não deu certo",
    "nao deu certo",
    "não resolveu",
    "nao resolveu",
    "não apareceu",
    "nao apareceu",
    "não mudou",
    "nao mudou",
    "não está funcionando",
    "nao esta funcionando",
    "mesmo erro",
    "continua",
    "continuou",
    "voltou a",
    "errado",
    "errada",
    "piorou",
    "didn't work",
    "doesn't work",
    "not working",
    "still",
    "same error",
];

/// One tool call as the reviewer sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolTrace {
    pub name: String,
    pub ok: bool,
    /// Start of the output, for failures only (already redacted).
    pub error: String,
    /// Start of a successful output (already redacted): what the device,
    /// file or command showed, which is where an environment fact comes from.
    pub output: String,
}

impl ToolTrace {
    /// Refused by this session's permission policy, not a failure of the
    /// tool: what was allowed here says nothing about the next session.
    pub fn denied(&self) -> bool {
        !self.ok && self.error.starts_with("negado")
    }
}

/// What a turn did, collected from its events. Cheap to build while the turn
/// streams; the gate and the review only read it.
#[derive(Debug, Clone, Default)]
pub struct TurnDigest {
    pub user: String,
    pub answer: String,
    pub tools: Vec<ToolTrace>,
    pub steps: usize,
    /// Skills loaded through the `skill` tool this turn.
    pub skills_used: Vec<String>,
    /// The turn before this one in the conversation.
    pub prior: Option<PriorTurn>,
}

/// What the previous turn was asked and answered. This turn's message is the
/// first evidence of how that went.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PriorTurn {
    pub user: String,
    pub answer: String,
    pub skills_used: Vec<String>,
    /// When its request was sent (epoch ms).
    pub at: i64,
}

/// The turn before the last one of `session`, from the stored conversation.
pub fn prior_turn(store: &Store, session: &str) -> Option<PriorTurn> {
    use zerith_sessions::Role;
    let rows = store.history_rows(session, 2).ok()?;
    // Summaries, monitor reports and nudges are user rows with a marker.
    let said = |m: &zerith_sessions::Message| {
        m.role == Role::User && !crate::compact::is_synthetic_raw(m.raw.as_ref())
    };
    let first = rows.iter().position(said)?;
    let last = rows.iter().rposition(said)?;
    if first == last {
        return None;
    }
    let mut p = PriorTurn {
        user: zerith_security::redact(&rows[first].content),
        at: rows[first].created_at,
        ..PriorTurn::default()
    };
    for m in &rows[first..last] {
        if m.role != Role::Assistant {
            continue;
        }
        if !m.content.trim().is_empty() {
            p.answer = zerith_security::redact(&m.content);
        }
        for c in m
            .tool_calls
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let f = if c["function"].is_object() {
                &c["function"]
            } else {
                c
            };
            if f["name"] != "skill" {
                continue;
            }
            let args = match &f["arguments"] {
                Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
                v => v.clone(),
            };
            if let Some(n) = args["name"].as_str() {
                if !p.skills_used.iter().any(|s| s == n) {
                    p.skills_used.push(n.to_string());
                }
            }
        }
    }
    Some(p)
}

impl TurnDigest {
    pub fn new(user: &str) -> Self {
        Self {
            user: user.to_string(),
            ..Self::default()
        }
    }

    /// Feeds one event of the turn. Only top-level events reach a host's
    /// callback (subagents report a summary), so this sees the turn itself.
    pub fn observe(&mut self, ev: &RunEvent) {
        match ev {
            RunEvent::Step { n } => self.steps = self.steps.max(*n),
            RunEvent::ToolCall { name, args, .. } if name == "skill" => {
                if let Some(s) = serde_json::from_str::<Value>(args)
                    .ok()
                    .and_then(|v| v["name"].as_str().map(str::to_string))
                {
                    if !self.skills_used.contains(&s) {
                        self.skills_used.push(s);
                    }
                }
            }
            RunEvent::ToolResult {
                name,
                ok,
                output_preview,
                ..
            } => self.tools.push(ToolTrace {
                name: name.clone(),
                ok: *ok,
                error: if *ok {
                    String::new()
                } else {
                    clip(&zerith_security::redact(output_preview), 200)
                },
                output: if *ok {
                    clip(&zerith_security::redact(output_preview), OUTPUT_CHARS)
                } else {
                    String::new()
                },
            }),
            RunEvent::Steered { text } if !text.trim().is_empty() => {
                if !self.user.is_empty() {
                    self.user.push('\n');
                }
                self.user.push_str(text);
            }
            _ => {}
        }
    }
}

/// Why the gate opened. Empty means: no review, no cost.
pub fn gate(d: &TurnDigest) -> Vec<&'static str> {
    let mut why = Vec::new();
    if user_signal(&d.user) {
        why.push("usuário corrigiu, pediu ou contou algo sobre si");
    }
    if d.tools.len() >= MIN_TOOL_CALLS {
        why.push("muitas chamadas de ferramenta");
    }
    if recovered(&d.tools) {
        why.push("uma ferramenta falhou e depois deu certo");
    }
    if d.steps >= MIN_STEPS {
        why.push("turno longo com vários passos");
    }
    if d.prior.is_some() && has_phrase(&d.user, FAILED_MARKERS) {
        why.push("a resposta anterior pode não ter funcionado");
    }
    why
}

fn has_phrase(text: &str, phrases: &[&str]) -> bool {
    let norm = format!(" {} ", words(text).join(" "));
    phrases.iter().any(|m| norm.contains(&format!(" {m} ")))
}

fn user_signal(text: &str) -> bool {
    let norm = format!(" {} ", words(text).join(" "));
    // A reply that opens with "não," / "no," is a correction.
    let opens_with_no = norm.starts_with(" não ") || norm.starts_with(" no ");
    opens_with_no
        || USER_MARKERS
            .iter()
            .any(|m| norm.contains(&format!(" {m} ")))
}

/// Lowercase words, apostrophes and inner hyphens kept ("don't", "lembre-se").
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '-'))
        .map(|w| w.trim_matches(|c| c == '\'' || c == '-'))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

fn recovered(tools: &[ToolTrace]) -> bool {
    tools
        .iter()
        .position(|t| !t.ok && !t.denied())
        .is_some_and(|i| tools[i + 1..].iter().any(|t| t.ok))
}

/// The one model call of the review. A trait so tests (and a host that wants
/// a different model) replace it.
pub trait Reviewer {
    fn review(&self, system: &str, digest: &str, cancel: &Cancel) -> Result<String, String>;
}

/// The default reviewer: one blocking request, recorded in `usage` with
/// `role_kind = 'learn'` when a store is given.
pub struct ClientReviewer<'a> {
    pub client: &'a Client,
    pub model: &'a str,
    pub record: Option<(&'a Store, &'a str)>,
}

impl Reviewer for ClientReviewer<'_> {
    fn review(&self, system: &str, digest: &str, cancel: &Cancel) -> Result<String, String> {
        let req = ChatRequest::new(
            self.model,
            vec![ChatMessage::system(system), ChatMessage::user(digest)],
        )
        // Reasoning models spend the same budget before the answer: with 2000
        // the JSON came out cut and nothing was learned. Skills joined into
        // one come back whole.
        .reasoning_effort("low")
        .max_tokens(16_000)
        .temperature(0.0);
        let t0 = std::time::Instant::now();
        let res = self.client.complete(&req, cancel);
        if let Some((store, session)) = self.record {
            let cfg = self.client.config();
            let provider = if cfg.name.trim().is_empty() {
                cfg.kind.as_str().to_string()
            } else {
                cfg.name.clone()
            };
            let usage = res.as_ref().ok().and_then(|c| c.usage.clone());
            let _ = store.record_usage(&NewUsageRecord {
                session_id: Some(session.to_string()),
                account_id: cfg
                    .account_id
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| provider.clone()),
                provider,
                model: self.model.to_string(),
                role_kind: "learn".into(),
                prompt_tokens: usage.as_ref().map_or(0, |u| u.prompt_tokens),
                completion_tokens: usage.as_ref().map_or(0, |u| u.completion_tokens),
                status: if res.is_ok() { "ok" } else { "error" }.into(),
                latency_ms: t0.elapsed().as_millis() as u64,
                ..NewUsageRecord::default()
            });
        }
        res.map(|c| c.text)
            .map_err(|e| zerith_providers::explain::headline(&e))
    }
}

/// The client and model the review uses: `[learning].model` when set, else
/// the model the turn was routed to (first available candidate of its gateway,
/// falling back to the first candidate).
pub fn route(
    settings: &Settings,
    turn_model: &str,
    fallback: &ProviderConfig,
) -> Option<(Client, String)> {
    route_with_store(settings, turn_model, fallback, None)
}

/// Same as [`route`], preferring the first candidate whose account is available
/// according to `store` (quotas and cooldowns).
pub fn route_with_store(
    settings: &Settings,
    turn_model: &str,
    fallback: &ProviderConfig,
    store: Option<&Store>,
) -> Option<(Client, String)> {
    let own = settings.learning.model.trim();
    let wanted = if own.is_empty() { turn_model } else { own };
    let candidates = crate::resolve_gateway(settings, wanted, fallback)
        .0
        .candidates;
    let chosen = store
        .and_then(|st| {
            candidates.iter().find(|c| {
                st.is_account_available(
                    &c.account_id,
                    c.window_hours,
                    c.quota_tokens,
                    c.quota_requests,
                )
                .unwrap_or(true)
            })
        })
        .or_else(|| candidates.first())?
        .clone();
    Client::new(chosen.config).ok().map(|c| (c, chosen.model))
}

/// The fixed instruction of the review call.
pub const REVIEW_PROMPT: &str = r#"You review a FINISHED turn between a user and an agent and decide what is worth keeping for future conversations. Reply ONLY with a JSON object, no text outside it:
{"memory":[{"op":"add|update|repeat|end","id":123,"kind":"instruction|preference|fact|entity|project","text":"..."}],"previous":{"result":"worked|failed|unknown","skill":""},"skill":{"op":"none|create|patch|fix","wrong":"...","name":"kebab-name","category":"networking|backend|frontend|windows|devops|database|security|geral","description":"Use when ... (up to 160 characters, include key PT/EN terms)","instructions":"markdown"}}

What to keep in memory:
- Write ONE short, atomic, self-contained sentence per item about ONE subject and ONE facet (its IP, its role, one rule, one preference — never join unrelated facets into one sentence).
- LANGUAGE RULE: ALWAYS write every memory in the language of the user's message, never translate it (a Portuguese message gets Portuguese facts; proper nouns, identifiers, and units stay verbatim).
- ANTI-LOOKALIKE RULE: a name one letter or number apart ("router-01" vs "router-02", "Paulo" vs "Paula", "ledger-sync" vs "ledger-sink") is a DIFFERENT subject; never merge or overwrite across lookalikes.
- instruction / preference: a rule the user gave or how they want to be served ("The user wants ..."). Only when the user said it or marked it general ("always", "from now on", "stop doing X"); never turn a one-off request into a standing rule.
- entity: a durable fact about the ENVIRONMENT the agent works in, grounded in a tool result or user message of this turn: a device and what it is (model, role, OS version), how to reach it (management IP, port, jump host, user name), where it sits (client, site, upstream), client operational scripts/runbooks (even if run from a repo), and quirks that cost time ("needs MACs=+hmac-sha1", "show run interface is refused"). Name the device/client in the sentence.
- project: ONLY a repository's own internal architecture, folder layout, stack, or build/test commands (never client device access or operational scripts needed across workspaces).
- fact: another durable fact the user stated about themselves or their setup.

Never keep: passwords, tokens, API keys, private keys or any secret value (say "credential in the vault" instead); the progress or step-by-step of this task; the agent's answer text; a value that will not hold next week (a temporary file, a PID, today's counter); a bug or limitation of Zerith itself (its masking, its tools, its vault) or the workaround for it: Zerith is updated and fixes them, and the old workaround then misleads.

Deduplication & state transitions against "Existing memory" (#id):
- "repeat": an existing item #id already says this exact fact and this turn confirmed it -> emit {"op":"repeat","id":123} without duplicating it.
- "update": this turn corrected or extended an existing item #id -> emit {"op":"update","id":123,"text":"full updated sentence"} (you may preserve the prior value briefly in parentheses when helpful).
- "end": this turn made an existing item #id no longer true (retired device, ended role, changed setup) -> emit {"op":"end","id":123,"text":"past-tense sentence stating what ended and when"}.

skill: a reusable procedure, pitfall or fix discovered BY THE WORK of this turn (a command failed and another worked, a vendor needed a different syntax). Prefer "patch" on a skill the turn loaded or one under "AI skills" on the same subject; in a patch, "instructions" carries ONLY the new short bullets appended at the end. In "create", set a specific "category" (networking, backend, frontend, windows, devops, database, security, or geral) and "instructions" is the full markdown body: when to use, steps, pitfalls. Name the class of problem ("dmos-confirmed-commit"), never a ticket, a literal error message or a user file name. The description starts with "Use when" and includes short Portuguese and English trigger terms so search finds it in either language. A call "denied by this session's policy" is not a lesson: permissions change between sessions.

"previous": how the turn under "Previous turn" went, judged ONLY by this turn's user message and by what this turn found.
- "failed": the person says the same problem is still there, was not fixed, or that something the answer said or did is wrong; or this turn had to undo or redo it.
- "worked": the person says it worked or praises the result, or reports a result that only exists if it did.
- "unknown", the usual case: a new subject, a question, new data, "continue", "yes", a go-ahead for the next step, a request for something more. Silence about the result is not success.
"skill": only for "failed", and only when an instruction of a skill listed in that turn's "Skills loaded" was itself wrong; copy its name. Otherwise leave it empty.

Learn from both. What failed is worth more than what worked: when a stored fact or a skill line is what misled the turn, correct it ("update" the fact with what is true; "fix" the skill) instead of adding a second version beside it.
- "fix": this turn PROVED a line of an AI skill wrong (the device refused it, the check failed, the person corrected it). "wrong" copies that ONE line exactly as it is in the skill; "instructions" is the line that takes its place, saying what works and, when it helps, what does not and where; empty removes the line. A command one device refuses may work on another model or version: then say which, do not delete.

A turn that touched devices, servers or a project usually leaves at least one entity or project fact. An empty answer, {"memory":[],"skill":{"op":"none"}}, is right only when nothing durable came up."#;

/// A turn-only signal never opens `gate` (a short talk turn that reveals a
/// preference, a run of tool calls that solved a reusable problem). After this
/// many user turns the review runs anyway, like Hermes' memory nudge.
pub const MEMORY_NUDGE_TURNS: u64 = 10;
/// Tools calls, accumulated across turns, that trigger the skill half of the
/// periodic review even without a correction.
pub const SKILL_NUDGE_TOOL_CALLS: u64 = 10;

const MEMORY_NUDGE_KEY: &str = "learn.memory_turns";
const SKILL_NUDGE_KEY: &str = "learn.skill_tools";

/// Why a review ran without a gate signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nudge {
    Memory,
    Skills,
}

/// Uses the per-session counters in the store to decide whether this turn is
/// due for a periodic review. Read/increment failures mean "not due": learning
/// is an aid and must never fail the turn.
pub fn due_nudge(store: &Store, session_id: &str, digest: &TurnDigest) -> Option<Nudge> {
    let counter = |key: &str| {
        store
            .setting(key)
            .ok()
            .flatten()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    let mkey = format!("{MEMORY_NUDGE_KEY}.{session_id}");
    let skey = format!("{SKILL_NUDGE_KEY}.{session_id}");
    let turns = counter(&mkey).saturating_add(1);
    let tools = counter(&skey).saturating_add(digest.tools.len() as u64);
    let memory_due = turns >= MEMORY_NUDGE_TURNS;
    let skills_due = tools >= SKILL_NUDGE_TOOL_CALLS;
    if memory_due {
        let _ = store.set_setting(&mkey, "0");
    } else {
        let _ = store.set_setting(&mkey, &turns.to_string());
    }
    if skills_due {
        let _ = store.set_setting(&skey, "0");
    } else {
        let _ = store.set_setting(&skey, &tools.to_string());
    }
    if memory_due {
        // The combined review below also covers skills, so one call is enough.
        Some(Nudge::Memory)
    } else if skills_due {
        Some(Nudge::Skills)
    } else {
        None
    }
}

/// Appended when the periodic skill review is the reason for the call: the
/// gate-based review waits for a correction, this one hunts for something to
/// write down, like Hermes' active background review.
const SKILL_NUDGE_NOTE: &str = "PERIODIC SKILL REVIEW: this review was triggered by accumulated tool work, not by a user correction. Be ACTIVE: if this turn solved a reusable problem, patch the skill that was loaded or create a class-level skill with the commands, pitfalls and how to verify. A no-op is right only when the work repeated something already written down.";

/// Where the review may write. `None` fields turn that half off.
pub struct Pass<'a> {
    pub memory: Option<(&'a dyn MemoryBackend, &'a Scope)>,
    pub skills: Option<&'a Library>,
    pub session_id: &'a str,
}

/// One thing learned, shaped for the window's "Aprendi:" note and its undo.
#[derive(Debug, Clone, PartialEq)]
pub struct Learned {
    /// `memória` or `skill`.
    pub kind: &'static str,
    /// `add`, `update`, `create`, `patch`, `fix`, `merge` or `retire`.
    pub op: &'static str,
    pub text: String,
    pub id: Option<i64>,
    pub name: Option<String>,
    /// What an undo restores (old fact text, old skill body). `None` = delete.
    pub previous: Option<String>,
}

impl Learned {
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind, "op": self.op, "text": self.text,
            "id": self.id, "name": self.name, "previous": self.previous,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// Why the gate opened; empty = no review was made.
    pub signals: Vec<&'static str>,
    pub reviewed: bool,
    pub learned: Vec<Learned>,
    /// Ops refused (ownership, private data, invalid), for logs and tests.
    pub refused: Vec<String>,
    pub error: Option<String>,
}

/// Gate, review, apply. Never fails the caller: errors land in `Outcome`.
pub fn after_turn(
    digest: &TurnDigest,
    pass: &Pass,
    reviewer: &dyn Reviewer,
    cancel: &Cancel,
) -> Outcome {
    after_turn_with_nudge(digest, pass, reviewer, cancel, None)
}

/// Same as [`after_turn`], plus the periodic nudge decided by
/// [`due_nudge`]. A nudge runs the review even when `gate` is empty and, for
/// skills, appends the "be active" instruction to the system prompt.
pub fn after_turn_with_nudge(
    digest: &TurnDigest,
    pass: &Pass,
    reviewer: &dyn Reviewer,
    cancel: &Cancel,
    nudge: Option<Nudge>,
) -> Outcome {
    let mut signals = gate(digest);
    if let Some(n) = nudge {
        signals.push(match n {
            Nudge::Memory => "revisão periódica",
            Nudge::Skills => "revisão periódica de skills",
        });
    }
    let mut out = Outcome {
        signals,
        ..Outcome::default()
    };
    if out.signals.is_empty() || (pass.memory.is_none() && pass.skills.is_none()) {
        return out;
    }
    let (prompt, shown) = render(digest, &out.signals, pass);
    let system = match nudge {
        Some(Nudge::Skills) => format!("{REVIEW_PROMPT}\n\n{SKILL_NUDGE_NOTE}"),
        _ => REVIEW_PROMPT.to_string(),
    };
    out.reviewed = true;
    let text = match reviewer.review(&system, &prompt, cancel) {
        Ok(t) => t,
        Err(e) => {
            out.error = Some(e);
            return out;
        }
    };
    let Some(review) = parse_review(&text) else {
        out.error = Some("revisão sem JSON válido".into());
        return out;
    };
    apply(&review, pass, &shown, &mut out);
    if let Some(lib) = pass.skills {
        if let (Some(v), Some(p)) = (&review.previous, &digest.prior) {
            score(v, p, lib, &mut out);
        }
        retire_unused(lib, zerith_skills::catalog::now_ms(), &mut out);
        match join_next(lib, reviewer, pass.session_id, false, cancel) {
            Ok(Some(j)) => out.learned.extend(j.learned()),
            Ok(None) => {}
            Err(e) => out.refused.push(format!("juntar skills: {e}")),
        }
    }
    out
}

const JOIN_PROMPT: &str = r#"You maintain a library of skills (procedures an agent loads before a task). The skills below look like the same subject. Decide whether one skill should take their place.

Join them when they teach the same procedure, or steps of one job a person asks for together, on the same kind of equipment or system. Do NOT join when the vendor, system or goal differs, or when one reads and the other changes production and joining would hide that difference.

Reply ONLY with a JSON object: {"join":false,"why":"..."} or
{"join":true,"name":"kebab-name","description":"Use when ... (up to 300 characters, with the trigger words of ALL of them, in the same languages)","category":"networking|backend|frontend|windows|devops|database|security|geral","instructions":"markdown"}

The joined "instructions":
- keep EVERY command, exact syntax, number, pitfall and check of every source: nothing may be lost. Say once what they repeat, in the most precise version;
- where the sources disagree, keep both and say when each one applies;
- the first 1200 characters carry the steps most used, because sometimes only the start is loaded. Then pitfalls, then the rest. A part that changes something stays apart from the ones that only read;
- same language as the sources; no introduction, nothing about joining, no client data that was not there.
"name": a new one, not the name of any source."#;

/// Most text of one group sent to the model; past it the joined skill would
/// be too long to load anyway.
const JOIN_CHARS: usize = 60_000;
/// A failed answer is not asked again before this.
const JOIN_RETRY_MS: i64 = 24 * 60 * 60 * 1000;

/// What became of one group of look-alike skills.
#[derive(Debug, Clone, PartialEq)]
pub struct Joined {
    pub sources: Vec<String>,
    /// `None`: the model says they are different things, and why.
    pub skill: Result<zerith_skills::merge::Merged, String>,
}

impl Joined {
    fn learned(&self) -> Option<Learned> {
        let m = self.skill.as_ref().ok()?;
        Some(Learned {
            kind: "skill",
            op: "merge",
            text: format!("juntou {}", self.sources.join(", ")),
            id: None,
            name: Some(m.name.clone()),
            // Undoing removes the joined skill, which brings the others back.
            previous: None,
        })
    }
}

/// Joins the closest group of look-alike skills the model wrote, one per
/// call. A group already judged is not asked about again until one of its
/// skills changes. `retry`: ask even what failed today.
pub fn join_next(
    lib: &Library,
    reviewer: &dyn Reviewer,
    session: &str,
    retry: bool,
    cancel: &Cancel,
) -> Result<Option<Joined>, String> {
    // Two answers finishing together would join the same group twice.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = lib.root().join("merge-judged.json");
    let mut judged: std::collections::BTreeMap<String, i64> = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let now = zerith_skills::catalog::now_ms();
    // 0 = decided for good; a time = failed then.
    let done = |at: &i64| *at == 0 || (!retry && now - at < JOIN_RETRY_MS);
    for sources in zerith_skills::merge::groups(lib) {
        let mut text = String::new();
        for name in &sources {
            let body = lib.load_body(name).map_err(|e| e.to_string())?;
            text.push_str(&format!("\n\n# Skill `{name}`\n{body}"));
        }
        let stamp = format!("{}#{:016x}", sources.join("+"), fnv(&text));
        if judged.get(&stamp).is_some_and(done) || text.chars().count() > JOIN_CHARS {
            continue;
        }
        let result = join_group(lib, reviewer, &sources, &text, session, cancel);
        if cancel.is_cancelled() {
            return Ok(None);
        }
        judged.insert(stamp, if result.is_ok() { 0 } else { now });
        if let Ok(b) = serde_json::to_vec_pretty(&judged) {
            let _ = std::fs::write(&path, b);
        }
        return result.map(|skill| Some(Joined { sources, skill }));
    }
    Ok(None)
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    })
}

/// The model's verdict on one group, applied. Inner `Err` = its reason not
/// to join.
fn join_group(
    lib: &Library,
    reviewer: &dyn Reviewer,
    sources: &[String],
    text: &str,
    session: &str,
    cancel: &Cancel,
) -> Result<Result<zerith_skills::merge::Merged, String>, String> {
    let answer = reviewer.review(JOIN_PROMPT, text, cancel)?;
    let v: Value = answer
        .find('{')
        .zip(answer.rfind('}'))
        .and_then(|(a, b)| serde_json::from_str(answer.get(a..=b)?).ok())
        .ok_or("resposta sem JSON válido")?;
    let field = |k: &str| v[k].as_str().unwrap_or("").trim().to_string();
    match v["join"].as_bool() {
        Some(false) => return Ok(Err(clip(&field("why"), 300))),
        Some(true) => {}
        None => return Err("resposta sem a decisão".into()),
    }
    let mut name = field("name");
    let taken = |n: &str| lib.root().join(n).exists();
    if taken(&name) {
        name = format!("{}-geral", clip_name(&name));
    }
    let new = NewSkill {
        name,
        description: clip(&field("description").replace(['\n', '\r'], " "), 400),
        category: Some(field("category")),
        instructions: field("instructions"),
        files: Vec::new(),
    };
    lib.merge_skills(&new, sources, session)
        .map(Ok)
        .map_err(|e| e.to_string())
}

/// Room for a suffix within the 64 characters of a skill name (all ASCII).
fn clip_name(name: &str) -> &str {
    name.get(..56).unwrap_or(name).trim_end_matches('-')
}

/// A memory write the reviewer asked for.
#[derive(Debug, Clone, PartialEq)]
pub enum MemOp {
    Add { kind: FactKind, text: String },
    Update { id: i64, text: String },
    Repeat { id: i64 },
    End { id: i64, text: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum SkillOp {
    Create {
        name: String,
        description: String,
        category: Option<String>,
        instructions: String,
    },
    Patch {
        name: String,
        instructions: String,
    },
    /// Puts `instructions` in the place of the line `wrong`.
    Fix {
        name: String,
        wrong: String,
        instructions: String,
    },
}

/// How the previous turn went; `skill` is the one that misled it.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Worked,
    Failed { skill: Option<String> },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Review {
    pub memory: Vec<MemOp>,
    pub skill: Option<SkillOp>,
    pub previous: Option<Verdict>,
}

/// Reads the reviewer's answer. Code fences and prose around the object are
/// tolerated; anything that is not the expected JSON is `None` (a no-op).
pub fn parse_review(text: &str) -> Option<Review> {
    let (a, b) = (text.find('{')?, text.rfind('}')?);
    let v: Value = serde_json::from_str(text.get(a..=b)?).ok()?;
    if !v.is_object() {
        return None;
    }
    let s = |x: &Value| x.as_str().unwrap_or("").trim().to_string();
    let mut r = Review::default();
    for m in v["memory"].as_array().into_iter().flatten() {
        let text = s(&m["text"]);
        let kind = FactKind::parse(m["kind"].as_str().unwrap_or("fact"));
        match m["op"].as_str().unwrap_or("") {
            "add" if !text.is_empty() => r.memory.push(MemOp::Add { kind, text }),
            "update" if !text.is_empty() => match m["id"].as_i64() {
                Some(id) => r.memory.push(MemOp::Update { id, text }),
                None => r.memory.push(MemOp::Add { kind, text }),
            },
            "repeat" => {
                if let Some(id) = m["id"].as_i64() {
                    r.memory.push(MemOp::Repeat { id });
                }
            }
            "end" if !text.is_empty() => {
                if let Some(id) = m["id"].as_i64() {
                    r.memory.push(MemOp::End { id, text });
                }
            }
            _ => {}
        }
    }
    let sk = &v["skill"];
    let (name, instructions) = (s(&sk["name"]), s(&sk["instructions"]));
    r.skill = match sk["op"].as_str().unwrap_or("none") {
        "create" if !name.is_empty() && !instructions.is_empty() => Some(SkillOp::Create {
            name,
            description: s(&sk["description"]),
            category: Some(s(&sk["category"])).filter(|c| !c.is_empty()),
            instructions,
        }),
        "patch" if !name.is_empty() && !instructions.is_empty() => {
            Some(SkillOp::Patch { name, instructions })
        }
        "fix" if !name.is_empty() && !s(&sk["wrong"]).is_empty() => Some(SkillOp::Fix {
            name,
            wrong: s(&sk["wrong"]),
            instructions,
        }),
        _ => None,
    };
    r.previous = match v["previous"]["result"].as_str() {
        Some("worked") => Some(Verdict::Worked),
        Some("failed") => Some(Verdict::Failed {
            skill: Some(s(&v["previous"]["skill"])).filter(|n| !n.is_empty()),
        }),
        _ => None,
    };
    Some(r)
}

/// The digest the reviewer reads, and the fact ids it was shown (an update
/// may only target one of those).
fn render(d: &TurnDigest, signals: &[&str], pass: &Pass) -> (String, HashSet<i64>) {
    let mut turn = format!(
        "# Turn\n## User message\n{}\n\n## Agent final answer\n{}\n",
        clip(&d.user, 1500),
        clip(&d.answer, 1500)
    );
    if !d.tools.is_empty() {
        turn.push_str(&format!("\n## Tools ({} calls)\n", d.tools.len()));
        for t in d.tools.iter().take(40) {
            if t.ok && t.output.trim().is_empty() {
                turn.push_str(&format!("- {}: ok\n", t.name));
            } else if t.ok {
                turn.push_str(&format!(
                    "- {}: ok: {}\n",
                    t.name,
                    t.output.replace('\n', " ")
                ));
            } else if t.denied() {
                turn.push_str(&format!("- {}: denied by this session's policy\n", t.name));
            } else {
                turn.push_str(&format!(
                    "- {}: ERROR: {}\n",
                    t.name,
                    t.error.replace('\n', " ")
                ));
            }
        }
    }
    turn.push_str(&format!("\n## Why review\n- {}\n", signals.join("\n- ")));
    if let Some(p) = &d.prior {
        turn = format!(
            "# Previous turn (this turn's user message was written after its answer)\n## User message\n{}\n\n## Agent final answer\n{}\n## Skills loaded: {}\n\n{turn}",
            clip(&p.user, 700),
            clip(&p.answer, 900),
            if p.skills_used.is_empty() {
                "none".to_string()
            } else {
                p.skills_used.join(", ")
            }
        );
    }
    let mut out = clip(&turn, DIGEST_CHARS);

    let mut shown = HashSet::new();
    if let Some((mem, scope)) = pass.memory {
        // Every rule, not the 50 most recently updated: past 50 facts the
        // oldest ones were never shown, so a correction added a second rule.
        let mut facts: Vec<_> = mem
            .list(scope, 2000)
            .unwrap_or_default()
            .into_iter()
            .filter(|f| matches!(f.kind, FactKind::Instruction | FactKind::Preference))
            .collect();
        // The facts about what the turn touched: interleave recalls from user
        // and answer so both query perspectives get guaranteed top slots.
        let r_user: Vec<_> = mem
            .recall(scope, &clip(&d.user, 600), 10)
            .unwrap_or_default()
            .into_iter()
            .map(|h| h.fact)
            .collect();
        let r_ans: Vec<_> = mem
            .recall(scope, &clip(&d.answer, 600), 10)
            .unwrap_or_default()
            .into_iter()
            .map(|h| h.fact)
            .collect();
        facts.extend(zerith_memory::fusion::interleave_fuse(&[r_user, r_ans], 20));
        // What the previous answer taught comes first: this turn is where it
        // may turn out wrong.
        if let Some(p) = &d.prior {
            let of_prior = |f: &zerith_memory::Fact| {
                f.session_id.as_deref() == Some(pass.session_id) && f.created_at >= p.at
            };
            let mut new: Vec<_> = mem.list(scope, 2000).unwrap_or_default();
            new.retain(of_prior);
            new.truncate(10);
            new.append(&mut facts);
            facts = new;
        }
        out.push_str("\n# Existing memory\n");
        let mut any = false;
        for f in facts
            .into_iter()
            .filter(|f| f.superseded_by.is_none())
            .take(40)
        {
            if shown.insert(f.id) {
                let mut meta = String::new();
                if f.updated_at > 0 {
                    meta.push_str(&zerith_memory::temporal::format_date_ymd(f.updated_at));
                }
                if f.proof_count > 1 {
                    if !meta.is_empty() {
                        meta.push_str(", ");
                    }
                    meta.push_str(&format!("{}x", f.proof_count));
                }
                if meta.is_empty() {
                    out.push_str(&format!(
                        "#{} [{}] {}\n",
                        f.id,
                        f.kind.as_str(),
                        clip(&f.text, 200)
                    ));
                } else {
                    out.push_str(&format!(
                        "#{} [{}] {} ({meta})\n",
                        f.id,
                        f.kind.as_str(),
                        clip(&f.text, 200)
                    ));
                }
                any = true;
            }
        }
        if !any {
            out.push_str("(empty)\n");
        }
    }
    if let Some(lib) = pass.skills {
        let rows = lib.manifest().map(|m| m.skills).unwrap_or_default();
        // The previous turn's too: a line of theirs may have just failed.
        let prior = d.prior.iter().flat_map(|p| &p.skills_used);
        let loaded: HashSet<String> = d
            .skills_used
            .iter()
            .chain(prior)
            .map(|n| lib.resolve(n))
            .collect();
        let used: Vec<_> = rows.iter().filter(|s| loaded.contains(&s.name)).collect();
        if !used.is_empty() {
            out.push_str("\n# Skills loaded in these turns\n");
            for s in &used {
                out.push_str(&format!("- {}: {}\n", s.name, clip(&s.description, 160)));
            }
        }
        // The ones about this turn. The first 20 of the library were shown
        // whatever the subject: with 63, the 43 newest were never seen and
        // the same procedure was written three times.
        let about = format!("{} {}", clip(&d.user, 1500), clip(&d.answer, 1500));
        let mut ai: Vec<_> = rows
            .iter()
            .filter(|s| s.source.starts_with(zerith_skills::author::AI_SOURCE))
            .filter(|s| loaded.contains(&s.name))
            .cloned()
            .collect();
        for s in zerith_skills::merge::closest_ai_skills(lib, &about, 20) {
            if ai.len() < 20 && !ai.iter().any(|a| a.name == s.name) {
                ai.push(s);
            }
        }
        out.push_str("\n# AI skills (can take a patch or a fix)\n");
        if ai.is_empty() {
            out.push_str("(none)\n");
        }
        for s in &ai {
            out.push_str(&format!("- {}: {}\n", s.name, clip(&s.description, 160)));
            if loaded.contains(&s.name) {
                if let Ok(body) = lib.load_body(&s.name) {
                    out.push_str(&format!(
                        "  corpo atual:\n{}\n",
                        clip(skill_body(&body), 6000)
                    ));
                }
            }
        }
    }
    (out, shown)
}

/// Applies a parsed review. Public so a host can re-apply a review it got
/// some other way; `shown` are the fact ids the reviewer saw.
pub fn apply(review: &Review, pass: &Pass, shown: &HashSet<i64>, out: &mut Outcome) {
    if let Some((mem, scope)) = pass.memory {
        let allowed = mem.is_extraction_allowed(pass.session_id).unwrap_or(false);
        for op in review.memory.iter().take(MAX_MEMORY_OPS) {
            if !allowed {
                out.refused
                    .push("memória pausada ou conversa excluída".into());
                break;
            }
            apply_memory(op, mem, scope, pass.session_id, shown, out);
        }
    }
    if let (Some(lib), Some(op)) = (pass.skills, &review.skill) {
        apply_skill(op, lib, pass.session_id, out);
    }
}

/// A skill of the model's that misled this many requests, and more than it
/// helped, is turned off.
const RETIRE_FAILED: u64 = 3;
/// One that no request ever loaded in this long only makes the right one
/// harder to pick.
const RETIRE_UNUSED_MS: i64 = 45 * 24 * 60 * 60 * 1000;

/// Scores the skills the previous turn loaded. A failure counts only against
/// the skill whose instruction caused it.
fn score(verdict: &Verdict, prior: &PriorTurn, lib: &Library, out: &mut Outcome) {
    let used: HashSet<String> = prior.skills_used.iter().map(|n| lib.resolve(n)).collect();
    let (names, worked) = match verdict {
        Verdict::Worked => (used, true),
        Verdict::Failed { skill } => {
            let blamed = skill.as_deref().map(|n| lib.resolve(n));
            (
                blamed.into_iter().filter(|n| used.contains(n)).collect(),
                false,
            )
        }
    };
    for name in names {
        let Ok(Some(row)) = lib.record_outcome(&name, worked) else {
            continue;
        };
        if row.source.starts_with(zerith_skills::author::AI_SOURCE)
            && row.status == Status::Enabled
            && row.failed >= RETIRE_FAILED
            && row.failed > row.worked
        {
            let why = format!(
                "errou em {} pedidos e acertou em {}",
                row.failed, row.worked
            );
            retire(lib, &name, &why, out);
        }
    }
}

fn retire(lib: &Library, name: &str, why: &str, out: &mut Outcome) {
    if lib.retire(name, why).is_ok() {
        out.learned.push(Learned {
            kind: "skill",
            op: "retire",
            text: format!("desligada: {why}"),
            id: None,
            name: Some(name.to_string()),
            previous: None,
        });
    }
}

/// Turns off the model's skills that nothing ever used.
fn retire_unused(lib: &Library, now: i64, out: &mut Outcome) {
    let rows = lib.manifest().map(|m| m.skills).unwrap_or_default();
    for r in rows.iter().filter(|r| {
        r.source.starts_with(zerith_skills::author::AI_SOURCE)
            && r.status == Status::Enabled
            && r.use_count == 0
            && now - r.installed_at > RETIRE_UNUSED_MS
    }) {
        retire(lib, &r.name, "nunca usada em 45 dias", out);
    }
}

/// A fact that writes a secret's value next to its name, in the words
/// `redact` does not know: "senha Zx9fake4471", "senha: x", "token=abc".
/// Saying where it is ("credential in the vault", "senha no cofre") is fine.
fn names_a_secret_value(text: &str) -> bool {
    const KEYS: &[&str] = &[
        "senha", "password", "passwd", "token", "chave", "secret", "segredo",
    ];
    const SAFE: &[&str] = &[
        "cofre", "vault", "rotacion", "rotate", "trocar", "ausente", "missing", "keyring",
    ];
    let words: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .map(|w| {
            w.trim_matches(|c: char| ".()[]\"'`".contains(c))
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().enumerate().any(|(i, w)| {
        let (key, inline) = match w.split_once(['=', ':']) {
            Some((k, v)) => (k, Some(v)),
            None => (w.as_str(), None),
        };
        if !KEYS.contains(&key) {
            return false;
        }
        let value = inline.filter(|v| !v.is_empty()).or_else(|| {
            let mut rest = words[i + 1..].iter().map(String::as_str);
            rest.find(|v| !matches!(*v, "é" | "e" | "is" | "da" | "do" | "de" | ":" | "="))
        });
        value.is_some_and(|v| {
            v.chars().any(|c| c.is_ascii_digit()) && !SAFE.iter().any(|s| v.contains(s))
        })
    })
}

fn apply_memory(
    op: &MemOp,
    mem: &dyn MemoryBackend,
    scope: &Scope,
    session: &str,
    shown: &HashSet<i64>,
    out: &mut Outcome,
) {
    if let MemOp::Repeat { id } = op {
        if shown.contains(id) {
            let _ = mem.confirm_proof(*id);
        }
        return;
    }
    let text = match op {
        MemOp::Add { text, .. } | MemOp::Update { text, .. } | MemOp::End { text, .. } => {
            text.trim()
        }
        MemOp::Repeat { .. } => unreachable!(),
    };
    if text.chars().count() < 4 || text.chars().count() > MAX_FACT_CHARS {
        out.refused
            .push(format!("fato curto ou longo demais: {}", clip(text, 60)));
        return;
    }
    // Memory stays on this machine: a project's folder is the fact worth
    // keeping. Literal password values are always refused; inline tokens in
    // rich technical sentences are redacted cleanly via `remember_redacted`.
    if names_a_secret_value(text) {
        out.refused
            .push("fato parece conter uma chave ou segredo".into());
        return;
    }
    if matches!(op, MemOp::Update { .. } | MemOp::End { .. })
        && zerith_security::mentions_secret(text)
    {
        out.refused
            .push("fato parece conter uma chave ou segredo".into());
        return;
    }
    // A limitation of Zerith itself is fixed by an update, and the saved
    // workaround then misleads ("the agent tool in harness 0.4.45 only takes
    // isolation=worktree" kept riding long after). The review prompt says
    // so; this holds it for an answer that ignores it.
    let new_kind = match op {
        MemOp::Add { kind, .. } => *kind,
        MemOp::Update { .. } | MemOp::End { .. } => FactKind::Fact,
        MemOp::Repeat { .. } => FactKind::Fact,
    };
    if zerith_memory::about_zerith_limitation(text)
        && !matches!(new_kind, FactKind::Instruction | FactKind::Preference)
    {
        out.refused.push(format!(
            "limitação do próprio Zerith não vira memória: {}",
            clip(text, 60)
        ));
        return;
    }
    let existing: Vec<_> = mem
        .list(scope, 500)
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.superseded_by.is_none())
        .collect();
    let target = match op {
        MemOp::Update { id, .. } | MemOp::End { id, .. } if shown.contains(id) => Some(*id),
        _ => None,
    };
    // Triage NOOP: if an equivalent or near-identical fact already exists
    // (other than the fact being updated), strengthen its proof_count instead
    // of creating a duplicate.
    if let Some(dup) = existing.iter().find(|f| {
        Some(f.id) != target
            && (near_duplicate(&f.text, text)
                || zerith_memory::trigram::trigram_similarity(&f.text, text) >= 0.85)
    }) {
        let _ = mem.confirm_proof(dup.id);
        return;
    }
    match (op, target) {
        (MemOp::Update { .. } | MemOp::End { .. }, Some(id)) => {
            let Some(old) = existing.iter().find(|f| f.id == id) else {
                return;
            };
            if near_duplicate(&old.text, text) {
                let _ = mem.confirm_proof(id);
                return;
            }
            if mem.update(id, text).is_ok() {
                let op_name = if matches!(op, MemOp::End { .. }) {
                    "end"
                } else {
                    "update"
                };
                out.learned.push(Learned {
                    kind: "memória",
                    op: op_name,
                    text: text.to_string(),
                    id: Some(id),
                    name: None,
                    previous: Some(old.text.clone()),
                });
            }
        }
        _ => {
            let kind = match op {
                MemOp::Add { kind, .. } => *kind,
                MemOp::Update { .. } | MemOp::End { .. } => FactKind::Fact,
                MemOp::Repeat { .. } => FactKind::Fact,
            };
            let source = format!("learn:{session}");
            match mem.remember_redacted(scope, kind, text, Confidence::Inferred, Some(&source)) {
                Ok(id) => {
                    out.learned.push(Learned {
                        kind: "memória",
                        op: "add",
                        text: text.to_string(),
                        id: Some(id),
                        name: None,
                        previous: None,
                    });
                }
                Err(zerith_memory::MemoryError::Secret) => {
                    out.refused
                        .push("fato parece conter uma chave ou segredo".into());
                }
                Err(_) => {}
            }
        }
    }
}

fn apply_skill(op: &SkillOp, lib: &Library, session: &str, out: &mut Outcome) {
    let rows = lib.manifest().map(|m| m.skills).unwrap_or_default();
    let owner = |name: &str| {
        rows.iter()
            .find(|s| s.name == name)
            .map(|s| s.source.starts_with(zerith_skills::author::AI_SOURCE))
    };
    // A create on a name the model already owns is a patch (ACE: grow the
    // playbook, never fork it).
    let op = match op {
        SkillOp::Create {
            name, instructions, ..
        }
        | SkillOp::Patch { name, instructions }
            if owner(name) == Some(true) =>
        {
            SkillOp::Patch {
                // Joined into another: the lesson goes to the one in use.
                name: lib.resolve(name),
                instructions: instructions.clone(),
            }
        }
        other => other.clone(),
    };
    match op {
        SkillOp::Create {
            name,
            description,
            category,
            instructions,
        } => {
            if owner(&name) == Some(false) {
                out.refused.push(format!(
                    "{name}: já existe uma skill da pessoa com esse nome"
                ));
                return;
            }
            let mut d = description.trim().replace(['\n', '\r'], " ");
            if !d.to_lowercase().starts_with("use ") {
                d = format!("Use when {d}");
            }
            let new = NewSkill {
                name: name.clone(),
                description: clip(&d, MAX_DESC_CHARS),
                category,
                instructions,
                files: Vec::new(),
            };
            match lib.create_ai_skill(&new, session) {
                Ok(created) => {
                    // Enabled only when the scan had nothing to say; it stays
                    // marked as the model's, so the person can review or undo.
                    if created.notes.is_empty() {
                        let _ = lib.set_status(&created.name, Status::Enabled);
                    }
                    out.learned.push(Learned {
                        kind: "skill",
                        op: "create",
                        text: new.description.clone(),
                        id: None,
                        name: Some(created.name),
                        previous: None,
                    });
                }
                Err(e) => out.refused.push(format!("{name}: {e}")),
            }
        }
        SkillOp::Fix {
            name,
            wrong,
            instructions,
        } => {
            let name = lib.resolve(&name);
            if owner(&name) != Some(true) {
                out.refused.push(format!(
                    "{name}: só skills criadas pela IA são corrigidas sozinhas"
                ));
                return;
            }
            if let Some(why) = leaks_private_data(&instructions) {
                out.refused.push(format!("{name}: a correção {why}"));
                return;
            }
            let Ok(full) = lib.load_body(&name) else {
                return;
            };
            let body = skill_body(&full).trim_end().to_string();
            let wanted = norm(&wrong);
            let mut hits = body
                .lines()
                .enumerate()
                .filter(|(_, l)| !wanted.is_empty() && norm(l) == wanted);
            let (Some((at, old)), None) = (hits.next(), hits.next()) else {
                out.refused
                    .push(format!("{name}: a linha a corrigir não está na skill"));
                return;
            };
            // The list mark and indent of the old line stay.
            let mark: String = old
                .chars()
                .take_while(|c| c.is_whitespace() || "-*0123456789.)".contains(*c))
                .collect();
            let new = instructions
                .trim()
                .trim_start_matches(|c: char| c.is_whitespace() || c == '-' || c == '*');
            let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
            if new.is_empty() {
                lines.remove(at);
            } else {
                lines[at] = format!("{mark}{}", new.replace('\n', " "));
            }
            match lib.update_ai_skill(&name, &lines.join("\n")) {
                Ok(()) => out.learned.push(Learned {
                    kind: "skill",
                    op: "fix",
                    text: if new.is_empty() {
                        format!("tirou o que não funciona: {}", clip(old.trim(), 160))
                    } else {
                        clip(new, 200)
                    },
                    id: None,
                    name: Some(name),
                    previous: Some(body),
                }),
                Err(e) => out.refused.push(format!("{name}: {e}")),
            }
        }
        SkillOp::Patch { name, instructions } => {
            if owner(&name) != Some(true) {
                out.refused.push(format!(
                    "{name}: só skills criadas pela IA recebem patch automático"
                ));
                return;
            }
            if let Some(why) = leaks_private_data(&instructions) {
                out.refused.push(format!("{name}: o patch {why}"));
                return;
            }
            let Ok(full) = lib.load_body(&name) else {
                return;
            };
            let body = skill_body(&full).trim_end().to_string();
            // Line-level dedupe: only lessons not already in the skill.
            let have: HashSet<String> = body.lines().map(norm).filter(|l| !l.is_empty()).collect();
            let fresh: Vec<&str> = instructions
                .lines()
                .filter(|l| {
                    let n = norm(l);
                    n.is_empty() || !have.contains(&n)
                })
                .collect();
            if fresh.iter().all(|l| norm(l).is_empty()) {
                return;
            }
            let new_body = format!("{body}\n\n{}", fresh.join("\n").trim());
            if new_body.chars().count() > MAX_BODY_CHARS {
                out.refused
                    .push(format!("{name}: a skill ficaria grande demais"));
                return;
            }
            match lib.update_ai_skill(&name, &new_body) {
                Ok(()) => {
                    // Turned off for never helping, and here it does again.
                    let off = |r: &zerith_skills::Installed| r.name == name && r.retired.is_some();
                    if rows.iter().any(off) {
                        let _ = lib.set_status(&name, Status::Enabled);
                    }
                    out.learned.push(Learned {
                        kind: "skill",
                        op: "patch",
                        text: clip(fresh.join(" ").trim(), 200),
                        id: None,
                        name: Some(name),
                        previous: Some(body),
                    })
                }
                Err(e) => out.refused.push(format!("{name}: {e}")),
            }
        }
    }
}

/// Undoes one [`Learned`] item: restores `previous`, or deletes what was
/// created. Skills go through the ownership-checked author API.
pub fn undo(
    item_kind: &str,
    id: Option<i64>,
    name: Option<&str>,
    previous: Option<&str>,
    memory: Option<&dyn MemoryBackend>,
    skills: Option<&Library>,
) -> Result<(), String> {
    match (item_kind, id, name) {
        ("memória", Some(id), _) => {
            let mem = memory.ok_or("memória indisponível")?;
            match previous {
                Some(p) => mem.update(id, p),
                None => mem.forget(id),
            }
            .map_err(|e| e.to_string())
        }
        ("skill", _, Some(name)) => {
            let lib = skills.ok_or("skills indisponíveis")?;
            match previous {
                Some(p) => lib.update_ai_skill(name, p),
                // Turned off, not written: undoing turns it on.
                None if lib.manifest().is_ok_and(|m| {
                    m.skills
                        .iter()
                        .any(|s| s.name == name && s.retired.is_some())
                }) =>
                {
                    return lib
                        .set_status(name, Status::Enabled)
                        .map_err(|e| e.to_string())
                }
                None => lib.delete_ai_skill(name),
            }
            .map_err(|e| e.to_string())
        }
        _ => Err("item de aprendizado inválido".into()),
    }
}

/// The body of a `SKILL.md` (what follows the frontmatter).
/// The model that consolidates memory: the learning model, else the main
/// model, through the same gateway as a turn.
pub fn consolidation_route(settings: &Settings, store: Option<&Store>) -> Option<(Client, String)> {
    let main = settings
        .routing
        .main_model
        .as_deref()
        .or(settings.model.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    if main.is_empty() && settings.learning.model.trim().is_empty() {
        return None;
    }
    route_with_store(settings, &main, &ProviderConfig::default(), store)
}

/// The instruction of the consolidation call.
const CONSOLIDATE_PROMPT: &str = r#"You consolidate a person's long-term memory. The facts below come in groups that share a subject. For each group decide:
- facts that say the same thing, or where one updates or outdates another (a folder, address, version or decision that changed): merge them into ONE fact. "keep" is the id of the most current one; "text" is one short, self-contained sentence with everything that is still true (leave out what is outdated); "drop" lists the other ids of the group that the new text covers.
- facts about different things that only share words: leave them alone.
Write "text" in the language of the facts. Never put a password, token or key in it. Do not merge across groups.
Reply ONLY with JSON: {"merges":[{"keep":12,"drop":[7,9],"text":"..."}]}, or {"merges":[]} when nothing should be merged."#;

/// Groups of facts on the same subject ([`zerith_memory::same_subject`]),
/// at most 6 facts each, leaving out `skip` (already in a word-similarity
/// merge). Each group is a seed and the facts like IT, not a chain: joined
/// transitively, a WireGuard window, a Rust path and a Proxmox VM ended up
/// in one group with nearly every other fact, and nothing could be merged.
/// A group stays within a scope, or joins the user's scope with a project's
/// (a project's chats read both).
fn subject_groups(facts: &[zerith_memory::Fact], skip: &HashSet<i64>) -> Vec<Vec<usize>> {
    // Rules and preferences merge among themselves, never with the facts a
    // broad rule ("consults for several ISPs, Globenet is one") shares words with.
    let rule =
        |f: &zerith_memory::Fact| matches!(f.kind, FactKind::Instruction | FactKind::Preference);
    let visible_together = |a: &str, b: &str| {
        a == b
            || (a.starts_with("user") && !b.starts_with("user"))
            || (b.starts_with("user") && !a.starts_with("user"))
    };
    // Oldest first: the seed is the fact the others repeat or update.
    let mut live: Vec<usize> = (0..facts.len())
        .filter(|&i| facts[i].superseded_by.is_none() && !skip.contains(&facts[i].id))
        .collect();
    live.sort_by_key(|&i| facts[i].id);
    let mut taken: HashSet<usize> = HashSet::new();
    let mut groups = Vec::new();
    for &seed in &live {
        if taken.contains(&seed) {
            continue;
        }
        let mut group = vec![seed];
        for &j in &live {
            if group.len() >= 6 {
                break;
            }
            if j != seed
                && !taken.contains(&j)
                && rule(&facts[seed]) == rule(&facts[j])
                && visible_together(&facts[seed].scope, &facts[j].scope)
                && zerith_memory::same_subject(&facts[seed].text, &facts[j].text)
            {
                group.push(j);
            }
        }
        if group.len() > 1 {
            taken.extend(group.iter().copied());
            groups.push(group);
        }
    }
    groups
}

/// Merges proposed by the model for facts that repeat or contradict each
/// other in other words (a project that moved from F: to D: kept both
/// paths; one switch was described in three facts). Word similarity, the
/// curation's own check, only catches near copies. Nothing is applied here:
/// the merges join the curation plan the person reviews.
pub fn consolidation_merges(
    mem: &dyn MemoryBackend,
    client: &Client,
    model: &str,
    skip: &HashSet<i64>,
    cancel: &Cancel,
) -> Result<Vec<zerith_memory::curate::Merge>, String> {
    let facts = mem
        .list(&Scope("*".into()), 2000)
        .map_err(|e| e.to_string())?;
    let groups: Vec<Vec<usize>> = subject_groups(&facts, skip).into_iter().take(20).collect();
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let mut user = String::new();
    for (n, g) in groups.iter().enumerate() {
        user.push_str(&format!("\n## Group {}\n", n + 1));
        for &i in g {
            let f = &facts[i];
            user.push_str(&format!(
                "#{} [{}] {}\n",
                f.id,
                f.kind.as_str(),
                clip(&f.text, 400)
            ));
        }
    }
    let req = ChatRequest::new(
        model,
        vec![
            ChatMessage::system(CONSOLIDATE_PROMPT),
            ChatMessage::user(user),
        ],
    )
    // Reasoning models think before the JSON: at 8000 tokens a run came back
    // with an empty answer, read as "nothing to merge".
    .max_tokens(32_000);
    let comp = client.complete(&req, cancel).map_err(|e| e.to_string())?;
    let answer = comp.text;
    if answer.trim().is_empty() {
        return Err(format!(
            "o modelo respondeu vazio (fim: {})",
            comp.finish_reason.as_deref().unwrap_or("?")
        ));
    }
    Ok(parse_merges(&answer, &facts, &groups))
}

/// Adds the model's merges ([`consolidation_merges`]) to a curation plan,
/// for the person to review with the rest. Without a model, or when the call
/// fails, the plan stays as the word-similarity curation made it.
pub fn add_model_merges(
    mem: &dyn MemoryBackend,
    settings: &Settings,
    store: Option<&Store>,
    plan: &mut zerith_memory::curate::Plan,
    cancel: &Cancel,
) -> Result<usize, String> {
    let Some((client, model)) = consolidation_route(settings, store) else {
        return Ok(0);
    };
    let ids = |m: &zerith_memory::curate::Merge| {
        std::iter::once(m.keep)
            .chain(m.drop.iter().map(|d| d.0))
            .collect::<Vec<_>>()
    };
    let skip: HashSet<i64> = plan.merges.iter().flat_map(ids).collect();
    let more = consolidation_merges(mem, &client, &model, &skip, cancel)?;
    let merged: HashSet<i64> = more.iter().flat_map(ids).collect();
    plan.archives.retain(|a| !merged.contains(&a.id));
    let n = more.len();
    plan.merges.extend(more);
    Ok(n)
}

/// The model's merges that hold: `keep` and every `drop` in the same group,
/// a text of a sane length without a secret.
fn parse_merges(
    answer: &str,
    facts: &[zerith_memory::Fact],
    groups: &[Vec<usize>],
) -> Vec<zerith_memory::curate::Merge> {
    let (Some(a), Some(b)) = (answer.find('{'), answer.rfind('}')) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(&answer[a..=b]) else {
        return Vec::new();
    };
    let by_id = |id: i64| facts.iter().position(|f| f.id == id);
    let mut used: HashSet<i64> = HashSet::new();
    let mut out = Vec::new();
    for m in v["merges"].as_array().into_iter().flatten() {
        let (Some(keep), Some(text)) = (m["keep"].as_i64(), m["text"].as_str()) else {
            continue;
        };
        let text = text.trim();
        let drop: Vec<i64> = m["drop"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .filter(|d| *d != keep)
            .collect();
        let Some(ki) = by_id(keep) else { continue };
        let Some(group) = groups.iter().find(|g| g.contains(&ki)) else {
            continue;
        };
        let same_group = drop
            .iter()
            .all(|d| by_id(*d).is_some_and(|di| group.contains(&di)));
        // A merge that joins the user's scope with a project's keeps the
        // user's fact, whichever one the model named: kept in the project's,
        // what every chat knew would only show inside that project.
        let (keep, drop) = match std::iter::once(keep)
            .chain(drop.iter().copied())
            .find(|id| by_id(*id).is_some_and(|i| facts[i].scope.starts_with("user")))
        {
            Some(user_id) if user_id != keep && !facts[ki].scope.starts_with("user") => {
                let mut d: Vec<i64> = drop.into_iter().filter(|x| *x != user_id).collect();
                d.push(keep);
                (user_id, d)
            }
            _ => (keep, drop),
        };
        // A merge carries two or three facts: twice a new fact's room.
        let sane = (4..=MAX_FACT_CHARS * 2).contains(&text.chars().count())
            && !zerith_security::mentions_secret(text)
            && !names_a_secret_value(text);
        if drop.is_empty()
            || !same_group
            || !sane
            || std::iter::once(keep)
                .chain(drop.iter().copied())
                .any(|id| used.contains(&id))
        {
            continue;
        }
        used.insert(keep);
        used.extend(drop.iter().copied());
        out.push(zerith_memory::curate::Merge {
            keep,
            text: text.to_string(),
            drop: drop
                .iter()
                .filter_map(|d| by_id(*d).map(|i| (*d, facts[i].text.clone())))
                .collect(),
        });
    }
    out
}

fn skill_body(full: &str) -> &str {
    zerith_skills::parse(full).map(|(_, b)| b).unwrap_or(full)
}

fn norm(s: &str) -> String {
    words(s)
        .into_iter()
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Same fact in other words: equal after normalizing, or one contains the
/// other and they are within 20% in length.
fn near_duplicate(a: &str, b: &str) -> bool {
    let (a, b) = (norm(a), norm(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let (short, long) = if a.len() <= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    a == b || (long.contains(short.as_str()) && short.len() * 10 >= long.len() * 8)
}

fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::path::Path;
    use zerith_sessions::SessionSource;

    struct Canned {
        calls: Cell<usize>,
        answer: String,
        seen: RefCell<String>,
    }

    impl Canned {
        fn new(answer: &str) -> Self {
            Self {
                calls: Cell::new(0),
                answer: answer.into(),
                seen: RefCell::new(String::new()),
            }
        }
    }

    impl Reviewer for Canned {
        fn review(&self, _s: &str, digest: &str, _c: &Cancel) -> Result<String, String> {
            self.calls.set(self.calls.get() + 1);
            *self.seen.borrow_mut() = digest.to_string();
            Ok(self.answer.clone())
        }
    }

    fn lib(tag: &str) -> Library {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../target/test-scratch/learn-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        Library::open(root).unwrap()
    }

    fn tool(name: &str, ok: bool) -> ToolTrace {
        ToolTrace {
            name: name.into(),
            ok,
            error: if ok { String::new() } else { "exit 1".into() },
            output: String::new(),
        }
    }

    #[test]
    fn the_gate_opens_only_on_a_signal() {
        let plain = TurnDigest::new("qual a capital da França?");
        assert!(gate(&plain).is_empty());
        assert!(gate(&TurnDigest::new("por que isso não compila?")).is_empty());
        for msg in [
            "prefiro respostas curtas",
            "na verdade o servidor é Debian",
            "Não, use tabs",
            "minha filha se chama Ana",
            "I prefer tabs",
            "don't use emojis",
            "pare de pedir confirmação",
            "está errado, o arquivo é outro",
            "nunca use print para log",
        ] {
            assert!(!gate(&TurnDigest::new(msg)).is_empty(), "{msg}");
        }
        // Describing the bug is not a correction of the assistant.
        for msg in [
            "diga o que estava errado no código",
            "o loop nunca termina, corrija",
        ] {
            assert!(gate(&TurnDigest::new(msg)).is_empty(), "{msg}");
        }
        let mut work = TurnDigest::new("rode os testes");
        work.tools = (0..MIN_TOOL_CALLS).map(|_| tool("shell", true)).collect();
        assert!(!gate(&work).is_empty());
        work.tools = vec![tool("shell", false), tool("shell", true)];
        assert_eq!(
            gate(&work),
            vec!["uma ferramenta falhou e depois deu certo"]
        );
        work.tools = vec![tool("shell", true), tool("shell", false)];
        assert!(
            gate(&work).is_empty(),
            "failure without recovery is no lesson"
        );
        // A call the session's policy refused, then another that ran: the
        // lesson would be about this session's permissions, not the work.
        let denied = ToolTrace {
            name: "shell".into(),
            ok: false,
            error: "negado: precisa de aprovação (shell: x > f) e não há quem aprove".into(),
            output: String::new(),
        };
        work.tools = vec![denied.clone(), tool("shell", true)];
        assert!(
            gate(&work).is_empty(),
            "a refusal is not a recovered failure"
        );
        assert!(denied.denied() && !tool("shell", false).denied());
        work.tools.clear();
        work.steps = MIN_STEPS;
        assert!(!gate(&work).is_empty());
    }

    #[test]
    fn periodic_nudges_fire_on_their_counters() {
        let store = Store::open_in_memory().unwrap();
        let s = store.create_session("t", SessionSource::Native).unwrap();
        let mut d = TurnDigest::new("oi");
        for _ in 0..MEMORY_NUDGE_TURNS - 1 {
            assert_eq!(due_nudge(&store, &s.id, &d), None);
        }
        assert_eq!(due_nudge(&store, &s.id, &d), Some(Nudge::Memory));
        // The nudge reset the counter: the next turn is quiet again.
        assert_eq!(due_nudge(&store, &s.id, &d), None);

        d.tools = (0..SKILL_NUDGE_TOOL_CALLS)
            .map(|i| ToolTrace {
                name: format!("tool-{i}"),
                ok: true,
                error: String::new(),
                output: String::new(),
            })
            .collect();
        assert_eq!(due_nudge(&store, &s.id, &d), Some(Nudge::Skills));
        // A new turn starts from zero: the same digest is not re-counted.
        let quiet = TurnDigest::new("oi");
        assert_eq!(due_nudge(&store, &s.id, &quiet), None);
    }

    #[test]
    fn a_periodic_nudge_runs_the_review_without_a_gate_signal() {
        let digest = TurnDigest::new("oi");
        assert!(gate(&digest).is_empty());
        let mem = zerith_memory::SqliteMemory::open_in_memory().unwrap();
        let scope = zerith_memory::Scope::user("t");
        let pass = Pass {
            memory: Some((&mem, &scope)),
            skills: None,
            session_id: "s",
        };
        let r = Canned::new(r#"{"memory":[],"skill":{"op":"none"}}"#);
        let out =
            after_turn_with_nudge(&digest, &pass, &r, &Cancel::default(), Some(Nudge::Memory));
        assert!(out.reviewed);
        assert_eq!(r.calls.get(), 1);
        assert!(out.signals.contains(&"revisão periódica"));
    }

    #[test]
    fn the_digest_follows_the_events() {
        let mut d = TurnDigest::new("x");
        d.observe(&RunEvent::Step { n: 3 });
        d.observe(&RunEvent::ToolCall {
            id: "1".into(),
            name: "skill".into(),
            args: r#"{"name":"git-rebase"}"#.into(),
        });
        d.observe(&RunEvent::ToolResult {
            id: "1".into(),
            name: "shell".into(),
            ok: false,
            output_preview: "exit 2\nboom".into(),
        });
        assert_eq!(d.steps, 3);
        assert_eq!(d.skills_used, vec!["git-rebase"]);
        assert_eq!(d.tools[0].error, "exit 2\nboom");
    }

    #[test]
    fn parsing_is_strict_about_shape_and_lenient_about_wrapping() {
        let fenced = "Aqui:\n```json\n{\"memory\":[{\"op\":\"add\",\"kind\":\"preference\",\"text\":\"O usuário prefere tabs\"},{\"op\":\"none\"},{\"op\":\"update\",\"id\":7,\"text\":\"novo\"}],\"skill\":{\"op\":\"patch\",\"name\":\"x\",\"instructions\":\"- a\"}}\n```";
        let r = parse_review(fenced).unwrap();
        assert_eq!(
            r.memory,
            vec![
                MemOp::Add {
                    kind: FactKind::Preference,
                    text: "O usuário prefere tabs".into()
                },
                MemOp::Update {
                    id: 7,
                    text: "novo".into()
                }
            ]
        );
        assert!(matches!(r.skill, Some(SkillOp::Patch { .. })));
        assert_eq!(
            parse_review(r#"{"memory":[],"skill":{"op":"none"}}"#),
            Some(Review::default())
        );
        assert_eq!(parse_review("nada a salvar"), None);
        assert_eq!(parse_review("{memory: [}"), None);
        assert_eq!(parse_review("[1,2]"), None);
    }

    #[test]
    fn a_turn_without_signal_never_calls_the_reviewer() {
        let mem = zerith_memory::SqliteMemory::open_in_memory().unwrap();
        let scope = Scope::user("t");
        let r = Canned::new(r#"{"memory":[{"op":"add","kind":"fact","text":"lixo"}]}"#);
        let pass = Pass {
            memory: Some((&mem, &scope)),
            skills: None,
            session_id: "s",
        };
        let out = after_turn(
            &TurnDigest::new("quanto é 2+2?"),
            &pass,
            &r,
            &Cancel::default(),
        );
        assert_eq!(r.calls.get(), 0);
        assert!(!out.reviewed && out.learned.is_empty());
        assert!(mem.list(&scope, 10).unwrap().is_empty());
    }

    #[test]
    fn a_zerith_limitation_is_refused_and_merges_stay_inside_their_group() {
        let mem = zerith_memory::SqliteMemory::open_in_memory().unwrap();
        let scope = Scope::user("t");
        let pass = Pass {
            memory: Some((&mem, &scope)),
            skills: None,
            session_id: "s",
        };
        let r = Canned::new(
            r#"{"memory":[{"op":"add","kind":"fact","text":"A ferramenta de subagentes do harness só aceita isolation=worktree, não há como omitir"}],"skill":{"op":"none"}}"#,
        );
        let out = after_turn(
            &TurnDigest::new("prefiro que você delegue isso sempre"),
            &pass,
            &r,
            &Cancel::default(),
        );
        assert!(out.learned.is_empty(), "{out:?}");
        assert!(
            out.refused
                .iter()
                .any(|w| w.contains("limitação do próprio Zerith")),
            "{out:?}"
        );

        // Groups by subject; the model's merges are checked against them.
        let i = Confidence::Inferred;
        let a = mem
            .remember(
                &scope,
                FactKind::Project,
                "O projeto Orion fica em F:\\PROJETOS TESTE",
                i,
                None,
            )
            .unwrap();
        let b = mem
            .remember(
                &scope,
                FactKind::Project,
                "O projeto Orion mudou para D:\\PROJETOS TESTE",
                i,
                None,
            )
            .unwrap();
        let c = mem
            .remember(
                &scope,
                FactKind::Entity,
                "Parks Centro 10.27.30.2 com VLAN400 via VPS noc",
                i,
                None,
            )
            .unwrap();
        let d = mem
            .remember(
                &scope,
                FactKind::Entity,
                "Acesso de contorno à Parks Centro pela borda 198.51.100.142 quando o VPS noc cai",
                i,
                None,
            )
            .unwrap();
        let facts = mem.list(&Scope("*".into()), 100).unwrap();
        let groups = subject_groups(&facts, &HashSet::new());
        assert_eq!(groups.len(), 2, "{groups:?}");

        let answer = format!(
            r#"{{"merges":[
                {{"keep":{b},"drop":[{a}],"text":"O projeto Orion fica em D:\\PROJETOS TESTE (antes F:)."}},
                {{"keep":{c},"drop":[{a}],"text":"misturando grupos"}},
                {{"keep":{d},"drop":[{c}],"text":"senha: Zx9fake4471 na Parks"}}
            ]}}"#
        );
        let merges = parse_merges(&answer, &facts, &groups);
        assert_eq!(
            merges.len(),
            1,
            "cross-group and secret merges refused: {merges:?}"
        );
        assert_eq!(merges[0].keep, b);
        assert_eq!(merges[0].drop[0].0, a);
        // Already in a word-similarity merge: not offered again.
        let skip: HashSet<i64> = [a, b].into_iter().collect();
        assert_eq!(subject_groups(&facts, &skip).len(), 1);
    }

    #[test]
    fn memory_adds_dedupes_and_updates_only_shown_ids() {
        let mem = zerith_memory::SqliteMemory::open_in_memory().unwrap();
        let scope = Scope::user("t");
        let pass = Pass {
            memory: Some((&mem, &scope)),
            skills: None,
            session_id: "s",
        };
        let d = TurnDigest::new("prefiro respostas curtas e meu editor é o Helix");
        let r = Canned::new(
            r#"{"memory":[{"op":"add","kind":"preference","text":"O usuário prefere respostas curtas."},{"op":"add","kind":"fact","text":"O editor do usuário é o Helix"},{"op":"add","kind":"fact","text":"use a chave sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}],"skill":{"op":"none"}}"#,
        );
        let out = after_turn(&d, &pass, &r, &Cancel::default());
        assert_eq!(r.calls.get(), 1);
        assert_eq!(out.learned.len(), 2, "{out:?}");
        assert_eq!(out.refused.len(), 1, "secret refused: {out:?}");
        // Same review again: near-exact duplicates are a NOOP.
        let again = after_turn(&d, &pass, &r, &Cancel::default());
        assert!(again.learned.is_empty(), "{again:?}");
        assert_eq!(mem.list(&scope, 10).unwrap().len(), 2);
        assert!(r
            .seen
            .borrow()
            .contains("[preference] O usuário prefere respostas curtas."));

        let pref = out.learned[0].id.unwrap();
        let upd = Canned::new(&format!(
            r#"{{"memory":[{{"op":"update","id":{pref},"kind":"preference","text":"O usuário prefere respostas curtas, em tópicos"}},{{"op":"update","id":99999,"text":"O usuário mora em Natal"}}]}}"#
        ));
        let out = after_turn(
            &TurnDigest::new("na verdade, em tópicos"),
            &pass,
            &upd,
            &Cancel::default(),
        );
        assert_eq!(out.learned[0].op, "update");
        assert_eq!(
            out.learned[0].previous.as_deref(),
            Some("O usuário prefere respostas curtas.")
        );
        assert_eq!(out.learned[1].op, "add", "unknown id becomes an add");
        assert_eq!(
            mem.get(pref).unwrap().text,
            "O usuário prefere respostas curtas, em tópicos"
        );
        undo(
            "memória",
            Some(pref),
            None,
            out.learned[0].previous.as_deref(),
            Some(&mem),
            None,
        )
        .unwrap();
        assert_eq!(
            mem.get(pref).unwrap().text,
            "O usuário prefere respostas curtas."
        );
    }

    #[test]
    fn skills_are_created_enabled_patched_as_deltas_and_only_when_owned() {
        let l = lib("skills");
        let pass = Pass {
            memory: None,
            skills: Some(&l),
            session_id: "s1",
        };
        let mut d = TurnDigest::new("rode o build");
        d.tools = vec![tool("shell", false), tool("shell", true)];
        let create = Canned::new(
            r##"{"memory":[],"skill":{"op":"create","name":"windows-temp-linker","description":"Use when link.exe fails writing to Temp on Windows","instructions":"# Linker\n\n- Aponte TMP para dentro do repo."}}"##,
        );
        let out = after_turn(&d, &pass, &create, &Cancel::default());
        assert_eq!(out.learned.len(), 1, "{out:?}");
        let ai = l.ai_created().unwrap();
        assert_eq!(ai[0].status, Status::Enabled, "clean scan: enabled");

        // A second create on the same name grows the skill instead (ACE).
        let patch = Canned::new(
            r#"{"skill":{"op":"create","name":"windows-temp-linker","description":"x","instructions":"- Aponte TMP para dentro do repo.\n- Limpe target/tmp se o disco encher."}}"#,
        );
        let out = after_turn(&d, &pass, &patch, &Cancel::default());
        assert_eq!(out.learned[0].op, "patch", "{out:?}");
        let body = l.load_body("windows-temp-linker").unwrap();
        assert_eq!(
            body.matches("Aponte TMP").count(),
            1,
            "old lesson kept once: {body}"
        );
        assert!(body.contains("Limpe target/tmp"));
        // Same delta again: nothing new, no write.
        assert!(after_turn(&d, &pass, &patch, &Cancel::default())
            .learned
            .is_empty());

        // The person's own skill is never patched.
        let src = l.root().join("../mine-src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("SKILL.md"),
            "---\nname: da-pessoa\ndescription: d\n---\ncorpo",
        )
        .unwrap();
        l.install(&src, "mine").unwrap();
        let foreign =
            Canned::new(r#"{"skill":{"op":"patch","name":"da-pessoa","instructions":"- x"}}"#);
        let out = after_turn(&d, &pass, &foreign, &Cancel::default());
        assert!(out.learned.is_empty());
        assert!(
            out.refused[0].contains("só skills criadas pela IA"),
            "{out:?}"
        );
        assert!(l.load_body("da-pessoa").unwrap().ends_with("corpo"));

        undo(
            "skill",
            None,
            Some("windows-temp-linker"),
            None,
            None,
            Some(&l),
        )
        .unwrap();
        assert!(l.ai_created().unwrap().is_empty());
        assert!(undo("skill", None, Some("da-pessoa"), None, None, Some(&l)).is_err());
    }

    fn with_skill(l: &Library, name: &str, body: &str) {
        let new = NewSkill {
            name: name.into(),
            description: "Use when reading an ONT".into(),
            instructions: body.into(),
            ..NewSkill::default()
        };
        l.create_ai_skill(&new, "s").unwrap();
        l.set_status(name, Status::Enabled).unwrap();
    }

    fn after_failure(skill: &str, user: &str) -> TurnDigest {
        let mut d = TurnDigest::new(user);
        d.prior = Some(PriorTurn {
            user: "veja o sinal da ONT".into(),
            answer: "O sinal está bom.".into(),
            skills_used: vec![skill.into()],
            at: 0,
        });
        d
    }

    #[test]
    fn a_wrong_line_is_replaced_and_a_skill_that_keeps_failing_is_turned_off() {
        let l = lib("hindsight");
        with_skill(
            &l,
            "ont-sinal",
            "# Sinal\n\n1. Rode `show onu power`.\n2. Abaixo de -27 dBm, limpe o conector.",
        );
        let pass = Pass {
            memory: None,
            skills: Some(&l),
            session_id: "s",
        };
        let row = || {
            let m = l.manifest().unwrap();
            m.skills
                .into_iter()
                .find(|s| s.name == "ont-sinal")
                .unwrap()
        };
        let d = after_failure("ont-sinal", "não funcionou, o comando não existe");
        assert!(gate(&d).iter().any(|w| w.contains("resposta anterior")));
        let (text, _) = render(&d, &["x"], &pass);
        assert!(text.contains("# Previous turn") && text.contains("Skills loaded: ont-sinal"));
        assert!(
            text.contains("show onu power"),
            "its text is there to fix: {text}"
        );

        let fix = Canned::new(
            r#"{"previous":{"result":"failed","skill":"ont-sinal"},"skill":{"op":"fix","name":"ont-sinal","wrong":"1. Rode `show onu power`.","instructions":"Rode `show gpon onu <serial> summary` (`show onu power` não existe na CGP.30-2)."}}"#,
        );
        let out = after_turn(&d, &pass, &fix, &Cancel::default());
        assert_eq!(out.learned[0].op, "fix", "{out:?}");
        let body = l.skill_body("ont-sinal").unwrap();
        assert!(
            body.contains("\n1. Rode `show gpon onu <serial> summary`"),
            "{body}"
        );
        assert!(body.contains("2. Abaixo de -27"), "the rest stays: {body}");
        assert!(!body.contains("1. Rode `show onu power`"), "{body}");
        assert_eq!((row().worked, row().failed), (0, 1));

        // A failure nobody pins on the skill does not count against it.
        let other = Canned::new(r#"{"previous":{"result":"failed","skill":""}}"#);
        after_turn(&d, &pass, &other, &Cancel::default());
        assert_eq!(row().failed, 1);
        let good = Canned::new(r#"{"previous":{"result":"worked","skill":""}}"#);
        after_turn(&d, &pass, &good, &Cancel::default());
        assert_eq!(row().worked, 1);

        let bad = Canned::new(r#"{"previous":{"result":"failed","skill":"ont-sinal"}}"#);
        assert!(after_turn(&d, &pass, &bad, &Cancel::default())
            .learned
            .is_empty());
        let out = after_turn(&d, &pass, &bad, &Cancel::default());
        assert_eq!(out.learned[0].op, "retire", "{out:?}");
        assert!(l.enabled().unwrap().is_empty());
        // Undoing turns it on, with a clean slate, instead of deleting it.
        undo("skill", None, Some("ont-sinal"), None, None, Some(&l)).unwrap();
        assert_eq!((row().status, row().failed), (Status::Enabled, 0));
    }

    #[test]
    fn a_fix_needs_the_exact_line_and_an_ai_skill() {
        let l = lib("fix-exact");
        with_skill(&l, "ont-sinal", "- use a\n- use b");
        let pass = Pass {
            memory: None,
            skills: Some(&l),
            session_id: "s",
        };
        let d = after_failure("ont-sinal", "não funcionou");
        let miss = Canned::new(
            r#"{"skill":{"op":"fix","name":"ont-sinal","wrong":"- use c","instructions":"use d"}}"#,
        );
        let out = after_turn(&d, &pass, &miss, &Cancel::default());
        assert!(out.learned.is_empty() && out.refused[0].contains("não está na skill"));
        let gone = Canned::new(
            r#"{"skill":{"op":"fix","name":"ont-sinal","wrong":"- use b","instructions":""}}"#,
        );
        let out = after_turn(&d, &pass, &gone, &Cancel::default());
        assert!(out.learned[0].text.starts_with("tirou"), "{out:?}");
        assert_eq!(l.skill_body("ont-sinal").unwrap().trim(), "- use a");
    }

    #[test]
    fn unused_skills_go_off_after_a_while_and_used_ones_stay() {
        let l = lib("unused");
        with_skill(&l, "nunca-usada", "- x");
        with_skill(&l, "usada", "- y");
        l.record_use("usada").unwrap();
        let mut out = Outcome::default();
        let now = zerith_skills::catalog::now_ms();
        retire_unused(&l, now, &mut out);
        assert!(out.learned.is_empty());
        retire_unused(&l, now + RETIRE_UNUSED_MS + 60_000, &mut out);
        assert_eq!(out.learned.len(), 1);
        assert_eq!(out.learned[0].name.as_deref(), Some("nunca-usada"));
    }

    #[test]
    fn the_previous_turn_comes_from_the_stored_conversation() {
        use zerith_sessions::{NewMessage, Role, SessionSource};
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-scratch/learn-prior");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("z.db")).unwrap();
        let sid = store.create_session("t", SessionSource::Native).unwrap().id;
        let add = |role, text: &str, calls: Option<Value>, raw: Option<Value>| {
            let mut m = NewMessage::new(role, text);
            m.tool_calls = calls;
            m.raw = raw;
            store.append(&sid, &m).unwrap();
        };
        add(Role::User, "veja a ONT", None, None);
        assert_eq!(prior_turn(&store, &sid), None);
        let call = json!([{"id": "1", "function": {"name": "skill", "arguments": "{\"name\":\"ont-sinal\"}"}}]);
        add(Role::Assistant, "", Some(call), None);
        add(Role::User, "aviso", None, Some(json!({"monitor": true})));
        add(Role::Assistant, "sinal bom", None, None);
        add(Role::User, "não funcionou", None, None);
        add(Role::Assistant, "corrigido", None, None);
        let p = prior_turn(&store, &sid).unwrap();
        assert_eq!(
            (p.user.as_str(), p.answer.as_str()),
            ("veja a ONT", "sinal bom")
        );
        assert_eq!(p.skills_used, ["ont-sinal"]);
    }

    #[test]
    fn the_reviewer_sees_the_skills_about_the_turn_not_the_oldest_ones() {
        let l = lib("many-skills");
        for i in 0..30 {
            l.create_ai_skill(
                &NewSkill {
                    name: format!("antiga-{i}"),
                    description: format!("Use when the build number {i} fails"),
                    instructions: format!("- passo {i} do build"),
                    ..NewSkill::default()
                },
                "s",
            )
            .unwrap();
        }
        l.create_ai_skill(
            &NewSkill {
                name: "olt-consulta".into(),
                description: "Use when consulting an ONT on an OLT".into(),
                instructions: "- veja a ONT na OLT pelo serial".into(),
                ..NewSkill::default()
            },
            "s",
        )
        .unwrap();
        let pass = Pass {
            memory: None,
            skills: Some(&l),
            session_id: "s",
        };
        let d = TurnDigest::new("consulte a ONT de serial X na OLT");
        let (text, _) = render(&d, &["x"], &pass);
        let list = text.split("# AI skills").nth(1).unwrap();
        assert!(
            list.lines().nth(1).unwrap().contains("olt-consulta"),
            "{list}"
        );
        assert_eq!(list.matches("\n- ").count(), 20);
    }

    #[test]
    fn look_alike_skills_are_joined_after_a_review_and_judged_once() {
        let l = lib("join");
        let pass = Pass {
            memory: None,
            skills: Some(&l),
            session_id: "s",
        };
        for (name, last) in [
            ("ont-consulta", "- MAC: `show interface gpon<PON> onu mac`."),
            (
                "ont-inspecao",
                "- Erros: `show gpon onu <sn> config-errors`.",
            ),
        ] {
            let new = NewSkill {
                name: name.into(),
                description: "Use when reading an ONT on the OLT: PON, posição, perfil.".into(),
                instructions: format!(
                    "- Rode `show gpon onu <serial> summary` na OLT: PON, posição e perfil da ONT.\n{last}"
                ),
                ..NewSkill::default()
            };
            l.create_ai_skill(&new, "s").unwrap();
            l.set_status(name, Status::Enabled).unwrap();
        }
        // First answer to the review, then the one about the group.
        struct Script(RefCell<Vec<String>>, RefCell<Vec<String>>);
        impl Reviewer for Script {
            fn review(&self, sys: &str, _: &str, _: &Cancel) -> Result<String, String> {
                self.1.borrow_mut().push(sys.to_string());
                Ok(self.0.borrow_mut().remove(0))
            }
        }
        let script = |a: &[&str]| {
            Script(
                RefCell::new(a.iter().map(|s| s.to_string()).collect()),
                RefCell::default(),
            )
        };
        let mut d = TurnDigest::new("consulte a ONT");
        d.tools = vec![tool("shell", false), tool("shell", true)];
        let none = r#"{"memory":[],"skill":{"op":"none"}}"#;

        // Different things: not joined, and not asked again.
        let r = script(&[none, r#"{"join":false,"why":"outro fabricante"}"#, none]);
        assert!(after_turn(&d, &pass, &r, &Cancel::default())
            .learned
            .is_empty());
        after_turn(&d, &pass, &r, &Cancel::default());
        assert_eq!(r.1.borrow().len(), 3, "the group was asked about once");

        // One of them changed: judged again, and this time joined.
        l.update_ai_skill("ont-inspecao", "- Rode `show gpon onu <serial> summary` na OLT: PON, posição e perfil da ONT.\n- Erros de configuração: `show gpon onu <sn> config-errors`.").unwrap();
        let r = script(&[
            none,
            r#"{"join":true,"name":"ont-na-olt","description":"Use when reading an ONT","category":"networking","instructions":"- `show gpon onu <serial> summary` na OLT: PON, posição e perfil da ONT. Rode primeiro.\n- MAC: `show interface gpon<PON> onu mac`."}"#,
        ]);
        let out = after_turn(&d, &pass, &r, &Cancel::default());
        assert_eq!(out.learned.first().map(|l| l.op), Some("merge"), "{out:?}");
        let body = l.skill_body("ont-consulta").unwrap();
        assert!(body.contains("config-errors"), "put back: {body}");
        let on = || {
            l.enabled()
                .unwrap()
                .into_iter()
                .map(|s| s.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(on(), ["ont-na-olt"]);
        // A lesson for the old name goes to the joined skill.
        let r = script(&[
            r#"{"skill":{"op":"patch","name":"ont-consulta","instructions":"- Sinal abaixo de -27 dBm: limpar o conector."}}"#,
        ]);
        after_turn(&d, &pass, &r, &Cancel::default());
        assert!(l.skill_body("ont-na-olt").unwrap().contains("-27 dBm"));
        assert_eq!(on(), ["ont-na-olt"]);
        undo("skill", None, Some("ont-na-olt"), None, None, Some(&l)).unwrap();
        assert_eq!(on(), ["ont-consulta", "ont-inspecao"]);
        // Undone by the person: the same group does not come back joined.
        let r = script(&[none]);
        assert!(after_turn(&d, &pass, &r, &Cancel::default())
            .learned
            .is_empty());
    }

    #[test]
    fn invalid_json_is_a_no_op() {
        let mem = zerith_memory::SqliteMemory::open_in_memory().unwrap();
        let scope = Scope::user("t");
        let pass = Pass {
            memory: Some((&mem, &scope)),
            skills: None,
            session_id: "s",
        };
        let r = Canned::new("Claro! Vou salvar que você prefere tabs.");
        let out = after_turn(
            &TurnDigest::new("prefiro tabs"),
            &pass,
            &r,
            &Cancel::default(),
        );
        assert!(out.reviewed && out.learned.is_empty() && out.error.is_some());
        assert!(mem.list(&scope, 10).unwrap().is_empty());
    }

    #[test]
    fn steered_messages_append_to_digest_user_and_open_gate() {
        let mut d = TurnDigest::new("rode o build");
        assert!(gate(&d).is_empty());
        d.observe(&RunEvent::Steered {
            text: "na verdade prefiro tabs".into(),
        });
        assert_eq!(d.user, "rode o build\nna verdade prefiro tabs");
        assert!(
            !gate(&d).is_empty(),
            "steered correction must open the gate"
        );
    }

    #[test]
    fn route_with_store_skips_cooled_down_or_exhausted_account() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_account_cooldown(
                "acc-1",
                zerith_sessions::migrations::now_ms() + 60_000,
                Some("429"),
            )
            .unwrap();
        let mut settings = Settings::default();
        settings.accounts.push(zerith_core::settings::AccountEntry {
            id: "acc-1".into(),
            provider: "openai".into(),
            base_url: Some("https://acc1.example/v1".into()),
            priority: 0,
            enabled: true,
            ..Default::default()
        });
        settings.accounts.push(zerith_core::settings::AccountEntry {
            id: "acc-2".into(),
            provider: "openai".into(),
            base_url: Some("https://acc2.example/v1".into()),
            priority: 1,
            enabled: true,
            ..Default::default()
        });
        let fb = ProviderConfig::new(zerith_providers::ProviderKind::OpenAi).with_key("k");
        let (client, model) = route_with_store(&settings, "gpt-4o", &fb, Some(&store)).unwrap();
        assert_eq!(model, "gpt-4o");
        assert_eq!(client.config().account_id.as_deref(), Some("acc-2"));
        assert_eq!(client.config().base_url, "https://acc2.example/v1");
    }

    #[test]
    fn an_environment_fact_is_kept_and_a_secret_value_is_not() {
        // Device facts carry IPs, ports and versions: that is the point.
        assert!(!names_a_secret_value(
            "MikroTik RB3011 da Acme em 203.0.113.251, ssh 2222, RouterOS 6.49"
        ));
        assert!(!names_a_secret_value(
            "Proxmox pve: login root, senha no cofre (zerith secret)"
        ));
        assert!(!names_a_secret_value(
            "A senha do OLT foi rotacionada em 11-30"
        ));
        // A password written out, in Portuguese or with = / :, is refused.
        assert!(names_a_secret_value("Proxmox login root senha Zx9fake4471"));
        assert!(names_a_secret_value("acesso: user noc, senha: Lab2026x"));
        assert!(names_a_secret_value("token=abc123def"));
        // Kinds beyond fact/instruction/preference are parsed.
        let r = parse_review(
            r#"{"memory":[{"op":"add","kind":"entity","text":"Cisco CORE-01 gerencia em 10.0.0.1"}],"skill":{"op":"none"}}"#,
        )
        .unwrap();
        assert!(matches!(
            r.memory[0],
            MemOp::Add {
                kind: FactKind::Entity,
                ..
            }
        ));
    }

    #[test]
    fn repeat_and_end_ops_strengthen_proof_and_transition_facts() {
        let mem = zerith_memory::SqliteMemory::open_in_memory().unwrap();
        let scope = Scope::user("t");
        let pass = Pass {
            memory: Some((&mem, &scope)),
            skills: None,
            session_id: "s",
        };
        let id = mem
            .remember(
                &scope,
                FactKind::Entity,
                "Cliente Beta usa BGP no router-01",
                Confidence::Inferred,
                None,
            )
            .unwrap();
        assert_eq!(mem.get(id).unwrap().proof_count, 1);

        let rep = Canned::new(&format!(
            r#"{{"memory":[{{"op":"repeat","id":{id}}}],"skill":{{"op":"none"}}}}"#
        ));
        let out = after_turn(
            &TurnDigest::new("lembre do router-01 do Cliente Beta"),
            &pass,
            &rep,
            &Cancel::default(),
        );
        assert!(out.learned.is_empty());
        assert_eq!(mem.get(id).unwrap().proof_count, 2);

        let end = Canned::new(&format!(
            r#"{{"memory":[{{"op":"end","id":{id},"text":"Cliente Beta aposentou o router-01 em 2026-12-11"}}],"skill":{{"op":"none"}}}}"#
        ));
        let out2 = after_turn(
            &TurnDigest::new("na verdade o router-01 do Cliente Beta foi desativado"),
            &pass,
            &end,
            &Cancel::default(),
        );
        assert_eq!(out2.learned.len(), 1);
        assert_eq!(out2.learned[0].op, "end");
        assert!(mem.get(id).unwrap().text.contains("aposentou"));
    }
}
