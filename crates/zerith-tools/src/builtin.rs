//! The built-in tools. Each is a struct holding its spec and a plain `run`.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{json, Value};
use zerith_security::Action;

use crate::{CallCtx, Exec, Permission, Result, Tool, ToolError, ToolSpec};

mod edit;
mod search;
pub use search::project_files;
mod sqlite;

pub(crate) use edit::reindent_replacement;
pub(crate) use search::{file_glob, project_tags, walk_files, FileSyms, Sym};

use edit::{edit_file, multi_edit, replace_files};
use search::{glob, grep, list_dir, repo_map};

type RunFn = fn(&Value, &CallCtx<'_>, &Exec<'_>) -> Result<String>;
type ActionFn = fn(&Value, &CallCtx<'_>) -> Result<Option<Action>>;

/// A built-in is data plus two functions; one struct covers them all.
struct Builtin {
    spec: ToolSpec,
    action: ActionFn,
    run: RunFn,
}

impl Tool for Builtin {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn action(&self, args: &Value, ctx: &CallCtx<'_>) -> Result<Option<Action>> {
        (self.action)(args, ctx)
    }
    fn run(&self, args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
        (self.run)(args, ctx, exec)
    }
    // Read-only and stateless: safe to run side by side.
    fn concurrency_safe(&self, args: &Value) -> bool {
        match self.spec.name.as_str() {
            "read_file" | "view_image" | "list_dir" | "glob" | "grep" | "repo_map"
            | "session_search" => true,
            // Só a leitura da memória: save/update/forget escrevem.
            "memory" => args["action"] == "recall",
            _ => false,
        }
    }
    fn uses_memory(&self) -> bool {
        self.spec.name == "memory"
    }
}

#[allow(clippy::too_many_arguments)]
fn tool(
    name: &str,
    description: &str,
    parameters: Value,
    returns: &'static str,
    permission: Permission,
    timeout_s: u64,
    action: ActionFn,
    run: RunFn,
) -> Box<dyn crate::Tool> {
    Box::new(Builtin {
        spec: ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters,
            returns,
            permission,
            timeout: Duration::from_secs(timeout_s),
            cancellable: true,
            local: true,
            source: "built-in".into(),
        },
        action,
        run,
    })
}

fn replace_action(args: &Value, ctx: &CallCtx<'_>) -> Result<Option<Action>> {
    let edits = args["edits"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| ToolError::BadArguments("edits precisa ser um array não vazio".into()))?;
    let mut chosen: Option<(u8, std::path::PathBuf)> = None;
    for (idx, item) in edits.iter().enumerate() {
        let p = ctx.resolve(item["path"].as_str().ok_or_else(|| {
            ToolError::BadArguments(format!("edits[{idx}].path precisa ser string"))
        })?);
        let rank = match ctx
            .policy
            .check_tool("replace_files", &Action::Write(p.clone()))
        {
            zerith_security::Verdict::Deny(_) => 3,
            zerith_security::Verdict::Ask(_)
                if !ctx.policy.inside_workspace(&p) || ctx.policy.is_own_control(&p) =>
            {
                2
            }
            zerith_security::Verdict::Ask(_) => 1,
            zerith_security::Verdict::Allow => 0,
        };
        if chosen.as_ref().is_none_or(|(best, _)| rank > *best) {
            chosen = Some((rank, p));
            if rank == 3 {
                break;
            }
        }
    }
    let target = chosen
        .map(|(_, p)| p)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    Ok(Some(Action::Write(target)))
}

pub(crate) fn all() -> Vec<Box<dyn crate::Tool>> {
    vec![
        tool(
            "read_file",
            "Lê um arquivo de texto. Devolve linhas numeradas; use offset/limit para arquivos grandes. offset negativo lê as últimas N linhas. outline: true lista só as assinaturas (funções, classes, structs) com a linha, sem o corpo. Também lê PDFs (página por página), planilhas Excel/OpenDocument (.xlsx, .xls, .xlsb, .xlsm, .ods) em tabelas Markdown (com `sheet`, `offset` e `limit`) e documentos Word (.docx). Banco SQLite: sem `sql` mostra tabelas e colunas; com `sql` devolve as linhas da consulta, sem script e só leitura.",
            json!({"type": "object", "properties": {
                "path": {"type": "string"},
                "offset": {"type": "integer", "description": "primeira linha (1 = início); negativo = últimas N linhas"},
                "limit": {"type": "integer", "description": "máximo de linhas (padrão 2000; 200 em planilhas)"},
                "sheet": {"type": "string", "description": "opcional: nome da aba ao ler planilhas (.xlsx, .xls, .xlsb, .xlsm, .ods)"},
                "sql": {"type": "string", "description": "consulta (SELECT) quando o arquivo é um banco SQLite"},
                "outline": {"type": "boolean", "description": "lista só os símbolos do arquivo, com a linha"},
                "symbol": {"type": "string", "description": "Read only this definition (function, method, class, struct...) instead of offset/limit: `name`, or `Parent.name` to pick the one inside a class/impl. Rust, Python, JS/TS, Go, C/C++."}
            }, "required": ["path"]}),
            "linhas no formato \"N\\ttexto\"",
            Permission::Read,
            10,
            read_action,
            read_file,
        ),
        tool(
            "view_image",
            "Mostra para você uma imagem do disco (png, jpeg, gif ou webp, até 20 MB): print de tela, foto de equipamento, diagrama de topologia, gráfico. A imagem chega anexada logo depois do resultado.",
            json!({"type": "object", "properties": {
                "path": {"type": "string", "description": "caminho da imagem"},
                "question": {"type": "string", "description": QUESTION_DOC}
            }, "required": ["path"]}),
            "confirmação; a imagem vem anexada na mensagem seguinte",
            Permission::Read,
            10,
            read_action,
            view_image,
        ),
        tool(
            "write_file",
            "Creates or overwrites a file with the given content; for a partial change to an existing file use edit_file. An existing file must have been read in full first (read_file without offset/limit); `force: true` overrides that after you are sure. A long new file (several hundred lines) is one long wait with nothing on screen and is lost whole if the reply is cut: write a working skeleton first (imports, types, function signatures, entry point) and fill it in with edit_file or multi_edit, a few functions per call.",
            json!({"type": "object", "properties": {
                "path": {"type": "string"}, "content": {"type": "string"},
                "force": {"type": "boolean", "description": "sobrescrever mesmo sem leitura integral prévia"}
            }, "required": ["path", "content"]}),
            "o número de bytes escritos",
            Permission::Write,
            10,
            write_action,
            write_file,
        ),
        tool(
            "edit_file",
            "Substitui um trecho exato de um arquivo já lido com read_file. old_string precisa ser único, a menos que replace_all seja true. Para 2+ alterações no mesmo arquivo no mesmo turno, prefira multi_edit em vez de vários edit_file.",
            json!({"type": "object", "properties": {
                "path": {"type": "string"},
                "old_string": {"type": "string"},
                "new_string": {"type": "string"},
                "replace_all": {"type": "boolean"},
                "symbol": {"type": "string", "description": "Instead of old_string: replace this whole definition (`name` or `Parent.name`, as in read_file) with new_string, written as the complete new definition. Rust, Python, JS/TS, Go, C/C++."}
            }, "required": ["path", "new_string"]}),
            "quantas ocorrências foram substituídas",
            Permission::Write,
            10,
            write_action,
            edit_file,
        ),
        tool(
            "multi_edit",
            "Aplica várias substituições atômicas num arquivo (tudo ou nada). Preserva CRLF/LF, Latin-1 e faz fallback único ignorando diferenças menores de indentação/espaços. Com `verify_cmd`, já executa o teste/checagem inline após gravar e devolve o resultado na mesma chamada.",
            json!({"type": "object", "properties": {
                "path": {"type": "string"},
                "edits": {"type": "array", "items": {"type": "object", "properties": {
                    "old_string": {"type": "string"},
                    "new_string": {"type": "string"},
                    "replace_all": {"type": "boolean"}
                }, "required": ["old_string", "new_string"]}},
                "verify_cmd": {"type": "string", "description": "comando de verificação/teste opcional executado inline após a gravação atômica (ex.: python -m unittest, cargo test -p x)"},
                "verify_timeout_secs": {"type": "integer", "description": "timeout do verify_cmd em segundos (padrão 30, intervalo 5..=120)"}
            }, "required": ["path", "edits"]}),
            "resumo atômico das edições aplicadas (e resultado de verify_cmd, quando informado)",
            Permission::Write,
            130,
            write_action,
            multi_edit,
        ),
        tool(
            "replace_files",
            "Aplica a mesma lista de substituições em vários arquivos, tudo ou nada. Use para renomear um campo/string em vários arquivos de uma vez; com preview=true devolve só o diff, sem gravar. Aceita verify_cmd.",
            json!({"type": "object", "properties": {
                "edits": {"type": "array", "items": {"type": "object", "properties": {
                    "path": {"type": "string"},
                    "old_string": {"type": "string"},
                    "new_string": {"type": "string"},
                    "replace_all": {"type": "boolean"}
                }, "required": ["path", "old_string", "new_string"]}},
                "preview": {"type": "boolean", "description": "só mostra o diff; não grava"},
                "verify_cmd": {"type": "string", "description": "comando de verificação opcional após gravar"},
                "verify_timeout_secs": {"type": "integer", "description": "timeout do verify_cmd em segundos (padrão 30, faixa 5..=120)"}
            }, "required": ["edits"]}),
            "resumo por arquivo e diff (ou prévia); resultado do verify_cmd quando informado",
            Permission::Write,
            130,
            replace_action,
            replace_files,
        ),
        tool(
            "list_dir",
            "Lista as entradas de um diretório; diretórios terminam com /.",
            json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
            "um nome por linha; diretórios terminam com /",
            Permission::Read,
            10,
            read_action,
            list_dir,
        ),
        tool(
            "glob",
            "Encontra arquivos por padrão (ex.: **/*.rs) a partir de um diretório. Opcionalmente ordena por correspondência fuzzy estilo Helix (`fuzzy`).",
            json!({"type": "object", "properties": {
                "pattern": {"type": "string"},
                "path": {"type": "string", "description": "diretório base (padrão: workspace)"},
                "fuzzy": {"type": "string", "description": "termo opcional para ranquear os caminhos por fuzzy match (nucleo)"}
            }, "required": ["pattern"]}),
            "caminhos relativos, um por linha",
            Permission::Read,
            30,
            dir_action,
            glob,
        ),
        tool(
            "grep",
            "Procura em arquivos por regex (ex.: `vlan 13[0-9]`, `^interface`); texto que não é regex válida é buscado literalmente. Diferencia maiúsculas só com \"-i\": false.",
            json!({"type": "object", "properties": {
                "query": {"type": "string"},
                "path": {"type": "string", "description": "diretório ou arquivo (padrão: workspace)"},
                "glob": {"type": "string", "description": "filtra arquivos, ex.: *.rs"},
                "-i": {"type": "boolean", "description": "ignora maiúsculas (padrão true)"},
                "-A": {"type": "integer", "description": "linhas de contexto após a ocorrência"},
                "-B": {"type": "integer", "description": "linhas de contexto antes da ocorrência"},
                "-C": {"type": "integer", "description": "linhas de contexto antes e depois"},
                // case_insensitive, after_context, before_context e context
                // continuam aceitos (search.rs) mas não são anunciados: cada
                // parâmetro duplicado custa tokens em todo pedido.
                "output_mode": {"type": "string", "enum": ["content", "files", "count"], "description": "content (padrão): linhas; files: só caminhos; count: ocorrências por arquivo"},
                "head_limit": {"type": "integer", "description": "máximo de resultados (padrão e teto 500)"}
            }, "required": ["query"]}),
            "linhas \"caminho:N: texto\", ou caminhos, ou \"caminho:contagem\"",
            Permission::Read,
            30,
            dir_action,
            grep,
        ),
        tool(
            "repo_map",
            "Maps the repository's files and main signatures (Rust, TypeScript/JS, Python, Go, C/C++, network blocks in .cfg/.conf/.rsc and Ansible playbooks .yml/.yaml), honoring .gitignore. Files referenced by many others, and by the files this session read or edited, come first; `focus` puts nearby paths on top. Cut to a character budget.",
            json!({"type": "object", "properties": {
                "path": {"type": "string", "description": "diretório ou arquivo base (padrão: workspace)"},
                "glob": {"type": "string", "description": "filtro opcional de arquivos (ex.: *.rs, src/**/*.ts, *.cfg, *.rsc, *.yml)"},
                "focus": {"type": "string", "description": "caminho ou termo opcional para priorizar arquivos próximos no topo do mapa (ex.: crates/zerith-tools/src/network.rs ou network)"},
                "max_chars": {"type": "integer", "description": "orçamento máximo de caracteres (padrão 6000, faixa 500..24000)"},
                "max_symbols_per_file": {"type": "integer", "description": "máximo de símbolos por arquivo (padrão 25)"}
            }}),
            "árvore compacta de arquivos com linhas e assinaturas L<N>: <assinatura>",
            Permission::Read,
            30,
            dir_action,
            repo_map,
        ),
        tool(
            "shell",
            "Executa um comando no shell dentro do workspace: bash (Git Bash no Windows, quando instalado; senão cmd), sh nos demais. Programa que não termina sozinho (servidor, `python -m http.server`) precisa de run_in_background: em primeiro plano ele prende o turno até o timeout e então vira job em segundo plano (teste de GUI que estoura o timeout é encerrado). App com janela (`tauri dev`, o exe que o projeto gerou) é aberto pelo Zerith em modo com janela e devolve um id de job; também pode usar `desktop_inspect action=launch`. Em testes de GUI (Tkinter/PyQt/etc.), use timeout_secs curto (20-30s), mocke diálogos modais (ex.: messagebox) e evite esconder stdout atrás de `| tail`.",
            json!({"type": "object", "properties": {
                "command": {"type": "string"},
                "timeout_secs": {"type": "integer", "description": "padrão 120, máximo 600"},
                "workdir": {"type": "string", "description": "pasta onde rodar, relativa ao workspace (padrão: o workspace); use em vez de `cd x &&`"},
                "run_in_background": {"type": "boolean", "description": "devolve um id na hora e avisa sozinho quando terminar; ler ou encerrar antes: process (até 4 jobs)"}
            }, "required": ["command"]}),
            "código de saída, stdout e stderr",
            Permission::Shell,
            600,
            shell_action,
            shell,
        ),
        // Uma ferramenta com `action` no lugar de memory_save/recall/update/
        // forget, que seguem aceitos como apelido (zerith_core::tool_alias).
        tool(
            "memory",
            "Memória durável do usuário entre conversas. save: guarda um fato, preferência, entidade (cliente, servidor, IP, ASN, pessoa), decisão, projeto ou instrução que o usuário disse ou confirmou; use por conta própria, sem pedir, numa frase curta na terceira pessoa (\"O usuário prefere respostas curtas\"); nunca progresso de tarefa, resultado temporário ou segredo. recall: busca por `query` (vazio ou \"*\" lista os fatos ativos). update: troca o texto do fato `id`. forget: apaga o fato `id`.",
            json!({"type": "object", "properties": {
                "action": {"type": "string", "enum": ["save", "recall", "update", "forget"]},
                "text": {"type": "string", "description": "save/update: o fato, em uma frase autossuficiente"},
                "kind": {"type": "string", "enum": ["instruction", "preference", "fact", "entity", "decision", "project"], "description": "save: instruction regra; preference gosto; entity pessoa/cliente/equipamento/IP; decision; project projeto atual; fact (padrão)"},
                "query": {"type": "string", "description": "recall: termos ou \"*\""},
                "id": {"type": "integer", "description": "update/forget: o [#id] devolvido por recall"},
                "replaces": {"type": "integer", "description": "save: quando já há fato sobre o mesmo assunto, o [#id] que o novo substitui (mudou de lugar, valor ou nome; o antigo sai e fica no histórico), ou 0 se é outro assunto"}
            }, "required": ["action"]}),
            "save: o [#id] salvo ou que já existia, ou os fatos parecidos para decidir `replaces`; recall: linhas \"[#id] [confirmed|inferred] (kind) texto\"; update/forget: confirmação",
            Permission::Read,
            5,
            |_, _| Ok(None),
            memory,
        ),
        tool(
            "session_search",
            "Busca e lê o histórico de conversas anteriores. Sem `session_id`: procura por `query` e devolve as sessões/mensagens mais relevantes. Com `session_id`: lê as últimas mensagens (ou procura `query` só nessa sessão). Com `session_id` + `around_message_id`: abre uma janela ao redor daquela mensagem para ver o contexto completo.",
            json!({"type": "object", "properties": {
                "query": {"type": "string", "description": "termos a procurar; omita ao ler uma sessão"}, 
                "session_id": {"type": "string", "description": "id da sessão (o prefixo devolvido na busca serve)"},
                "around_message_id": {"type": "integer", "description": "id da mensagem central (veio no resultado da busca)"},
                "limit": {"type": "integer", "description": "máximo de resultados/mensagens (padrão 10, máx 30)"},
                "window": {"type": "integer", "description": "com around_message_id: mensagens antes e depois (padrão 5, máx 20)"}
            }}),
            "resultados com id de sessão, título e trecho; ao ler, mensagens numeradas com papel",
            Permission::Read,
            5,
            |_, _| Ok(None),
            session_search,
        ),
    ]
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .ok_or_else(|| ToolError::BadArguments(format!("{key} precisa ser uma string")))
}

fn read_action(args: &Value, ctx: &CallCtx<'_>) -> Result<Option<Action>> {
    Ok(Some(Action::Read(ctx.resolve(str_arg(args, "path")?))))
}

fn dir_action(args: &Value, ctx: &CallCtx<'_>) -> Result<Option<Action>> {
    let p = args["path"].as_str().unwrap_or(".");
    Ok(Some(Action::Read(ctx.resolve(p))))
}

fn write_action(args: &Value, ctx: &CallCtx<'_>) -> Result<Option<Action>> {
    Ok(Some(Action::Write(ctx.resolve(str_arg(args, "path")?))))
}

fn shell_action(args: &Value, ctx: &CallCtx<'_>) -> Result<Option<Action>> {
    let cmd = str_arg(args, "command")?;
    Ok(Some(Action::Shell(
        ctx.policy.shell_subject(cmd, args["workdir"].as_str()),
    )))
}

/// Where a `shell` call runs: `workdir` (relative to the workspace) or the
/// workspace. Leaving the workspace was already judged by `shell_action`.
/// Per-command cwd after Hermes `terminal(workdir=...)` (MIT).
fn shell_dir(args: &Value, ctx: &CallCtx<'_>) -> Result<std::path::PathBuf> {
    let Some(d) = args["workdir"].as_str().filter(|d| !d.trim().is_empty()) else {
        return Ok(ctx.workspace.to_path_buf());
    };
    let dir = ctx.resolve(d.trim());
    if !dir.is_dir() {
        return Err(ToolError::BadArguments(format!(
            "workdir não é um diretório: {}",
            dir.display()
        )));
    }
    Ok(dir)
}

/// Console text as Windows really writes it: UTF-8 when it is, the OEM code
/// page otherwise (`dir`, `ping`, `taskkill` write CP850 on a pt-BR machine —
/// read as UTF-8, every accent became a U+FFFD).
pub fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => {
            #[cfg(windows)]
            {
                oem(bytes)
            }
            #[cfg(not(windows))]
            {
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
    }
}

/// `MultiByteToWideChar(GetOEMCP())` straight from kernel32: one call, no
/// crate, and the page is the machine's own.
#[cfg(windows)]
fn oem(bytes: &[u8]) -> String {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetOEMCP() -> u32;
        fn MultiByteToWideChar(
            cp: u32,
            flags: u32,
            s: *const u8,
            len: i32,
            out: *mut u16,
            cap: i32,
        ) -> i32;
    }
    let lossy = || String::from_utf8_lossy(bytes).into_owned();
    if bytes.is_empty() || bytes.len() > i32::MAX as usize {
        return lossy();
    }
    // SAFETY: both calls only read `bytes` and write into `wide`, whose length
    // the first call reported.
    unsafe {
        let cp = GetOEMCP();
        let n = MultiByteToWideChar(
            cp,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        );
        if n <= 0 {
            return lossy();
        }
        let mut wide = vec![0u16; n as usize];
        if MultiByteToWideChar(
            cp,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            wide.as_mut_ptr(),
            n,
        ) <= 0
        {
            return lossy();
        }
        std::ffi::OsString::from_wide(&wide)
            .to_string_lossy()
            .into_owned()
    }
}

