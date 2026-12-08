//! Detector de travamento do laço do agente. Avisa o modelo; não trava o
//! agente. A única recusa é a repetição literal de uma chamada que já falhou
//! [`FAIL_BLOCK`] vezes idêntica, e mesmo ela devolve um erro explicando o
//! porquê (nenhuma ferramenta é bloqueada em geral).
//!
//! O que ele vê, por turno:
//! - mesma ação bem-sucedida repetida (`shell`, `agent`, edições);
//! - mesma chamada falhando de novo (aviso a partir de [`FAIL_WARN`]);
//! - ciclos de período 2 a 4 (A,B,A,B,A,B) sem edição de arquivo no meio;
//! - a mesma resposta de texto (ou quase) em passos seguidos;
//! - plano ausente depois de 12 chamadas, e plano parado depois de 3 edições
//!   (o checklist precisa ser estado externo, não algo re-derivado a cada passo).
//!
//! Editar arquivo com sucesso zera as falhas, os ciclos e as repetições de
//! `shell`: editar e rodar o teste de novo é o laço de correção, não travamento.
//!
//! Ideias (só a lógica; código próprio): `tool_guardrails` e
//! `repetition_guard` do Hermes Agent (MIT) e o `StuckDetector` do OpenHands
//! software-agent-sdk (MIT).

use std::collections::{HashMap, HashSet};

use zerith_providers::ToolCall;

/// Falhas idênticas que disparam o aviso.
pub(crate) const FAIL_WARN: u8 = 2;
/// Falhas idênticas depois das quais a próxima chamada igual não executa.
pub(crate) const FAIL_BLOCK: u8 = 5;
/// Execuções idênticas bem-sucedidas que disparam o aviso.
const EXEC_WARN: u8 = 3;
/// Voltas completas de um ciclo que disparam o aviso.
const CYCLE_LAPS: usize = 3;
const MAX_PERIOD: usize = 4;
/// Depois destes avisos de ciclo (ou passos de espera/texto repetido) o turno
/// para de verdade: insistir depois disso só gasta o orçamento sem progresso.
const GIVE_UP_CYCLES: u8 = 3;
const GIVE_UP_POLLS: u8 = 8;
const GIVE_UP_TEXT: u8 = 3;
/// Chamadas guardadas para achar ciclos: folga sobre 3 voltas de período 4.
const HISTORY: usize = 64;
/// Texto mais curto que isso ("Vou ler o arquivo.") não conta como repetição.
const TEXT_MIN: usize = 30;
/// Parecença (Jaccard das palavras) a partir da qual dois textos são "o mesmo".
const TEXT_SIMILAR: f64 = 0.9;

/// Ferramenta + argumentos canônicos (JSON reserializado: espaço e ordem das
/// chaves não mudam a assinatura).
type Sig = (String, String);

fn sig(name: &str, args: &str) -> Sig {
    let canon = serde_json::from_str::<serde_json::Value>(args)
        .map_or_else(|_| args.trim().to_string(), |v| v.to_string());
    (name.to_string(), canon)
}

pub(crate) fn is_edit(name: &str) -> bool {
    matches!(
        name,
        "write_file" | "edit_file" | "multi_edit" | "apply_patch" | "replace_files"
    )
}

/// A fix made some other way than the edit tools: a shell command that
/// writes (`cargo add`, `sed -i`, `npm install`, codegen) or a subagent. The
/// same `cargo test` after it is a new attempt, not a loop.
fn changes_workspace(name: &str, args: &str) -> bool {
    match name {
        "agent" => true,
        // Só a reescrita aplicada; busca e prévia não mudam nada.
        "ast_grep" => serde_json::from_str::<serde_json::Value>(args)
            .is_ok_and(|v| v["rewrite"].is_string() && v["dry_run"] == false),
        "shell" => serde_json::from_str::<serde_json::Value>(args)
            .ok()
            .and_then(|v| v["command"].as_str().map(str::to_string))
            .is_some_and(|c| !zerith_core::shellparse::all_read_only(&c) && !is_build_check(&c)),
        _ => false,
    }
}

/// A build, test, lint or type check (`cargo test`, `npm run build`,
/// `npx tsc`, `go vet`, `python -m pytest`), alone or after `cd`. It writes
/// only build output: counting it as an edit called the checklist stale
/// after three test runs and hid a test failing the same way twice.
pub(crate) fn is_build_check(cmd: &str) -> bool {
    let a = zerith_core::shellparse::analyze(cmd);
    let mut any = false;
    for c in &a.inner {
        let w: Vec<String> = c
            .split_whitespace()
            .map(|s| s.trim_matches(['"', '\'']).to_ascii_lowercase())
            .collect();
        let Some(first) = w.first() else { continue };
        let base = first.rsplit(['/', '\\']).next().unwrap_or(first);
        let prog = [".exe", ".cmd", ".bat"]
            .iter()
            .find_map(|e| base.strip_suffix(e))
            .unwrap_or(base);
        let arg = |i: usize| w.get(i).map(String::as_str).unwrap_or("");
        let (sub, third) = (arg(1), arg(2));
        let check = match prog {
            "cd" | "pushd" | "popd" | "set" | "echo" => continue,
            "cargo" => matches!(
                sub,
                "build" | "test" | "check" | "clippy" | "fmt" | "nextest" | "tauri"
            ),
            "npm" | "pnpm" | "yarn" | "bun" => {
                matches!(sub, "test" | "t" | "build" | "lint" | "typecheck")
                    || (sub == "run"
                        && matches!(
                            third,
                            "build" | "test" | "lint" | "typecheck" | "check" | "tauri"
                        ))
            }
            "npx" => matches!(
                sub,
                "tsc" | "vite" | "vitest" | "jest" | "tauri" | "eslint" | "playwright"
            ),
            "tsc" | "vitest" | "jest" | "pytest" | "eslint" => true,
            "vite" => sub == "build",
            "go" => matches!(sub, "build" | "test" | "vet"),
            "dotnet" => matches!(sub, "build" | "test"),
            "python" | "python3" | "py" => {
                sub == "-m" && matches!(third, "pytest" | "unittest" | "mypy" | "compileall")
            }
            "make" => matches!(sub, "" | "test" | "check" | "build"),
            "mvn" | "gradle" | "gradlew" => matches!(sub, "test" | "build" | "package" | "verify"),
            _ => false,
        };
        if !check {
            return false;
        }
        any = true;
    }
    any
}

/// Esperar e consultar em volta é legítimo: um ciclo só dessas não avisa.
fn is_poll(name: &str) -> bool {
    matches!(name, "sleep" | "process" | "shell_output" | "last_status")
}

/// A diagnostic shell command: inspecting processes, the WebView2/Chromium
/// renderer, CDP, launch flags or crash dumps. These are the commands a model
/// keeps re-running with one more flag when it is testing instead of deciding.
/// Not every shell command is one: builds, tests and edits do not count.
fn is_probe_command(name: &str, args: &str) -> bool {
    if name != "shell" {
        return false;
    }
    let Ok(args) = serde_json::from_str::<serde_json::Value>(args) else {
        return false;
    };
    let Some(command) = args["command"].as_str() else {
        return false;
    };
    let command = command.to_ascii_lowercase();
    const MARKS: &[&str] = &[
        "get-process",
        "get-ciminstance",
        "get-nettcpconnection",
        "get-winevent",
        "get-processmitigation",
        "get-mppreference",
        "tasklist",
        "wmic process",
        "--remote-debugging",
        "--no-sandbox",
        "--disable-gpu",
        "--disable-features=",
        "--single-process",
        "--no-zygote",
        "--in-process-gpu",
        "--disable-gpu-sandbox",
        "cdp",
        "devtools",
        "renderer=",
        "msedgewebview2",
        "procdump",
        "crashpad",
        "werfault",
        ".dmp",
        "curl -s http://127.0.0.1",
        "curl http://127.0.0.1",
    ];
    MARKS.iter().any(|mark| command.contains(mark))
}

