//! Independent `/review` engine (inspired by Hermes Agent's `review_engine.py`).
//!
//! Snapshots the recent conversation turns plus live `git status` and `git diff`
//! from the session's workspace, then asks an independent reviewer model
//! (`routing.review_model` -> `routing.subagent_model` -> active chat model) for
//! a structured senior code review without polluting the active turn's tool loop.

use std::path::Path;
use std::process::{Command, Stdio};

use zerith_providers::{Cancel, ChatMessage, ChatRequest, Client, ProviderError};
use zerith_sessions::{Role, Store};

use crate::{Result, RunError, TurnContext};

const MAX_EXCERPT_MESSAGES: usize = 10;
const MAX_MSG_CHARS: usize = 3_000;

/// A review part holds at most this many files and this much diff: a big
/// change is reviewed in parts, each whole, instead of cut at a size (the
/// diff used to stop at 24k characters, and a new project's files, never in
/// `git diff`, were not reviewed at all). After open-code-review's file
/// bundles (Apache-2.0); the code is Zerith's.
const MAX_GROUP_FILES: usize = 10;
const GROUP_CHARS: usize = 22_000;
/// Parts per `/review`: one model call each.
const MAX_GROUPS: usize = 6;
/// A new file goes in with its text, up to this much.
const NEW_FILE_CHARS: usize = 16_000;
const MAX_UNTRACKED: usize = 80;
fn read_prefix(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(8192));
    f.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}

const LOCKFILES: &[&str] = &[
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "cargo.lock",
    "poetry.lock",
    "go.sum",
    "composer.lock",
    "gemfile.lock",
    "bun.lockb",
];

const REVIEW_SYSTEM_PROMPT: &str = "\
Você é um revisor técnico sênior e AppSec independente (comando /review do Zerith). \
Revise o trabalho apresentado no trecho recente da conversa e as alterações reais do repositório \
(diff dos arquivos alterados; arquivo novo vem inteiro, como linhas adicionadas).\n\
Entregue uma revisão objetiva em português do Brasil com as seções:\n\
1. **Resumo do que foi alterado**\n\
2. **Defeitos, bugs ou riscos reais** (diga claramente se não encontrou problemas)\n\
3. **Segurança (AppSec)** — verifique ativamente: autenticação/autorização por recurso (IDOR, falha aberta), \
injeção (SQL/comando/XSS/template/path traversal), SSRF e open redirect, upload inseguro (tipo, tamanho, nome), \
criptografia/JWT/cookies (`HttpOnly`/`Secure`/`SameSite`)/CSRF/CORS (`*` com credenciais), TLS desabilitado \
(`verify=False`, `rejectUnauthorized: false`, `InsecureSkipVerify: true`), desserialização insegura \
(`pickle`/`yaml.load`/`eval`), segredos ou fallbacks inseguros hardcoded, vazamento em logs/erros e \
condições de corrida (TOCTOU). Para cada achado, descreva o cenário concreto de exploração e a correção mínima; \
se não encontrar problemas de segurança no diff, declare isso explicitamente.\n\
4. **O que foi verificado vs. o que só foi lido/suposto**\n\
5. **Veredito e próximos passos recomendados**\n\
Para apontar o lugar de um defeito, escreva o marcador [[caminho/do/arquivo | trecho]], em que \
trecho é UMA linha do código copiada exatamente como está no diff, sem o + ou - do início: o Zerith \
troca o marcador por arquivo:linha. Não escreva números de linha você mesmo.";

#[derive(Debug, Clone)]
pub struct ReviewAnswer {
    pub text: String,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_read_tokens: u64,
}

fn run_git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// One changed file and its diff; a new file's diff is its whole text as
/// added lines.
#[derive(Debug, Clone)]
pub(crate) struct Change {
    pub path: String,
    pub diff: String,
    pub new: bool,
}

fn is_lockfile(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    LOCKFILES.contains(&name.to_ascii_lowercase().as_str())
}

