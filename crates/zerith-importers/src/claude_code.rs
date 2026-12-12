//! Importar do Claude Code: sessões (`~/.claude/projects/*/*.jsonl`) e
//! configuração (instruções, MCP, skills, agentes, comandos, permissões,
//! hooks e memória).
//!
//! Tudo é lido; nada sob `~/.claude` é escrito. O leitor devolve um plano
//! (`Vec<Item>`: tipo, arquivo de origem, descrição, ação) e as funções
//! `apply_*` executam só os itens com ação `Import`/`Append`. O módulo
//! `codex` usa os mesmos tipos.
//!
//! Ideias (nenhum código copiado): Goose `session/import_formats/claude_code.rs`
//! (aaif-goose/goose, Apache-2.0) para o mapeamento de blocos; Codex
//! `external-agent-migration` (openai/codex, Apache-2.0) para título,
//! `continued-in`, MCP com `${VAR}` e reescrita de termos.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use zerith_core::settings::HookSpec;
use zerith_core::{Paths, Settings};
use zerith_mcp::config::{add_server, set_enabled, set_extra};
use zerith_mcp::{Extra, ServerConfig};
use zerith_memory::{Confidence, FactKind, MemoryBackend, Scope, SqliteMemory};
use zerith_sessions::{NewMessage, Role, Session, SessionSource, Store};

// ------------------------------------------------------------ plano comum

/// O que um item do plano importa.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Session,
    Instructions,
    Mcp,
    Skill,
    Command,
    Agent,
    Permission,
    Hook,
    Memory,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Session => "sessões",
            Kind::Instructions => "instruções",
            Kind::Mcp => "mcp",
            Kind::Skill => "skills",
            Kind::Command => "comandos",
            Kind::Agent => "agentes",
            Kind::Permission => "permissões",
            Kind::Hook => "hooks",
            Kind::Memory => "memória",
        }
    }
}

/// O que aplicar o item faria.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Novo aqui.
    Import,
    /// Já importado antes; a origem cresceu e só o novo entra.
    Append,
    /// Nada a fazer (já existe, vazio, desabilitado, não mapeado...).
    Skip,
    /// Mesmo nome já existe no Zerith com outro conteúdo; não sobrescreve.
    Conflict,
    /// Origem ilegível ou inválida.
    Error,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Import => "importar",
            Action::Append => "acrescentar",
            Action::Skip => "pular",
            Action::Conflict => "conflito",
            Action::Error => "erro",
        }
    }
}

/// Uma linha do plano. `payload` carrega o que `apply_*` precisa.
#[derive(Debug, Clone)]
pub struct Item {
    pub kind: Kind,
    pub source_path: PathBuf,
    pub description: String,
    pub action: Action,
    pub(crate) payload: Payload,
}

#[derive(Debug, Clone)]
pub(crate) enum Payload {
    None,
    Session {
        origin: Origin,
        archived: bool,
    },
    /// Seção marcada `marker` do `AGENTS.md` do Zerith com `text`.
    Instructions {
        marker: &'static str,
        text: String,
    },
    Mcp(Box<McpCandidate>),
    /// Uma pasta de skill (`source_path`) ou um `SKILL.md` gerado
    /// (`(nome, texto)`, de um comando).
    Skill {
        source: String,
        generated: Option<(String, String)>,
    },
    /// Regras de permissão para a lista `list` (`allow`/`ask`/`deny`).
    Rules {
        list: &'static str,
        rules: Vec<String>,
    },
    Hook {
        event: String,
        spec: HookSpec,
    },
    Memory {
        scope: Scope,
        kind: FactKind,
        text: String,
    },
    /// Arquivo novo a gravar em `dest`.
    File {
        dest: PathBuf,
        content: String,
    },
}

/// De qual ferramenta veio uma sessão.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    ClaudeCode,
    Codex,
}

impl Item {
    pub(crate) fn new(kind: Kind, path: &Path, description: String, action: Action) -> Self {
        Item {
            kind,
            source_path: path.to_path_buf(),
            description,
            action,
            payload: Payload::None,
        }
    }

    pub(crate) fn with(mut self, payload: Payload) -> Self {
        self.payload = payload;
        self
    }
}

/// Contadores de um tipo depois de aplicar.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub imported: usize,
    pub skipped: usize,
    pub conflict: usize,
    pub error: usize,
}

/// Resultado de `apply`: contadores por tipo e mensagens de erro (nunca
/// conteúdo de conversa, memória ou segredo).
#[derive(Debug, Default, Clone)]
pub struct Report {
    pub counts: BTreeMap<Kind, Counts>,
    pub errors: Vec<String>,
}

impl Report {
    pub(crate) fn tally(&mut self, kind: Kind, action: Action) {
        let c = self.counts.entry(kind).or_default();
        match action {
            Action::Import | Action::Append => c.imported += 1,
            Action::Skip => c.skipped += 1,
            Action::Conflict => c.conflict += 1,
            Action::Error => c.error += 1,
        }
    }

    pub(crate) fn fail(&mut self, item: &Item, why: impl std::fmt::Display) {
        self.tally(item.kind, Action::Error);
        self.errors.push(format!(
            "{} {}: {why}",
            item.kind.as_str(),
            item.source_path.display()
        ));
    }

    /// `tipo  importados N  pulados N  conflitos N  erros N`, uma linha por tipo.
    pub fn render(&self) -> String {
        let mut s = String::new();
        for (k, c) in &self.counts {
            s.push_str(&format!(
                "{:<12} importados {:>4}  pulados {:>4}  conflitos {:>3}  erros {:>3}\n",
                k.as_str(),
                c.imported,
                c.skipped,
                c.conflict,
                c.error
            ));
        }
        for e in &self.errors {
            s.push_str(&format!("erro: {e}\n"));
        }
        s
    }
}

/// O plano por tipo: contagem de cada ação e uma linha por item.
pub fn render_plan(items: &[Item]) -> String {
    let mut by: BTreeMap<Kind, Vec<&Item>> = BTreeMap::new();
    for i in items {
        by.entry(i.kind).or_default().push(i);
    }
    let mut s = String::new();
    for (k, list) in by {
        let n = |a: Action| list.iter().filter(|i| i.action == a).count();
        s.push_str(&format!(
            "== {} ({}): importar {}  acrescentar {}  pular {}  conflito {}  erro {}\n",
            k.as_str(),
            list.len(),
            n(Action::Import),
            n(Action::Append),
            n(Action::Skip),
            n(Action::Conflict),
            n(Action::Error),
        ));
        for i in list {
            s.push_str(&format!(
                "  [{}] {}  ({})\n",
                i.action.as_str(),
                i.description,
                i.source_path.display()
            ));
        }
    }
    if s.is_empty() {
        s.push_str("(nada encontrado)\n");
    }
    s
}

/// Quais partes importar.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub sessions: bool,
    pub config: bool,
    /// Sem o filtro padrão (últimos 30 dias, no máximo 50 sessões).
    pub all_sessions: bool,
    /// Sessões entram na lista; sem isso entram arquivadas (buscáveis).
    pub visible: bool,
    /// "Agora", em ms (o filtro de 30 dias é relativo a ele).
    pub now_ms: i64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            sessions: true,
            config: true,
            all_sessions: false,
            visible: false,
            now_ms: zerith_sessions::migrations::now_ms(),
        }
    }
}

/// Executa os itens do plano, tipo a tipo. Itens `Skip`/`Conflict`/`Error`
/// só entram nos contadores.
pub fn apply(items: &[Item], paths: &Paths) -> Report {
    let mut r = Report::default();
    apply_sessions(items, paths, &mut r);
    apply_instructions(items, paths, &mut r);
    apply_mcp(items, paths, &mut r);
    apply_skills(items, paths, &mut r);
    apply_files(items, Kind::Agent, &mut r);
    apply_permissions(items, paths, &mut r);
    apply_hooks(items, paths, &mut r);
    apply_memory(items, paths, &mut r);
    r
}

// ---------------------------------------------------------------- origem

/// Onde estão os arquivos do Claude Code.
#[derive(Debug, Clone)]
pub struct ClaudeSource {
    /// `~/.claude` (ou `CLAUDE_CONFIG_DIR`).
    pub home: PathBuf,
    /// `~/.claude.json`: MCP global e por projeto.
    pub claude_json: PathBuf,
    /// `claude_desktop_config.json` do Claude Desktop, se houver.
    pub desktop_config: Option<PathBuf>,
    /// Pasta do projeto atual (`.mcp.json`, `.claude/skills`, `.claude/agents`).
    pub project: Option<PathBuf>,
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

impl ClaudeSource {
    /// `CLAUDE_CONFIG_DIR` ou `~/.claude`; `None` se não existir.
    pub fn detect(project: Option<PathBuf>) -> Option<Self> {
        let home = home_dir()?;
        let (dir, json) = match std::env::var_os("CLAUDE_CONFIG_DIR") {
            Some(d) => {
                let d = PathBuf::from(d);
                (d.clone(), d.join(".claude.json"))
            }
            None => (home.join(".claude"), home.join(".claude.json")),
        };
        if !dir.is_dir() {
            return None;
        }
        let desktop = if cfg!(windows) {
            std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Claude"))
        } else if cfg!(target_os = "macos") {
            Some(home.join("Library/Application Support/Claude"))
        } else {
            Some(home.join(".config/Claude"))
        }
        .map(|d| d.join("claude_desktop_config.json"))
        .filter(|p| p.is_file());
        Some(ClaudeSource {
            home: dir,
            claude_json: json,
            desktop_config: desktop,
            project,
        })
    }
}

/// O plano completo do Claude Code.
pub fn plan(src: &ClaudeSource, paths: &Paths, opt: &Options) -> Vec<Item> {
    let mut items = Vec::new();
    if opt.sessions {
        let files = claude_session_files(&src.home);
        items.extend(plan_sessions(Origin::ClaudeCode, files, paths, opt));
    }
    if opt.config {
        items.extend(plan_instructions(
            &src.home.join("CLAUDE.md"),
            CLAUDE_MARKER,
            paths,
        ));
        items.extend(plan_mcp(claude_mcp(src), paths));
        let proj = |sub: &str| src.project.iter().map(|p| p.join(sub)).collect::<Vec<_>>();
        let mut skills = vec![src.home.join("skills")];
        skills.extend(proj(".claude/skills"));
        items.extend(plan_skills(&skills, "claude-code", paths));
        let mut commands = vec![src.home.join("commands")];
        commands.extend(proj(".claude/commands"));
        items.extend(plan_commands(&commands, paths));
        let mut agents = vec![src.home.join("agents")];
        agents.extend(proj(".claude/agents"));
        items.extend(plan_agents(&agents, paths));
        items.extend(plan_permissions(&src.home, paths));
        items.extend(plan_hooks(&src.home, paths));
        items.extend(plan_memory(claude_memory_files(&src.home), paths));
    }
    items
}

// ------------------------------------------------------------ instruções

pub(crate) const CLAUDE_MARKER: &str = "claude-code";
pub(crate) const CODEX_MARKER: &str = "codex";

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Troca `needle` por `repl` só quando é palavra inteira.
fn replace_word(input: &str, needle: &str, repl: &str, ignore_case: bool) -> String {
    let fold = |x: &str| {
        if ignore_case {
            x.to_ascii_lowercase()
        } else {
            x.to_string()
        }
    };
    let (hay, needle) = (fold(input), fold(needle));
    let b = input.as_bytes();
    let (mut out, mut last, mut from) = (String::new(), 0, 0);
    while let Some(pos) = hay[from..].find(&needle) {
        let (s, e) = (from + pos, from + pos + needle.len());
        let before = s == 0 || !word_byte(b[s - 1]);
        let after = e == b.len() || !word_byte(b[e]);
        if before && after {
            out.push_str(&input[last..s]);
            out.push_str(repl);
            last = e;
        }
        from = e;
    }
    out.push_str(&input[last..]);
    out
}

/// "CLAUDE.md" → "AGENTS.md", "Claude Code"/"Codex" → "Zerith", fora de
/// palavras que são URL ou caminho (têm `://`, `/` ou `\`), que ficam como
/// estão. Ideia do `rewrite.rs` do Codex (openai/codex, Apache-2.0).
pub(crate) fn rewrite_terms(text: &str) -> String {
    let fix = |chunk: &str| {
        let t = replace_word(chunk, "CLAUDE.md", "AGENTS.md", true);
        let t = replace_word(&t, "Claude Code", "Zerith", false);
        replace_word(&t, "Codex", "Zerith", false)
    };
    let mut out = String::with_capacity(text.len());
    let mut plain = String::new();
    for piece in text.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end();
        if word.contains("://") || word.contains('/') || word.contains('\\') {
            out.push_str(&fix(&plain));
            plain.clear();
            out.push_str(piece);
        } else {
            plain.push_str(piece);
        }
    }
    out.push_str(&fix(&plain));
    out
}

