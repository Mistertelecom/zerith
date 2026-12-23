//! Read-only search tools: `list_dir`, `glob` and `grep` (ripgrep when
//! available, a parallel gitignore-aware walker otherwise).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;
use zerith_security::glob_match;

use super::str_arg;
use crate::{CallCtx, Exec, Result, ToolError};

const MAX_LIST_DIR_ENTRIES: usize = 500;

pub(super) fn list_dir(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let dir: PathBuf = ctx
        .resolve(str_arg(args, "path")?)
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
    let mut names = Vec::new();
    for (idx, entry) in std::fs::read_dir(&dir)?.enumerate() {
        if idx.is_multiple_of(256) {
            exec.check()?;
        }
        let entry = entry?;
        let mut n = entry.file_name().to_string_lossy().to_string();
        if entry.file_type()?.is_dir() {
            n.push('/');
        }
        names.push(n);
    }
    if names.is_empty() {
        // An empty answer read as "nothing came back": a model then took the
        // one absolute path it had seen (the Zerith config folder) for the
        // workspace and built the whole project there.
        return Ok(format!("(pasta vazia: {})", dir.display()));
    }
    names.sort();
    let total = names.len();
    if total > MAX_LIST_DIR_ENTRIES {
        names.truncate(MAX_LIST_DIR_ENTRIES);
        names.push(format!(
            "[mostrados {MAX_LIST_DIR_ENTRIES} de {total} itens; use glob para filtrar]"
        ));
    }
    Ok(names.join("\n"))
}

/// Directories nobody wants searched: build output, caches, virtualenvs, and VCS internals.
/// Folders no search walks into: build output, dependencies, caches, and
/// backup or blob stores of other tools (`.curator_backups`, a WhatsApp
/// session folder full of binary keys). The ripgrep path passes the same
/// list as `--glob !name/`.
const SKIPPED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    "build",
    "out",
    "coverage",
    ".venv",
    "venv",
    "__pycache__",
    ".mypy_cache",
    ".ruff_cache",
    ".pytest_cache",
    ".gradle",
    "bin",
    "obj",
    ".curator_backups",
    "blobs",
    ".cache",
];

/// What is never source: `bin` or `build` may be, and a copy of a project
/// without them would not compile.
const BUILT_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    ".next",
    ".venv",
    "venv",
    "__pycache__",
    ".gradle",
    ".cache",
];

fn skipped(e: &walkdir::DirEntry, dirs: &[&str]) -> bool {
    e.depth() > 0
        && e.file_type().is_dir()
        && e.file_name().to_str().is_some_and(|n| dirs.contains(&n))
}

#[derive(Clone)]
struct IgnoreRule {
    negated: bool,
    dir_only: bool,
    anchored: bool,
    pattern: String,
}

fn parse_gitignore(content: &str) -> Vec<IgnoreRule> {
    let mut rules = Vec::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negated, mut pat) = match line.strip_prefix('!') {
            Some(rest) => (true, rest.trim()),
            None => (false, line),
        };
        let dir_only = pat.ends_with('/');
        if dir_only {
            pat = pat.trim_end_matches('/');
        }
        let anchored = pat.starts_with('/');
        if anchored {
            pat = pat.trim_start_matches('/');
        }
        if !pat.is_empty() {
            rules.push(IgnoreRule {
                negated,
                dir_only,
                anchored,
                pattern: pat.to_string(),
            });
        }
    }
    rules
}

fn load_root_gitignore(base: &Path) -> Vec<IgnoreRule> {
    let mut rules = Vec::new();
    let mut dir = if base.is_dir() {
        base.to_path_buf()
    } else {
        base.parent().map(Path::to_path_buf).unwrap_or_default()
    };
    let mut chain = Vec::new();
    loop {
        let gi = dir.join(".gitignore");
        if gi.is_file() {
            if let Ok(text) = std::fs::read_to_string(&gi) {
                chain.push(parse_gitignore(&text));
            }
        }
        if dir.join(".git").exists() {
            // Regras locais do repositório, fora do controle de versão (o
            // ripgrep também as lê). Os padrões valem a partir da raiz.
            if let Ok(text) = std::fs::read_to_string(dir.join(".git/info/exclude")) {
                chain.push(parse_gitignore(&text));
            }
            break;
        }
        match dir.parent() {
            Some(p) if p != dir => dir = p.to_path_buf(),
            _ => break,
        }
    }
    for group in chain.into_iter().rev() {
        rules.extend(group);
    }
    rules
}

fn matches_gitignore(rules: &[IgnoreRule], rel: &str, name: &str, is_dir: bool) -> bool {
    let mut ignored = false;
    for r in rules {
        if r.dir_only && !is_dir {
            continue;
        }
        let hit = if r.anchored || r.pattern.contains('/') {
            glob_match(&r.pattern, rel, true)
                || (is_dir && rel.starts_with(&format!("{}/", r.pattern)))
        } else {
            glob_match(&r.pattern, name, true) || glob_match(&r.pattern, rel, true)
        };
        if hit {
            ignored = !r.negated;
        }
    }
    ignored
}

/// Walks files under `base`, yielding (relative path with `/`, entry).
fn walk<'a>(
    base: &'a Path,
    exec: &'a Exec<'_>,
) -> impl Iterator<Item = Result<(String, walkdir::DirEntry)>> + 'a {
    walk_with(base, SKIPPED_DIRS, |_, _| false, || exec.check())
}

fn walk_with<'a>(
    base: &'a Path,
    skip: &'static [&'static str],
    prune: impl Fn(&str, &walkdir::DirEntry) -> bool + 'a,
    check: impl Fn() -> Result<()> + 'a,
) -> impl Iterator<Item = Result<(String, walkdir::DirEntry)>> + 'a {
    let base_rules = load_root_gitignore(base);
    let nested = std::sync::Mutex::new(Vec::<(PathBuf, Vec<IgnoreRule>)>::new());
    walkdir::WalkDir::new(base)
        // Directory order is whatever the file system hands back (it differed
        // between Windows and the CI runner): sorted, the model gets the same
        // answer twice.
        .sort_by_file_name()
        .into_iter()
        .filter_entry(move |e| {
            if skipped(e, skip) {
                return false;
            }
            if e.depth() == 0 {
                return true;
            }
            let rel = e
                .path()
                .strip_prefix(base)
                .unwrap_or(e.path())
                .to_string_lossy()
                .replace('\\', "/");
            let name = e.file_name().to_string_lossy();
            let is_dir = e.file_type().is_dir();
            if matches_gitignore(&base_rules, &rel, &name, is_dir) {
                return false;
            }
            if let Ok(guard) = nested.lock() {
                for (dir, rules) in guard.iter() {
                    if let Ok(sub_rel) = e.path().strip_prefix(dir) {
                        let sub = sub_rel.to_string_lossy().replace('\\', "/");
                        if matches_gitignore(rules, &sub, &name, is_dir) {
                            return false;
                        }
                    }
                }
            }
            if prune(&rel, e) {
                return false;
            }
            if is_dir {
                let gi = e.path().join(".gitignore");
                if gi.is_file() {
                    if let Ok(text) = std::fs::read_to_string(&gi) {
                        let parsed = parse_gitignore(&text);
                        if !parsed.is_empty() {
                            if let Ok(mut guard) = nested.lock() {
                                guard.push((e.path().to_path_buf(), parsed));
                            }
                        }
                    }
                }
            }
            true
        })
        .filter_map(move |e| {
            if let Err(err) = check() {
                return Some(Err(err));
            }
            let e = e.ok()?;
            if !e.file_type().is_file() {
                return None;
            }
            let rel = e
                .path()
                .strip_prefix(base)
                .unwrap_or(e.path())
                .to_string_lossy()
                .replace('\\', "/");
            Some(Ok((rel, e)))
        })
}

/// The files under `base` (or `base` itself) as `(relative path, path)`,
/// with the same .gitignore and skipped-folder rules as `glob` and `grep`.
pub(crate) fn walk_files<'a>(
    base: &'a Path,
    exec: &'a Exec<'_>,
) -> impl Iterator<Item = Result<(String, PathBuf)>> + 'a {
    walk(base, exec).map(|r| r.map(|(rel, e)| (rel, e.into_path())))
}