/// Every changed file under `workspace`: tracked ones with their diff
/// (staged and not), untracked ones (not ignored) as new files. Lockfiles,
/// binaries and new files past [`MAX_UNTRACKED`] go to the second list, with
/// why.
pub(crate) fn changes(workspace: &Path) -> (Vec<Change>, Vec<String>) {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    if !workspace.is_dir() {
        return (out, skipped);
    }
    let names = |args: &[&str]| -> Vec<String> {
        let mut a = vec!["-c", "core.quotepath=off"];
        a.extend_from_slice(args);
        run_git(workspace, &a)
            .map(|s| s.lines().map(|l| l.trim().to_string()).collect())
            .unwrap_or_default()
    };
    let mut tracked = names(&["diff", "--name-only", "--relative"]);
    for p in names(&["diff", "--cached", "--name-only", "--relative"]) {
        if !tracked.contains(&p) {
            tracked.push(p);
        }
    }
    for p in tracked {
        if is_lockfile(&p) {
            skipped.push(format!("{p} (lockfile)"));
            continue;
        }
        let diff = [
            run_git(workspace, &["diff", "--cached", "--no-color", "--", &p]),
            run_git(workspace, &["diff", "--no-color", "--", &p]),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
        if diff.is_empty() {
            continue;
        }
        if diff.contains("Binary files") && diff.lines().count() < 8 {
            skipped.push(format!("{p} (binário)"));
            continue;
        }
        out.push(Change {
            path: p,
            diff,
            new: false,
        });
    }
    for (i, p) in names(&["ls-files", "--others", "--exclude-standard"])
        .into_iter()
        .enumerate()
    {
        if i >= MAX_UNTRACKED {
            skipped.push(format!("{p} (além de {MAX_UNTRACKED} arquivos novos)"));
            continue;
        }
        if is_lockfile(&p) {
            skipped.push(format!("{p} (lockfile)"));
            continue;
        }
        let Some(bytes) = read_prefix(&workspace.join(&p), NEW_FILE_CHARS + 1024) else {
            continue;
        };
        if bytes.iter().take(8_000).any(|b| *b == 0) {
            skipped.push(format!("{p} (binário)"));
            continue;
        }
        let mut diff = format!("--- /dev/null\n+++ b/{p}\n");
        for l in String::from_utf8_lossy(&bytes).lines() {
            if diff.len() > NEW_FILE_CHARS {
                diff.push_str("... [arquivo novo cortado aqui]\n");
                break;
            }
            diff.push('+');
            diff.push_str(l);
            diff.push('\n');
        }
        out.push(Change {
            path: p,
            diff,
            new: true,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    (out, skipped)
}

/// The names of the changed files under `workspace` (tracked and new, not
/// ignored), lockfiles left out: [`changes`] without the diffs.
pub(crate) fn changed_paths(workspace: &Path) -> Vec<String> {
    if !workspace.is_dir() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for args in [
        &["diff", "--name-only", "--relative"][..],
        &["diff", "--cached", "--name-only", "--relative"],
        &["ls-files", "--others", "--exclude-standard"],
    ] {
        let mut a = vec!["-c", "core.quotepath=off"];
        a.extend_from_slice(args);
        for p in run_git(workspace, &a).unwrap_or_default().lines() {
            let p = p.trim().to_string();
            if !p.is_empty() && !is_lockfile(&p) && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// The changes in parts of at most [`MAX_GROUP_FILES`] files and about
/// [`GROUP_CHARS`] of diff, neighbours (by path) together; past
/// [`MAX_GROUPS`] parts the rest is returned as left out.
fn groups(changes: &[Change]) -> (Vec<Vec<usize>>, Vec<usize>) {
    let mut parts: Vec<Vec<usize>> = Vec::new();
    let mut left = Vec::new();
    let mut size = 0;
    for (i, c) in changes.iter().enumerate() {
        let len = c.diff.len().min(GROUP_CHARS);
        let fresh = parts
            .last()
            .is_none_or(|g| g.len() >= MAX_GROUP_FILES || size + len > GROUP_CHARS);
        if fresh {
            if parts.len() >= MAX_GROUPS {
                left.push(i);
                continue;
            }
            parts.push(Vec::new());
            size = 0;
        }
        if let Some(g) = parts.last_mut() {
            g.push(i);
        }
        size += len;
    }
    (parts, left)
}

fn diff_block(c: &Change) -> String {
    let mut d: String = c.diff.chars().take(GROUP_CHARS).collect();
    if d.len() < c.diff.len() {
        d.push_str("\n... [diff deste arquivo cortado]");
    }
    format!(
        "### {}{}\n```diff\n{d}\n```",
        c.path,
        if c.new { " (novo)" } else { "" }
    )
}

/// Replaces each `[[path | quote]]` the reviewer wrote with `path:line`,
/// found by the quoted code, not by a line number the model guessed. The
/// named file first (matched by path suffix), then the other changed files
/// (a finding filed under the wrong file); not found, the path stays and
/// says so. After open-code-review's quote resolver (Apache-2.0); the code
/// is Zerith's.
pub(crate) fn place_markers(text: &str, workspace: &Path, changes: &[Change]) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(a) = rest.find("[[") {
        let Some(len) = rest[a..].find("]]") else {
            break;
        };
        let inner = &rest[a + 2..a + len];
        out.push_str(&rest[..a]);
        let (path, quote) = inner.split_once('|').map_or((inner, ""), |(p, q)| (p, q));
        let path = path.trim().trim_matches('`').trim();
        let quote = quote.trim().trim_matches('`').trim();
        out.push_str(&match locate_quote(workspace, path, quote, changes) {
            Some((p, line)) => format!("`{p}:{line}`"),
            None if quote.is_empty() => format!("`{path}`"),
            None => {
                let mut q: String = quote.chars().take(60).collect();
                if q.len() < quote.len() {
                    q.push('…');
                }
                format!("`{path}` (trecho não localizado: `{q}`)")
            }
        });
        rest = &rest[a + len + 2..];
    }
    out.push_str(rest);
    out
}

fn locate_quote(
    workspace: &Path,
    path: &str,
    quote: &str,
    changes: &[Change],
) -> Option<(String, usize)> {
    if quote.is_empty() {
        return None;
    }
    let norm = |s: &str| s.replace('\\', "/").trim_start_matches("./").to_lowercase();
    let want = norm(path);
    let named = changes
        .iter()
        .map(|c| c.path.as_str())
        .find(|c| {
            let c = norm(c);
            c == want || c.ends_with(&format!("/{want}")) || want.ends_with(&format!("/{c}"))
        })
        .unwrap_or(path);
    let in_file = |p: &str| -> Option<usize> {
        let text = std::fs::read_to_string(workspace.join(p)).ok()?;
        let added = changes
            .iter()
            .find(|c| c.path == p)
            .map(|c| added_lines(&c.diff))
            .unwrap_or_default();
        find_line(&text, quote, &added)
    };
    if let Some(l) = in_file(named) {
        return Some((named.to_string(), l));
    }
    changes
        .iter()
        .filter(|c| c.path != named)
        .find_map(|c| in_file(&c.path).map(|l| (c.path.clone(), l)))
}

/// The 1-based line of `text` that `quote` is, whitespace collapsed: equal
/// first, then containing it (8+ characters); among several, one of
/// `prefer` (the lines the change added) wins. A quote of several lines is
/// found by its first.
fn find_line(text: &str, quote: &str, prefer: &[usize]) -> Option<usize> {
    let collapse = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let first = quote.lines().map(str::trim).find(|l| !l.is_empty())?;
    let q = collapse(first.strip_prefix(['+', '-']).unwrap_or(first));
    if q.is_empty() {
        return None;
    }
    let lines: Vec<String> = text.lines().map(collapse).collect();
    let pick = |hits: Vec<usize>| {
        hits.iter()
            .copied()
            .find(|h| prefer.contains(h))
            .or(hits.first().copied())
    };
    let equal: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i] == q)
        .map(|i| i + 1)
        .collect();
    if !equal.is_empty() {
        return pick(equal);
    }
    if q.chars().count() < 8 {
        return None;
    }
    let part: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].contains(&q))
        .map(|i| i + 1)
        .collect();
    pick(part)
}

/// Line numbers (new side) of the lines a diff adds.
fn added_lines(diff: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut n = 0usize;
    for l in diff.lines() {
        if let Some(h) = l.strip_prefix("@@ ") {
            n = h
                .split_whitespace()
                .find_map(|t| t.strip_prefix('+'))
                .and_then(|t| t.split(',').next()?.parse().ok())
                .unwrap_or(0);
            continue;
        }
        if n == 0 || l.starts_with("+++") || l.starts_with("---") {
            continue;
        }
        if l.starts_with('+') {
            out.push(n);
            n += 1;
        } else if !l.starts_with('-') {
            n += 1;
        }
    }
    out
}

/// Resolves which model `/review` should run on:
/// `routing.review_model` -> `routing.subagent_model` -> `fallback_model`.
pub fn resolve_review_model<'a>(
    settings: Option<&'a zerith_core::Settings>,
    fallback_model: &'a str,
) -> &'a str {
    let non_empty = |v: Option<&'a str>| v.map(str::trim).filter(|s| !s.is_empty());
    settings
        .and_then(|s| {
            non_empty(s.routing.review_model.as_deref())
                .or_else(|| non_empty(s.routing.subagent_model.as_deref()))
        })
        .unwrap_or(fallback_model)
}