/// Marker that starts a `view_image` result: the turn loop attaches the image
/// named after it to the next request.
pub const IMAGE_MARKER: &str = "[imagem anexada para você ver]";

/// The `question` argument of every tool that produces an image. A model
/// without vision gets a description from another model; asked nothing, it
/// described the screen in general and missed the one detail being checked.
pub const QUESTION_DOC: &str = "opcional: o que você quer conferir na imagem (ex.: \"os rótulos do eixo X encostam na legenda?\"). Se o seu modelo não vê imagens, outro modelo a descreve e responde essa pergunta primeiro.";

/// `view_image`: checks the file is a real image the model may read and says
/// where it is; the turn loop attaches it (images cannot ride inside a tool
/// result in every API). Concept from Codex `view_image` and Goose
/// `read_image` (both Apache-2.0); no code copied.
fn view_image(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    const CAP: u64 = 20 * 1024 * 1024;
    let path = ctx.resolve(str_arg(args, "path")?);
    let meta = std::fs::metadata(&path)?;
    if !meta.is_file() {
        return Err(ToolError::Failed(format!(
            "não é um arquivo: {}",
            path.display()
        )));
    }
    if meta.len() > CAP {
        return Err(ToolError::Failed(format!(
            "imagem grande demais ({} MB; limite 20 MB)",
            meta.len() / (1024 * 1024)
        )));
    }
    let mut head = [0u8; 12];
    let n = std::fs::File::open(&path)?.read(&mut head)?;
    let b = &head[..n];
    let kind = if b.starts_with(b"\x89PNG") {
        "png"
    } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
        "jpeg"
    } else if b.starts_with(b"GIF8") {
        "gif"
    } else if n == 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        "webp"
    } else {
        return Err(ToolError::Failed(
            "não é uma imagem png, jpeg, gif ou webp".into(),
        ));
    };
    exec.host.note_read(&path);
    let shown = path.display().to_string().replace('\\', "/");
    Ok(format!(
        "{IMAGE_MARKER} {kind}, {} KB: ![imagem](<{shown}>)",
        meta.len().div_ceil(1024)
    ))
}

/// A PDF's text, page by page, as `read_file` lines: `offset`/`limit` count
/// pages here. Concept after opencode's `read` on PDFs (MIT); the text comes
/// from the `pdf-extract` crate. Scanned PDFs (images only) come back empty.
fn read_pdf(path: &std::path::Path, args: &Value, raw: &[u8]) -> Result<String> {
    let pages = std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem_by_pages(raw))
        .map_err(|_| ToolError::Failed("o leitor de PDF falhou neste arquivo".into()))?
        .map_err(|e| ToolError::Failed(format!("não consegui ler o PDF: {e}")))?;
    let total = pages.len();
    let first = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let count = args["limit"].as_u64().map_or(20, |n| n as usize).max(1);
    let mut out = format!("PDF {} ({total} páginas)\n", path.display());
    let mut chars = 0usize;
    let mut shown = 0usize;
    for (i, text) in pages.iter().enumerate().skip(first - 1).take(count) {
        let text = text.trim();
        out.push_str(&format!("\n--- página {} ---\n", i + 1));
        out.push_str(if text.is_empty() {
            "[sem texto: página escaneada ou só imagem]"
        } else {
            text
        });
        out.push('\n');
        chars += text.len();
        shown = i + 1;
        if chars > 60_000 {
            break;
        }
    }
    if shown == 0 {
        return Err(ToolError::Failed(format!(
            "o PDF tem {total} páginas; offset {first} passa do fim"
        )));
    }
    if shown < total {
        out.push_str(&format!(
            "\n[mostradas até a página {shown} de {total}; continue com offset={}]\n",
            shown + 1
        ));
    }
    Ok(out)
}

fn is_spreadsheet_ext(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "xlsx" | "xls" | "xlsb" | "xlsm" | "ods"
            )
        })
}

fn col_label(mut idx: usize) -> String {
    let mut s = String::new();
    loop {
        let rem = idx % 26;
        s.push((b'A' + rem as u8) as char);
        if idx < 26 {
            break;
        }
        idx = idx / 26 - 1;
    }
    s.chars().rev().collect()
}

fn sanitize_cell(raw: &str) -> String {
    raw.replace("\r\n", " ")
        .replace(['\r', '\n'], " ")
        .replace('|', "\\|")
}

fn format_cell(cell: &calamine::Data) -> String {
    use calamine::Data;
    match cell {
        Data::Empty => String::new(),
        Data::Int(v) => v.to_string(),
        Data::Float(v) => v.to_string(),
        Data::String(s) => sanitize_cell(s),
        Data::Bool(b) => b.to_string(),
        Data::DateTime(dt) => dt.to_string(),
        Data::DateTimeIso(s) | Data::DurationIso(s) => sanitize_cell(s),
        Data::Error(e) => format!("#ERR({e:?})"),
    }
}

fn read_spreadsheet(path: &std::path::Path, args: &Value) -> Result<String> {
    use calamine::{open_workbook_auto, Reader};
    const SPREADSHEET_CHAR_CAP: usize = 60_000;

    let mut wb = open_workbook_auto(path).map_err(|e| {
        ToolError::Failed(format!(
            "não consegui abrir planilha {}: {e}",
            path.display()
        ))
    })?;
    let all_sheets = wb.sheet_names();
    if all_sheets.is_empty() {
        return Ok(format!("Planilha {} (0 abas)\n", path.display()));
    }

    let requested_sheet = args["sheet"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let selected_sheets: Vec<String> = match requested_sheet {
        Some(req) => {
            if let Some(exact) = all_sheets.iter().find(|s| s.as_str() == req) {
                vec![exact.clone()]
            } else if let Some(ci) = all_sheets.iter().find(|s| s.eq_ignore_ascii_case(req)) {
                vec![ci.clone()]
            } else {
                return Err(ToolError::Failed(format!(
                    "aba `{req}` não encontrada em {}; abas disponíveis: {}",
                    path.display(),
                    all_sheets.join(", ")
                )));
            }
        }
        None => all_sheets.clone(),
    };

    let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = args["limit"].as_u64().unwrap_or(200).max(1) as usize;

    let mut out = format!(
        "Planilha {} (abas: {})\n",
        path.display(),
        all_sheets.join(", ")
    );
    let mut truncated = false;
    let single_sheet = selected_sheets.len() == 1;

    for sheet_name in &selected_sheets {
        if out.len() >= SPREADSHEET_CHAR_CAP {
            out.push_str(&format!(
                "\n[saída limitada a ~{SPREADSHEET_CHAR_CAP} caracteres; passe `sheet` ou `offset`/`limit`]\n"
            ));
            break;
        }
        let range = wb
            .worksheet_range(sheet_name)
            .map_err(|e| ToolError::Failed(format!("erro lendo aba `{sheet_name}`: {e}")))?;
        let (total_rows, total_cols) = range.get_size();
        out.push_str(&format!(
            "\n### Aba `{sheet_name}` ({total_rows} linhas x {total_cols} colunas)\n"
        ));
        if total_rows == 0 || total_cols == 0 {
            out.push_str("[aba vazia]\n");
            continue;
        }
        if offset > total_rows {
            if single_sheet {
                return Err(ToolError::Failed(format!(
                    "aba `{sheet_name}` tem {total_rows} linhas; offset {offset} passa do fim"
                )));
            }
            out.push_str(&format!(
                "[offset {offset} além do fim desta aba ({total_rows} linhas)]\n"
            ));
            continue;
        }

        out.push_str("| Linha |");
        for c in 0..total_cols {
            out.push_str(&format!(" {} |", col_label(c)));
        }
        out.push('\n');
        out.push_str("|---|");
        for _ in 0..total_cols {
            out.push_str("---|");
        }
        out.push('\n');

        let mut last_shown = offset - 1;
        for (idx, row) in range.rows().enumerate().skip(offset - 1).take(limit) {
            if out.len() >= SPREADSHEET_CHAR_CAP {
                truncated = true;
                break;
            }
            let row_num = idx + 1;
            out.push_str(&format!("| {row_num} |"));
            for c in 0..total_cols {
                let val = row.get(c).map(format_cell).unwrap_or_default();
                out.push_str(&format!(" {val} |"));
            }
            out.push('\n');
            last_shown = row_num;
        }
        if last_shown < total_rows {
            let reason = if truncated {
                "limite de caracteres"
            } else {
                "limit"
            };
            out.push_str(&format!(
                "\n[mostradas linhas {offset}..={last_shown} de {total_rows} em `{sheet_name}` ({reason}); continue com sheet=\"{sheet_name}\", offset={}]\n",
                last_shown + 1
            ));
        }
    }

    Ok(out)
}

fn is_docx_ext(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("docx"))
}

fn docx_local_name(qname: &str) -> &str {
    match qname.rsplit_once(':') {
        Some((_, local)) => local,
        None => qname,
    }
}

fn docx_heading_prefix(style_val: &str) -> &'static str {
    let low = style_val.to_ascii_lowercase();
    if low == "title" || low == "heading1" || low == "ttulo1" {
        "# "
    } else if low == "subtitle" || low == "heading2" || low == "ttulo2" {
        "## "
    } else if low == "heading3" || low == "ttulo3" {
        "### "
    } else if low == "heading4" {
        "#### "
    } else if low == "heading5" {
        "##### "
    } else if low == "heading6" {
        "###### "
    } else {
        ""
    }
}

fn push_docx_xml_entity(dst: &mut String, ent: &quick_xml::events::BytesRef<'_>) {
    if let Ok(Some(ch)) = ent.resolve_char_ref() {
        dst.push(ch);
        return;
    }
    match ent.as_ref() {
        "amp" => dst.push('&'),
        "lt" => dst.push('<'),
        "gt" => dst.push('>'),
        "quot" => dst.push('"'),
        "apos" => dst.push('\''),
        other => {
            dst.push('&');
            dst.push_str(other);
            dst.push(';');
        }
    }
}

fn parse_docx_document_xml(xml: &[u8]) -> std::result::Result<Vec<String>, String> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);

    let mut lines: Vec<String> = Vec::new();
    let mut in_table = false;
    let mut in_row = false;
    let mut in_cell = false;
    let mut in_para = false;
    let mut in_text = false;
    let mut para_buf = String::new();
    let mut para_prefix = String::new();
    let mut cell_parts: Vec<String> = Vec::new();
    let mut row_cells: Vec<String> = Vec::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();

    let flush_table = |rows: &mut Vec<Vec<String>>, out: &mut Vec<String>| {
        if rows.is_empty() {
            return;
        }
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols > 0 {
            for (r_idx, r) in rows.iter().enumerate() {
                let mut line = String::from("|");
                for c in 0..cols {
                    let cell = r.get(c).map(String::as_str).unwrap_or("");
                    line.push(' ');
                    line.push_str(cell);
                    line.push_str(" |");
                }
                out.push(line);
                if r_idx == 0 {
                    let mut sep = String::from("|");
                    for _ in 0..cols {
                        sep.push_str("---|");
                    }
                    out.push(sep);
                }
            }
            out.push(String::new());
        }
        rows.clear();
    };

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let q = e.name();
                let name = docx_local_name(q.as_ref());
                match name {
                    "tbl" => in_table = true,
                    "tr" if in_table => {
                        in_row = true;
                        row_cells.clear();
                    }
                    "tc" if in_row => {
                        in_cell = true;
                        cell_parts.clear();
                    }
                    "p" => {
                        in_para = true;
                        para_buf.clear();
                        para_prefix.clear();
                    }
                    "t" if in_para => in_text = true,
                    "pStyle" if in_para && !in_table => {
                        for attr in e.attributes().flatten() {
                            if docx_local_name(attr.key.as_ref()) == "val" {
                                let p = docx_heading_prefix(attr.value.as_ref());
                                if !p.is_empty() {
                                    para_prefix = p.to_string();
                                }
                            }
                        }
                    }
                    "br" | "cr" if in_para => para_buf.push('\n'),
                    "tab" if in_para => para_buf.push('\t'),
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let q = e.name();
                let name = docx_local_name(q.as_ref());
                match name {
                    "pStyle" if in_para && !in_table => {
                        for attr in e.attributes().flatten() {
                            if docx_local_name(attr.key.as_ref()) == "val" {
                                let p = docx_heading_prefix(attr.value.as_ref());
                                if !p.is_empty() {
                                    para_prefix = p.to_string();
                                }
                            }
                        }
                    }
                    "br" | "cr" if in_para => para_buf.push('\n'),
                    "tab" if in_para => para_buf.push('\t'),
                    _ => {}
                }
            }
            Ok(Event::Text(t)) if in_text => {
                para_buf.push_str(&t.xml10_content());
            }
            Ok(Event::GeneralRef(ent)) if in_text => {
                push_docx_xml_entity(&mut para_buf, &ent);
            }
            Ok(Event::End(e)) => {
                let q = e.name();
                let name = docx_local_name(q.as_ref());
                match name {
                    "t" => in_text = false,
                    "p" if in_para => {
                        in_para = false;
                        in_text = false;
                        let txt = para_buf.trim();
                        if in_cell {
                            if !txt.is_empty() {
                                cell_parts.push(sanitize_cell(txt));
                            }
                        } else if !txt.is_empty() {
                            if para_prefix.is_empty() {
                                for l in txt.lines() {
                                    lines.push(l.to_string());
                                }
                            } else {
                                lines.push(format!("{para_prefix}{}", sanitize_cell(txt)));
                            }
                        }
                        para_buf.clear();
                    }
                    "tc" if in_cell => {
                        in_cell = false;
                        row_cells.push(cell_parts.join(" "));
                        cell_parts.clear();
                    }
                    "tr" if in_row => {
                        in_row = false;
                        if row_cells.iter().any(|c| !c.is_empty()) {
                            table_rows.push(std::mem::take(&mut row_cells));
                        } else {
                            row_cells.clear();
                        }
                    }
                    "tbl" if in_table => {
                        in_table = false;
                        flush_table(&mut table_rows, &mut lines);
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("XML inválido no .docx: {e}")),
            _ => {}
        }
    }
    flush_table(&mut table_rows, &mut lines);
    Ok(lines)
}

fn read_docx(path: &std::path::Path, args: &Value) -> Result<String> {
    use std::io::Read;
    const DOCX_CHAR_CAP: usize = 60_000;

    let file = std::fs::File::open(path)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| {
        ToolError::Failed(format!("não consegui abrir .docx {}: {e}", path.display()))
    })?;
    let mut doc_bytes = Vec::new();
    {
        let mut doc_xml = archive.by_name("word/document.xml").map_err(|e| {
            ToolError::Failed(format!(
                ".docx {} sem `word/document.xml` (arquivo corrompido ou protegido por senha): {e}",
                path.display()
            ))
        })?;
        doc_xml.read_to_end(&mut doc_bytes)?;
    }

    let lines = parse_docx_document_xml(&doc_bytes)
        .map_err(|e| ToolError::Failed(format!("erro lendo {}: {e}", path.display())))?;
    let total = lines.len();
    if total == 0 {
        return Ok(format!("Word {} (documento vazio)\n", path.display()));
    }

    let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = args["limit"].as_u64().unwrap_or(2000).max(1) as usize;
    if offset > total {
        return Err(ToolError::Failed(format!(
            "o .docx tem {total} linha(s); offset {offset} passa do fim"
        )));
    }

    let mut out = format!("Word {} ({total} linha(s))\n\n", path.display());
    let mut shown = offset - 1;
    for (idx, line) in lines.iter().enumerate().skip(offset - 1).take(limit) {
        if out.len() >= DOCX_CHAR_CAP && idx >= offset {
            break;
        }
        push_formatted_line(&mut out, idx + 1, line);
        shown = idx + 1;
    }
    if shown < total {
        out.push_str(&format!(
            "\n[mostradas linhas {offset}..={shown} de {total}; continue com offset={}]\n",
            shown + 1
        ));
    }
    Ok(out)
}

/// Characters of one line `read_file` shows before cutting it.
const READ_LINE_CHARS: usize = 2000;
/// Characters one `read_file` call returns, roughly (stops on a line boundary).
const READ_TOTAL_CHARS: usize = 100_000;
/// Files larger than this stream line by line instead of buffering whole in RAM.
const LARGE_READ_BYTES: u64 = 10 * 1024 * 1024;
/// Tail window read when `offset < 0` targets a large file.
const LARGE_TAIL_BYTES: u64 = 512 * 1024;

fn decode_utf16_bom(raw: &[u8]) -> Option<(&'static str, String)> {
    let (label, rest, le) = if let Some(rest) = raw.strip_prefix(&[0xFF, 0xFE]) {
        ("UTF-16 LE", rest, true)
    } else {
        let rest = raw.strip_prefix(&[0xFE, 0xFF])?;
        ("UTF-16 BE", rest, false)
    };
    let (chunks, rem) = rest.as_chunks::<2>();
    let units = chunks.iter().map(|c| {
        if le {
            u16::from_le_bytes(*c)
        } else {
            u16::from_be_bytes(*c)
        }
    });
    let mut text: String = char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect();
    if !rem.is_empty() {
        text.push('\u{FFFD}');
    }
    Some((label, text))
}

fn push_formatted_line(out: &mut String, line_num: usize, line: &str) {
    let n = line.chars().count();
    if n > READ_LINE_CHARS {
        let head: String = line.chars().take(READ_LINE_CHARS).collect();
        out.push_str(&format!(
            "{line_num}\t{head}… [linha cortada: {n} caracteres]\n"
        ));
    } else {
        out.push_str(&format!("{line_num}\t{line}\n"));
    }
}

fn read_large_file(
    path: &std::path::Path,
    file_len: u64,
    args: &Value,
    exec: &Exec<'_>,
) -> Result<String> {
    use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};

    exec.host.note_read(path);
    let raw_off = args["offset"].as_i64().unwrap_or(1);
    if raw_off < 0 {
        let n = raw_off.unsigned_abs() as usize;
        let window = LARGE_TAIL_BYTES.min(file_len);
        let mut f = std::fs::File::open(path)?;
        f.seek(SeekFrom::End(-(window as i64)))?;
        let mut buf = Vec::with_capacity(window as usize);
        f.read_to_end(&mut buf)?;
        let text = String::from_utf8_lossy(&buf);
        let mut lines: Vec<&str> = text.lines().collect();
        if window < file_len && lines.len() > 1 {
            // Seek landed mid-line; discard partial leading fragment.
            lines.remove(0);
        }
        let keep = lines.len().saturating_sub(n.max(1));
        let tail = &lines[keep..];
        let mut out = format!(
            "[últimas {} linha(s) do final do arquivo grande ({file_len} bytes)]\n",
            tail.len()
        );
        for (idx, l) in tail.iter().enumerate() {
            if idx > 0 && out.len() >= READ_TOTAL_CHARS {
                out.push_str(&format!(
                    "[saída limitada a {READ_TOTAL_CHARS} caracteres; restam linhas no fim]\n"
                ));
                break;
            }
            push_formatted_line(&mut out, idx + 1, l);
        }
        return Ok(out);
    }

    let offset = raw_off.max(1) as usize;
    let limit = args["limit"].as_u64().map_or(2000, |n| n as usize).max(1);
    let f = std::fs::File::open(path)?;
    let mut reader = BufReader::new(f);
    let mut line_buf = Vec::new();
    let mut line_no = 0usize;
    let mut last = offset - 1;
    let mut out = String::new();
    let mut eof = false;

    loop {
        if line_no.is_multiple_of(2048) {
            exec.check()?;
        }
        line_buf.clear();
        let read = reader.read_until(b'\n', &mut line_buf)?;
        if read == 0 {
            eof = true;
            break;
        }
        line_no += 1;
        if line_no < offset {
            continue;
        }
        if line_no - offset >= limit {
            break;
        }
        if last >= offset && out.len() >= READ_TOTAL_CHARS {
            break;
        }
        while line_buf.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
            line_buf.pop();
        }
        let line_str = String::from_utf8_lossy(&line_buf);
        let cleaned = if line_no == 1 {
            line_str.strip_prefix('\u{feff}').unwrap_or(&line_str)
        } else {
            &line_str
        };
        push_formatted_line(&mut out, line_no, cleaned);
        last = line_no;
    }

    if out.is_empty() && offset > 1 && eof {
        return Ok(format!(
            "[offset {offset} além do fim do arquivo ({line_no} linhas)]\n"
        ));
    }
    if !eof {
        let cut = if out.len() >= READ_TOTAL_CHARS {
            format!(" (limite de {READ_TOTAL_CHARS} caracteres)")
        } else {
            String::new()
        };
        out.push_str(&format!(
            "[linhas {offset}-{last} (arquivo grande: {file_len} bytes){cut}; próximo offset: {}]\n",
            last + 1
        ));
    }
    if file_len == 0 {
        out.push_str("[arquivo vazio]\n");
    }
    Ok(out)
}

