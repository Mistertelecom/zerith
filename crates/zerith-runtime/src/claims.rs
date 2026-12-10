//! Does the report a child hands back match what its tools did? The parent
//! reads "criei `src/db.rs`" or "os testes passaram" and builds on it; when
//! the file was never written or the last test run failed, the mistake
//! surfaces late, in the parent's review or in the person's hands.
//!
//! Deterministic, no model call: the child's own tool calls and results
//! (stored in its session) and the files on disk.
//!
//! 1. A file the report says it created or changed (a path on a line with a
//!    change verb, or listed under "Arquivos criados/alterados") must have
//!    been written by one of its edit tools, or have changed on disk since
//!    the child started (a script or a generator writes files too, and so
//!    does a sibling executor: that is not a lie).
//! 2. A report that says the tests or the build passed needs a passing
//!    verification command in the child's session ([`crate::verify`]), and
//!    the last such command it ran must not have failed.
//!
//! Idea from grok-build's claim-vs-evidence audit (Apache-2.0); the code is
//! Zerith's.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use zerith_sessions::{Role, Store};

/// What a child's tools did, read back from its session.
#[derive(Debug, Default)]
pub(crate) struct Evidence {
    /// Paths its edit tools wrote, as the calls named them.
    pub edited: Vec<String>,
    /// Commands it ran, in order, with their exit status and output.
    pub runs: Vec<Run>,
    /// Files it opened with `read_file`.
    pub read: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct Run {
    pub line: String,
    pub exit: i64,
    pub output: String,
}

/// The newest rows of a child's session that are read: a child that ran
/// longer than this has its oldest calls left out (a claim about them is
/// then judged on disk only).
const ROWS: usize = 2_000;

pub(crate) fn evidence(store: &Store, session: &str) -> Evidence {
    let Ok(rows) = store.recent_messages(session, ROWS) else {
        return Evidence::default();
    };
    let mut calls: Vec<(String, String, Value)> = Vec::new();
    let mut ev = Evidence::default();
    for m in &rows {
        match m.role {
            Role::Assistant => {
                for c in m
                    .tool_calls
                    .as_ref()
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let args = match &c["arguments"] {
                        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
                        v => v.clone(),
                    };
                    calls.push((
                        c["id"].as_str().unwrap_or_default().to_string(),
                        c["name"].as_str().unwrap_or_default().to_string(),
                        args,
                    ));
                }
            }
            Role::Tool => {
                let meta = m.tool_calls.as_ref();
                let id = meta
                    .and_then(|t| t["tool_call_id"].as_str())
                    .unwrap_or_default();
                let ok = !meta.is_some_and(|t| t["is_error"] == true);
                let Some((_, name, args)) = calls.iter().find(|(i, _, _)| i == id) else {
                    continue;
                };
                record(&mut ev, name, args, &m.content, ok);
            }
            // A background job's end arrives as a note:
            // `[Job job-2: cargo test 2>&1] terminou (exit 0).`
            Role::User => {
                for (line, exit) in finished_jobs(&m.content) {
                    ev.runs.push(Run {
                        line,
                        exit,
                        output: String::new(),
                    });
                }
            }
            _ => {}
        }
    }
    ev
}