fn section_bounds(marker: &str) -> (String, String) {
    (
        format!("<!-- zerith-import:{marker}:begin -->"),
        format!("<!-- zerith-import:{marker}:end -->"),
    )
}

/// `doc` com a seção marcada trocada por `body` (ou acrescentada no fim).
pub(crate) fn with_section(doc: &str, marker: &str, body: &str) -> String {
    let (begin, end) = section_bounds(marker);
    let block = format!("{begin}\n{}\n{end}", body.trim());
    if let (Some(s), Some(e)) = (doc.find(&begin), doc.find(&end)) {
        if s < e {
            return format!("{}{block}{}", &doc[..s], &doc[e + end.len()..]);
        }
    }
    if doc.trim().is_empty() {
        format!("{block}\n")
    } else {
        format!("{}\n\n{block}\n", doc.trim_end())
    }
}

/// Um item para o arquivo de instruções `file` (se existir).
pub(crate) fn plan_instructions(file: &Path, marker: &'static str, paths: &Paths) -> Vec<Item> {
    let Ok(raw) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    if raw.trim().is_empty() {
        return vec![Item::new(
            Kind::Instructions,
            file,
            "vazio".into(),
            Action::Skip,
        )];
    }
    let text = rewrite_terms(raw.trim());
    let current = std::fs::read_to_string(paths.instructions()).unwrap_or_default();
    let (action, what) = if with_section(&current, marker, &text) == current {
        (Action::Skip, "já está no AGENTS.md do Zerith")
    } else if current.contains(&section_bounds(marker).0) {
        (Action::Import, "atualizar a seção no AGENTS.md do Zerith")
    } else {
        (Action::Import, "nova seção no AGENTS.md do Zerith")
    };
    let desc = format!("{what} ({} linhas)", text.lines().count());
    vec![Item::new(Kind::Instructions, file, desc, action)
        .with(Payload::Instructions { marker, text })]
}

/// Grava a seção marcada no `<raiz>/AGENTS.md`, sem tocar no resto.
pub fn apply_instructions(items: &[Item], paths: &Paths, r: &mut Report) {
    for item in items.iter().filter(|i| i.kind == Kind::Instructions) {
        let Payload::Instructions { marker, text } = &item.payload else {
            r.tally(item.kind, item.action);
            continue;
        };
        if item.action != Action::Import {
            r.tally(item.kind, item.action);
            continue;
        }
        let file = paths.instructions();
        let current = std::fs::read_to_string(&file).unwrap_or_default();
        let done = std::fs::create_dir_all(paths.root())
            .and_then(|_| std::fs::write(&file, with_section(&current, marker, text)));
        match done {
            Ok(()) => r.tally(item.kind, Action::Import),
            Err(e) => r.fail(item, e),
        }
    }
}

// ------------------------------------------------------------------- mcp

/// Um servidor lido de outra ferramenta, já no formato do Zerith.
#[derive(Debug, Clone, PartialEq)]
pub struct McpCandidate {
    pub cfg: ServerConfig,
    pub extra: Extra,
    pub enabled: bool,
    /// Chaves de env/headers retiradas por parecerem segredo (só o nome).
    pub removed: Vec<String>,
    /// Por que não dá para importar (desabilitado, sse, inválido).
    pub skip: Option<String>,
}

/// Nome de variável ou header que guarda segredo.
fn secret_name(k: &str) -> bool {
    let k = k.to_ascii_uppercase().replace('-', "_");
    [
        "API_KEY", "APIKEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "AUTH",
    ]
    .iter()
    .any(|w| k.contains(w))
}

/// Mantém referências `${VAR}` (o valor fica no ambiente, não no arquivo);
/// tira valores literais com nome de segredo ou com cara de chave.
fn keep_safe(
    map: impl IntoIterator<Item = (String, String)>,
    removed: &mut Vec<String>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let reference = v.contains("${");
        if !reference && (secret_name(&k) || zerith_security::redact(&v) != v) {
            removed.push(k);
        } else {
            out.insert(k, v);
        }
    }
    out
}

fn json_pairs(v: Option<&Value>) -> Vec<(String, String)> {
    v.and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

/// Um servidor no formato `mcpServers` do Claude Code / Claude Desktop.
pub fn mcp_from_claude_json(name: &str, v: &Value, desktop: bool) -> McpCandidate {
    let mut removed = Vec::new();
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let ty = s("type").unwrap_or_default();
    let cfg = ServerConfig {
        name: name.to_string(),
        command: s("command").filter(|c| !c.trim().is_empty()),
        args: v
            .get("args")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        url: s("url").filter(|u| !u.is_empty()),
        timeout_ms: None,
        auth: None,
        env: Default::default(),
        origin: zerith_mcp::Origin::User,
    };
    let extra = Extra {
        env: keep_safe(json_pairs(v.get("env")), &mut removed),
        headers: keep_safe(json_pairs(v.get("headers")), &mut removed),
    };
    let off = v.get("disabled").and_then(Value::as_bool) == Some(true)
        || v.get("enabled").and_then(Value::as_bool) == Some(false);
    let skip = if off && !desktop {
        Some("desabilitado na origem".to_string())
    } else if ty == "sse" {
        Some("transporte sse não é suportado (só stdio e Streamable HTTP)".into())
    } else {
        cfg.validate().err()
    };
    McpCandidate {
        cfg,
        extra,
        // Claude Desktop: entra desligado, a pessoa liga depois de revisar.
        enabled: !desktop,
        removed,
        skip,
    }
}

/// Um `[mcp_servers.<nome>]` do `config.toml` do Codex.
pub fn mcp_from_codex_toml(name: &str, t: &toml::Table) -> McpCandidate {
    let mut removed = Vec::new();
    let s = |k: &str| t.get(k).and_then(toml::Value::as_str).map(str::to_string);
    let pairs = |k: &str| -> Vec<(String, String)> {
        t.get(k)
            .and_then(toml::Value::as_table)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut headers = pairs("http_headers");
    // Cabeçalhos que o Codex lê de variáveis: viram referências `${VAR}`.
    for (h, var) in pairs("env_http_headers") {
        headers.push((h, format!("${{{var}}}")));
    }
    if let Some(var) = s("bearer_token_env_var") {
        headers.push(("Authorization".into(), format!("Bearer ${{{var}}}")));
    }
    let timeout = t
        .get("tool_timeout_sec")
        .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
        .map(|s| (s * 1000.0) as u64);
    let cfg = ServerConfig {
        name: name.to_string(),
        command: s("command").filter(|c| !c.trim().is_empty()),
        args: t
            .get("args")
            .and_then(toml::Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        url: s("url").filter(|u| !u.is_empty()),
        timeout_ms: timeout,
        auth: None,
        env: Default::default(),
        origin: zerith_mcp::Origin::User,
    };
    let extra = Extra {
        env: keep_safe(pairs("env"), &mut removed),
        headers: keep_safe(headers, &mut removed),
    };
    let skip = if t.get("enabled").and_then(toml::Value::as_bool) == Some(false) {
        Some("desabilitado na origem".to_string())
    } else {
        cfg.validate().err()
    };
    McpCandidate {
        cfg,
        extra,
        enabled: true,
        removed,
        skip,
    }
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

/// `C:\X\` e `c:/x` são a mesma pasta de projeto no `~/.claude.json`.
fn same_dir(a: &str, b: &Path) -> bool {
    let norm = |s: &str| {
        let s = s.replace('\\', "/").trim_end_matches('/').to_string();
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s
        }
    };
    norm(a) == norm(&b.to_string_lossy())
}

/// Todos os servidores MCP do Claude Code (e do Claude Desktop), na ordem
/// de leitura; o primeiro de cada nome vale.
pub fn claude_mcp(src: &ClaudeSource) -> Vec<(PathBuf, McpCandidate)> {
    let mut out = Vec::new();
    let mut take = |file: &Path, servers: Option<&Value>, desktop: bool| {
        if let Some(map) = servers.and_then(Value::as_object) {
            for (name, v) in map {
                out.push((file.to_path_buf(), mcp_from_claude_json(name, v, desktop)));
            }
        }
    };
    if let Some(j) = read_json(&src.claude_json) {
        take(&src.claude_json, j.get("mcpServers"), false);
        if let (Some(dir), Some(projects)) =
            (&src.project, j.get("projects").and_then(Value::as_object))
        {
            for (k, p) in projects {
                if same_dir(k, dir) {
                    take(&src.claude_json, p.get("mcpServers"), false);
                }
            }
        }
    }
    let settings = src.home.join("settings.json");
    if let Some(j) = read_json(&settings) {
        take(&settings, j.get("mcpServers"), false);
    }
    if let Some(dir) = &src.project {
        let f = dir.join(".mcp.json");
        if let Some(j) = read_json(&f) {
            take(&f, j.get("mcpServers"), false);
        }
    }
    if let Some(f) = &src.desktop_config {
        if let Some(j) = read_json(f) {
            take(f, j.get("mcpServers"), true);
        }
    }
    out
}

/// Os `[mcp_servers]` do `config.toml` do Codex.
pub fn codex_mcp(config: &Path) -> Result<Vec<(PathBuf, McpCandidate)>, String> {
    let Ok(text) = std::fs::read_to_string(config) else {
        return Ok(Vec::new());
    };
    let t: toml::Table = toml::from_str(&text).map_err(|e| e.message().to_string())?;
    Ok(t.get("mcp_servers")
        .and_then(toml::Value::as_table)
        .map(|m| {
            m.iter()
                .filter_map(|(n, v)| {
                    Some((config.to_path_buf(), mcp_from_codex_toml(n, v.as_table()?)))
                })
                .collect()
        })
        .unwrap_or_default())
}

/// Um item por servidor: importar, pular (desabilitado, inválido, igual ao
/// que já existe) ou conflito (mesmo nome, outra definição).
pub(crate) fn plan_mcp(found: Vec<(PathBuf, McpCandidate)>, paths: &Paths) -> Vec<Item> {
    let loaded = zerith_mcp::load_servers(paths, None);
    let have: Vec<&ServerConfig> = loaded.servers.iter().chain(&loaded.disabled).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut items = Vec::new();
    for (file, c) in found {
        let name = c.cfg.name.clone();
        let target = c
            .cfg
            .command
            .clone()
            .or_else(|| c.cfg.url.clone())
            .unwrap_or_default();
        let mut desc = format!("{name} ({target})");
        if !c.enabled {
            desc.push_str(", entra desligado");
        }
        if !c.removed.is_empty() {
            desc.push_str(&format!(", segredos retirados: {}", c.removed.join(", ")));
        }
        let action = if let Some(why) = &c.skip {
            desc.push_str(&format!(": {why}"));
            Action::Skip
        } else if let Some(h) = have.iter().find(|h| h.name == name) {
            let same = h.command == c.cfg.command && h.args == c.cfg.args && h.url == c.cfg.url;
            desc.push_str(if same {
                ": já existe igual"
            } else {
                ": já existe outro com esse nome"
            });
            if same {
                Action::Skip
            } else {
                Action::Conflict
            }
        } else if !seen.insert(name) {
            desc.push_str(": nome repetido em outra origem");
            Action::Conflict
        } else {
            Action::Import
        };
        items.push(Item::new(Kind::Mcp, &file, desc, action).with(Payload::Mcp(Box::new(c))));
    }
    items
}

/// Grava os servidores no `<raiz>/mcp.toml` (env/headers só com o que
/// sobrou do filtro de segredos), nunca por cima de um nome existente.
pub fn apply_mcp(items: &[Item], paths: &Paths, r: &mut Report) {
    for item in items.iter().filter(|i| i.kind == Kind::Mcp) {
        let Payload::Mcp(c) = &item.payload else {
            r.tally(item.kind, item.action);
            continue;
        };
        if item.action != Action::Import {
            r.tally(item.kind, item.action);
            continue;
        }
        let loaded = zerith_mcp::load_servers(paths, None);
        if loaded
            .servers
            .iter()
            .chain(&loaded.disabled)
            .any(|s| s.name == c.cfg.name)
        {
            r.tally(item.kind, Action::Conflict);
            continue;
        }
        let name = &c.cfg.name;
        let done = add_server(paths, c.cfg.clone())
            .and_then(|_| set_extra(paths, name, &c.extra))
            .and_then(|_| set_enabled(paths, name, c.enabled));
        match done {
            Ok(()) => r.tally(item.kind, Action::Import),
            Err(e) => r.fail(item, e),
        }
    }
}

// ------------------------------------------------- skills, comandos, agentes

/// Pastas com `SKILL.md` direto abaixo de `root`. Links simbólicos e pastas
/// ocultas (`.system`) ficam de fora.
pub(crate) fn skill_dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.join("SKILL.md").is_file())
        .collect();
    v.sort();
    v
}

fn md_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .collect();
    v.sort();
    v
}

