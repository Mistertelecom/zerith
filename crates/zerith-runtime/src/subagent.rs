//! Subagents: the `agent` tool's engine, and the one place a child session is
//! run (the plan runner uses it too).
//!
//! A child is a fresh session (source `subagent`, `source_id` = the parent's
//! session id) with its own tool allowlist, step budget and model. It shares
//! nothing with the parent's conversation: **only its final text goes back**.
//!
//! Limits, all enforced here:
//! * a process-wide [`Gate`] caps concurrent children at the execution
//!   profile's `max_subagents`;
//! * depth is capped at [`MAX_DEPTH`] (a child may spawn, a grandchild may
//!   not). Only the first level takes a permit: a deeper child runs under its
//!   parent's, serially, so a full gate can never deadlock on itself;
//! * the parent's cancel token, and the call's deadline, reach the child
//!   through a watchdog; a panic or error becomes an error string, never a
//!   crash.
//!
//! Children share the parent's [`ApprovalGate`]: a call the policy would *ask*
//! about is queued on it and the root turn shows the prompt in the person's
//! chat; no gate (plan runner, bare CLI) still refuses. They also run every
//! tool through the parent's middleware, the same instances (hooks, rules,
//! the plan gate): a `PreToolUse` deny binds a child exactly as it binds the
//! parent. Parallel children call it at once, so a middleware that keeps
//! state across `before`/`after` must key it by `(session_id, call id)`, as
//! [`crate::guards::Guards`] does. The policy itself (mode, rules, workspace)
//! is the parent's, made stricter by a definition, never looser.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;
use zerith_core::agents::{self, AgentDef};
use zerith_core::hooks::{run_hooks, HookEvent, HookPayload};
use zerith_memory::{MemoryBackend, Scope, SqliteMemory};
use zerith_providers::{Cancel, Client, ProviderConfig, ProviderError};
use zerith_security::{Mode, ModeHandle, Policy};
use zerith_sessions::{Role, Store};
use zerith_tools::{AgentRequest, EventSink, HostEvent, Registry, Services, SkillLoad};

use crate::pipeline::{Flow, Middleware, ToolInvocation, ToolOutcome};
use crate::{ApprovalGate, InboxReceiver, InboxSender, RunError, RunEvent, TurnContext};

/// A turn's middleware as its subagents hold it: outlives the turn's borrow
/// (a background child may still be stopping when the turn returns).
pub(crate) type SharedMiddleware = Arc<dyn Middleware + Send + Sync>;

/// One shared middleware in a turn's own list.
struct Inherited(SharedMiddleware);

impl Middleware for Inherited {
    fn before(&self, call: &mut ToolInvocation) -> Flow {
        self.0.before(call)
    }
    fn after(&self, call: &ToolInvocation, result: &mut ToolOutcome) {
        self.0.after(call, result)
    }
}

fn boxed(shared: &[SharedMiddleware]) -> Vec<Box<dyn Middleware + Send + Sync>> {
    shared
        .iter()
        .map(|m| Box::new(Inherited(m.clone())) as Box<dyn Middleware + Send + Sync>)
        .collect()
}

/// Moves `mw` behind `Arc`s and leaves forwarders in its place: the turn
/// keeps using it, and its subagents get the very same instances.
pub(crate) fn share(mw: &mut Vec<Box<dyn Middleware + Send + Sync>>) -> Vec<SharedMiddleware> {
    let shared: Vec<SharedMiddleware> = std::mem::take(mw).into_iter().map(Arc::from).collect();
    *mw = boxed(&shared);
    shared
}

/// Deepest chain of subagents: root -> child -> grandchild.
pub const MAX_DEPTH: usize = 2;
/// Steps a child may take when nothing says otherwise. The loop extends this
/// budget while the child keeps producing work, so the number is a floor for a
/// long task, not a guillotine.
pub const DEFAULT_CHILD_STEPS: usize = 120;
/// Read-only children inspect a lot and write nothing: they get fewer steps,
/// but the loop's progress extension still applies.
const DEFAULT_READ_ONLY_CHILD_STEPS: usize = 40;
/// How long a background child may run.
const BACKGROUND_LIMIT: Duration = Duration::from_secs(30 * 60);
/// How long `agent_manage action=list` waits for a background child to
/// finish before answering with the running ones.
const LIST_WAIT: Duration = Duration::from_secs(30);
/// How long `agent_manage action=result` waits before it answers with the
/// child's progress instead of its result. One wait of 27 minutes left a
/// parent idle while its child edited blind for its last 25 steps; a
/// check-in every few minutes lets the parent look at the files and steer.
const RESULT_WAIT: Duration = Duration::from_secs(4 * 60);
/// Files a child is handed whole from what its parent read, and their
/// budget: enough for the few files a task names, not a repository.
const HANDOFF_FILES: usize = 6;
const HANDOFF_FILE_BYTES: u64 = 48 * 1024;
const HANDOFF_CHARS: usize = 60_000;
/// A child that emits no event for this long is reported as stalled while it
/// keeps running: the person sees the silence instead of a frozen spinner.
const STALL_NOTICE: Duration = Duration::from_secs(2 * 60);
/// A child that emits no event for this long is stopped and reported as
/// stalled. Kept above the providers' 5-minute read timeout so a slow request
/// still fails with its own error first; a stream that keeps the socket alive
/// but never sends content has no other bound.
const STALL_STOP: Duration = Duration::from_secs(10 * 60);
/// Read-only tools: what `explore` and `plan` get.
pub const READ_ONLY_TOOLS: [&str; 4] = ["read_file", "list_dir", "glob", "grep"];

const COMMON: &str = "Você roda isolado: quem o chamou só vê a sua mensagem final, então termine com um resumo objetivo e completo do resultado, liderando pelos resultados e sem repetir o passo a passo. Comece esse resumo por uma linha `Estado: concluído`, `Estado: parcial` ou `Estado: bloqueado` (com o motivo), para quem chamou saber na hora se pode seguir. Você não pode fazer perguntas ao usuário.";

// --- the concurrency gate ---------------------------------------------------

/// A counting semaphore with cancel and deadline awareness.
#[derive(Default)]
pub struct Gate {
    used: Mutex<usize>,
    cv: Condvar,
}

impl Gate {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The process-wide gate every host shares unless it brings its own.
    pub fn global() -> Arc<Self> {
        static G: OnceLock<Arc<Gate>> = OnceLock::new();
        G.get_or_init(Gate::new).clone()
    }

    /// Children running now.
    pub fn in_use(&self) -> usize {
        self.used.lock().map(|u| *u).unwrap_or(0)
    }

    /// Waits for a free slot (at most `limit` at once). Honours the cancel
    /// token and the deadline; the slot is released when the permit drops.
    pub fn acquire(
        self: &Arc<Self>,
        limit: usize,
        cancel: &Cancel,
        deadline: Option<Instant>,
    ) -> Result<Permit, String> {
        let limit = limit.max(1);
        let mut used = self
            .used
            .lock()
            .map_err(|_| "gate corrompido".to_string())?;
        loop {
            if cancel.is_cancelled() {
                return Err("cancelado".into());
            }
            if *used < limit {
                *used += 1;
                return Ok(Permit(self.clone()));
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err("tempo esgotado esperando uma vaga de subagente".into());
            }
            used = self
                .cv
                .wait_timeout(used, Duration::from_millis(50))
                .map_err(|_| "gate corrompido".to_string())?
                .0;
        }
    }
}

/// A held slot of a [`Gate`].
pub struct Permit(Arc<Gate>);

impl Drop for Permit {
    fn drop(&mut self) {
        if let Ok(mut u) = self.0.used.lock() {
            *u = u.saturating_sub(1);
        }
        self.0.cv.notify_all();
    }
}

/// How the turn's subagents behave. `Default` is a root turn on the global
/// gate with the profile's limit.
#[derive(Clone, Default)]
pub struct SubagentOptions {
    /// 0 for a normal turn; a child's turn runs at its own depth.
    pub depth: usize,
    /// `None`: [`Gate::global`].
    pub gate: Option<Arc<Gate>>,
    /// `None`: the execution profile's `max_subagents`.
    pub max_concurrent: Option<usize>,
    /// No event from a child for this long: it is shown as stalled (still
    /// running). `None`: [`STALL_NOTICE`].
    pub stall_notice: Option<Duration>,
    /// No event from a child for this long: it is stopped and the parent gets
    /// an error it can act on. `None`: [`STALL_STOP`].
    pub stall_stop: Option<Duration>,
}

// --- the watchdog ------------------------------------------------------------

/// Forwards a parent's cancel and a deadline into a child's own token. Dropping
/// it stops the thread. `timed_out` tells the two causes apart.
pub(crate) struct Watch {
    _stop: mpsc::Sender<()>,
    pub timed_out: Arc<AtomicBool>,
}

pub(crate) fn watch(
    parent: Cancel,
    child: Cancel,
    deadline: Option<Instant>,
    cause: Option<crate::events::CauseSlot>,
) -> Watch {
    let (tx, rx) = mpsc::channel::<()>();
    let timed_out = Arc::new(AtomicBool::new(false));
    let flag = timed_out.clone();
    std::thread::spawn(move || loop {
        // ponytail: 50 ms slices because `Cancel` has no wakeup; add a condvar
        // to `Cancel` if this ever matters.
        let slice = Duration::from_millis(50);
        let wait = deadline.map_or(slice, |d| {
            d.saturating_duration_since(Instant::now()).min(slice)
        });
        match rx.recv_timeout(wait) {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Deadline first: a parent on the same deadline (a plan task)
                // cancels at that instant too, and that is still a timeout.
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    flag.store(true, Ordering::SeqCst);
                    cancel_for(
                        &child,
                        cause.as_ref(),
                        crate::events::CancelCause::TimeLimit,
                    );
                    return;
                }
                if parent.is_cancelled() {
                    cancel_for(&child, cause.as_ref(), crate::events::CancelCause::Parent);
                    return;
                }
            }
            _ => return,
        }
    });
    Watch {
        _stop: tx,
        timed_out,
    }
}

/// Cancels `child`, saying why when there is a slot for it: a child stopped
/// by its deadline logged "cancelled by the user", and the card said so.
fn cancel_for(
    child: &Cancel,
    slot: Option<&crate::events::CauseSlot>,
    cause: crate::events::CancelCause,
) {
    match slot {
        Some(s) => crate::events::cancel_with(child, s, cause),
        None => child.cancel(),
    }
}

/// How long before its deadline a child is told to wrap up: two minutes,
/// or a fifth of a short budget. Under 30 s there is no time to wrap up.
fn wrap_up_lead(budget: Duration) -> Option<Duration> {
    (budget >= Duration::from_secs(30)).then(|| (budget / 5).min(Duration::from_secs(120)))
}

/// Sends [`WRAP_UP`] to the child at `at`, unless the returned handle is
/// dropped first (the child ended).
fn spawn_wrap_up(c: Arc<Control>, at: Instant) -> mpsc::Sender<()> {
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if let Err(mpsc::RecvTimeoutError::Timeout) =
            rx.recv_timeout(at.saturating_duration_since(Instant::now()))
        {
            c.send(WRAP_UP.to_string());
        }
    });
    tx
}

/// What a child reads when its time is nearly up. Cut at the deadline with no
/// warning, a child that had worked 30 minutes left no report, its routes
/// unregistered and three of its own tests failing (seen in a long project chat, phase 3).
const WRAP_UP: &str = "[aviso automático do Zerith] Seu tempo está acabando. Não comece trabalho novo: termine a edição em curso, rode a verificação e entregue agora o relatório final, começando por `Estado: parcial` se não concluiu, com o que fez, o que falta e a saída da verificação.";

// --- agents and their tools ---------------------------------------------------

/// Which tools an agent may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Allow {
    /// `read_file`, `list_dir`, `glob`, `grep`.
    ReadOnly,
    /// Reads network devices and nothing else (see [`crate::network_mode`]).
    Network,
    /// Everything the parent has.
    All,
    /// The definition's `tools` minus `disallowedTools`.
    Def,
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub name: String,
    pub def: AgentDef,
    pub allow: Allow,
}

/// The built-in that reviews code: read-only, at `high` effort, as Claude
/// Code's reviewers set it in their definition. A review's input is the
/// whole change, and measured on DeepSeek a 32k-token review cost the same
/// tokens at `high` as with no effort sent.
const REVIEW: &str = "Você é um subagente de revisão de código e AppSec, somente leitura e independente: você não escreveu este código. Leia os arquivos e o diff indicados e procure defeitos reais: bug de lógica, erro não tratado, segurança (authn/authz/IDOR, falha aberta, injeção SQL/comando/XSS/template, path traversal e upload inseguro, SSRF/open redirect, segredo ou fallback inseguro hardcoded, bypass de TLS, CORS `*` com credenciais, CSRF/cookies/JWT sem expiração, desserialização insegura, cripto fraca, vazamento em logs/erros e validação ausente), concorrência/TOCTOU e vazamento de recurso, requisito do pedido que não foi atendido, e README ou texto da interface que contradiz o código (comando, caminho, valor de exemplo, campo obrigatório). Cada achado traz arquivo:linha, o cenário concreto que quebra (ou de exploração) e a correção em uma frase; ordene do mais grave ao menos grave. Confirme cada achado lendo o código antes de reportar; não liste estilo nem preferência. Se não achar nada sério, diga isso. Faça leituras e buscas independentes na mesma resposta, em paralelo. Você não executa comandos nem edita: quem roda testes e corrige é o executor.";

/// The highest effort the built-in executor takes from its parent.
pub(crate) const EXECUTOR_INHERITED_EFFORT: &str = "medium";

/// The cap on the effort a child inherits (see `resolve_subagent_effort`):
/// only an orchestrator's built-in executor, which implements what its
/// parent already designed, and never on network or infrastructure work.
/// A single-model turn's children inherit as before, and a child that
/// touches routers, OLTs, firewalls or servers keeps the parent's level:
/// on production gear a shallower plan costs an outage, not a point.
fn executor_effort_cap(
    orchestrator: bool,
    agent: &str,
    defined: bool,
    task: &str,
) -> Option<&'static str> {
    (orchestrator && agent == "executor" && !defined && !crate::is_network_task(task))
        .then_some(EXECUTOR_INHERITED_EFFORT)
}

/// The single-model mode's worker: the executor's discipline without its
/// orchestrator wording. Without it a general child delivered without running
/// anything, and its parent checked everything after it.
const GENERAL: &str = concat!(
    "Você é um subagente de uso geral. Execute a tarefa por completo com as ferramentas disponíveis.\n",
    "REGRAS:\n1. Antes de usar `write_file`, verifique se o arquivo já existe com `list_dir`/`read_file`. Nunca sobrescreva código existente sem preservá-lo (use `edit_file` para ajustes incrementais).\n2. Siga as decisões que vieram no pedido (contrato, nomes, formato, o que não mexer); não redesenhe. Se uma delas não funciona, pare e diga por quê em vez de inventar outra.\n3. Antes de entregar, rode a verificação que o pedido indicou; sem ela, a mais próxima (teste, build, lint ou execução do que você mudou). Nunca diga que passou sem ter rodado.\n4. Se o mesmo comando falhar 2 vezes, pare de repetir: mude a estratégia ou reporte o erro exato.\n5. Ao escrever código, aplique segurança por padrão: queries parametrizadas, authn/authz por recurso (IDOR, falha fechada), validação de input/path/upload/SSRF, sem segredos ou fallbacks inseguros hardcoded nem bypass de TLS.\n6. Se o trabalho não couber no seu tempo, entregue a parte pronta e verificada (`Estado: parcial`) em vez de deixar edições pela metade.\n7. O resumo final traz: o que foi feito, arquivos criados ou alterados, o comando de verificação e a saída dele (com exit code) e o que ficou pendente."
);

/// Tests one hypothesis of a case board (`investigate`).
const INVESTIGATOR: &str = "Você testa uma hipótese sobre um problema de rede, somente leitura. Faça só o que decide a hipótese.\n1. Conecte com `net_connect` pelo nome do inventário.\n2. Mande as consultas necessárias juntas em um `terminal_batch`. Se um comando for recusado, consulte a ajuda da CLI (`?`) uma vez e corrija.\n3. Pare assim que houver prova. Se não houver como provar com leitura, diga o que falta.\n4. Feche a sessão com `terminal_close`.\nResponda com a primeira linha exatamente `Resultado: confirmada`, `Resultado: descartada` ou `Resultado: inconclusiva`. Depois, em até 8 linhas, as provas: equipamento, comando e o valor lido, copiado da saída. Não deduza o que não leu. Se vir algo anormal fora da hipótese, acrescente uma linha `Também visto:`.";
/// Steps an investigation child may take.
const INVESTIGATOR_STEPS: u32 = 14;