/// Runs an independent `/review` over the session's recent turns and current
/// workspace git diff.
pub fn run(
    store: &Store,
    client: &Client,
    ctx: TurnContext<'_>,
    session_id: &str,
    fallback_model: &str,
    focus: &str,
    cancel: &Cancel,
) -> Result<ReviewAnswer> {
    let _ = store
        .session(session_id)?
        .ok_or_else(|| RunError::NoSession(session_id.into()))?;

    let rows = store.history_rows(session_id, 40)?;
    let mut excerpt: Vec<String> = rows
        .into_iter()
        .rev()
        .filter(|m| matches!(m.role, Role::User | Role::Assistant))
        .filter(|m| !m.content.trim().is_empty())
        .filter(|m| {
            m.raw.as_ref().is_none_or(|r| {
                r.get("dynamic_reminder").is_none()
                    && r.get("tool_context").is_none()
                    && r.get("hook_context").is_none()
            })
        })
        .take(MAX_EXCERPT_MESSAGES)
        .map(|m| {
            let who = match m.role {
                Role::User => "Usuário",
                Role::Assistant => "Assistente",
                _ => "Msg",
            };
            let body: String = m.content.trim().chars().take(MAX_MSG_CHARS).collect();
            format!("**{who}:** {body}")
        })
        .collect();
    excerpt.reverse();

    let workspace = ctx.project_dir;
    let (changes, mut skipped) = workspace.map(changes).unwrap_or_default();
    let status = workspace
        .and_then(|w| run_git(w, &["-c", "core.quotepath=off", "status", "--short"]))
        .unwrap_or_default();
    let (parts, left) = groups(&changes);
    for &i in &left {
        skipped.push(format!("{} (além de {MAX_GROUPS} partes)", changes[i].path));
    }

    let focus = focus.trim();
    let mut head = Vec::new();
    if !focus.is_empty() {
        head.push(format!("## Foco pedido pelo usuário\n{focus}"));
    }
    if !excerpt.is_empty() {
        head.push(format!(
            "## Trecho recente da conversa\n{}",
            excerpt.join("\n\n")
        ));
    }
    if head.is_empty() && changes.is_empty() {
        return Ok(ReviewAnswer {
            text: "Nada para revisar ainda: sem histórico recente nem alterações git no workspace."
                .into(),
            model: fallback_model.to_string(),
            prompt_tokens: 0,
            completion_tokens: 0,
            cache_read_tokens: 0,
        });
    }

    let chosen_spec = resolve_review_model(ctx.settings, fallback_model);
    let mut gateway = match ctx.settings {
        Some(st) => crate::resolve_gateway(st, chosen_spec, client.config()).0,
        None => zerith_providers::Gateway::new(Vec::new()),
    };
    if gateway.candidates.is_empty() {
        gateway = crate::agent::default_gateway(client, chosen_spec);
    }
    gateway.final_retry = Some(client.retry_policy());

    // One request per part; with no changes, one over the conversation.
    let total = parts.len().max(1);
    let all: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
    let mut answer = ReviewAnswer {
        text: String::new(),
        model: chosen_spec.to_string(),
        prompt_tokens: 0,
        completion_tokens: 0,
        cache_read_tokens: 0,
    };
    let mut sections = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut failed_files = 0usize;
    for k in 0..total {
        let files: Vec<&Change> = parts
            .get(k)
            .map(|g| g.iter().map(|&i| &changes[i]).collect())
            .unwrap_or_default();
        let mut body = head.clone();
        if !files.is_empty() {
            let mut block = String::from("## Alterações atuais no workspace\n");
            if k == 0 && !status.is_empty() {
                block.push_str(&format!(
                    "### git status --short\n```text\n{status}\n```\n\n"
                ));
            }
            if total > 1 {
                let mine: Vec<&str> = files.iter().map(|c| c.path.as_str()).collect();
                let others: Vec<&str> = all.iter().copied().filter(|p| !mine.contains(p)).collect();
                block.push_str(&format!(
                    "Parte {} de {total}: revise só os arquivos desta parte. Os outros arquivos alterados, revisados em outras partes: {}.\n\n",
                    k + 1,
                    others.join(", ")
                ));
            }
            block.push_str(
                &files
                    .iter()
                    .map(|c| diff_block(c))
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            );
            body.push(block);
        }
        let req = ChatRequest::new(
            chosen_spec,
            vec![
                ChatMessage::system(REVIEW_SYSTEM_PROMPT),
                ChatMessage::user(body.join("\n\n")),
            ],
        )
        .max_tokens(2048);
        let out = gateway.complete_with(
            &req,
            cancel,
            |c| {
                store
                    .is_account_available(
                        &c.account_id,
                        c.window_hours,
                        c.quota_tokens,
                        c.quota_requests,
                    )
                    .unwrap_or(true)
            },
            |_, _, _| {},
        );
        let names = files
            .iter()
            .map(|c| c.path.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        match out {
            Ok(out) => {
                if let Some(u) = out.value.usage.as_ref() {
                    answer.prompt_tokens += u.prompt_tokens;
                    answer.completion_tokens += u.completion_tokens;
                    answer.cache_read_tokens += u.cache_read_tokens;
                }
                answer.model = out.model;
                let text = workspace.map_or_else(
                    || out.value.text.trim().to_string(),
                    |w| place_markers(out.value.text.trim(), w, &changes),
                );
                sections.push(if total > 1 {
                    format!("## Parte {} de {total} ({names})\n\n{text}", k + 1)
                } else {
                    text
                });
            }
            Err(ProviderError::Cancelled) => return Err(ProviderError::Cancelled.into()),
            // One part failing does not lose the others; with no part left,
            // the error is the answer.
            Err(e) if total > 1 => {
                failed_files += files.len();
                failed.push(format!("{names} (falhou: {e})"));
            }
            Err(e) => return Err(e.into()),
        }
    }
    if sections.is_empty() {
        return Err(RunError::Provider(ProviderError::Transport(format!(
            "nenhuma parte da revisão respondeu: {}",
            failed.join("; ")
        ))));
    }
    answer.text = sections.join("\n\n");
    // What was and was not reviewed, whenever it is not simply "everything,
    // in one go".
    let reviewed = changes.len() - left.len() - failed_files;
    if total > 1 || !skipped.is_empty() || !failed.is_empty() {
        let mut note = format!(
            "\n\n---\n**Cobertura:** {reviewed} de {} arquivos alterados revisados",
            changes.len() + skipped.len() - left.len()
        );
        if total > 1 {
            note.push_str(&format!(", em {total} partes"));
        }
        note.push('.');
        let out: Vec<String> = skipped.into_iter().chain(failed).collect();
        if !out.is_empty() {
            note.push_str(&format!(" Fora da revisão: {}.", out.join("; ")));
        }
        answer.text.push_str(&note);
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .current_dir(dir)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        git(d, &["init", "-q"]);
        git(d, &["config", "user.email", "t@example.invalid"]);
        git(d, &["config", "user.name", "t"]);
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/lib.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        git(d, &["add", "."]);
        git(d, &["commit", "-q", "-m", "init"]);
        dir
    }

    /// A new project's files are not in `git diff`: they used to reach the
    /// review as names in `git status` only.
    #[test]
    fn new_files_go_in_whole_and_lockfiles_and_binaries_stay_out() {
        let dir = repo();
        let d = dir.path();
        std::fs::write(d.join("src/lib.rs"), "fn a() {}\nfn b() { todo!() }\n").unwrap();
        std::fs::write(
            d.join("src/db.rs"),
            "pub fn open() -> Pool {\n    Pool::new()\n}\n",
        )
        .unwrap();
        std::fs::write(d.join("Cargo.lock"), "# lock\n").unwrap();
        std::fs::write(d.join("logo.png"), [0u8, 1, 2, 3]).unwrap();
        let (changes, skipped) = changes(d);
        let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["src/db.rs", "src/lib.rs"]);
        let db = &changes[0];
        assert!(
            db.new && db.diff.contains("+    Pool::new()"),
            "{}",
            db.diff
        );
        assert!(changes[1].diff.contains("+fn b() { todo!() }"));
        assert!(
            skipped.iter().any(|s| s.starts_with("Cargo.lock")),
            "{skipped:?}"
        );
        assert!(
            skipped.iter().any(|s| s.starts_with("logo.png")),
            "{skipped:?}"
        );
    }

    #[test]
    fn a_big_change_is_reviewed_in_parts_not_cut() {
        let small = |i: usize| Change {
            path: format!("f{i:02}.rs"),
            diff: "+x\n".repeat(10),
            new: true,
        };
        let many: Vec<Change> = (0..25).map(small).collect();
        let (parts, left) = groups(&many);
        assert_eq!(parts.iter().map(Vec::len).collect::<Vec<_>>(), [10, 10, 5]);
        assert!(left.is_empty());
        // By size: two big files do not share a part.
        let big = |i: usize| Change {
            path: format!("b{i}.rs"),
            diff: "+y".repeat(GROUP_CHARS / 2 + 100),
            new: true,
        };
        let (parts, _) = groups(&[big(1), big(2)]);
        assert_eq!(parts.len(), 2);
        // Past the part cap, the rest is named as left out.
        let lots: Vec<Change> = (0..MAX_GROUPS * MAX_GROUP_FILES + 3).map(small).collect();
        let (parts, left) = groups(&lots);
        assert_eq!(parts.len(), MAX_GROUPS);
        assert_eq!(left.len(), 3);
    }

    #[test]
    fn a_marker_becomes_file_and_line_found_by_the_quoted_code() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::create_dir_all(d.join("server/src")).unwrap();
        let api = "use x;\n\nfn handle() {\n    let t = timeout(30);\n    send(t);\n}\n\nfn other() {\n    let t = timeout(30);\n}\n";
        std::fs::write(d.join("server/src/api.rs"), api).unwrap();
        std::fs::write(
            d.join("README.md"),
            "# App\n\nRode `cargo run -- --port 8080`.\n",
        )
        .unwrap();
        let changes = vec![
            Change {
                path: "README.md".into(),
                diff: "--- /dev/null\n+++ b/README.md\n+# App\n".into(),
                new: true,
            },
            Change {
                path: "server/src/api.rs".into(),
                // Only the second `timeout(30)` (line 9) is new.
                diff: "@@ -6,3 +6,5 @@\n }\n \n fn other() {\n+    let t = timeout(30);\n }\n"
                    .into(),
                new: false,
            },
        ];
        let text = "Bug em [[src/api.rs | let t = timeout(30);]] e no [[README.md|Rode `cargo run -- --port 8080`.]]; \
                    também [[api.rs | send(t);]]. Errado: [[README.md | send(t);]]. Sumiu: [[api.rs | nada assim]]. Só [[README.md]].";
        let out = place_markers(text, d, &changes);
        assert!(
            out.contains("`server/src/api.rs:9`"),
            "the added one wins: {out}"
        );
        assert!(out.contains("`README.md:3`"), "{out}");
        assert!(out.contains("também `server/src/api.rs:5`"), "{out}");
        // Filed under the wrong file: found in the file that has it.
        assert!(out.contains("Errado: `server/src/api.rs:5`"), "{out}");
        assert!(
            out.contains("`api.rs` (trecho não localizado: `nada assim`)"),
            "{out}"
        );
        assert!(out.contains("Só `README.md`."), "{out}");
        assert!(!out.contains("[["), "{out}");
    }

    #[test]
    fn resolve_review_model_prefers_review_then_subagent_then_fallback() {
        let mut s = zerith_core::Settings::default();
        assert_eq!(
            resolve_review_model(Some(&s), "deepseek-chat"),
            "deepseek-chat"
        );
        s.routing.subagent_model = Some("codex:gpt-5-codex".into());
        assert_eq!(
            resolve_review_model(Some(&s), "deepseek-chat"),
            "codex:gpt-5-codex"
        );
        s.routing.review_model = Some("anthropic:claude-opus-4-6".into());
        assert_eq!(
            resolve_review_model(Some(&s), "deepseek-chat"),
            "anthropic:claude-opus-4-6"
        );
    }

    #[test]
    fn read_prefix_bounds_untracked_file_allocation() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("huge.txt");
        std::fs::write(&big, vec![b'a'; 50_000]).unwrap();
        let got = read_prefix(&big, 1024).unwrap();
        assert_eq!(got.len(), 1024);
    }
}