/// Nomes já na biblioteca de skills, lidos sem criar nada em disco.
fn installed_skills(paths: &Paths) -> Vec<zerith_skills::Installed> {
    std::fs::read(paths.skills().join("manifest.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<zerith_skills::install::Manifest>(&b).ok())
        .map(|m| m.skills)
        .unwrap_or_default()
}

/// Ação para uma skill `name` vinda de `source`: nova, já importada daqui
/// (pular) ou mesmo nome de outra origem (conflito).
fn skill_action(
    name: &str,
    source: &str,
    have: &[zerith_skills::Installed],
    paths: &Paths,
    seen: &mut HashSet<String>,
) -> (Action, &'static str) {
    if let Some(i) = have.iter().find(|i| i.name == name) {
        if i.source == source {
            (Action::Skip, "já importada")
        } else {
            (Action::Conflict, "já existe skill com esse nome")
        }
    } else if paths.skills().join(name).exists() || !seen.insert(name.to_string()) {
        (Action::Conflict, "nome já usado")
    } else {
        (Action::Import, "")
    }
}

/// Um item por pasta de skill encontrada em `roots`.
pub(crate) fn plan_skills(roots: &[PathBuf], tool: &str, paths: &Paths) -> Vec<Item> {
    let have = installed_skills(paths);
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for dir in roots.iter().flat_map(|r| skill_dirs(r)) {
        let skill = match zerith_skills::scan(&dir) {
            Ok(s) => s,
            Err(e) => {
                items.push(Item::new(Kind::Skill, &dir, e.to_string(), Action::Error));
                continue;
            }
        };
        let name = skill.frontmatter.name;
        let source = format!("{tool}:{}", dir.display());
        let (action, why) = skill_action(&name, &source, &have, paths, &mut seen);
        let desc = if why.is_empty() {
            name.clone()
        } else {
            format!("{name}: {why}")
        };
        items.push(
            Item::new(Kind::Skill, &dir, desc, action).with(Payload::Skill {
                source,
                generated: None,
            }),
        );
    }
    items
}

/// `deploy prod.md` → `cmd-deploy-prod`: o que `validate_dir_name` aceita.
fn command_skill_name(stem: &str) -> Option<String> {
    let mut s = String::new();
    for c in stem.to_ascii_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    let s = s.trim_matches('-');
    (!s.is_empty()).then(|| format!("cmd-{s}"))
}

/// Frontmatter `description:` (se houver) e o corpo de um comando.
fn split_frontmatter(text: &str) -> (String, &str) {
    let text = text.trim_start_matches('\u{feff}');
    let Some(rest) = text.strip_prefix("---") else {
        return (String::new(), text);
    };
    let Some(end) = rest.find("\n---") else {
        return (String::new(), text);
    };
    let desc = rest[..end]
        .lines()
        .find_map(|l| l.strip_prefix("description:"))
        .map(|d| d.trim().trim_matches(['"', '\'']).to_string())
        .unwrap_or_default();
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']);
    (desc, body)
}

/// O `SKILL.md` de um comando `/stem`.
fn command_skill(name: &str, stem: &str, text: &str) -> String {
    let (desc, body) = split_frontmatter(text);
    let desc = if desc.is_empty() {
        body.lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("")
            .to_string()
    } else {
        desc
    };
    let desc: String = format!("Comando /{stem} importado. {desc}")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('"', "'")
        .chars()
        .take(1000)
        .collect();
    format!(
        "---\nname: {name}\ndescription: \"{desc}\"\n---\n\n{}\n\n(Comando /{stem}: os \
         argumentos são o texto que o usuário escreveu depois de /{stem}; onde o texto acima \
         diz $ARGUMENTS, use esse texto.)\n",
        rewrite_terms(body.trim_end())
    )
}

/// `commands/*.md` → skills `cmd-<nome>` (o Zerith não tem comandos `/x`
/// próprios; o mesmo caminho que `zerith-plugins` usa para plugins).
pub(crate) fn plan_commands(dirs: &[PathBuf], paths: &Paths) -> Vec<Item> {
    let have = installed_skills(paths);
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for file in dirs.iter().flat_map(|d| md_files(d)) {
        let stem = file
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let (Some(name), Ok(text)) = (command_skill_name(&stem), std::fs::read_to_string(&file))
        else {
            items.push(Item::new(
                Kind::Command,
                &file,
                format!("/{stem}: ilegível"),
                Action::Error,
            ));
            continue;
        };
        let source = format!("claude-code:{}", file.display());
        let (action, why) = skill_action(&name, &source, &have, paths, &mut seen);
        let desc = format!(
            "/{stem} → skill {name}{}{why}",
            if why.is_empty() { "" } else { ": " }
        );
        items.push(
            Item::new(Kind::Command, &file, desc, action).with(Payload::Skill {
                source,
                generated: Some((name.clone(), command_skill(&name, &stem, &text))),
            }),
        );
    }
    items
}

/// Instala skills e comandos pela `Library` (varredura, checagem de nome,
/// manifesto atômico), como qualquer outra instalação: ativas.
pub fn apply_skills(items: &[Item], paths: &Paths, r: &mut Report) {
    let mine: Vec<&Item> = items
        .iter()
        .filter(|i| matches!(i.kind, Kind::Skill | Kind::Command))
        .collect();
    if mine.iter().all(|i| i.action != Action::Import) {
        for i in mine {
            r.tally(i.kind, i.action);
        }
        return;
    }
    let lib = match zerith_skills::Library::open(paths.skills()) {
        Ok(l) => l,
        Err(e) => {
            for i in mine {
                r.fail(i, &e);
            }
            return;
        }
    };
    let staging = paths.root().join(".import-staging");
    for item in mine {
        let Payload::Skill { source, generated } = &item.payload else {
            r.tally(item.kind, item.action);
            continue;
        };
        if item.action != Action::Import {
            r.tally(item.kind, item.action);
            continue;
        }
        let from = match generated {
            None => Ok(item.source_path.clone()),
            Some((name, text)) => {
                let d = staging.join(name);
                std::fs::create_dir_all(&d)
                    .and_then(|_| std::fs::write(d.join("SKILL.md"), text))
                    .map(|_| d)
            }
        };
        let done = from
            .map_err(|e| e.to_string())
            .and_then(|dir| lib.install(&dir, source).map_err(|e| e.to_string()));
        match done {
            Ok(_) => r.tally(item.kind, Action::Import),
            Err(e) => r.fail(item, e),
        }
    }
    let _ = std::fs::remove_dir_all(&staging);
}

/// Aliases de modelo do Claude Code que não são nomes de modelo do Zerith.
const MODEL_ALIASES: [&str; 5] = ["sonnet", "opus", "haiku", "fable", "inherit"];

/// O arquivo de agente como o Zerith vai gravar: frontmatter igual (o Zerith
/// lê os nomes de campo do Claude Code e mapeia as ferramentas), sem `model`
/// quando é um alias (`sonnet`...), corpo com termos reescritos.
fn convert_agent(text: &str) -> (String, bool) {
    let text = text.trim_start_matches('\u{feff}');
    let Some(rest) = text.strip_prefix("---") else {
        return (rewrite_terms(text), false);
    };
    let Some(end) = rest.find("\n---") else {
        return (rewrite_terms(text), false);
    };
    let mut dropped = false;
    let header: Vec<&str> = rest[..end]
        .lines()
        .filter(|l| {
            let alias = l
                .strip_prefix("model:")
                .is_some_and(|m| MODEL_ALIASES.contains(&m.trim().trim_matches(['"', '\''])));
            dropped |= alias;
            !alias
        })
        .collect();
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']);
    (
        format!("---{}\n---\n{}", header.join("\n"), rewrite_terms(body)),
        dropped,
    )
}

/// `agents/*.md` → `<raiz>/agents/<nome>.md`.
pub(crate) fn plan_agents(dirs: &[PathBuf], paths: &Paths) -> Vec<Item> {
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for file in dirs.iter().flat_map(|d| md_files(d)) {
        let Ok(text) = std::fs::read_to_string(&file) else {
            items.push(Item::new(
                Kind::Agent,
                &file,
                "ilegível".into(),
                Action::Error,
            ));
            continue;
        };
        let stem = file
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let def = zerith_core::agents::parse(stem, &text, file.clone(), "user");
        let name = def.name.clone();
        let valid = !name.is_empty()
            && name != zerith_core::agents::DEFAULT
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid {
            items.push(Item::new(
                Kind::Agent,
                &file,
                format!("{name}: nome inválido"),
                Action::Error,
            ));
            continue;
        }
        let (content, dropped) = convert_agent(&text);
        let dest = paths.agents().join(format!("{name}.md"));
        let mut desc = name.clone();
        if dropped {
            desc.push_str(" (model alias removido: usa o modelo da conversa)");
        }
        let action = match std::fs::read_to_string(&dest) {
            Ok(cur) if cur == content => {
                desc.push_str(": já importado");
                Action::Skip
            }
            Ok(_) => {
                desc.push_str(": já existe agente com esse nome");
                Action::Conflict
            }
            Err(_) if !seen.insert(name) => {
                desc.push_str(": nome repetido");
                Action::Conflict
            }
            Err(_) => Action::Import,
        };
        items.push(
            Item::new(Kind::Agent, &file, desc, action).with(Payload::File { dest, content }),
        );
    }
    items
}

/// Grava arquivos novos (agentes, scripts de hook) sem sobrescrever.
pub fn apply_files(items: &[Item], kind: Kind, r: &mut Report) {
    for item in items.iter().filter(|i| i.kind == kind) {
        let Payload::File { dest, content } = &item.payload else {
            r.tally(item.kind, item.action);
            continue;
        };
        if item.action != Action::Import {
            r.tally(item.kind, item.action);
            continue;
        }
        if dest.exists() {
            r.tally(item.kind, Action::Conflict);
            continue;
        }
        let done = dest
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| std::fs::write(dest, content));
        match done {
            Ok(()) => r.tally(item.kind, Action::Import),
            Err(e) => r.fail(item, e),
        }
    }
}

// ------------------------------------------------------ permissões e hooks

/// `settings.json` + `settings.local.json` do usuário, nessa ordem.
fn claude_settings(home: &Path) -> Vec<(PathBuf, Value)> {
    ["settings.json", "settings.local.json"]
        .iter()
        .map(|f| home.join(f))
        .filter_map(|p| Some((p.clone(), read_json(&p)?)))
        .collect()
}

/// Uma regra do Claude Code nas do Zerith (vazio: sem equivalente).
pub fn map_permission(rule: &str) -> Vec<String> {
    let rule = rule.trim();
    let (tool, spec) = match rule.split_once('(') {
        Some((t, rest)) => match rest.strip_suffix(')') {
            Some(s) => (t.trim(), Some(s.trim())),
            None => return Vec::new(),
        },
        None => (rule, None),
    };
    let with = |names: &[&str], s: Option<String>| -> Vec<String> {
        names
            .iter()
            .map(|n| match &s {
                Some(s) => format!("{n}({s})"),
                None => n.to_string(),
            })
            .collect()
    };
    // `//abs` é absoluto no Claude Code; `/x` é relativo ao arquivo de
    // configuração, sem equivalente aqui.
    let path = |s: Option<&str>| -> Option<Option<String>> {
        match s {
            None => Some(None),
            Some(p) if p.starts_with("//") => Some(Some(p[1..].to_string())),
            Some(p) if p.starts_with('/') => None,
            Some(p) => Some(Some(p.to_string())),
        }
    };
    match tool {
        "Bash" => match spec {
            None => with(&["shell"], None),
            Some(s) => {
                let s = match s.strip_suffix(":*") {
                    Some(prefix) => format!("{prefix} *"),
                    None => s.to_string(),
                };
                with(&["shell"], Some(s))
            }
        },
        "Read" => path(spec).map_or(Vec::new(), |s| with(&["read_file"], s)),
        "Write" => path(spec).map_or(Vec::new(), |s| with(&["write_file"], s)),
        // `Edit` vale para toda ferramenta que edita arquivo.
        "Edit" | "MultiEdit" => path(spec).map_or(Vec::new(), |s| {
            with(&["edit_file", "multi_edit", "write_file"], s)
        }),
        "WebFetch" => match spec {
            None => with(&["web_fetch"], None),
            Some(s) => match s.strip_prefix("domain:") {
                Some(d) if !d.is_empty() => with(&["web_fetch"], Some(format!("https://{d}/*"))),
                _ => Vec::new(),
            },
        },
        "WebSearch" if spec.is_none() => with(&["web_search"], None),
        "Glob" if spec.is_none() => with(&["glob"], None),
        "Grep" if spec.is_none() => with(&["grep"], None),
        "LS" if spec.is_none() => with(&["list_dir"], None),
        t if t.starts_with("mcp__") && spec.is_none() => {
            // `mcp__servidor` no Claude Code é o servidor inteiro.
            if t.matches("__").count() == 1 {
                vec![format!("{t}__*")]
            } else {
                vec![t.to_string()]
            }
        }
        _ => Vec::new(),
    }
}

/// Um item por regra de `permissions.allow/ask/deny`; sem equivalente fica
/// como pular, com "não mapeado".
pub(crate) fn plan_permissions(home: &Path, paths: &Paths) -> Vec<Item> {
    let user = Settings::load_with_env(paths, None, |_| None)
        .settings
        .permissions;
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for (file, v) in claude_settings(home) {
        for list in ["allow", "ask", "deny"] {
            let rules = v
                .get("permissions")
                .and_then(|p| p.get(list))
                .and_then(Value::as_array);
            for rule in rules.into_iter().flatten().filter_map(Value::as_str) {
                let mapped = map_permission(rule);
                let have = match list {
                    "allow" => &user.allow,
                    "ask" => &user.ask,
                    _ => &user.deny,
                };
                let (action, desc) = if mapped.is_empty() {
                    (Action::Skip, format!("{list} {rule}: não mapeado"))
                } else if mapped.iter().all(|m| have.contains(m)) {
                    (Action::Skip, format!("{list} {rule}: já existe"))
                } else if !seen.insert((list, mapped.clone())) {
                    (Action::Skip, format!("{list} {rule}: repetida"))
                } else {
                    (
                        Action::Import,
                        format!("{list} {rule} → {}", mapped.join(", ")),
                    )
                };
                items.push(
                    Item::new(Kind::Permission, &file, desc, action).with(Payload::Rules {
                        list,
                        rules: mapped,
                    }),
                );
            }
        }
    }
    items
}

/// Acrescenta as regras ao `settings.toml` do usuário (nunca ao projeto).
pub fn apply_permissions(items: &[Item], paths: &Paths, r: &mut Report) {
    let todo: Vec<&Item> = items
        .iter()
        .filter(|i| i.kind == Kind::Permission && i.action == Action::Import)
        .collect();
    for i in items
        .iter()
        .filter(|i| i.kind == Kind::Permission && i.action != Action::Import)
    {
        r.tally(i.kind, i.action);
    }
    if todo.is_empty() {
        return;
    }
    let done = Settings::save_user(paths, |s| {
        for item in &todo {
            let Payload::Rules { list, rules } = &item.payload else {
                continue;
            };
            let target = match *list {
                "allow" => &mut s.permissions.allow,
                "ask" => &mut s.permissions.ask,
                _ => &mut s.permissions.deny,
            };
            for rule in rules {
                if !target.contains(rule) {
                    target.push(rule.clone());
                }
            }
        }
    });
    for item in todo {
        match &done {
            Ok(()) => r.tally(item.kind, Action::Import),
            Err(e) => r.fail(item, e),
        }
    }
}

/// O comando com `~/.claude/hooks/` (em qualquer grafia) apontando para a
/// pasta de hooks do Zerith.
fn rewrite_hook_paths(cmd: &str, from: &Path, to: &Path) -> String {
    let to = to.to_string_lossy().replace('\\', "/");
    let abs = from.to_string_lossy().to_string();
    let mut out = cmd.to_string();
    for f in [
        abs.clone(),
        abs.replace('\\', "/"),
        "~/.claude/hooks".to_string(),
        "$HOME/.claude/hooks".to_string(),
        "${HOME}/.claude/hooks".to_string(),
        "%USERPROFILE%\\.claude\\hooks".to_string(),
    ] {
        out = out.replace(&f, &to);
    }
    out
}

/// Hooks `type: command` do `settings.json`, e os scripts de
/// `~/.claude/hooks/` copiados para `<raiz>/hooks/` (sem sobrescrever).
pub(crate) fn plan_hooks(home: &Path, paths: &Paths) -> Vec<Item> {
    let user = Settings::load_with_env(paths, None, |_| None)
        .settings
        .hooks;
    let current = toml::Value::try_from(&user).ok();
    let src_dir = home.join("hooks");
    let dest_dir = paths.root().join("hooks");
    let mut items = Vec::new();
    for file in std::fs::read_dir(&src_dir).into_iter().flatten().flatten() {
        if !file.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let dest = dest_dir.join(file.file_name());
        let name = file.file_name().to_string_lossy().into_owned();
        let Ok(content) = std::fs::read_to_string(file.path()) else {
            items.push(Item::new(
                Kind::Hook,
                &file.path(),
                format!("script {name}: ilegível"),
                Action::Error,
            ));
            continue;
        };
        let (action, why) = match std::fs::read_to_string(&dest) {
            Ok(c) if c == content => (Action::Skip, ": já copiado"),
            Ok(_) => (Action::Conflict, ": já existe outro com esse nome"),
            Err(_) => (Action::Import, ""),
        };
        items.push(
            Item::new(
                Kind::Hook,
                &file.path(),
                format!("script {name} → <raiz>/hooks{why}"),
                action,
            )
            .with(Payload::File { dest, content }),
        );
    }
    let mut seen = HashSet::new();
    for (file, v) in claude_settings(home) {
        let Some(events) = v.get("hooks").and_then(Value::as_object) else {
            continue;
        };
        for (event, list) in events {
            for group in list.as_array().into_iter().flatten() {
                let matcher = group
                    .get("matcher")
                    .and_then(Value::as_str)
                    .and_then(zerith_plugins::translate_hook_matcher);
                for h in group
                    .get("hooks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let ty = h.get("type").and_then(Value::as_str).unwrap_or("command");
                    let cmd = h
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let label = format!("{event} {}", matcher.as_deref().unwrap_or("*"));
                    let item = |d: String, a: Action| Item::new(Kind::Hook, &file, d, a);
                    if ty != "command" || cmd.is_empty() {
                        items.push(item(
                            format!("{label}: tipo {ty} não suportado"),
                            Action::Skip,
                        ));
                        continue;
                    }
                    let ev_ok = current
                        .as_ref()
                        .and_then(|c| c.get(event.as_str()))
                        .is_some();
                    if !ev_ok {
                        items.push(item(format!("{label}: evento desconhecido"), Action::Skip));
                        continue;
                    }
                    let command = rewrite_hook_paths(cmd, &src_dir, &dest_dir);
                    let timeout_ms = h
                        .get("timeout")
                        .and_then(Value::as_u64)
                        .map_or(60_000, |s| s * 1000);
                    let spec = HookSpec {
                        matcher: matcher.clone(),
                        command: command.clone(),
                        timeout_ms,
                    };
                    let exists = current
                        .as_ref()
                        .and_then(|c| c.get(event.as_str()))
                        .and_then(|l| l.as_array())
                        .is_some_and(|l| {
                            l.iter().any(|x| {
                                x.get("command").and_then(|c| c.as_str()) == Some(&command)
                                    && x.get("matcher").and_then(|m| m.as_str())
                                        == matcher.as_deref()
                            })
                        });
                    let mut desc = format!("{label}: {command}");
                    if command.contains("CLAUDE_PROJECT_DIR") {
                        desc.push_str(
                            " (aviso: $CLAUDE_PROJECT_DIR não existe no Zerith; o hook roda na pasta do projeto, troque por caminho relativo)",
                        );
                    }
                    let action = if exists {
                        desc.push_str(" (já existe)");
                        Action::Skip
                    } else if !seen.insert((event.clone(), command.clone(), matcher.clone())) {
                        Action::Skip
                    } else {
                        Action::Import
                    };
                    items.push(item(desc, action).with(Payload::Hook {
                        event: event.clone(),
                        spec,
                    }));
                }
            }
        }
    }
    items
}

/// Scripts primeiro (o comando aponta para eles), depois os hooks no
/// `settings.toml` do usuário.
pub fn apply_hooks(items: &[Item], paths: &Paths, r: &mut Report) {
    let scripts: Vec<Item> = items
        .iter()
        .filter(|i| i.kind == Kind::Hook && matches!(i.payload, Payload::File { .. }))
        .cloned()
        .collect();
    apply_files(&scripts, Kind::Hook, r);
    let hooks: Vec<&Item> = items
        .iter()
        .filter(|i| i.kind == Kind::Hook && !matches!(i.payload, Payload::File { .. }))
        .collect();
    let todo: Vec<&&Item> = hooks
        .iter()
        .filter(|i| i.action == Action::Import)
        .collect();
    for i in hooks.iter().filter(|i| i.action != Action::Import) {
        r.tally(i.kind, i.action);
    }
    if todo.is_empty() {
        return;
    }
    // Pelo TOML, para não repetir aqui a lista de campos de `Hooks`.
    let done = Settings::save_user(paths, |s| {
        let Ok(toml::Value::Table(mut t)) = toml::Value::try_from(&s.hooks) else {
            return;
        };
        for item in &todo {
            let Payload::Hook { event, spec } = &item.payload else {
                continue;
            };
            if let (Some(toml::Value::Array(list)), Ok(v)) =
                (t.get_mut(event.as_str()), toml::Value::try_from(spec))
            {
                list.push(v);
            }
        }
        if let Ok(h) = toml::Value::Table(t).try_into() {
            s.hooks = h;
        }
    });
    for item in todo {
        match &done {
            Ok(()) => r.tally(item.kind, Action::Import),
            Err(e) => r.fail(item, e),
        }
    }
}

// --------------------------------------------------------------- memória

/// Pasta de trabalho de um projeto do Claude Code, lida das sessões dele
/// (`~/.claude/projects/<pasta>/*.jsonl`, campo `cwd`).
fn project_cwd(project_dir: &Path) -> Option<String> {
    for f in md_or_jsonl(project_dir, "jsonl") {
        let text = std::fs::read_to_string(&f).ok()?;
        for line in text.lines().take(50) {
            if let Some(cwd) = serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|v| v.get("cwd")?.as_str().map(str::to_string))
            {
                return Some(cwd);
            }
        }
    }
    None
}