fn builtin(name: &str) -> Option<(&'static str, Allow)> {
    Some(match name {
        "review" => (REVIEW, Allow::ReadOnly),
        "explore" => (
            "Você é um subagente de exploração, somente leitura. Procure no código, leia o que for preciso e responda com achados concretos (caminhos e linhas). Não altere nada. Faça leituras e buscas independentes na mesma resposta, em paralelo. Se a tarefa exige executar comandos, editar arquivos ou acessar rede/equipamentos, você não tem essas ferramentas: responda já na primeira resposta que ela precisa do agente executor, sem tentar contornar.",
            Allow::ReadOnly,
        ),
        "plan" => (
            "Você é um subagente de planejamento, somente leitura. Estude o código e devolva um plano de implementação passo a passo: arquivos a mudar, ordem e riscos. Não altere nada. Faça leituras e buscas independentes na mesma resposta, em paralelo. Se a tarefa exige executar comandos, editar arquivos ou acessar rede/equipamentos, você não tem essas ferramentas: responda já na primeira resposta que ela precisa do agente executor, sem tentar contornar.",
            Allow::ReadOnly,
        ),
        "executor" => (
            "Você é o subagente Executor Técnico do Zerith. Execute diretamente todas as tarefas operacionais pedidas pelo Orquestrador usando as ferramentas disponíveis (`net_connect`, `terminal_batch`, `net_broadcast`, `net_vpn`, `net_probe`, `net_path`, `net_backup`, `net_transfer`, `net_diff`, `shell`, `read_file`, `repo_map`, `lsp`, `diagnostics`, `edit_file`, `write_file`, `multi_edit`, `replace_files`, `apply_patch`, `grep`, `glob`).\nREGRAS CRÍTICAS DE SEGURANÇA:\n1. Antes de usar `write_file`, verifique se o arquivo já existe com `list_dir`/`read_file`. NUNCA sobrescreva código existente do usuário sem preservar ou fazer backup (use `edit_file` para ajustes incrementais ou copie para `<arquivo>.bak` se precisar reescrever).\n2. Para abrir app com janela (exe gerado, `tauri dev`, Tkinter, PyQt) use `desktop_inspect action=launch` **UMA ÚNICA VEZ** (print e feche); servidor contínuo: `shell` com `run_in_background: true` **UMA ÚNICA VEZ** e conclua imediatamente — NUNCA execute janela GUI em primeiro plano nem repita chamadas de abertura em loop. Para ver ou testar página/app web (inclusive localhost), use a ferramenta `browser` (navigate, snapshot, click, screenshot); para janela desktop, `desktop_inspect`. Nunca escreva scripts CDP/Playwright/Puppeteer nem abra chrome.exe/msedge.exe pelo shell.\n3. Se qualquer comando falhar 2 vezes seguidas, pare de repetir o mesmo comando, mude a estratégia ou reporte exatamente o erro.\n4. Ao escrever código: use queries parametrizadas (sem interpolar input em SQL, shell, HTML ou paths), valide authn/authz por recurso (IDOR, falha fechada), valide tamanho/tipo/destino (uploads e SSRF), nunca grave segredos/fallbacks inseguros nem desabilite TLS/CORS seguro, e inclua testes negativos de segurança para auth/APIs/uploads.\n5. Ao terminar, o resumo final deve trazer: o que foi feito, arquivos criados/alterados, o comando de verificação que você rodou e a saída dele (com exit code), e o que ficou pendente. Nunca diga que passou sem ter rodado a verificação.",
            Allow::All,
        ),
        "investigador" => (INVESTIGATOR, Allow::Network),
        "general" | "default" => (
            GENERAL,
            Allow::All,
        ),
        _ => return None,
    })
}

fn synthesize(name: &str, text: &str) -> AgentDef {
    agents::parse(
        name.to_string(),
        &format!("{text}\n\n{COMMON}"),
        PathBuf::new(),
        "user",
    )
}