fn read_file(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    const BINARY_SNIFF_BYTES: usize = 8 * 1024;
    let path = ctx.resolve(str_arg(args, "path")?);
    // Windows answers a folder with "Acesso negado (os error 5)", which reads
    // as a permission problem and gets retried; say what it is instead.
    if path.is_dir() {
        return Err(ToolError::Failed(format!(
            "{} é uma pasta, não um arquivo: use list_dir para ver o que tem nela, ou glob para achar arquivos",
            path.display()
        )));
    }
    let file_len = std::fs::metadata(&path)?.len();
    if is_spreadsheet_ext(&path) {
        if file_len > 50 * 1024 * 1024 {
            return Err(ToolError::Failed(format!(
                "planilha grande demais ({}, {file_len} bytes; limite 50 MB)",
                path.display()
            )));
        }
        exec.host.note_read(&path);
        return read_spreadsheet(&path, args);
    }
    if is_docx_ext(&path) {
        if file_len > 50 * 1024 * 1024 {
            return Err(ToolError::Failed(format!(
                "documento .docx grande demais ({}, {file_len} bytes; limite 50 MB)",
                path.display()
            )));
        }
        exec.host.note_read(&path);
        return read_docx(&path, args);
    }
    if file_len >= sqlite::MAGIC.len() as u64 {
        use std::io::Read;
        let mut head = [0u8; 16];
        std::fs::File::open(&path)?.read_exact(&mut head)?;
        if head == *sqlite::MAGIC {
            return sqlite::read(&path, args, exec, READ_TOTAL_CHARS);
        }
    }
    if file_len > LARGE_READ_BYTES {
        use std::io::Read;
        let mut sniff = vec![0u8; BINARY_SNIFF_BYTES];
        let n = std::fs::File::open(&path)?.read(&mut sniff)?;
        sniff.truncate(n);
        if sniff.starts_with(b"%PDF-") {
            if file_len > 50 * 1024 * 1024 {
                return Err(ToolError::Failed(format!(
                    "PDF grande demais ({}, {file_len} bytes; limite 50 MB)",
                    path.display()
                )));
            }
        } else if sniff.starts_with(&[0xFF, 0xFE]) || sniff.starts_with(&[0xFE, 0xFF]) {
            if file_len > 50 * 1024 * 1024 {
                return Err(ToolError::Failed(format!(
                    "arquivo UTF-16 grande demais ({}, {file_len} bytes; limite 50 MB)",
                    path.display()
                )));
            }
        } else {
            if sniff.contains(&0) {
                return Err(ToolError::Failed(format!(
                    "arquivo binário detectado ({}, {} bytes): não pode ser lido como texto (use view_image para imagens)",
                    path.display(),
                    file_len
                )));
            }
            if args["outline"].as_bool().unwrap_or(false)
                || args["symbol"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
            {
                return Err(ToolError::Failed(format!(
                    "arquivo grande demais ({file_len} bytes) para outline/symbol: use grep ou read_file com offset/limit"
                )));
            }
            return read_large_file(&path, file_len, args, exec);
        }
    }

    let raw = std::fs::read(&path)?;
    if raw.starts_with(b"%PDF-") {
        exec.host.note_read(&path);
        return read_pdf(&path, args, &raw);
    }
    let utf16 = decode_utf16_bom(&raw);
    if utf16.is_none() && raw[..raw.len().min(BINARY_SNIFF_BYTES)].contains(&0) {
        return Err(ToolError::Failed(format!(
            "arquivo binário detectado ({}, {} bytes): não pode ser lido como texto (use view_image para imagens)",
            path.display(),
            raw.len()
        )));
    }
    // Legacy pt-BR files are Latin-1/CP1252, not the console's OEM page:
    // decode them the same way multi_edit/edit_file write them back, so an
    // accented `old_string` copied from here is found there.
    let (utf16_enc, lossy, decoded) = match utf16 {
        Some((enc, txt)) => (Some(enc), false, txt),
        None if std::str::from_utf8(&raw).is_err() => {
            (None, true, raw.iter().map(|&b| b as char).collect())
        }
        None => (None, false, decode(&raw)),
    };
    let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
    exec.host.note_read(&path);
    let total = text.lines().count();
    if args["outline"].as_bool().unwrap_or(false) {
        let syms = search::extract_file_symbols(&path.to_string_lossy(), text, 400);
        if syms.is_empty() {
            return Ok("[outline: nenhum símbolo reconhecido]\n".into());
        }
        let mut out = format!("[outline: {} símbolo(s)]\n", syms.len());
        for (line, sig) in syms {
            out.push_str(&format!("{line}\t{sig}\n"));
        }
        return Ok(out);
    }
    let (offset, limit) = match args["symbol"].as_str().filter(|s| !s.trim().is_empty()) {
        Some(sym) => {
            let (a, b) = crate::syntax::find_symbol(&path, text, sym).map_err(ToolError::Failed)?;
            (a, b - a + 1)
        }
        None => {
            let raw = args["offset"].as_i64().unwrap_or(1);
            let limit = args["limit"].as_u64().unwrap_or(2000).max(1) as usize;
            if raw < 0 {
                let n = raw.unsigned_abs() as usize;
                (total.saturating_sub(n) + 1, n.max(1))
            } else {
                (raw.max(1) as usize, limit)
            }
        }
    };
    if total > 0 && offset > total {
        return Ok(format!(
            "[offset {offset} além do fim do arquivo ({total} linhas)]\n"
        ));
    }
    // Line and total caps after Hermes `read_file` (MIT: 2000 chars per
    // line, ~100K chars per read with a next offset): a minified JSON of one
    // 500 KB line used to come back whole and fill the window.
    let mut out = String::new();
    if let Some(enc) = utf16_enc {
        out.push_str(&format!("[arquivo {enc}; lido como texto]\n"));
    } else if lossy {
        // The model must know: a UTF-8 file with one stray byte reads as
        // "Ã§Ã£o", and writing "ção" back would mix two encodings.
        let utf8_inside = raw
            .windows(2)
            .any(|w| w[0] >= 0xC2 && w[0] <= 0xF4 && (0x80..=0xBF).contains(&w[1]));
        out.push_str(if utf8_inside {
            "[warning: not valid UTF-8, read as Latin-1; it also holds UTF-8 sequences, so it is probably a UTF-8 file with a few bad bytes. Accented text below may be garbled; fix the bad bytes before editing accented lines]\n"
        } else {
            "[file is Latin-1 (not UTF-8); edits are written back as Latin-1]\n"
        });
    }
    let mut last = offset - 1;
    for (i, l) in text.lines().enumerate().skip(offset - 1).take(limit) {
        if last >= offset && out.len() >= READ_TOTAL_CHARS {
            break;
        }
        push_formatted_line(&mut out, i + 1, l);
        last = i + 1;
    }
    if last < total {
        let cut = if out.len() >= READ_TOTAL_CHARS {
            format!(" (limite de {READ_TOTAL_CHARS} caracteres)")
        } else {
            String::new()
        };
        out.push_str(&format!(
            "[linhas {offset}-{last} de {total}{cut}; próximo offset: {}]\n",
            last + 1
        ));
    }
    if total == 0 {
        out.push_str("[arquivo vazio]\n");
    }
    if args["symbol"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .is_none()
        && offset == 1
        && last >= total
    {
        exec.host.note_full_read(&path);
    }
    Ok(out)
}

/// Writes a temp file beside `path`, syncs it, then renames it over `path`:
/// a crash or full disk mid-write leaves the old file whole, never a
/// truncated one. The old file's permissions carry over; a symlink is
/// written through (its target replaced), as `fs::write` did.
pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    let target = match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let dir = target
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let raw_name = target.file_name().unwrap_or_default().to_string_lossy();
    let name = if raw_name.len() > 160 {
        let mut end = 160;
        while !raw_name.is_char_boundary(end) {
            end -= 1;
        }
        &raw_name[..end]
    } else {
        raw_name.as_ref()
    };
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(
        ".{name}.{}.{seq}.{nanos}.zerith-tmp",
        std::process::id()
    ));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        // A read-only target fails the rename below, as `fs::write` failed;
        // copying the flag would only strand a read-only temp file.
        if let Some(p) = std::fs::metadata(&target)
            .ok()
            .map(|m| m.permissions())
            .filter(|p| !p.readonly())
        {
            f.set_permissions(p)?;
        }
        f.sync_all()?;
        drop(f);
        // Windows refuses a rename onto a file another rename (or an
        // antivirus scan) holds for a moment: "Acesso negado". Retry briefly.
        let mut tries = 0;
        loop {
            match std::fs::rename(&tmp, &target) {
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && tries < 20 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(5 * tries));
                }
                r => break r,
            }
        }
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// A PowerShell script with accents and no BOM, with the BOM added:
/// Windows PowerShell 5.1 reads a BOM-less `.ps1` as the ANSI code page, so
/// "Usuário" became "UsuÃ¡rio" and a device name with an accent was never
/// found. pwsh 7 reads either. `None`: nothing to change.
pub(crate) fn ps1_with_bom(path: &std::path::Path, bytes: &[u8]) -> Option<Vec<u8>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if !matches!(ext.as_deref(), Some("ps1" | "psm1" | "psd1"))
        || bytes.starts_with(b"\xEF\xBB\xBF")
        || bytes.is_ascii()
        || std::str::from_utf8(bytes).is_err()
    {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() + 3);
    out.extend_from_slice(b"\xEF\xBB\xBF");
    out.extend_from_slice(bytes);
    Some(out)
}

/// Said when [`ps1_with_bom`] changed a write.
pub(crate) const PS1_BOM_NOTE: &str =
    "\n[BOM UTF-8 adicionado: o PowerShell 5.1 lê .ps1 sem BOM como ANSI e quebra os acentos]";

/// Sniffs the leading bytes of an existing file for UTF-8 BOM and CRLF.
fn inspect_existing_format(path: &std::path::Path) -> (bool, bool) {
    use std::io::Read;
    let Ok(f) = std::fs::File::open(path) else {
        return (false, false);
    };
    let mut buf = Vec::with_capacity(8192);
    if f.take(65_536).read_to_end(&mut buf).is_err() {
        return (false, false);
    }
    (
        buf.starts_with(b"\xEF\xBB\xBF"),
        buf.windows(2).any(|w| w == b"\r\n"),
    )
}

fn write_file(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let path = ctx.resolve(str_arg(args, "path")?);
    if path.is_dir() {
        return Err(ToolError::Failed(format!(
            "{} é uma pasta, não um arquivo",
            path.display()
        )));
    }
    let raw_content = str_arg(args, "content")?;
    let force = args["force"].as_bool().unwrap_or(false);
    let _held = crate::Host::lock_path(&path);
    if force {
        exec.host.check_editable(&path)?;
    } else {
        exec.host.check_full_read(&path)?;
    }
    let (had_bom, had_crlf) = inspect_existing_format(&path);
    let content: std::borrow::Cow<'_, str> =
        if had_crlf && !raw_content.contains("\r\n") && raw_content.contains('\n') {
            std::borrow::Cow::Owned(raw_content.replace('\n', "\r\n"))
        } else {
            std::borrow::Cow::Borrowed(raw_content)
        };
    crate::lint::check(&path, content.as_bytes())?;
    let lsp_warm = crate::lsp::has_warm_session(ctx.workspace, &path);
    let pc = (!lsp_warm).then(|| crate::postcheck::before(ctx.workspace, &path));
    exec.host.before_write(&path)?;
    let tracked = exec.host.track_file_edit(&path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bom = ps1_with_bom(&path, content.as_bytes());
    let final_bytes: std::borrow::Cow<'_, [u8]> = if let Some(b) = bom.as_deref() {
        std::borrow::Cow::Borrowed(b)
    } else if had_bom && !content.as_bytes().starts_with(b"\xEF\xBB\xBF") {
        let mut with_bom = Vec::with_capacity(content.len() + 3);
        with_bom.extend_from_slice(b"\xEF\xBB\xBF");
        with_bom.extend_from_slice(content.as_bytes());
        std::borrow::Cow::Owned(with_bom)
    } else {
        std::borrow::Cow::Borrowed(content.as_bytes())
    };
    write_atomic(&path, &final_bytes)?;
    let fmt_note = crate::formatter::format_if_enabled(ctx.workspace, &path);
    if let Some(edit) = tracked {
        edit.finish();
    }
    // The model knows what it just wrote; a follow-up edit needs no re-read.
    exec.host.note_read(&path);
    exec.host.note_full_read(&path);
    let mut msg = format!("{} bytes escritos em {}", final_bytes.len(), path.display());
    if bom.is_some() {
        msg.push_str(PS1_BOM_NOTE);
    }
    if let Some(n) = fmt_note {
        msg.push_str(&n);
    }
    if let Some(diags) = crate::lsp::warm_diagnostics_for_edit(ctx.workspace, &path) {
        msg.push_str(&format!("\n\n[diagnósticos LSP]\n{diags}"));
    } else if let Some(pc) = pc {
        crate::lsp::notify_save(ctx.workspace, &path);
        crate::postcheck::append(&mut msg, &path, pc);
    } else {
        crate::lsp::notify_save(ctx.workspace, &path);
    }
    Ok(msg)
}