/// Every file of a project without git, relative with `/`, for a copy of it:
/// `.gitignore` applies, and only build and dependency folders stay out. A
/// top folder past `heavy` files or 150 MB (a toolchain, a data folder kept
/// beside the code) comes back by name, without its files. `Err` past
/// `budget`.
// ponytail: only the first level is weighed; a heavy folder deeper than that
// makes its whole top folder heavy.
pub fn project_files(
    base: &Path,
    heavy: usize,
    budget: Duration,
) -> std::result::Result<(Vec<String>, Vec<String>), String> {
    const HEAVY_BYTES: u64 = 150 * 1024 * 1024;
    /// Not copied, whatever folder it is in: it weighs nothing here.
    const LARGE_FILE: u64 = 16 * 1024 * 1024;
    let seen = std::cell::RefCell::new(HashMap::<String, (usize, u64)>::new());
    let over = |(n, bytes): &(usize, u64)| *n > heavy || *bytes > HEAVY_BYTES && heavy < usize::MAX;
    let prune = |rel: &str, e: &walkdir::DirEntry| {
        let Some((top, _)) = rel.split_once('/') else {
            return false;
        };
        let mut seen = seen.borrow_mut();
        let sum = seen.entry(top.to_string()).or_default();
        if over(sum) {
            return true;
        }
        if e.file_type().is_file() {
            let len = e.metadata().map_or(0, |m| m.len());
            sum.0 += 1;
            sum.1 += if len > LARGE_FILE { 0 } else { len };
        }
        false
    };
    let until = Instant::now() + budget;
    let check = move || match Instant::now() < until {
        true => Ok(()),
        false => Err(ToolError::Timeout(budget)),
    };
    let mut out = Vec::new();
    for f in walk_with(base, BUILT_DIRS, prune, check) {
        out.push(f.map_err(|e| e.to_string())?.0);
    }
    let mut tops: Vec<String> = seen
        .borrow()
        .iter()
        .filter(|(_, sum)| over(sum))
        .map(|(top, _)| top.clone())
        .collect();
    tops.sort();
    out.retain(|f| !tops.iter().any(|t| f.split('/').next() == Some(t)));
    Ok((out, tops))
}

const MAX_MATCHES: usize = 500;
const MAX_GREP_FILE_BYTES: u64 = 4 * 1024 * 1024;
const BINARY_SNIFF_BYTES: usize = 8 * 1024;

fn read_searchable_text(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_GREP_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0) {
        return None;
    }
    // A Latin-1 file (an old config, a Portuguese comment saved by Notepad)
    // is still text: skipping it whole hid every match in it.
    Some(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

/// `{ts,tsx}` alternatives spelled out. Every model writes `**/*.{ts,tsx}`,
/// and the shared matcher has no braces: such a glob matched nothing and
/// the tool answered "nenhum arquivo encontrado" over a folder full of them.
/// Capped at 64 alternatives.
pub(crate) fn expand_braces(p: &str) -> Vec<String> {
    let b = p.as_bytes();
    let Some(open) = p.find('{') else {
        return vec![p.to_string()];
    };
    let (mut depth, mut close, mut commas) = (0usize, None, Vec::new());
    for (i, &c) in b.iter().enumerate().skip(open) {
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            b',' if depth == 1 => commas.push(i),
            _ => {}
        }
    }
    let Some(close) = close else {
        return vec![p.to_string()];
    };
    let (head, tail) = (&p[..open], &p[close + 1..]);
    let mut out = Vec::new();
    let mut start = open + 1;
    for end in commas.into_iter().chain(std::iter::once(close)) {
        for e in expand_braces(&format!("{head}{}{tail}", &p[start..end])) {
            if out.len() >= 64 {
                return out;
            }
            out.push(e);
        }
        start = end + 1;
    }
    out
}

/// A path glob with brace alternatives.
pub(crate) fn file_glob(pattern: &str, text: &str) -> bool {
    expand_braces(pattern)
        .iter()
        .any(|p| glob_match(p, text, true))
}

/// A `glob` filter as ripgrep reads it: `!pat` keeps what does NOT match.
/// Read literally, `!**/.tmp-probe/**` matched no file, every file was
/// dropped, and grep answered "nenhuma ocorrência" for text that was there.
fn filter_keeps(filter: &str, rel: &str, name: &str) -> bool {
    let (negated, pat) = match filter.strip_prefix('!') {
        Some(p) => (true, p),
        None => (false, filter),
    };
    let hit = file_glob(pat, rel) || file_glob(pat, name);
    hit != negated
}