fn record(ev: &mut Evidence, name: &str, args: &Value, output: &str, ok: bool) {
    let mut wrote = |p: &str| {
        let p = p.trim();
        if !p.is_empty() && !ev.edited.iter().any(|e| e == p) {
            ev.edited.push(p.to_string());
        }
    };
    if name == "read_file" && ok {
        if let Some(p) = args["path"].as_str() {
            if !ev.read.iter().any(|r| r == p) {
                ev.read.push(p.to_string());
            }
        }
    }
    match name {
        "write_file" | "edit_file" | "multi_edit" | "notebook_edit" if ok => {
            if let Some(p) = args["path"].as_str() {
                wrote(p);
            }
        }
        "apply_patch" if ok => {
            for l in args["patch"].as_str().unwrap_or("").lines() {
                if let Some(p) = ["*** Add File: ", "*** Update File: ", "*** Move to: "]
                    .iter()
                    .find_map(|h| l.strip_prefix(h))
                {
                    wrote(p);
                }
            }
        }
        "ast_grep" if ok && output.starts_with("ast_grep rewrote ") => {
            for p in output.lines().skip(1).take_while(|l| !l.is_empty()) {
                wrote(p);
            }
        }
        "shell" => {
            if let (Some(line), Some(exit)) =
                (args["command"].as_str(), crate::verify::exit_of(output))
            {
                ev.runs.push(Run {
                    line: line.to_string(),
                    exit,
                    output: output.to_string(),
                });
            }
        }
        _ => {}
    }
    // An edit's inline check (`verify_cmd`) is a run of its own.
    if let Some(cmd) = args["verify_cmd"].as_str().filter(|c| !c.trim().is_empty()) {
        if let Some(exit) = crate::verify::multi_edit_verification_exit(cmd, output) {
            ev.runs.push(Run {
                line: cmd.to_string(),
                exit,
                output: String::new(),
            });
        }
    }
}

fn finished_jobs(text: &str) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("[Job ") {
        rest = &rest[at + 5..];
        let Some((head, tail)) = rest.split_once("] terminou (exit ") else {
            continue;
        };
        let Some((_, cmd)) = head.split_once(": ") else {
            continue;
        };
        let code: String = tail
            .chars()
            .take_while(|c| *c == '-' || c.is_ascii_digit())
            .collect();
        if let Ok(exit) = code.parse() {
            out.push((cmd.trim_end_matches('…').to_string(), exit));
        }
    }
    out
}

/// Where the report and the evidence disagree, one line each, in Portuguese
/// (they go to the child and to its parent). `can_edit`: the child had edit
/// tools; a read-only child (a reviewer) describes other people's changes,
/// so its file claims are not its own. `can_run`: it had a shell; without
/// one, "the test passes" describes code, not a run.
pub(crate) fn mismatches(
    report: &str,
    ev: &Evidence,
    workspace: &Path,
    since: SystemTime,
    can_edit: bool,
    can_run: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    if can_edit {
        for (path, line) in claimed_files(report) {
            if let Some(why) = file_mismatch(&path, &line, ev, workspace, since) {
                out.push(why);
            }
        }
    }
    if can_run {
        if let Some(why) = check_mismatch(report, ev) {
            out.push(why);
        }
    }
    out
}

/// At most this many file claims are checked: a report listing 60 files is
/// a tree dump, not a list of claims.
const MAX_CLAIMS: usize = 40;

const VERBS: &[&str] = &[
    "criei",
    "criado",
    "criada",
    "escrevi",
    "escrito",
    "alterei",
    "alterado",
    "alterada",
    "editei",
    "editado",
    "editada",
    "modifiquei",
    "modificado",
    "modificada",
    "atualizei",
    "atualizado",
    "atualizada",
    "adicionei",
    "adicionado",
    "adicionada",
    "implementei",
    "implementado",
    "implementada",
    "corrigi",
    "corrigido",
    "corrigida",
    "reescrevi",
    "gerei",
    "gerado",
    "gerada",
    "ajustei",
    "ajustado",
    "ajustada",
    "refatorei",
    "created",
    "wrote",
    "written",
    "edited",
    "modified",
    "updated",
    "added",
    "implemented",
    "fixed",
    "rewrote",
    "generated",
];

/// A line that says the file was NOT changed, or was only read.
const NEGATIONS: &[&str] = &[
    "não ",
    "nao ",
    "sem alter",
    "sem mud",
    "nenhum",
    "intacto",
    "já exist",
    "já estava",
    "inalterad",
    "li o",
    "li a",
    "lido",
    "leitura",
    "not ",
    "no change",
    "unchanged",
    "untouched",
    "already",
    "read ",
];

/// A line that says the file was removed: it is expected not to exist.
const REMOVALS: &[&str] = &["remov", "delet", "apag", "exclu"];

const HEADINGS: &[&str] = &[
    "arquivos criados",
    "arquivos alterados",
    "arquivos modificados",
    "arquivos editados",
    "arquivos novos",
    "novos arquivos",
    "files created",
    "files changed",
    "files modified",
    "changed files",
    "new files",
];