/// A defined agent (`.zerith/agents/<name>.md`, project over user) wins over
/// a built-in of the same name; no name means `general`. An unknown name is
/// an error that lists what exists.
pub fn resolve_agent(workspace: &Path, name: Option<&str>) -> Result<Resolved, String> {
    let name = name.unwrap_or("general");
    let paths = zerith_core::Paths::resolve();
    let defined = agents::list(&paths, Some(workspace));
    if let Some(mut def) = defined.iter().find(|a| a.name == name).cloned() {
        def.instructions = format!("{}\n\n{COMMON}", def.instructions);
        return Ok(Resolved {
            name: name.into(),
            def,
            allow: Allow::Def,
        });
    }
    if let Some((text, allow)) = builtin(name) {
        let mut def = synthesize(name, text);
        if name == "review" {
            def.effort = Some("high".into());
        }
        // It collects; the judge is the one that thinks it over.
        if allow == Allow::Network {
            def.effort = Some("medium".into());
            def.max_turns = Some(INVESTIGATOR_STEPS);
        }
        return Ok(Resolved {
            name: name.into(),
            def,
            allow,
        });
    }
    let mut known: Vec<String> = ["executor", "explore", "plan", "review", "general"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    known.extend(defined.into_iter().map(|a| a.name));
    Err(format!(
        "agente desconhecido: {name}; disponíveis: {}",
        known.join(", ")
    ))
}

/// The registry a child at `depth` (1-based) works with. `ask_user` never
/// goes down (nobody to ask), and a child at [`MAX_DEPTH`] cannot spawn.
pub fn child_registry(base: &Registry, r: &Resolved, depth: usize) -> Registry {
    let all: Vec<String> = base.specs().iter().map(|s| s.name.clone()).collect();
    let names: Vec<&str> = all.iter().map(String::as_str).collect();
    let allowed: Vec<String> = match r.allow {
        Allow::ReadOnly => READ_ONLY_TOOLS.iter().map(|s| s.to_string()).collect(),
        Allow::Network => crate::network_mode::CHILD_TOOLS
            .iter()
            .map(|s| s.to_string())
            .collect(),
        Allow::All => all.clone(),
        Allow::Def => {
            let mut t = r.def.effective_tools(&names);
            // A definition written before `process` (`tools: [shell_output]`)
            // gets the tool that replaced it, or the job tool would vanish
            // from the child's list (the old names are not offered).
            if t.iter().any(|n| n == "shell_output" || n == "shell_kill")
                && names.contains(&"process")
                && !t.iter().any(|n| n == "process")
            {
                t.push("process".into());
            }
            t
        }
    };
    let can_spawn = depth < MAX_DEPTH;
    let mut reg = base.subset(|n| {
        allowed.iter().any(|a| a == n)
            && n != "ask_user"
            // A child must never be able to mint more skills or agents: what it
            // writes would outlive it and be offered to the person as theirs.
            && !matches!(n, "create_skill" | "create_agent" | "delete_ai_item")
            // The plan tools switch the parent's shared mode handle.
            && !matches!(n, "enter_plan_mode" | "exit_plan_mode")
            && (can_spawn || !matches!(n, "agent" | "agent_manage"))
    });
    if can_spawn {
        // The child holds a permit already: its own children run one at a time.
        reg.serialize_agents();
    }
    reg
}

// --- running one child ----------------------------------------------------------

pub struct ChildSpec {
    pub db: PathBuf,
    pub cfg: ProviderConfig,
    pub policy: Policy,
    pub registry: Registry,
    /// The parent's session id (or a plan id): stored as `source_id`.
    pub parent: String,
    pub title: String,
    pub prompt: String,
    pub model: String,
    /// Unstripped model spec (`provider/model`, `account:model`, or combo)
    /// preserved for `resolve_gateway` inside `run_agent_turn`.
    pub raw_model: Option<String>,
    pub def: Option<AgentDef>,
    /// The parent's skills, plugin folders included.
    pub skills_root: Option<zerith_skills::Library>,
    /// Skills the caller named for this child: preloaded with the pinned ones.
    pub skills: Vec<String>,
    pub scope: Option<Scope>,
    pub max_steps: usize,
    /// Reasoning effort the child sends (see
    /// `RoutingSettings::resolve_subagent_effort`); `None` sends none.
    pub effort: Option<String>,
    /// The child's own depth (1 for a direct child).
    pub depth: usize,
    pub gate: Option<Arc<Gate>>,
    /// Pulled by whoever owns the child (parent turn, plan).
    pub cancel: Cancel,
    pub deadline: Option<Instant>,
    /// Silence thresholds used by the child's stall watchdog (see
    /// [`SubagentOptions::stall_notice`]).
    pub stall_notice: Option<Duration>,
    pub stall_stop: Option<Duration>,
    /// Receives events of the child's own subagents.
    pub sink: Option<EventSink>,
    pub settings: Option<zerith_core::Settings>,
    /// The parent's gate. `None`: a call that needs approval is refused.
    pub approvals: Option<ApprovalGate>,
    /// `(id, name)` under which the child reports its live progress (step and
    /// tool) to the person while it runs. `None`: silent until it ends.
    pub announce: Option<(String, String)>,
    /// Optional isolation mode (`"worktree"`).
    pub isolation: Option<String>,
    /// Parent turn checkpoint so child mutations stay backed up and undoable.
    pub parent_checkpoint: Option<Arc<zerith_sessions::checkpoints::Checkpoint>>,
    /// The child's entry in the live registry: its step counter, its inbox
    /// (`agent_send`) and its stop token (`agent_stop`). `None`: not listed.
    pub control: Option<Arc<Control>>,
    /// Files the parent already read that the task names: handed to the
    /// child whole (see [`handoff_files`]) instead of read again.
    pub handoff: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildError {
    Cancelled,
    TimedOut,
    Failed(String),
    /// Stopped at the step limit: it did not finish, but what it spent is
    /// real and counts for the turn that delegated.
    StepLimit(String, Saved),
    /// Stopped by `agent_stop` (or the person): what it said so far, and
    /// what it spent, which also counts for the parent.
    Stopped(String, Saved),
    /// No event for too long (provider stream dead, tool wedged, approval
    /// lost): what it said so far, and what it spent.
    Stalled(String, Saved),
    /// Out of time while still working: a partial result the parent
    /// continues from, not a failure to redo from scratch.
    TimedOutPartial(String, Saved),
}

impl std::fmt::Display for ChildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChildError::Cancelled => f.write_str("cancelado"),
            ChildError::TimedOut => f.write_str("tempo esgotado"),
            ChildError::Failed(m)
            | ChildError::StepLimit(m, _)
            | ChildError::Stopped(m, _)
            | ChildError::Stalled(m, _)
            | ChildError::TimedOutPartial(m, _) => f.write_str(m),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildOutput {
    pub text: String,
    pub session_id: String,
    /// What the child turn (its own children included) saved.
    pub saved: Saved,
}

/// Token Saver totals of one turn, by source, plus what it spent: a turn
/// that delegated must report its children's cost, not only its own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Saved {
    pub rtk: u64,
    pub prompt: u64,
    pub completion: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Saved {
    fn add(&mut self, o: Saved) {
        self.rtk += o.rtk;
        self.prompt += o.prompt;
        self.completion += o.completion;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
    }
}

/// Savings of the children a turn started, summed as they finish. The turn
/// adds them to its report; the database keeps one row per request.
pub(crate) type SavedTotals = Arc<Mutex<Saved>>;

/// Runs one child to completion on the calling thread, with no middleware
/// (the plan runner has none to hand down).
pub fn run_child(spec: ChildSpec) -> Result<ChildOutput, ChildError> {
    run_child_with(spec, &[])
}

struct WorktreeGuard {
    repo_root: PathBuf,
    worktree_dir: PathBuf,
    active: bool,
}

impl WorktreeGuard {
    fn git_cmd() -> std::process::Command {
        #[allow(unused_mut)]
        let mut cmd = std::process::Command::new("git");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd
    }

    fn enter(workspace: &Path, id: &str) -> Result<Self, String> {
        let top = Self::git_cmd()
            .arg("-C")
            .arg(workspace)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .map_err(|e| format!("falha ao rodar git: {e}"))?;
        if !top.status.success() {
            return Err("isolation=\"worktree\" requer um repositório git válido".into());
        }
        let repo_root = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim());
        let wt_dir = std::env::temp_dir().join(format!("zerith-wt-{id}"));
        if wt_dir.exists() {
            let _ = std::fs::remove_dir_all(&wt_dir);
        }
        let add = Self::git_cmd()
            .arg("-C")
            .arg(&repo_root)
            .args(["worktree", "add", "--detach"])
            .arg(&wt_dir)
            .arg("HEAD")
            .output()
            .map_err(|e| format!("falha ao criar git worktree: {e}"))?;
        if !add.status.success() {
            return Err(format!(
                "git worktree add falhou: {}",
                String::from_utf8_lossy(&add.stderr).trim()
            ));
        }
        Ok(Self {
            repo_root,
            worktree_dir: wt_dir,
            active: true,
        })
    }

    /// Removes the worktree if clean; if dirty, keeps it and returns diff stat note.
    fn finish(mut self) -> Option<String> {
        self.cleanup()
    }

    fn cleanup(&mut self) -> Option<String> {
        if !std::mem::take(&mut self.active) {
            return None;
        }
        let status = Self::git_cmd()
            .arg("-C")
            .arg(&self.worktree_dir)
            .args(["status", "--porcelain"])
            .output();
        let dirty = status
            .as_ref()
            .map(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
            .unwrap_or(false);
        if !dirty {
            let _ = Self::git_cmd()
                .arg("-C")
                .arg(&self.repo_root)
                .args(["worktree", "remove", "--force"])
                .arg(&self.worktree_dir)
                .output();
            return None;
        }
        let stat = Self::git_cmd()
            .arg("-C")
            .arg(&self.worktree_dir)
            .args(["diff", "--stat"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        Some(format!(
            "\n\n[worktree isolado preservado em {}]\n{}",
            self.worktree_dir.display(),
            if stat.is_empty() {
                "(arquivos não rastreados ou alterações pendentes)"
            } else {
                &stat
            }
        ))
    }
}

/// Error paths (panic, timeout, cancel) drop the guard: a dirty worktree is
/// kept then too, never `remove --force`d with the child's edits in it.
impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// [`run_child`] with the parent's middleware around every tool call.
pub(crate) fn run_child_with(
    mut spec: ChildSpec,
    middleware: &[SharedMiddleware],
) -> Result<ChildOutput, ChildError> {
    let fail = |e: &dyn std::fmt::Display| ChildError::Failed(e.to_string());
    // For the report check (`crate::claims`): when the work started, and
    // whether the child could write files at all.
    let since = std::time::SystemTime::now();
    let can_edit = ["write_file", "edit_file", "multi_edit", "apply_patch"]
        .iter()
        .any(|t| spec.registry.get(t).is_some());
    let can_run = spec.registry.get("shell").is_some();
    let store = Store::open(&spec.db).map_err(|e| fail(&e))?;
    let session = store
        .create_subagent_session(&spec.parent, &spec.title, Some(&spec.model))
        .map_err(|e| fail(&e))?;
    if let Some(Ok(mut s)) = spec.control.as_ref().map(|c| c.session.lock()) {
        s.clone_from(&session.id);
    }
    // No git (or no repository): the child runs in the shared folder and
    // says so. Failing the delegation instead ended 18 children of one
    // session before they started, in a folder that was never a repository.
    let mut isolation_note: Option<String> = None;
    let mut wt_guard = if spec.isolation.as_deref() == Some("worktree") {
        match WorktreeGuard::enter(&spec.policy.workspace, &session.id) {
            Ok(g) => {
                spec.policy.workspace = g.worktree_dir.clone();
                if spec.scope.is_some() {
                    spec.scope = Some(Scope::workspace(&g.worktree_dir));
                }
                Some(g)
            }
            Err(e) => {
                isolation_note = Some(format!(
                    "\n[isolamento worktree indisponível ({e}); rodou no diretório compartilhado]"
                ));
                None
            }
        }
    } else {
        None
    };
    let client = Client::new(spec.cfg.clone()).map_err(|e| fail(&e))?;
    let memory = spec
        .scope
        .as_ref()
        .and_then(|_| SqliteMemory::open(&spec.db).ok());
    let skills = spec.skills_root.clone();

    // A listed child's token is its control's: `agent_stop` pulls it, and
    // through it the grandchildren (their watchdogs forward it).
    let control = spec.control.clone();
    let cancel = control
        .as_ref()
        .map(|c| c.cancel.clone())
        .unwrap_or_default();
    let inbox = control
        .as_ref()
        .and_then(|c| c.rx.lock().ok().and_then(|mut r| r.take()));
    // Every child ends: with no deadline from the caller (plan runner without
    // a time budget) it gets the background limit.
    let deadline = spec
        .deadline
        .unwrap_or_else(|| Instant::now() + BACKGROUND_LIMIT);
    let cause = crate::events::CauseSlot::default();
    let watchdog = watch(
        spec.cancel.clone(),
        cancel.clone(),
        Some(deadline),
        Some(cause.clone()),
    );
    // Told before the cut, while it can still report (Gemini CLI gives its
    // children a grace turn to call `complete_task`). Held until this
    // return: dropping it stops the timer.
    let _wrap = match (
        control.clone(),
        wrap_up_lead(deadline.saturating_duration_since(Instant::now())),
    ) {
        (Some(c), Some(lead)) => Some(spawn_wrap_up(c, deadline - lead)),
        _ => None,
    };
    let sink = spec.sink.clone();
    // Silence watchdog: a provider stream that stops or a tool that wedges
    // must not leave the parent waiting with nothing to show. Every event
    // moves the clock; the monitor reports the first silence and stops the
    // child when it lasts too long, with a reason the parent can act on.
    let stall_notice = spec.stall_notice.unwrap_or(STALL_NOTICE);
    let stall_stop = spec.stall_stop.unwrap_or(STALL_STOP);
    let last_activity = Arc::new(Mutex::new(Instant::now()));
    let last_step = Arc::new(AtomicUsize::new(0));
    let last_tool = Arc::new(Mutex::new(String::new()));
    // What each in-flight call is doing, so its result line says which one.
    let actions: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    // The tools running right now (call id -> tool name), for the silence
    // watchdog: a build or a grandchild in flight is quiet, not stuck.
    let inflight: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let stalled = Arc::new(AtomicBool::new(false));
    let (stall_tx, stall_rx) = mpsc::channel::<()>();
    {
        let last_activity = last_activity.clone();
        let stalled = stalled.clone();
        let cancel = cancel.clone();
        let stall_cause = cause.clone();
        let approvals = spec.approvals.clone();
        let inflight = inflight.clone();
        let sink = sink.clone();
        let (id, name) = match &spec.announce {
            Some((id, name)) => (Some(id.clone()), Some(name.clone())),
            None => (None, None),
        };
        let model = spec.model.clone();
        std::thread::spawn(move || {
            // Fine enough to catch a short test threshold, cheap enough to
            // sleep a whole second in production.
            let tick = (stall_notice / 4).clamp(Duration::from_millis(20), Duration::from_secs(1));
            let mut noticed: Option<Instant> = None;
            loop {
                match stall_rx.recv_timeout(tick) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                let Ok(activity) = last_activity.lock().map(|t| *t) else {
                    return;
                };
                let idle = activity.elapsed();
                // Blocked on the person, not on the provider: a prompt nobody
                // answered yet is not a stall, and the clock restarts when it
                // is answered.
                // Waiting on its own subagent is the same: the grandchild has
                // its own watchdog and deadline.
                let (on_child, on_tool) = inflight
                    .lock()
                    .map(|m| {
                        (
                            m.values().any(|n| n == "agent" || n == "agent_manage"),
                            !m.is_empty(),
                        )
                    })
                    .unwrap_or((false, false));
                if on_child || approvals.as_ref().is_some_and(|g| g.waiting_on_person()) {
                    if let Ok(mut t) = last_activity.lock() {
                        *t = Instant::now();
                    }
                    noticed = None;
                    continue;
                }
                // A tool in flight (a release build, a long test run) is
                // quiet for as long as it runs: three times the silence
                // limit before it counts as wedged. Ten minutes stopped
                // children in the middle of `cargo build --release`.
                let limit = if on_tool { stall_stop * 3 } else { stall_stop };
                if idle >= limit {
                    stalled.store(true, Ordering::SeqCst);
                    crate::events::cancel_with(
                        &cancel,
                        &stall_cause,
                        crate::events::CancelCause::Stalled,
                    );
                    return;
                }
                // Once per silence: new activity earns a new warning.
                if idle >= stall_notice && noticed != Some(activity) {
                    noticed = Some(activity);
                    if let (Some(id), Some(name)) = (&id, &name) {
                        relay_child(
                            approvals.as_ref(),
                            sink.as_ref(),
                            RunEvent::Subagent {
                                id: id.clone(),
                                name: name.clone(),
                                state: "running".into(),
                                summary: format!(
                                    "sem sinal há {}; ainda em execução",
                                    human_duration(idle)
                                ),
                                model: model.clone(),
                            },
                        );
                    }
                }
            }
        });
    }
    // Held until this return: dropping it stops the monitor.
    let _stall = stall_tx;
    let isolated = wt_guard.is_some();
    // The delegation may name skills to preload; they join the definition's
    // pinned ones, and the same prompt budget bounds both. A name that is not
    // installed is simply absent from the library, never an error.
    let mut def = spec.def.clone();
    if let Some(d) = &mut def {
        for name in &spec.skills {
            if !d.skills.iter().any(|s| s == name) {
                d.skills.push(name.clone());
            }
        }
    }
    // `..default()` stays so a field added to `TurnContext` later is not a
    // compile error here.
    #[allow(clippy::needless_update)]
    let ctx = TurnContext {
        memory: memory.as_ref().map(|m| m as &dyn MemoryBackend),
        scope: spec.scope.as_ref(),
        skills: skills.as_ref(),
        agent: def.as_ref(),
        settings: spec.settings.as_ref(),
        project_dir: Some(&spec.policy.workspace),
        ..TurnContext::default()
    };
    // SubagentStart / SubagentStop (Claude Code's names): `agent_id` is the
    // `sub-N` the person sees, else the child's session.
    let agent_id = spec
        .announce
        .as_ref()
        .map_or_else(|| session.id.clone(), |(id, _)| id.clone());
    let agent_type = spec
        .def
        .as_ref()
        .map_or_else(|| "general".to_string(), |d| d.name.clone());
    let hook_payload = |extra: Value| HookPayload {
        session_id: spec.parent.clone(),
        cwd: spec.policy.workspace.clone(),
        subject: Some(agent_type.clone()),
        extra: match extra {
            Value::Object(m) => m,
            _ => Default::default(),
        },
        ..Default::default()
    };
    let base = serde_json::json!({
        "agent_id": agent_id,
        "agent_type": agent_type,
        "agent_session_id": session.id,
        "description": spec.title,
        "model": spec.model,
    });
    let mut prompt = spec.prompt.clone();
    if let Some(st) = &spec.settings {
        let out = run_hooks(HookEvent::SubagentStart, &hook_payload(base.clone()), st);
        hook_errors(&store, &session.id, HookEvent::SubagentStart, &out.errors);
        // Informational: what a hook prints goes to the child, as context.
        if !out.additional_context.is_empty() {
            prompt = format!("{prompt}\n\n{}", out.additional_context.join("\n"));
        }
    }
    // Read now, when the child starts: the text and the "already read" mark
    // describe the same version of each file. Not in a worktree, whose
    // copies live under other paths.
    if !isolated && !spec.handoff.is_empty() {
        let (block, given) = handoff_block(&spec.handoff);
        if !given.is_empty() {
            prompt = format!("{prompt}\n\n{block}");
            zerith_tools::seed_reads(&session.id, &given);
        }
    }
    let mut step = 0usize;
    let turn_model = if spec.settings.is_some() {
        spec.raw_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&spec.model)
    } else {
        &spec.model
    };
    let steps_total = std::cell::Cell::new(0usize);
    if let Some((id, _)) = &spec.announce {
        let id = id.clone();
        let approvals = spec.approvals.clone();
        let parent_sink = sink.clone();
        let ctl = control.clone();
        spec.registry.host().on_file_change(move |change| {
            if let Some(Ok(mut v)) = ctl.as_ref().map(|c| c.changed.lock()) {
                if !v.contains(&change.path) {
                    v.push(change.path.clone());
                }
            }
            let id = id.clone();
            if let Some(gate) = &approvals {
                gate.relay(RunEvent::SubagentChange { id, change });
            } else if let Some(sink) = &parent_sink {
                sink.push(HostEvent::SubagentChange { id, change });
            }
        });
    }
    // One child turn; a SubagentStop hook that blocks runs another on the
    // same session, with its reason as the prompt.
    let mut turn = |prompt: &str| {
        let opts = crate::AgentOptions {
            tools: Some(&spec.registry),
            policy: Some(&spec.policy),
            approvals: spec.approvals.as_ref(),
            middleware: boxed(middleware),
            max_steps: spec.max_steps.max(1),
            reasoning_effort: spec.effort.clone(),
            inbox: inbox.as_ref(),
            cancel_cause: Some(&cause),
            subagents: SubagentOptions {
                depth: spec.depth,
                gate: spec.gate.clone(),
                max_concurrent: None,
                // The child's own children inherit the same thresholds.
                stall_notice: spec.stall_notice,
                stall_stop: spec.stall_stop,
            },
            parent_checkpoint: if isolated {
                None
            } else {
                spec.parent_checkpoint.clone()
            },
            ..crate::AgentOptions::default()
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::run_agent_turn(
                &store,
                &client,
                ctx,
                opts,
                &session.id,
                turn_model,
                prompt,
                &cancel,
                |e| {
                    // Any event is progress: it moves the stall clock.
                    if let Ok(mut t) = last_activity.lock() {
                        *t = Instant::now();
                    }
                    match &e {
                        RunEvent::Step { n } => {
                            last_step.store(*n, Ordering::Relaxed);
                        }
                        RunEvent::ToolCall { id, name, args } => {
                            if let Ok(mut t) = last_tool.lock() {
                                t.clone_from(name);
                            }
                            if let Ok(mut m) = actions.lock() {
                                m.insert(id.clone(), tool_activity(name, args));
                            }
                            if let Ok(mut m) = inflight.lock() {
                                m.insert(id.clone(), name.clone());
                            }
                        }
                        RunEvent::ToolResult { id, ok, .. } => {
                            if let Ok(mut m) = inflight.lock() {
                                m.remove(id);
                            }
                            if let (false, Some(c)) = (*ok, &control) {
                                c.failed.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        _ => {}
                    }
                    if let RunEvent::Step { n } = &e {
                        steps_total.set(steps_total.get() + 1);
                        if let Some(c) = &control {
                            c.steps.store(*n, Ordering::Relaxed);
                        }
                    }
                    // Live progress: what step the child is on and what it is
                    // running, while it runs. The shared gate is pumped by the
                    // root turn during the `agent` call; the sink only between
                    // tool groups.
                    let progress = match (&e, &spec.announce) {
                        (RunEvent::Step { n }, Some(_)) => {
                            step = *n;
                            // The loop may extend the budget past the base on
                            // productive turns: never show "61 de 60".
                            Some(format!("passo {n} de {}", spec.max_steps.max(*n)))
                        }
                        (RunEvent::ToolCall { name, args, .. }, Some(_)) => Some(format!(
                            "passo {step} de {} · {}",
                            spec.max_steps.max(step),
                            tool_activity(name, args)
                        )),
                        (
                            RunEvent::ToolResult {
                                id,
                                ok,
                                output_preview,
                                ..
                            },
                            Some(_),
                        ) => {
                            let action = actions
                                .lock()
                                .ok()
                                .and_then(|mut m| m.remove(id))
                                .unwrap_or_else(|| "ferramenta".to_string());
                            let suffix = if *ok {
                                "ok".to_string()
                            } else {
                                let line = output_preview
                                    .lines()
                                    .find(|l| !l.trim().is_empty())
                                    .map(one_line)
                                    .unwrap_or_default();
                                if line.is_empty() {
                                    "falhou".to_string()
                                } else if line.chars().count() > 80 {
                                    format!(
                                        "falhou: {}…",
                                        line.chars().take(79).collect::<String>()
                                    )
                                } else {
                                    format!("falhou: {line}")
                                }
                            };
                            Some(format!(
                                "passo {step} de {} · {action} · {suffix}",
                                spec.max_steps.max(step)
                            ))
                        }
                        // Skills already inlined by the prompt (pinned in the
                        // definition or named by the caller): the person sees
                        // why the child started with a procedure.
                        (RunEvent::SkillsLoaded { names }, Some(_)) if !names.is_empty() => {
                            Some(format!("skills pré-carregadas: {}", names.join(", ")))
                        }
                        _ => None,
                    };
                    if let (Some(p), Some(c)) = (&progress, &control) {
                        if let Ok(mut a) = c.activity.lock() {
                            a.clone_from(p);
                        }
                    }
                    if let (Some(summary), Some((id, name))) = (progress, &spec.announce) {
                        let ev = RunEvent::Subagent {
                            id: id.clone(),
                            name: name.clone(),
                            state: "running".into(),
                            summary,
                            model: spec.model.clone(),
                        };
                        match (&spec.approvals, &sink) {
                            (Some(g), _) => g.relay(ev),
                            (None, Some(s)) => {
                                if let RunEvent::Subagent {
                                    id,
                                    name,
                                    state,
                                    summary,
                                    model,
                                } = ev
                                {
                                    s.push(HostEvent::Subagent {
                                        id,
                                        name,
                                        state,
                                        summary,
                                        model,
                                    });
                                }
                            }
                            (None, None) => {}
                        }
                    }
                    match (e, &sink) {
                        (RunEvent::SubagentChange { id, change }, Some(s)) => {
                            s.push(HostEvent::SubagentChange { id, change });
                        }
                        (
                            RunEvent::Subagent {
                                id,
                                name,
                                state,
                                summary,
                                model,
                            },
                            Some(s),
                        ) => {
                            s.push(HostEvent::Subagent {
                                id,
                                name,
                                state,
                                summary,
                                model,
                            });
                        }
                        _ => {}
                    }
                },
            )
        }))
    };
    let mut rounds = 0usize;
    let mut asked_summary = false;
    let mut claims_checked = false;
    let check_claims = |text: &str| {
        crate::claims::mismatches(
            text,
            &crate::claims::evidence(&store, &session.id),
            &spec.policy.workspace,
            since,
            can_edit,
            can_run,
        )
    };
    let run = loop {
        let r = turn(&prompt);
        // Worked for several steps, then answered "OK": the parent cannot
        // review that. One more round on the same session asks for the
        // report; the work itself is not redone.
        if let Ok(Ok(report)) = &r {
            if !asked_summary
                && report.stop_reason == "done"
                && steps_total.get() >= THIN_SUMMARY_MIN_STEPS
                && report.text.trim().chars().count() < THIN_SUMMARY_CHARS
                && !cancel.is_cancelled()
            {
                asked_summary = true;
                prompt = THIN_SUMMARY_PROMPT.to_string();
                continue;
            }
            // A report that says it wrote a file its tools never touched, or
            // that the tests passed when the last run failed: sent back once
            // with what does not match, on the same session.
            if !claims_checked && report.stop_reason == "done" && !cancel.is_cancelled() {
                claims_checked = true;
                let found = check_claims(&report.text);
                if !found.is_empty() {
                    crate::events::TurnLog::outside_turn(&store, &session.id).emit(
                        "claims/mismatch",
                        serde_json::json!({"found": found, "sent_back": true}),
                    );
                    prompt = crate::claims::send_back(&found);
                    continue;
                }
            }
        }
        let Some(st) = &spec.settings else { break r };
        let stop_reason = match &r {
            Err(_) => "panic",
            Ok(Ok(report)) => report.stop_reason,
            Ok(Err(RunError::Provider(ProviderError::Cancelled))) => {
                if control
                    .as_ref()
                    .is_some_and(|c| c.stopped.load(Ordering::SeqCst))
                {
                    "stopped"
                } else if stalled.load(Ordering::SeqCst) {
                    "stalled"
                } else if watchdog.timed_out.load(Ordering::SeqCst) {
                    "timed_out"
                } else {
                    "cancelled"
                }
            }
            Ok(Err(_)) => "failed",
        };
        let mut extra = base.clone();
        extra["stop_reason"] = stop_reason.into();
        extra["steps"] = steps_total.get().into();
        extra["stop_hook_active"] = (rounds > 0).into();
        if let Ok(Ok(report)) = &r {
            extra["last_assistant_message"] = report.text.clone().into();
        }
        let s = spent(&store, &session.id);
        extra["tokens"] = serde_json::json!({
            "prompt": s.prompt, "completion": s.completion,
            "cache_read": s.cache_read, "cache_write": s.cache_write,
        });
        let out = run_hooks(HookEvent::SubagentStop, &hook_payload(extra), st);
        hook_errors(&store, &session.id, HookEvent::SubagentStop, &out.errors);
        // Only a child that finished can be sent back to work; the cap keeps
        // a hook that always blocks from looping forever.
        if stop_reason == "done"
            && out.blocked()
            && rounds < SUBAGENT_STOP_ROUNDS
            && !cancel.is_cancelled()
        {
            rounds += 1;
            prompt = crate::agent::stop_message(&out);
            continue;
        }
        break r;
    };
    let timed_out = watchdog.timed_out.load(Ordering::SeqCst);
    drop(watchdog);
    // A failure still tells where the kept edits are.
    let mut fail = |msg: String| {
        let note = wt_guard.take().and_then(WorktreeGuard::finish);
        ChildError::Failed(msg + note.as_deref().unwrap_or(""))
    };
    match run {
        Err(_) => Err(fail("o subagente entrou em pânico".into())),
        Ok(Err(RunError::Provider(ProviderError::Cancelled)))
            if control
                .as_ref()
                .is_some_and(|c| c.stopped.load(Ordering::SeqCst)) =>
        {
            // Asked to stop: hand back what it said and what it cost, as the
            // step limit does (after Codex's `interrupt_agent`, Apache-2.0).
            let partial = last_real_text(&store, &session.id).unwrap_or_default();
            let steps = control
                .as_ref()
                .map_or(0, |c| c.steps.load(Ordering::Relaxed));
            let note = wt_guard.take().and_then(WorktreeGuard::finish);
            Err(ChildError::Stopped(
                format!(
                    "[parado a pedido após {steps} passo(s), antes de concluir]{}{}",
                    if partial.is_empty() {
                        String::new()
                    } else {
                        format!("\nÚltimo texto: {partial}")
                    },
                    note.as_deref().unwrap_or("")
                ),
                spent(&store, &session.id),
            ))
        }
        Ok(Err(RunError::Provider(ProviderError::Cancelled))) if stalled.load(Ordering::SeqCst) => {
            // Nothing came for too long: hand the parent what the child did
            // say, why it stopped and what it cost, instead of a silent wait.
            let partial = cap_summary(last_real_text(&store, &session.id).unwrap_or_default());
            let step = last_step.load(Ordering::Relaxed);
            let tool = last_tool.lock().map(|t| t.clone()).unwrap_or_default();
            let note = wt_guard.take().and_then(WorktreeGuard::finish);
            Err(ChildError::Stalled(
                format!(
                    "[travado: sem progresso há {}{}{}]{}{}",
                    human_duration(stall_stop),
                    if step == 0 {
                        String::new()
                    } else {
                        format!("; parado no passo {step}")
                    },
                    if tool.is_empty() {
                        String::new()
                    } else {
                        format!(", última ferramenta {tool}")
                    },
                    if partial.is_empty() {
                        String::new()
                    } else {
                        format!("\nÚltimo texto: {partial}")
                    },
                    note.as_deref().unwrap_or("")
                ),
                spent(&store, &session.id),
            ))
        }
        // Out of time with work done: hand back what it said and where it
        // stopped, like a stall. A bare "tempo esgotado" threw away 15
        // minutes of a child's findings and the parent redid them.
        Ok(Err(RunError::Provider(ProviderError::Cancelled))) if timed_out => {
            let partial = cap_summary(last_real_text(&store, &session.id).unwrap_or_default());
            let step = last_step.load(Ordering::Relaxed);
            if partial.is_empty() && step == 0 {
                return Err(ChildError::TimedOut);
            }
            let tool = last_tool.lock().map(|t| t.clone()).unwrap_or_default();
            let note = wt_guard.take().and_then(WorktreeGuard::finish);
            Err(ChildError::TimedOutPartial(
                format!(
                    "[tempo esgotado no passo {step}{}: não concluiu]{}{}",
                    if tool.is_empty() {
                        String::new()
                    } else {
                        format!(", última ferramenta {tool}")
                    },
                    if partial.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "
Último texto: {partial}"
                        )
                    },
                    note.as_deref().unwrap_or("")
                ),
                spent(&store, &session.id),
            ))
        }
        Ok(Err(RunError::Provider(ProviderError::Cancelled))) => Err(ChildError::Cancelled),
        Ok(Err(e)) => Err(fail(e.to_string())),
        Ok(Ok(report)) => {
            // Sent back by a SubagentStop hook or asked for its summary: the
            // report holds the last round only; the usage rows hold all.
            let saved = if rounds > 0 || asked_summary {
                spent(&store, &session.id)
            } else {
                Saved {
                    rtk: report.saved_rtk_tokens,
                    prompt: report.prompt_tokens,
                    completion: report.completion_tokens,
                    cache_read: report.cache_read_tokens,
                    cache_write: report.cache_write_tokens,
                }
            };
            // The loop's own verdict: a child that obeyed the wrap-up request
            // ends with a summary, not the `[parado: limite` note.
            if report.stop_reason == "max_steps" {
                // The note is not an answer: hand back what the child did say.
                // A child's summary is context for the parent, not a transcript:
                // past a point it costs the parent's window more than it adds.
                let partial = cap_summary(last_real_text(&store, &session.id).unwrap_or_default());
                let msg = format!(
                    "o subagente atingiu o limite de {} passos (orçamento base; o loop prorroga enquanto há progresso) sem concluir{}",
                    spec.max_steps,
                    if partial.is_empty() {
                        String::new()
                    } else {
                        format!("; último texto: {partial}")
                    }
                );
                let ChildError::Failed(msg) = fail(msg) else {
                    unreachable!()
                };
                return Err(ChildError::StepLimit(msg, saved));
            }
            // Checked again on the report the parent gets: still off after
            // the child was sent back (or changed by a stop hook), the
            // parent reads what does not match under it.
            let off = if claims_checked {
                check_claims(&report.text)
            } else {
                Vec::new()
            };
            if !off.is_empty() {
                crate::events::TurnLog::outside_turn(&store, &session.id).emit(
                    "claims/mismatch",
                    serde_json::json!({"found": off, "sent_back": false}),
                );
            }
            let mut text = cap_summary(report.text);
            if !off.is_empty() {
                text.push_str(&crate::claims::parent_note(&off));
            }
            // A review says which changed files it never opened.
            if spec.def.as_ref().is_some_and(|d| d.name == "review") {
                let task_start = parent_task_start(&store, &spec.parent);
                if let Some(note) = task_start.and_then(|t| {
                    crate::claims::unread_note(
                        &crate::claims::evidence(&store, &session.id),
                        &spec.policy.workspace,
                        t,
                    )
                }) {
                    text.push_str(&note);
                }
            }
            // A child that ends without writing anything must not hand the
            // parent an empty string: say where it stopped and what it last
            // did, so the parent can decide instead of guessing.
            if text.trim().is_empty() {
                let tool = last_tool.lock().map(|t| t.clone()).unwrap_or_default();
                text = no_summary_note(
                    &store,
                    &session.id,
                    last_step.load(Ordering::Relaxed),
                    &tool,
                );
            }
            if let Some(wt_note) = wt_guard.and_then(WorktreeGuard::finish) {
                text.push_str(&wt_note);
            }
            if let Some(n) = &isolation_note {
                text.push_str(n);
            }
            Ok(ChildOutput {
                text,
                session_id: session.id,
                // The child's report already holds its own children.
                saved,
            })
        }
    }
}

/// When the parent's task began: its newest request from the person (not a
/// note the harness wrote, nor a remark sent mid-turn). The files changed
/// since then are the task's.
fn parent_task_start(store: &Store, parent: &str) -> Option<std::time::SystemTime> {
    let rows = store.history_rows(parent, 200).ok()?;
    let at = rows
        .iter()
        .rev()
        .find(|m| {
            m.role == Role::User
                && !crate::compact::is_synthetic_raw(m.raw.as_ref())
                && m.raw.as_ref().is_none_or(|r| r.get("steer").is_none())
        })?
        .created_at;
    Some(std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(at).ok()?))
}