/// Base64 RFC 4648 local para o rewrite de PowerShell (sem dependência externa).
fn b64_encode(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            T[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Rewrites one `powershell ... -Command "<script>"` segment so Git Bash does
/// not expand `$_`, `$var` or backticks inside the script before PowerShell
/// sees it: the script is sent as `-EncodedCommand` (UTF-16LE base64), exactly
/// as Windows PowerShell expects.
fn rewrite_powershell_segment(seg: &str) -> Option<String> {
    let bytes = seg.as_bytes();
    let lower = seg.to_ascii_lowercase();
    let mut i = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut flag: Option<(usize, usize)> = None;
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq {
            if c == b'\'' {
                in_sq = false;
            }
            i += 1;
            continue;
        }
        if in_dq {
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_dq = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'-' if i == 0 || bytes[i - 1].is_ascii_whitespace() => {
                let rest = &lower[i..];
                let bound = |n: usize| rest.as_bytes().get(n).is_none_or(u8::is_ascii_whitespace);
                if rest.starts_with("-encodedcommand") {
                    return None;
                } else if rest.starts_with("-command") && bound(8) {
                    flag = Some((i, i + 8));
                    break;
                } else if rest.starts_with("-c") && bound(2) {
                    flag = Some((i, i + 2));
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let (flag_start, flag_end) = flag?;
    let mut p = flag_end;
    while p < bytes.len() && bytes[p].is_ascii_whitespace() {
        p += 1;
    }
    if p >= bytes.len() {
        return None;
    }
    let script: String;
    let trailing: &str;
    if bytes[p] == b'"' {
        let mut q = p + 1;
        let mut out = String::new();
        let mut closed = false;
        while q < bytes.len() {
            match bytes[q] {
                b'\\'
                    if q + 1 < bytes.len()
                        && matches!(bytes[q + 1], b'"' | b'\\' | b'$' | b'`') =>
                {
                    out.push(bytes[q + 1] as char);
                    q += 2;
                }
                b'"' => {
                    closed = true;
                    q += 1;
                    break;
                }
                _ => {
                    // Preserve multi-byte UTF-8 characters by slicing chars safely.
                    let ch = seg[q..].chars().next()?;
                    out.push(ch);
                    q += ch.len_utf8();
                }
            }
        }
        if !closed {
            return None;
        }
        script = out;
        trailing = &seg[q..];
    } else if bytes[p] == b'\'' {
        let rest = &seg[p + 1..];
        let end = rest.find('\'')?;
        script = rest[..end].to_string();
        trailing = &rest[end + 1..];
    } else {
        let raw = &seg[p..];
        let trimmed = raw.trim_end();
        script = trimmed.to_string();
        trailing = &raw[trimmed.len()..];
    }
    if script.trim().is_empty() {
        return None;
    }
    let mut utf16 = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    let b64 = b64_encode(&utf16);
    let prefix = seg[..flag_start].trim_end();
    Some(format!("{prefix} -EncodedCommand {b64}{trailing}"))
}

/// Rewrites `powershell`/`pwsh` invocations inside a shell command when Git
/// Bash is the shell, preserving surrounding `&&`, pipes and redirects. Returns
/// `None` when there is nothing to rewrite.
pub(crate) fn rewrite_powershell_for_bash(cmd: &str) -> Option<String> {
    let low = cmd.to_ascii_lowercase();
    if !low.contains("powershell") && !low.contains("pwsh") {
        return None;
    }
    let bytes = cmd.as_bytes();
    let mut out = String::with_capacity(cmd.len() + 96);
    let mut copied = 0usize;
    let mut changed = false;
    let mut i = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq {
            if c == b'\'' {
                in_sq = false;
            }
            i += 1;
            continue;
        }
        if in_dq {
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_dq = false;
            }
            i += 1;
            continue;
        }
        if c == b'\'' {
            in_sq = true;
            i += 1;
            continue;
        }
        if c == b'"' {
            in_dq = true;
            i += 1;
            continue;
        }
        let boundary = i == 0
            || matches!(
                bytes[i - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b'&' | b';' | b'|' | b'('
            );
        if boundary {
            let rest = &cmd[i..];
            let rlow = rest.to_ascii_lowercase();
            let prog = ["powershell.exe", "powershell", "pwsh.exe", "pwsh"]
                .into_iter()
                .find(|name| {
                    rlow.starts_with(name)
                        && rest
                            .as_bytes()
                            .get(name.len())
                            .is_none_or(u8::is_ascii_whitespace)
                });
            if let Some(name) = prog {
                // End of this simple command segment (outside quotes).
                let mut j = i + name.len();
                let mut sq = false;
                let mut dq = false;
                while j < bytes.len() {
                    let ch = bytes[j];
                    if sq {
                        if ch == b'\'' {
                            sq = false;
                        }
                        j += 1;
                        continue;
                    }
                    if dq {
                        if ch == b'\\' && j + 1 < bytes.len() {
                            j += 2;
                            continue;
                        }
                        if ch == b'"' {
                            dq = false;
                        }
                        j += 1;
                        continue;
                    }
                    match ch {
                        b'\'' => sq = true,
                        b'"' => dq = true,
                        b'&' | b';' | b'|' | b'\n' | b'\r' => break,
                        _ => {}
                    }
                    j += 1;
                }
                let seg = &cmd[i..j];
                if let Some(rewritten) = rewrite_powershell_segment(seg) {
                    out.push_str(&cmd[copied..i]);
                    out.push_str(&rewritten);
                    copied = j;
                    changed = true;
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    if !changed {
        return None;
    }
    out.push_str(&cmd[copied..]);
    Some(out)
}

/// The platform shell: `cmd /C` on Windows, `sh -c` elsewhere.
///
/// The folder of programs that ship with the app (`bundled-tools`) is put at
/// the end of `PATH` for this child only, so a skill that says
/// `agent-desktop snapshot ...` works without the person installing anything
/// or the user's own `PATH` changing. A program of the same name already on
/// `PATH` wins.
pub fn shell_command(cmd: &str) -> Command {
    let bash = zerith_core::shellparse::windows_bash();
    let rewritten = if bash.is_some() {
        rewrite_powershell_for_bash(cmd)
    } else {
        None
    };
    let effective = rewritten.as_deref().unwrap_or(cmd);
    let mut c = if let Some(bash) = bash {
        // Git Bash: `$HOME`, `&&`, `grep`, quotes as a developer writes them.
        let mut c = Command::new(bash);
        c.arg("-c").arg(effective);
        c
    } else if cfg!(windows) {
        let mut c = Command::new("cmd");
        // Through `.arg`, Rust escapes the quotes as `\"`, which cmd does not
        // understand: `git commit -m "msg"` and every path with a space broke.
        // `raw_arg` hands cmd the line the person would have typed.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.raw_arg(format!("/S /C \"{cmd}\""));
        }
        #[cfg(not(windows))]
        {
            c.arg("/C").arg(cmd);
        }
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(cmd);
        c
    };
    if let Some(dir) = zerith_core::Paths::resolve().bundled_tools() {
        c.env("PATH", path_with(std::env::var_os("PATH"), &dir));
    }
    // `$ZERITH_CLI`: the CLI of this very install (bundled-tools, or the
    // running binary when it is the CLI). An older `zerith` elsewhere on
    // PATH would lack `config set` and friends; a skill calls this one.
    if let Some(cli) = own_cli() {
        c.env("ZERITH_CLI", cli);
    }
    // Output goes to a model and a <pre>, not a terminal: color codes are noise.
    // Unbuffered UTF-8 Python + non-interactive git/pip prevent silent 8 KB
    // pipe buffering, CP1252 crashes on Windows, and hidden terminal prompts.
    c.env("NO_COLOR", "1")
        .env("CARGO_TERM_COLOR", "never")
        .env("FORCE_COLOR", "0")
        .env("PYTHONUNBUFFERED", "1")
        .env("PYTHONUTF8", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("PIP_NO_INPUT", "1");
    c
}

/// The `zerith` CLI that belongs to this process: the running binary when
/// it is the CLI itself, else `zerith(.exe)` in `bundled-tools` beside the
/// app. `None` when neither exists (a dev run of the desktop).
fn own_cli() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let name = exe.file_stem()?.to_string_lossy().to_ascii_lowercase();
    if name == "zerith" {
        return Some(exe);
    }
    let file = if cfg!(windows) {
        "zerith.exe"
    } else {
        "zerith"
    };
    zerith_core::Paths::resolve()
        .bundled_tools()
        .map(|d| d.join(file))
        .filter(|p| p.is_file())
}

/// `existing` with `dir` appended (the platform separator), unless present.
fn path_with(existing: Option<std::ffi::OsString>, dir: &std::path::Path) -> std::ffi::OsString {
    let mut parts: Vec<std::path::PathBuf> = existing
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if !parts.iter().any(|p| p == dir) {
        parts.push(dir.to_path_buf());
    }
    std::env::join_paths(parts).unwrap_or_default()
}

fn shell(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    shell_exec(args, ctx, exec, true)
}

/// Runs a foreground shell command without triggering `before_shell` workspace
/// snapshots (used by `diagnostics` for read-only checkers like `cargo check`
/// and by an edit's `verify_cmd`). These callers need the command's verdict,
/// so one that runs past its timeout is stopped, never kept as a job.
pub(crate) fn shell_without_snapshot(
    args: &Value,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<String> {
    shell_exec(args, ctx, exec, false)
}

/// Runs the optional inline `verify_cmd` of an edit tool and returns the note
/// appended to its result (empty when there is no command).
pub(crate) fn verify_note(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> String {
    let Some(cmd) = args["verify_cmd"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return String::new();
    };
    let timeout_secs = args["verify_timeout_secs"]
        .as_u64()
        .unwrap_or(30)
        .clamp(5, 120);
    let verdict = ctx
        .policy
        .check_tool("shell", &zerith_security::Action::Shell(cmd.to_string()));
    if verdict != zerith_security::Verdict::Allow {
        return format!(
            "\n\n[verificação: `{cmd}` não executado — política exige aprovação para shell]"
        );
    }
    let shell_args = serde_json::json!({
        "command": cmd,
        "timeout_secs": timeout_secs,
    });
    match shell_without_snapshot(&shell_args, ctx, exec) {
        Ok(out) => {
            let trimmed: String = out.chars().take(4_000).collect();
            format!("\n\n[verificação: {cmd} (exit 0)]\n{trimmed}")
        }
        Err(ToolError::Failed(err_out)) => {
            let exit_line = err_out
                .lines()
                .next()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .unwrap_or("exit 1");
            let trimmed: String = err_out.chars().take(4_000).collect();
            format!("\n\n[verificação: {cmd} ({exit_line})]\n{trimmed}")
        }
        Err(e) => format!("\n\n[verificação: {cmd} (erro)]\n{e}"),
    }
}

/// The inventory devices a hand-made `ssh`/`plink` in `cmd` points at (the
/// target or a `-J` jump, by host or name). A note, not a block: net_connect
/// already builds the jump, the legacy options and sends the vault password,
/// where a hand-made one took 66-78 s a call and a fresh tunnel each time.
pub fn inventory_ssh_hint(cmd: &str, workspace: &std::path::Path) -> Option<String> {
    inventory_ssh_hint_at(cmd, workspace, &zerith_core::Paths::resolve().root)
}

fn inventory_ssh_hint_at(
    cmd: &str,
    workspace: &std::path::Path,
    root: &std::path::Path,
) -> Option<String> {
    let low = cmd.to_ascii_lowercase();
    // A shell `ssh`/`plink`, or a Python script logging in itself
    // (paramiko, netmiko, telnetlib, pexpect).
    let logs_in = [
        "ssh ",
        "plink ",
        "paramiko",
        "netmiko",
        "telnetlib",
        "pexpect",
    ]
    .iter()
    .any(|w| low.contains(w));
    if !logs_in {
        return None;
    }
    let devices = crate::network::load_inventory(workspace, Some(root)).ok()?;
    let hit_word = |w: &str| {
        // `user@host`, `host`, `-J user@host`, `host:port`.
        let host = w.rsplit('@').next().unwrap_or(w);
        let host = host
            .split(':')
            .next()
            .unwrap_or(host)
            .trim_matches(['"', '\'']);
        devices
            .iter()
            .find(|d| !d.host.is_empty() && (d.host == host || d.name.eq_ignore_ascii_case(host)))
    };
    // Quotes and call punctuation split too: `connect("10.0.0.1", ...)`.
    let hits: Vec<String> = cmd
        .split(|c: char| c.is_whitespace() || ",()[]{}=\"'".contains(c))
        .filter_map(hit_word)
        .filter(|d| !matches!(d.vendor, crate::network::Vendor::Generic) || d.jump_host.is_some())
        .map(|d| match &d.client {
            Some(c) => format!("{c}/{}", d.name),
            None => d.name.clone(),
        })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    (!hits.is_empty()).then(|| {
        format!(
            "[nota: {} está no inventário. `net_connect` + `terminal_batch` já montam o salto, as opções de SSH legado e enviam a senha do cofre, sem túnel nem script à mão.]",
            hits.join(", ")
        )
    })
}

/// The question a command's output ends on, when it waits for a human:
/// a password or passphrase prompt, a y/n confirm, plink's host-key cache
/// question. Only the last non-empty line counts: a question earlier in
/// the output was already answered.
fn waiting_for_answer(output: &str) -> Option<String> {
    let last = output.lines().rev().find(|l| !l.trim().is_empty())?.trim();
    let low = last.to_ascii_lowercase();
    let asks = low.ends_with("password:")
        || low.ends_with("password: ")
        || low.ends_with("'s password:")
        || low.ends_with("passphrase:")
        || low.ends_with("passphrase for key")
        || low.contains("(y/n)")
        || low.contains("[y/n]")
        || low.contains("(yes/no)")
        || low.contains("(yes/no/[fingerprint])")
        || low.contains("store key in cache?")
        || low.ends_with("senha:");
    asks.then(|| last.chars().take(120).collect())
}

/// A shell that waits in a loop (`for i in $(seq ..); do ...; sleep`,
/// `while ...; sleep`): the turn sits on it. A background job and its
/// completion notice do the waiting instead.
fn wait_loop_hint(cmd: &str) -> Option<&'static str> {
    let low = cmd.to_ascii_lowercase();
    let looped = low.contains("for ") && low.contains("seq") || low.contains("while ");
    (looped && low.contains("sleep ")).then_some(
        "[nota: espera em loop prende o turno. Para aguardar um processo, rode-o com `run_in_background: true` e siga trabalhando: o aviso de término chega sozinho.]",
    )
}

/// A recursive search by hand (`grep -r`, `find` with no `-maxdepth`,
/// `findstr /s`, `dir /s`): it reads every file, binaries and backup stores
/// included, where the `grep`/`glob` tools skip what .gitignore and the
/// build folders hide and run ripgrep in parallel. A `grep -ril` over the
/// home folder hit the 60 s timeout.
fn recursive_search_hint(cmd: &str) -> Option<&'static str> {
    let low = cmd.to_ascii_lowercase();
    let segs = low
        .split(['|', ';', '\n'])
        .flat_map(|s| s.split("&&"))
        .map(str::trim);
    let hit = segs.into_iter().any(|s| {
        let mut w = s.split_whitespace();
        let first = w.next().unwrap_or("");
        let rest: Vec<&str> = w.collect();
        let flag = |f: char| {
            rest.iter()
                .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(f))
        };
        match first {
            "grep" | "egrep" | "fgrep" => flag('r') || flag('R') || rest.contains(&"--recursive"),
            "find" => !rest.contains(&"-maxdepth"),
            "findstr" | "dir" => rest.contains(&"/s"),
            _ => false,
        }
    });
    hit.then_some(
        "[nota: busca recursiva pelo shell lê tudo, binários e backups inclusive. A ferramenta `grep` (conteúdo) e a `glob` (nomes) pulam .gitignore e pastas de build e usam o ripgrep em paralelo: prefira-as.]",
    )
}

/// A script written only to query a local SQLite file: 453 of 461 in a week
/// just read, at some 700 characters each.
fn sqlite_script_hint(cmd: &str) -> Option<&'static str> {
    let low = cmd.to_ascii_lowercase();
    let queries = low.contains("import sqlite3") || low.trim_start().starts_with("sqlite3 ");
    let writes = [
        "insert ", "update ", "delete ", "create ", "drop ", "alter ",
    ]
    .iter()
    .any(|w| low.contains(w));
    (queries && !writes && !low.contains("ssh ") && low.contains("select ")).then_some(
        "[nota: para consultar um banco SQLite deste computador, `read_file` com `path` e `sql` devolve as linhas direto, sem script.]",
    )
}

/// `user@host` or `host` a hand-made `ssh`/`plink` logs in to, first one.
fn ssh_target(cmd: &str) -> Option<String> {
    let words: Vec<&str> = cmd.split_whitespace().collect();
    let at = words
        .iter()
        .position(|w| matches!(*w, "ssh" | "plink" | "plink.exe" | "ssh.exe"))?;
    // Options that take a value: their value is not the target.
    const WITH_VALUE: &[&str] = &[
        "-i", "-p", "-P", "-o", "-l", "-J", "-F", "-L", "-R", "-D", "-W", "-pw", "-b", "-c", "-m",
    ];
    let mut skip = false;
    for w in &words[at + 1..] {
        if skip {
            skip = false;
            continue;
        }
        if WITH_VALUE.contains(w) {
            skip = true;
            continue;
        }
        if w.starts_with('-') {
            continue;
        }
        let host = w.trim_matches(['"', '\'']);
        return (!host.is_empty()).then(|| host.to_ascii_lowercase());
    }
    None
}

/// The same host reached again by a hand-made `ssh` in this session: each
/// call paid a fresh login (66-84 s apiece, once 618 s, to one VPS that ran
/// scripts against a Cisco). From the second time on, point at a kept
/// session or a background job. Counted per session, in the process.
fn repeated_ssh_hint(cmd: &str, session: Option<&str>) -> Option<String> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static SEEN: Mutex<Option<HashMap<(String, String), u32>>> = Mutex::new(None);
    let host = ssh_target(cmd)?;
    let key = (session.unwrap_or("").to_string(), host.clone());
    let n = {
        let mut g = SEEN.lock().ok()?;
        let n = g.get_or_insert_with(HashMap::new).entry(key).or_insert(0);
        *n += 1;
        *n
    };
    (n >= 2).then(|| {
        format!(
            "[nota: {n}º ssh a `{host}` nesta sessão, cada um com login novo. Para um equipamento, `net_connect` mantém a sessão aberta e a reaproveita (cadastre o host, ou ele como `jump_host`, em net_inventory). Para ler ou alterar o código de um projeto nesse servidor, `remote_project` traz uma cópia para cá. Para um script longo, use `run_in_background: true`.]"
        )
    })
}

/// A GUI toolkit touched from a worker thread: Tkinter's `main thread is
/// not in main loop` / `Calling Tcl from different apartment`, Qt's
/// `QObject::setParent: Cannot set parent, new parent is in a different
/// thread` and its siblings. It fails one run and passes the next, so a
/// rerun looks like progress: in the Parks ONT app session the same test
/// suite ran six more times, 150 s each. The fix is in the design, not in
/// the retry.
fn gui_thread_hint(output: &str) -> Option<&'static str> {
    let low = output.to_ascii_lowercase();
    let tk = low.contains("main thread is not in main loop")
        || low.contains("calling tcl from different apartment")
        || low.contains("tcl_asyncdelete")
        || low.contains("async handler deleted by the wrong thread");
    let qt = low.contains("in a different thread")
        && (low.contains("qobject") || low.contains("qwidget") || low.contains("qt"))
        || low.contains("cannot create children for a parent that is in a different thread")
        || low.contains("widgets must be created in the gui thread");
    (tk || qt).then_some(
        "[note: a GUI toolkit was touched from a worker thread (Tkinter and Qt allow it only from the main thread). This fails at random, so rerunning the same test proves nothing. Fix the design: workers put results on a queue (queue.Queue) and the main thread applies them (Tkinter `root.after(100, poll)`, Qt a signal/slot or QMetaObject.invokeMethod); test the logic without opening a window.]",
    )
}

/// A foreground command that held the turn for over a minute (builds, SSH
/// jobs, toolchain downloads ran 2-10 min): the turn could not answer or
/// steer meanwhile, and most stopped turns stopped on one of these.
/// A shell driving a browser by hand: `chrome.exe --headless`, a
/// `--remote-debugging-port`, a Python/Node CDP or Playwright script. In THE
/// One chat's children did this 86 times (15 min of their time, two timed out)
/// while the `browser` tool does the same in one call.
fn hand_browser_hint(cmd: &str) -> Option<&'static str> {
    let low = cmd.to_ascii_lowercase();
    let hit = [
        "chrome.exe",
        "msedge.exe",
        "--remote-debugging-port",
        "--headless",
        "/json/list",
        "/json/version",
        "devtools/page",
        "playwright",
        "puppeteer",
        "websockets.sync",
        "cdp_",
        "cdp.py",
    ]
    .iter()
    .any(|w| low.contains(w));
    hit.then_some(
        "[note: use the `browser` tool for pages and web apps (localhost included): navigate, snapshot, click, type, eval, screenshot in one call each, on the Obscura engine with no Chrome. Do not drive Chrome or CDP from the shell.]",
    )
}

fn slow_foreground_hint(elapsed: Duration) -> Option<&'static str> {
    (elapsed >= Duration::from_secs(60)).then_some(
        "[note: this command held the turn for over a minute. Next time run long builds, test suites, downloads or remote jobs with run_in_background: true; the job reports by itself when it ends and the turn stays free to do other work.]",
    )
}

/// What the model reads when its command outlived `timeout_secs` and became
/// a job instead of being killed.
fn adopted_note(id: &str, secs: u64, stdout: &str, stderr: &str) -> String {
    format!(
        "{id} continua em segundo plano: passou de {secs}s ainda rodando e NÃO foi encerrado. Quando terminar chega sozinho um aviso [Job {id}: ...] com o código de saída e as últimas linhas: siga com outra parte ou espere o aviso, sem rodar o mesmo comando de novo. Saída nova: process action=output id={id}; se travou: process action=kill id={id}.\n--- stdout (até agora)\n{stdout}\n--- stderr (até agora)\n{stderr}"
    )
}

/// A GUI test (`python -m unittest tests.test_app`): one that outlives its
/// timeout is usually stuck on its window, so it is stopped, not kept.
fn is_gui_test(cmd: &str) -> bool {
    let low = cmd.to_ascii_lowercase();
    ["unittest", "pytest", "test_app", "test_gui", "test_ui"]
        .iter()
        .any(|w| low.contains(w))
        && ["tkinter", "tk", "gui", "app", "qt", "pyside", "ui"]
            .iter()
            .any(|w| low.contains(w))
}

/// A GUI test run with a long timeout (`timeout 250 python -m unittest
/// tests.test_app`): in the Parks session these runs took 76-300 s each
/// and decided most of the 48 minutes. Long waits in a GUI test mean the
/// logic is being driven through the window.
fn slow_gui_test_hint(cmd: &str, elapsed: Duration) -> Option<&'static str> {
    (is_gui_test(cmd) && elapsed >= Duration::from_secs(60)).then_some(
        "[note: this GUI test took over a minute. Split the app: the logic (parsing, the device session, the plan) in a module tested without a window, in seconds; the window test only checks the wiring, with the device faked and short waits. Rerunning a slow GUI suite costs a minute every time.]",
    )
}

fn looks_like_detached_launch(cmd: &str) -> bool {
    cmd.split("&&")
        .flat_map(|s| s.split("||"))
        .flat_map(|s| s.split([';', '\n']))
        .any(|seg| {
            let s = seg.trim_start().to_ascii_lowercase();
            s.starts_with("start ")
                || s.starts_with("start\t")
                || s.starts_with("cmd /c start")
                || s.starts_with("cmd.exe /c start")
                || s.starts_with("start-process ")
                || s.starts_with("pythonw ")
                || s.starts_with("pythonw.exe ")
                || s.starts_with("nohup ")
        })
}

/// Marks a `shell` result whose command was started as a window app.
pub const GUI_ROUTED_MARK: &str = "[app com janela]";

/// A command that opens an app window: `tauri dev` (via npm/npx/cargo),
/// `wails dev`, `electron .`, `start <x>.exe`, or the exe a GUI project
/// built (`src-tauri\target\release\app.exe`). Under the shell's sandbox job
/// its UI limits keep WebView2 from starting: a black or missing window.
pub(crate) fn is_gui_launch(cmd: &str, dir: &std::path::Path) -> bool {
    let low = cmd.to_ascii_lowercase().replace('\\', "/");
    if [
        "tauri dev",
        "tauri:dev",
        "wails dev",
        "electron .",
        "electron-forge start",
    ]
    .iter()
    .any(|p| low.contains(p))
    {
        return true;
    }
    let gui_project = [Some(dir), dir.parent()].into_iter().flatten().any(|d| {
        d.join("src-tauri").is_dir()
            || d.join("tauri.conf.json").is_file()
            || d.join("wails.json").is_file()
    });
    low.split(['&', '|', ';', '\n']).any(|seg| {
        let s = seg.trim();
        let s = s.strip_prefix("call ").unwrap_or(s).trim_start();
        if let Some(rest) = s.strip_prefix("start ") {
            return rest.contains(".exe");
        }
        let first = s
            .strip_prefix('"')
            .and_then(|r| r.split('"').next())
            .or_else(|| s.split_whitespace().next())
            .unwrap_or("");
        gui_project
            && first.ends_with(".exe")
            && ["target/debug/", "target/release/", "dist/", "build/"]
                .iter()
                .any(|d| first.contains(d))
    })
}