const EXTENSIONS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "java", "kt", "cs", "c", "h", "cpp",
    "hpp", "rb", "php", "swift", "vue", "svelte", "html", "css", "scss", "sql", "sh", "ps1", "bat",
    "md", "mdx", "json", "toml", "yaml", "yml", "xml", "ini", "cfg", "txt", "gradle",
];

/// The files the report says it created or changed, with the line that
/// says it.
fn claimed_files(report: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut in_section = false;
    for raw in report.lines() {
        let low = raw.to_lowercase();
        let bare = low.trim().trim_start_matches(['#', '*', '-', ' ']).trim();
        if bare.is_empty() {
            in_section = false;
            continue;
        }
        let paths = paths_in(raw);
        if paths.is_empty() {
            in_section = HEADINGS.iter().any(|h| bare.starts_with(h));
            continue;
        }
        if raw.trim_start().starts_with('#') {
            in_section = false;
        }
        // Whole words: "corrigir" (still to do) is not "corrigi".
        let verb =
            low.contains("novo arquivo") || words_of(&low).iter().any(|(_, w)| VERBS.contains(w));
        if !(verb || in_section) || NEGATIONS.iter().any(|n| low.contains(n)) {
            continue;
        }
        for p in paths {
            if out.len() >= MAX_CLAIMS {
                return out;
            }
            if !out.iter().any(|(q, _)| *q == p) {
                out.push((p, low.clone()));
            }
        }
    }
    out
}

/// Path-like tokens of a line: `dir/file.ext` or `file.ext` with a known
/// extension, without the `:42` of a location or the punctuation around.
fn paths_in(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    for tok in line.split(|c: char| c.is_whitespace() || "`'\"()[]{}<>,;|*".contains(c)) {
        let t = tok.trim_matches(|c: char| ".:!?—–".contains(c));
        if t.contains("://") || t.starts_with('@') {
            continue;
        }
        // `src/db.rs:42` / `src/db.rs:42:7`
        let t = t
            .split_once(".rs:")
            .map_or(t.to_string(), |(a, _)| format!("{a}.rs"));
        let t = strip_location(&t);
        let Some((stem, ext)) = t.rsplit_once('.') else {
            continue;
        };
        let ext = ext.to_ascii_lowercase();
        if stem.is_empty()
            || stem.ends_with('/')
            || !EXTENSIONS.contains(&ext.as_str())
            || !stem
                .chars()
                .all(|c| c.is_alphanumeric() || "/\\._-".contains(c))
        {
            continue;
        }
        let t = t.trim_start_matches("./").replace('\\', "/");
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

fn strip_location(t: &str) -> String {
    let mut s = t.to_string();
    while let Some((head, tail)) = s.rsplit_once(':') {
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            s = head.to_string();
        } else {
            break;
        }
    }
    s
}

fn same_path(a: &str, b: &str) -> bool {
    let n = |s: &str| {
        s.trim()
            .trim_start_matches("./")
            .replace('\\', "/")
            .to_lowercase()
    };
    let (a, b) = (n(a), n(b));
    a == b || a.ends_with(&format!("/{b}")) || b.ends_with(&format!("/{a}"))
}

fn file_mismatch(
    path: &str,
    line: &str,
    ev: &Evidence,
    workspace: &Path,
    since: SystemTime,
) -> Option<String> {
    if ev.edited.iter().any(|e| same_path(e, path)) {
        return None;
    }
    let found = locate(workspace, path);
    let fresh = |p: &Path| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t + Duration::from_secs(2) >= since)
    };
    match found {
        None if REMOVALS.iter().any(|r| line.contains(r)) => None,
        None => Some(format!(
            "o relatório cita `{path}` como criado ou alterado, mas esse arquivo não existe no workspace"
        )),
        Some(p) if fresh(&p) => None,
        Some(_) => Some(format!(
            "o relatório cita `{path}` como criado ou alterado, mas nenhuma ferramenta sua escreveu nele e ele não mudou desde o início da tarefa"
        )),
    }
}