/// Diagnostic commands before the turn asks for a summary instead of another
/// variant, and before the stronger stop-testing note.
const PROBE_NOTICE: u32 = 6;
const PROBE_STOP: u32 = 12;
/// Tool calls without a checklist before the turn asks for one. Twelve is
/// past a quick look and well before a 60-step exploration.
const PLAN_EARLY_CALLS: u32 = 12;
/// Edits without a task update before the checklist is called stale.
const PLAN_STALE_EDITS: u32 = 3;
/// Reasoning shorter than this is ordinary narration, not a planning loop.
const THINK_MIN: usize = 1_500;
/// Long reasoning steps with an open plan but no edit/task update before the
/// turn is told to execute or update the plan.
const THINK_STREAK: u8 = 4;
/// Single-read steps in a row before the turn is told to batch its reads.
const SERIAL_READS: u8 = 5;

#[derive(Default)]
pub(crate) struct Stuck {
    fails: HashMap<Sig, u8>,
    execs: HashMap<Sig, u8>,
    calls: Vec<Sig>,
    /// Chamadas vistas desde a última edição, e onde o último aviso de ciclo saiu.
    seen: usize,
    cycle_warned: usize,
    /// Avisos que o modelo ignorou: passado o limite, o turno para.
    cycle_warns: u8,
    /// Consecutive poll/wait calls (`sleep`, `process`, `shell_output`) without
    /// productive work in between (Hermes `process_registry_wait_policy`).
    poll_streak: u8,
    /// Diagnostic shell commands this turn (process/CDP/flags/crash probes):
    /// varied experiments are still experiments, not progress.
    probes: u32,
    /// Calls this turn, and whether a checklist exists or was written in it.
    /// A long turn that never externalizes its plan re-derives it every step.
    plan_calls: u32,
    has_plan: bool,
    plan_seen: bool,
    /// Successful edits since the last task tool: a plan that never changes
    /// while files do is stale, and the next step is chosen from memory.
    edits_since_plan: u32,
    early_plan_nudge: bool,
    stale_plan_nudge: bool,
    /// Long reasoning steps with an open plan and no action: planning churn.
    think_streak: u8,
    think_warned: bool,
    last_text: String,
    text_repeats: u8,
    /// Logins a device refused this turn (wrong user or password).
    auth_fails: u8,
    /// Test commands that passed since the last edit: the same one failing
    /// next, with nothing changed in between, is a flaky test.
    passed_tests: std::collections::HashSet<Sig>,
    /// Steps in a row that made a single read-only call: each one is a full
    /// model round trip (~4 s, the whole prompt) for one file.
    serial_reads: u8,
    serial_warned: bool,
    /// Times each desktop program was started this turn, by any tool.
    launches: HashMap<String, u8>,
    /// Desktop-hostile calls already warned about this turn.
    desktop_warned: HashSet<&'static str>,
}

/// Interpreters and shells: starting one is not starting "the app".
const RUNNERS: &[&str] = &[
    "python",
    "python3",
    "pythonw",
    "py",
    "cmd",
    "powershell",
    "pwsh",
    "bash",
    "sh",
    "node",
    "java",
    "javaw",
    "start",
    "cargo",
    "npm",
    "npx",
    "timeout",
    "cd",
    // Toolchains and system tools: running them is not opening the app.
    "go",
    "git",
    "rustc",
    "rustup",
    "dotnet",
    "msbuild",
    "make",
    "tsc",
    "vite",
    "pnpm",
    "yarn",
    "bun",
    "deno",
    "curl",
    "taskkill",
    "robocopy",
    "xcopy",
    "where",
    "tauri",
    "cargo-tauri",
    "wails",
    "electron",
];

fn exe_file(tok: &str) -> Option<String> {
    let clean = tok.trim_matches(|c| matches!(c, '"' | '\''));
    let file = clean.rsplit(['/', '\\']).next().unwrap_or(clean);
    let stem = file.strip_suffix(".exe")?;
    (!stem.is_empty() && !RUNNERS.contains(&stem) && !is_console_exe(clean))
        .then(|| file.to_string())
}

/// A program that opens no window: its PE header says console subsystem.
/// `shellcheck.exe` and `wsl.exe` drew the "[Desktop] ... started by shell"
/// warning meant for GUI apps. Only a file that can be found and read
/// counts; an unknown one keeps the warning.
fn is_console_exe(tok: &str) -> bool {
    use std::io::Read;
    let p = tok.replace('\\', "/");
    // Git Bash spells `D:\x` as `/d/x`.
    let b = p.as_bytes();
    let p = if b.len() > 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b'/' {
        format!("{}:{}", b[1] as char, &p[2..])
    } else {
        p
    };
    let path = if p.contains('/') {
        Some(std::path::PathBuf::from(&p)).filter(|f| f.is_file())
    } else {
        std::env::var_os("PATH").and_then(|dirs| {
            std::env::split_paths(&dirs)
                .map(|d| d.join(&p))
                .find(|f| f.is_file())
        })
    };
    let Some(path) = path else { return false };
    let mut head = vec![0u8; 4096];
    let Ok(n) = std::fs::File::open(&path).and_then(|mut f| f.read(&mut head)) else {
        return false;
    };
    pe_subsystem(&head[..n]) == Some(3)
}

/// The Subsystem field of a PE image (2 = Windows GUI, 3 = console).
fn pe_subsystem(head: &[u8]) -> Option<u16> {
    if head.get(..2)? != b"MZ" {
        return None;
    }
    let lfanew = u32::from_le_bytes(head.get(0x3c..0x40)?.try_into().ok()?) as usize;
    if head.get(lfanew..lfanew + 4)? != b"PE\0\0" {
        return None;
    }
    // Signature (4) + COFF header (20); Subsystem sits 68 bytes into the
    // optional header in both PE32 and PE32+.
    let at = lfanew + 4 + 20 + 68;
    Some(u16::from_le_bytes(head.get(at..at + 2)?.try_into().ok()?))
}