/// Times a SubagentStop hook may send one child back to work.
const SUBAGENT_STOP_ROUNDS: usize = 3;

/// What the parent reads after a child ran out of time or steps. The limits
/// stretch while a child keeps working, so reaching one means the task was
/// too big for one child: 3 of 19 children in a day of delegations were cut
/// at 30 minutes, and the ones that finished took 10 to 26. Handed back as
/// one task again, the rest runs into the same wall.
const SPLIT_REST: &str = "Não recomece do zero: o que ele fez está nos arquivos e no texto acima. A tarefa era grande demais para um subagente só: divida o que falta em 2 ou 3 partes menores e independentes (arquivos diferentes), cada uma com critério de aceite e comando de verificação, e delegue-as em paralelo.";

/// The design skills a child gets when its delegation names none and its own
/// prompt is UI work. In the field the parent loaded ui-ux-pro-max and
/// impeccable 40 times, but none of its 16 children (the ones that wrote the
/// CSS) got a single one, and the map came out with 2.5:1 text. One only:
/// the child's preload budget is 3.6 KB, a second body would arrive as a
/// cut fragment; the preload names the skill folder for the rest.
fn design_skills_for(lib: Option<&zerith_skills::Library>, prompt: &str) -> Vec<String> {
    let Some(lib) = lib else {
        return Vec::new();
    };
    if !(zerith_skills::search::is_ui_request(prompt)
        || zerith_skills::search::is_desktop_ui_request(prompt)
        || zerith_skills::search::is_network_map_request(prompt))
        || zerith_skills::search::is_backend_only(prompt)
    {
        return Vec::new();
    }
    const DESIGN: [&str; 6] = [
        "network-map-ui",
        "impeccable",
        "ui-ux-pro-max",
        "frontend-design",
        "native-feel-cross-platform-desktop",
        "apple-design",
    ];
    crate::likely_skills(lib, prompt, &[])
        .into_iter()
        .filter(|n| DESIGN.contains(&n.as_str()))
        .take(1)
        .collect()
}

/// A path as people write it: without the `\\?\` that `canonicalize` puts in
/// front on Windows.
fn plain(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => PathBuf::from(format!(r"\\{rest}")),
        None => PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s)),
    }
}

/// Whether `hay` (lowercase, `/` separators) names `needle` as a whole:
/// `x.ts` matches "edite x.ts," but not "edite xx.ts" nor "x.tsx".
fn names(hay: &str, needle: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    hay.match_indices(needle).any(|(i, _)| {
        let before = hay[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !word(c) && c != '.');
        let mut rest = hay[i + needle.len()..].chars();
        let after = match rest.next() {
            None => true,
            // A sentence's full stop, not a longer name (`x.ts.bak`).
            Some('.') => rest.next().is_none_or(|c| !word(c)),
            Some(c) => !word(c),
        };
        before && after
    })
}

/// The files `read` (what the parent read) that the delegation `prompt`
/// names, by path or by a file name no other read file shares, in the order
/// the prompt names them. A redesign child reached 160k tokens reading again
/// the files its parent had just read and named in the task.
fn handoff_files(read: &[PathBuf], prompt: &str, workspace: &Path) -> Vec<PathBuf> {
    const SKIP: [&str; 5] = [
        "package-lock.json",
        "cargo.lock",
        "yarn.lock",
        "pnpm-lock.yaml",
        "go.sum",
    ];
    let hay = prompt.to_lowercase().replace('\\', "/");
    let ws = plain(&std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf()));
    let lower = |p: &Path| p.to_string_lossy().to_lowercase().replace('\\', "/");
    let name_of = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };
    let mut hits: Vec<(usize, PathBuf)> = Vec::new();
    for p in read.iter().map(|p| plain(p)) {
        let name = name_of(&p);
        let small =
            std::fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() <= HANDOFF_FILE_BYTES);
        if !small || SKIP.contains(&name.as_str()) {
            continue;
        }
        let abs = lower(&p);
        let rel = p
            .strip_prefix(&ws)
            .ok()
            .map(lower)
            .filter(|r| r.contains('/'));
        let unique = name.contains('.')
            && name.len() >= 6
            && read.iter().filter(|o| name_of(o) == name).count() == 1;
        let at = [Some(abs), rel, unique.then(|| name.clone())]
            .into_iter()
            .flatten()
            .filter(|n| names(&hay, n))
            .filter_map(|n| hay.find(&n))
            .min();
        if let Some(at) = at {
            hits.push((at, p));
        }
    }
    hits.sort_by_key(|(at, _)| *at);
    hits.into_iter()
        .map(|(_, p)| p)
        .take(HANDOFF_FILES)
        .collect()
}

/// The text a child gets for its handed-over files, and the files that went
/// in: UTF-8 ones within the budget, and none with a secret in it (the
/// child reads those itself, through the usual masking).
fn handoff_block(files: &[PathBuf]) -> (String, Vec<PathBuf>) {
    let mut block = String::from(
        "[Arquivos que quem delegou já leu, como estão no disco agora. Não precisa relê-los antes de editar; releia só o que mudar depois.]",
    );
    let mut given = Vec::new();
    let mut used = 0usize;
    for p in files {
        let Ok(text) = std::fs::read_to_string(p) else {
            continue;
        };
        if used + text.len() > HANDOFF_CHARS || zerith_security::redact_exact(&text) != text {
            continue;
        }
        used += text.len();
        block.push_str(&format!(
            "\n\n--- {} ({} linhas) ---\n{}{}--- fim ---",
            p.display(),
            text.lines().count(),
            text,
            if text.ends_with('\n') { "" } else { "\n" }
        ));
        given.push(p.clone());
    }
    (block, given)
}

/// The child's model with the parent's after it, as the last failover
/// (an ad hoc combo in the child's settings). A subagent account out of
/// credit (HTTP 402) or without a key failed 9 children in one week while
/// the parent's own model was right there.
fn with_parent_fallback(settings: &mut zerith_core::Settings, child: &str, parent: &str) -> String {
    let (child, parent) = (child.trim(), parent.trim());
    if child.is_empty() || parent.is_empty() || child == parent {
        return child.to_string();
    }
    let targets = |s: &zerith_core::Settings, m: &str| -> Vec<String> {
        s.routing
            .combo(m)
            .filter(|c| !c.models.is_empty())
            .map_or_else(|| vec![m.to_string()], |c| c.models.clone())
    };
    let mut models = targets(settings, child);
    let own = models.len();
    for m in targets(settings, parent) {
        if !models.contains(&m) {
            models.push(m);
        }
    }
    if models.len() == own {
        return child.to_string();
    }
    let name = format!("{child} + reserva {parent}");
    settings.routing.combos.push(zerith_core::ComboEntry {
        name: name.clone(),
        models,
        subagent_model: None,
        ..Default::default()
    });
    name
}

/// Whether a delegation changes how a screen looks (a redesign, colors,
/// layout), not only its code: interface work and a word about its look.
fn is_visual_work(prompt: &str) -> bool {
    use zerith_skills::search::{is_desktop_ui_request, is_network_map_request, is_ui_request};
    const LOOK: &[&str] = &[
        "redesign",
        "redesenhe",
        "redesenhar",
        "redesenho",
        "visual",
        "layout",
        "design",
        "cores",
        "aparência",
        "aparencia",
        "estilo",
        "estilos",
        "tema",
        "css",
        "tipografia",
        "contraste",
        "espaçamento",
        "espacamento",
        "colors",
        "theme",
        "styling",
    ];
    let lower = prompt.to_lowercase();
    let look = lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| LOOK.contains(&w));
    look && (is_ui_request(prompt)
        || is_desktop_ui_request(prompt)
        || is_network_map_request(prompt))
}

/// Added to a visual task's prompt: the child does not see the conversation
/// or the screen the person is looking at. A redesign delegated without it
/// came back with the person's arrangement undone and text unreadable.
const VISUAL_CHILD_NOTE: &str = "\n\n[Trabalho visual: tire um print da tela antes de mudar; mantenha o que a pessoa construiu (posições, ordem, agrupamento e nomes); mude em camadas, com print depois de cada uma, e compare com o antes. No relatório, diga o que mudou na aparência e onde estão os prints.]";

/// Added to what the parent gets back from a visual task.
const VISUAL_PARENT_NOTE: &str = "\n\n[nota: trabalho visual feito por um subagente, que não viu esta conversa; antes de entregar, confira a tela com um print e compare com a de antes.]";

/// A final text shorter than this, after at least `THIN_SUMMARY_MIN_STEPS`
/// steps, is not a report ("OK — C:\Users\x" was a real one): the child is
/// asked once for the full summary. A one-step answer may be short.
const THIN_SUMMARY_CHARS: usize = 200;
const THIN_SUMMARY_MIN_STEPS: usize = 3;
const THIN_SUMMARY_PROMPT: &str = "Sua mensagem final ficou curta demais para quem delegou revisar. Sem refazer o trabalho, escreva agora o resumo final: o que foi feito, arquivos criados/alterados (caminhos), comandos de verificação rodados com a saída/exit code, e o que ficou pendente ou falhou.";

fn hook_errors(store: &Store, session: &str, event: HookEvent, errors: &[String]) {
    for err in errors {
        let _ = store.append_event(
            session,
            None,
            "hook/error",
            &serde_json::json!({"event": event.as_str(), "error": err}),
        );
    }
}

/// What a child (and its own children) spent so far, from the usage rows:
/// a stopped turn returns no report.
fn spent(store: &Store, session: &str) -> Saved {
    store
        .conn()
        .query_row(
            "SELECT COALESCE(SUM(saved_rtk_tokens), 0), COALESCE(SUM(prompt_tokens), 0),
                    COALESCE(SUM(completion_tokens), 0), COALESCE(SUM(cache_read_tokens), 0),
                    COALESCE(SUM(cache_write_tokens), 0)
             FROM usage_records WHERE session_id = ?1 OR session_id IN
                 (SELECT id FROM sessions WHERE source = 'subagent' AND source_id = ?1)",
            [session],
            |r| {
                let n = |i| r.get::<_, i64>(i).map(|v| v.max(0) as u64);
                Ok(Saved {
                    rtk: n(0)?,
                    prompt: n(1)?,
                    completion: n(2)?,
                    cache_read: n(3)?,
                    cache_write: n(4)?,
                })
            },
        )
        .unwrap_or_default()
}

/// What to hand the parent when a child finishes without a final message:
/// where it stopped and what its last tool returned (one line, never the
/// whole output). The parent reads this as the tool result.
fn no_summary_note(store: &Store, session: &str, step: usize, tool: &str) -> String {
    let mut note = String::from("[o subagente terminou sem escrever um resumo final");
    if step > 0 {
        note.push_str(&format!("; parou no passo {step}"));
    }
    if !tool.is_empty() {
        note.push_str(&format!(", última ferramenta {tool}"));
    }
    note.push(']');
    let last = store
        .messages(session, 500, 0)
        .ok()
        .and_then(|rows| rows.into_iter().rev().find(|m| m.role == Role::Tool));
    if let Some(m) = last {
        let mut line = m
            .content
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(one_line)
            .unwrap_or_default();
        if line.chars().count() > 200 {
            line = format!("{}…", line.chars().take(199).collect::<String>());
        }
        if !line.is_empty() {
            let name = m.tool_name.unwrap_or_default();
            note.push_str(&format!(
                "\núltimo resultado{}: {line}",
                if name.is_empty() {
                    String::new()
                } else {
                    format!(" de {name}")
                }
            ));
        }
    }
    note
}

fn last_real_text(store: &Store, session: &str) -> Option<String> {
    store
        .messages(session, 10_000, 0)
        .ok()?
        .into_iter()
        .rev()
        .find(|m| {
            m.role == Role::Assistant
                && !m.content.trim().is_empty()
                && !m.content.starts_with("[parado:")
        })
        .map(|m| m.content)
}

// --- the service the `agent` tool calls -----------------------------------------

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

enum Bg {
    Running,
    Done(String),
    Failed(String),
}

struct BgSlot {
    parent: String,
    name: String,
    /// The child's own token: the parent turn ending (or stopping) pulls it.
    cancel: Cancel,
    state: Mutex<Bg>,
    /// Where it is and what it changed: what its parent is told when the
    /// turn ends without it.
    control: Option<Arc<Control>>,
}

impl BgSlot {
    fn result(&self) -> Option<Result<String, String>> {
        match &*self.state.lock().ok()? {
            Bg::Running => None,
            Bg::Done(t) => Some(Ok(t.clone())),
            Bg::Failed(e) => Some(Err(e.clone())),
        }
    }
}

/// What a background child left for its turn: id, display name, outcome.
pub(crate) type Joined = (String, String, Result<String, String>);