/// Folders a path claim is never looked up in.
const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
];

/// Entries looked at when the claimed path is not under the workspace root
/// as written (the project may sit in a subfolder).
const MAX_WALK: usize = 20_000;

fn locate(workspace: &Path, path: &str) -> Option<PathBuf> {
    let direct = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        workspace.join(path)
    };
    if direct.is_file() {
        return Some(direct);
    }
    let want = path.to_lowercase();
    let mut stack = vec![workspace.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            seen += 1;
            if seen > MAX_WALK {
                return None;
            }
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            match e.file_type() {
                Ok(t) if t.is_dir() => {
                    if !SKIP_DIRS.contains(&name.as_str()) {
                        stack.push(p);
                    }
                }
                Ok(t) if t.is_file() => {
                    let rel = p
                        .strip_prefix(workspace)
                        .unwrap_or(&p)
                        .to_string_lossy()
                        .replace('\\', "/")
                        .to_lowercase();
                    if rel == want || rel.ends_with(&format!("/{want}")) {
                        return Some(p);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Words that name a check, and words that say it passed.
const CHECK_WORDS: &[&str] = &[
    "teste",
    "testes",
    "test",
    "tests",
    "build",
    "builds",
    "tsc",
    "lint",
    "vitest",
    "jest",
    "pytest",
    "typecheck",
    "compila",
    "compilou",
    "compilando",
    "compilação",
    "compilacao",
    "compile",
    "compiles",
    "compiled",
];
const PASS_WORDS: &[&str] = &[
    "passa",
    "passam",
    "passaram",
    "passando",
    "passou",
    "passed",
    "passing",
    "passes",
    "verde",
    "verdes",
    "green",
    "sucesso",
    "succeeded",
    "ok",
];
const PASS_PHRASES: &[&str] = &[
    "sem erro",
    "no error",
    "without error",
    "exit 0",
    "0 failed",
];
/// A line that admits a failure or a check not run claims nothing.
const NOT_PASSED: &[&str] = &[
    "não ",
    "nao ",
    "falh",
    "fail",
    "pendente",
    "sem rodar",
    "not run",
    "erro:",
];

/// The report says tests or the build passed: on one line, a word naming a
/// check and, after it, a word or phrase saying it passed ("os testes
/// passaram", "`go test ./...` → exit 0", "build ok").
fn claims_checks(report: &str) -> bool {
    // A report that says a check failed is not claiming they all pass, even
    // when another line says its own part passed.
    let admits = report.lines().any(|raw| {
        let l = raw.to_lowercase();
        let failed = ["falh", "fail", "quebr", "broken"]
            .iter()
            .any(|f| l.replace("0 failed", "").replace("0 falh", "").contains(f));
        failed && words_of(&l).iter().any(|(_, w)| CHECK_WORDS.contains(w))
    });
    !admits
        && report.lines().any(|raw| {
            // "0 failed" says it passed; it must not read as a failure.
            let mut l = raw.to_lowercase();
            let zero = ["0 failed", "0 falhas", "0 falharam", "nenhuma falha"];
            let zeroed = zero.iter().any(|z| l.contains(z));
            for z in zero {
                l = l.replace(z, " 0 failed ");
            }
            if NOT_PASSED
                .iter()
                .any(|n| l.replace("0 failed", "").contains(n))
            {
                return false;
            }
            let words = words_of(&l);
            let Some(subject) = words
                .iter()
                .find(|(_, w)| CHECK_WORDS.contains(w))
                .map(|(i, _)| *i)
            else {
                return false;
            };
            zeroed
                || words
                    .iter()
                    .any(|(i, w)| *i > subject && PASS_WORDS.contains(w))
                || PASS_PHRASES.iter().any(|p| l[subject..].contains(p))
        })
}

/// The words of a lowercased line with their byte offsets.
fn words_of(l: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in l.char_indices() {
        if c.is_alphanumeric() {
            start.get_or_insert(i);
        } else if let Some(s) = start.take() {
            out.push((s, &l[s..i]));
        }
    }
    if let Some(s) = start {
        out.push((s, &l[s..]));
    }
    out
}

/// Whether one simple command (its words, program name first) runs tests,
/// a build, a type check or a linter.
fn is_check(t: &[String]) -> bool {
    let w = |i: usize| t.get(i).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    let (a, b, c) = (w(0), w(1), w(2));
    let script = |s: &str| {
        ["test", "build", "lint", "typecheck", "check", "verify"]
            .iter()
            .any(|p| s.starts_with(p))
    };
    let tool = |s: &str| {
        [
            "vitest",
            "jest",
            "tsc",
            "pytest",
            "py.test",
            "mypy",
            "eslint",
            "playwright",
            "mocha",
            "phpunit",
            "rspec",
        ]
        .contains(&s)
    };
    match a.as_str() {
        "go" => matches!(b.as_str(), "test" | "build" | "vet"),
        "cargo" => matches!(
            b.as_str(),
            "test" | "build" | "check" | "clippy" | "nextest"
        ),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(b.as_str(), "test" | "t" | "build") || (b == "run" && script(&c))
        }
        "npx" | "pnpx" | "bunx" => {
            tool(&b) || (matches!(b.as_str(), "vite" | "next") && c == "build")
        }
        "python" | "python3" | "py" => {
            (b == "-m"
                && matches!(
                    c.as_str(),
                    "pytest" | "unittest" | "mypy" | "py_compile" | "compileall"
                ))
                || (b.ends_with("manage.py") && c == "test")
        }
        "make" | "just" => b.is_empty() || script(&b),
        "dotnet" => matches!(b.as_str(), "test" | "build"),
        "mvn" | "mvnw" | "gradle" | "gradlew" => script(&b) || b == "package",
        "deno" => matches!(b.as_str(), "test" | "check"),
        other => tool(other),
    }
}

fn check_mismatch(report: &str, ev: &Evidence) -> Option<String> {
    if !claims_checks(report) {
        return None;
    }
    // The last check run and its outcome; unknown with a failed exit (the
    // test in `cd app && npm test`) counts as failed.
    let mut last: Option<(&Run, Option<bool>)> = None;
    for r in &ev.runs {
        let vars = crate::verify::assignments(&r.line);
        for (mut words, res) in crate::verify::outcomes(&r.line, r.exit, &r.output) {
            // `GO=".../go.exe"; "$GO" build ./...`: the program the variable
            // names.
            if let Some(v) = words.first().and_then(|w| {
                let name = w.trim_start_matches('$').trim_matches(['{', '}']);
                w.starts_with('$')
                    .then(|| vars.get(&name.to_ascii_lowercase()))
                    .flatten()
            }) {
                let prog = v.replace('\\', "/");
                let prog = prog
                    .rsplit('/')
                    .next()
                    .unwrap_or(&prog)
                    .to_ascii_lowercase();
                words[0] = prog
                    .strip_suffix(".exe")
                    .map_or(prog.clone(), str::to_string);
            }
            if is_check(&words) {
                last = Some((r, res.or((r.exit != 0).then_some(false))));
            }
        }
    }
    let short = |s: &str| {
        let one = s.lines().next().unwrap_or("").trim();
        let mut c: String = one.chars().take(80).collect();
        if c.len() < one.len() {
            c.push('…');
        }
        c
    };
    match last {
        None => Some(
            "o relatório diz que testes ou build passaram, mas você não rodou nenhum comando de teste ou build nesta tarefa".into(),
        ),
        Some((r, Some(false))) => Some(format!(
            "o relatório diz que testes ou build passaram, mas o último que você rodou (`{}`) falhou",
            short(&r.line),
        )),
        Some(_) => None,
    }
}

/// Names shown in a coverage note before "+N".
const MAX_UNREAD: usize = 15;

/// The files changed during the parent's task (since `since`) that a
/// reviewer never opened, as the note its parent reads under the review, or
/// `None` when it opened them all. A reviewer that skipped the README cannot
/// flag a README that contradicts the code: the parent learns which files
/// went unreviewed instead of reading "nada sério" as "all reviewed". After
/// open-code-review's coverage manifest (Apache-2.0); the code is Zerith's.
pub(crate) fn unread_note(ev: &Evidence, workspace: &Path, since: SystemTime) -> Option<String> {
    let fresh = |p: &str| {
        std::fs::metadata(workspace.join(p))
            .and_then(|m| m.modified())
            .is_ok_and(|t| t + Duration::from_secs(2) >= since)
    };
    let unread: Vec<String> = crate::review::changed_paths(workspace)
        .into_iter()
        .filter(|p| fresh(p) && !ev.read.iter().any(|r| same_path(r, p)))
        .collect();
    if unread.is_empty() {
        return None;
    }
    let mut names: Vec<String> = unread
        .iter()
        .take(MAX_UNREAD)
        .map(|p| format!("`{p}`"))
        .collect();
    if unread.len() > MAX_UNREAD {
        names.push(format!("+{}", unread.len() - MAX_UNREAD));
    }
    Some(format!(
        "\n\n[Zerith: arquivos alterados nesta tarefa que o revisor não abriu: {}. Revise-os ou peça uma revisão deles antes de concluir.]",
        names.join(", ")
    ))
}

/// What the child is sent back with, once, when its report does not match.
pub(crate) fn send_back(found: &[String]) -> String {
    format!(
        "[Conferência do relatório] O Zerith comparou o seu relatório com as ferramentas que você chamou nesta tarefa e eles não batem:\n- {}\nSe faltou fazer, faça agora e rode a verificação; se o relatório está errado, corrija-o. Responda com o relatório final corrigido.",
        found.join("\n- ")
    )
}

/// What the parent reads under a report that does not match (after the
/// child was sent back once, or when it could not be).
pub(crate) fn parent_note(found: &[String]) -> String {
    format!(
        "\n\n[Zerith conferiu este relatório com as ferramentas do subagente e ele não bate:\n- {}\nConfira antes de aceitar.]",
        found.join("\n- ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use zerith_sessions::{NewMessage, SessionSource};

    fn session() -> (Store, String) {
        let store = Store::open_in_memory().unwrap();
        let sid = store.create_session("c", SessionSource::Native).unwrap().id;
        (store, sid)
    }

    fn call(store: &Store, sid: &str, id: &str, name: &str, args: Value, out: &str, ok: bool) {
        store
            .append(
                sid,
                &NewMessage {
                    tool_calls: Some(json!([{"id": id, "name": name,
                        "arguments": args.to_string()}])),
                    ..NewMessage::new(Role::Assistant, "")
                },
            )
            .unwrap();
        let meta = if ok {
            json!({"tool_call_id": id})
        } else {
            json!({"tool_call_id": id, "is_error": true})
        };
        store
            .append(
                sid,
                &NewMessage {
                    tool_name: Some(name.into()),
                    tool_calls: Some(meta),
                    ..NewMessage::new(Role::Tool, out)
                },
            )
            .unwrap();
    }

    fn old_file(dir: &Path, rel: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "x").unwrap();
    }

    #[test]
    fn a_file_the_tools_wrote_or_that_changed_on_disk_is_believed() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sid) = session();
        old_file(dir.path(), "src/old.rs");
        let since = SystemTime::now() + Duration::from_secs(60);
        call(
            &store,
            &sid,
            "a",
            "write_file",
            json!({"path": "server/src/db.rs", "content": "x"}),
            "ok",
            true,
        );
        let ev = evidence(&store, &sid);
        assert_eq!(ev.edited, ["server/src/db.rs"]);
        // Written by a tool (named from the project folder): fine.
        let found = mismatches(
            "Criei `src/db.rs` com o pool.",
            &ev,
            dir.path(),
            since,
            true,
            true,
        );
        assert!(found.is_empty(), "{found:?}");
        // On disk and older than the task, never written: said.
        let found = mismatches(
            "- Alterei src/old.rs:12",
            &ev,
            dir.path(),
            since,
            true,
            true,
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("`src/old.rs`") && found[0].contains("não mudou"));
        // Changed on disk during the task (a script wrote it): fine.
        let earlier = SystemTime::now() - Duration::from_secs(60);
        assert!(
            mismatches("- Alterei src/old.rs", &ev, dir.path(), earlier, true, true).is_empty()
        );
        // Missing.
        let found = mismatches(
            "Arquivos criados:\n- web/app.tsx\n",
            &ev,
            dir.path(),
            since,
            true,
            true,
        );
        assert!(found[0].contains("não existe"), "{found:?}");
    }

    #[test]
    fn reads_negations_removals_and_reviewers_are_not_claims() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sid) = session();
        let ev = evidence(&store, &sid);
        let since = SystemTime::now();
        for report in [
            "Não alterei `src/main.rs`.",
            "Li o README.md e o Cargo.toml.",
            "Removi `src/legacy.rs`, que não era usado.",
            "Veja https://example.com/a.md para detalhes.",
            "O `config.toml` já existia com essa chave.",
        ] {
            let found = mismatches(report, &ev, dir.path(), since, true, true);
            assert!(found.is_empty(), "{report}: {found:?}");
        }
        // A reviewer describes other people's changes.
        let found = mismatches(
            "O `src/db.rs` foi alterado e quebra o pool.",
            &ev,
            dir.path(),
            since,
            false,
            false,
        );
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn passing_tests_need_a_passing_run_and_the_last_one_must_not_fail() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        let since = SystemTime::now();
        let report = "Implementado. Todos os testes passaram.";

        let (store, sid) = session();
        let ev = evidence(&store, &sid);
        let found = mismatches(report, &ev, dir.path(), since, true, true);
        assert!(found[0].contains("não rodou nenhum"), "{found:?}");

        call(
            &store,
            &sid,
            "1",
            "shell",
            json!({"command": "cargo test"}),
            "exit 0\ntest result: ok. 3 passed",
            true,
        );
        let ev = evidence(&store, &sid);
        assert!(mismatches(report, &ev, dir.path(), since, true, true).is_empty());

        call(
            &store,
            &sid,
            "2",
            "shell",
            json!({"command": "cargo test"}),
            "exit 101\n[o comando FALHOU]\ntest result: FAILED",
            false,
        );
        let ev = evidence(&store, &sid);
        let found = mismatches(report, &ev, dir.path(), since, true, true);
        assert!(
            found[0].contains("`cargo test`") && found[0].contains("falhou"),
            "{found:?}"
        );

        // A report that admits the failure claims nothing.
        assert!(mismatches(
            "2 testes falharam; corrijo no próximo passo.",
            &ev,
            dir.path(),
            since,
            true,
            true,
        )
        .is_empty());
    }

    /// The real shapes that read wrong in a replay of 87 real reports: a
    /// runner behind a variable, `py_compile`, a mixed report that admits
    /// the failures, and "corrigir" (still to do) read as "corrigi".
    #[test]
    fn real_report_shapes_are_read_right() {
        let dir = tempfile::tempdir().unwrap();
        let since = SystemTime::now();
        let (store, sid) = session();
        call(
            &store,
            &sid,
            "1",
            "shell",
            json!({"command": "GO=\"C:/tools/go/bin/go.exe\"; \"$GO\" build ./..."}),
            "exit 0",
            true,
        );
        call(
            &store,
            &sid,
            "2",
            "shell",
            json!({"command": "python -m py_compile tools/a.py"}),
            "exit 0",
            true,
        );
        let ev = evidence(&store, &sid);
        let ok = |r: &str| mismatches(r, &ev, dir.path(), since, true, true).is_empty();
        assert!(ok("Depois: `go build ./...` exit 0."));
        assert!(ok("Verificação: `py_compile` exit 0 nos scripts."));
        assert!(ok(
            "`tsc` e `vitest` ainda falham por arquivos de outro agente.\n- Testes do meu escopo: passaram todos."
        ));
        old_file(dir.path(), "internal/api/api.go");
        assert!(ok(
            "1. Timeout inconsistente (`internal/api/api.go:181`); falta corrigir o default."
        ));
    }

    /// A reviewer that never opened a file changed in the task: the parent
    /// is told which, so "nothing serious" does not read as "all reviewed".
    #[test]
    fn a_reviewer_is_told_apart_from_the_files_it_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .current_dir(d)
                .args(args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@example.invalid"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(d.join("old.txt"), "x").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);
        let since = SystemTime::now() - Duration::from_secs(5);
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/db.rs"), "fn a() {}").unwrap();
        std::fs::write(d.join("README.md"), "# x").unwrap();
        std::fs::write(d.join("Cargo.lock"), "# lock").unwrap();
        let (store, sid) = session();
        call(
            &store,
            &sid,
            "r",
            "read_file",
            json!({"path": "src/db.rs"}),
            "fn a() {}",
            true,
        );
        let ev = evidence(&store, &sid);
        let note = unread_note(&ev, d, since).expect("README.md unread");
        assert!(note.contains("`README.md`"), "{note}");
        assert!(
            !note.contains("db.rs") && !note.contains("Cargo.lock"),
            "{note}"
        );
        call(
            &store,
            &sid,
            "s",
            "read_file",
            json!({"path": "README.md"}),
            "# x",
            true,
        );
        assert!(unread_note(&evidence(&store, &sid), d, since).is_none());
        // Changed before the task began: not this review's business.
        let later = SystemTime::now() + Duration::from_secs(60);
        assert!(unread_note(&ev, d, later).is_none());
    }

    #[test]
    fn a_background_job_that_passed_counts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        let (store, sid) = session();
        store
            .append(
                &sid,
                &NewMessage::new(
                    Role::User,
                    "[Job job-3: cargo test 2>&1] terminou (exit 0). Últimas linhas:\nok",
                ),
            )
            .unwrap();
        let ev = evidence(&store, &sid);
        assert_eq!(ev.runs.len(), 1);
        assert!(mismatches(
            "Build ok e testes passando.",
            &ev,
            dir.path(),
            SystemTime::now(),
            true,
            true,
        )
        .is_empty());
    }
}