fn md_or_jsonl(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == ext))
        .collect();
    v.sort();
    v
}

/// `.md` sob `dir`, recursivo, sem links simbólicos.
fn md_tree(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(ty) = e.file_type() else { continue };
        if ty.is_dir() && depth < 4 {
            md_tree(&e.path(), depth + 1, out);
        } else if ty.is_file() && e.path().extension().is_some_and(|x| x == "md") {
            out.push(e.path());
        }
    }
}

/// O texto do fato e o tipo, do frontmatter `type:` do Claude Code
/// (`user`, `feedback`, `project`, `reference`).
fn memory_fact(text: &str) -> (String, FactKind) {
    let text = text.trim_start_matches('\u{feff}');
    let (header, body) = match text.strip_prefix("---").and_then(|r| {
        let end = r.find("\n---")?;
        Some((&r[..end], r[end + 4..].trim_start_matches(['\r', '\n'])))
    }) {
        Some(x) => x,
        None => ("", text),
    };
    let ty = header
        .lines()
        .find_map(|l| l.strip_prefix("type:"))
        .map(|t| t.trim().trim_matches(['"', '\'']))
        .unwrap_or("");
    let kind = match ty {
        "user" => FactKind::Preference,
        "feedback" => FactKind::Instruction,
        "project" => FactKind::Project,
        _ => FactKind::Fact,
    };
    (body.trim().to_string(), kind)
}