/// `tool_call`: the model's own `shell` call (snapshot first; past the
/// timeout the command becomes a job). Internal checks pass `false`.
fn shell_exec(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>, tool_call: bool) -> Result<String> {
    let snapshot = tool_call;
    let cmd = str_arg(args, "command")?;
    let dir = shell_dir(args, ctx)?;
    if snapshot {
        // Before either branch: a background job mutates the workspace too.
        exec.host.before_shell_in(cmd, &dir, ctx.workspace);
    }
    // A window app goes where `desktop_inspect launch` puts it: a tracked,
    // kill-on-close job without the UI limits. The command already passed
    // the same policy and approval as any shell command.
    if cfg!(windows) && is_gui_launch(cmd, &dir) {
        let id = exec
            .host
            .jobs()
            .start_gui(cmd, &dir, ctx.policy, exec.host.session())?;
        let id = id.split_whitespace().next().unwrap_or("job").to_string();
        return Ok(format!(
            "{GUI_ROUTED_MARK} {id} iniciado com janela (fora do limite de interface do sandbox, para o WebView2 abrir). Veja com desktop_inspect action=windows/screenshot; saída: process action=output id={id}; fechar: process action=kill id={id} ou desktop_inspect action=close."
        ));
    }
    if args["run_in_background"].as_bool().unwrap_or(false) {
        return crate::jobs::start(args, &dir, ctx.policy, exec.host);
    }
    let secs = args["timeout_secs"].as_u64().unwrap_or(120).clamp(1, 600);
    let deadline = exec
        .deadline
        .min(std::time::Instant::now() + Duration::from_secs(secs));
    let jail = zerith_security::jail::Jail::for_policy(ctx.policy);
    // Wrap BEFORE configuring stdio: on macOS `sandbox_exec` creates a fresh
    // `Command`, so stdio set earlier would be dropped.
    let mut command = shell_command(cmd);
    command.current_dir(&dir);
    let mut command = jail.wrap(command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The jail attaches the process to a Job Object on Windows (kill-on-close,
    // process and memory caps) and wraps it in `sandbox-exec` on macOS. It
    // fails closed: no jail, no process. What it does and does not confine is
    // in `zerith policy` and `docs/sandbox.md`.
    let mut jailed = jail.spawn_wrapped(command)?;
    let started = std::time::Instant::now();
    let last_activity_ms = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let pipes_done = std::sync::Arc::new((std::sync::Mutex::new(0u8), std::sync::Condvar::new()));
    let wait_pipes_done = |gate: &std::sync::Arc<(std::sync::Mutex<u8>, std::sync::Condvar)>,
                           max_wait: Duration|
     -> bool {
        let deadline = std::time::Instant::now() + max_wait;
        let mut g = gate.0.lock().unwrap_or_else(|e| e.into_inner());
        while *g < 2 {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return false;
            }
            let (next, res) = gate
                .1
                .wait_timeout(g, rem)
                .unwrap_or_else(|e| e.into_inner());
            g = next;
            if *g < 2 && res.timed_out() {
                return false;
            }
        }
        true
    };
    // Pipes are drained on threads: a child that fills a pipe buffer would
    // otherwise block forever while we wait for it to exit.
    let drain =
        |r: Option<Box<dyn Read + Send>>,
         sink: crate::EventSink,
         all_done: std::sync::Arc<(std::sync::Mutex<u8>, std::sync::Condvar)>| {
            let buf = std::sync::Arc::new(std::sync::Mutex::new(Capture::default()));
            let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let handoff = crate::jobs::Handoff::default();
            let (fill, finished, activity) = (buf.clone(), done.clone(), last_activity_ms.clone());
            let forward = handoff.clone();
            let handle = std::thread::spawn(move || {
                let mut chunk = [0u8; 8192];
                let mut pending = Vec::new();
                let mut last_emit = std::time::Instant::now();
                if let Some(mut r) = r {
                    while let Ok(n) = r.read(&mut chunk) {
                        if n == 0 {
                            break;
                        }
                        activity.store(
                            started.elapsed().as_millis() as u64,
                            std::sync::atomic::Ordering::Relaxed,
                        );
                        {
                            // Forwarded under the capture lock: see `Handoff`.
                            let mut cap = fill.lock().unwrap_or_else(|e| e.into_inner());
                            cap.push(&chunk[..n]);
                            forward.push(&decode(&chunk[..n]));
                        }
                        if pending.len() < 1024 {
                            let take = (1024 - pending.len()).min(n);
                            pending.extend_from_slice(&chunk[..take]);
                        }
                        if last_emit.elapsed() >= Duration::from_millis(250) && !pending.is_empty()
                        {
                            sink.push(crate::HostEvent::ToolProgress {
                                tool: "shell".into(),
                                chunk: decode(&pending),
                            });
                            pending.clear();
                            last_emit = std::time::Instant::now();
                        }
                    }
                }
                if !pending.is_empty() {
                    sink.push(crate::HostEvent::ToolProgress {
                        tool: "shell".into(),
                        chunk: decode(&pending),
                    });
                }
                finished.store(true, std::sync::atomic::Ordering::SeqCst);
                let (lock, cvar) = &*all_done;
                let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
                *count = count.saturating_add(1);
                cvar.notify_all();
            });
            (buf, done, handle, handoff)
        };
    let sink = exec.host.sink();
    let (out, out_done, out_reader, out_handoff) = drain(
        jailed.child.stdout.take().map(|s| Box::new(s) as _),
        sink.clone(),
        pipes_done.clone(),
    );
    let (err, err_done, err_reader, err_handoff) = drain(
        jailed.child.stderr.take().map(|s| Box::new(s) as _),
        sink.clone(),
        pipes_done.clone(),
    );
    let mut readers = Some(vec![
        (out_done.clone(), out_reader),
        (err_done.clone(), err_reader),
    ]);
    let text_of = |b: &std::sync::Arc<std::sync::Mutex<Capture>>| {
        decode(&b.lock().unwrap_or_else(|e| e.into_inner()).bytes())
    };
    let tail_text_of = |b: &std::sync::Arc<std::sync::Mutex<Capture>>| {
        let guard = b.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = guard.bytes();
        let start = bytes.len().saturating_sub(2048);
        decode(&bytes[start..])
    };
    let mut last_heartbeat = started;
    let mut last_modal_check = started;
    let mut modal_seen: Option<std::time::Instant> = None;
    let mut prompt_checked_io: Option<u64> = None;
    let has_tail_or_head_pipe = cmd.contains("| tail")
        || cmd.contains("| head")
        || cmd.contains("|tail")
        || cmd.contains("|head");
    let status = loop {
        if let Some(s) = jailed.child.try_wait()? {
            break s;
        }
        let now = std::time::Instant::now();
        let stop = if exec.cancel.is_cancelled() {
            Some(ToolError::Cancelled)
        } else if now >= deadline {
            Some(ToolError::Timeout(Duration::from_secs(secs)))
        } else {
            None
        };
        if let Some(e) = stop {
            // Past its timeout, a command that is not a hung GUI test keeps
            // running as a job: a build or a suite that needed one more minute
            // used to start over from zero.
            if tool_call && matches!(e, ToolError::Timeout(_)) && !is_gui_test(cmd) {
                let (o, r) = (
                    out.lock().unwrap_or_else(|e| e.into_inner()),
                    err.lock().unwrap_or_else(|e| e.into_inner()),
                );
                let (so, se) = (decode(&o.bytes()), decode(&r.bytes()));
                if gui_thread_hint(&format!("{so}\n{se}")).is_none() {
                    let already = format!("{so}{se}");
                    match exec.host.jobs().adopt(
                        cmd,
                        jailed,
                        exec.host.session(),
                        &already,
                        readers.take().unwrap_or_default(),
                        &[&out_handoff, &err_handoff],
                    ) {
                        Ok(id) => {
                            drop((o, r));
                            return Ok(adopted_note(&id, secs, &so, &se));
                        }
                        Err(back) => jailed = back,
                    }
                }
            }
            jailed.kill_tree();
            // The pipe may still hold what the command printed before it was
            // stopped; wait briefly via Condvar for EOF instead of an
            // unconditional sleep.
            let _ = wait_pipes_done(&pipes_done, Duration::from_millis(150));
            return Err(match e {
                ToolError::Timeout(d) => {
                    let (o, e) = (text_of(&out), text_of(&err));
                    let mut msg = format!(
                        "tempo esgotado após {}s: o comando e o que ele iniciou foram encerrados.\nDICA: Se o comando abre uma janela gráfica (GUI) ou servidor contínuo, NÃO repita em primeiro plano — execute UMA ÚNICA VEZ com run_in_background: true. Se for um teste de GUI (ex.: Tkinter/PyQt), verifique diálogos modais bloqueantes (como messagebox.showerror) e remova pipes como `| tail` para enxergar onde travou.\n--- stdout (parcial)\n{o}\n--- stderr (parcial)\n{e}",
                        d.as_secs()
                    );
                    // A GUI test that hung is the slow-test case at its worst
                    // (the Parks suite once sat 300 s on the timeout).
                    for hint in [
                        gui_thread_hint(&format!("{o}\n{e}")),
                        slow_gui_test_hint(cmd, started.elapsed()),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        msg.push('\n');
                        msg.push_str(hint);
                    }
                    ToolError::Failed(msg)
                }
                other => other,
            });
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let last_io_ms = last_activity_ms.load(std::sync::atomic::Ordering::Relaxed);
        let silent_ms = elapsed_ms.saturating_sub(last_io_ms);

        // Detect blocking Win32 modal dialogs (#32770: MessageBox, tkinter.messagebox,
        // QMessageBox, file dialogs) held open by a foreground command waiting for a
        // human click. Require ~1.5s persistence to ignore any transient popup.
        if silent_ms >= 2_000 && last_modal_check.elapsed() >= Duration::from_millis(750) {
            last_modal_check = now;
            if let Some((title, body)) = jailed.blocking_modal_dialog() {
                match modal_seen {
                    Some(since) if since.elapsed() >= Duration::from_millis(1_500) => {
                        jailed.kill_tree();
                        let _ = wait_pipes_done(&pipes_done, Duration::from_millis(150));
                        let shown_title = if title.is_empty() {
                            "sem título"
                        } else {
                            title.as_str()
                        };
                        let shown_body = if body.is_empty() {
                            "(sem texto visível)".to_string()
                        } else {
                            body
                        };
                        return Err(ToolError::Failed(format!(
                            "bloqueado após {}s esperando clique humano na caixa de diálogo modal (\"{shown_title}\"): {shown_body}\nO comando e seus processos filhos foram encerrados automaticamente.\nDICA: Em testes automatizados de GUI (Tkinter/PyQt/WinForms), mocke diálogos modais (ex.: messagebox.showerror/showwarning/askyesno) e remova pipes como `| tail` para enxergar a saída completa. Se quiser abrir a janela real para o usuário interagir, execute com run_in_background: true.\n--- stdout (parcial)\n{}\n--- stderr (parcial)\n{}",
                            elapsed_ms / 1000,
                            text_of(&out),
                            text_of(&err)
                        )));
                    }
                    None => {
                        modal_seen = Some(now);
                    }
                    _ => {}
                }
            } else {
                modal_seen = None;
            }
        }

        // A foreground command stopped on a question nobody will answer
        // (plink's host-key "Store key in cache? (y/n)", a password prompt,
        // a "[Y/n]" confirm): said after 3 s of quiet instead of at the
        // 60 s timeout. Check once per silence window using only the tail bytes.
        if silent_ms >= 3_000 && prompt_checked_io != Some(last_io_ms) {
            prompt_checked_io = Some(last_io_ms);
            let tail = format!("{}{}", tail_text_of(&out), tail_text_of(&err));
            if let Some(q) = waiting_for_answer(&tail) {
                jailed.kill_tree();
                let _ = wait_pipes_done(&pipes_done, Duration::from_millis(150));
                return Err(ToolError::Failed(format!(
                    "parado esperando resposta: o comando perguntou `{q}` e ninguém responde a um shell em primeiro plano. Foi encerrado após {}s.\nDICA: passe a resposta por opção (plink -batch -hostkey <fingerprint>, ssh -o BatchMode=yes, apt -y), ou para um equipamento use `net_connect` (responde a senha pelo cofre).\n--- stdout (parcial)\n{}\n--- stderr (parcial)\n{}",
                    elapsed_ms / 1000,
                    text_of(&out),
                    text_of(&err)
                )));
            }
        }

        // Emit a quiet heartbeat every 15s of silence so long/blocked commands
        // (e.g. GUI modal dialogs or `| tail` buffering stdout) never look frozen.
        if silent_ms >= 15_000 && last_heartbeat.elapsed() >= Duration::from_secs(15) {
            last_heartbeat = now;
            let hint = if has_tail_or_head_pipe {
                " — pipes como `| tail` seguram a saída até o fim"
            } else {
                ""
            };
            sink.push(crate::HostEvent::ToolProgress {
                tool: "shell".into(),
                chunk: format!(
                    "[executando há {}s sem nova saída{hint}…]\n",
                    elapsed_ms / 1000
                ),
            });
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // A detached grandchild (`start /b`, a dev server) keeps the pipes open
    // after the shell exits and `join()` used to wait for it forever. Wait via
    // Condvar for up to a short grace so fast commands return immediately on
    // EOF instead of polling, then stop any lingering tree: a background
    // process belongs to the jobs tool, not to this call.
    let killed_descendant = !wait_pipes_done(&pipes_done, Duration::from_secs(2));
    jailed.kill_tree();
    if killed_descendant {
        let _ = wait_pipes_done(&pipes_done, Duration::from_millis(100));
    }
    let stdout = text_of(&out);
    let stderr = text_of(&err);
    let code = status
        .code()
        .map(|c| c.to_string())
        .unwrap_or_else(|| "sinal".into());
    let mut text = format!("exit {code}\n");
    let note = status.code().and_then(|c| exit_note(cmd, c));
    let ok = status.success() || note.is_some_and(|(_, benign)| benign);
    if let Some((what, true)) = note {
        text.push_str(&format!("[{what}: não é falha]\n"));
    }
    // On failure stderr goes first: if the output is cut, the error survives.
    let mut parts = [("stdout", &stdout), ("stderr", &stderr)];
    if !ok {
        parts.swap(0, 1);
        // A full stdout made the model miss `exit 1` (ufw/nft/iptables
        // without root): the error lines and the root hint come first.
        // The first line stays `exit N` (verify::exit_of reads it).
        text.push_str("[o comando FALHOU]\n");
        if let Some((what, false)) = note {
            text.push_str(&format!("[{what}]\n"));
        }
        let errs = error_lines(&stderr, &stdout);
        if !errs.is_empty() {
            text.push_str(&format!("[erros]\n{}\n", errs.join("\n")));
        }
        if let Some(hint) = root_hint(cmd, &format!("{stderr}\n{stdout}")) {
            text.push_str(&hint);
            text.push('\n');
        }
        if let Some(hint) = memory_hint(&format!("{stderr}\n{stdout}")) {
            text.push_str(hint);
            text.push('\n');
        }
        if let Some(hint) = missing_tool_hint(&format!("{stderr}\n{stdout}")) {
            text.push_str(&hint);
            text.push('\n');
        }
    }
    for (name, body) in parts.iter().filter(|(_, b)| !b.is_empty()) {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!("--- {name}\n{body}"));
    }
    if status.success() && (killed_descendant || looks_like_detached_launch(cmd)) {
        text.push_str("\n[AVISO] O comando deixou ou tentou abrir um processo filho/janela em segundo plano, que foi ENCERRADO automaticamente ao fim do shell em primeiro plano. Para abrir janelas GUI ou servidores contínuos, execute o comando direto (sem `start`/`nohup`) UMA ÚNICA VEZ com `run_in_background: true`.");
    }
    // The inventory note is the more specific one: the repeat note only
    // when the host is not a device the inventory already knows.
    match inventory_ssh_hint(cmd, ctx.workspace) {
        Some(hint) => {
            text.push('\n');
            text.push_str(&hint);
        }
        None => {
            if let Some(hint) = repeated_ssh_hint(cmd, exec.host.session().as_deref()) {
                text.push('\n');
                text.push_str(&hint);
            }
        }
    }
    for hint in [
        wait_loop_hint(cmd),
        recursive_search_hint(cmd),
        hand_browser_hint(cmd),
        sqlite_script_hint(cmd),
        gui_thread_hint(&text),
        // The GUI note is the more specific one for the same slowness.
        slow_gui_test_hint(cmd, started.elapsed())
            .or_else(|| slow_foreground_hint(started.elapsed())),
    ]
    .into_iter()
    .flatten()
    {
        text.push('\n');
        text.push_str(hint);
    }
    if !zerith_core::shellparse::all_read_only(cmd) {
        let stale = exec.host.stale_read_paths(ctx.workspace);
        if !stale.is_empty() {
            text.push_str(&format!(
                "\n[arquivos já lidos que mudaram em disco — chame read_file antes de editar: {}]",
                stale.join(", ")
            ));
        }
    }
    if ok {
        Ok(text)
    } else {
        Err(ToolError::Failed(text))
    }
}

/// What a non-zero exit means when it is not an error, or names how the
/// process died: `(nota, benigno)`. Judged on the last command of the line,
/// the one whose status the shell returns. After Hermes
/// `_interpret_exit_code` / `_EXIT_CODE_SEMANTICS`
/// (tools/terminal_tool_result.py, MIT); no code copied.
fn exit_note(cmd: &str, code: i32) -> Option<(&'static str, bool)> {
    // `&&` splits, a lone `&` does not (`2>&1` is a redirection).
    let last = cmd
        .split("&&")
        .flat_map(|s| s.split(['|', ';', '\n']))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .last()?;
    let word = last
        .split_whitespace()
        .find(|w| !w.contains('=') || w.starts_with('-'))
        .unwrap_or_default();
    let prog = word
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(word)
        .trim_end_matches(".exe")
        .to_ascii_lowercase();
    match (prog.as_str(), code) {
        ("grep" | "egrep" | "fgrep" | "rg", 1) => Some(("sem ocorrências", true)),
        ("diff" | "cmp", 1) => Some(("arquivos diferem", true)),
        ("test" | "[" | "[[", 1) => Some(("condição falsa", true)),
        ("timeout", 124) => Some(("tempo esgotado (timeout)", false)),
        (_, 137) => Some(("morto (SIGKILL/OOM?)", false)),
        (_, 143) => Some(("terminado (SIGTERM)", false)),
        _ => None,
    }
}

/// One stream of a shell command, held to 8 MB: the first 4 MB and a rolling
/// last 4 MB. A runaway log used to keep only its start, so the end the model
/// needs (the failed-test list, the final error) was lost without a mark.
#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    dropped: usize,
}

const CAPTURE_HALF: usize = 4 * 1024 * 1024;

impl Capture {
    fn push(&mut self, mut data: &[u8]) {
        if self.head.len() < CAPTURE_HALF {
            let take = (CAPTURE_HALF - self.head.len()).min(data.len());
            self.head.extend_from_slice(&data[..take]);
            data = &data[take..];
        }
        self.tail.extend(data);
        let over = self.tail.len().saturating_sub(CAPTURE_HALF);
        if over > 0 {
            self.tail.drain(..over);
            self.dropped += over;
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = self.head.clone();
        if self.dropped > 0 {
            let mark = format!("\n[... {} bytes omitted ...]\n", self.dropped);
            out.extend_from_slice(mark.as_bytes());
        }
        out.extend(self.tail.iter());
        out
    }
}

/// A program or module that is not installed. In a real run the model spent 6
/// of 11 steps (each resending ~17k tokens) hunting pytest across every
/// Python on the machine. One line saying what is missing and what to do
/// next ends the search.
fn missing_tool_hint(output: &str) -> Option<String> {
    let low = output.to_ascii_lowercase();
    let module = low
        .split("no module named ")
        .nth(1)
        .map(|r| {
            r.trim_start_matches(['\'', '"'])
                .split(['\'', '"', ' ', '\n', '\r'])
                .next()
                .unwrap_or("")
                .to_string()
        })
        .filter(|m| !m.is_empty());
    if let Some(m) = module {
        return Some(format!(
            "[`{m}` is not installed for this Python. Do not search other interpreters: install it \
             (`python -m pip install {m}`, or `uv run --with {m} ...`) if the task allows, or work \
             without it (pytest: run the test functions directly with `python -c`)]"
        ));
    }
    let not_found = [
        ": command not found",
        "is not recognized as an internal or external command",
        "não é reconhecido como um comando interno",
    ]
    .iter()
    .any(|s| low.contains(s));
    not_found.then(|| {
        "[the program is not on PATH. Do not search the disk for it: install it if the task \
         allows, use an equivalent that is installed, or tell the user what is missing]"
            .to_string()
    })
}

/// Out-of-memory signs from rustc, MSVC link, node, the C++ runtime and Windows.
const OOM_SIGNS: [&str; 7] = [
    "memory allocation of",
    "out of memory",
    "heap out of memory",
    "lnk1102",
    "c1060",
    "std::bad_alloc",
    "0xc0000017",
];

/// A build that died for lack of memory: say the shell's own cap may be the
/// cause, so the model does not go debug the code.
fn memory_hint(output: &str) -> Option<&'static str> {
    let low = output.to_ascii_lowercase();
    OOM_SIGNS.iter().any(|s| low.contains(s)).then_some(
        "[out of memory: the shell sandbox caps the process tree (16 GB by default). \
         Lower the parallelism (`-j 2`, `CARGO_BUILD_JOBS=2`) or ask the user to raise \
         ZERITH_JAIL_MEMORY_GB (0 = no limit). This is not a bug in the code]",
    )
}

const ROOT_SIGNS: [&str; 7] = [
    "permission denied",
    "must be root",
    "need to be root",
    "operation not permitted",
    "can't initialize iptables",
    "you must be superuser",
    "are you root",
];

/// Up to 6 lines of a failed run that read like errors, stderr first.
fn error_lines(stderr: &str, stdout: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in stderr.lines().chain(stdout.lines()) {
        let low = l.to_ascii_lowercase();
        let hit = ROOT_SIGNS.iter().any(|s| low.contains(s))
            || [
                "error",
                "erro",
                "fatal",
                "failed",
                "falhou",
                "denied",
                "not found",
            ]
            .iter()
            .any(|s| low.contains(s));
        let line = l.trim().to_string();
        if hit && !line.is_empty() && !out.contains(&line) {
            out.push(line);
            if out.len() == 6 {
                break;
            }
        }
    }
    out
}

/// `sudo` in front of each command of a `;`/`&&`/`||` chain (not after a
/// pipe: only the left side reads the protected thing).
fn with_sudo(cmd: &str) -> String {
    let mut out = String::new();
    let mut rest = cmd.trim();
    loop {
        let cut = [";", "&&", "||"]
            .iter()
            .filter_map(|sep| rest.find(sep).map(|i| (i, sep.len())))
            .min();
        let (seg, tail) = match cut {
            Some((i, n)) => (&rest[..i], Some(&rest[i..i + n])),
            None => (rest, None),
        };
        let s = seg.trim();
        if !s.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            if !s.starts_with("sudo ") {
                out.push_str("sudo ");
            }
            out.push_str(s);
        }
        match (cut, tail) {
            (Some((i, n)), Some(sep)) => {
                out.push_str(&format!(" {sep}"));
                rest = &rest[i + n..];
            }
            _ => break,
        }
    }
    out.replace(" ;", ";")
}

/// A note for the model when a failure looks like missing root. For
/// `ssh host 'cmd'` the ready-to-paste `ssh -t host 'sudo cmd'` (`-t`: sudo
/// needs a terminal to ask for the password).
fn root_hint(cmd: &str, output: &str) -> Option<String> {
    let low = output.to_ascii_lowercase();
    if !ROOT_SIGNS.iter().any(|s| low.contains(s)) {
        return None;
    }
    let base = "[precisa de root: rode com sudo; se o sudo pedir senha, mostre o comando exato \
                ao usuário e peça para ele rodar]";
    let c = cmd.trim();
    let ready = match c.strip_prefix("ssh ") {
        Some(rest) => {
            let q = rest.find(['\'', '"'])?;
            let quote = &rest[q..=q];
            let end = rest[q + 1..].rfind(quote)? + q + 1;
            let host = rest[..q].trim();
            let host = if host.split_whitespace().any(|w| w == "-t") {
                host.to_string()
            } else {
                format!("-t {host}")
            };
            format!("ssh {host} {quote}{}{quote}", with_sudo(&rest[q + 1..end]))
        }
        None => with_sudo(c),
    };
    Some(format!("{base}\ncomando pronto: {ready}"))
}

fn memory(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    match args["action"].as_str().unwrap_or("") {
        "save" => memory_save(args, ctx, exec),
        "recall" => memory_recall(args, ctx),
        "update" => memory_update(args, ctx),
        "forget" => memory_forget(args, ctx),
        other => Err(ToolError::BadArguments(format!(
            "action precisa ser save, recall, update ou forget, não {other:?}"
        ))),
    }
}

fn memory_recall(args: &Value, ctx: &CallCtx<'_>) -> Result<String> {
    let query = args["query"].as_str().unwrap_or("*").trim();
    let (Some(mem), Some(scope)) = (ctx.memory, ctx.scope) else {
        return Err(ToolError::Denied("nenhuma memória configurada".into()));
    };
    let mut facts: Vec<zerith_memory::Fact> = if query.is_empty() || query == "*" {
        Vec::new()
    } else {
        mem.recall(scope, query, 12)
            .map_err(|e| ToolError::Failed(e.to_string()))?
            .into_iter()
            .map(|h| h.fact)
            .collect()
    };
    if facts.is_empty() {
        facts = mem
            .list(scope, 25)
            .map_err(|e| ToolError::Failed(e.to_string()))?
            .into_iter()
            .filter(|f| f.superseded_by.is_none())
            .collect();
    }
    if facts.is_empty() {
        return Ok("nenhum fato encontrado".into());
    }
    Ok(facts
        .iter()
        .map(|f| {
            format!(
                "[#{}] [{}] ({}) {}",
                f.id,
                f.confidence.as_str(),
                f.kind.as_str(),
                f.text
            )
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

fn memory_save(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let text = str_arg(args, "text")?.trim();
    if text.is_empty() {
        return Err(ToolError::BadArguments("text está vazio".into()));
    }
    let kind = match args["kind"].as_str().unwrap_or("fact") {
        k @ ("instruction" | "preference" | "fact" | "entity" | "decision" | "project") => {
            zerith_memory::FactKind::parse(k)
        }
        other => {
            return Err(ToolError::BadArguments(format!(
                "kind precisa ser instruction, preference, fact, entity, decision ou project, não {other}"
            )))
        }
    };
    let (Some(mem), Some(scope)) = (ctx.memory, ctx.scope) else {
        return Err(ToolError::Denied("memória desligada ou pausada".into()));
    };
    let session = exec.host.session();
    // The same switch automatic extraction obeys: paused, or a private session.
    if !mem
        .is_extraction_allowed(session.as_deref().unwrap_or(""))
        .unwrap_or(false)
    {
        return Err(ToolError::Denied(
            "a memória está pausada para esta sessão".into(),
        ));
    }
    let known = mem
        .list(scope, 2000)
        .map_err(|e| ToolError::Failed(e.to_string()))?;
    if let Some(existing) = known
        .iter()
        .find(|f| f.superseded_by.is_none() && f.text.trim().eq_ignore_ascii_case(text))
    {
        return Ok(format!(
            "já estava na memória [#{id}]: {text}",
            id = existing.id
        ));
    }
    // A limitation of Zerith itself is fixed by an update; the saved
    // workaround then misleads. Rules and preferences about it are fine.
    if zerith_memory::about_zerith_limitation(text)
        && !matches!(
            kind,
            zerith_memory::FactKind::Instruction | zerith_memory::FactKind::Preference
        )
    {
        return Err(ToolError::BadArguments(
            "não salvo: uma limitação do próprio Zerith (suas ferramentas, o harness) não vira memória do usuário; ela é corrigida nas atualizações e o contorno salvo passaria a enganar".into(),
        ));
    }
    // The order of the next phases is the task's state: every later
    // conversation would read it, stale once the phases are done.
    if zerith_memory::about_task_progress(text)
        && !matches!(
            kind,
            zerith_memory::FactKind::Instruction
                | zerith_memory::FactKind::Preference
                | zerith_memory::FactKind::Entity
        )
    {
        return Err(ToolError::BadArguments(
            "não salvo: ordem de fases, próximos passos e etapas são o estado da tarefa e vão no plano (task_plan, task_update), não na memória que toda conversa lê: depois de feitos, passariam a enganar. Uma decisão durável (como o sistema deve funcionar) pode ser salva sem a lista de etapas".into(),
        ));
    }
    // Facts on the same subject: the new one may update one of them (a
    // project moved from F: to D:, a device changed address). Saved side by
    // side, both rode on later turns and contradicted each other.
    let replaces = args["replaces"].as_i64();
    let related: Vec<&zerith_memory::Fact> = known
        .iter()
        .filter(|f| f.superseded_by.is_none() && zerith_memory::same_subject(&f.text, text))
        .take(5)
        .collect();
    if replaces.is_none() && !related.is_empty() {
        let list: Vec<String> = related
            .iter()
            .map(|f| format!("[#{}] ({}) {}", f.id, f.kind.as_str(), f.text.trim()))
            .collect();
        return Ok(format!(
            "não salvo ainda: já há fato sobre o mesmo assunto:\n{}\nSe o novo atualiza um deles (mudou de lugar, valor ou nome), chame de novo com replaces=<id> e o texto completo e atualizado; se é outro assunto, chame com replaces=0.",
            list.join("\n")
        ));
    }
    // What the model saves is its reading, not the person's word: a page or
    // file it read can phrase a "rule". It is stored as inferred; only the
    // person (memory screen, `zerith memory edit`) makes it confirmed.
    let id = mem
        .remember(
            scope,
            kind,
            text,
            zerith_memory::Confidence::Inferred,
            session.as_deref(),
        )
        .map_err(|e| ToolError::Failed(e.to_string()))?;
    let mut note = String::new();
    if let Some(old) = replaces.filter(|r| *r > 0) {
        // Only a fact of this conversation that the person did not confirm:
        // a confirmed fact is theirs to retire, on the memory screen.
        match own_fact(mem, ctx, old).and_then(|_| {
            mem.supersede(old, id)
                .map_err(|e| ToolError::Failed(e.to_string()))
        }) {
            Ok(()) => note = format!("; substitui o [#{old}], que sai e fica no histórico"),
            Err(e) => note = format!("; o [#{old}] continua ({e})"),
        }
    }
    Ok(format!(
        "salvo na memória [#{id}] ({}): {text}{note}",
        kind.as_str()
    ))
}

/// The fact `id`, if the model may change it: in this conversation's scope
/// (a call cannot reach another project's rules by row id) and inferred (a
/// rule the person confirmed is theirs to edit, on the memory screen).
fn own_fact(mem: &dyn zerith_memory::MemoryBackend, ctx: &CallCtx<'_>, id: i64) -> Result<()> {
    let fact = mem.get(id).map_err(|e| ToolError::Failed(e.to_string()))?;
    if let Some(scope) = ctx.scope {
        // A conversation reads (and writes) a composite scope, its project
        // plus the user: a fact in either part is this conversation's. A
        // whole-string compare refused every user fact from a project chat.
        if !scope
            .as_str()
            .split(zerith_memory::SEP)
            .any(|s| s == fact.scope)
        {
            return Err(ToolError::Denied(format!(
                "o fato [#{id}] é de outro escopo; altere-o na tela de Memória"
            )));
        }
    }
    if fact.confidence == zerith_memory::Confidence::Confirmed {
        return Err(ToolError::Denied(format!(
            "o fato [#{id}] foi confirmado pelo usuário; peça a ele para mudar na tela de Memória"
        )));
    }
    Ok(())
}

fn memory_update(args: &Value, ctx: &CallCtx<'_>) -> Result<String> {
    let id = args["id"]
        .as_i64()
        .ok_or_else(|| ToolError::BadArguments("id precisa ser um inteiro".into()))?;
    let text = str_arg(args, "text")?.trim();
    if text.is_empty() {
        return Err(ToolError::BadArguments("text está vazio".into()));
    }
    let Some(mem) = ctx.memory else {
        return Err(ToolError::Denied("memória desligada ou pausada".into()));
    };
    own_fact(mem, ctx, id)?;
    mem.update(id, text)
        .map_err(|e| ToolError::Failed(e.to_string()))?;
    Ok(format!("fato [#{id}] atualizado na memória: {text}"))
}

fn memory_forget(args: &Value, ctx: &CallCtx<'_>) -> Result<String> {
    let id = args["id"]
        .as_i64()
        .ok_or_else(|| ToolError::BadArguments("id precisa ser um inteiro".into()))?;
    let Some(mem) = ctx.memory else {
        return Err(ToolError::Denied("memória desligada ou pausada".into()));
    };
    own_fact(mem, ctx, id)?;
    mem.forget(id)
        .map_err(|e| ToolError::Failed(e.to_string()))?;
    Ok(format!("fato [#{id}] removido da memória"))
}

fn session_search(args: &Value, _ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let query = args["query"].as_str().unwrap_or("").trim();
    let session = args["session_id"].as_str().unwrap_or("").trim();
    if query.is_empty() && session.is_empty() {
        return Err(ToolError::BadArguments(
            "informe `query` (buscar) ou `session_id` (ler uma sessão)".into(),
        ));
    }
    exec.host.session_search(args)
}

#[cfg(test)]
mod root_hint_tests {
    use super::{
        error_lines, gui_thread_hint, hand_browser_hint, inventory_ssh_hint_at, memory_hint,
        missing_tool_hint, recursive_search_hint, repeated_ssh_hint, root_hint, slow_gui_test_hint,
        ssh_target, wait_loop_hint, waiting_for_answer, Capture, CAPTURE_HALF,
    };

    #[test]
    fn a_hand_made_ssh_to_an_inventory_device_gets_a_note() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("inventory.toml"),
            r#"
[[devices]]
name = "cisco-core"
client = "AcmeNet"
host = "172.25.254.1"
user = "admin"
vendor = "cisco_iosxe"
jump_host = "198.18.10.1"
"#,
        )
        .unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let hit = inventory_ssh_hint_at(
            "ssh -J joao@198.18.10.1 -o BatchMode=yes admin@172.25.254.1 'show clock'",
            &ws,
            &root,
        )
        .unwrap();
        assert!(hit.contains("AcmeNet/cisco-core"), "{hit}");
        assert!(hit.contains("net_connect"), "{hit}");
        // Not a device of the inventory, or not ssh at all: no note.
        assert!(inventory_ssh_hint_at("ssh root@10.9.9.9 true", &ws, &root).is_none());
        assert!(inventory_ssh_hint_at("ping 172.25.254.1", &ws, &root).is_none());
        // A Python script logging in to an inventory host gets the same note.
        let script = "import paramiko\nc.connect(\"172.25.254.1\", username=\"netops\")";
        assert!(
            inventory_ssh_hint_at(script, &ws, &root).is_some(),
            "{script}"
        );
    }

    #[test]
    fn a_command_waiting_for_an_answer_is_named() {
        let plink = "The server's host key is not cached.\nStore key in cache? (y/n, Return cancels connection, i for more info) ";
        assert!(waiting_for_answer(plink)
            .unwrap()
            .contains("Store key in cache?"));
        assert!(waiting_for_answer("joao@10.0.0.1's password: ").is_some());
        assert!(waiting_for_answer("Do you want to continue? [Y/n] ").is_some());
        // A question already answered, followed by output, is not waiting.
        assert!(waiting_for_answer("Password:\nWelcome to switch\nSW#").is_none());
        assert!(waiting_for_answer("compilando 3/10").is_none());
    }

    #[test]
    fn a_gui_touched_from_a_thread_and_a_slow_gui_test_get_notes() {
        use std::time::Duration;
        let tk = "Exception in thread Thread-3:\nRuntimeError: main thread is not in main loop\nFAILED (failures=1)";
        assert!(gui_thread_hint(tk).unwrap().contains("queue.Queue"));
        assert!(gui_thread_hint(
            "QObject::setParent: Cannot set parent, new parent is in a different thread"
        )
        .is_some());
        assert!(gui_thread_hint("AssertionError: 1 != 2").is_none());
        let suite =
            "cd /c/Users/Joao/parks-ont-app && timeout 250 python -m unittest tests.test_app";
        assert!(slow_gui_test_hint(suite, Duration::from_secs(150)).is_some());
        assert!(slow_gui_test_hint(suite, Duration::from_secs(8)).is_none());
        assert!(slow_gui_test_hint("cargo build --release", Duration::from_secs(300)).is_none());
        assert!(hand_browser_hint(
            r#""C:/Program Files/Google/Chrome/Application/chrome.exe" --headless=new --screenshot"#
        )
        .is_some());
        assert!(hand_browser_hint("timeout 120 python .local-run/cdp_shot.py 9445").is_some());
        assert!(hand_browser_hint("npm run build && npx vitest run").is_none());
    }

    #[test]
    fn a_recursive_search_by_hand_points_at_the_grep_tool() {
        for cmd in [
            r#"cd "C:/Users/Joao" && grep -ril "10.77.76.2" --include=*.txt . | head -20"#,
            "grep -rn TODO src",
            "find /d -iname '*parks*'",
            "findstr /s /i password *.txt",
        ] {
            assert!(recursive_search_hint(cmd).is_some(), "{cmd}");
        }
        for cmd in [
            "grep -n fn src/main.rs",
            "find . -maxdepth 2 -name Cargo.toml",
            "ls -la | grep rs",
            "cargo test -- --nocapture",
        ] {
            assert!(recursive_search_hint(cmd).is_none(), "{cmd}");
        }
    }

    #[test]
    fn the_second_ssh_to_one_host_in_a_session_gets_a_note() {
        let vps = "ssh -o BatchMode=yes -i C:/k/id root@1.2.76.141 'cd /root && python3 run.py'";
        assert_eq!(ssh_target(vps).as_deref(), Some("root@1.2.76.141"));
        assert_eq!(
            ssh_target("plink -batch -pw x admin@10.0.0.1 show").as_deref(),
            Some("admin@10.0.0.1")
        );
        assert_eq!(ssh_target("ls -la"), None);
        let s = Some("sess-ssh-note");
        assert!(repeated_ssh_hint(vps, s).is_none(), "first call: no note");
        let n = repeated_ssh_hint(vps, s).unwrap();
        assert!(
            n.contains("2º ssh a `root@1.2.76.141`") && n.contains("net_connect"),
            "{n}"
        );
        // Another session counts on its own.
        assert!(repeated_ssh_hint(vps, Some("other-sess")).is_none());
    }

    #[test]
    fn a_script_that_only_queries_sqlite_gets_the_note() {
        use super::sqlite_script_hint as hint;
        assert!(hint("python -c \"import sqlite3; c.execute('SELECT 1 FROM t')\"").is_some());
        assert!(hint("sqlite3 a.db 'select * from t'").is_some());
        for cmd in [
            "ssh root@h \"sqlite3 a.db 'select 1'\"",
            "python -c \"import sqlite3; c.execute('UPDATE t SET a = (select 1)')\"",
            "cargo test sqlite",
        ] {
            assert!(hint(cmd).is_none(), "{cmd}");
        }
    }

    #[test]
    fn a_sleep_loop_gets_the_background_note() {
        assert!(
            wait_loop_hint("for i in $(seq 1 20); do test -e f && break; sleep 5; done").is_some()
        );
        assert!(wait_loop_hint("while ! nc -z h 22; do sleep 2; done").is_some());
        assert!(wait_loop_hint("sleep 3; ls").is_none());
        assert!(wait_loop_hint("for f in *.txt; do wc -l $f; done").is_none());
    }

    #[test]
    fn a_missing_module_or_program_says_so_once() {
        let h = missing_tool_hint(r"C:\Python314\python.exe: No module named pytest").unwrap();
        assert!(h.contains("`pytest` is not installed"), "{h}");
        assert!(missing_tool_hint("bash: pytest: command not found").is_some());
        assert!(
            missing_tool_hint("'pytest' não é reconhecido como um comando interno ou externo")
                .is_some()
        );
        assert!(missing_tool_hint("FAILED test_calc.py::test_media").is_none());
    }

    #[test]
    fn a_huge_log_keeps_its_start_and_its_end() {
        let mut c = Capture::default();
        c.push(b"START\n");
        let filler = vec![b'x'; 1024 * 1024];
        for _ in 0..12 {
            c.push(&filler);
        }
        c.push(b"\ntest result: FAILED. 3 failed\n");
        let out = c.bytes();
        assert!(out.starts_with(b"START"));
        assert!(out.ends_with(b"test result: FAILED. 3 failed\n"));
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("bytes omitted"), "marker");
        assert!(out.len() <= 2 * CAPTURE_HALF + 64);
        // A small one is whole, with no marker.
        let mut small = Capture::default();
        small.push(b"ok\n");
        assert_eq!(small.bytes(), b"ok\n");
    }

    #[test]
    fn missing_root_gets_a_note_and_a_ready_ssh_sudo_command() {
        let out = "Status: active\nERROR: You need to be root to run this script\n";
        let h = root_hint("ssh admin@fw1 'ufw status verbose'", out).unwrap();
        assert!(h.starts_with("[precisa de root: rode com sudo;"), "{h}");
        assert!(
            h.ends_with("comando pronto: ssh -t admin@fw1 'sudo ufw status verbose'"),
            "{h}"
        );
        let nft = "netlink: Error: cache initialization failed: Operation not permitted";
        let h = root_hint(
            "ssh -p 2222 root@10.0.0.2 \"nft list ruleset; iptables -S && ufw status\"",
            nft,
        )
        .unwrap();
        assert!(
            h.ends_with(
                "ssh -t -p 2222 root@10.0.0.2 \"sudo nft list ruleset; sudo iptables -S && sudo ufw status\""
            ),
            "{h}"
        );
        let ipt = "iptables v1.8.7 (nf_tables): can't initialize iptables table `filter': Permission denied (you must be root)";
        assert!(root_hint("iptables -S", ipt)
            .unwrap()
            .ends_with("comando pronto: sudo iptables -S"));
        assert!(root_hint("ls /nope", "ls: cannot access '/nope': No such file").is_none());
        assert!(memory_hint("LINK : fatal error LNK1102: out of memory").is_some());
        assert!(memory_hint("memory allocation of 4194304 bytes failed").is_some());
        assert!(memory_hint("error[E0425]: cannot find value `x`").is_none());
        let errs = error_lines(ipt, "Chain INPUT\nline\n");
        assert_eq!(errs.len(), 1);
    }
}

#[cfg(test)]
mod exit_note_tests {
    use super::exit_note;

    #[test]
    fn known_exit_codes_get_a_note_and_benign_ones_are_not_failures() {
        let benign = |c, n| assert_eq!(exit_note(c, n).map(|x| x.1), Some(true), "{c}");
        benign("grep -r foo src", 1);
        benign("cat a.log | LC_ALL=C /usr/bin/rg erro 2>&1", 1);
        benign("diff a b", 1);
        benign("cd x && cmp a b", 1);
        benign("[ -f x ]", 1);
        benign("test -d y", 1);
        assert_eq!(exit_note("grep x y", 1).unwrap().0, "sem ocorrências");
        assert_eq!(
            exit_note("timeout 5 make", 124),
            Some(("tempo esgotado (timeout)", false))
        );
        assert_eq!(
            exit_note("cargo build", 137),
            Some(("morto (SIGKILL/OOM?)", false))
        );
        assert_eq!(
            exit_note("sleep 99", 143),
            Some(("terminado (SIGTERM)", false))
        );
        // Only the last command decides; grep 2 is a real error.
        assert_eq!(exit_note("grep foo x; make", 1), None);
        assert_eq!(exit_note("grep foo x", 2), None);
        assert_eq!(exit_note("make", 124), None);
    }

    #[test]
    fn grep_without_matches_is_ok_and_keeps_exit_on_the_first_line() {
        use crate::{CallCtx, Registry};
        use zerith_security::{preset, Mode, Policy};
        if cfg!(windows) && zerith_core::shellparse::windows_bash().is_none() {
            return; // cmd has no grep
        }
        let root =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&root).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(root).unwrap();
        std::fs::write(dir.path().join("a.txt"), "um\n").unwrap();
        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, dir.path());
        let ctx = CallCtx {
            workspace: pol.workspace.as_path(),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let out = Registry::new()
            .call(
                "shell",
                &serde_json::json!({"command": "grep nada a.txt"}),
                &ctx,
            )
            .unwrap();
        assert!(
            out.starts_with("exit 1\n[sem ocorrências: não é falha]"),
            "{out}"
        );
        assert!(!out.contains("FALHOU"), "{out}");
    }
}

#[cfg(test)]
mod path_tests {
    use super::path_with;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    #[test]
    fn the_bundled_folder_goes_last_so_the_users_own_program_wins() {
        let user = std::env::join_paths(["/usr/bin", "/opt/x"]).unwrap();
        let got = path_with(Some(user), Path::new("/app/bundled-tools"));
        let parts: Vec<PathBuf> = std::env::split_paths(&got).collect();
        assert_eq!(parts.last().unwrap(), Path::new("/app/bundled-tools"));
        assert_eq!(parts.len(), 3);
    }

    #[test]
    fn it_is_not_added_twice_and_works_without_a_path() {
        let once = path_with(None, Path::new("/b"));
        let twice = path_with(Some(once.clone()), Path::new("/b"));
        assert_eq!(once, twice);
        assert!(!path_with(Some(OsString::new()), Path::new("/b")).is_empty());
    }

    #[test]
    fn write_atomic_replaces_the_file_and_leaves_no_temp() {
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(scratch).unwrap();
        let f = dir.path().join("a.txt");
        std::fs::write(&f, "old content, longer").unwrap();
        super::write_atomic(&f, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn write_atomic_parallel_writes_do_not_collide_on_temp_names() {
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(scratch).unwrap();
        let dir_path = dir.path().to_path_buf();
        std::thread::scope(|s| {
            for t in 0..8 {
                let dp = dir_path.clone();
                s.spawn(move || {
                    for iter in 0..10 {
                        let target = dp.join("shared.txt");
                        let payload = format!("thread-{t}-iter-{iter}");
                        super::write_atomic(&target, payload.as_bytes()).unwrap();
                    }
                });
            }
        });
        assert!(dir_path.join("shared.txt").is_file());
        assert_eq!(std::fs::read_dir(&dir_path).unwrap().count(), 1);
    }

    #[test]
    fn read_file_rejects_binary_files_with_crisp_diagnostic() {
        use crate::{CallCtx, Registry};
        use serde_json::json;
        use zerith_security::{preset, Mode, Policy};

        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(scratch).unwrap();
        let bin = dir.path().join("blob.bin");
        std::fs::write(&bin, b"\x7fELF\x00\x01\x02\x03binary-noise").unwrap();

        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, dir.path());
        let ctx = CallCtx {
            workspace: pol.workspace.as_path(),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let err = Registry::new()
            .call("read_file", &json!({"path": "blob.bin"}), &ctx)
            .unwrap_err()
            .to_string();
        assert!(err.contains("binário"), "{err}");
        assert!(err.contains("20 bytes"), "{err}");
        assert!(!err.contains("binary-noise"), "{err}");

        // A folder is named as one, not reported as "access denied".
        std::fs::create_dir_all(dir.path().join("metrics")).unwrap();
        let err = Registry::new()
            .call("read_file", &json!({"path": "metrics"}), &ctx)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("é uma pasta") && err.contains("list_dir"),
            "{err}"
        );
    }
}

#[cfg(test)]
mod ondav4_tests {
    use crate::{CallCtx, Registry};
    use serde_json::json;
    use zerith_security::{preset, Mode, Policy};

    /// Two edits of one file never overlap: the second waits for the first
    /// to release it (then its read-before-write check sees the new mtime).
    #[test]
    fn edits_of_one_file_are_serialized() {
        use std::sync::{Arc, Barrier, Mutex};
        let dir = scratch();
        let file = dir.path().join("shared.rs");
        std::fs::write(&file, "x").unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let first_in = Arc::new(Barrier::new(2));
        let guard = crate::Host::lock_path(&file);
        let (o, b, f) = (order.clone(), first_in.clone(), file.clone());
        let waiter = std::thread::spawn(move || {
            b.wait();
            let _g = crate::Host::lock_path(&f);
            o.lock().unwrap().push("second");
        });
        first_in.wait();
        std::thread::sleep(std::time::Duration::from_millis(100));
        order.lock().unwrap().push("first");
        drop(guard);
        waiter.join().unwrap();
        assert_eq!(*order.lock().unwrap(), ["first", "second"]);
        // A different file is not held up by it.
        let _a = crate::Host::lock_path(&file);
        let _b = crate::Host::lock_path(&dir.path().join("other.rs"));
    }

    fn scratch() -> tempfile::TempDir {
        let p =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&p).unwrap();
        tempfile::Builder::new().tempdir_in(p).unwrap()
    }

    #[test]
    fn gitignore_and_grep_context_and_case_sensitivity_work() {
        let dir = scratch();
        let root = dir.path();
        std::fs::write(
            root.join(".gitignore"),
            "*.ignored\nlogs/\n!important.ignored\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("logs")).unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/.gitignore"), "*.tmp\n").unwrap();
        std::fs::write(root.join("skip.ignored"), "NEEDLE ignored\n").unwrap();
        std::fs::write(root.join("important.ignored"), "NEEDLE kept\n").unwrap();
        std::fs::write(root.join("logs/debug.txt"), "NEEDLE inside log\n").unwrap();
        std::fs::write(root.join("sub/cache.tmp"), "NEEDLE nested ignored\n").unwrap();
        std::fs::write(
            root.join("sub/code-file.rs"),
            "alpha\nNEEDLE Upper\nomega\nlowercase needle\n",
        )
        .unwrap();

        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, root);
        let ctx = CallCtx {
            workspace: pol.workspace.as_path(),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let reg = Registry::new();

        let gl = reg.call("glob", &json!({"pattern": "**/*"}), &ctx).unwrap();
        assert!(!gl.contains("skip.ignored"), "{gl}");
        assert!(!gl.contains("logs/debug.txt"), "{gl}");
        assert!(!gl.contains("cache.tmp"), "{gl}");
        assert!(gl.contains("important.ignored"), "{gl}");
        assert!(gl.contains("sub/code-file.rs"), "{gl}");

        let ctx_grep = reg
            .call(
                "grep",
                &json!({
                    "query": "NEEDLE",
                    "case_insensitive": false,
                    "-B": 1,
                    "-A": 1
                }),
                &ctx,
            )
            .unwrap();
        assert!(ctx_grep.contains("sub/code-file.rs-1- alpha"), "{ctx_grep}");
        assert!(
            ctx_grep.contains("sub/code-file.rs:2: NEEDLE Upper"),
            "{ctx_grep}"
        );
        assert!(ctx_grep.contains("sub/code-file.rs-3- omega"), "{ctx_grep}");
        assert!(
            !ctx_grep.contains("lowercase needle"),
            "busca case-sensitive não deveria casar lowercase: {ctx_grep}"
        );
        assert!(!ctx_grep.contains("skip.ignored"), "{ctx_grep}");

        // The aliases are accepted but not announced.
        let props = &reg.get("grep").unwrap().parameters["properties"];
        for alias in [
            "case_insensitive",
            "after_context",
            "before_context",
            "context",
        ] {
            assert!(props.get(alias).is_none(), "{alias} anunciado no schema");
        }
        let by_alias = reg
            .call(
                "grep",
                &json!({"query": "omega", "context": 1, "case_insensitive": true}),
                &ctx,
            )
            .unwrap();
        assert!(
            by_alias.contains("sub/code-file.rs-2- NEEDLE Upper"),
            "{by_alias}"
        );
        assert!(by_alias.contains("sub/code-file.rs:3: omega"), "{by_alias}");
    }

    #[test]
    fn read_and_edit_by_symbol_keep_indent_crlf_and_the_rest_of_the_file() {
        let dir = scratch();
        let root = dir.path();
        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, root);
        let ctx = CallCtx {
            workspace: pol.workspace.as_path(),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let reg = Registry::new();
        std::fs::write(
            root.join("a.rs"),
            "struct A;\r\nimpl A {\r\n    fn new() -> Self {\r\n        A\r\n    }\r\n}\r\nfn new() {}\r\n",
        )
        .unwrap();
        let out = reg
            .call(
                "read_file",
                &json!({"path": "a.rs", "symbol": "A::new"}),
                &ctx,
            )
            .unwrap();
        assert!(out.starts_with("3\t    fn new() -> Self {\n"), "{out}");
        assert!(out.contains("5\t    }\n") && !out.contains("6\t"), "{out}");

        // Sem recuo no novo texto: assume o da definição; CRLF mantido.
        reg.call(
            "edit_file",
            &json!({"path": "a.rs", "symbol": "A.new", "new_string": "fn new() -> Self {\n    Self\n}\n"}),
            &ctx,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.rs")).unwrap(),
            "struct A;\r\nimpl A {\r\n    fn new() -> Self {\r\n        Self\r\n    }\r\n}\r\nfn new() {}\r\n"
        );
        let err = reg
            .call(
                "edit_file",
                &json!({"path": "a.rs", "symbol": "new", "new_string": "x"}),
                &ctx,
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("matches 2"), "{err}");
    }

    #[test]
    fn multi_edit_atomic_rollback_crlf_whitespace_fallback_and_latin1() {
        let dir = scratch();
        let root = dir.path();
        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, root);
        let ctx = CallCtx {
            workspace: pol.workspace.as_path(),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let reg = Registry::new();

        // 1. Atomic rollback if a second edit fails.
        let atomic_path = root.join("atomic.txt");
        std::fs::write(&atomic_path, "um\ndois\n").unwrap();
        let err = reg
            .call(
                "multi_edit",
                &json!({
                    "path": "atomic.txt",
                    "edits": [
                        {"old_string": "um", "new_string": "UM"},
                        {"old_string": "nao-existe", "new_string": "X"}
                    ]
                }),
                &ctx,
            )
            .unwrap_err();
        assert!(err.to_string().contains("edits[1]"), "{err}");
        assert_eq!(std::fs::read_to_string(&atomic_path).unwrap(), "um\ndois\n");

        // 2. CRLF preservation + unique normalized whitespace fallback.
        let crlf_path = root.join("crlf.rs");
        std::fs::write(
            &crlf_path,
            "fn a() {\r\n    let x = 1;\r\n    let y = 2;\r\n}\r\n",
        )
        .unwrap();
        reg.call(
            "multi_edit",
            &json!({
                "path": "crlf.rs",
                "edits": [
                    {"old_string": "  let x = 1;\nlet y = 2;", "new_string": "    let x = 10;\n    let y = 20;"}
                ]
            }),
            &ctx,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&crlf_path).unwrap(),
            "fn a() {\r\n    let x = 10;\r\n    let y = 20;\r\n}\r\n"
        );
        // A one-line old_string matches as sent; the multi-line replacement
        // must still come out CRLF (edit_file and multi_edit).
        for tool in ["edit_file", "multi_edit"] {
            std::fs::write(&crlf_path, "a\r\nb\r\n").unwrap();
            let args = if tool == "edit_file" {
                json!({"path": "crlf.rs", "old_string": "a", "new_string": "a1\na2"})
            } else {
                json!({"path": "crlf.rs", "edits": [{"old_string": "a", "new_string": "a1\na2"}]})
            };
            reg.call(tool, &args, &ctx).unwrap();
            assert_eq!(
                std::fs::read_to_string(&crlf_path).unwrap(),
                "a1\r\na2\r\nb\r\n",
                "{tool}"
            );
        }

        // 3. Ambiguous whitespace fallback must refuse instead of corrupting.
        std::fs::write(root.join("ambig.txt"), "  foo\n  bar\n    foo\n  bar\n").unwrap();
        let err_ambig = reg
            .call(
                "multi_edit",
                &json!({
                    "path": "ambig.txt",
                    "edits": [{"old_string": "foo\nbar", "new_string": "baz"}]
                }),
                &ctx,
            )
            .unwrap_err();
        assert!(err_ambig.to_string().contains("ambíguo"), "{err_ambig}");

        // 4. Latin-1 round-trip succeeds via multi_edit.
        let latin_path = root.join("legacy.txt");
        std::fs::write(&latin_path, b"N\xfamero 1\nlinha 2\n").unwrap();
        reg.call(
            "multi_edit",
            &json!({
                "path": "legacy.txt",
                "edits": [{"old_string": "linha 2", "new_string": "linha B"}]
            }),
            &ctx,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(&latin_path).unwrap(),
            b"N\xfamero 1\nlinha B\n"
        );
        // read_file tells the model which case it is in.
        let pure = reg
            .call("read_file", &json!({"path": "legacy.txt"}), &ctx)
            .unwrap();
        assert!(pure.starts_with("[file is Latin-1"), "{pure}");
        std::fs::write(root.join("mixed.txt"), b"a\xc3\xa7\xc3\xa3o \xff\n").unwrap();
        let mixed = reg
            .call("read_file", &json!({"path": "mixed.txt"}), &ctx)
            .unwrap();
        assert!(mixed.starts_with("[warning: not valid UTF-8"), "{mixed}");
    }

    #[test]
    fn multi_edit_inline_verify_cmd_passes_fails_and_obeys_policy() {
        let dir = scratch();
        let root = dir.path();
        let file = root.join("calc.txt");
        std::fs::write(&file, "valor = 1\n").unwrap();

        let py = if cfg!(windows) { "python" } else { "python3" };
        let pol_allow = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, root);
        let ctx_allow = CallCtx {
            workspace: pol_allow.workspace.as_path(),
            policy: &pol_allow,
            memory: None,
            scope: None,
        };
        let reg = Registry::new();

        let ok_cmd = format!("{py} -c \"import sys; sys.exit(0)\"");
        let out_ok = reg
            .call(
                "multi_edit",
                &json!({
                    "path": "calc.txt",
                    "edits": [{"old_string": "valor = 1", "new_string": "valor = 2"}],
                    "verify_cmd": ok_cmd
                }),
                &ctx_allow,
            )
            .unwrap();
        assert!(out_ok.contains("(exit 0)]"), "{out_ok}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "valor = 2\n");

        // Failing verify_cmd keeps the valid edit and returns exit code inline.
        let fail_cmd = format!("{py} -c \"import sys; print('boom'); sys.exit(3)\"");
        let out_fail = reg
            .call(
                "multi_edit",
                &json!({
                    "path": "calc.txt",
                    "edits": [{"old_string": "valor = 2", "new_string": "valor = 3"}],
                    "verify_cmd": fail_cmd
                }),
                &ctx_allow,
            )
            .unwrap();
        assert!(out_fail.contains("(exit 3)]"), "{out_fail}");
        assert!(out_fail.contains("boom"), "{out_fail}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "valor = 3\n");

        // Under Mode::AcceptEdits, edits run automatically while arbitrary shell still requires approval.
        let pol_default = Policy::new(preset("workspace-write").unwrap(), Mode::AcceptEdits, root);
        let ctx_default = CallCtx {
            workspace: pol_default.workspace.as_path(),
            policy: &pol_default,
            memory: None,
            scope: None,
        };
        let out_ask = reg
            .call(
                "multi_edit",
                &json!({
                    "path": "calc.txt",
                    "edits": [{"old_string": "valor = 3", "new_string": "valor = 4"}],
                    "verify_cmd": ok_cmd
                }),
                &ctx_default,
            )
            .unwrap();
        assert!(
            out_ask.contains("política exige aprovação para shell"),
            "{out_ask}"
        );
    }

    #[test]
    fn repo_map_extracts_code_and_network_config_symbols() {
        let dir = scratch();
        let root = dir.path();
        std::fs::write(
            root.join("lib.rs"),
            "pub struct RouterConfig {\n    pub asn: u32,\n}\n\npub fn apply_bgp(cfg: &RouterConfig) -> bool {\n    true\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("core.cfg"),
            "!\nhostname PE-CORE-01\ninterface GigabitEthernet0/0/0\n description Uplink\nrouter bgp 65001\n neighbor 10.0.0.1 remote-as 65002\n",
        )
        .unwrap();
        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, root);
        let ctx = CallCtx {
            workspace: pol.workspace.as_path(),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let reg = Registry::new();

        let out = reg.call("repo_map", &json!({}), &ctx).unwrap();
        assert!(out.contains("lib.rs"), "{out}");
        assert!(out.contains("pub struct RouterConfig"), "{out}");
        assert!(
            out.contains("pub fn apply_bgp(cfg: &RouterConfig) -> bool"),
            "{out}"
        );
        assert!(out.contains("core.cfg"), "{out}");
        assert!(out.contains("hostname PE-CORE-01"), "{out}");
        assert!(out.contains("interface GigabitEthernet0/0/0"), "{out}");
        assert!(out.contains("router bgp 65001"), "{out}");
    }

    #[test]
    fn repo_map_extracts_go_cpp_routeros_netcfg_and_ansible_yaml() {
        let dir = scratch();
        let root = dir.path();

        std::fs::write(
            root.join("bgp.go"),
            "package bgp\n\ntype Peer struct {\n\tASN uint32\n}\n\nfunc (p *Peer) Dial(addr string) error {\n\treturn nil\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("parser.cpp"),
            "namespace net {\nclass PacketParser {\n};\nstatic int parse_frame(const char *buf, int len) {\n    if (len <= 0) {\n        return -1;\n    }\n    return len;\n}\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("edge.rsc"),
            "# MikroTik export\n/interface bridge\nadd name=br0\n/ip route\nadd dst-address=0.0.0.0/0 gateway=10.0.0.1\n/ip firewall filter\nadd chain=input action=accept\n:global syncBgp do={\n  :local peer \"10.0.0.2\"\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("switch.conf"),
            "sysname SW-DIST-01\nvlan 100\ninterface Vlanif100\nroute-map RM-OUT permit 10\nip access-list extended ACL-MGMT\nbgp 65100\n",
        )
        .unwrap();
        std::fs::write(
            root.join("deploy.yml"),
            "---\n- name: Configure core BGP\n  hosts: core_routers\n  tasks:\n    - name: Push BGP template\n      debug: msg=ok\n",
        )
        .unwrap();
        std::fs::write(
            root.join("inventory.yaml"),
            "all:\n  children:\n    routers:\n      hosts:\n        r1:\n",
        )
        .unwrap();

        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, root);
        let ctx = CallCtx {
            workspace: pol.workspace.as_path(),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let reg = Registry::new();

        let out = reg.call("repo_map", &json!({}), &ctx).unwrap();
        // Go
        assert!(out.contains("bgp.go"), "{out}");
        assert!(out.contains("type Peer struct"), "{out}");
        assert!(
            out.contains("func (p *Peer) Dial(addr string) error"),
            "{out}"
        );
        // C++
        assert!(out.contains("parser.cpp"), "{out}");
        assert!(out.contains("namespace net"), "{out}");
        assert!(out.contains("class PacketParser"), "{out}");
        assert!(
            out.contains("static int parse_frame(const char *buf, int len)"),
            "{out}"
        );
        assert!(!out.contains("if (len <= 0)"), "{out}");
        // RouterOS .rsc
        assert!(out.contains("edge.rsc"), "{out}");
        assert!(out.contains("/interface bridge"), "{out}");
        assert!(out.contains("/ip route"), "{out}");
        assert!(out.contains("/ip firewall filter"), "{out}");
        assert!(out.contains(":global syncBgp"), "{out}");
        assert!(out.contains(":local peer"), "{out}");
        // Network config .conf
        assert!(out.contains("switch.conf"), "{out}");
        assert!(out.contains("sysname SW-DIST-01"), "{out}");
        assert!(out.contains("vlan 100"), "{out}");
        assert!(out.contains("route-map RM-OUT permit 10"), "{out}");
        assert!(out.contains("ip access-list extended ACL-MGMT"), "{out}");
        assert!(out.contains("bgp 65100"), "{out}");
        // Ansible YAML
        assert!(out.contains("deploy.yml"), "{out}");
        assert!(out.contains("- name: Configure core BGP"), "{out}");
        assert!(out.contains("hosts: core_routers"), "{out}");
        assert!(out.contains("- name: Push BGP template"), "{out}");
        assert!(out.contains("inventory.yaml"), "{out}");
        assert!(out.contains("all:"), "{out}");
    }

    #[test]
    fn repo_map_focus_ranks_same_file_dir_prefix_and_entrypoints_first() {
        let dir = scratch();
        let root = dir.path();

        for (rel, body) in [
            ("crates/tools/src/network.rs", "pub fn connect() {}\n"),
            ("crates/tools/src/lib.rs", "pub fn tools_init() {}\n"),
            ("crates/tools/src/zebra.rs", "pub fn zebra_helper() {}\n"),
            ("crates/tools/src/sub/deep.rs", "pub fn deep_fn() {}\n"),
            ("crates/runtime/src/lib.rs", "pub fn runtime_init() {}\n"),
            ("crates/runtime/src/alpha.rs", "pub fn alpha_fn() {}\n"),
            ("unrelated/aaa.rs", "pub fn aaa_fn() {}\n"),
            ("unrelated/main.rs", "fn main() {}\n"),
        ] {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
        }

        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, root);
        let ctx = CallCtx {
            workspace: pol.workspace.as_path(),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let reg = Registry::new();

        // 1. Path focus: exact file > same dir (entrypoint before other) > shared prefix > unrelated (entrypoint before other)
        let out = reg
            .call(
                "repo_map",
                &json!({"focus": "crates/tools/src/network.rs"}),
                &ctx,
            )
            .unwrap();
        let pos = |needle: &str| {
            out.find(needle)
                .unwrap_or_else(|| panic!("missing {needle} in:\n{out}"))
        };
        assert!(
            pos("crates/tools/src/network.rs") < pos("crates/tools/src/lib.rs"),
            "{out}"
        );
        assert!(
            pos("crates/tools/src/lib.rs") < pos("crates/tools/src/zebra.rs"),
            "{out}"
        );
        assert!(
            pos("crates/tools/src/zebra.rs") < pos("crates/tools/src/sub/deep.rs"),
            "{out}"
        );
        assert!(
            pos("crates/tools/src/sub/deep.rs") < pos("crates/runtime/src/lib.rs"),
            "{out}"
        );
        assert!(
            pos("crates/runtime/src/lib.rs") < pos("crates/runtime/src/alpha.rs"),
            "{out}"
        );
        assert!(
            pos("crates/runtime/src/alpha.rs") < pos("unrelated/main.rs"),
            "{out}"
        );
        assert!(pos("unrelated/main.rs") < pos("unrelated/aaa.rs"), "{out}");

        // 2. Keyword focus ("network"): `network.rs` surfaces first even with a tight budget.
        let out_kw = reg
            .call(
                "repo_map",
                &json!({"focus": "network", "max_chars": 500}),
                &ctx,
            )
            .unwrap();
        assert!(
            out_kw.starts_with("crates/tools/src/network.rs\n"),
            "expected focused file at top:\n{out_kw}"
        );
    }

    #[test]
    fn shell_runs_in_workdir_and_outside_needs_approval() {
        let dir = scratch();
        let root = dir.path();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/marca.txt"), "aqui\n").unwrap();
        let reg = Registry::new();
        let bash = !cfg!(windows) || zerith_core::shellparse::windows_bash().is_some();
        let cat = if bash {
            "cat marca.txt"
        } else {
            "type marca.txt"
        };
        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, root);
        let ctx = CallCtx {
            workspace: pol.workspace.as_path(),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let out = reg
            .call("shell", &json!({"command": cat, "workdir": "sub"}), &ctx)
            .unwrap();
        assert!(out.contains("aqui"), "{out}");
        let err = reg
            .call(
                "shell",
                &json!({"command": cat, "workdir": "nao-existe"}),
                &ctx,
            )
            .unwrap_err();
        assert!(err.to_string().contains("workdir"), "{err}");

        // Default mode: a workdir outside the workspace asks, even for a
        // read-only command.
        let strict = Policy::new(preset("workspace-write").unwrap(), Mode::Default, root);
        let ctx = CallCtx {
            workspace: strict.workspace.as_path(),
            policy: &strict,
            memory: None,
            scope: None,
        };
        let (v, _) = reg
            .authorize("shell", &json!({"command": "ls", "workdir": ".."}), &ctx)
            .unwrap();
        assert!(matches!(v, zerith_security::Verdict::Ask(_)), "{v:?}");
        let (v, _) = reg
            .authorize("shell", &json!({"command": "ls", "workdir": "sub"}), &ctx)
            .unwrap();
        assert_eq!(v, zerith_security::Verdict::Allow);
    }

    #[test]
    fn read_file_cuts_giant_lines_and_stops_near_the_total_cap() {
        let dir = scratch();
        let root = dir.path();
        // A minified JSON of one 500 KB line.
        let item = r#"{"id":12345,"nome":"porta-ge-0/0/1","vlan":130},"#;
        let mut json = String::from("[");
        while json.len() < 500_000 {
            json.push_str(item);
        }
        json.push_str("{}]");
        std::fs::write(root.join("min.json"), &json).unwrap();
        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, root);
        let ctx = CallCtx {
            workspace: pol.workspace.as_path(),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let reg = Registry::new();
        let out = reg
            .call("read_file", &json!({"path": "min.json"}), &ctx)
            .unwrap();
        assert!(out.len() < 3000, "{} bytes", out.len());
        assert!(
            out.contains(&format!("… [linha cortada: {} caracteres]", json.len())),
            "{out}"
        );

        // Many long lines: stops near 100K chars and says where to go on.
        let line = "x".repeat(1500);
        let many: String = (0..200)
            .map(|_| {
                format!(
                    "{line}
"
                )
            })
            .collect();
        std::fs::write(root.join("many.txt"), many).unwrap();
        let out = reg
            .call("read_file", &json!({"path": "many.txt"}), &ctx)
            .unwrap();
        assert!(out.len() < 105_000, "{} bytes", out.len());
        let next = out
            .rsplit("próximo offset: ")
            .next()
            .and_then(|t| t.trim_end().trim_end_matches(']').parse::<usize>().ok())
            .expect("próximo offset");
        assert!(next > 1 && next < 200, "{next}");
        let rest = reg
            .call(
                "read_file",
                &json!({"path": "many.txt", "offset": next}),
                &ctx,
            )
            .unwrap();
        assert!(rest.starts_with(&format!("{next}	")), "{}", &rest[..40]);
    }

    #[test]
    fn detached_launch_detector_catches_gui_wrappers_only() {
        use super::looks_like_detached_launch;
        assert!(looks_like_detached_launch("start python calc.py"));
        assert!(looks_like_detached_launch(
            "cd app && Start-Process calc.exe"
        ));
        assert!(looks_like_detached_launch("pythonw app.py"));
        assert!(looks_like_detached_launch("nohup server &"));
        assert!(looks_like_detached_launch("cmd /c start app.exe"));

        assert!(!looks_like_detached_launch("python --version"));
        assert!(!looks_like_detached_launch("cargo test"));
        assert!(!looks_like_detached_launch("echo start"));
    }

    #[test]
    fn window_apps_are_told_apart_from_builds_and_servers() {
        use super::is_gui_launch;
        let plain = tempfile::tempdir().unwrap();
        let tauri = tempfile::tempdir().unwrap();
        std::fs::create_dir(tauri.path().join("src-tauri")).unwrap();
        for cmd in [
            "npm run tauri dev",
            "npx tauri dev",
            "cargo tauri dev",
            "npm run tauri:dev",
            "start vigia.exe",
        ] {
            assert!(is_gui_launch(cmd, plain.path()), "{cmd}");
        }
        // The exe a GUI project built, by path, only in a GUI project.
        let exe = r"src-tauri\target\release\vigia-noc.exe";
        assert!(is_gui_launch(exe, tauri.path()));
        assert!(is_gui_launch(&format!("\"{exe}\""), tauri.path()));
        assert!(!is_gui_launch(exe, plain.path()));
        for cmd in [
            "npx tauri build --no-bundle",
            "cargo test",
            "npm run dev",
            "npm test",
            "dir src-tauri\\target\\release\\vigia-noc.exe",
        ] {
            assert!(!is_gui_launch(cmd, tauri.path()), "{cmd}");
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires an interactive Windows desktop session (Win32 MessageBox)"]
    fn shell_kills_blocking_modal_dialog_fast() {
        let dir = tempfile::tempdir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::AcceptEdits,
            dir.path(),
        );
        let ctx = CallCtx {
            workspace: dir.path(),
            policy: &policy,
            memory: None,
            scope: None,
        };
        let host = crate::Host::default();
        let cancel = zerith_providers::Cancel::default();
        let exec = crate::Exec {
            host: &host,
            cancel: &cancel,
            timeout: std::time::Duration::from_secs(30),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(30),
        };
        let shell_tool = super::all()
            .into_iter()
            .find(|t| t.spec().name == "shell")
            .unwrap();
        let started = std::time::Instant::now();
        let err = shell_tool
            .run(
                &json!({
                    "command": "python -c \"import tkinter as tk; from tkinter import messagebox; r=tk.Tk(); r.withdraw(); messagebox.showerror('Zerith Modal Test', 'Erro simulado de teste')\" | tail -10",
                    "timeout_secs": 180
                }),
                &ctx,
                &exec,
            )
            .unwrap_err()
            .to_string();
        let elapsed = started.elapsed();
        eprintln!("Detected in {elapsed:?}:\n{err}");
        assert!(
            elapsed < std::time::Duration::from_secs(12),
            "should abort modal dialog fast, took {elapsed:?}: {err}"
        );
        assert!(err.contains("caixa de diálogo modal"), "{err}");
        assert!(err.contains("Zerith Modal Test"), "{err}");
        assert!(err.contains("Erro simulado de teste"), "{err}");
    }

    #[test]
    fn read_file_decodes_utf16_le_and_be_and_streams_large_files() {
        let dir = tempfile::tempdir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::AcceptEdits,
            dir.path(),
        );
        let ctx = CallCtx {
            workspace: dir.path(),
            policy: &policy,
            memory: None,
            scope: None,
        };
        let host = crate::Host::default();
        let cancel = zerith_providers::Cancel::default();
        let exec = crate::Exec {
            host: &host,
            cancel: &cancel,
            timeout: std::time::Duration::from_secs(10),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(10),
        };

        let mut le = vec![0xFFu8, 0xFE];
        for u in "alpha\r\nbeta".encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(dir.path().join("le.ini"), le).unwrap();
        let out_le = super::read_file(&json!({"path": "le.ini"}), &ctx, &exec).unwrap();
        assert!(out_le.contains("UTF-16 LE"), "{out_le}");
        assert!(out_le.contains("1\talpha\n2\tbeta"), "{out_le}");

        let mut be = vec![0xFEu8, 0xFF];
        for u in "gamma".encode_utf16() {
            be.extend_from_slice(&u.to_be_bytes());
        }
        std::fs::write(dir.path().join("be.ini"), be).unwrap();
        let out_be = super::read_file(&json!({"path": "be.ini"}), &ctx, &exec).unwrap();
        assert!(out_be.contains("UTF-16 BE"), "{out_be}");
        assert!(out_be.contains("1\tgamma"), "{out_be}");

        let big = dir.path().join("big.log");
        let content: String = (1..=50).map(|i| format!("row-{i}\n")).collect();
        std::fs::write(&big, &content).unwrap();
        let out_slice = super::read_large_file(
            &big,
            content.len() as u64,
            &json!({"path": "big.log", "offset": 10, "limit": 3}),
            &exec,
        )
        .unwrap();
        assert!(out_slice.contains("10\trow-10\n11\trow-11\n12\trow-12\n"));
        assert!(out_slice.contains("próximo offset: 13"));

        let out_tail = super::read_large_file(
            &big,
            content.len() as u64,
            &json!({"path": "big.log", "offset": -2}),
            &exec,
        )
        .unwrap();
        assert!(out_tail.contains("1\trow-49\n2\trow-50\n"), "{out_tail}");
    }

    #[test]
    fn write_file_rejects_directories_and_preserves_existing_crlf_and_bom() {
        let dir = tempfile::tempdir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::AcceptEdits,
            dir.path(),
        );
        let ctx = CallCtx {
            workspace: dir.path(),
            policy: &policy,
            memory: None,
            scope: None,
        };
        let host = crate::Host::default();
        let cancel = zerith_providers::Cancel::default();
        let exec = crate::Exec {
            host: &host,
            cancel: &cancel,
            timeout: std::time::Duration::from_secs(10),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(10),
        };

        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let err = super::write_file(
            &json!({"path": "sub", "content": "hi", "force": true}),
            &ctx,
            &exec,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("é uma pasta"), "{err}");

        let target = dir.path().join("win.txt");
        let mut orig = b"\xEF\xBB\xBF".to_vec();
        orig.extend_from_slice(b"a\r\nb\r\n");
        std::fs::write(&target, orig).unwrap();

        let _ = super::write_file(
            &json!({"path": "win.txt", "content": "x\ny\n", "force": true}),
            &ctx,
            &exec,
        )
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"\xEF\xBB\xBFx\r\ny\r\n");
    }

    fn build_store_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        fn crc32(data: &[u8]) -> u32 {
            let mut crc: u32 = 0xFFFF_FFFF;
            for &b in data {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }

        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, data) in entries {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let name_bytes = name.as_bytes();
            let nlen = name_bytes.len() as u16;
            let size = data.len() as u32;

            // Local file header (STORE method = 0)
            out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            // Central directory header
            cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&nlen.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&cd);
        // End of central directory record
        out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn read_file_reads_ods_spreadsheet_with_markdown_table_and_sheet_pagination() {
        let dir = tempfile::tempdir().unwrap();
        let ods_path = dir.path().join("pops.ods");
        let content_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
  <office:body>
    <office:spreadsheet>
      <table:table table:name="Roteadores">
        <table:table-row>
          <table:table-cell office:value-type="string"><text:p>Host</text:p></table:table-cell>
          <table:table-cell office:value-type="string"><text:p>IP | Porta</text:p></table:table-cell>
        </table:table-row>
        <table:table-row>
          <table:table-cell office:value-type="string"><text:p>borda-01</text:p></table:table-cell>
          <table:table-cell office:value-type="float" office:value="22"><text:p>22</text:p></table:table-cell>
        </table:table-row>
        <table:table-row>
          <table:table-cell office:value-type="string"><text:p>olt-02</text:p></table:table-cell>
          <table:table-cell office:value-type="float" office:value="2222"><text:p>2222</text:p></table:table-cell>
        </table:table-row>
      </table:table>
      <table:table table:name="VLANs">
        <table:table-row>
          <table:table-cell office:value-type="string"><text:p>VLAN</text:p></table:table-cell>
          <table:table-cell office:value-type="float" office:value="100"><text:p>100</text:p></table:table-cell>
        </table:table-row>
      </table:table>
    </office:spreadsheet>
  </office:body>
</office:document-content>"#;
        let manifest_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0">
  <manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/>
  <manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
</manifest:manifest>"#;
        let zip_bytes = build_store_zip(&[
            (
                "mimetype",
                b"application/vnd.oasis.opendocument.spreadsheet",
            ),
            ("META-INF/manifest.xml", manifest_xml),
            ("content.xml", content_xml),
        ]);
        std::fs::write(&ods_path, zip_bytes).unwrap();

        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::AcceptEdits,
            dir.path(),
        );
        let ctx = CallCtx {
            workspace: dir.path(),
            policy: &policy,
            memory: None,
            scope: None,
        };
        let reg = Registry::new();

        let all_out = reg
            .call("read_file", &json!({"path": "pops.ods"}), &ctx)
            .unwrap();
        assert!(all_out.contains("abas: Roteadores, VLANs"), "{all_out}");
        assert!(all_out.contains("IP \\| Porta"), "{all_out}");
        assert!(all_out.contains("borda-01"), "{all_out}");
        assert!(all_out.contains("VLANs"), "{all_out}");

        let paged = reg
            .call(
                "read_file",
                &json!({"path": "pops.ods", "sheet": "Roteadores", "offset": 2, "limit": 1}),
                &ctx,
            )
            .unwrap();
        assert!(paged.contains("| 2 | borda-01 |"), "{paged}");
        assert!(!paged.contains("olt-02"), "{paged}");
        assert!(paged.contains("offset=3"), "{paged}");
    }

    #[test]
    fn read_file_reads_docx_headings_paragraphs_and_tables() {
        let dir = tempfile::tempdir().unwrap();
        let docx_path = dir.path().join("memorial.docx");
        let document_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:pStyle w:val="Heading1"/></w:pPr>
      <w:r><w:t>Topologia BGP &amp; OSPF</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:t>Link principal via AS262589.</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tr>
        <w:tc><w:p><w:r><w:t>Equipamento</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>VLAN</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>borda-01</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>100</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
  </w:body>
</w:document>"#;
        let zip_bytes = build_store_zip(&[("word/document.xml", document_xml)]);
        std::fs::write(&docx_path, zip_bytes).unwrap();

        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::AcceptEdits,
            dir.path(),
        );
        let ctx = CallCtx {
            workspace: dir.path(),
            policy: &policy,
            memory: None,
            scope: None,
        };
        let reg = Registry::new();

        let out = reg
            .call("read_file", &json!({"path": "memorial.docx"}), &ctx)
            .unwrap();
        assert!(out.contains("# Topologia BGP & OSPF"), "{out}");
        assert!(out.contains("Link principal via AS262589."), "{out}");
        assert!(out.contains("| Equipamento | VLAN |"), "{out}");
        assert!(out.contains("| borda-01 | 100 |"), "{out}");
    }
}