fn shell_tokens(part: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in part.chars() {
        match quote {
            Some(q) => {
                cur.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                cur.push(c);
            }
            None if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn is_env_assign(tok: &str) -> bool {
    tok.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn command_exe(part: &str) -> Option<String> {
    let toks = shell_tokens(part);
    let mut i = 0;
    while i < toks.len() && (toks[i] == "&" || is_env_assign(&toks[i])) {
        i += 1;
    }
    let cmd = toks.get(i)?;
    let cmd_name = cmd
        .trim_matches(|c| matches!(c, '"' | '\''))
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("");
    if cmd_name == "start" {
        i += 1;
        while i < toks.len() && toks[i].starts_with('/') {
            if toks[i] == "/d" {
                i += 1;
            }
            i += 1;
        }
        if let Some(tok) = toks.get(i) {
            if (tok.starts_with('"') || tok.starts_with('\''))
                && exe_file(tok).is_none()
                && i + 1 < toks.len()
            {
                i += 1;
            }
        }
    } else if cmd_name == "call" {
        i += 1;
    }
    toks.get(i).and_then(|t| exe_file(t))
}

/// The desktop programs a call starts: `./dist/App.exe`, `start "" App.exe`,
/// `subprocess.Popen([r"...\App.exe"])`, `desktop_inspect launch`. Lowercase
/// file names; build tools, test runners, and read-only commands are not
/// programs to open.
fn launched_programs(name: &str, args: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(args).unwrap_or_default();
    let text = match name {
        "desktop_inspect" if v["action"] == "launch" => v["command"].as_str().unwrap_or(""),
        "shell" => v["command"].as_str().unwrap_or(""),
        "execute_code" => v["code"].as_str().unwrap_or(""),
        _ => return Vec::new(),
    };
    let low = text.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    if matches!(name, "shell" | "desktop_inspect") {
        if name == "shell"
            && (zerith_core::shellparse::all_read_only(text)
                || low.contains("pyinstaller")
                || low.contains("unittest")
                || low.contains("pytest"))
        {
            return out;
        }
        for part in zerith_core::shellparse::analyze(&low).inner {
            if let Some(file) = command_exe(&part) {
                if !out.contains(&file) {
                    out.push(file);
                }
            }
        }
        return out;
    }
    if !(low.contains("popen") || low.contains("startfile") || low.contains("subprocess.run")) {
        return out;
    }
    let split = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | '&' | '|'
            )
    };
    for tok in low.split(split) {
        if let Some(file) = exe_file(tok) {
            if !out.contains(&file) {
                out.push(file);
            }
        }
    }
    out
}

/// A call that acts on the whole desktop the user is working on. Simulated
/// keys never get here: the pipeline refuses them before they run.
fn desktop_hostile(name: &str, args: &str) -> Option<(&'static str, &'static str)> {
    if !matches!(name, "shell" | "execute_code") {
        return None;
    }
    let low = args.to_ascii_lowercase();
    if low.contains("taskkill") && low.contains("/im") {
        return Some((
            "taskkill",
            "[Desktop] `taskkill /IM` encerra todas as cópias desse programa, inclusive a que o usuário tem aberta. Encerre só o que você iniciou: process kill com o id do job, ou desktop_inspect close com o pid.",
        ));
    }
    None
}

/// A shell line that runs a test suite.
fn is_test_run(name: &str, args: &str) -> bool {
    if name != "shell" {
        return false;
    }
    let cmd = serde_json::from_str::<serde_json::Value>(args)
        .ok()
        .and_then(|v| v["command"].as_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    [
        "pytest",
        "unittest",
        "cargo test",
        "cargo nextest",
        "go test",
        "npm test",
        "npm run test",
        "vitest",
        "jest",
    ]
    .iter()
    .any(|t| cmd.contains(t))
}

/// Calls that log into devices, whose output can carry a login refusal.
/// Readers (`read_file`, `grep`, `session_search`) only echo old text, and a
/// shell running the project's own tests ("login failed" for a wrong
/// password in a login screen test) is not a device refusing anyone.
fn logs_in(name: &str, args: &str) -> bool {
    match name {
        "shell" | "execute_code" => {
            zerith_security::is_remote_command(args)
                || [
                    "paramiko",
                    "netmiko",
                    "telnetlib",
                    "pexpect",
                    "asyncssh",
                    "librouteros",
                    "routeros_api",
                ]
                .iter()
                .any(|lib| args.contains(lib))
        }
        "net_connect" | "terminal_open" | "terminal_send" | "terminal_batch" | "net_broadcast" => {
            true
        }
        _ => false,
    }
}

/// What ssh, plink, paramiko, telnet and the device CLIs print when the
/// user or password is wrong.
fn login_refused(output: &str) -> bool {
    let low = output.to_ascii_lowercase();
    [
        "permission denied, please try again",
        "permission denied (publickey",
        "permission denied (password",
        "permission denied (keyboard-interactive",
        "access denied",
        "authentication failed",
        "login incorrect",
        "login invalid",
        "login failed",
        "incorrect username or password",
        "bad password",
    ]
    .iter()
    .any(|p| low.contains(p))
}

impl Stuck {
    /// Erro sintético no lugar da chamada, quando ela já falhou idêntica
    /// [`FAIL_BLOCK`] vezes sem edição entre elas.
    pub fn blocked(&self, name: &str, args: &str) -> Option<String> {
        let n = *self.fails.get(&sig(name, args))?;
        (n >= FAIL_BLOCK).then(|| {
            format!(
                "erro: [Loop Detectado] chamada não executada: `{name}` com estes mesmos argumentos já falhou {n}x neste turno sem nenhuma edição entre as tentativas. Mude de abordagem (outra ferramenta, outros argumentos, corrija a causa do erro) ou pergunte ao usuário com ask_user."
            )
        })
    }

    /// O turno já ignorou avisos suficientes de que está repetindo o mesmo
    /// ciclo sem progresso: parar agora entrega ao usuário um ponto claro em
    /// vez de queimar o orçamento. `None`: seguir normalmente.
    pub fn give_up(&self) -> Option<&'static str> {
        if self.cycle_warns >= GIVE_UP_CYCLES {
            Some("o mesmo ciclo de ferramentas se repetiu sem nenhuma edição")
        } else if self.poll_streak >= GIVE_UP_POLLS {
            Some("chamadas de espera/consulta em sequência sem avançar a tarefa")
        } else if self.text_repeats >= GIVE_UP_TEXT {
            Some("a resposta repetiu o mesmo texto em passos seguidos")
        } else {
            None
        }
    }

    /// Registra o resultado de uma chamada e devolve os avisos para o modelo.
    pub fn observe(&mut self, name: &str, args: &str, ok: bool) -> Vec<String> {
        let s = sig(name, args);
        let mut out = Vec::new();
        self.plan_calls = self.plan_calls.saturating_add(1);
        if ok && (is_edit(name) || changes_workspace(name, args)) {
            self.edits_since_plan = self.edits_since_plan.saturating_add(1);
            self.fails.clear();
            self.execs.retain(|(n, _), _| {
                !matches!(
                    n.as_str(),
                    "shell" | "read_file" | "grep" | "glob" | "list_dir"
                )
            });
            self.calls.clear();
            self.seen = 0;
            self.cycle_warned = 0;
            self.cycle_warns = 0;
            self.poll_streak = 0;
            self.passed_tests.clear();
        }
        // Only an edit is progress for the experiment counter: a shell probe
        // that changes nothing (Get-Process, a CDP call) must not reset it.
        if ok && is_edit(name) {
            self.probes = 0;
        }
        // A checklist write is progress for the plan counters, whatever its
        // status: the model is keeping the state current.
        if ok
            && matches!(
                name,
                "task_plan" | "task_create" | "task_update" | "task_list" | "exit_plan_mode"
            )
        {
            self.plan_seen = true;
            self.edits_since_plan = 0;
        }
        if !self.has_plan
            && !self.plan_seen
            && self.edits_since_plan == 0
            && self.plan_calls >= PLAN_EARLY_CALLS
            && !self.early_plan_nudge
        {
            self.early_plan_nudge = true;
            out.push(format!(
                "[Plano] Você já fez {PLAN_EARLY_CALLS} chamadas sem um checklist. Se a tarefa tem 3+ passos, registre-o agora com `task_plan` (uma etapa `in_progress`) e mantenha-o atualizado; se é uma resposta única, ignore este aviso."
            ));
        }
        if (self.has_plan || self.plan_seen)
            && self.edits_since_plan >= PLAN_STALE_EDITS
            && !self.stale_plan_nudge
        {
            self.stale_plan_nudge = true;
            out.push(format!(
                "[Plano] Você editou {PLAN_STALE_EDITS} arquivos desde o último `task_plan`/`task_update`. Se a etapa atual terminou, marque-a como `completed` e mova a próxima para `in_progress` antes de continuar; se ainda não terminou, siga nela."
            ));
        }
        // A new experiment can be a new idea; ten variants of the same probe
        // are not. This is advisory: the model can still run another command,
        // but it is told to summarize and decide instead of opening variant N.
        if is_probe_command(name, args) {
            self.probes = self.probes.saturating_add(1);
            if self.probes == PROBE_NOTICE {
                out.push(format!(
                    "[Experimentos] Você já fez {PROBE_NOTICE} comandos de diagnóstico neste turno. Se o próximo teste não separa uma hipótese nova, pare de variar flags/scripts: resuma o que já sabe (o que renderizou, o que não renderizou e em qual contexto) e decida a correção ou pergunte."
                ));
            } else if self.probes == PROBE_STOP {
                out.push(format!(
                    "[Experimentos] {PROBE_STOP} comandos de diagnóstico neste turno. Pare de sondar agora: reporte a matriz de resultados e a hipótese em aberto; peça uma decisão em vez de abrir outra variante. Repetir o mesmo experimento com outra flag não é progresso."
                ));
            }
        }
        // The Parks ONT app: a Tkinter suite passed, then failed with no
        // edit in between, and was run again and again (150 s a run). A
        // test that changes its answer on the same code is flaky: one more
        // run cannot settle it.
        if is_test_run(name, args) {
            if ok {
                self.passed_tests.insert(s.clone());
            } else if self.passed_tests.contains(&s) {
                out.push(format!(
                    "[Teste instável] `{name}` com estes mesmos argumentos passou antes neste turno e agora falha, sem nenhum arquivo editado no meio: o teste é intermitente (corrida, thread mexendo na GUI, espera por tempo, estado compartilhado). Não rode de novo para ver qual resultado ganha: ache o não determinismo e corrija, ou torne o teste determinístico."
                ));
            }
        }
        if is_poll(name) {
            self.poll_streak = self.poll_streak.saturating_add(1);
            if self.poll_streak >= 3 {
                out.push(format!(
                    "[Loop de Espera Detectado] Você chamou ferramentas de espera/consulta (sleep/process) {}x seguidas sem avançar a tarefa. Pare de fazer sleep/poll em loop: se for app/teste GUI, use `desktop_inspect{{action: \"windows\"}}` ou encerre o job travado com `process(kill)`; se for um job legítimo longo, encerre o turno que o aviso chega sozinho quando terminar.",
                    self.poll_streak
                ));
            }
        } else {
            self.poll_streak = 0;
        }
        if let Some((key, msg)) = desktop_hostile(name, args) {
            if self.desktop_warned.insert(key) {
                out.push(msg.to_string());
            }
        }
        for prog in launched_programs(name, args) {
            let n = self.launches.entry(prog.clone()).or_insert(0);
            *n = n.saturating_add(1);
            if *n == 1 && name == "shell" {
                // A GUI app started by `shell` inherits the sandbox job, whose
                // UI limits keep WebView2/Chromium renderers from starting:
                // the tool has an interactive launch just for this.
                out.push(format!(
                    "[Desktop] `{prog}` foi iniciado pelo `shell`. Se ele abre uma janela/GUI, feche essa instância (desktop_inspect{{action:\"close\"}}) e relance com `desktop_inspect{{action:\"launch\"}}`: o shell roda no job do sandbox e o renderer do WebView2/Chromium pode não abrir (janela preta)."
                ));
            }
            if *n >= 3 {
                out.push(format!(
                    "[Desktop] `{prog}` foi iniciado {n}x neste turno. Cada início abre uma janela na tela do usuário e as últimas podem continuar abertas. Use a cópia que já está rodando (desktop_inspect read/windows) e teste sem janela (testes de unidade, um modo smoke) em vez de reabrir."
                ));
            }
        }
        if ok {
            self.fails.remove(&s);
            if matches!(
                name,
                "shell"
                    | "agent"
                    | "read_file"
                    | "grep"
                    | "glob"
                    | "list_dir"
                    | "desktop_inspect"
                    | "browser"
            ) || is_edit(name)
            {
                let n = self.execs.entry(s.clone()).or_insert(0);
                *n = n.saturating_add(1);
                if *n >= EXEC_WARN {
                    let extra = if name == "read_file" {
                        " Para ver outro trecho, passe `offset` e `limit` diferentes ou use `grep`."
                    } else {
                        ""
                    };
                    out.push(format!(
                        "[Loop Detectado] A ferramenta `{name}` foi executada {n}x com os mesmos argumentos neste turno sem nenhuma edição entre elas. NÃO repita a mesma ação: use o resultado anterior ou mude de estratégia.{extra}"
                    ));
                }
            }
        } else {
            let n = self.fails.entry(s.clone()).or_insert(0);
            *n = n.saturating_add(1);
            // Passado do bloqueio, a recusa sintética já diz tudo.
            if (FAIL_WARN..=FAIL_BLOCK).contains(n) {
                let next = if *n == FAIL_BLOCK {
                    " Uma próxima chamada idêntica não será executada."
                } else {
                    ""
                };
                out.push(format!(
                    "[Loop Detectado] A chamada `{name}` com os mesmos argumentos falhou {n}x neste turno sem nenhuma edição entre elas. Não repita sem mudar algo: leia o erro, corrija a causa ou explique o bloqueio ao usuário. Se travou por ser app GUI ou servidor contínuo, use `run_in_background: true` uma única vez.{next}"
                ));
            }
        }
        if !(ok && is_edit(name)) {
            if self.calls.len() == HISTORY {
                self.calls.remove(0);
            }
            self.calls.push(s);
            self.seen += 1;
            if let Some((period, laps)) = cycle(&self.calls) {
                // Um aviso por volta, não um por chamada.
                if self.seen >= self.cycle_warned + period {
                    self.cycle_warned = self.seen;
                    self.cycle_warns = self.cycle_warns.saturating_add(1);
                    out.push(format!(
                        "[Loop Detectado] As últimas {} chamadas repetem o mesmo ciclo de {period} ferramentas ({laps} voltas) sem nenhuma edição de arquivo no meio. Repetir o ciclo não é progresso: use os resultados que já tem, mude de abordagem ou pergunte ao usuário.",
                        period * laps
                    ));
                }
            }
        }
        out
    }

    /// Tells the detector that the session already has an open checklist,
    /// even before this turn touches it.
    pub fn note_plan_exists(&mut self, yes: bool) {
        self.has_plan = yes;
    }

    /// A write/execute call attempted before a checklist exists, after enough
    /// reading to know the task is multi-step. `None` means "run it".
    ///
    /// The runtime only calls this when the host registered `enter_plan_mode`;
    /// the refusal names the exact path (plan mode, approve, then execute).
    pub fn plan_gate(&self, name: &str, args: &str) -> Option<String> {
        if self.has_plan
            || self.plan_seen
            || self.plan_calls < PLAN_EARLY_CALLS
            || !(is_edit(name) || changes_workspace(name, args))
        {
            return None;
        }
        Some(format!(
            "[Plano obrigatório] Esta tarefa já fez {PLAN_EARLY_CALLS} chamadas de leitura e ainda não tem checklist. Antes de editar ou executar, chame `enter_plan_mode`, escreva o plano e use `exit_plan_mode` para o usuário aprovar; depois execute. A chamada `{name}` não foi executada."
        ))
    }

    /// Planning churn: long reasoning on a step with an open plan but no
    /// edit, test or task update. Unlike a repetition detector this looks at
    /// state, not wording, so differently-worded re-plans still count.
    /// Advisory only: reasoning budget and turn length are untouched.
    pub fn observe_reasoning(&mut self, reasoning: &str, calls: &[ToolCall]) -> Option<String> {
        let changed = calls.iter().any(|c| {
            is_edit(&c.name)
                || changes_workspace(&c.name, &c.arguments)
                || is_test_run(&c.name, &c.arguments)
                || matches!(
                    c.name.as_str(),
                    "task_plan"
                        | "task_create"
                        | "task_update"
                        | "exit_plan_mode"
                        | "enter_plan_mode"
                )
        });
        if changed || !(self.has_plan || self.plan_seen) {
            self.think_streak = 0;
            return None;
        }
        if reasoning.chars().count() < THINK_MIN {
            self.think_streak = 0;
            return None;
        }
        self.think_streak = self.think_streak.saturating_add(1);
        if self.think_streak >= THINK_STREAK && !self.think_warned {
            self.think_warned = true;
            return Some(format!(
                "[Pensamento] Você está há {THINK_STREAK} passos com raciocínio longo e um plano aberto, sem editar, testar nem atualizar o checklist. Se já tem o diagnóstico, execute a etapa `in_progress` agora; se falta um dado, faça a chamada que o obtém. Não reescreva o plano."
            ));
        }
        None
    }

    /// One read per step, step after step: says once per turn to batch the
    /// independent reads in one answer (they run in parallel).
    pub fn observe_step(&mut self, calls: &[ToolCall]) -> Option<String> {
        let single_read = matches!(calls, [c] if matches!(
            c.name.as_str(),
            "read_file" | "grep" | "glob" | "list_dir"
        ));
        self.serial_reads = if single_read {
            self.serial_reads.saturating_add(1)
        } else {
            0
        };
        (self.serial_reads >= SERIAL_READS && !self.serial_warned).then(|| {
            self.serial_warned = true;
            format!(
                "[Ritmo] {SERIAL_READS} passos seguidos com uma única leitura cada. Cada passo custa uma ida ao modelo: peça na mesma resposta todas as leituras/buscas que já sabe que vai precisar; elas rodam em paralelo."
            )
        })
    }

    /// A device refused the login: say so on every refusal, so the model
    /// asks the person instead of guessing other credentials (a production
    /// device can lock the account or raise an intrusion alarm). A warning,
    /// never a block.
    pub fn observe_login(&mut self, name: &str, args: &str, output: &str) -> Option<String> {
        if !logs_in(name, args) || !login_refused(output) {
            return None;
        }
        self.auth_fails = self.auth_fails.saturating_add(1);
        Some(if self.auth_fails == 1 {
            "[login refused: the device rejected this user/password. Do not try other passwords,              users or credential files: guessing on a production device can lock the account              and trigger intrusion alarms. Tell the user which device and user failed and ask              for the right password (they can store it in Inventário > Definir senha).]"
                .to_string()
        } else {
            format!(
                "[login refused again ({}x this turn). Stop trying credentials and ask the user now.]",
                self.auth_fails
            )
        })
    }

    /// Registra o texto de um passo; avisa quando repete o do passo anterior.
    pub fn observe_text(&mut self, text: &str) -> Option<String> {
        let norm = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if norm.chars().count() < TEXT_MIN {
            self.last_text.clear();
            self.text_repeats = 0;
            return None;
        }
        self.text_repeats = if similar(&norm, &self.last_text) {
            self.text_repeats.saturating_add(1)
        } else {
            0
        };
        self.last_text = norm;
        (self.text_repeats > 0).then(|| {
            format!(
                "[Loop Detectado] Sua resposta repetiu a do passo anterior ({}x seguidas). Não repita: avance a tarefa com outra ação ou, se está travado, explique ao usuário o que falta.",
                self.text_repeats + 1
            )
        })
    }
}

/// `(período, voltas)` do menor ciclo 2..=4 que fecha na última chamada.
/// Período 1 é a repetição simples, coberta pelos contadores.
fn cycle(calls: &[Sig]) -> Option<(usize, usize)> {
    let n = calls.len();
    for p in 2..=MAX_PERIOD {
        if n < p * CYCLE_LAPS {
            continue;
        }
        let tail = &calls[n - p..];
        if tail.iter().all(|s| *s == tail[0]) || tail.iter().all(|s| is_poll(&s.0)) {
            continue;
        }
        let laps = 1
            + (1..)
                .take_while(|&k| n >= p * (k + 1) && calls[n - p * (k + 1)..n - p * k] == *tail)
                .count();
        if laps >= CYCLE_LAPS {
            return Some((p, laps));
        }
    }
    None
}

fn similar(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if b.is_empty() {
        return false;
    }
    let wa: HashSet<&str> = a.split(' ').collect();
    let wb: HashSet<&str> = b.split(' ').collect();
    let inter = wa.intersection(&wb).count() as f64;
    let union = wa.union(&wb).count() as f64;
    inter / union >= TEXT_SIMILAR
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_programs_are_not_window_apps() {
        let mut head = vec![0u8; 512];
        head[..2].copy_from_slice(b"MZ");
        head[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        head[0x80..0x84].copy_from_slice(b"PE\0\0");
        head[0x80 + 92..0x80 + 94].copy_from_slice(&3u16.to_le_bytes());
        assert_eq!(pe_subsystem(&head), Some(3));
        head[0x80 + 92..0x80 + 94].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(pe_subsystem(&head), Some(2));
        assert_eq!(pe_subsystem(b"#!/bin/sh\n"), None);
        assert!(
            !is_console_exe("/nao/existe/app.exe"),
            "unknown keeps the warning"
        );
        if cfg!(windows) && std::path::Path::new("C:/Windows/System32/whoami.exe").is_file() {
            assert!(is_console_exe("/c/Windows/System32/whoami.exe"));
            assert!(!is_console_exe("C:\\Windows\\System32\\notepad.exe"));
            let w = launched_programs(
                "shell",
                r#"{"command":"C:/Windows/System32/whoami.exe /all"}"#,
            );
            assert!(w.is_empty(), "{w:?}");
        }
    }

    #[test]
    fn builds_and_tests_are_not_edits_and_toolchains_are_not_apps() {
        for c in [
            "cargo test",
            "cd src-tauri && cargo test --release",
            "npm run build",
            "npx tsc --noEmit",
            "python -m pytest -q",
            "go vet ./...",
        ] {
            assert!(is_build_check(c), "{c}");
            let args = serde_json::json!({ "command": c }).to_string();
            assert!(!changes_workspace("shell", &args), "{c}");
        }
        for c in ["npm install", "cargo add serde", "echo x > a.txt"] {
            assert!(!is_build_check(c), "{c}");
        }
        assert!(exe_file("C:/Go/bin/go.exe").is_none());
        assert!(exe_file("git.exe").is_none());
        assert_eq!(
            exe_file("dist/VigiaNOC.exe").as_deref(),
            Some("VigiaNOC.exe")
        );
    }

    #[test]
    fn the_same_app_started_three_times_by_any_tool_warns() {
        let mut s = Stuck::default();
        let bg = r#"{"command":"cd /c/app && ./dist/Parks-ONT.exe","run_in_background":true}"#;
        let popen = serde_json::json!({
            "code": "import subprocess\np = subprocess.Popen([r\"C:\\app\\dist\\Parks-ONT.exe\"])"
        })
        .to_string();
        let popen = popen.as_str();
        let launch = r#"{"action":"launch","command":"./dist/Parks-ONT.exe"}"#;
        // Starting a GUI app through `shell` gets the interactive-launch hint.
        let first = s.observe("shell", bg, true);
        assert!(
            first.iter().all(|m| m.contains("desktop_inspect")),
            "{first:?}"
        );
        assert!(s.observe("execute_code", popen, true).is_empty());
        let w = s.observe("desktop_inspect", launch, true);
        assert!(
            w.iter()
                .any(|m| m.contains("`parks-ont.exe` foi iniciado 3x")),
            "{w:?}"
        );
        // Building it or running its tests is not opening it.
        let mut s = Stuck::default();
        for _ in 0..4 {
            let w = s.observe("shell", r#"{"command":"python -m PyInstaller --name Parks-ONT parks_app.py && ls dist/Parks-ONT.exe"}"#, true);
            assert!(w.iter().all(|m| !m.contains("[Desktop]")), "{w:?}");
        }
        assert!(launched_programs("shell", r#"{"command":"python app.py"}"#).is_empty());
        // Inspecting, hashing, copying, or removing an .exe is not starting it.
        for cmd in [
            r#"{"command":"ls -la dist/Parks-ONT.exe"}"#,
            r#"{"command":"sha256sum dist/Parks-ONT.exe"}"#,
            r#"{"command":"cp target/release/Parks-ONT.exe bundled-tools/Parks-ONT.exe"}"#,
            r#"{"command":"rm dist/Parks-ONT.exe"}"#,
            r#"{"command":"tasklist | grep Parks-ONT.exe"}"#,
        ] {
            assert!(launched_programs("shell", cmd).is_empty(), "{cmd}");
        }
        assert_eq!(
            launched_programs(
                "shell",
                r#"{"command":"start \"\" \"C:\\app\\Parks-ONT.exe\""}"#
            ),
            ["parks-ont.exe"]
        );
        assert_eq!(
            launched_programs("shell", r#"{"command":"FOO=1 ./dist/Parks-ONT.exe"}"#),
            ["parks-ont.exe"]
        );
    }

    #[test]
    fn taskkill_by_name_warns_and_by_pid_does_not() {
        let mut s = Stuck::default();
        let kill = r#"{"command":"MSYS_NO_PATHCONV=1 taskkill /F /IM Parks-ONT.exe"}"#;
        assert!(s
            .observe("shell", kill, true)
            .iter()
            .any(|m| m.contains("taskkill /IM")));
        assert!(s
            .observe("shell", r#"{"command":"taskkill /PID 123"}"#, true)
            .iter()
            .all(|m| !m.contains("[Desktop]")));
    }

    #[test]
    fn a_test_that_passed_then_fails_unchanged_is_flagged_as_flaky() {
        let mut s = Stuck::default();
        let suite = r#"{"command":"cd app && timeout 250 python -m unittest discover -s tests"}"#;
        assert!(s.observe("shell", suite, true).is_empty());
        let w = s.observe("shell", suite, false);
        assert!(w.iter().any(|m| m.contains("[Teste instável]")), "{w:?}");
        // After an edit, a failure is a new result, not flakiness.
        s.observe("edit_file", r#"{"path":"app.py"}"#, true);
        let w = s.observe("shell", suite, false);
        assert!(!w.iter().any(|m| m.contains("[Teste instável]")), "{w:?}");
        // A plain command is never a test run.
        let mut s = Stuck::default();
        let ls = r#"{"command":"ls -la"}"#;
        s.observe("shell", ls, true);
        assert!(!s
            .observe("shell", ls, false)
            .iter()
            .any(|m| m.contains("Flaky")));
    }

    #[test]
    fn identical_failure_warns_at_two_and_blocks_after_five() {
        let mut s = Stuck::default();
        let args = r#"{"command":"cargo test"}"#;
        assert!(s.observe("shell", args, false).is_empty());
        assert!(s.observe("shell", args, false)[0].contains("falhou 2x"));
        for _ in 3..=4 {
            assert!(s.blocked("shell", args).is_none());
            s.observe("shell", args, false);
        }
        let w = s.observe("shell", args, false);
        assert!(w[0].contains("não será executada"), "{w:?}");
        // Mesmos argumentos em outra ordem/espaçamento: a mesma chamada.
        let msg = s
            .blocked("shell", r#"{ "command" : "cargo test" }"#)
            .unwrap();
        assert!(
            msg.starts_with("erro:") && msg.contains("ask_user"),
            "{msg}"
        );
        // Outra chamada segue livre: só a repetição literal é recusada.
        assert!(s
            .blocked("shell", r#"{"command":"cargo test -p x"}"#)
            .is_none());
        // A recusa conta como falha, mas não repete o aviso.
        assert!(s.observe("shell", args, false).is_empty());
    }

    #[test]
    fn an_edit_resets_failures_and_shell_repeats() {
        let mut s = Stuck::default();
        let t = r#"{"command":"cargo test"}"#;
        for _ in 0..5 {
            s.observe("shell", t, false);
        }
        assert!(s.blocked("shell", t).is_some());
        assert!(s
            .observe("edit_file", r#"{"path":"a.rs"}"#, true)
            .is_empty());
        assert!(s.blocked("shell", t).is_none());
        assert!(s.observe("shell", t, false).is_empty());
        // Sucesso repetido: aviso na terceira, zerado por edição.
        let ok = r#"{"command":"ls"}"#;
        s.observe("shell", ok, true);
        assert!(s.observe("shell", ok, true).is_empty());
        assert!(s.observe("shell", ok, true)[0].contains("executada 3x"));
        s.observe("write_file", r#"{"path":"b.rs"}"#, true);
        assert!(s.observe("shell", ok, true).is_empty());
    }

    #[test]
    fn a_fix_through_shell_or_a_subagent_resets_failures_too() {
        let t = r#"{"command":"cargo test"}"#;
        for fix in [
            ("shell", r#"{"command":"cargo add serde"}"#),
            ("agent", r#"{"prompt":"fix the build"}"#),
        ] {
            let mut s = Stuck::default();
            for _ in 0..5 {
                s.observe("shell", t, false);
            }
            assert!(s.blocked("shell", t).is_some());
            s.observe(fix.0, fix.1, true);
            assert!(s.blocked("shell", t).is_none(), "{fix:?}");
        }
        // A read-only command fixes nothing: still blocked.
        let mut s = Stuck::default();
        for _ in 0..5 {
            s.observe("shell", t, false);
        }
        s.observe("shell", r#"{"command":"git status"}"#, true);
        assert!(s.blocked("shell", t).is_some());
    }

    #[test]
    fn a_success_clears_that_call_failures() {
        let mut s = Stuck::default();
        let a = r#"{"path":"x"}"#;
        for _ in 0..5 {
            s.observe("read_file", a, false);
        }
        s.observe("read_file", a, true);
        assert!(s.blocked("read_file", a).is_none());
    }

    #[test]
    fn cycles_of_two_three_and_four_warn_once_per_lap() {
        for period in 2..=4usize {
            let mut s = Stuck::default();
            let names: Vec<String> = (0..period).map(|i| format!("t{i}")).collect();
            let mut warns = Vec::new();
            for lap in 0..4 {
                for n in &names {
                    for w in s.observe(n, "{}", true) {
                        // Twelve calls without a plan also earns its own note;
                        // this test is about the cycle warning only.
                        if w.contains("repetem o mesmo ciclo") {
                            warns.push((lap, w));
                        }
                    }
                }
            }
            // Avisa ao fechar a 3ª volta e de novo na 4ª.
            assert_eq!(warns.len(), 2, "período {period}: {warns:?}");
            assert_eq!(warns[0].0, 2);
            assert!(
                warns[0].1.contains(&format!("ciclo de {period}")),
                "{warns:?}"
            );
        }
    }

    #[test]
    fn a_cycle_broken_by_an_edit_does_not_warn_and_poll_streak_warns_at_three() {
        let mut s = Stuck::default();
        for _ in 0..2 {
            s.observe("read_file", r#"{"path":"a"}"#, true);
            s.observe("grep", r#"{"q":"x"}"#, true);
        }
        s.observe("edit_file", r#"{"path":"a"}"#, true);
        s.observe("read_file", r#"{"path":"a"}"#, true);
        assert!(s.observe("grep", r#"{"q":"x"}"#, true).is_empty());

        // Up to 2 consecutive poll calls stay silent; the 3rd triggers the anti-loop warning.
        let mut p = Stuck::default();
        assert!(p.observe("sleep", r#"{"seconds":5}"#, true).is_empty());
        assert!(p.observe("shell_output", r#"{"id":"1"}"#, true).is_empty());
        let w = p.observe("sleep", r#"{"seconds":15}"#, true);
        assert!(
            w.iter().any(|m| m.contains("[Loop de Espera Detectado]")),
            "expected wait-loop warning on 3rd consecutive poll, got {w:?}"
        );
        // Any productive tool resets the streak.
        assert!(p
            .observe("read_file", r#"{"path":"a.py"}"#, true)
            .is_empty());
        assert!(p.observe("sleep", r#"{"seconds":5}"#, true).is_empty());
    }

    #[test]
    fn repeated_text_warns_and_short_text_does_not() {
        let mut s = Stuck::default();
        let a = "Vou verificar o arquivo de configuração e rodar os testes de novo.";
        assert!(s.observe_text(a).is_none());
        let w = s.observe_text(&format!("  {a}\n")).unwrap();
        assert!(w.contains("2x"), "{w}");
        // Quase igual (uma palavra a mais em texto longo) também conta.
        let long = "agora eu vou abrir o arquivo principal do projeto ler a função de entrada conferir os testes e depois rodar a suíte inteira para ver o que quebrou";
        let mut t = Stuck::default();
        t.observe_text(long);
        assert!(t.observe_text(&format!("{long} hoje")).is_some());
        // Texto diferente ou curto zera.
        assert!(t
            .observe_text("Outra coisa totalmente diferente agora, nada a ver.")
            .is_none());
        let mut u = Stuck::default();
        u.observe_text("Vou ler.");
        assert!(u.observe_text("Vou ler.").is_none());
    }

    #[test]
    fn ignored_loop_warnings_eventually_end_the_turn() {
        // Same 2-tool cycle, lap after lap: the warnings alone did not stop
        // the model, so the detector says the turn is done.
        let mut s = Stuck::default();
        for _ in 0..6 {
            s.observe("read_file", r#"{"path":"a"}"#, true);
            s.observe("grep", r#"{"q":"x"}"#, true);
        }
        assert!(s.give_up().is_some());
        // An edit is progress: the counters reset.
        s.observe("edit_file", r#"{"path":"a"}"#, true);
        assert!(s.give_up().is_none());

        // Endless waiting without advancing the task.
        let mut p = Stuck::default();
        for _ in 0..GIVE_UP_POLLS {
            p.observe("sleep", r#"{"seconds":1}"#, true);
        }
        assert!(p.give_up().is_some());

        // The same answer, step after step.
        let mut t = Stuck::default();
        let line = "Vou verificar o arquivo de configuração e rodar os testes de novo.";
        for _ in 0..4 {
            t.observe_text(line);
        }
        assert!(t.give_up().is_some());
    }

    #[test]
    fn a_refused_login_says_ask_the_user_and_only_for_tools_that_log_in() {
        let mut s = Stuck::default();
        let denied = "joao@10.77.76.2's password:
Permission denied, please try again.";
        let w = s.observe_login("terminal_send", "{}", denied).unwrap();
        assert!(w.contains("ask") && w.contains("Do not try"), "{w}");
        let w = s
            .observe_login(
                "execute_code",
                r#"{"code":"import paramiko"}"#,
                "plink: Access denied",
            )
            .unwrap();
        assert!(w.contains("2x"), "{w}");
        // Reading an old log that says it is not a new refusal.
        assert!(s.observe_login("read_file", "{}", denied).is_none());
        // A file permission error is not a login.
        assert!(s
            .observe_login(
                "shell",
                r#"{"command":"plink x"}"#,
                "ls: /root: Permission denied"
            )
            .is_none());
        // The project's own login test failing is not a device refusing.
        assert!(s
            .observe_login(
                "shell",
                r#"{"command":"npm test"}"#,
                "login failed: senha incorreta"
            )
            .is_none());
    }

    #[test]
    fn identical_read_file_warns_at_three_and_resets_after_edit() {
        let mut s = Stuck::default();
        let r = r#"{"path":"app.py"}"#;
        assert!(s.observe("read_file", r, true).is_empty());
        assert!(s.observe("read_file", r, true).is_empty());
        let w = s.observe("read_file", r, true);
        assert!(
            w[0].contains("read_file") && w[0].contains("offset"),
            "{w:?}"
        );
        // Reading with a different offset is distinct and does not warn.
        assert!(s
            .observe("read_file", r#"{"path":"app.py","offset":200}"#, true)
            .is_empty());
        // Editing the file clears the repeat counter for read_file.
        s.observe("edit_file", r#"{"path":"app.py"}"#, true);
        assert!(s.observe("read_file", r, true).is_empty());
    }

    #[test]
    fn twelve_calls_without_a_plan_ask_for_one_once() {
        let mut s = Stuck::default();
        for i in 0..11 {
            let args = format!(r#"{{"path":"file-{i}.rs"}}"#);
            assert!(
                s.observe("read_file", &args, true)
                    .iter()
                    .all(|n| !n.contains("task_plan")),
                "no plan nudge before twelve calls ({i})"
            );
        }
        let notes = s.observe("read_file", r#"{"path":"file-11.rs"}"#, true);
        assert!(notes.iter().any(|n| n.contains("task_plan")), "{notes:?}");
        let more = s.observe("read_file", r#"{"path":"file-12.rs"}"#, true);
        assert!(
            more.iter().all(|n| !n.contains("task_plan")),
            "only once: {more:?}"
        );
    }

    #[test]
    fn an_existing_plan_suppresses_the_early_plan_nudge() {
        let mut s = Stuck::default();
        s.note_plan_exists(true);
        for i in 0..12 {
            let args = format!(r#"{{"path":"file-{i}.rs"}}"#);
            let notes = s.observe("read_file", &args, true);
            assert!(
                notes.iter().all(|n| !n.contains("registre-o agora")),
                "call {i}: {notes:?}"
            );
        }
    }

    #[test]
    fn three_edits_since_the_last_task_update_warn_the_plan_is_stale() {
        let mut s = Stuck::default();
        s.note_plan_exists(true);
        for i in 0..2 {
            let notes = s.observe("edit_file", &format!(r#"{{"path":"f{i}.rs"}}"#), true);
            assert!(
                notes.iter().all(|n| !n.contains("editou")),
                "edit {i}: {notes:?}"
            );
        }
        let notes = s.observe("edit_file", r#"{"path":"f2.rs"}"#, true);
        assert!(notes.iter().any(|n| n.contains("task_update")), "{notes:?}");
        // One reminder per turn: the model has been told; repeating it is noise.
        let more = s.observe("edit_file", r#"{"path":"f3.rs"}"#, true);
        assert!(more.iter().all(|n| !n.contains("editou")), "{more:?}");
        // A real task update resets the edit counter.
        s.observe("task_update", r#"{"id":1,"status":"completed"}"#, true);
        let after = s.observe("edit_file", r#"{"path":"g0.rs"}"#, true);
        assert!(after.iter().all(|n| !n.contains("editou")), "{after:?}");
    }

    fn call(name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: format!("id-{name}"),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    #[test]
    fn planning_churn_warns_after_four_long_reasoning_steps_with_a_plan() {
        let mut s = Stuck::default();
        s.note_plan_exists(true);
        let long = "gap: imports icons labels spacing ".repeat(80);
        for i in 0..3 {
            assert!(
                s.observe_reasoning(&long, &[]).is_none(),
                "step {i} is not the threshold"
            );
        }
        let note = s.observe_reasoning(&long, &[]).expect("fourth step");
        assert!(note.contains("[Pensamento]"), "{note}");
        // One reminder per turn; an edit resets the streak but not the notice.
        let edit = [call("edit_file", r#"{"path":"x"}"#)];
        assert!(s.observe_reasoning(&long, &edit).is_none());
        for _ in 0..4 {
            assert!(s.observe_reasoning(&long, &[]).is_none());
        }
    }

    #[test]
    fn single_read_steps_in_a_row_earn_one_batching_note() {
        let mut s = Stuck::default();
        let one = [call("read_file", r#"{"path":"a"}"#)];
        let two = [call("read_file", r#"{"path":"a"}"#), call("grep", "{}")];
        // A batched step breaks the streak.
        for _ in 0..SERIAL_READS - 1 {
            assert!(s.observe_step(&one).is_none());
        }
        assert!(s.observe_step(&two).is_none());
        for _ in 0..SERIAL_READS - 1 {
            assert!(s.observe_step(&one).is_none());
        }
        let note = s.observe_step(&one).expect("fifth single read");
        assert!(note.contains("[Ritmo]"), "{note}");
        // Once per turn.
        for _ in 0..SERIAL_READS {
            assert!(s.observe_step(&one).is_none());
        }
    }

    #[test]
    fn planning_churn_waits_for_a_plan() {
        let mut s = Stuck::default();
        let long = "gap: imports icons labels spacing ".repeat(80);
        for _ in 0..6 {
            assert!(s.observe_reasoning(&long, &[]).is_none());
        }
    }

    #[test]
    fn plan_gate_denies_a_write_after_twelve_reads_without_a_plan() {
        let mut s = Stuck::default();
        for i in 0..12 {
            s.observe("read_file", &format!(r#"{{"path":"f{i}.rs"}}"#), true);
        }
        let gate = s
            .plan_gate("edit_file", r#"{"path":"x"}"#)
            .expect("write must be gated");
        assert!(gate.contains("enter_plan_mode"), "{gate}");
        assert!(s.plan_gate("read_file", r#"{"path":"y"}"#).is_none());
        assert!(s.plan_gate("shell", r#"{"command":"ls -la"}"#).is_none());
        assert!(s
            .plan_gate("write_file", r#"{"path":"y","content":"x"}"#)
            .is_some());
        // A checklist is the same gate, satisfied.
        s.observe(
            "task_plan",
            r#"{"steps":[{"title":"a","status":"in_progress"}]}"#,
            true,
        );
        assert!(s.plan_gate("edit_file", r#"{"path":"x"}"#).is_none());
    }

    #[test]
    fn plan_gate_accepts_an_approved_plan_mode() {
        let mut s = Stuck::default();
        for i in 0..12 {
            s.observe("read_file", &format!(r#"{{"path":"f{i}.rs"}}"#), true);
        }
        s.observe("exit_plan_mode", r#"{"plan":"fazer"}"#, true);
        assert!(s.plan_gate("edit_file", r#"{"path":"x"}"#).is_none());
    }

    #[test]
    fn plan_gate_does_not_fire_before_twelve_calls() {
        let mut s = Stuck::default();
        for i in 0..11 {
            s.observe("read_file", &format!(r#"{{"path":"f{i}.rs"}}"#), true);
        }
        assert!(s.plan_gate("edit_file", r#"{"path":"x"}"#).is_none());
    }

    #[test]
    fn varied_diagnostic_commands_ask_for_a_summary_at_six_and_twelve() {
        let mut s = Stuck::default();
        for i in 0..5 {
            let args = format!(r#"{{"command":"powershell Get-Process orion-{i}"}}"#);
            assert!(s.observe("shell", &args, true).is_empty(), "probe {i}");
        }
        let w = s.observe(
            "shell",
            r#"{"command":"powershell Get-Process orion-5"}"#,
            true,
        );
        assert!(
            w.iter().any(|l| l.contains("Experimentos")),
            "sixth probe: {w:?}"
        );
        // A normal build is not an experiment.
        assert!(s
            .observe("shell", r#"{"command":"cargo build"}"#, true)
            .is_empty());
        // An edit resets the count: the next probe starts over.
        s.observe("edit_file", r#"{"path":"app.py"}"#, true);
        assert!(s
            .observe(
                "shell",
                r#"{"command":"powershell Get-Process orion-6"}"#,
                true
            )
            .is_empty());
        let mut s = Stuck::default();
        for i in 0..11 {
            let args = format!(r#"{{"command":"curl -s http://127.0.0.1:{i}"}}"#);
            s.observe("shell", &args, true);
        }
        let w = s.observe(
            "shell",
            r#"{"command":"curl -s http://127.0.0.1:99"}"#,
            true,
        );
        assert!(
            w.iter().any(|l| l.contains("Pare de sondar")),
            "twelfth probe: {w:?}"
        );
    }
}