/// Um item por arquivo de memória. `MEMORY.md` (o índice) fica de fora.
/// Texto que `mentions_secret` recusaria é pulado com o motivo, nunca com o
/// conteúdo.
pub(crate) fn plan_memory(files: Vec<(PathBuf, Scope)>, paths: &Paths) -> Vec<Item> {
    let conn = open_ro(paths);
    let mut items = Vec::new();
    for (file, scope) in files {
        let name = file
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if name.eq_ignore_ascii_case("MEMORY.md") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&file) else {
            items.push(Item::new(
                Kind::Memory,
                &file,
                format!("{name}: ilegível"),
                Action::Error,
            ));
            continue;
        };
        let (text, kind) = memory_fact(&raw);
        let target = scope.write_for(kind).to_string();
        let item = |d: String, a: Action| Item::new(Kind::Memory, &file, d, a);
        if text.is_empty() {
            items.push(item(format!("{name}: vazio"), Action::Skip));
            continue;
        }
        if zerith_security::mentions_secret(&text) {
            items.push(item(
                format!("{name}: não importado, parece conter senha ou chave (guarde no cofre do sistema)"),
                Action::Skip,
            ));
            continue;
        }
        let exists = conn.as_ref().is_some_and(|c| {
            c.query_row(
                "SELECT 1 FROM memory_facts WHERE scope = ?1 AND text = ?2 AND deleted = 0",
                rusqlite::params![target, text],
                |_| Ok(()),
            )
            .is_ok()
        });
        let (action, why) = if exists {
            (Action::Skip, ": já importado")
        } else {
            (Action::Import, "")
        };
        items.push(
            item(
                format!("{name} → {target} ({}){why}", kind.as_str()),
                action,
            )
            .with(Payload::Memory { scope, kind, text }),
        );
    }
    items
}

/// `~/.claude/projects/*/memory/**/*.md`. Com a pasta do projeto inferida
/// das sessões, o escopo é o da conversa naquela pasta (`write_for` manda
/// fato de projeto para o projeto e preferência/instrução para o usuário,
/// como no resto do Zerith); sem ela, o do usuário.
pub fn claude_memory_files(home: &Path) -> Vec<(PathBuf, Scope)> {
    let mut out = Vec::new();
    for d in std::fs::read_dir(home.join("projects"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let mem = d.path().join("memory");
        if !mem.is_dir() {
            continue;
        }
        let scope = project_cwd(&d.path())
            .map(|c| Scope::workspace(Path::new(&c)))
            .unwrap_or_else(zerith_memory::default_scope);
        let mut files = Vec::new();
        md_tree(&mem, 0, &mut files);
        files.sort();
        out.extend(files.into_iter().map(|f| (f, scope.clone())));
    }
    out
}

/// Grava os fatos em `memory_facts` (a deduplicação do backend evita repetir).
pub fn apply_memory(items: &[Item], paths: &Paths, r: &mut Report) {
    let mine: Vec<&Item> = items.iter().filter(|i| i.kind == Kind::Memory).collect();
    if mine.iter().all(|i| i.action != Action::Import) {
        for i in mine {
            r.tally(i.kind, i.action);
        }
        return;
    }
    let mem = match paths
        .ensure()
        .map_err(|e| e.to_string())
        .and_then(|_| SqliteMemory::open(paths.db()).map_err(|e| e.to_string()))
    {
        Ok(m) => m,
        Err(e) => {
            for i in mine {
                r.fail(i, &e);
            }
            return;
        }
    };
    for item in mine {
        let Payload::Memory { scope, kind, text } = &item.payload else {
            r.tally(item.kind, item.action);
            continue;
        };
        if item.action != Action::Import {
            r.tally(item.kind, item.action);
            continue;
        }
        let source = format!("import:{}", item.source_path.display());
        match mem.remember(scope, *kind, text, Confidence::Confirmed, Some(&source)) {
            Ok(_) => r.tally(item.kind, Action::Import),
            // O motivo, nunca o texto.
            Err(e) => r.fail(item, e),
        }
    }
}

// --------------------------------------------------------------- sessões

/// Uma sessão já convertida para mensagens do Zerith.
#[derive(Debug, Clone, Default)]
pub struct ParsedSession {
    pub id: String,
    pub title: String,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// Mensagem e o instante dela (ms; 0 se a origem não disse).
    pub messages: Vec<(NewMessage, i64)>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    /// `continued-in`: a sessão foi substituída por outra que traz o
    /// histórico dela; importar esta duplicaria a conversa.
    pub continued_in: Option<String>,
}

const TITLE_MAX: usize = 120;

/// `2026-01-02T03:04:05.678Z` / `+01:00` em ms desde a época.
pub(crate) fn parse_ts(s: &str) -> Option<i64> {
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, se) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let mut rest = s.get(19..)?;
    let mut ms = 0;
    if let Some(r) = rest.strip_prefix('.') {
        let digits = r.chars().take_while(char::is_ascii_digit).count();
        let frac = format!("{:0<3}", &r[..digits.min(3)]);
        ms = frac.parse().unwrap_or(0);
        rest = &r[digits..];
    }
    let offset_min = match rest {
        "" | "Z" | "z" => 0,
        o => {
            let sign = if o.starts_with('-') { -1 } else { 1 };
            let hh: i64 = o.get(1..3)?.parse().ok()?;
            let mm: i64 = o.get(4..6).and_then(|x| x.parse().ok()).unwrap_or(0);
            sign * (hh * 60 + mm)
        }
    };
    // Dias desde 1970-01-01 (algoritmo civil de Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + h * 3600 + mi * 60 + se - offset_min * 60;
    Some(secs * 1000 + ms)
}

/// Mensagens de controle do Claude Code que abrem o texto do usuário
/// (comandos `/x`, saída de comando local, lembretes). Não servem de título.
const CONTROL_TAGS: [&str; 10] = [
    "command-message",
    "command-name",
    "command-args",
    "local-command-caveat",
    "local-command-stderr",
    "local-command-stdout",
    "task-notification",
    "system-reminder",
    "ide_opened_file",
    "ide_selection",
];