#[cfg(test)]
mod powershell_rewrite_tests {
    use super::*;

    fn b64_decode(input: &str) -> Vec<u8> {
        let val = |b: u8| match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        };
        let bytes = input.as_bytes();
        let mut out = Vec::new();
        for c in bytes.chunks(4) {
            let a = val(c[0]);
            let b = val(c[1]);
            out.push((a << 2) | (b >> 4));
            if c.get(2).is_some_and(|&x| x != b'=') {
                let d = val(c[2]);
                out.push((b << 4) | (d >> 2));
                if c.get(3).is_some_and(|&x| x != b'=') {
                    let e = val(c[3]);
                    out.push((d << 6) | e);
                }
            }
        }
        out
    }

    fn decode_utf16(b64: &str) -> String {
        let bytes = b64_decode(b64);
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    }

    #[test]
    fn powershell_command_is_encoded_so_bash_does_not_expand_dollars() {
        let cmd = r#"powershell -NoProfile -Command "Get-Process msedge | Where-Object {$_.MainWindowTitle} | Select-Object -ExpandProperty MainWindowTitle""#;
        let out = rewrite_powershell_for_bash(cmd).expect("deve reescrever");
        assert!(out.contains("-EncodedCommand "), "{out}");
        assert!(!out.contains("$_"), "{out}");
        let b64 = out.trim().rsplit(' ').next().unwrap();
        let decoded = decode_utf16(b64);
        assert_eq!(
            decoded,
            r#"Get-Process msedge | Where-Object {$_.MainWindowTitle} | Select-Object -ExpandProperty MainWindowTitle"#
        );
    }

    #[test]
    fn rewrite_keeps_prefixes_and_chained_commands() {
        let cmd = r#"cd /tmp && powershell.exe -NoProfile -c 'Write-Output "ok"' | cat && pwsh -Command "1+1""#;
        let out = rewrite_powershell_for_bash(cmd).unwrap();
        assert!(out.starts_with("cd /tmp && powershell.exe -NoProfile -EncodedCommand "));
        assert!(out.contains(" | cat && pwsh -EncodedCommand "), "out={out}");
        assert!(!out.contains("Write-Output"));
        assert_eq!(rewrite_powershell_for_bash("cargo test"), None);
    }

    #[test]
    fn b64_encode_matches_standard_vectors() {
        assert_eq!(b64_encode(b""), "");
        assert_eq!(b64_encode(b"f"), "Zg==");
        assert_eq!(b64_encode(b"fo"), "Zm8=");
        assert_eq!(b64_encode(b"foo"), "Zm9v");
    }
}