/// Waits for the background children of `session` its model never collected.
/// Called when the turn would end, so no child outlives its turn unseen: the
/// turn hands their results to the model and carries on. `pump` shows their
/// live progress and approval prompts meanwhile. A stop of the turn stops
/// them too; their own deadline bounds the wait otherwise.
pub(crate) fn join_background(
    session: &str,
    cancel: &Cancel,
    mut pump: impl FnMut(),
) -> Vec<Joined> {
    let mine: Vec<(String, Arc<BgSlot>)> = background()
        .lock()
        .map(|m| {
            m.iter()
                .filter(|(_, s)| s.parent == session)
                .map(|(k, s)| (k.clone(), s.clone()))
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::new();
    for (id, slot) in mine {
        let r = loop {
            if let Some(r) = slot.result() {
                break r;
            }
            if cancel.is_cancelled() {
                return out;
            }
            pump();
            std::thread::sleep(Duration::from_millis(100));
        };
        if let Ok(mut m) = background().lock() {
            m.remove(&id);
        }
        let joined = (id, slot.name.clone(), r);
        remember_delivered(session, &joined);
        out.push(joined);
    }
    pump();
    out
}

/// The background children of `session` that already finished, taken out of
/// the registry: the loop hands their results over at the next step, like
/// Claude Code's completion notice, instead of the parent asking for them
/// (each `agent_manage result` held it up to 4 minutes).
pub(crate) fn collect_finished(session: &str) -> Vec<Joined> {
    let Ok(mut m) = background().lock() else {
        return Vec::new();
    };
    let done: Vec<String> = m
        .iter()
        .filter(|(_, s)| s.parent == session && s.result().is_some())
        .map(|(k, _)| k.clone())
        .collect();
    let mut out: Vec<Joined> = done
        .into_iter()
        .filter_map(|id| {
            let slot = m.remove(&id)?;
            let r = slot.result()?;
            Some((id, slot.name.clone(), r))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    for joined in &out {
        remember_delivered(session, joined);
    }
    out
}

/// Whether a background child of `session` finished and was not collected:
/// `sleep` wakes on it, so the orchestrator never naps past a result.
pub(crate) fn background_finished(session: &str) -> bool {
    background().lock().is_ok_and(|m| {
        m.values()
            .any(|s| s.parent == session && s.result().is_some())
    })
}

/// A background child its turn ended without.
pub(crate) struct Abandoned {
    pub id: String,
    pub name: String,
    /// Where it stopped, what it changed and its last words; `None` when it
    /// had done nothing yet.
    pub left: Option<String>,
}

/// Stops and forgets every background child `session` still has. The turn
/// calls it on its way out (error, stop, step limit): returns who was
/// stopped and what each left, so the person is told and the next turn
/// knows, instead of a child that never reports.
pub(crate) fn abandon(store: &Store, session: &str) -> Vec<Abandoned> {
    let slots: Vec<(String, Arc<BgSlot>)> = {
        let Ok(mut m) = background().lock() else {
            return Vec::new();
        };
        let gone: Vec<String> = m
            .iter()
            .filter(|(_, s)| s.parent == session)
            .map(|(k, _)| k.clone())
            .collect();
        gone.into_iter()
            .filter_map(|id| m.remove(&id).map(|s| (id, s)))
            .collect()
    };
    let mut out: Vec<Abandoned> = slots
        .into_iter()
        .map(|(id, s)| {
            // Read before the cancel: a stopped child writes its own partial
            // text over what it was doing.
            let left = s.control.as_ref().and_then(|c| left_by(store, c));
            s.cancel.cancel();
            Abandoned {
                id,
                name: s.name.clone(),
                left,
            }
        })
        .collect();
    out.sort_by_key(|a| a.id.trim_start_matches("sub-").parse::<u64>().unwrap_or(0));
    out
}

/// What a child leaves when its turn ends without it: where it was, the
/// files it changed and the last thing it said. `None` before its first step.
fn left_by(store: &Store, c: &Control) -> Option<String> {
    let steps = c.steps.load(Ordering::Relaxed);
    let changed = c.changed.lock().map(|v| v.clone()).unwrap_or_default();
    if steps == 0 && changed.is_empty() {
        return None;
    }
    let mut out = format!("Parou no passo {steps} de {}", c.max_steps.max(steps));
    let failed = c.failed.load(Ordering::Relaxed);
    if failed > 0 {
        out.push_str(&format!(", com {failed} chamada(s) de ferramenta falhas"));
    }
    out.push('.');
    if let Ok(a) = c.activity.lock() {
        if !a.is_empty() {
            out.push_str(&format!("\nÚltima ação: {a}"));
        }
    }
    if changed.is_empty() {
        out.push_str("\nNenhum arquivo alterado.");
    } else {
        let shown: Vec<&str> = changed.iter().take(12).map(String::as_str).collect();
        out.push_str(&format!("\nArquivos alterados: {}", shown.join(", ")));
        if changed.len() > shown.len() {
            out.push_str(&format!(" e mais {}", changed.len() - shown.len()));
        }
        out.push('.');
    }
    let session = c.session.lock().map(|s| s.clone()).unwrap_or_default();
    if let Some(t) = (!session.is_empty())
        .then(|| last_real_text(store, &session))
        .flatten()
    {
        out.push_str(&format!("\nÚltimo texto: {}", clip_chars(&t, 800)));
    }
    Some(out)
}

/// The note the next turn reads about children a turn ended without, or
/// `None` when none of them had done anything. Stored in the conversation:
/// stopped mid-work, seven children's 9 to 11 minutes of edits were left on
/// disk with no word of them, and the next turn could only guess.
pub(crate) fn interrupted_report(gone: &[Abandoned]) -> Option<String> {
    let worked: Vec<&Abandoned> = gone.iter().filter(|a| a.left.is_some()).collect();
    if worked.is_empty() {
        return None;
    }
    let mut s = String::from(
        "[Subagentes interrompidos (mensagem automática do Zerith): a conversa parou antes de eles terminarem, e eles não rodam mais. As edições deles ficaram no disco, possivelmente pela metade. Isto é contexto, não um pedido: se a próxima mensagem retomar esse trabalho, confira os arquivos abaixo e delegue só o que falta, em vez de recomeçar; se ela pedir outra coisa, siga o que ela pede.]",
    );
    for a in worked {
        s.push_str(&format!(
            "\n\n## {} ({})\n{}",
            a.id,
            a.name,
            a.left.as_deref().unwrap_or_default()
        ));
    }
    Some(s)
}

// --- the live registry ------------------------------------------------------------
//
// Every child the `agent` tool starts is listed here while it runs, so the
// turn that started it can list it, write to it and stop it (`agent_list`,
// `agent_send`, `agent_stop`), and the person's messages reach it. Concept
// after Codex multi-agent v2 (`list_agents`, `send_message`,
// `interrupt_agent`; openai/codex, Apache-2.0) and opencode's
// `session-interrupt.ts` (anomalyco/opencode, MIT).

/// A running child, as its parent turn sees it.
pub struct Control {
    parent: String,
    name: String,
    /// Agent definition name, prompt and attached skills: a second identical
    /// delegation joins this one instead of paying for the same task twice.
    agent: String,
    prompt: String,
    skills: Vec<String>,
    background: bool,
    max_steps: usize,
    steps: AtomicUsize,
    stopped: AtomicBool,
    /// The child turn's own token.
    cancel: Cancel,
    tx: InboxSender,
    rx: Mutex<Option<InboxReceiver>>,
    /// Its last progress line ("passo 12 de 120 · read_file x.ts · ok").
    activity: Mutex<String>,
    /// Files it changed so far, in order, without repeats.
    changed: Mutex<Vec<String>>,
    /// Tool calls of it that failed so far.
    failed: AtomicUsize,
    /// Its own session, once it started: where its last words are read
    /// when its turn ends without it.
    session: Mutex<String>,
}

impl Control {
    #[allow(clippy::too_many_arguments)]
    fn new(
        parent: &str,
        name: String,
        agent: String,
        prompt: String,
        skills: Vec<String>,
        background: bool,
        max_steps: usize,
    ) -> Arc<Self> {
        let (tx, rx) = crate::inbox_channel();
        Arc::new(Self {
            parent: parent.to_string(),
            name,
            agent,
            prompt,
            skills,
            background,
            max_steps,
            steps: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
            cancel: Cancel::default(),
            tx,
            rx: Mutex::new(Some(rx)),
            activity: Mutex::default(),
            changed: Mutex::default(),
            failed: AtomicUsize::new(0),
            session: Mutex::default(),
        })
    }

    /// What a parent waiting on `result` gets back while the child still
    /// runs: where it is, what it changed, and what to do meanwhile.
    fn progress(&self, id: &str) -> String {
        let steps = self.steps.load(Ordering::Relaxed);
        let failed = self.failed.load(Ordering::Relaxed);
        let activity = self.activity.lock().map(|a| a.clone()).unwrap_or_default();
        let changed = self.changed.lock().map(|c| c.clone()).unwrap_or_default();
        let mut out = format!(
            "{id} ainda rodando: passo {steps} de {}",
            self.max_steps.max(steps)
        );
        if failed > 0 {
            out.push_str(&format!(", {failed} chamada(s) de ferramenta falharam"));
        }
        if !activity.is_empty() {
            out.push_str(&format!(".\nAgora: {activity}"));
        }
        if changed.is_empty() {
            out.push_str(".\nNenhum arquivo alterado até aqui.");
        } else {
            let shown: Vec<&str> = changed.iter().take(8).map(String::as_str).collect();
            out.push_str(&format!(
                ".\nArquivos alterados até aqui: {}",
                shown.join(", ")
            ));
            if changed.len() > shown.len() {
                out.push_str(&format!(" e mais {}", changed.len() - shown.len()));
            }
            out.push('.');
        }
        out.push_str(
            "\nEnquanto ele roda, faça a sua parte ou confira o andamento (leia um arquivo alterado, tire um print) e corrija o rumo com agent_manage action=send. Chame result de novo quando não tiver outro trabalho.",
        );
        out
    }

    /// Queued for the child's next step. False once its turn has ended.
    fn send(&self, text: String) -> bool {
        !self.stopped.load(Ordering::SeqCst) && self.tx.send(text)
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.cancel.cancel();
    }
}

fn live() -> &'static Mutex<HashMap<String, Arc<Control>>> {
    static M: OnceLock<Mutex<HashMap<String, Arc<Control>>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// Takes a child off the live registry however its run ends (panic too).
struct Listed(String);

impl Drop for Listed {
    fn drop(&mut self) {
        if let Ok(mut m) = live().lock() {
            m.remove(&self.0);
        }
    }
}

fn children_of(session: &str) -> Vec<(String, Arc<Control>)> {
    let mut v: Vec<(String, Arc<Control>)> = live()
        .lock()
        .map(|m| {
            m.iter()
                .filter(|(_, c)| c.parent == session)
                .map(|(k, c)| (k.clone(), c.clone()))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|(k, _)| k.trim_start_matches("sub-").parse::<u64>().unwrap_or(0));
    v
}

/// Stops a running child by id, whoever started it (the desktop's stop
/// button). False: no such child is running.
pub fn stop(id: &str) -> bool {
    let c = live().lock().ok().and_then(|m| m.get(id).cloned());
    c.inspect(|c| c.stop()).is_some()
}

/// Hands what the person wrote, while the root turn waits on its children,
/// to those children: the foreground ones while an `agent` call runs, the
/// background ones while the turn waits for them to end. The root still
/// reads the message at its next step, marked as already relayed.
pub(crate) fn relay_steer(session: &str, inbox: &InboxReceiver, background: bool) {
    inbox.relay(|msgs| {
        let got: Vec<String> = children_of(session)
            .into_iter()
            .filter(|(_, c)| c.background == background)
            .filter(|(_, c)| {
                msgs.iter()
                    .all(|m| c.send(format!("[mensagem do usuário, repassada pelo Zerith] {m}")))
            })
            .map(|(id, _)| id)
            .collect();
        (!got.is_empty()).then(|| {
            msgs.iter()
                .map(|m| format!("{m}\n\n[já repassada a {} enquanto rodava]", got.join(", ")))
                .collect()
        })
    });
}

fn background() -> &'static Mutex<HashMap<String, Arc<BgSlot>>> {
    static M: OnceLock<Mutex<HashMap<String, Arc<BgSlot>>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// Results already handed to a conversation, newest last. A compaction can
/// summarize a long report away while the parent still works from it; asked
/// again, `agent_manage result` gives the text back instead of "unknown".
fn delivered() -> &'static Mutex<Vec<(String, Joined)>> {
    static M: OnceLock<Mutex<Vec<(String, Joined)>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// How many handed-over results are kept, across conversations.
const DELIVERED_KEEP: usize = 32;

fn remember_delivered(session: &str, joined: &Joined) {
    if let Ok(mut v) = delivered().lock() {
        v.retain(|(s, j)| !(s == session && j.0 == joined.0));
        v.push((session.to_string(), joined.clone()));
        let extra = v.len().saturating_sub(DELIVERED_KEEP);
        v.drain(..extra);
    }
}

/// A result this conversation already received, worded for a second read.
fn redeliver(session: &str, id: &str) -> Option<Result<String, String>> {
    let v = delivered().lock().ok()?;
    let (_, (_, name, r)) = v.iter().rev().find(|(s, j)| s == session && j.0 == id)?;
    let head = format!(
        "[{id} ({name}) já tinha terminado e o resultado foi entregue antes; o mesmo texto de novo:]\n\n"
    );
    Some(match r {
        Ok(t) => Ok(format!("{head}{t}")),
        Err(e) => Err(format!("{head}{e}")),
    })
}

/// What a turn binds into its registry's host.
struct Runtime {
    db: Option<PathBuf>,
    cfg: ProviderConfig,
    policy: Policy,
    base: Registry,
    skills_root: Option<zerith_skills::Library>,
    model: String,
    executor_model: Option<String>,
    /// The parent is an orchestrator root: its executors implement what it
    /// designed, the one place the inherited effort is capped.
    orchestrator: bool,
    /// The turn's own effort as asked (`auto` included): what a child with
    /// no other source inherits.
    effort: Option<String>,
    depth: usize,
    gate: Arc<Gate>,
    limit: Option<usize>,
    stall_notice: Option<Duration>,
    stall_stop: Option<Duration>,
    settings: Option<zerith_core::Settings>,
    approvals: Option<ApprovalGate>,
    middleware: Vec<SharedMiddleware>,
    saved: SavedTotals,
    parent_checkpoint: Option<Arc<zerith_sessions::checkpoints::Checkpoint>>,
}

/// Binds the turn's session to its registry so the session tools work. Called
/// by the loop once per turn. Returns where the turn's children add up what
/// they saved.
#[allow(clippy::too_many_arguments)]
pub(crate) fn bind(
    tools: &Registry,
    policy: &Policy,
    store: &Store,
    client: &Client,
    ctx: &TurnContext<'_>,
    model: &str,
    executor_model: Option<&str>,
    orchestrator: bool,
    effort: Option<&str>,
    session_id: &str,
    opts: &SubagentOptions,
    approvals: Option<&ApprovalGate>,
    middleware: &[SharedMiddleware],
    parent_checkpoint: Option<Arc<zerith_sessions::checkpoints::Checkpoint>>,
) -> SavedTotals {
    let db = store
        .conn()
        .path()
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    let rt = Runtime {
        db,
        cfg: client.config().clone(),
        policy: policy.clone(),
        base: tools.subset(|_| true),
        skills_root: ctx.skills.cloned(),
        model: model.to_string(),
        executor_model: executor_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        orchestrator,
        effort: effort
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        depth: opts.depth,
        gate: opts.gate.clone().unwrap_or_else(Gate::global),
        limit: opts.max_concurrent,
        stall_notice: opts.stall_notice,
        stall_stop: opts.stall_stop,
        settings: ctx.settings.cloned(),
        approvals: approvals.cloned(),
        middleware: middleware.to_vec(),
        saved: SavedTotals::default(),
        parent_checkpoint,
    };
    let saved = rt.saved.clone();
    tools.host().bind(session_id, Arc::new(rt));
    saved
}

pub(crate) fn pick_candidate<'a>(
    db: &Path,
    candidates: &'a [zerith_providers::RouteCandidate],
) -> Option<&'a zerith_providers::RouteCandidate> {
    if let Ok(store) = Store::open(db) {
        if let Some(cand) = candidates.iter().find(|c| {
            store
                .is_account_available(
                    &c.account_id,
                    c.window_hours,
                    c.quota_tokens,
                    c.quota_requests,
                )
                .unwrap_or(true)
        }) {
            return Some(cand);
        }
    }
    candidates.first()
}

pub(crate) fn resolve_child_route(
    db: &Path,
    settings: &zerith_core::Settings,
    raw_model: &str,
    fallback_cfg: &ProviderConfig,
) -> (ProviderConfig, String) {
    let (gw, effective_model) = crate::resolve_gateway(settings, raw_model, fallback_cfg);
    match pick_candidate(db, &gw.candidates) {
        Some(cand) => (cand.config.clone(), cand.model.clone()),
        None => (fallback_cfg.clone(), effective_model),
    }
}

/// Turns what the tools queued into events: subagent states as they came, and
/// one `Tasks` snapshot if the list changed. Called by the loop between steps
/// and after each tool group.
pub(crate) fn flush(
    store: &Store,
    session_id: &str,
    tools: Option<&Registry>,
    on_event: &mut dyn FnMut(RunEvent),
) {
    let Some(tools) = tools else { return };
    let mut tasks = false;
    for e in tools.host().take_events() {
        match e {
            HostEvent::Subagent {
                id,
                name,
                state,
                summary,
                model,
            } => on_event(RunEvent::Subagent {
                id,
                name,
                state,
                summary,
                model,
            }),
            HostEvent::SubagentChange { id, change } => {
                on_event(RunEvent::SubagentChange { id, change });
            }
            HostEvent::Tasks => tasks = true,
            HostEvent::ToolProgress { tool, chunk } => {
                on_event(RunEvent::ToolProgress {
                    tool_call_id: None,
                    tool,
                    chunk,
                });
            }
        }
    }
    if tasks {
        if let Ok(items) = store.todo_list(session_id) {
            on_event(RunEvent::Tasks { items });
        }
    }
}

fn profile_limit() -> usize {
    crate::active_profile().limits().max_subagents
}

fn one_line(s: &str) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(200).collect()
}

/// One line the person can read: the child is doing *what*, to *what*. Never
/// the whole arguments and never the output; just enough to follow the card.
fn tool_activity(name: &str, raw_args: &str) -> String {
    let args: Value = serde_json::from_str(raw_args).unwrap_or(Value::Null);
    let flat = |s: &str| -> String {
        let line = one_line(s);
        if line.chars().count() > 90 {
            format!("{}…", line.chars().take(89).collect::<String>())
        } else {
            line
        }
    };
    let field = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let path = || {
        field("path")
            .or_else(|| field("file_path"))
            .or_else(|| field("filePath"))
    };
    match name {
        "shell" | "bash" | "powershell" | "remote_shell" | "monitor" => field("command")
            .map_or_else(
                || "executando um comando".to_string(),
                |c| format!("executando: {}", flat(c)),
            ),
        "read_file" | "view_image" => path().map_or_else(
            || "lendo um arquivo".to_string(),
            |p| format!("lendo {}", flat(p)),
        ),
        "write_file" => path().map_or_else(
            || "criando um arquivo".to_string(),
            |p| format!("criando {}", flat(p)),
        ),
        "edit_file" | "multi_edit" | "apply_patch" | "replace_files" | "patch" => path()
            .map_or_else(
                || "editando um arquivo".to_string(),
                |p| format!("editando {}", flat(p)),
            ),
        "list_dir" => path().map_or_else(
            || "listando uma pasta".to_string(),
            |p| format!("listando {}", flat(p)),
        ),
        "grep" => match (field("pattern"), path()) {
            (Some(q), Some(dir)) => format!("buscando \"{}\" em {}", flat(q), flat(dir)),
            (Some(q), None) => format!("buscando \"{}\"", flat(q)),
            _ => "buscando no código".to_string(),
        },
        "glob" => match (field("pattern"), path()) {
            (Some(p), Some(dir)) => format!("procurando {} em {}", flat(p), flat(dir)),
            (Some(p), None) => format!("procurando {}", flat(p)),
            _ => "procurando arquivos".to_string(),
        },
        "repo_map" => "mapeando o repositório".to_string(),
        "diagnostics" | "lsp" | "lsp_definition" | "lsp_references" | "lsp_hover"
        | "lsp_symbols" | "lsp_implementation" | "lsp_rename" => path().map_or_else(
            || "analisando o código".to_string(),
            |p| format!("analisando {}", flat(p)),
        ),
        "execute_code" | "code_exec" => "executando código".to_string(),
        "web_fetch" => field("url").map_or_else(
            || "buscando uma URL".to_string(),
            |u| format!("buscando {}", flat(u)),
        ),
        "web_search" => field("query").map_or_else(
            || "pesquisando na web".to_string(),
            |q| format!("pesquisando: {}", flat(q)),
        ),
        "skill" => field("name").map_or_else(
            || "carregando uma skill".to_string(),
            |n| format!("carregando a skill {n}"),
        ),
        "agent" => field("description").map_or_else(
            || "delegando a um subagente".to_string(),
            |d| format!("delegando: {}", flat(d)),
        ),
        "task_create" | "task_update" | "task_list" | "task_get" => {
            field("subject").or_else(|| field("id")).map_or_else(
                || "atualizando as tarefas".to_string(),
                |s| format!("tarefa: {}", flat(s)),
            )
        }
        "ask_user" => "perguntando ao usuário".to_string(),
        "memory" | "recall" | "learn" => field("action").or_else(|| field("query")).map_or_else(
            || "consultando a memória".to_string(),
            |a| format!("memória: {}", flat(a)),
        ),
        "session_search" => field("query").map_or_else(
            || "buscando na conversa".to_string(),
            |q| format!("buscando na conversa: {}", flat(q)),
        ),
        "process" => {
            let action = field("action").unwrap_or("gerenciando");
            match field("id") {
                Some(id) => format!("processo {action}: {id}"),
                None => format!("processo: {action}"),
            }
        }
        _ if name.starts_with("net_") => field("host").or_else(|| field("ip")).map_or_else(
            || format!("rede: {name}"),
            |h| format!("{name}: {}", flat(h)),
        ),
        _ => field("description").or_else(|| field("url")).map_or_else(
            || format!("usando {name}"),
            |d| format!("{name}: {}", flat(d)),
        ),
    }
}

/// "45s" / "2min05s": how long the child has been silent.
fn human_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}min{:02}s", secs / 60, secs % 60)
    }
}