/// Primeira linha não vazia depois de tirar os blocos de controle do
/// começo, cortada em 120 caracteres. `None` se só havia controle.
pub(crate) fn title_from_user_text(text: &str) -> Option<String> {
    let mut rest = text.trim_start();
    'outer: loop {
        for tag in CONTROL_TAGS {
            let open = format!("<{tag}>");
            if let Some(after) = rest.strip_prefix(&open) {
                let close = format!("</{tag}>");
                let end = after.find(&close)?;
                rest = after[end + close.len()..].trim_start();
                continue 'outer;
            }
        }
        break;
    }
    let line = rest.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(line.chars().take(TITLE_MAX).collect())
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// O texto de um `tool_result` (string ou lista de blocos).
fn tool_result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .map(|b| match str_of(b, "type") {
                Some("text") => str_of(b, "text").unwrap_or("").to_string(),
                Some("image") => "[imagem omitida]".to_string(),
                _ => b.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn join_text(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|p| !p.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Acrescenta texto, raciocínio e chamadas à última mensagem do assistente.
/// O Claude Code grava um bloco por linha (texto, depois cada `tool_use`) e o
/// Codex um item por linha; juntar é o que mantém cada chamada seguida do seu
/// resultado na reprodução do histórico.
pub(crate) fn push_assistant(
    msgs: &mut Vec<(NewMessage, i64)>,
    merge: bool,
    ts: i64,
    text: Vec<String>,
    reasoning: Vec<String>,
    calls: Vec<Value>,
    tokens: i64,
) {
    if text.iter().all(|t| t.trim().is_empty()) && reasoning.is_empty() && calls.is_empty() {
        return;
    }
    let last = msgs
        .last_mut()
        .filter(|(m, _)| merge && m.role == Role::Assistant);
    let (m, _) = match last {
        Some(l) => l,
        None => {
            msgs.push((NewMessage::new(Role::Assistant, ""), ts));
            msgs.last_mut().expect("acabou de entrar")
        }
    };
    let mut content = vec![std::mem::take(&mut m.content)];
    content.extend(text);
    m.content = join_text(&content);
    if !reasoning.is_empty() {
        let mut r: Vec<String> = m.reasoning.take().into_iter().collect();
        r.extend(reasoning);
        m.reasoning = Some(join_text(&r)).filter(|s| !s.is_empty());
    }
    if !calls.is_empty() {
        let mut all = match m.tool_calls.take() {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        };
        all.extend(calls);
        m.tool_calls = Some(Value::Array(all));
    }
    if tokens > 0 {
        m.token_count = Some(m.token_count.unwrap_or(0) + tokens);
    }
}

/// Uma mensagem `Role::Tool` pareada com a chamada `id`.
pub(crate) fn tool_message(
    id: &str,
    name: Option<&String>,
    text: String,
    is_error: bool,
) -> NewMessage {
    NewMessage {
        tool_name: name.cloned(),
        tool_calls: Some(json!({ "tool_call_id": id })),
        raw: is_error.then(|| json!({ "is_error": true })),
        ..NewMessage::new(Role::Tool, text)
    }
}

/// Converte um transcript `.jsonl` do Claude Code.
///
/// Só linhas `user`/`assistant` (fora `isMeta` e `isSidechain`), mais
/// `custom-title`, `ai-title` e `continued-in`. Blocos: `text` → texto,
/// `thinking` → raciocínio, `tool_use` → `tool_calls` (id, nome, input),
/// `tool_result` → mensagem `Tool` pareada (`is_error` vai no `raw`),
/// `image` → marcador `[imagem omitida]`. Tokens somados por `message.id`
/// (o Claude Code repete o `usage` em cada linha da mesma resposta).
pub fn parse_claude_session(text: &str) -> Option<ParsedSession> {
    let mut p = ParsedSession::default();
    let (mut custom, mut ai, mut first_user) = (None, None, None);
    let mut tool_names: HashMap<String, String> = HashMap::new();
    let mut usage_seen: HashSet<String> = HashSet::new();
    let mut merge = false;
    let mut saw_line = false;
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if p.id.is_empty() {
            if let Some(id) = str_of(&v, "sessionId") {
                p.id = id.to_string();
            }
        }
        let ty = str_of(&v, "type").unwrap_or("");
        match ty {
            "custom-title" => custom = str_of(&v, "customTitle").map(str::to_string),
            "ai-title" => ai = str_of(&v, "aiTitle").map(str::to_string),
            "continued-in" => {
                p.continued_in = str_of(&v, "continuedInSessionId")
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
            }
            _ => {}
        }
        if !matches!(ty, "user" | "assistant")
            || v.get("isMeta").and_then(Value::as_bool) == Some(true)
            || v.get("isSidechain").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        saw_line = true;
        if p.cwd.is_none() {
            p.cwd = str_of(&v, "cwd").map(str::to_string);
        }
        let ts = str_of(&v, "timestamp").and_then(parse_ts).unwrap_or(0);
        if ts > 0 {
            if p.created_at == 0 {
                p.created_at = ts;
            }
            p.updated_at = p.updated_at.max(ts);
        }
        let Some(msg) = v.get("message") else {
            continue;
        };
        let content = msg.get("content");
        if ty == "assistant" {
            if p.model.is_none() {
                p.model = str_of(msg, "model")
                    .filter(|m| !m.starts_with('<'))
                    .map(str::to_string);
            }
            let mut tokens = 0;
            let mid = str_of(msg, "id").unwrap_or("").to_string();
            if let Some(u) = msg.get("usage").filter(|_| usage_seen.insert(mid)) {
                let n = |k: &str| u.get(k).and_then(Value::as_i64).unwrap_or(0);
                p.input_tokens += n("input_tokens");
                p.cache_read_tokens += n("cache_read_input_tokens");
                p.cache_write_tokens += n("cache_creation_input_tokens");
                p.output_tokens += n("output_tokens");
                tokens = n("output_tokens");
            }
            let (mut text, mut reasoning, mut calls) = (Vec::new(), Vec::new(), Vec::new());
            match content {
                Some(Value::String(s)) => text.push(s.clone()),
                Some(Value::Array(blocks)) => {
                    for b in blocks {
                        match str_of(b, "type") {
                            Some("text") => text.push(str_of(b, "text").unwrap_or("").into()),
                            Some("thinking") => {
                                let t = str_of(b, "thinking").unwrap_or("");
                                if !t.trim().is_empty() {
                                    reasoning.push(t.to_string());
                                }
                            }
                            Some("tool_use") => {
                                let id = str_of(b, "id").unwrap_or("").to_string();
                                let name = str_of(b, "name").unwrap_or("unknown_tool").to_string();
                                tool_names.insert(id.clone(), name.clone());
                                let input = b.get("input").cloned().unwrap_or(json!({}));
                                calls.push(json!({
                                    "id": id,
                                    "name": name,
                                    "arguments": input.to_string(),
                                }));
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            push_assistant(&mut p.messages, merge, ts, text, reasoning, calls, tokens);
            merge = true;
            continue;
        }
        // user: resultados de ferramenta primeiro (respondem ao assistente
        // anterior), depois o texto que a pessoa escreveu.
        let mut texts = Vec::new();
        match content {
            Some(Value::String(s)) => texts.push(s.clone()),
            Some(Value::Array(blocks)) => {
                for b in blocks {
                    match str_of(b, "type") {
                        Some("text") => texts.push(str_of(b, "text").unwrap_or("").into()),
                        Some("image") => texts.push("[imagem omitida]".into()),
                        Some("tool_result") => {
                            let id = str_of(b, "tool_use_id").unwrap_or("");
                            let err = b.get("is_error").and_then(Value::as_bool) == Some(true);
                            let out = tool_result_text(b.get("content"));
                            p.messages
                                .push((tool_message(id, tool_names.get(id), out, err), ts));
                            merge = false;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        let text = join_text(&texts);
        if !text.is_empty() {
            if first_user.is_none() {
                first_user = title_from_user_text(&text);
            }
            p.messages.push((NewMessage::new(Role::User, text), ts));
            merge = false;
        }
    }
    if !saw_line && p.continued_in.is_none() {
        return None;
    }
    p.title = custom
        .or(ai)
        .or(first_user)
        .map(|t| t.chars().take(TITLE_MAX).collect())
        .unwrap_or_else(|| "Sessão importada".to_string());
    if p.id.is_empty() {
        return None;
    }
    Some(p)
}

/// O arquivo parece um transcript do Claude Code: alguma das primeiras
/// linhas tem `sessionId` e `type` ou `uuid`.
pub fn looks_like_claude(text: &str) -> bool {
    text.lines().take(20).any(|l| {
        serde_json::from_str::<Value>(l.trim()).is_ok_and(|v| {
            v.get("sessionId").is_some() && (v.get("type").is_some() || v.get("uuid").is_some())
        })
    })
}

/// `~/.claude/projects/<pasta>/*.jsonl` (sem descer em `subagents/`).
pub fn claude_session_files(home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(dirs) = std::fs::read_dir(home.join("projects")) else {
        return out;
    };
    for d in dirs.flatten() {
        let Ok(files) = std::fs::read_dir(d.path()) else {
            continue;
        };
        for f in files.flatten() {
            let p = f.path();
            if p.extension().is_some_and(|e| e == "jsonl") && p.is_file() {
                out.push(p);
            }
        }
    }
    out
}

fn mtime_ms(p: &Path) -> i64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

const RECENT_DAYS: i64 = 30;
const RECENT_MAX: usize = 50;

/// Mais recentes primeiro; com o filtro padrão, só as modificadas nos
/// últimos 30 dias e no máximo 50.
pub(crate) fn select_recent(files: Vec<PathBuf>, opt: &Options) -> Vec<PathBuf> {
    let mut v: Vec<(i64, PathBuf)> = files.into_iter().map(|p| (mtime_ms(&p), p)).collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.0));
    if !opt.all_sessions {
        let cutoff = opt.now_ms - RECENT_DAYS * 86_400_000;
        v.retain(|(t, _)| *t >= cutoff);
        v.truncate(RECENT_MAX);
    }
    v.into_iter().map(|(_, p)| p).collect()
}

/// O banco do Zerith aberto só para leitura (o plano não escreve nada, nem
/// migração). `None` se ainda não existe.
pub(crate) fn open_ro(paths: &Paths) -> Option<Connection> {
    let db = paths.db();
    if !db.is_file() {
        return None;
    }
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
}

impl Origin {
    fn source(self) -> SessionSource {
        match self {
            Origin::ClaudeCode => SessionSource::ClaudeCode,
            Origin::Codex => SessionSource::Codex,
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Origin::ClaudeCode => "claude",
            Origin::Codex => "codex",
        }
    }

    fn parse(self, path: &Path) -> Result<Option<ParsedSession>, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        Ok(match self {
            Origin::ClaudeCode => {
                if !looks_like_claude(&text) {
                    return Ok(None);
                }
                parse_claude_session(&text)
            }
            Origin::Codex => crate::codex::parse_codex_session(&text, path),
        })
    }
}

/// Id local de uma sessão já importada e o cursor (maior `import_seq`
/// gravado; -1 se nenhuma mensagem).
fn existing(conn: &Connection, origin: Origin, source_id: &str) -> Option<(String, i64)> {
    let id: String = conn
        .query_row(
            "SELECT id FROM sessions WHERE source = ?1 AND source_id = ?2 AND source_profile IS NULL",
            rusqlite::params![origin.source().as_str(), source_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()?;
    let cur = cursor(conn, &id);
    Some((id, cur))
}

fn cursor(conn: &Connection, local: &str) -> i64 {
    conn.query_row(
        "SELECT COALESCE(MAX(CAST(json_extract(raw, '$.import_seq') AS INTEGER)), -1) FROM messages WHERE session_id = ?1",
        [local],
        |r| r.get(0),
    )
    .unwrap_or(-1)
}

/// Um item por arquivo de sessão: importar (nova), acrescentar (cresceu) ou
/// pular (em dia, vazia, continuada em outra).
pub(crate) fn plan_sessions(
    origin: Origin,
    files: Vec<PathBuf>,
    paths: &Paths,
    opt: &Options,
) -> Vec<Item> {
    let conn = open_ro(paths);
    let payload = Payload::Session {
        origin,
        archived: !opt.visible,
    };
    let mut items = Vec::new();
    for path in select_recent(files, opt) {
        let item = |d: String, a: Action| Item::new(Kind::Session, &path, d, a);
        let p = match origin.parse(&path) {
            Ok(Some(p)) => p,
            Ok(None) => continue,
            Err(e) => {
                items.push(item(format!("ilegível: {e}"), Action::Error));
                continue;
            }
        };
        if let Some(next) = &p.continued_in {
            items.push(item(
                format!("{}: continuada em {next}", p.title),
                Action::Skip,
            ));
            continue;
        }
        let total = p.messages.len() as i64;
        let cur = conn
            .as_ref()
            .and_then(|c| existing(c, origin, &p.id))
            .map(|(_, c)| c);
        let tokens = format!(
            "{} tokens entrada, {} saída",
            p.input_tokens + p.cache_read_tokens + p.cache_write_tokens,
            p.output_tokens
        );
        let (desc, action) = match cur {
            None if total == 0 => (format!("{}: sem mensagens", p.title), Action::Skip),
            None => (
                format!("{}: {total} mensagens, {tokens}", p.title),
                Action::Import,
            ),
            Some(c) if c + 1 < total => (
                format!("{}: +{} mensagens novas", p.title, total - c - 1),
                Action::Append,
            ),
            Some(_) => (format!("{}: já importada", p.title), Action::Skip),
        };
        items.push(item(desc, action).with(payload.clone()));
    }
    items
}

/// Grava as sessões do plano. Idempotente: a sessão é achada por
/// `(origem, id de origem)` e só entram mensagens com `import_seq` acima do
/// que já foi gravado.
// ponytail: o cursor é o índice da mensagem convertida. Se a origem crescer
// com blocos que se juntam à última mensagem do assistente já gravada (uma
// resposta interrompida no meio), esses blocos não entram; reimportar do
// zero (apagar a sessão) resolve.
pub fn apply_sessions(items: &[Item], paths: &Paths, r: &mut Report) {
    let mine: Vec<&Item> = items.iter().filter(|i| i.kind == Kind::Session).collect();
    if mine.is_empty() {
        return;
    }
    let store = match paths
        .ensure()
        .map_err(|e| e.to_string())
        .and_then(|_| Store::open(paths.db()).map_err(|e| e.to_string()))
    {
        Ok(s) => s,
        Err(e) => {
            for i in mine {
                r.fail(i, &e);
            }
            return;
        }
    };
    for item in mine {
        let Payload::Session { origin, archived } = item.payload else {
            r.tally(item.kind, item.action);
            continue;
        };
        if !matches!(item.action, Action::Import | Action::Append) {
            r.tally(item.kind, item.action);
            continue;
        }
        match import_session(&store, origin, &item.source_path, archived) {
            Ok(true) => r.tally(item.kind, item.action),
            Ok(false) => r.tally(item.kind, Action::Skip),
            Err(e) => r.fail(item, e),
        }
    }
}

/// `Ok(true)`: criou a sessão ou acrescentou mensagens.
fn import_session(
    store: &Store,
    origin: Origin,
    path: &Path,
    archived: bool,
) -> Result<bool, String> {
    let Some(p) = origin.parse(path)? else {
        return Ok(false);
    };
    let session = Session {
        id: format!("{}-{}", origin.prefix(), p.id),
        title: p.title.clone(),
        source: origin.source(),
        source_id: Some(p.id.clone()),
        source_profile: None,
        model: p.model.clone(),
        provider: None,
        created_at: p.created_at,
        updated_at: p.updated_at,
        archived,
    };
    let err = |e: zerith_sessions::store::StoreError| e.to_string();
    let (local, created) = store.upsert_imported(&session).map_err(err)?;
    if created {
        if let Some(cwd) = &p.cwd {
            store.set_workspace(&local, cwd).map_err(err)?;
        }
    }
    let cur = cursor(store.conn(), &local);
    let mut n = 0;
    for (seq, (m, ts)) in p.messages.iter().enumerate() {
        if seq as i64 <= cur {
            continue;
        }
        let mut m = m.clone();
        let mut raw = match m.raw.take() {
            Some(Value::Object(o)) => o,
            _ => serde_json::Map::new(),
        };
        raw.insert("import_seq".into(), json!(seq));
        raw.insert("import_source".into(), json!(origin.source().as_str()));
        m.raw = Some(Value::Object(raw));
        let id = store.append(&local, &m).map_err(err)?;
        if *ts > 0 {
            let _ = store.conn().execute(
                "UPDATE messages SET created_at = ?1 WHERE id = ?2",
                rusqlite::params![ts, id],
            );
        }
        n += 1;
    }
    // `append` marca a sessão como mexida agora; ela é de quando foi na origem.
    if p.updated_at > 0 {
        let _ = store.conn().execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            rusqlite::params![p.updated_at, local],
        );
    }
    Ok(created || n > 0)
}

// ------------------------------------------------------------------ testes

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn scratch(name: &str) -> PathBuf {
        let t = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-scratch")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(&t).unwrap();
        t
    }

    pub(crate) fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    pub(crate) const CC_SESSION: &str = r#"{"type":"queue-operation","sessionId":"s1","timestamp":"2026-11-20T10:00:00.000Z"}
{"type":"user","sessionId":"s1","uuid":"u0","isMeta":true,"timestamp":"2026-11-20T10:00:00.000Z","cwd":"/w/proj","message":{"role":"user","content":"<local-command-caveat>x</local-command-caveat>"}}
{"type":"user","sessionId":"s1","uuid":"u1","timestamp":"2026-11-20T10:00:01.000Z","cwd":"/w/proj","message":{"role":"user","content":"<command-name>/init</command-name>\n<command-args></command-args>"}}
{"type":"user","sessionId":"s1","uuid":"u2","timestamp":"2026-11-20T10:00:02.000Z","cwd":"/w/proj","message":{"role":"user","content":[{"type":"text","text":"liste os arquivos"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}]}}
{"type":"assistant","sessionId":"s1","uuid":"a1","timestamp":"2026-11-20T10:00:03.000Z","message":{"id":"m1","model":"claude-x","role":"assistant","content":[{"type":"thinking","thinking":"vou usar ls","signature":"sig"}],"usage":{"input_tokens":10,"cache_read_input_tokens":100,"cache_creation_input_tokens":5,"output_tokens":7}}}
{"type":"assistant","sessionId":"s1","uuid":"a2","timestamp":"2026-11-20T10:00:03.500Z","message":{"id":"m1","model":"claude-x","role":"assistant","content":[{"type":"text","text":"Vou listar."}],"usage":{"input_tokens":10,"cache_read_input_tokens":100,"cache_creation_input_tokens":5,"output_tokens":7}}}
{"type":"assistant","sessionId":"s1","uuid":"a3","timestamp":"2026-11-20T10:00:04.000Z","message":{"id":"m1","model":"claude-x","role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]}}
{"type":"assistant","sessionId":"s1","uuid":"a4","timestamp":"2026-11-20T10:00:04.100Z","message":{"id":"m1","model":"claude-x","role":"assistant","content":[{"type":"tool_use","id":"toolu_2","name":"Read","input":{"file_path":"x"}}]}}
{"type":"user","sessionId":"s1","uuid":"u3","timestamp":"2026-11-20T10:00:05.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":[{"type":"text","text":"a.txt"}]},{"type":"tool_result","tool_use_id":"toolu_2","is_error":true,"content":"não existe"}]}}
{"type":"assistant","sessionId":"s1","uuid":"a5","isSidechain":true,"timestamp":"2026-11-20T10:00:05.500Z","message":{"id":"m9","role":"assistant","content":[{"type":"text","text":"subagente"}]}}
{"type":"assistant","sessionId":"s1","uuid":"a6","timestamp":"2026-11-20T10:00:06.000Z","message":{"id":"m2","model":"claude-x","role":"assistant","content":[{"type":"text","text":"Há a.txt."}],"usage":{"input_tokens":3,"output_tokens":2}}}
{"type":"ai-title","sessionId":"s1","aiTitle":"Listar arquivos"}
"#;

    #[test]
    fn claude_blocks_map_and_calls_pair_with_results() {
        let p = parse_claude_session(CC_SESSION).unwrap();
        assert_eq!(p.id, "s1");
        assert_eq!(p.title, "Listar arquivos");
        assert_eq!(p.cwd.as_deref(), Some("/w/proj"));
        assert_eq!(p.model.as_deref(), Some("claude-x"));
        let roles: Vec<Role> = p.messages.iter().map(|(m, _)| m.role).collect();
        use Role::*;
        assert_eq!(roles, [User, User, Assistant, Tool, Tool, Assistant]);
        assert_eq!(
            p.messages[1].0.content,
            "liste os arquivos\n\n[imagem omitida]"
        );
        let a = &p.messages[2].0;
        assert_eq!(a.content, "Vou listar.");
        assert_eq!(a.reasoning.as_deref(), Some("vou usar ls"));
        let calls = a.tool_calls.as_ref().unwrap().as_array().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["id"], "toolu_1");
        assert_eq!(calls[0]["name"], "Bash");
        assert_eq!(calls[0]["arguments"], r#"{"command":"ls"}"#);
        let t1 = &p.messages[3].0;
        assert_eq!(t1.content, "a.txt");
        assert_eq!(t1.tool_name.as_deref(), Some("Bash"));
        assert_eq!(t1.tool_calls.as_ref().unwrap()["tool_call_id"], "toolu_1");
        assert!(t1.raw.is_none());
        let t2 = &p.messages[4].0;
        assert_eq!(t2.raw.as_ref().unwrap()["is_error"], true);
        // Uso contado uma vez por message.id.
        assert_eq!(p.input_tokens, 13);
        assert_eq!(p.cache_read_tokens, 100);
        assert_eq!(p.output_tokens, 9);
        assert_eq!(p.created_at, parse_ts("2026-11-20T10:00:01Z").unwrap());
    }

    #[test]
    fn titles_prefer_custom_then_ai_then_first_real_message() {
        let custom = format!(
            "{CC_SESSION}{}\n",
            r#"{"type":"custom-title","sessionId":"s1","customTitle":"Meu título"}"#
        );
        assert_eq!(parse_claude_session(&custom).unwrap().title, "Meu título");
        let no_ai: String = CC_SESSION
            .lines()
            .filter(|l| !l.contains("ai-title"))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(
            parse_claude_session(&no_ai).unwrap().title,
            "liste os arquivos"
        );
        assert_eq!(
            title_from_user_text("<command-name>/x</command-name>"),
            None
        );
        let long = "a".repeat(300);
        assert_eq!(title_from_user_text(&long).unwrap().chars().count(), 120);
        let cont = format!(
            "{CC_SESSION}{}\n",
            r#"{"type":"continued-in","sessionId":"s1","continuedInSessionId":"s2"}"#
        );
        assert_eq!(
            parse_claude_session(&cont).unwrap().continued_in.as_deref(),
            Some("s2")
        );
    }

    #[test]
    fn instructions_go_to_a_marked_section_and_rewrite_terms_outside_paths() {
        assert_eq!(
            rewrite_terms(
                "Use CLAUDE.md no Claude Code; veja ~/.claude/CLAUDE.md e https://x.dev/Codex"
            ),
            "Use AGENTS.md no Zerith; veja ~/.claude/CLAUDE.md e https://x.dev/Codex"
        );
        assert_eq!(rewrite_terms("Codexy e Codex."), "Codexy e Zerith.");
        let t = scratch("cc-instr");
        let paths = Paths::with_root(t.join("zerith"));
        write(&paths.instructions(), "# Minhas regras\n\nnão mexa\n");
        write(
            &t.join("CLAUDE.md"),
            "Sempre rode os testes do Claude Code.\n",
        );
        write(&t.join("vazio.md"), "  \n");
        assert_eq!(
            plan_instructions(&t.join("vazio.md"), "x", &paths)[0].action,
            Action::Skip
        );
        assert!(plan_instructions(&t.join("nao-existe.md"), "x", &paths).is_empty());
        let p = plan_instructions(&t.join("CLAUDE.md"), CLAUDE_MARKER, &paths);
        assert_eq!(p[0].action, Action::Import);
        apply(&p, &paths);
        let doc = std::fs::read_to_string(paths.instructions()).unwrap();
        assert!(doc.starts_with("# Minhas regras\n\nnão mexa\n"));
        assert!(doc.contains("Sempre rode os testes do Zerith."));
        // De novo: nada; a origem mudou: troca só a seção.
        let p = plan_instructions(&t.join("CLAUDE.md"), CLAUDE_MARKER, &paths);
        assert_eq!(p[0].action, Action::Skip);
        write(&t.join("CLAUDE.md"), "Outra regra.\n");
        apply(
            &plan_instructions(&t.join("CLAUDE.md"), CLAUDE_MARKER, &paths),
            &paths,
        );
        let doc = std::fs::read_to_string(paths.instructions()).unwrap();
        assert!(doc.contains("Outra regra.") && !doc.contains("Sempre rode"));
        assert_eq!(doc.matches("zerith-import:claude-code:begin").count(), 1);
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn mcp_keeps_env_references_drops_secrets_and_never_overwrites() {
        let t = scratch("cc-mcp");
        let home = t.join("claude");
        let proj = t.join("proj");
        write(
            &t.join("claude.json"),
            &serde_json::json!({
                "mcpServers": {
                    "gh": {"command": "npx", "args": ["-y", "gh-mcp"],
                           "env": {"GITHUB_TOKEN": "${GITHUB_TOKEN}", "API_KEY": "sk-literal-123", "LOG": "debug"}},
                    "off": {"command": "x", "disabled": true},
                    "web": {"type": "http", "url": "https://mcp.example.test/mcp",
                            "headers": {"Authorization": "Bearer ${WEB_TOKEN}", "X-Api-Key": "abc"}},
                    "old": {"type": "sse", "url": "https://sse.example.test"}
                },
                "projects": {proj.to_string_lossy().replace('\\', "/"): {"mcpServers": {"local": {"command": "node", "args": ["s.js"]}}}}
            })
            .to_string(),
        );
        write(
            &proj.join(".mcp.json"),
            r#"{"mcpServers":{"gh":{"command":"other"}}}"#,
        );
        write(
            &t.join("desktop.json"),
            r#"{"mcpServers":{"fs":{"command":"npx","args":["fs"]}}}"#,
        );
        let src = ClaudeSource {
            home,
            claude_json: t.join("claude.json"),
            desktop_config: Some(t.join("desktop.json")),
            project: Some(proj),
        };
        let paths = Paths::with_root(t.join("zerith"));
        add_server(
            &paths,
            ServerConfig {
                name: "local".into(),
                command: Some("python".into()),
                args: vec![],
                url: None,
                timeout_ms: None,
                auth: None,
                env: Default::default(),
                origin: zerith_mcp::Origin::User,
            },
        )
        .unwrap();
        let items = plan_mcp(claude_mcp(&src), &paths);
        let act = |n: &str| {
            items
                .iter()
                .find(|i| i.description.starts_with(&format!("{n} ")))
                .unwrap()
                .action
        };
        assert_eq!(act("gh"), Action::Import);
        assert_eq!(act("off"), Action::Skip);
        assert_eq!(act("old"), Action::Skip);
        assert_eq!(act("local"), Action::Conflict);
        assert_eq!(act("fs"), Action::Import);
        assert_eq!(
            items
                .iter()
                .filter(|i| i.action == Action::Conflict)
                .count(),
            2,
            "gh repetido"
        );
        let gh = items
            .iter()
            .find(|i| i.description.starts_with("gh "))
            .unwrap();
        assert!(gh.description.contains("segredos retirados: API_KEY"));
        let r = apply(&items, &paths);
        assert_eq!(r.counts[&Kind::Mcp].imported, 3, "{:?}", r.errors);
        let l = zerith_mcp::load_servers(&paths, None);
        let gh = &l.extras["gh"];
        assert_eq!(gh.env["GITHUB_TOKEN"], "${GITHUB_TOKEN}");
        assert_eq!(gh.env["LOG"], "debug");
        assert!(!gh.env.contains_key("API_KEY"));
        assert_eq!(
            l.extras["web"].headers["Authorization"],
            "Bearer ${WEB_TOKEN}"
        );
        assert!(!l.extras["web"].headers.contains_key("X-Api-Key"));
        assert!(
            l.disabled.iter().any(|s| s.name == "fs"),
            "Claude Desktop entra desligado"
        );
        let local = l.servers.iter().find(|s| s.name == "local").unwrap();
        assert_eq!(local.command.as_deref(), Some("python"), "não sobrescreve");
        let toml = std::fs::read_to_string(t.join("zerith/mcp.toml")).unwrap();
        assert!(!toml.contains("sk-literal") && !toml.contains("\"abc\""));
        let _ = std::fs::remove_dir_all(&t);
    }
    #[test]
    fn skills_commands_and_agents_import_only_what_is_missing() {
        let t = scratch("cc-skills");
        let home = t.join("claude");
        write(
            &home.join("skills/revisar/SKILL.md"),
            "---\nname: revisar\ndescription: Revisa diffs\n---\nOlhe o diff no Claude Code.\n",
        );
        write(&home.join("skills/revisar/ref.md"), "ref");
        write(
            &home.join("skills/.oculta/SKILL.md"),
            "---\nname: x\ndescription: y\n---\n",
        );
        write(
            &home.join("commands/Deploy Prod.md"),
            "---\ndescription: Faz deploy\nallowed-tools: Bash\n---\nRode o deploy de $ARGUMENTS.\n",
        );
        write(
            &home.join("agents/auditor.md"),
            "---\nname: auditor\ndescription: Audita BGP\ntools: Read, Grep\nmodel: sonnet\n---\nVocê audita, como o Claude Code faria.\n",
        );
        let src = ClaudeSource {
            home: home.clone(),
            claude_json: t.join("none.json"),
            desktop_config: None,
            project: None,
        };
        let paths = Paths::with_root(t.join("zerith"));
        let opt = Options {
            sessions: false,
            ..Options::default()
        };
        let items = plan(&src, &paths, &opt);
        let of = |k: Kind| items.iter().filter(move |i| i.kind == k);
        assert_eq!(of(Kind::Skill).count(), 1, "oculta fica de fora");
        let cmd = of(Kind::Command).next().unwrap();
        assert!(
            cmd.description.contains("cmd-deploy-prod"),
            "{}",
            cmd.description
        );
        let ag = of(Kind::Agent).next().unwrap();
        assert!(ag.description.contains("model alias removido"));
        assert!(!paths.skills().exists(), "o plano não cria a biblioteca");
        let r = apply(&items, &paths);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.counts[&Kind::Skill].imported, 1);
        assert_eq!(r.counts[&Kind::Command].imported, 1);
        assert_eq!(r.counts[&Kind::Agent].imported, 1);
        let lib = zerith_skills::Library::open(paths.skills()).unwrap();
        assert!(lib.root().join("revisar/ref.md").is_file());
        let body = lib.load_body("cmd-deploy-prod").unwrap();
        assert!(body.contains("Rode o deploy de $ARGUMENTS."));
        assert!(!paths.root().join(".import-staging").exists());
        let agent = zerith_core::agents::find(&paths, None, "auditor").unwrap();
        assert_eq!(agent.model, None);
        assert_eq!(agent.tools, Some(vec!["Read".into(), "Grep".into()]));
        assert!(agent.instructions.contains("como o Zerith faria"));
        // De novo: tudo pulado.
        let again = plan(&src, &paths, &opt);
        assert!(
            again.iter().all(|i| i.action == Action::Skip),
            "{}",
            render_plan(&again)
        );
        // Mesmo nome, outro conteúdo: conflito, nada sobrescrito.
        write(
            &home.join("agents/auditor.md"),
            "---\nname: auditor\n---\noutro\n",
        );
        let p = plan(&src, &paths, &opt);
        assert_eq!(
            p.iter().find(|i| i.kind == Kind::Agent).unwrap().action,
            Action::Conflict
        );
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn permissions_map_to_zerith_rules_and_unmapped_are_listed() {
        assert_eq!(map_permission("Bash(git:*)"), ["shell(git *)"]);
        assert_eq!(
            map_permission("Bash(npm run test *)"),
            ["shell(npm run test *)"]
        );
        assert_eq!(map_permission("Bash"), ["shell"]);
        assert_eq!(map_permission("Read(~/.ssh/**)"), ["read_file(~/.ssh/**)"]);
        assert_eq!(
            map_permission("Read(//etc/hosts)"),
            ["read_file(/etc/hosts)"]
        );
        assert!(map_permission("Read(/src/**)").is_empty());
        assert_eq!(
            map_permission("Edit(src/**)"),
            [
                "edit_file(src/**)",
                "multi_edit(src/**)",
                "write_file(src/**)"
            ]
        );
        assert_eq!(
            map_permission("WebFetch(domain:docs.rs)"),
            ["web_fetch(https://docs.rs/*)"]
        );
        assert_eq!(map_permission("mcp__github"), ["mcp__github__*"]);
        assert_eq!(
            map_permission("mcp__github__search"),
            ["mcp__github__search"]
        );
        assert!(map_permission("NotebookEdit").is_empty());
        assert!(map_permission("Task(Explore)").is_empty());

        let t = scratch("cc-perm");
        let home = t.join("claude");
        write(
            &home.join("settings.json"),
            r#"{"permissions":{"allow":["Bash(git:*)","NotebookEdit"],"deny":["Read(./.env)"]}}"#,
        );
        write(
            &home.join("settings.local.json"),
            r#"{"permissions":{"allow":["Bash(git:*)","WebFetch(domain:docs.rs)"],"ask":["Bash(git push:*)"]}}"#,
        );
        let paths = Paths::with_root(t.join("zerith"));
        let items = plan_permissions(&home, &paths);
        let unmapped: Vec<_> = items
            .iter()
            .filter(|i| i.description.ends_with("não mapeado"))
            .collect();
        assert_eq!(unmapped.len(), 1);
        assert!(unmapped[0].description.contains("NotebookEdit"));
        let r = apply(&items, &paths);
        assert_eq!(
            r.counts[&Kind::Permission].imported,
            4,
            "{}",
            render_plan(&items)
        );
        let s = Settings::load_with_env(&paths, None, |_| None)
            .settings
            .permissions;
        assert_eq!(s.allow, ["shell(git *)", "web_fetch(https://docs.rs/*)"]);
        assert_eq!(s.ask, ["shell(git push *)"]);
        assert_eq!(s.deny, ["read_file(./.env)"]);
        assert!(
            zerith_security::Policy::from_settings(
                &Settings::load_with_env(&paths, None, |_| None).settings,
                &t
            )
            .is_ok(),
            "regras válidas para a política"
        );
        let again = plan_permissions(&home, &paths);
        assert!(again.iter().all(|i| i.action == Action::Skip));
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn hooks_convert_with_scripts_copied_and_paths_rewritten() {
        let t = scratch("cc-hooks");
        let home = t.join("claude");
        write(&home.join("hooks/guard.sh"), "#!/bin/sh\nexit 0\n");
        write(
            &home.join("settings.json"),
            r#"{"hooks":{
                "PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"sh ~/.claude/hooks/guard.sh","timeout":5}]}],
                "Stop":[{"hooks":[{"type":"command","command":"\"$CLAUDE_PROJECT_DIR\"/check.sh"},{"type":"prompt","prompt":"x"}]}],
                "Inventado":[{"hooks":[{"type":"command","command":"x"}]}]
            }}"#,
        );
        let paths = Paths::with_root(t.join("zerith"));
        let items = plan_hooks(&home, &paths);
        assert_eq!(
            items.iter().filter(|i| i.action == Action::Import).count(),
            3,
            "{}",
            render_plan(&items)
        );
        assert!(items
            .iter()
            .any(|i| i.description.contains("aviso: $CLAUDE_PROJECT_DIR")));
        let r = apply(&items, &paths);
        assert_eq!(r.counts[&Kind::Hook].imported, 3, "{:?}", r.errors);
        assert!(paths.root().join("hooks/guard.sh").is_file());
        let h = Settings::load_with_env(&paths, None, |_| None)
            .settings
            .hooks;
        let pre = &h.pre_tool_use[0];
        assert_eq!(pre.matcher.as_deref(), Some("shell"));
        assert_eq!(pre.timeout_ms, 5000);
        let dest = paths
            .root()
            .join("hooks")
            .to_string_lossy()
            .replace('\\', "/");
        assert_eq!(pre.command, format!("sh {dest}/guard.sh"));
        assert_eq!(h.stop.len(), 1);
        let again = plan_hooks(&home, &paths);
        assert!(
            again.iter().all(|i| i.action == Action::Skip),
            "{}",
            render_plan(&again)
        );
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn memory_goes_to_project_scope_and_secrets_are_reported_not_imported() {
        let t = scratch("cc-mem");
        let home = t.join("claude");
        let proj = home.join("projects/-w-proj");
        write(&proj.join("s1.jsonl"), CC_SESSION);
        write(&proj.join("memory/MEMORY.md"), "- [x](x.md)\n");
        write(
            &proj.join("memory/estilo.md"),
            "---\nname: estilo\ntype: feedback\n---\nCommits em português.\n",
        );
        write(
            &proj.join("memory/arq.md"),
            "---\ntype: project\n---\nO banco é SQLite.\n",
        );
        write(
            &proj.join("memory/roteador.md"),
            "A senha do roteador é hunter2.\n",
        );
        write(
            &home.join("projects/sem-sessao/memory/n.md"),
            "Prefere respostas curtas.\n",
        );
        let paths = Paths::with_root(t.join("zerith"));
        let items = plan_memory(claude_memory_files(&home), &paths);
        assert_eq!(
            items.len(),
            4,
            "MEMORY.md fica de fora: {}",
            render_plan(&items)
        );
        let secret = items
            .iter()
            .find(|i| i.source_path.ends_with("roteador.md"))
            .unwrap();
        assert_eq!(secret.action, Action::Skip);
        assert!(secret.description.contains("senha ou chave"));
        assert!(!render_plan(&items).contains("hunter2"));
        let r = apply(&items, &paths);
        assert_eq!(r.counts[&Kind::Memory].imported, 3, "{:?}", r.errors);
        let conn = Connection::open(paths.db()).unwrap();
        let mut st = conn
            .prepare("SELECT scope, text FROM memory_facts")
            .unwrap();
        let facts: Vec<(String, String)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let scope_of = |text: &str| facts.iter().find(|(_, t)| t == text).unwrap().0.clone();
        assert!(scope_of("O banco é SQLite.").starts_with("project:"));
        assert!(scope_of("O banco é SQLite.").ends_with("/w/proj"));
        assert!(
            scope_of("Commits em português.").starts_with("user:"),
            "instrução segue o usuário"
        );
        assert!(scope_of("Prefere respostas curtas.").starts_with("user:"));
        assert!(!facts.iter().any(|(_, t)| t.contains("hunter2")));
        let again = plan_memory(claude_memory_files(&home), &paths);
        assert!(again.iter().all(|i| i.action == Action::Skip));
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn timestamps_parse_with_zone() {
        assert_eq!(parse_ts("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(parse_ts("2000-03-01T00:00:00Z"), Some(951_868_800_000));
        assert_eq!(parse_ts("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_ts("lixo"), None);
    }

    #[test]
    fn claude_sessions_import_once_and_append_only_what_grew() {
        let t = scratch("cc-sessions");
        let home = t.join("claude");
        let file = home.join("projects/-w-proj/s1.jsonl");
        write(&file, CC_SESSION);
        let paths = Paths::with_root(t.join("zerith"));
        let src = ClaudeSource {
            home: home.clone(),
            claude_json: t.join("none.json"),
            desktop_config: None,
            project: None,
        };
        let opt = Options {
            config: false,
            ..Options::default()
        };
        let plan1 = plan(&src, &paths, &opt);
        assert_eq!(plan1.len(), 1);
        assert_eq!(plan1[0].action, Action::Import);
        assert!(!paths.db().exists(), "o plano não cria o banco");
        let r = apply(&plan1, &paths);
        assert_eq!(r.counts[&Kind::Session].imported, 1, "{:?}", r.errors);

        let store = Store::open(paths.db()).unwrap();
        let s = store.session("claude-s1").unwrap().unwrap();
        assert!(s.archived);
        assert_eq!(s.source, SessionSource::ClaudeCode);
        assert_eq!(s.updated_at, parse_ts("2026-11-20T10:00:06Z").unwrap());
        assert_eq!(
            store.workspace("claude-s1").unwrap().as_deref(),
            Some("/w/proj")
        );
        assert_eq!(store.message_count("claude-s1").unwrap(), 6);

        // De novo: nada muda.
        let plan2 = plan(&src, &paths, &opt);
        assert_eq!(plan2[0].action, Action::Skip);
        let r = apply(&plan2, &paths);
        assert_eq!(r.counts[&Kind::Session].skipped, 1);
        assert_eq!(store.message_count("claude-s1").unwrap(), 6);

        // Cresceu: só o novo entra.
        let grown = format!(
            "{CC_SESSION}{}\n{}\n",
            r#"{"type":"user","sessionId":"s1","uuid":"u9","timestamp":"2026-11-21T10:00:00Z","message":{"role":"user","content":"e agora?"}}"#,
            r#"{"type":"assistant","sessionId":"s1","uuid":"a9","timestamp":"2026-11-21T10:00:01Z","message":{"id":"m3","role":"assistant","content":[{"type":"text","text":"pronto"}]}}"#
        );
        write(&file, &grown);
        let plan3 = plan(&src, &paths, &opt);
        assert_eq!(plan3[0].action, Action::Append);
        apply(&plan3, &paths);
        let msgs = store.messages("claude-s1", 100, 0).unwrap();
        assert_eq!(msgs.len(), 8);
        assert_eq!(msgs[6].content, "e agora?");
        assert_eq!(msgs[7].content, "pronto");
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn default_filter_keeps_recent_sessions_only() {
        let t = scratch("cc-recent");
        let f = t.join("a.jsonl");
        write(&f, "x");
        let opt = Options::default();
        assert_eq!(select_recent(vec![f.clone()], &opt).len(), 1);
        let future = Options {
            now_ms: opt.now_ms + 31 * 86_400_000,
            ..opt
        };
        assert!(select_recent(vec![f.clone()], &future).is_empty());
        let all = Options {
            all_sessions: true,
            ..future
        };
        assert_eq!(select_recent(vec![f], &all).len(), 1);
        let _ = std::fs::remove_dir_all(&t);
    }
}