fn try_rg_glob(pattern: &str, base: &Path, exec: &Exec<'_>) -> Option<Result<String>> {
    if !base.is_dir() || pattern.starts_with('!') {
        return None;
    }
    let expanded = expand_braces(pattern);
    if expanded
        .iter()
        .any(|p| p.trim().is_empty() || p.starts_with('!'))
    {
        return None;
    }
    let mut cmd = Command::new(rg_program()?);
    cmd.current_dir(base).arg("--files").arg("--hidden");
    for d in SKIPPED_DIRS {
        cmd.arg("--glob").arg(format!("!{d}/"));
    }
    for p in &expanded {
        let pat = p.strip_prefix("./").unwrap_or(p);
        cmd.arg("--glob").arg(pat);
    }
    cmd.arg(".");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let mut reader = BufReader::new(stdout);
    let mut hits = Vec::new();
    let mut truncated = false;
    let mut raw_line = String::new();
    loop {
        if let Err(e) = exec.check() {
            let _ = child.kill();
            let _ = child.wait();
            return Some(Err(e));
        }
        raw_line.clear();
        match reader.read_line(&mut raw_line) {
            Ok(0) => break,
            Ok(_) => {
                if hits.len() >= MAX_MATCHES {
                    truncated = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                let l = raw_line.trim_end_matches(['\r', '\n']);
                let clean = l
                    .strip_prefix("./")
                    .or_else(|| l.strip_prefix(".\\"))
                    .unwrap_or(l)
                    .replace('\\', "/");
                if !clean.is_empty() {
                    hits.push(clean);
                }
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    if !truncated {
        let status = child.wait().ok()?;
        let code = status.code().unwrap_or(2);
        if code == 2 && hits.is_empty() {
            return None;
        }
    }
    if hits.is_empty() {
        return Some(Ok("nenhum arquivo encontrado".into()));
    }
    if !truncated {
        hits.sort();
    } else {
        hits.push(format!("[parado em {MAX_MATCHES} resultados]"));
    }
    Some(Ok(hits.join("\n")))
}

pub(super) fn glob(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let pattern = str_arg(args, "pattern")?.replace('\\', "/");
    let bare_name = !pattern.contains('/');
    let base = ctx.resolve(args["path"].as_str().unwrap_or("."));
    let fuzzy_q = args["fuzzy"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut hits = if let Some(res) = try_rg_glob(&pattern, &base, exec) {
        if fuzzy_q.is_none() {
            return res;
        }
        let text = res?;
        if text == "nenhum arquivo encontrado" {
            return Ok(text);
        }
        text.lines()
            .filter(|l| !l.starts_with("[parado em "))
            .map(str::to_string)
            .collect()
    } else {
        let mut collected = Vec::new();
        for item in walk(&base, exec) {
            let (rel, entry) = item?;
            let name = entry.file_name().to_string_lossy();
            if file_glob(&pattern, &rel) || (bare_name && file_glob(&pattern, &name)) {
                collected.push(rel);
                if fuzzy_q.is_none() && collected.len() >= MAX_MATCHES {
                    collected.push(format!("[parado em {MAX_MATCHES} resultados]"));
                    break;
                }
            }
        }
        collected
    };

    if let Some(fq) = fuzzy_q {
        hits = zerith_core::fuzzy::fuzzy_rank_paths(fq, &hits, MAX_MATCHES);
    }
    if hits.is_empty() {
        return Ok("nenhum arquivo encontrado".into());
    }
    Ok(hits.join("\n"))
}

/// ripgrep: the one that ships in `bundled-tools` beside the app (Unlicense
/// / MIT), else one on PATH. Without it `grep` falls back to the slower
/// in-process walker; on this machine `rg` was not on the app's PATH and a
/// search of a big folder took 34 s.
fn rg_program() -> Option<&'static Path> {
    static RG: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    RG.get_or_init(|| {
        let exe = if cfg!(windows) { "rg.exe" } else { "rg" };
        let bundled = zerith_core::Paths::resolve()
            .bundled_tools()
            .map(|d| d.join(exe))
            .filter(|p| p.is_file());
        bundled
            .into_iter()
            .chain(std::iter::once(PathBuf::from("rg")))
            .find(|p| {
                let mut cmd = Command::new(p);
                cmd.arg("--version")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
                }
                cmd.status().is_ok_and(|s| s.success())
            })
    })
    .as_deref()
}

#[allow(clippy::too_many_arguments)]
fn try_rg_grep(
    raw: &str,
    literal: bool,
    insensitive: bool,
    mode: &str,
    filter: Option<&str>,
    before: usize,
    after: usize,
    cap: usize,
    base: &Path,
    exec: &Exec<'_>,
) -> Option<Result<String>> {
    if base.is_file() {
        return None;
    }
    let mut cmd = Command::new(rg_program()?);
    cmd.current_dir(base)
        .arg("--color")
        .arg("never")
        .arg("--no-heading");
    // Same skipped folders as the walker, plus backup and blob stores
    // (a `.curator_backups/blobs` folder made one search take 34 s).
    for d in SKIPPED_DIRS {
        cmd.arg("--glob").arg(format!("!{d}/"));
    }
    if literal {
        cmd.arg("-F");
    }
    if insensitive {
        cmd.arg("-i");
    }
    if let Some(g) = filter {
        cmd.arg("--glob").arg(g);
    }
    match mode {
        "files" => {
            cmd.arg("-l");
        }
        "count" => {
            cmd.arg("-c");
        }
        _ => {
            cmd.arg("--line-number");
            if before > 0 {
                cmd.arg("-B").arg(before.to_string());
            }
            if after > 0 {
                cmd.arg("-A").arg(after.to_string());
            }
        }
    }
    cmd.arg("--").arg(raw).arg(".");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let mut reader = BufReader::new(stdout);
    let mut lines = Vec::new();
    let mut truncated = false;
    let mut raw_line = String::new();
    loop {
        if let Err(e) = exec.check() {
            let _ = child.kill();
            let _ = child.wait();
            return Some(Err(e));
        }
        raw_line.clear();
        match reader.read_line(&mut raw_line) {
            Ok(0) => break,
            Ok(_) => {
                if lines.len() >= cap {
                    truncated = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                let l = raw_line.trim_end_matches(['\r', '\n']);
                let clean_path = l
                    .strip_prefix("./")
                    .or_else(|| l.strip_prefix(".\\"))
                    .unwrap_or(l);
                if mode == "content" {
                    if clean_path == "--" {
                        lines.push("--".to_string());
                    } else if let Some((file, ln, sep, body)) =
                        parse_rg_content_line_ctx(clean_path, before > 0 || after > 0, Some(base))
                    {
                        lines.push(format!("{file}{sep}{ln}{sep} {body}"));
                    } else {
                        lines.push(clean_path.replace('\\', "/"));
                    }
                } else if let Some((f, c)) = clean_path.rsplit_once(':') {
                    lines.push(format!("{}:{c}", f.replace('\\', "/")));
                } else {
                    lines.push(clean_path.replace('\\', "/"));
                }
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    if !truncated {
        let status = child.wait().ok()?;
        let code = status.code().unwrap_or(2);
        if code == 2 && lines.is_empty() {
            return None;
        }
    }
    if lines.is_empty() {
        return Some(Ok("nenhuma ocorrência".into()));
    }
    if !truncated && mode != "content" {
        lines.sort();
    }
    if truncated {
        lines.push(format!("[parado em {cap} resultados]"));
    }
    Some(Ok(lines.join("\n")))
}

fn has_clean_extension(file: &str) -> bool {
    let base = file.rsplit(['/', '\\']).next().unwrap_or(file);
    let Some((stem, ext)) = base.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 10
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn pick_best_rg_candidate(line: &str, candidates: &[(usize, usize, u8)]) -> (usize, usize, u8) {
    let mut best = candidates[0];
    let mut best_score = (false, false, false, false, false, false);
    for (idx, &(i, j, sep)) in candidates.iter().enumerate() {
        let file = &line[..i];
        let body = &line[j + 1..];
        let head_end = body
            .find(char::is_whitespace)
            .map_or(line.len(), |off| j + 1 + off);
        let head = &line[j + 1..head_end];
        let has_later_candidate = candidates.iter().any(|&(i2, _, _)| i2 > j);
        let has_slash_before_later = has_later_candidate && head.contains(['/', '\\']);
        let no_earlier_ext_match = !candidates[..idx].iter().any(|&(i0, _, sep0)| {
            (sep0 == b':' || sep0 == sep) && has_clean_extension(&line[..i0])
        });
        let no_candidate_in_head = !candidates.iter().any(|&(i2, _, _)| i2 > j && i2 < head_end);
        let score = (
            !file.contains(char::is_whitespace),
            !has_slash_before_later,
            no_earlier_ext_match,
            has_clean_extension(file),
            sep == b':',
            no_candidate_in_head,
        );
        if idx == 0 || score > best_score {
            best = (i, j, sep);
            best_score = score;
        }
    }
    best
}

#[cfg(test)]
fn parse_rg_content_line(line: &str) -> Option<(String, &str, char, &str)> {
    parse_rg_content_line_ctx(line, true, None)
}

fn parse_rg_content_line_ctx<'a>(
    line: &'a str,
    allow_context: bool,
    base: Option<&Path>,
) -> Option<(String, &'a str, char, &'a str)> {
    let bytes = line.as_bytes();
    let mut candidates: Vec<(usize, usize, u8)> = Vec::new();
    for i in 1..bytes.len() {
        let sep = bytes[i];
        if sep != b':' && !(allow_context && sep == b'-') {
            continue;
        }
        // Windows drive letter (`C:\...` / `C:/...`).
        if sep == b':' && i == 1 && bytes[0].is_ascii_alphabetic() {
            continue;
        }
        let mut j = i + 1;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > i + 1 && j < bytes.len() && bytes[j] == sep {
            let ln = &line[i + 1..j];
            // ripgrep line numbers are 1-based and never have leading zeros (`01`).
            if !ln.starts_with('0') {
                candidates.push((i, j, sep));
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let (i, j, sep) = if candidates.len() == 1 {
        candidates[0]
    } else if let Some(dir) = base {
        candidates
            .iter()
            .copied()
            .find(|&(i, _, _)| dir.join(&line[..i]).is_file())
            .unwrap_or_else(|| pick_best_rg_candidate(line, &candidates))
    } else {
        pick_best_rg_candidate(line, &candidates)
    };
    let file = line[..i].replace('\\', "/");
    let ln = &line[i + 1..j];
    let body = line[j + 1..].trim_end();
    Some((file, ln, sep as char, body))
}

pub(super) fn grep(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let insensitive = args["-i"]
        .as_bool()
        .or_else(|| args["case_insensitive"].as_bool())
        .unwrap_or(true);
    let ctx_both = args["-C"]
        .as_u64()
        .or_else(|| args["context"].as_u64())
        .unwrap_or(0) as usize;
    let before = args["-B"]
        .as_u64()
        .or_else(|| args["before_context"].as_u64())
        .map_or(ctx_both, |n| n as usize)
        .min(20);
    let after = args["-A"]
        .as_u64()
        .or_else(|| args["after_context"].as_u64())
        .map_or(ctx_both, |n| n as usize)
        .min(20);
    let raw = str_arg(args, "query")?;
    let mut literal = false;
    // A regex (`vlan 13[0-9]`, `^interface`); text that is not a valid
    // pattern (`foo(`) is searched literally, as before.
    let re = regex::RegexBuilder::new(raw)
        .case_insensitive(insensitive)
        .size_limit(1 << 20)
        .build()
        .or_else(|_| {
            literal = true;
            regex::RegexBuilder::new(&regex::escape(raw))
                .case_insensitive(insensitive)
                .build()
        })
        .map_err(|e| ToolError::BadArguments(e.to_string()))?;
    let mode = args["output_mode"].as_str().unwrap_or("content");
    if !matches!(mode, "content" | "files" | "count") {
        return Err(ToolError::BadArguments(
            "output_mode precisa ser content, files ou count".into(),
        ));
    }
    let cap = args["head_limit"]
        .as_u64()
        .map_or(MAX_MATCHES, |n| (n as usize).clamp(1, MAX_MATCHES));
    let filter = args["glob"].as_str();
    let base = ctx.resolve(args["path"].as_str().unwrap_or("."));

    if let Some(fast) = try_rg_grep(
        raw,
        literal,
        insensitive,
        mode,
        filter,
        before,
        after,
        cap,
        &base,
        exec,
    ) {
        return fast;
    }

    let mut candidates = Vec::new();
    for item in walk(&base, exec) {
        let (rel, entry) = item?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(f) = filter {
            if !filter_keeps(f, &rel, &name) {
                continue;
            }
        }
        let shown = if base.is_file() { name } else { rel };
        candidates.push((shown, entry.into_path()));
    }

    // Parallel file read + regex matching across workers, then deterministic merge.
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(2)
        .min(candidates.len().max(1));
    let mut per_file: Vec<(String, Vec<String>, usize)> = Vec::with_capacity(candidates.len());
    if candidates.len() >= 16 && workers > 1 {
        let chunk_sz = candidates.len().div_ceil(workers);
        let re_ref = &re;
        let parts: Vec<Vec<(String, Vec<String>, usize)>> = std::thread::scope(|s| {
            let handles: Vec<_> = candidates
                .chunks(chunk_sz)
                .map(|slice| {
                    s.spawn(move || {
                        let mut local = Vec::new();
                        for (shown, path) in slice {
                            if exec.cancel.is_cancelled() {
                                break;
                            }
                            if let Some(text) = read_searchable_text(path) {
                                let (lines, hits) =
                                    scan_file(shown, &text, re_ref, mode, before, after);
                                if hits > 0 {
                                    local.push((shown.clone(), lines, hits));
                                }
                            }
                        }
                        local
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_default())
                .collect()
        });
        for chunk in parts {
            per_file.extend(chunk);
        }
    } else {
        for (shown, path) in &candidates {
            exec.check()?;
            let Some(text) = read_searchable_text(path) else {
                continue;
            };
            let (lines, hits) = scan_file(shown, &text, &re, mode, before, after);
            if hits > 0 {
                per_file.push((shown.clone(), lines, hits));
            }
        }
    }

    let mut out = Vec::new();
    let mut truncated = false;
    for (shown, lines, hits) in per_file {
        match mode {
            "files" => out.push(shown),
            "count" => out.push(format!("{shown}:{hits}")),
            _ => {
                if (before > 0 || after > 0) && !out.is_empty() {
                    out.push("--".to_string());
                }
                for l in lines {
                    out.push(l);
                    if out.len() >= cap {
                        truncated = true;
                        break;
                    }
                }
            }
        }
        if truncated || (mode != "content" && out.len() >= cap) {
            truncated = mode != "content" || truncated;
            if out.len() >= cap {
                out.truncate(cap);
                truncated = true;
            }
            break;
        }
    }
    if out.is_empty() {
        return Ok("nenhuma ocorrência".into());
    }
    if truncated {
        out.push(format!("[parado em {cap} resultados]"));
    }
    Ok(out.join("\n"))
}

fn scan_file(
    shown: &str,
    text: &str,
    re: &regex::Regex,
    mode: &str,
    before: usize,
    after: usize,
) -> (Vec<String>, usize) {
    if before == 0 && after == 0 {
        let mut out = Vec::new();
        let mut hits = 0usize;
        for (i, line) in text.lines().enumerate() {
            if re.is_match(line) {
                hits += 1;
                if mode == "content" {
                    out.push(format!("{shown}:{}: {}", i + 1, line.trim_end()));
                } else if mode == "files" {
                    return (out, 1);
                }
            }
        }
        return (out, hits);
    }

    let all: Vec<&str> = text.lines().collect();
    let mut matched = vec![false; all.len()];
    let mut hits = 0usize;
    for (i, line) in all.iter().enumerate() {
        if re.is_match(line) {
            hits += 1;
            matched[i] = true;
            if mode == "files" {
                return (Vec::new(), 1);
            }
        }
    }
    if hits == 0 || mode != "content" {
        return (Vec::new(), hits);
    }
    let mut emit = vec![false; all.len()];
    for (i, &m) in matched.iter().enumerate() {
        if m {
            let lo = i.saturating_sub(before);
            let hi = (i + after).min(all.len().saturating_sub(1));
            for slot in &mut emit[lo..=hi] {
                *slot = true;
            }
        }
    }
    let mut out = Vec::new();
    let mut prev_emitted = None::<usize>;
    for i in 0..all.len() {
        if !emit[i] {
            continue;
        }
        if prev_emitted.is_some_and(|p| p + 1 < i) {
            out.push("--".to_string());
        }
        let sep = if matched[i] { ':' } else { '-' };
        out.push(format!("{shown}{sep}{}{sep} {}", i + 1, all[i].trim_end()));
        prev_emitted = Some(i);
    }
    (out, hits)
}

fn is_mappable_ext(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    [
        ".rs", ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".vue", ".svelte",
        ".py", ".go", ".c", ".h", ".cpp", ".cc", ".cxx", ".hpp", ".hh", ".hxx", ".java", ".kt",
        ".cs", ".php", ".swift", ".dart", ".zig", ".rb", ".sh", ".sql", ".cfg", ".conf", ".rsc",
        ".ios", ".vrp", ".junos", ".yml", ".yaml",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn is_c_cpp_ext(lower_path: &str) -> bool {
    [".c", ".h", ".cpp", ".cc", ".cxx", ".hpp", ".hh", ".hxx"]
        .iter()
        .any(|ext| lower_path.ends_with(ext))
}

fn is_c_cpp_symbol(trimmed: &str) -> bool {
    const CC_PREFIXES: &[&str] = &[
        "class ",
        "struct ",
        "enum ",
        "union ",
        "namespace ",
        "typedef ",
        "using ",
        "template<",
        "template <",
    ];
    if CC_PREFIXES.iter().any(|p| trimmed.starts_with(p)) {
        return true;
    }
    let Some((before_paren, _)) = trimmed.split_once('(') else {
        return false;
    };
    if before_paren.contains('=') || before_paren.contains(';') {
        return false;
    }
    let ends_like_fn = trimmed.ends_with('{')
        || trimmed.ends_with(')')
        || trimmed.ends_with(';')
        || trimmed.ends_with("const")
        || trimmed.ends_with("override")
        || trimmed.ends_with("noexcept")
        || trimmed.ends_with("final");
    if !ends_like_fn {
        return false;
    }
    let tokens: Vec<&str> = before_paren.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }
    const CONTROL_KW: &[&str] = &[
        "if", "for", "while", "switch", "return", "else", "do", "case", "catch", "delete", "throw",
        "goto", "sizeof", "assert",
    ];
    if CONTROL_KW.contains(&tokens[0]) {
        return false;
    }
    tokens.len() >= 2 || before_paren.contains("::")
}

fn clean_signature(line: &str) -> String {
    let mut s = line.trim();
    if let Some(idx) = s.find(" {") {
        s = s[..idx].trim_end();
    } else if let Some(idx) = s.strip_suffix('{') {
        s = idx.trim_end();
    }
    let cleaned: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() > 110 {
        let mut trunc: String = cleaned.chars().take(107).collect();
        trunc.push_str("...");
        trunc
    } else {
        cleaned
    }
}

fn is_yaml_symbol(trimmed: &str, indent: usize) -> bool {
    if trimmed == "---" || trimmed == "..." {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    if indent <= 6 && low.starts_with("- name:") {
        return true;
    }
    if indent <= 4 && (low.starts_with("hosts:") || low.starts_with("- hosts:")) {
        return true;
    }
    if indent == 0 && !trimmed.starts_with('-') {
        if let Some((key, _)) = trimmed.split_once(':') {
            let k = key.trim();
            return !k.is_empty()
                && k.as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                && !k.contains(' ');
        }
    }
    false
}

fn is_symbol_line(rel: &str, trimmed: &str, indent: usize) -> bool {
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with('#')
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with('!')
    {
        return false;
    }
    let lower_path = rel.to_ascii_lowercase();
    if lower_path.ends_with(".yml") || lower_path.ends_with(".yaml") {
        return is_yaml_symbol(trimmed, indent);
    }
    if indent > 4 {
        return false;
    }
    if lower_path.ends_with(".rsc") {
        let low = trimmed.to_ascii_lowercase();
        let is_menu = trimmed.starts_with('/')
            && trimmed
                .as_bytes()
                .get(1)
                .is_some_and(u8::is_ascii_alphabetic);
        return is_menu || low.starts_with(":global ") || low.starts_with(":local ");
    }
    if lower_path.ends_with(".cfg")
        || lower_path.ends_with(".conf")
        || lower_path.ends_with(".ios")
        || lower_path.ends_with(".vrp")
        || lower_path.ends_with(".junos")
    {
        let low = trimmed.to_ascii_lowercase();
        return [
            "hostname ",
            "sysname ",
            "set system host-name ",
            "interface ",
            "router bgp",
            "router ospf",
            "router ospf6",
            "router isis",
            "router rip",
            "router static",
            "bgp ",
            "ospf ",
            "isis ",
            "route-map ",
            "route-policy ",
            "policy-map ",
            "class-map ",
            "ip access-list ",
            "ipv6 access-list ",
            "access-list ",
            "acl ",
            "ip prefix-list ",
            "ipv6 prefix-list ",
            "ip community-list ",
            "ip as-path ",
            "ip vrf ",
            "ip vpn-instance ",
            "vrf definition ",
            "vrf ",
            "vlan ",
            "bridge-domain ",
            "mpls ",
            "l2vpn ",
            "evpn ",
            "interfaces {",
            "protocols {",
            "routing-options {",
            "policy-options {",
            "routing-instances {",
        ]
        .iter()
        .any(|p| low.starts_with(p));
    }
    if is_c_cpp_ext(&lower_path) {
        return is_c_cpp_symbol(trimmed);
    }

    const CODE_PREFIXES: &[&str] = &[
        "pub fn ",
        "pub async fn ",
        "pub const fn ",
        "pub unsafe fn ",
        "pub(crate) fn ",
        "pub(crate) async fn ",
        "pub(crate) const fn ",
        "pub(super) fn ",
        "pub(super) async fn ",
        "fn ",
        "async fn ",
        "const fn ",
        "unsafe fn ",
        "pub struct ",
        "pub(crate) struct ",
        "pub(super) struct ",
        "struct ",
        "pub enum ",
        "pub(crate) enum ",
        "pub(super) enum ",
        "enum ",
        "pub trait ",
        "pub(crate) trait ",
        "trait ",
        "impl ",
        "impl<",
        "unsafe impl ",
        "pub mod ",
        "pub(crate) mod ",
        "pub type ",
        "pub(crate) type ",
        "pub const ",
        "pub static ",
        "macro_rules! ",
        "export function ",
        "export async function ",
        "export default function ",
        "export default async function ",
        "export default ",
        "function ",
        "async function ",
        "export class ",
        "export default class ",
        "export abstract class ",
        "abstract class ",
        "class ",
        "export interface ",
        "interface ",
        "export type ",
        "export enum ",
        "export const ",
        "export let ",
        "declare function ",
        "declare class ",
        "declare interface ",
        "declare type ",
        "public class ",
        "public abstract class ",
        "public final class ",
        "public interface ",
        "public record ",
        "public enum ",
        "public struct ",
        "public static ",
        "public async ",
        "public sealed ",
        "internal class ",
        "internal interface ",
        "internal struct ",
        "internal record ",
        "sealed class ",
        "sealed interface ",
        "data class ",
        "object ",
        "namespace ",
        "fun ",
        "suspend fun ",
        "override fun ",
        "private fun ",
        "def ",
        "async def ",
        "func ",
        "type ",
        "CREATE TABLE ",
        "create table ",
    ];
    CODE_PREFIXES.iter().any(|p| trimmed.starts_with(p))
}

pub(crate) fn extract_file_symbols(
    rel: &str,
    text: &str,
    max_per_file: usize,
) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let indent = raw.len() - raw.trim_start().len();
        let trimmed = raw.trim();
        if is_symbol_line(rel, trimmed, indent) {
            out.push((idx + 1, clean_signature(trimmed)));
            if out.len() >= max_per_file {
                break;
            }
        }
    }
    out
}

fn norm_rel_path(s: &str) -> String {
    s.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_matches('/')
        .to_ascii_lowercase()
}

fn is_entrypoint_file(norm_path: &str) -> bool {
    let name = norm_path.rsplit('/').next().unwrap_or(norm_path);
    matches!(
        name,
        "lib.rs"
            | "main.rs"
            | "mod.rs"
            | "index.ts"
            | "index.tsx"
            | "index.js"
            | "index.jsx"
            | "app.tsx"
            | "app.ts"
            | "app.vue"
            | "main.ts"
            | "main.tsx"
            | "server.ts"
            | "server.js"
            | "__init__.py"
            | "main.py"
            | "main.go"
            | "main.c"
            | "main.cpp"
            | "main.java"
            | "main.kt"
            | "program.cs"
    )
}

/// Sort key for `repo_map` `focus` proximity ranking (smaller sorts first):
/// same file > same directory > shared prefix segments (more first) >
/// entrypoint files (`lib.rs`, `main.rs`, `index.ts`, ...) > alphabetical.
fn focus_rank_key(shown: &str, focus_norm: &str) -> (u8, usize, u8, String) {
    let p = norm_rel_path(shown);
    let p_segs: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
    let f_segs: Vec<&str> = focus_norm.split('/').filter(|s| !s.is_empty()).collect();
    let p_name = p_segs.last().copied().unwrap_or("");
    let p_stem = p_name.split('.').next().unwrap_or(p_name);
    let p_dir = &p_segs[..p_segs.len().saturating_sub(1)];
    let f_dir = if f_segs.len() > 1 {
        &f_segs[..f_segs.len() - 1]
    } else {
        &[]
    };
    let shared_prefix = p_segs
        .iter()
        .zip(f_segs.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let has_slash = focus_norm.contains('/');

    let same_file = p == focus_norm
        || p_name == focus_norm
        || (!has_slash && p_stem == focus_norm)
        || (has_slash && p.ends_with(&format!("/{focus_norm}")));
    let same_dir = (!f_dir.is_empty() && p_dir == f_dir)
        || (!f_segs.is_empty() && p_dir == f_segs)
        || (!has_slash
            && (p_name.contains(focus_norm) || p_dir.iter().any(|seg| seg.contains(focus_norm))));

    let tier = if same_file {
        0
    } else if same_dir {
        1
    } else if shared_prefix > 0 || (has_slash && p.contains(focus_norm)) {
        2
    } else {
        3
    };
    let entrypoint_rank = if is_entrypoint_file(&p) { 0 } else { 1 };
    (tier, usize::MAX - shared_prefix, entrypoint_rank, p)
}

/// Uma linha do mapa; `name: None` é um cabeçalho (`impl`) que contém
/// definições, mostrado como contexto.
pub(crate) struct Sym {
    pub line: usize,
    pub end: usize,
    pub name: Option<String>,
    pub sig: String,
}

/// Definições e referências tree-sitter de um arquivo.
pub(crate) struct FileSyms {
    pub syms: Vec<Sym>,
    pub refs: BTreeMap<String, usize>,
}

type Stamp = (u64, Option<SystemTime>);
/// One parsed file of a map: when it was read and its tags.
type Parsed = Option<(Stamp, Arc<FileSyms>)>;

/// Bumped when the tags or the line format below change: an old file is
/// then ignored, not misread.
const TAG_CACHE_VERSION: &str = "v1";

/// `<root>/cache/repo_map/<hash of the folder>.jsonl`: the tags of one
/// mapped folder, kept between runs (the CLI is a new process every call,
/// and the window restarts). One line per file: path, size, mtime, defs and
/// refs. Same idea as Aider's `.aider.tags.cache` (Apache-2.0), in the
/// Zerith data folder instead of the repository.
fn tag_cache_file(base: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::fs::canonicalize(base)
        .unwrap_or_else(|_| base.to_path_buf())
        .hash(&mut h);
    // The tests map temporary folders: nothing of theirs goes to the user's data.
    let root = if cfg!(test) {
        std::env::temp_dir().join("zerith-tests")
    } else {
        zerith_core::Paths::resolve().root().to_path_buf()
    };
    root.join("cache")
        .join("repo_map")
        .join(format!("{TAG_CACHE_VERSION}-{:016x}.jsonl", h.finish()))
}

fn stamp_json(s: &Stamp) -> Value {
    let t =
        s.1.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos().to_string());
    serde_json::json!([s.0, t])
}

fn load_tag_cache(file: &Path) -> HashMap<PathBuf, (Value, Arc<FileSyms>)> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return HashMap::new();
    };
    text.lines()
        .filter_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            let syms = v["s"]
                .as_array()?
                .iter()
                .map(|s| {
                    Some(Sym {
                        line: s[0].as_u64()? as usize,
                        end: s[1].as_u64()? as usize,
                        name: s[2].as_str().map(str::to_string),
                        sig: s[3].as_str()?.to_string(),
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            let refs = v["r"]
                .as_object()?
                .iter()
                .map(|(k, n)| Some((k.clone(), n.as_u64()? as usize)))
                .collect::<Option<BTreeMap<_, _>>>()?;
            Some((
                PathBuf::from(v["p"].as_str()?),
                (v["t"].clone(), Arc::new(FileSyms { syms, refs })),
            ))
        })
        .collect()
}

/// Rewritten whole after a map that parsed something new: small (one line
/// per source file) and never read by two writers at once in practice; a
/// torn write only costs a reparse, the loader skips bad lines.
fn save_tag_cache(file: &Path, rows: &[(&Path, &Stamp, &FileSyms)]) {
    let mut out = String::new();
    for (p, s, f) in rows {
        let syms: Vec<Value> = f
            .syms
            .iter()
            .map(|s| serde_json::json!([s.line, s.end, s.name, s.sig]))
            .collect();
        out.push_str(
            &serde_json::json!({"p": p, "t": stamp_json(s), "s": syms, "r": f.refs}).to_string(),
        );
        out.push('\n');
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = super::write_atomic(file, out.as_bytes());
}

const MAX_CACHE_ENTRIES: usize = 20_000;

#[derive(Default)]
struct SymCache {
    tick: u64,
    entries: HashMap<PathBuf, (Stamp, Arc<FileSyms>, u64)>,
}

impl SymCache {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn get(&mut self, path: &Path, stamp: &Stamp) -> Option<Arc<FileSyms>> {
        let f = self
            .entries
            .get(path)
            .filter(|(s, _, _)| s == stamp)
            .map(|(_, f, _)| Arc::clone(f))?;
        let t = self.next_tick();
        if let Some(entry) = self.entries.get_mut(path) {
            entry.2 = t;
        }
        Some(f)
    }

    fn insert(&mut self, path: PathBuf, stamp: Stamp, syms: Arc<FileSyms>) {
        self.insert_with_cap(path, stamp, syms, MAX_CACHE_ENTRIES);
    }

    fn insert_with_cap(&mut self, path: PathBuf, stamp: Stamp, syms: Arc<FileSyms>, cap: usize) {
        if !self.entries.contains_key(&path) && self.entries.len() >= cap && cap > 0 {
            let drop_count = (self.entries.len() - cap + 1).max(self.entries.len() / 2);
            let mut order: Vec<(u64, PathBuf)> = self
                .entries
                .iter()
                .map(|(k, (_, _, used))| (*used, k.clone()))
                .collect();
            order.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            for (_, victim) in order.into_iter().take(drop_count) {
                self.entries.remove(&victim);
            }
        }
        let t = self.next_tick();
        self.entries.insert(path, (stamp, syms, t));
    }
}

const MAX_TS_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Tags do arquivo, em cache por tamanho e mtime (como o Aider
/// `repomap.py`): na memória do processo e, por `disk`, no arquivo do
/// mapa. `None`: sem gramática ou ilegível.
fn ts_syms(
    path: &Path,
    meta: &std::fs::Metadata,
    disk: &HashMap<PathBuf, (Value, Arc<FileSyms>)>,
) -> Option<Arc<FileSyms>> {
    if meta.len() > MAX_TS_FILE_BYTES {
        return None;
    }
    static CACHE: OnceLock<Mutex<SymCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let stamp = (meta.len(), meta.modified().ok());
    if let Some(f) = cache.lock().ok().and_then(|mut g| g.get(path, &stamp)) {
        return Some(f);
    }
    if let Some((s, f)) = disk.get(path) {
        if *s == stamp_json(&stamp) {
            if let Ok(mut g) = cache.lock() {
                g.insert(path.to_path_buf(), stamp, f.clone());
            }
            return Some(f.clone());
        }
    }
    let text = std::fs::read_to_string(path).ok()?;
    let tags = crate::syntax::tags(path, &text)?;
    let lines: Vec<&str> = text.lines().collect();
    let syms = tags
        .defs
        .into_iter()
        .map(|d| Sym {
            sig: clean_signature(lines.get(d.line - 1).map_or("", |l| l.trim())),
            line: d.line,
            end: d.end,
            name: d.name,
        })
        .collect();
    let f = Arc::new(FileSyms {
        syms,
        refs: tags.refs,
    });
    if let Ok(mut g) = cache.lock() {
        g.insert(path.to_path_buf(), stamp, f.clone());
    }
    Some(f)
}

/// PageRank personalizado no grafo "quem referencia → quem define" (Aider
/// `repomap.py` `get_ranked_tags`, Apache-2.0: ×10 para o identificador em
/// `focus` e para nomes longos snake/camel, ×0,1 para `_x` e para nomes
/// definidos em mais de 5 arquivos, ×50 a partir de arquivos que a sessão
/// viu, √contagem). Devolve o rank de cada arquivo e a nota de cada
/// definição `(arquivo, nome)`.
fn rank<'a>(
    files: &'a [Option<Arc<FileSyms>>],
    pers: &[bool],
    seen: &[bool],
    focus: Option<&str>,
) -> (Vec<f64>, HashMap<(usize, &'a str), f64>) {
    let n = files.len();
    let mut defines: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, f) in files.iter().enumerate() {
        for name in f
            .iter()
            .flat_map(|f| &f.syms)
            .filter_map(|s| s.name.as_deref())
        {
            let v = defines.entry(name).or_default();
            if v.last() != Some(&i) {
                v.push(i);
            }
        }
    }
    let mut edges: Vec<(usize, usize, f64, &str)> = Vec::new();
    let mut cited: HashSet<&str> = HashSet::new();
    for (src, f) in files.iter().enumerate() {
        for (ident, &count) in f.iter().flat_map(|f| &f.refs) {
            let Some(definers) = defines.get(ident.as_str()) else {
                continue;
            };
            cited.insert(ident);
            let alpha = ident.chars().any(char::is_alphabetic);
            let long_name = ident.len() >= 8
                && ((ident.contains('_') && alpha)
                    || (ident.chars().any(char::is_uppercase)
                        && ident.chars().any(char::is_lowercase)));
            let mut w = (count as f64).sqrt();
            for (hit, mul) in [
                (focus == Some(ident.as_str()), 10.0),
                (long_name, 10.0),
                (ident.starts_with('_'), 0.1),
                (definers.len() > 5, 0.1),
                (seen[src], 50.0),
            ] {
                if hit {
                    w *= mul;
                }
            }
            edges.extend(definers.iter().map(|&dst| (src, dst, w, ident.as_str())));
        }
    }
    // Pesos somados por par antes de dividir: arquivos de mesma forma dão o
    // mesmo rank bit a bit e o empate cai na ordem do diretório.
    let mut pair: BTreeMap<(usize, usize), f64> = BTreeMap::new();
    for &(s, t, w, _) in &edges {
        *pair.entry((s, t)).or_default() += w;
    }
    // Definição que ninguém cita ainda segura um pouco de rank no arquivo,
    // mas fica fora da nota dos símbolos: num arquivo que não cita nada,
    // ela levaria o rank inteiro e passaria à frente da mais citada. Arquivo
    // sem aresta nenhuma (configuração de rede, YAML) ganha a mesma
    // auto-aresta e empata com o código que ninguém cita.
    for (ident, definers) in &defines {
        if !cited.contains(ident) {
            for &d in definers {
                *pair.entry((d, d)).or_default() += 0.1;
            }
        }
    }
    let mut out = vec![0.0; n];
    for (&(s, _), &w) in &pair {
        out[s] += w;
    }
    for (i, o) in out.iter_mut().enumerate() {
        if *o == 0.0 {
            pair.insert((i, i), 0.1);
            *o = 0.1;
        }
    }
    let k = pers.iter().filter(|&&p| p).count();
    let p: Vec<f64> = if k == 0 {
        vec![1.0 / n as f64; n]
    } else {
        pers.iter()
            .map(|&b| if b { 1.0 / k as f64 } else { 0.0 })
            .collect()
    };
    const D: f64 = 0.85;
    let mut r = vec![1.0 / n as f64; n];
    for _ in 0..100 {
        let mut next: Vec<f64> = p.iter().map(|pi| (1.0 - D) * pi).collect();
        for (&(s, t), &w) in &pair {
            next[t] += D * r[s] * w / out[s];
        }
        let diff: f64 = next.iter().zip(&r).map(|(a, b)| (a - b).abs()).sum();
        r = next;
        if diff < 1e-9 {
            break;
        }
    }
    let mut score: HashMap<(usize, &str), f64> = HashMap::new();
    for &(s, t, w, ident) in &edges {
        *score.entry((t, ident)).or_default() += r[s] * w / out[s];
    }
    (r, score)
}

/// The tags of each file, from the cache or parsed now, and whether the time
/// ran out before the last one.
fn parse_files(
    base: &Path,
    files: &[(String, PathBuf)],
    exec: &Exec<'_>,
) -> Result<(Vec<Option<Arc<FileSyms>>>, bool)> {
    // Tags até um orçamento de tempo, um arquivo por vez em cada núcleo; o
    // que passar dele entra pelo reconhecimento por linha, sem referências.
    let parse_until = Instant::now() + Duration::from_secs(10);
    let cache_file = tag_cache_file(base);
    let disk = load_tag_cache(&cache_file);
    let partial = std::sync::atomic::AtomicBool::new(false);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<Mutex<Parsed>> = files.iter().map(|_| Mutex::new(None)).collect();
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(2);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((_, path)) = files.get(i) else { break };
                if exec.cancel.is_cancelled() {
                    break;
                }
                let Some(m) = std::fs::metadata(path)
                    .ok()
                    .filter(|m| m.len() <= 1_048_576)
                else {
                    continue;
                };
                if crate::syntax::language(path).is_none() {
                    continue;
                }
                if Instant::now() >= parse_until {
                    partial.store(true, std::sync::atomic::Ordering::Relaxed);
                    continue;
                }
                if let Some(f) = ts_syms(path, &m, &disk) {
                    if let Ok(mut slot) = slots[i].lock() {
                        *slot = Some(((m.len(), m.modified().ok()), f));
                    }
                }
            });
        }
    });
    exec.check()?;
    let partial = partial.into_inner();
    let parsed: Vec<Parsed> = slots
        .into_iter()
        .map(|m| m.into_inner().ok().flatten())
        .collect();
    // Grava só quando algo mudou desde o arquivo do disco.
    let changed = parsed.iter().zip(files).any(|(p, (_, path))| {
        p.as_ref()
            .is_some_and(|(s, _)| disk.get(path).is_none_or(|(d, _)| *d != stamp_json(s)))
    }) || parsed.iter().flatten().count() != disk.len();
    if changed && !partial {
        let rows: Vec<(&Path, &Stamp, &FileSyms)> = parsed
            .iter()
            .zip(files)
            .filter_map(|(p, (_, path))| p.as_ref().map(|(s, f)| (path.as_path(), s, &**f)))
            .collect();
        save_tag_cache(&cache_file, &rows);
    }
    let syms = parsed.into_iter().map(|p| p.map(|(_, f)| f)).collect();
    Ok((syms, partial))
}

/// Every source file under `base` that `keep` takes, with its tags; the
/// `bool` is `true` when the time ran out first. Shares the map's cache.
#[allow(clippy::type_complexity)]
pub(crate) fn project_tags(
    base: &Path,
    exec: &Exec<'_>,
    keep: impl Fn(&Path) -> bool,
) -> Result<(Vec<(String, PathBuf, Arc<FileSyms>)>, bool)> {
    let mut files = Vec::new();
    for item in walk(base, exec) {
        let (rel, entry) = item?;
        if crate::syntax::language(entry.path()).is_none() {
            continue;
        }
        let shown = if base.is_file() {
            entry.file_name().to_string_lossy().into_owned()
        } else {
            rel
        };
        files.push((shown, entry.into_path()));
    }
    let (tags, partial) = parse_files(base, &files, exec)?;
    let found = files
        .into_iter()
        .zip(tags)
        .filter_map(|((rel, path), f)| Some((rel, path, f?)))
        .filter(|(_, path, _)| keep(path))
        .collect();
    Ok((found, partial))
}

pub(super) fn repo_map(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let base = ctx.resolve(args["path"].as_str().unwrap_or("."));
    let filter = args["glob"].as_str();
    let focus_raw = args["focus"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let focus = focus_raw.map(norm_rel_path).filter(|s| !s.is_empty());
    let max_chars = args["max_chars"]
        .as_u64()
        .map_or(6_000usize, |n| (n as usize).clamp(500, 24_000));
    let max_per_file = args["max_symbols_per_file"]
        .as_u64()
        .map_or(25usize, |n| (n as usize).clamp(3, 100));

    let mut files = Vec::new();
    for item in walk(&base, exec) {
        let (rel, entry) = item?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(f) = filter {
            if !filter_keeps(f, &rel, &name) {
                continue;
            }
        } else if !is_mappable_ext(&rel) {
            continue;
        }
        let shown = if base.is_file() { name } else { rel };
        files.push((shown, entry.into_path()));
    }

    if files.is_empty() {
        return Ok("nenhum arquivo de código ou configuração encontrado para mapear".into());
    }

    let (syms, partial) = parse_files(&base, &files, exec)?;

    // Arquivos que a sessão leu ou gravou semeiam o PageRank; canonicalize
    // só quando o nome bate.
    let seen_paths: HashSet<PathBuf> = exec.host.seen_paths().into_iter().collect();
    let seen_names: HashSet<&std::ffi::OsStr> =
        seen_paths.iter().filter_map(|p| p.file_name()).collect();
    let seen: Vec<bool> = files
        .iter()
        .map(|(_, p)| {
            p.file_name().is_some_and(|n| seen_names.contains(n))
                && std::fs::canonicalize(p).is_ok_and(|c| seen_paths.contains(&c))
        })
        .collect();
    let tiers: Option<Vec<_>> = focus
        .as_deref()
        .map(|f| files.iter().map(|(s, _)| focus_rank_key(s, f)).collect());
    let pers: Vec<bool> = (0..files.len())
        .map(|i| seen[i] || tiers.as_ref().is_some_and(|t| t[i].0 <= 1))
        .collect();
    let (ranks, score) = rank(&syms, &pers, &seen, focus_raw);
    // Com `focus`, a proximidade de caminho vem antes; o rank ordena dentro
    // de cada faixa.
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by(|&a, &b| match &tiers {
        Some(t) => t[a]
            .0
            .cmp(&t[b].0)
            .then(ranks[b].total_cmp(&ranks[a]))
            .then_with(|| (t[a].1, t[a].2, &t[a].3).cmp(&(t[b].1, t[b].2, &t[b].3))),
        None => ranks[b].total_cmp(&ranks[a]).then(a.cmp(&b)),
    });

    let mut out = String::new();
    let mut mapped_files = 0usize;
    let mut total_symbols = 0usize;
    let mut truncated = false;

    for i in order {
        exec.check()?;
        let (shown, path) = &files[i];
        let symbols: Vec<(usize, String)> = match &syms[i] {
            Some(f) => {
                let named: Vec<&Sym> = f.syms.iter().filter(|s| s.name.is_some()).collect();
                let picked: Vec<&Sym> = if named.len() <= max_per_file {
                    f.syms.iter().collect()
                } else {
                    // As mais citadas; um cabeçalho só se contém uma delas.
                    let sc = |s: &Sym| {
                        score
                            .get(&(i, s.name.as_deref().unwrap_or("")))
                            .copied()
                            .unwrap_or(0.0)
                    };
                    let mut top = named;
                    top.sort_by(|a, b| sc(b).total_cmp(&sc(a)).then(a.line.cmp(&b.line)));
                    top.truncate(max_per_file);
                    let heads: Vec<&Sym> = f
                        .syms
                        .iter()
                        .filter(|c| {
                            c.name.is_none()
                                && top.iter().any(|s| c.line < s.line && s.line <= c.end)
                        })
                        .collect();
                    top.extend(heads);
                    top.sort_by_key(|s| s.line);
                    top
                };
                picked.iter().map(|s| (s.line, s.sig.clone())).collect()
            }
            None => {
                let Ok(meta) = std::fs::metadata(path) else {
                    continue;
                };
                if meta.len() > 1_048_576 {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(path) else {
                    continue;
                };
                extract_file_symbols(shown, &text, max_per_file)
            }
        };
        let mut block = String::new();
        block.push_str(shown);
        block.push('\n');
        for (line_no, sig) in &symbols {
            block.push_str(&format!("  L{line_no}: {sig}\n"));
        }
        if out.len() + block.len() > max_chars && !out.is_empty() {
            truncated = true;
            break;
        }
        out.push_str(&block);
        mapped_files += 1;
        total_symbols += symbols.len();
    }

    if truncated {
        out.push_str(&format!(
            "[repo_map truncado em {max_chars} caracteres: {mapped_files}/{} arquivos, {total_symbols} símbolos — use path, glob ou focus para focar]",
            files.len()
        ));
    } else {
        out.push_str(&format!(
            "[repo_map: {mapped_files} arquivo(s), {total_symbols} símbolo(s)]"
        ));
    }
    if partial {
        out.push_str("\n[parsing stopped at the 10 s budget: the remaining files are ranked without their references; narrow with path or glob]");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The walker path (no ripgrep) reads filters the way ripgrep does.
    #[test]
    fn a_negated_filter_keeps_the_rest() {
        assert!(filter_keeps("!**/.tmp-probe/**", "server/a.go", "a.go"));
        assert!(!filter_keeps(
            "!**/.tmp-probe/**",
            "x/.tmp-probe/b.js",
            "b.js"
        ));
        assert!(filter_keeps("*.{ts,tsx}", "src/a.tsx", "a.tsx"));
        assert!(!filter_keeps("*.{ts,tsx}", "src/a.css", "a.css"));
        assert!(!filter_keeps(
            "!**/{node_modules,.tmp-probe}/**",
            "a/node_modules/x.js",
            "x.js"
        ));
        assert_eq!(expand_braces("a{b,c{d,e}}f"), ["abf", "acdf", "acef"]);
        assert_eq!(expand_braces("no-braces"), ["no-braces"]);
        assert_eq!(expand_braces("open{x"), ["open{x"]);
    }

    #[test]
    fn tag_cache_round_trips_and_misses_on_a_changed_stamp() {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&p).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(p).unwrap();
        let src = dir.path().join("a.rs");
        std::fs::write(&src, "fn one() { two(); }\nfn two() {}\n").unwrap();
        let meta = std::fs::metadata(&src).unwrap();
        let none = HashMap::new();
        let f = ts_syms(&src, &meta, &none).unwrap();
        let stamp = (meta.len(), meta.modified().ok());
        let file = dir.path().join("tags.jsonl");
        save_tag_cache(&file, &[(&src, &stamp, &f)]);
        let disk = load_tag_cache(&file);
        let (s, back) = &disk[&src];
        assert_eq!(*s, stamp_json(&stamp));
        let names = |f: &FileSyms| f.syms.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(back), names(&f));
        assert_eq!(back.refs, f.refs);
        assert_eq!(back.syms[0].sig, "fn one()");
        // Mesmo tamanho, outro mtime: o disco não serve, e o arquivo é relido.
        let other = (stamp.0, Some(SystemTime::UNIX_EPOCH));
        assert_ne!(stamp_json(&other), *s);
        assert!(load_tag_cache(&dir.path().join("none.jsonl")).is_empty());
    }

    #[test]
    fn page_rank_puts_the_most_referenced_file_first_and_keeps_its_cited_symbols() {
        let fs = |defs: &[&str], refs: &[(&str, usize)]| {
            Some(Arc::new(FileSyms {
                syms: defs
                    .iter()
                    .enumerate()
                    .map(|(i, d)| Sym {
                        line: i + 1,
                        end: i + 1,
                        name: Some(d.to_string()),
                        sig: d.to_string(),
                    })
                    .collect(),
                refs: refs.iter().map(|(r, c)| (r.to_string(), *c)).collect(),
            }))
        };
        // a e c usam `parse_config` de b; ninguém usa `unused_helper` de b
        // nem nada de d.
        let files = [
            fs(&["run"], &[("parse_config", 3)]),
            fs(&["parse_config", "unused_helper"], &[]),
            fs(&["start"], &[("parse_config", 1)]),
            fs(&["orphan"], &[]),
            None,
        ];
        let none = [false; 5];
        let (r, score) = rank(&files, &none, &none, None);
        assert!(r[1] > r[0] && r[1] > r[2] && r[1] > r[3], "{r:?}");
        assert!(score[&(1, "parse_config")] > 0.0);
        assert!(!score.contains_key(&(1, "unused_helper")));
        // Arquivo sem tags (None) empata com o código que ninguém cita.
        assert!((r[4] - r[3]).abs() < 1e-12, "{r:?}");
        // Semente em d: ele sobe acima de quem só usa b.
        let pers = [false, false, false, true, false];
        let (r, _) = rank(&files, &pers, &none, None);
        assert!(r[3] > r[0] && r[3] > r[2], "{r:?}");
    }

    #[test]
    fn parse_rg_content_line_handles_digits_in_filenames_context_and_windows_paths() {
        assert_eq!(
            parse_rg_content_line("router-01-core.cfg:12:set system host-name r1"),
            Some((
                "router-01-core.cfg".to_string(),
                "12",
                ':',
                "set system host-name r1"
            ))
        );
        assert_eq!(
            parse_rg_content_line("router-12-core.cfg:12:set port 1:2:3"),
            Some((
                "router-12-core.cfg".to_string(),
                "12",
                ':',
                "set port 1:2:3"
            ))
        );
        assert_eq!(
            parse_rg_content_line("foo-2024-01.log-15-context line"),
            Some(("foo-2024-01.log".to_string(), "15", '-', "context line"))
        );
        assert_eq!(
            parse_rg_content_line("foo-2024-01-bar-15-context line"),
            Some(("foo-2024-01-bar".to_string(), "15", '-', "context line"))
        );
        assert_eq!(
            parse_rg_content_line(r"C:\repo\router-01-core.cfg:12:line"),
            Some(("C:/repo/router-01-core.cfg".to_string(), "12", ':', "line"))
        );
        assert_eq!(
            parse_rg_content_line(r"C:\repo\dir-12-prod\foo-2024-01.log-15-context"),
            Some((
                "C:/repo/dir-12-prod/foo-2024-01.log".to_string(),
                "15",
                '-',
                "context"
            ))
        );
        assert_eq!(
            parse_rg_content_line("dir:12:sub/file.txt:7:hello:8:world"),
            Some(("dir:12:sub/file.txt".to_string(), "7", ':', "hello:8:world"))
        );
        assert_eq!(
            parse_rg_content_line("src/a.rs-9-see b.rs:4:call()"),
            Some(("src/a.rs".to_string(), "9", '-', "see b.rs:4:call()"))
        );
        assert_eq!(
            parse_rg_content_line_ctx("a-12-b.txt:3:x-9-y", false, None),
            Some(("a-12-b.txt".to_string(), "3", ':', "x-9-y"))
        );
    }

    #[test]
    fn repo_map_extracts_java_kotlin_csharp_and_ts_symbols() {
        let cs =
            "namespace Demo;\npublic class RouterService {\n    public async Task Sync() {}\n}\n";
        let cs_syms = extract_file_symbols("Services/RouterService.cs", cs, 10);
        assert!(
            cs_syms.iter().any(|(_, s)| s.starts_with("namespace Demo")),
            "{cs_syms:?}"
        );
        assert!(
            cs_syms
                .iter()
                .any(|(_, s)| s.starts_with("public class RouterService")),
            "{cs_syms:?}"
        );
        assert!(
            cs_syms
                .iter()
                .any(|(_, s)| s.starts_with("public async Task Sync")),
            "{cs_syms:?}"
        );

        let kt = "data class Node(val id: String)\nsuspend fun fetchNodes(): List<Node> {\n}\n";
        let kt_syms = extract_file_symbols("src/Node.kt", kt, 10);
        assert!(
            kt_syms
                .iter()
                .any(|(_, s)| s.starts_with("data class Node")),
            "{kt_syms:?}"
        );
        assert!(
            kt_syms
                .iter()
                .any(|(_, s)| s.starts_with("suspend fun fetchNodes")),
            "{kt_syms:?}"
        );

        assert!(is_mappable_ext("Program.cs"));
        assert!(is_mappable_ext("App.vue"));
        assert!(is_mappable_ext("App.svelte"));
    }

    #[test]
    fn sym_cache_evicts_oldest_half_without_dropping_hot_entries() {
        let mut cache = SymCache::default();
        let syms = Arc::new(FileSyms {
            syms: Vec::new(),
            refs: BTreeMap::new(),
        });
        let stamp: Stamp = (10, None);
        for i in 0..4 {
            cache.insert_with_cap(PathBuf::from(format!("f{i}.rs")), stamp, syms.clone(), 4);
        }
        // Touch f0 so it becomes hottest alongside f3.
        assert!(cache.get(Path::new("f0.rs"), &stamp).is_some());
        cache.insert_with_cap(PathBuf::from("f4.rs"), stamp, syms, 4);

        assert!(cache.entries.contains_key(Path::new("f0.rs")));
        assert!(cache.entries.contains_key(Path::new("f3.rs")));
        assert!(cache.entries.contains_key(Path::new("f4.rs")));
        assert!(!cache.entries.contains_key(Path::new("f1.rs")));
        assert!(!cache.entries.contains_key(Path::new("f2.rs")));
    }

    #[test]
    fn list_dir_caps_large_directories_and_reports_total() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..520 {
            std::fs::write(dir.path().join(format!("item_{i:03}.txt")), b"").unwrap();
        }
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
            timeout: Duration::from_secs(10),
            deadline: Instant::now() + Duration::from_secs(10),
        };
        let out = list_dir(&serde_json::json!({"path": "."}), &ctx, &exec).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), MAX_LIST_DIR_ENTRIES + 1);
        assert!(
            lines
                .last()
                .unwrap()
                .contains(&format!("mostrados {MAX_LIST_DIR_ENTRIES} de 520")),
            "{}",
            lines.last().unwrap()
        );
    }
}