/// Appended to `agent_manage` when it returns the same answer twice: the child
/// reports when it finishes, so polling again only spends steps.
const AGENT_POLL_NOTE: &str = "\n\n[O estado não mudou desde a última consulta. Não repita `agent_manage` em loop: os subagentes entregam o resultado quando terminam (o turno espera por eles ao encerrar). Faça outro trabalho ou encerre o turno com o estado atual.]";

/// Whether a `agent_manage` answer is unchanged for the second time. Keyed by
/// session plus target, reset whenever the answer changes; this is the same
/// idea as Hermes' process wait policy, without refusing the call or killing
/// the turn: polling stays possible, it just stops being silent.
fn agent_poll_note(key: &str, answer: &str) -> Option<&'static str> {
    static POLLS: OnceLock<Mutex<HashMap<String, (String, u32)>>> = OnceLock::new();
    let mut polls = POLLS.get_or_init(Default::default).lock().ok()?;
    let count = match polls.get(key) {
        Some((previous, count)) if previous.as_str() == answer => count.saturating_add(1),
        _ => 1,
    };
    if polls.len() >= 128 && !polls.contains_key(key) {
        if let Some(oldest) = polls.keys().next().cloned() {
            polls.remove(&oldest);
        }
    }
    polls.insert(key.to_string(), (answer.to_string(), count));
    (count >= 2).then_some(AGENT_POLL_NOTE)
}

/// Sends one child event to whoever shows it: the parent's gate when the turn
/// relays (prompt in the root chat), else the tool call's sink. Used by the
/// stall watchdog, which runs on its own thread.
fn relay_child(approvals: Option<&ApprovalGate>, sink: Option<&EventSink>, ev: RunEvent) {
    match (approvals, sink) {
        (Some(g), _) => g.relay(ev),
        (None, Some(s)) => {
            if let RunEvent::Subagent {
                id,
                name,
                state,
                summary,
                model,
            } = ev
            {
                s.push(HostEvent::Subagent {
                    id,
                    name,
                    state,
                    summary,
                    model,
                });
            }
        }
        (None, None) => {}
    }
}

impl Runtime {
    fn db(&self) -> Result<&PathBuf, String> {
        self.db
            .as_ref()
            .ok_or_else(|| "indisponível: o banco desta sessão é em memória".to_string())
    }
}

fn mode_strictness(m: Mode) -> u8 {
    match m {
        Mode::Plan => 5,
        Mode::DontAsk => 4,
        Mode::Default => 3,
        Mode::AcceptEdits => 2,
        Mode::AutoSafe => 1,
        Mode::Bypass => 0,
    }
}

fn child_policy(parent: &Policy, permission_mode: Option<&str>) -> Policy {
    let mut policy = parent.clone();
    if let Some(m) = permission_mode.and_then(Mode::parse) {
        if mode_strictness(m) > mode_strictness(parent.mode()) {
            // A definition may only make a child stricter, never looser. Its
            // own handle: the parent's live one would win over `mode`.
            policy = policy.with_handle(ModeHandle::new(m));
        }
    }
    policy
}