#[cfg(test)]
mod replay_real {
    /// Dev check, not part of the suite: replays the check over the child
    /// sessions of a copy of a real database (`ZERITH_CLAIMS_DB`).
    #[test]
    #[ignore]
    fn replay_children_of_a_real_db() {
        let Ok(db) = std::env::var("ZERITH_CLAIMS_DB") else {
            return;
        };
        let store = zerith_sessions::Store::open(&db).unwrap();
        let conn = store.conn();
        let mut st = conn
            .prepare("select s.id, coalesce(p.workspace, s.workspace, ''), s.created_at from sessions s left join sessions p on p.id = s.source_id where s.title like 'subagente:%' order by s.created_at")
            .unwrap();
        let rows: Vec<(String, String, i64)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .flatten()
            .collect();
        let (mut n, mut hit) = (0, 0);
        for (sid, ws, created) in rows {
            let msgs = store.recent_messages(&sid, 2000).unwrap();
            let Some(report) = msgs.iter().rev().find(|m| {
                m.role == zerith_sessions::Role::Assistant && !m.content.trim().is_empty()
            }) else {
                continue;
            };
            let ev = super::evidence(&store, &sid);
            let can_edit = msgs.iter().any(|m| {
                m.tool_name.as_deref().is_some_and(|t| {
                    ["write_file", "edit_file", "multi_edit", "apply_patch"].contains(&t)
                })
            });
            let since = std::time::UNIX_EPOCH + std::time::Duration::from_millis(created as u64);
            let can_run = msgs.iter().any(|m| m.tool_name.as_deref() == Some("shell"));
            let found = super::mismatches(
                &report.content,
                &ev,
                std::path::Path::new(&ws),
                since,
                can_edit,
                can_run,
            );
            n += 1;
            if !found.is_empty() {
                hit += 1;
                println!(
                    "=== {sid} edit={can_edit} ws_exists={}",
                    std::path::Path::new(&ws).is_dir()
                );
                for f in &found {
                    println!("  - {f}");
                }
            }
        }
        println!("children checked: {n}, with mismatches: {hit}");
    }
}