impl Services for Runtime {
    fn agent(
        &self,
        session: &str,
        req: AgentRequest,
        cancel: &Cancel,
        deadline: Instant,
        sink: EventSink,
    ) -> Result<String, String> {
        let db = self.db()?.clone();
        let depth = self.depth + 1;
        if depth > MAX_DEPTH {
            return Err(format!(
                "profundidade máxima de {MAX_DEPTH} níveis de subagente atingida"
            ));
        }
        let resolved = resolve_agent(&self.policy.workspace, req.agent.as_deref())?;
        // Visual work used to be refused once at the root. The model decides
        // what to delegate; the child gets the method a redesign needs and
        // the parent a reminder to check the screen itself.
        let visual = !matches!(resolved.allow, Allow::ReadOnly | Allow::Network)
            && is_visual_work(&req.prompt);
        let network = resolved.allow == Allow::Network;
        let registry = child_registry(&self.base, &resolved, depth);
        let policy = child_policy(&self.policy, resolved.def.permission_mode.as_deref());
        let id = format!("sub-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
        let mut settings = self.settings.clone().unwrap_or_else(|| {
            zerith_core::Settings::load(
                &zerith_core::Paths::resolve(),
                Some(&self.policy.workspace),
            )
            .settings
        });
        let raw_model = self
            .executor_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                settings.routing.resolve_subagent_model(
                    &resolved.name,
                    req.model.as_deref(),
                    resolved.def.model.as_deref(),
                    &self.model,
                )
            });
        let raw_model = with_parent_fallback(&mut settings, &raw_model, &self.model);
        let (cfg, model) = resolve_child_route(&db, &settings, &raw_model, &self.cfg);
        // A level the model wrote that no provider knows is dropped, not sent.
        let asked = req
            .effort
            .as_deref()
            .filter(|e| agents::EFFORTS.contains(&e.trim().to_ascii_lowercase().as_str()));
        let inherit_cap = executor_effort_cap(
            self.orchestrator,
            &resolved.name,
            resolved.allow == Allow::Def,
            &req.prompt,
        );
        let effort = settings.routing.resolve_subagent_effort(
            asked,
            resolved.def.effort.as_deref(),
            self.effort.as_deref(),
            inherit_cap,
        );
        let steps = resolved
            .def
            .max_turns
            .map(|n| n as usize)
            .or(settings.routing.subagent_max_steps)
            .unwrap_or(match resolved.allow {
                Allow::ReadOnly => DEFAULT_READ_ONLY_CHILD_STEPS,
                _ => DEFAULT_CHILD_STEPS,
            })
            .clamp(1, 400);
        let name = resolved.name.clone();
        // The very same agent and prompt already running in this conversation:
        // follow that child instead of paying for the same task twice.
        if let Some((id, running)) = children_of(session)
            .into_iter()
            .find(|(_, c)| c.agent == name && c.prompt == req.prompt && c.skills == req.skills)
        {
            return Ok(format!(
                "{id} já está executando esta mesma tarefa ({}); use agent_manage action=list ou result — outra sessão não foi aberta",
                if running.background {
                    "segundo plano"
                } else {
                    "primeiro plano"
                }
            ));
        }
        let description = req.description.clone();
        let bg_cancel = Cancel::default();
        let spec = ChildSpec {
            db,
            cfg,
            policy,
            registry,
            parent: session.to_string(),
            title: format!("subagente: {}", req.description),
            prompt: if visual {
                format!("{}{VISUAL_CHILD_NOTE}", req.prompt)
            } else {
                req.prompt.clone()
            },
            model,
            raw_model: Some(raw_model),
            def: Some(resolved.def),
            skills_root: self.skills_root.clone(),
            skills: if req.skills.is_empty() {
                design_skills_for(self.skills_root.as_ref(), &req.prompt)
            } else {
                req.skills.clone()
            },
            scope: None,
            max_steps: steps,
            effort,
            depth,
            gate: Some(self.gate.clone()),
            // A background child outlives the call: its own token, pulled by
            // the turn that started it when that turn ends or stops.
            cancel: if req.background {
                bg_cancel.clone()
            } else {
                cancel.clone()
            },
            deadline: Some(if req.background {
                Instant::now() + BACKGROUND_LIMIT
            } else {
                deadline
            }),
            stall_notice: self.stall_notice,
            stall_stop: self.stall_stop,
            sink: Some(sink.clone()),
            settings: Some(settings),
            approvals: self.approvals.clone(),
            announce: Some((id.clone(), format!("{name}: {description}"))),
            isolation: req.isolation.clone(),
            parent_checkpoint: self.parent_checkpoint.clone(),
            control: Some(Control::new(
                session,
                format!("{name}: {description}"),
                name.clone(),
                req.prompt.clone(),
                req.skills.clone(),
                req.background,
                steps,
            )),
            handoff: handoff_files(
                &zerith_tools::session_reads(session),
                &req.prompt,
                &self.policy.workspace,
            ),
        };
        let totals = self.saved.clone();
        let mut middleware = self.middleware.clone();
        if network {
            middleware.insert(0, Arc::new(crate::network_mode::ReadsOnly));
        }
        // Only the first level takes a permit; deeper children run under it.
        let permit_gate = (self.depth == 0).then(|| (self.gate.clone(), self.limit));
        let limit = self.limit.unwrap_or_else(profile_limit);
        let announce = {
            let sink = sink.clone();
            let (id, name, description) = (id.clone(), name.clone(), description.clone());
            let child_model = spec.model.clone();
            move |state: &str, summary: &str| {
                sink.push(HostEvent::Subagent {
                    id: id.clone(),
                    name: format!("{name}: {description}"),
                    state: state.into(),
                    summary: if state == "running" {
                        one_line(summary)
                    } else {
                        zerith_security::redact_exact(summary)
                            .chars()
                            .take(2400)
                            .collect()
                    },
                    model: child_model.clone(),
                });
            }
        };
        let listed = Listed(id.clone());
        if let (Ok(mut m), Some(c)) = (live().lock(), &spec.control) {
            m.insert(id.clone(), c.clone());
        }
        let bg_control = spec.control.clone();
        let work = move || -> Result<String, String> {
            let _listed = listed;
            // Waiting for a permit must be visible: without it the card says
            // "iniciando..." for as long as the running children take.
            if let Some((gate, _)) = &permit_gate {
                let used = gate.in_use();
                if used >= limit {
                    announce(
                        "running",
                        &format!("aguardando vaga ({used}/{limit} subagentes rodando)"),
                    );
                }
            }
            // The permit is held for the whole child, and never for a plain
            // wait: acquiring honours cancel and the call's deadline.
            let _permit = match permit_gate {
                Some((gate, _)) => Some(gate.acquire(limit, &spec.cancel, spec.deadline)?),
                None => None,
            };
            announce("running", "iniciando...");
            match run_child_with(spec, &middleware) {
                Ok(o) => {
                    if let Ok(mut t) = totals.lock() {
                        t.add(o.saved);
                    }
                    announce("done", &o.text);
                    Ok(if visual {
                        format!("{}{VISUAL_PARENT_NOTE}", o.text)
                    } else {
                        o.text
                    })
                }
                Err(ChildError::Stopped(text, s)) => {
                    if let Ok(mut t) = totals.lock() {
                        t.add(s);
                    }
                    announce("cancelled", &text);
                    Ok(text)
                }
                Err(ChildError::StepLimit(text, s)) => {
                    if let Ok(mut t) = totals.lock() {
                        t.add(s);
                    }
                    announce("limited", &text);
                    Ok(format!(
                        "[resultado parcial: limite de passos]\n{text}\n{SPLIT_REST}"
                    ))
                }
                Err(ChildError::TimedOutPartial(text, s)) => {
                    if let Ok(mut t) = totals.lock() {
                        t.add(s);
                    }
                    // Its own state: the card said "limite atingido", the
                    // step limit's words, for a child out of time.
                    announce("timed_out", &text);
                    // What it did is in the files and in its last text: redoing
                    // it from scratch threw away a child's 15 minutes of work.
                    Ok(format!(
                        "[resultado parcial: tempo esgotado]\n{text}\n{SPLIT_REST}"
                    ))
                }
                Err(ChildError::Stalled(text, s)) => {
                    if let Ok(mut t) = totals.lock() {
                        t.add(s);
                    }
                    // Its own state, so the card and the desktop notification
                    // say "travou", not a generic "falhou".
                    announce("stalled", &text);
                    Err(format!("subagente travado: {text}"))
                }
                Err(e) => {
                    let state = if e == ChildError::Cancelled {
                        "cancelled"
                    } else {
                        "failed"
                    };
                    announce(state, &e.to_string());
                    Err(format!("subagente falhou: {e}"))
                }
            }
        };
        if !req.background {
            return work();
        }
        let slot = Arc::new(BgSlot {
            parent: session.to_string(),
            name: format!("{name}: {description}"),
            cancel: bg_cancel,
            state: Mutex::new(Bg::Running),
            control: bg_control,
        });
        background()
            .lock()
            .map_err(|_| "registro corrompido".to_string())?
            .insert(id.clone(), slot.clone());
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                .unwrap_or_else(|_| Err("o subagente entrou em pânico".into()));
            if let Ok(mut st) = slot.state.lock() {
                *st = match r {
                    Ok(t) => Bg::Done(t),
                    Err(e) => Bg::Failed(e),
                };
            }
        });
        Ok(format!(
            "{id} iniciado em segundo plano. Siga com a sua parte: o resultado chega sozinho, como mensagem, no passo em que ele terminar. Use agent_manage action=result só para esperar quando não houver mais nada a fazer."
        ))
    }

    fn agent_result(
        &self,
        session: &str,
        id: &str,
        cancel: &Cancel,
        deadline: Instant,
    ) -> Result<String, String> {
        let slot = background()
            .lock()
            .map_err(|_| "registro corrompido".to_string())?
            .get(id)
            .cloned()
            .filter(|s| s.parent == session);
        let Some(slot) = slot else {
            return redeliver(session, id)
                .unwrap_or_else(|| Err(format!("subagente desconhecido: {id}")));
        };
        // Wait for the child instead of answering "running" at once: an
        // instant answer is what sent orchestrators into list/result loops.
        // But not for all of it: after a few minutes the parent gets the
        // child's progress, to check on it and to go on with its own part.
        // The pipeline pumps the child's approvals and progress meanwhile.
        let until = deadline.min(Instant::now() + RESULT_WAIT);
        let done = loop {
            if let Some(r) = slot.result() {
                break Some(r);
            }
            if cancel.is_cancelled() || Instant::now() >= until {
                break None;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let Some(r) = done else {
            let running = live()
                .lock()
                .ok()
                .and_then(|m| m.get(id).cloned())
                .map_or_else(|| format!("{id}: running"), |c| c.progress(id));
            return Ok(
                match agent_poll_note(&format!("{session}:result:{id}"), &running) {
                    Some(note) => format!("{running}{note}"),
                    None => running,
                },
            );
        };
        // Collected: the turn's end has nothing left to hand over for it.
        if let Ok(mut m) = background().lock() {
            m.remove(id);
        }
        remember_delivered(session, &(id.to_string(), slot.name.clone(), r.clone()));
        r
    }

    fn agent_control(
        &self,
        session: &str,
        op: &str,
        args: &Value,
        cancel: &Cancel,
        deadline: Instant,
    ) -> Result<String, String> {
        if op == "list" {
            // A list while background children run and none has finished
            // waits a little for one to finish: an instant identical answer
            // is what made orchestrators poll list/sleep in a loop.
            let until = deadline.min(Instant::now() + LIST_WAIT);
            while children_of(session).iter().any(|(_, c)| c.background)
                && !background_finished(session)
                && !cancel.is_cancelled()
                && Instant::now() < until
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            let mut lines: Vec<String> = children_of(session)
                .iter()
                .map(|(id, c)| {
                    let steps = c.steps.load(Ordering::Relaxed);
                    format!(
                        "{id} · {} · passo {steps} de {} · rodando{}",
                        c.name,
                        c.max_steps.max(steps),
                        if c.background { " (segundo plano)" } else { "" }
                    )
                })
                .collect();
            // Ended in the background, not collected yet.
            if let Ok(m) = background().lock() {
                let mut done: Vec<String> = m
                    .iter()
                    .filter(|(_, s)| s.parent == session && s.result().is_some())
                    .map(|(id, s)| {
                        format!(
                            "{id} · {} · terminou; o resultado chega sozinho no próximo passo",
                            s.name
                        )
                    })
                    .collect();
                done.sort();
                lines.extend(done);
            }
            // Already handed over: listed so a compacted parent can read it again.
            if let Ok(v) = delivered().lock() {
                lines.extend(v.iter().filter(|(s, _)| s == session).map(|(_, (id, name, r))| {
                    let how = if r.is_ok() { "terminou" } else { "falhou" };
                    format!("{id} · {name} · {how}, resultado já entregue (agent_manage action=result id={id} repete o texto)")
                }));
            }
            let answer = if lines.is_empty() {
                "nenhum subagente ativo".to_string()
            } else {
                lines.join("\n")
            };
            return Ok(match agent_poll_note(&format!("{session}:list"), &answer) {
                Some(note) => format!("{answer}{note}"),
                None => answer,
            });
        }
        let id = args["id"].as_str().unwrap_or("").trim();
        let c = live()
            .lock()
            .ok()
            .and_then(|m| m.get(id).cloned())
            .filter(|c| c.parent == session)
            .ok_or_else(|| format!("subagente não está rodando: {id}"))?;
        match op {
            "send" => {
                let msg = args["message"].as_str().unwrap_or("").trim();
                if msg.is_empty() {
                    return Err("`message` vazia".into());
                }
                if !c.send(format!("[mensagem do orquestrador] {msg}")) {
                    return Err(format!(
                        "{id} já terminou; busque com agent_manage action=result"
                    ));
                }
                Ok(format!("entregue a {id}; ele lê no próximo passo"))
            }
            "stop" => {
                c.stop();
                if !c.background {
                    return Ok(format!(
                        "{id} parado; o que ele produziu volta na chamada `agent` dele"
                    ));
                }
                // Background: wait for it to wrap up and hand its text back
                // here, so the turn's end has nothing left to report for it.
                let until = Instant::now() + Duration::from_secs(15);
                loop {
                    let slot = background().lock().ok().and_then(|m| m.get(id).cloned());
                    let Some(slot) = slot else {
                        return Ok(format!("{id} parado"));
                    };
                    if let Some(r) = slot.result() {
                        if let Ok(mut m) = background().lock() {
                            m.remove(id);
                        }
                        return r;
                    }
                    if Instant::now() >= until {
                        return Ok(format!(
                            "{id} parando; busque o resto com agent_manage action=result"
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            _ => Err(format!("operação desconhecida: {op}")),
        }
    }

    fn investigate(
        &self,
        session: &str,
        args: &Value,
        cancel: &Cancel,
        deadline: Instant,
        sink: EventSink,
    ) -> Result<String, String> {
        let ask = |description: String, prompt: String, until: Instant| {
            let req = AgentRequest {
                description,
                prompt,
                agent: Some("investigador".into()),
                ..AgentRequest::default()
            };
            self.agent(session, req, cancel, until, sink.clone())
        };
        crate::case::run(self.db()?, session, args, cancel, deadline, &ask)
    }

    fn tasks(&self, session: &str, op: &str, args: &Value) -> Result<String, String> {
        if let Some(st) = &self.settings {
            crate::tasks::completion_hook(
                self.db()?,
                st,
                &self.policy.workspace,
                session,
                op,
                args,
            )?;
        }
        crate::tasks::run(self.db()?, session, op, args)
    }

    fn skill(&self, name: &str) -> Result<SkillLoad, String> {
        let lib = self
            .skills_root
            .as_ref()
            .ok_or_else(|| "nenhuma biblioteca de skills neste turno".to_string())?;
        // An old name (another skill or a memory cites it) loads what it was
        // joined into.
        let name = &lib.resolve(name);
        let mut body = lib
            .skill_body(name)
            .ok_or_else(|| format!("skill não encontrada ou desativada: {name}"))?;
        let _ = lib.record_use(name);
        // Bodies cite `scripts/x.py` relative to their folder; without it the
        // model runs them from the workspace and they are not there.
        if let Some(dir) = lib.skill_dir(name) {
            body = format!(
                "[Pasta da skill: {} (caminhos como scripts/ e references/ citados abaixo são relativos a ela)]\n\n{body}",
                dir.display()
            );
        }
        Ok(SkillLoad {
            body,
            allowed_tools: lib.allowed_tools(name).ok().flatten(),
        })
    }

    fn skills_root(&self) -> Option<zerith_skills::Library> {
        self.skills_root.clone()
    }

    fn session_search(&self, args: &Value) -> Result<String, String> {
        let store = Store::open(self.db()?).map_err(|e| e.to_string())?;
        search_store_messages(&store, args)
    }

    fn apply_edit_fallback(
        &self,
        path: &Path,
        file_text: &str,
        old_string: &str,
        new_string: &str,
        cancel: &Cancel,
    ) -> Result<Option<String>, String> {
        crate::fast_apply::apply_edit(
            self.settings.as_ref(),
            &self.cfg,
            path,
            file_text,
            old_string,
            new_string,
            cancel,
        )
    }
}

/// Discovery (`query` only), read (`session_id`), scroll
/// (`session_id` + `around_message_id`) or search inside one session
/// (`session_id` + `query`). Hides `subagent` children from discovery: their
/// text belongs to the child, not to the conversation the person had.
pub(crate) fn search_store_messages(store: &Store, args: &Value) -> Result<String, String> {
    let limit = args["limit"].as_u64().unwrap_or(10).clamp(1, 30) as usize;
    let query = args["query"].as_str().unwrap_or("").trim();
    let Some(sid) = args["session_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        if query.is_empty() {
            return Err("informe `query` ou `session_id`".into());
        }
        let hits = store
            .search_messages_filtered(query, limit, Some(zerith_sessions::SessionSource::Subagent))
            .map_err(|e| e.to_string())?;
        return Ok(format_hits(store, &hits));
    };
    // The 8-character id the results show (and a title) must work too: a
    // plan turn asked for `329244b7` twice and got "não encontrada".
    let session = store.resolve_session(sid).map_err(|e| match e {
        zerith_sessions::names::ResolveError::NotFound(_) => {
            format!("sessão não encontrada: {sid}")
        }
        other => other.to_string(),
    })?;
    let short: String = session.id.chars().take(8).collect();
    let header = format!("[sessão \"{}\" · {short}]", session.title);
    if let Some(mid) = args["around_message_id"].as_i64() {
        let window = args["window"].as_u64().unwrap_or(5).clamp(1, 20) as usize;
        let msgs = store
            .messages_around(&session.id, mid, window)
            .map_err(|e| e.to_string())?;
        if msgs.is_empty() {
            return Ok(format!("{header}\nnada ao redor da mensagem #{mid}"));
        }
        return Ok(format!("{header}\n{}", format_messages(&msgs)));
    }
    if !query.is_empty() {
        let hits = store
            .search_messages_in(&session.id, query, limit)
            .map_err(|e| e.to_string())?;
        if hits.is_empty() {
            return Ok(format!("{header}\nnenhuma mensagem com esses termos"));
        }
        let lines: Vec<String> = hits
            .iter()
            .map(|h| format!("[{}] {}", h.message_id, one_line(&h.snippet)))
            .collect();
        return Ok(format!("{header}\n{}", lines.join("\n")));
    }
    let msgs = store
        .recent_messages(&session.id, limit)
        .map_err(|e| e.to_string())?;
    Ok(format!("{header}\n{}", format_messages(&msgs)))
}

fn format_hits(store: &Store, hits: &[zerith_sessions::MessageHit]) -> String {
    if hits.is_empty() {
        return "nenhuma mensagem encontrada em sessões anteriores".into();
    }
    let mut titles: HashMap<String, String> = HashMap::new();
    let mut lines = Vec::with_capacity(hits.len());
    for hit in hits {
        let title = if let Some(t) = titles.get(&hit.session_id) {
            t.clone()
        } else {
            let t = store
                .session(&hit.session_id)
                .ok()
                .flatten()
                .map(|s| s.title)
                .unwrap_or_else(|| "sem título".into());
            titles.insert(hit.session_id.clone(), t.clone());
            t
        };
        let short: String = hit.session_id.chars().take(8).collect();
        let snippet = one_line(&hit.snippet);
        lines.push(format!(
            "[{short} · \"{title}\"] [#{}] {snippet}",
            hit.message_id
        ));
    }
    lines.join("\n")
}

fn format_messages(msgs: &[zerith_sessions::Message]) -> String {
    msgs.iter()
        .map(|m| {
            let who = match m.tool_name.as_deref() {
                Some(tool) => format!("{} ({tool})", m.role.as_str()),
                None => m.role.as_str().to_string(),
            };
            format!("#{} {who}: {}", m.id, clip_chars(&m.content, 600))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn clip_chars(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// A child summary this long (or longer) crowds the parent's context without
/// adding useful detail; Hermes caps it too.
const CHILD_SUMMARY_CHARS: usize = 12_000;

fn cap_summary(text: String) -> String {
    if text.chars().count() <= CHILD_SUMMARY_CHARS {
        return text;
    }
    let cut: String = text.chars().take(CHILD_SUMMARY_CHARS).collect();
    format!(
        "{cut}\n\n[resumo cortado em {CHILD_SUMMARY_CHARS} caracteres; o restante está na sessão do subagente]"
    )
}

#[cfg(test)]
mod session_search_tests {
    use super::*;
    use zerith_sessions::{NewMessage, SessionSource};

    #[test]
    fn session_search_returns_matching_prior_messages() {
        let store = Store::open_in_memory().unwrap();
        let s = store
            .create_session("Auditoria BGP AS65001", SessionSource::Native)
            .unwrap();
        store
            .append(
                &s.id,
                &NewMessage::new(Role::User, "Verificar sessão BGP neighbor 192.0.2.1"),
            )
            .unwrap();
        let res = search_store_messages(&store, &serde_json::json!({"query": "BGP", "limit": 10}))
            .unwrap();
        assert!(res.contains("Auditoria BGP AS65001"), "{res}");
        assert!(res.contains("192.0.2.1"), "{res}");
    }

    #[test]
    fn session_search_reads_searches_and_scrolls_one_session() {
        let store = Store::open_in_memory().unwrap();
        let s = store
            .create_session("Plano de migração", SessionSource::Native)
            .unwrap();
        let mut ids = Vec::new();
        for text in [
            "primeira mensagem",
            "segunda: decidir janela",
            "terceira: BGP confirmado",
            "quarta: rollback",
            "quinta: encerrar",
        ] {
            ids.push(
                store
                    .append(&s.id, &NewMessage::new(Role::User, text))
                    .unwrap(),
            );
        }
        // Read: newest messages, numbered.
        let read =
            search_store_messages(&store, &serde_json::json!({"session_id": s.id, "limit": 2}))
                .unwrap();
        assert!(read.contains("quinta: encerrar"), "{read}");
        assert!(!read.contains("primeira mensagem"), "{read}");

        // Scroll: one around the middle message.
        let around = search_store_messages(
            &store,
            &serde_json::json!({
                "session_id": s.id, "around_message_id": ids[2], "window": 1
            }),
        )
        .unwrap();
        assert!(around.contains("segunda: decidir janela"), "{around}");
        assert!(around.contains("terceira: BGP confirmado"), "{around}");
        assert!(around.contains("quarta: rollback"), "{around}");
        assert!(!around.contains("primeira mensagem"), "{around}");
        assert!(!around.contains("quinta: encerrar"), "{around}");

        // Search inside the session.
        let inside = search_store_messages(
            &store,
            &serde_json::json!({"session_id": s.id, "query": "rollback"}),
        )
        .unwrap();
        assert!(inside.contains("quarta:"), "{inside}");
        assert!(inside.contains("[rollback]"), "{inside}");
        assert!(!inside.contains("terceira"), "{inside}");

        // The 8-character id the results print opens the same session.
        let short: String = s.id.chars().take(8).collect();
        let by_short = search_store_messages(
            &store,
            &serde_json::json!({"session_id": short, "around_message_id": ids[2], "window": 1}),
        )
        .unwrap();
        assert!(by_short.contains("terceira: BGP confirmado"), "{by_short}");
        let missing = search_store_messages(&store, &serde_json::json!({"session_id": "ffffffff"}));
        assert!(missing.unwrap_err().contains("não encontrada"));
    }

    #[test]
    fn a_huge_child_summary_is_capped() {
        let big = "x".repeat(CHILD_SUMMARY_CHARS + 10);
        let out = cap_summary(big);
        assert!(out.contains("resumo cortado"), "{out}");
        assert!(out.chars().count() < CHILD_SUMMARY_CHARS + 200);
    }

    #[test]
    fn discovery_hides_subagent_sessions() {
        let store = Store::open_in_memory().unwrap();
        let parent = store
            .create_session("Conversa principal sobre BGP", SessionSource::Native)
            .unwrap();
        store
            .append(
                &parent.id,
                &NewMessage::new(Role::User, "configurar BGP no vizinho"),
            )
            .unwrap();
        let child = store
            .create_session("filho: BGP interno", SessionSource::Subagent)
            .unwrap();
        store
            .append(
                &child.id,
                &NewMessage::new(Role::User, "BGP do filho não deve aparecer"),
            )
            .unwrap();
        let res = search_store_messages(&store, &serde_json::json!({"query": "BGP"})).unwrap();
        assert!(res.contains("Conversa principal"), "{res}");
        assert!(!res.contains("filho: BGP interno"), "{res}");
    }
}

#[cfg(test)]
mod effort_cap_tests {
    use super::*;

    /// The cap is for an orchestrator's executor writing an app; a network
    /// task, a single-model turn's child and a defined agent keep the
    /// parent's level.
    #[test]
    fn only_an_orchestrators_executor_on_code_is_capped() {
        let app = "Crie o backend Rust do app em src-tauri: db.rs, commands.rs e monitor.rs; \
            rode cargo test.";
        assert_eq!(
            executor_effort_cap(true, "executor", false, app),
            Some("medium")
        );
        // Production gear: never capped, even under an orchestrator.
        for net in [
            "Conecte na OLT Huawei do POP Centro e libere a VLAN 120 na ONU 0/1/3.",
            "Ajuste o firewall do MikroTik da borda e confira as rotas BGP.",
            "reinicie a OLT do bloco B",
        ] {
            assert_eq!(
                executor_effort_cap(true, "executor", false, net),
                None,
                "{net}"
            );
        }
        // A single-model turn delegating: children inherit as before.
        assert_eq!(executor_effort_cap(false, "executor", false, app), None);
        // Not the built-in executor, or a definition the person wrote.
        assert_eq!(executor_effort_cap(true, "explore", false, app), None);
        assert_eq!(executor_effort_cap(true, "executor", true, app), None);
        // An app about networks is still code work.
        let noc = "Crie o frontend React do painel NOC que lista roteadores e OLTs, com \
            gráfico de latência em SVG e tela de cadastro.";
        assert_eq!(
            executor_effort_cap(true, "executor", false, noc),
            Some("medium")
        );
    }
}

#[cfg(test)]
mod worktree_tests {
    use super::*;

    fn git(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git deve estar disponível no ambiente de teste")
    }

    #[test]
    fn worktree_guard_cleans_up_clean_and_preserves_dirty_with_diff_stat() {
        let base = std::env::temp_dir().join(format!(
            "zerith-wt-repo-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        assert!(git(&base, &["init"]).status.success());
        assert!(git(&base, &["config", "user.email", "test@zerith.local"])
            .status
            .success());
        assert!(git(&base, &["config", "user.name", "Zerith Test"])
            .status
            .success());
        std::fs::write(base.join("app.txt"), "linha1\n").unwrap();
        assert!(git(&base, &["add", "app.txt"]).status.success());
        assert!(git(&base, &["commit", "-m", "init"]).status.success());

        // 1. Clean worktree is removed automatically on finish().
        let clean = WorktreeGuard::enter(&base, "clean-sub").unwrap();
        let clean_path = clean.worktree_dir.clone();
        assert!(clean_path.exists());
        assert!(clean.finish().is_none());
        assert!(!clean_path.exists(), "worktree limpo deveria ser removido");

        // 2. Dirty worktree is preserved and returns a diff-stat note.
        let dirty = WorktreeGuard::enter(&base, "dirty-sub").unwrap();
        let dirty_path = dirty.worktree_dir.clone();
        std::fs::write(dirty_path.join("app.txt"), "linha1\nlinha2\n").unwrap();
        let note = dirty.finish().expect("worktree sujo deve retornar nota");
        assert!(note.contains("app.txt"), "{note}");
        assert!(dirty_path.exists(), "worktree sujo deve ser preservado");

        // 3. An error path only drops the guard: dirty edits survive that too.
        let dropped = WorktreeGuard::enter(&base, "dropped-sub").unwrap();
        let dropped_path = dropped.worktree_dir.clone();
        std::fs::write(
            dropped_path.join("app.txt"),
            "editado
",
        )
        .unwrap();
        drop(dropped);
        assert!(
            dropped_path.exists(),
            "drop não pode apagar edições pendentes"
        );

        for p in [&dirty_path, &dropped_path] {
            let _ = git(
                &base,
                &["worktree", "remove", "--force", &p.to_string_lossy()],
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn child_policy_only_tightens_never_loosens() {
        let ws = std::path::Path::new(".");
        let p_bypass = Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            Mode::Bypass,
            ws,
        )
        .with_handle(ModeHandle::new(Mode::Bypass));
        let p_accept = Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            Mode::AcceptEdits,
            ws,
        )
        .with_handle(ModeHandle::new(Mode::AcceptEdits));
        let p_plan = Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            Mode::Plan,
            ws,
        )
        .with_handle(ModeHandle::new(Mode::Plan));

        assert_eq!(
            child_policy(&p_bypass, Some("dontAsk")).mode(),
            Mode::DontAsk
        );
        assert_eq!(
            child_policy(&p_accept, Some("dontAsk")).mode(),
            Mode::DontAsk
        );
        assert_eq!(
            child_policy(&p_bypass, Some("default")).mode(),
            Mode::Default
        );
        assert_eq!(child_policy(&p_bypass, Some("plan")).mode(), Mode::Plan);

        // Parent's live handle must stay unaffected.
        assert_eq!(p_bypass.mode(), Mode::Bypass);
        assert_eq!(p_accept.mode(), Mode::AcceptEdits);

        // Looser child mode never weakens parent.
        assert_eq!(child_policy(&p_plan, Some("dontAsk")).mode(), Mode::Plan);
        assert_eq!(
            child_policy(&p_plan, Some("bypassPermissions")).mode(),
            Mode::Plan
        );
        let p_dont_ask = Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            Mode::DontAsk,
            ws,
        );
        assert_eq!(
            child_policy(&p_dont_ask, Some("acceptEdits")).mode(),
            Mode::DontAsk
        );
    }

    #[test]
    fn subagent_raw_model_keeps_openrouter_route_without_double_parsing() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use zerith_core::settings::{AccountEntry, ProviderEntry, WireProtocol};
        use zerith_providers::{Protocol, ProviderKind};
        use zerith_sessions::SessionSource;

        fn spawn_mock(reply_text: &str) -> (String, Arc<Mutex<Vec<Value>>>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let log = seen.clone();
            let body_text = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                 data: {}\n\n\
                 data: [DONE]\n\n",
                serde_json::json!({"choices":[{"delta":{"content": reply_text}}]})
            );
            std::thread::spawn(move || {
                for _ in 0..2 {
                    let Ok((mut sock, _)) = listener.accept() else {
                        return;
                    };
                    let mut r = BufReader::new(sock.try_clone().unwrap());
                    let mut first = String::new();
                    if r.read_line(&mut first).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut len = 0usize;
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
                    let _ = sock.write_all(body_text.as_bytes());
                }
            });
            (url, seen)
        }

        let (or_url, or_seen) = spawn_mock("ok from openrouter");
        let (ant_url, ant_seen) = spawn_mock("wrong anthropic route");

        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
        let db = dir.path().join("z.db");
        let store = Store::open(&db).unwrap();
        let parent = store
            .create_session("parent", SessionSource::Native)
            .unwrap();

        let mut settings = zerith_core::Settings::default();
        settings.providers.push(ProviderEntry {
            name: "openrouter".into(),
            protocol: Some(WireProtocol::OpenAi),
            base_url: Some(or_url.clone()),
            ..Default::default()
        });
        settings.providers.push(ProviderEntry {
            name: "anthropic".into(),
            protocol: Some(WireProtocol::OpenAi),
            base_url: Some(ant_url.clone()),
            ..Default::default()
        });
        settings.accounts.push(AccountEntry {
            id: "or-acc".into(),
            provider: "openrouter".into(),
            base_url: Some(or_url.clone()),
            protocol: Some(WireProtocol::OpenAi),
            enabled: true,
            ..Default::default()
        });
        settings.accounts.push(AccountEntry {
            id: "ant-acc".into(),
            provider: "anthropic".into(),
            base_url: Some(ant_url),
            protocol: Some(WireProtocol::OpenAi),
            enabled: true,
            ..Default::default()
        });

        let mut fallback_cfg = ProviderConfig::new(ProviderKind::OpenAi).with_key("k");
        fallback_cfg.base_url = or_url; // same URL: the account inherits key "k", so CI needs no real key
        fallback_cfg.protocol = Protocol::OpenAi;

        let rt = Runtime {
            db: Some(db.clone()),
            cfg: fallback_cfg,
            policy: Policy::new(
                zerith_security::preset("workspace-write").unwrap(),
                Mode::Bypass,
                dir.path(),
            ),
            base: Registry::new(),
            skills_root: None,
            model: "gpt-4o".into(),
            executor_model: Some("openrouter/anthropic/claude-sonnet-4".into()),
            orchestrator: false,
            effort: Some("low".into()),
            depth: 0,
            gate: Gate::new(),
            limit: Some(2),
            stall_notice: None,
            stall_stop: None,
            settings: Some(settings),
            approvals: None,
            middleware: Vec::new(),
            saved: SavedTotals::default(),
            parent_checkpoint: None,
        };

        let sink = rt.base.host().sink();
        let out = rt
            .agent(
                &parent.id,
                AgentRequest {
                    description: "exec".into(),
                    prompt: "diga oi".into(),
                    agent: Some("explore".into()),
                    model: None,
                    effort: None,
                    background: false,
                    isolation: None,
                    skills: Vec::new(),
                },
                &Cancel::default(),
                Instant::now() + Duration::from_secs(10),
                sink,
            )
            .unwrap();
        assert_eq!(out, "ok from openrouter");

        assert!(
            ant_seen.lock().unwrap().is_empty(),
            "child must NOT re-parse anthropic/claude-sonnet-4 onto anthropic provider"
        );
        {
            let or_reqs = or_seen.lock().unwrap();
            assert_eq!(or_reqs.len(), 1);
            assert_eq!(or_reqs[0]["model"], "anthropic/claude-sonnet-4");
            // No effort of its own: the child runs at its parent's.
            assert_eq!(or_reqs[0]["reasoning_effort"], "low");
        }

        let events = rt.base.host().take_events();
        assert!(events.iter().any(|ev| matches!(
            ev,
            HostEvent::Subagent { model, state, .. }
                if state == "done" && model == "anthropic/claude-sonnet-4"
        )));

        let children = store
            .list_sessions_filtered(&zerith_sessions::SessionFilter {
                source: Some(SessionSource::Subagent),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(
            children[0].model.as_deref(),
            Some("anthropic/claude-sonnet-4")
        );

        // The built-in reviewer runs at `high` whatever its parent's effort.
        let review = AgentRequest {
            description: "rev".into(),
            prompt: "revise".into(),
            agent: Some("review".into()),
            model: None,
            effort: None,
            background: false,
            isolation: None,
            skills: Vec::new(),
        };
        let sink = rt.base.host().sink();
        let deadline = Instant::now() + Duration::from_secs(10);
        rt.agent(&parent.id, review, &Cancel::default(), deadline, sink)
            .unwrap();
        let or_reqs = or_seen.lock().unwrap();
        assert_eq!(or_reqs.len(), 2);
        assert_eq!(or_reqs[1]["reasoning_effort"], "high");
    }
}

#[cfg(test)]
mod activity_tests {
    use super::tool_activity;
    use serde_json::json;

    #[test]
    fn the_progress_line_names_what_the_tool_is_doing_to_what() {
        let line = tool_activity(
            "shell",
            &json!({"command": "cargo test -p zerith-runtime"}).to_string(),
        );
        assert!(line.contains("cargo test -p zerith-runtime"), "{line}");
        assert!(line.starts_with("executando"), "{line}");

        let line = tool_activity(
            "read_file",
            &json!({"path": "crates/x/src/lib.rs"}).to_string(),
        );
        assert_eq!(line, "lendo crates/x/src/lib.rs");

        let line = tool_activity(
            "grep",
            &json!({"pattern": "unwrap", "path": "crates/x"}).to_string(),
        );
        assert!(
            line.contains("unwrap") && line.contains("crates/x"),
            "{line}"
        );

        // A whole script is not a card line: it is clipped, never printed.
        let big = "x".repeat(400);
        let line = tool_activity("shell", &json!({"command": big}).to_string());
        assert!(line.chars().count() < 120, "{line}");
        assert!(line.ends_with('…'), "{line}");

        // No useful argument and an unknown tool still say *something*.
        assert_eq!(tool_activity("mystery_tool", "{}"), "usando mystery_tool");
    }
}

#[cfg(test)]
mod poll_tests {
    use super::agent_poll_note;

    #[test]
    fn an_unchanged_agent_poll_earns_the_stop_note_and_progress_resets_it() {
        let key = "test-session:list";
        assert!(agent_poll_note(key, "sub-1 · passo 2").is_none());
        let note = agent_poll_note(key, "sub-1 · passo 2").expect("second unchanged poll");
        assert!(note.contains("estado não mudou"), "{note}");
        // A step moving is progress: the next wait starts a fresh count.
        assert!(agent_poll_note(key, "sub-1 · passo 3").is_none());
        assert!(agent_poll_note(key, "sub-1 · passo 3").is_some());
    }
}

#[cfg(test)]
mod delegation_tests {
    use super::*;

    fn scratch() -> tempfile::TempDir {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::Builder::new().tempdir_in(base).unwrap()
    }

    #[test]
    fn a_name_is_matched_whole() {
        assert!(names("edite src/map.tsx, depois rode", "map.tsx"));
        assert!(names("edite map.tsx.", "map.tsx"));
        assert!(names("map.tsx", "map.tsx"));
        assert!(!names("edite minimap.tsx", "map.tsx"));
        assert!(!names("edite map.tsx.bak", "map.tsx"));
        assert!(!names("edite map.tsxx", "map.tsx"));
    }

    #[test]
    fn the_child_gets_the_read_files_its_task_names_in_order() {
        let ws = scratch();
        let src = ws.path().join("src");
        std::fs::create_dir_all(src.join("a")).unwrap();
        std::fs::create_dir_all(src.join("b")).unwrap();
        for (p, body) in [
            ("src/MapView.tsx", "export const MapView = 1;\n"),
            ("src/theme.css", ":root { --bg: #000; }\n"),
            ("src/a/index.ts", "export * from './a';\n"),
            ("src/b/index.ts", "export * from './b';\n"),
            ("src/unrelated.ts", "export {};\n"),
            ("package-lock.json", "{}\n"),
        ] {
            std::fs::write(ws.path().join(p), body).unwrap();
        }
        std::fs::write(
            src.join("big.ts"),
            "x".repeat(HANDOFF_FILE_BYTES as usize + 1),
        )
        .unwrap();
        let read: Vec<PathBuf> = [
            "src/MapView.tsx",
            "src/theme.css",
            "src/a/index.ts",
            "src/b/index.ts",
            "src/unrelated.ts",
            "package-lock.json",
            "src/big.ts",
        ]
        .iter()
        .map(|p| std::fs::canonicalize(ws.path().join(p)).unwrap())
        .collect();
        let prompt = "Ajuste theme.css e depois src/MapView.tsx; veja index.ts, src/b/index.ts, \
                      package-lock.json e big.ts.";
        let got: Vec<String> = handoff_files(&read, prompt, ws.path())
            .iter()
            .map(|p| {
                p.strip_prefix(plain(&std::fs::canonicalize(ws.path()).unwrap()))
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        // In the prompt's order; `index.ts` alone is two files, so only the
        // one named by its path goes; no lockfile, nothing past the size cap.
        assert_eq!(got, ["src/theme.css", "src/MapView.tsx", "src/b/index.ts"]);
        assert!(!handoff_files(&read, "Corrija o build.", ws.path())
            .iter()
            .any(|p| p.ends_with("unrelated.ts")));
    }

    #[test]
    fn a_file_with_a_secret_is_left_for_the_child_to_read() {
        let ws = scratch();
        let ok = ws.path().join("ok.ts");
        let key = ws.path().join("cfg.ts");
        std::fs::write(&ok, "export const A = 1;").unwrap();
        std::fs::write(
            &key,
            format!(
                "export const T = 'ghp_{}';\n",
                "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8"
            ),
        )
        .unwrap();
        let (block, given) = handoff_block(&[ok.clone(), key]);
        assert_eq!(given, [ok]);
        assert!(
            block.contains("export const A = 1;\n--- fim ---"),
            "{block}"
        );
        assert!(block.contains("(1 linhas)"), "{block}");
        assert!(!block.contains("ghp_"), "{block}");
    }

    #[test]
    fn the_parents_model_is_the_childs_last_failover() {
        let mut s = zerith_core::Settings::default();
        let m = with_parent_fallback(&mut s, "deepseek-v4.1-flash", "claude-opus-5-5");
        assert_ne!(m, "deepseek-v4.1-flash");
        let combo = s.routing.combo(&m).expect("combo for the child");
        assert_eq!(combo.models, ["deepseek-v4.1-flash", "claude-opus-5-5"]);
        let cfg = ProviderConfig::new(zerith_providers::ProviderKind::Custom);
        let (gw, display) = crate::resolve_gateway(&s, &m, &cfg);
        assert_eq!(display, "deepseek-v4.1-flash");
        let models: Vec<&str> = gw.candidates.iter().map(|c| c.model.as_str()).collect();
        assert_eq!(models, ["deepseek-v4.1-flash", "claude-opus-5-5"]);

        // Same model, or a child combo that already holds the parent's: as is.
        let mut s = zerith_core::Settings::default();
        assert_eq!(with_parent_fallback(&mut s, "m", "m"), "m");
        s.routing.combos.push(zerith_core::ComboEntry {
            name: "par".into(),
            models: vec!["a".into(), "b".into()],
            subagent_model: None,
            ..Default::default()
        });
        assert_eq!(with_parent_fallback(&mut s, "par", "b"), "par");
        assert_eq!(s.routing.combos.len(), 1);
    }

    #[test]
    fn a_redesign_is_visual_work_and_a_test_run_is_not() {
        for p in [
            "Redesenhe o visual do mapa de rede: cores e ícones legíveis.",
            "Melhore o layout da tela de login do app React.",
            "Ajuste o CSS e as cores do dashboard (frontend).",
        ] {
            assert!(is_visual_work(p), "{p}");
        }
        for p in [
            "Rode npm test e corrija os testes do frontend que falham.",
            "Implemente o endpoint /api/devices no servidor Go.",
            "Revise o código do backend em busca de bugs.",
        ] {
            assert!(!is_visual_work(p), "{p}");
        }
    }

    #[test]
    fn a_running_child_reports_where_it_is_and_what_it_changed() {
        let c = Control::new(
            "s",
            "general: x".into(),
            "general".into(),
            "p".into(),
            vec![],
            true,
            120,
        );
        assert!(c.progress("sub-9").contains("Nenhum arquivo alterado"));
        c.steps.store(37, Ordering::Relaxed);
        c.failed.store(2, Ordering::Relaxed);
        *c.activity.lock().unwrap() = "passo 37 de 120 · edit_file Map.tsx · ok".into();
        c.changed
            .lock()
            .unwrap()
            .extend((0..10).map(|i| format!("f{i}.ts")));
        let p = c.progress("sub-9");
        assert!(
            p.starts_with("sub-9 ainda rodando: passo 37 de 120, 2 chamada(s)"),
            "{p}"
        );
        assert!(
            p.contains("Agora: passo 37 de 120 · edit_file Map.tsx · ok"),
            "{p}"
        );
        assert!(
            p.contains("f0.ts, f1.ts") && p.contains(" e mais 2."),
            "{p}"
        );
        assert!(p.contains("agent_manage action=send"), "{p}");
    }
}

#[cfg(test)]
mod wrap_up_tests {
    use super::*;

    fn child(session: &str) -> (Arc<Control>, InboxReceiver) {
        let c = Control::new(
            session,
            "general: x".into(),
            "general".into(),
            "x".into(),
            Vec::new(),
            true,
            10,
        );
        let rx = c.rx.lock().unwrap().take().unwrap();
        (c, rx)
    }

    /// Two minutes before a 30-minute budget, a fifth of a short one, none
    /// under 30 s; the warning arrives on time, and never after the child
    /// ended.
    #[test]
    fn a_child_is_told_to_wrap_up_before_its_deadline_and_not_after_it_ended() {
        assert_eq!(wrap_up_lead(Duration::from_secs(20)), None);
        assert_eq!(
            wrap_up_lead(Duration::from_secs(60)),
            Some(Duration::from_secs(12))
        );
        assert_eq!(
            wrap_up_lead(BACKGROUND_LIMIT),
            Some(Duration::from_secs(120))
        );

        let (c, rx) = child("wrap-a");
        let _keep = spawn_wrap_up(c, Instant::now() + Duration::from_millis(40));
        let t0 = Instant::now();
        while !rx.has_pending() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(rx.has_pending(), "the warning reached the child");

        let (c, rx) = child("wrap-b");
        drop(spawn_wrap_up(c, Instant::now() + Duration::from_millis(80)));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!rx.has_pending(), "a child that ended gets no warning");
    }

    /// A child cut by its deadline says so, not "cancelled by the user"; the
    /// single-model worker carries the executor's discipline.
    #[test]
    fn a_deadline_is_its_own_cause_and_general_verifies_before_delivering() {
        let slot = crate::events::CauseSlot::default();
        let c = Cancel::default();
        cancel_for(&c, Some(&slot), crate::events::CancelCause::TimeLimit);
        assert!(c.is_cancelled());
        assert_eq!(slot.get(), Some(crate::events::CancelCause::TimeLimit));
        assert_eq!(crate::events::CancelCause::TimeLimit.as_str(), "time_limit");

        let (text, allow) = builtin("general").unwrap();
        assert_eq!(allow, Allow::All);
        assert!(text.contains("rode a verificação"), "{text}");
        assert!(text.contains("Estado: parcial"), "{text}");
        assert!(COMMON.contains("Estado: concluído"));
    }

    /// Only the finished children of this conversation are handed over and
    /// taken out; running ones and other conversations' stay.
    #[test]
    fn collect_finished_takes_only_this_conversations_finished_children() {
        let slot = |parent: &str, state: Bg| {
            Arc::new(BgSlot {
                parent: parent.into(),
                name: "explore: x".into(),
                cancel: Cancel::default(),
                state: Mutex::new(state),
                control: None,
            })
        };
        {
            let mut m = background().lock().unwrap();
            m.insert("cf-1".into(), slot("cf-s", Bg::Done("achado".into())));
            m.insert("cf-2".into(), slot("cf-s", Bg::Running));
            m.insert("cf-3".into(), slot("cf-outra", Bg::Done("outro".into())));
        }
        let got = collect_finished("cf-s");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "cf-1");
        assert_eq!(got[0].2, Ok("achado".to_string()));
        let m = background().lock().unwrap();
        assert!(!m.contains_key("cf-1"));
        assert!(m.contains_key("cf-2") && m.contains_key("cf-3"));
        drop(m);
        let mut m = background().lock().unwrap();
        m.remove("cf-2");
        m.remove("cf-3");
    }

    /// One long chat: a compaction summarized a review away while the parent
    /// still worked from it, and asking again answered "subagente
    /// desconhecido", so it ran the review a second time.
    #[test]
    fn a_handed_over_result_can_be_read_again() {
        background().lock().unwrap().insert(
            "rd-1".into(),
            Arc::new(BgSlot {
                parent: "rd-s".into(),
                name: "review: mapa".into(),
                cancel: Cancel::default(),
                state: Mutex::new(Bg::Done("10 bugs no mapa".into())),
                control: None,
            }),
        );
        assert_eq!(collect_finished("rd-s").len(), 1);
        let again = redeliver("rd-s", "rd-1").expect("kept").unwrap();
        assert!(again.contains("10 bugs no mapa"), "{again}");
        assert!(again.contains("já tinha terminado"), "{again}");
        assert!(
            redeliver("rd-outra", "rd-1").is_none(),
            "another chat does not see it"
        );
    }

    /// Stopped mid-work, children were cancelled with nothing said: the next
    /// turn did not know which files they had left half edited.
    #[test]
    fn a_child_its_turn_ends_without_leaves_its_progress_for_the_next_turn() {
        let store = Store::open_in_memory().unwrap();
        let child = store
            .create_session("subagente: tela", zerith_sessions::SessionSource::Native)
            .unwrap();
        store
            .append(
                &child.id,
                &zerith_sessions::NewMessage::new(
                    Role::Assistant,
                    "Rotas prontas; falta o formulário.",
                ),
            )
            .unwrap();
        let worker = Control::new(
            "ab-s",
            "general: tela".into(),
            "general".into(),
            "faça a tela".into(),
            Vec::new(),
            true,
            120,
        );
        worker.steps.store(28, Ordering::Relaxed);
        worker.failed.store(2, Ordering::Relaxed);
        *worker.activity.lock().unwrap() = "passo 28 de 120 · edit_file src/form.ts · ok".into();
        worker
            .changed
            .lock()
            .unwrap()
            .extend(["src/routes.ts".to_string(), "src/form.ts".to_string()]);
        *worker.session.lock().unwrap() = child.id.clone();
        let idle = Control::new(
            "ab-s",
            "explore: x".into(),
            "explore".into(),
            "procure x".into(),
            Vec::new(),
            true,
            40,
        );
        let slot = |name: &str, control: Arc<Control>| {
            Arc::new(BgSlot {
                parent: "ab-s".into(),
                name: name.into(),
                cancel: Cancel::default(),
                state: Mutex::new(Bg::Running),
                control: Some(control),
            })
        };
        let (working, waiting) = (slot("general: tela", worker), slot("explore: x", idle));
        {
            let mut m = background().lock().unwrap();
            m.insert("sub-91".into(), working.clone());
            m.insert("sub-92".into(), waiting.clone());
        }
        let gone = abandon(&store, "ab-s");
        assert_eq!(gone.len(), 2);
        assert!(working.cancel.is_cancelled() && waiting.cancel.is_cancelled());
        assert!(gone[1].left.is_none(), "no step yet, nothing to tell");
        let report = interrupted_report(&gone).expect("one child had worked");
        for part in [
            "## sub-91 (general: tela)",
            "Parou no passo 28 de 120, com 2 chamada(s)",
            "Última ação: passo 28 de 120 · edit_file src/form.ts · ok",
            "Arquivos alterados: src/routes.ts, src/form.ts.",
            "Último texto: Rotas prontas; falta o formulário.",
            "não um pedido",
        ] {
            assert!(report.contains(part), "{part}\n{report}");
        }
        assert!(!report.contains("sub-92"), "{report}");
        assert!(background().lock().unwrap().get("sub-91").is_none());
        assert!(interrupted_report(&gone[1..]).is_none());
    }
}
