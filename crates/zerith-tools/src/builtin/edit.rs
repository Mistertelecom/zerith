//! File editing tools: `edit_file` (exact, CRLF-aware) and `multi_edit`
//! (atomic list of edits with a whitespace-normalised fallback).

use serde_json::Value;

use super::str_arg;
use crate::{CallCtx, Exec, Result, ToolError};

pub(super) fn edit_file(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let path = ctx.resolve(str_arg(args, "path")?);
    let held = crate::Host::lock_path(&path);
    exec.host.check_editable(&path)?;
    if let Some(sym) = args["symbol"].as_str().filter(|s| !s.trim().is_empty()) {
        if args["old_string"].is_string() {
            return Err(ToolError::BadArguments(
                "send symbol or old_string, not both".into(),
            ));
        }
        return replace_symbol(&path, sym, str_arg(args, "new_string")?, ctx, exec);
    }
    let old = str_arg(args, "old_string")?;
    let new = str_arg(args, "new_string")?;
    let all = args["replace_all"].as_bool().unwrap_or(false);
    if old.is_empty() {
        return Err(ToolError::BadArguments("old_string está vazio".into()));
    }
    if old == new {
        return Err(ToolError::BadArguments(
            "old_string e new_string são iguais".into(),
        ));
    }
    let raw = std::fs::read(&path)?;
    let Ok(text) = String::from_utf8(raw) else {
        // Legacy Latin-1 file: multi_edit already reads and writes it byte for byte.
        let one = serde_json::json!({
            "path": args["path"],
            "edits": [{"old_string": old, "new_string": new, "replace_all": all}],
        });
        // multi_edit takes the path itself (and checks it again).
        drop(held);
        return multi_edit(&one, ctx, exec);
    };
    // A Windows file uses CRLF while the model, which sees lines through
    // `.lines()`, sends LF. The text as it came is tried first (the file keeps
    // its own style); the CRLF retry is what made a multi-line edit of this
    // very repo fail.
    let crlf = |t: &str| t.replace("\r\n", "\n").replace('\n', "\r\n");
    // The replacement always takes the file's line endings: a one-line
    // old_string matches as sent, and a multi-line new_string would then put
    // bare LF lines into a CRLF file.
    let (old, new) = match (text.matches(old).count(), text.contains("\r\n")) {
        (0, true) => (crlf(old), crlf(new)),
        (_, true) => (old.to_string(), crlf(new)),
        _ => (old.to_string(), new.to_string()),
    };
    let (old, new) = (old.as_str(), new.as_str());
    let n = text.matches(old).count();
    if n == 0 && !all {
        let raw_old = str_arg(args, "old_string")?;
        let raw_new = str_arg(args, "new_string")?;
        // Check backslash escape-drift (e.g. `C:\\Users\\...` doubled by JSON serialization)
        // before falling back to whitespace/Unicode matching.
        match detect_escape_drift(raw_old, raw_new, &text) {
            EscapeDrift::Ambiguous => {
                return Err(ToolError::Failed(format!(
                    "escape-drift detectado em old_string (barras \\ duplicadas casam em {} ao dividir por 2), mas new_string também contém \\ e não pode ser corrigido sem ambiguidade: releia com read_file e reenvie com o escaping exato do arquivo",
                    path.display()
                )));
            }
            EscapeDrift::Corrected(fixed_old) => {
                let rep = if text.contains("\r\n") {
                    crlf(raw_new)
                } else {
                    raw_new.to_string()
                };
                let fixed_for_file = if text.contains("\r\n") && !text.contains(&fixed_old) {
                    crlf(&fixed_old)
                } else {
                    fixed_old
                };
                if text.matches(&fixed_for_file).count() == 1 {
                    let out = text.replacen(&fixed_for_file, &rep, 1);
                    let msg = format!(
                        "1 ocorrência substituída em {} (escape-drift de \\\\ corrigido)",
                        path.display()
                    );
                    return commit(&path, Some(&text), out.as_bytes(), msg, ctx, exec);
                }
            }
            EscapeDrift::None => {}
        }
        // Same tolerance as multi_edit: indentation or typographic Unicode
        // drift is not a miss. Tried before the duplicate check, so a real
        // match always wins over "it is already there".
        return match find_unique_whitespace_span(&text, raw_old) {
            WhitespaceFallback::Applied(start, end) => {
                let reindented = reindent_replacement(&text[start..end], raw_old, raw_new);
                let rep = if text.contains("\r\n") {
                    crlf(&reindented)
                } else {
                    reindented
                };
                let mut buf = text.clone();
                buf.replace_range(start..end, &rep);
                let msg = format!(
                    "1 ocorrência substituída em {} (casada ignorando espaços)",
                    path.display()
                );
                let out = commit(&path, Some(&text), buf.as_bytes(), msg, ctx, exec);
                if out.is_ok() {
                    exec.host.note_applied(&path, raw_new);
                }
                out
            }
            WhitespaceFallback::Ambiguous(k) => Err(ToolError::Failed(format!(
                "old_string não encontrado exato; {k} trechos casam ignorando espaços em {}: inclua mais contexto",
                path.display()
            ))),
            // The caller re-sent an edit that already landed: no-op instead
            // of a miss, so a duplicate call does not cost another turn.
            WhitespaceFallback::None if already_applied(&text, &path, raw_new, exec) => {
                exec.host.clear_edit_failures(&path);
                Ok(format!(
                    "já aplicado em {}: new_string já está no arquivo; nenhuma alteração feita",
                    path.display()
                ))
            }
            WhitespaceFallback::None => {
                if text.len() <= MAX_APPLY_FALLBACK_BYTES {
                    if let Ok(Some(raw_merged)) = exec.host.apply_edit_fallback(
                        &path,
                        &text,
                        raw_old,
                        raw_new,
                        exec.cancel,
                    ) {
                        if let Some(final_text) =
                            validate_fallback_merge(&text, raw_old, raw_new, &raw_merged)
                        {
                            let msg = format!(
                                "1 ocorrência aplicada em {} via apply_model (fallback após mismatch exato)",
                                path.display()
                            );
                            let out = commit(&path, Some(&text), final_text.as_bytes(), msg, ctx, exec);
                            if out.is_ok() {
                                exec.host.note_applied(&path, raw_new);
                            }
                            return out;
                        }
                    }
                }
                Err(ToolError::Failed(missed(&path, &text, old, raw_new, exec)))
            }
        };
    }
    match (n, all) {
        (0, _) => Err(ToolError::Failed(missed(&path, &text, old, new, exec))),
        (n, false) if n > 1 => Err(ToolError::Failed(format!(
            "old_string aparece {n} vezes em {}; inclua mais contexto ou use replace_all",
            path.display()
        ))),
        // An append (new_string contains old_string) this session already
        // made: applying it again would duplicate the added text.
        _ if new.contains(old) && text.contains(new) && exec.host.applied_before(&path, new) => {
            Ok(format!(
                "já aplicado em {}: new_string já está no arquivo; nenhuma alteração feita",
                path.display()
            ))
        }
        _ => {
            let out = text.replace(old, new);
            let msg = format!("{n} ocorrência(s) substituída(s) em {}", path.display());
            let out = commit(&path, Some(&text), out.as_bytes(), msg, ctx, exec);
            if out.is_ok() {
                exec.host.note_applied(&path, new);
            }
            out
        }
    }
}

/// Troca as linhas inteiras da definição `sym` por `new` (ideia do
/// `replace_symbol_body` do Serena, só conceito). A primeira linha de `new`
/// assume o recuo da definição e as outras andam junto; quebras de linha e
/// a linha seguinte ficam como estavam.
fn replace_symbol(
    path: &std::path::Path,
    sym: &str,
    new: &str,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<String> {
    let text = String::from_utf8(std::fs::read(path)?).map_err(|_| {
        ToolError::Failed(format!(
            "{} is not UTF-8; use old_string instead of symbol",
            path.display()
        ))
    })?;
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(b) => ("\u{feff}", b),
        None => ("", text.as_str()),
    };
    let (first, last) = crate::syntax::find_symbol(path, body, sym).map_err(ToolError::Failed)?;
    let nl = if body.contains("\r\n") { "\r\n" } else { "\n" };
    // Faixa em bytes das linhas first..=last, sem a quebra da última.
    let starts: Vec<usize> = std::iter::once(0)
        .chain(body.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let start = starts[first - 1];
    let mut end = starts.get(last).map_or(body.len(), |&s| s - 1);
    if body[..end].ends_with('\r') {
        end -= 1;
    }
    let old_block = &body[start..end];
    let want = leading_ws(old_block);
    let new = new.replace("\r\n", "\n");
    let new = new.trim_end_matches('\n');
    let have = leading_ws(new.lines().find(|l| !l.trim().is_empty()).unwrap_or(""));
    let rep: Vec<String> = new
        .lines()
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else if let Some(rest) = l.strip_prefix(have) {
                format!("{want}{rest}")
            } else {
                l.to_string()
            }
        })
        .collect();
    let rep = rep.join(nl);
    if rep == old_block {
        return Err(ToolError::BadArguments(
            "new_string equals the current definition".into(),
        ));
    }
    let out = format!("{bom}{}{rep}{}", &body[..start], &body[end..]);
    let msg = format!(
        "{sym} (linhas {first}-{last}) substituído em {}",
        path.display()
    );
    commit(path, Some(&text), out.as_bytes(), msg, ctx, exec)
}

const MAX_APPLY_FALLBACK_BYTES: usize = 200_000;

/// Validates a model-merged fallback output before writing: rejects no-ops,
/// empty replacements, and suspicious >50% shrinkages, and normalizes EOLs to
/// match `original`.
fn validate_fallback_merge(
    original: &str,
    old_string: &str,
    new_string: &str,
    merged: &str,
) -> Option<String> {
    if merged == original {
        return None;
    }
    if merged.is_empty() && !new_string.is_empty() {
        return None;
    }
    if merged.len().saturating_mul(2) < original.len()
        && old_string.len().saturating_mul(2) < original.len()
    {
        return None;
    }
    let normalized = if original.contains("\r\n") {
        merged.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        merged.replace("\r\n", "\n")
    };
    (normalized != original).then_some(normalized)
}

/// The end common to every edit: lint, checkpoint, atomic write, formatter,
/// LSP diagnostics and the post-write check. `msg` says what was done; when
/// `before` is given, a short unified diff is appended so the model can see
/// where the change landed without re-reading the file.
fn commit(
    path: &std::path::Path,
    before: Option<&str>,
    out: &[u8],
    mut msg: String,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<String> {
    crate::lint::check(path, out)?;
    let lsp_warm = crate::lsp::has_warm_session(ctx.workspace, path);
    let pc = (!lsp_warm).then(|| crate::postcheck::before(ctx.workspace, path));
    exec.host.before_write(path)?;
    let tracked = exec.host.track_file_edit(path);
    let bom = super::ps1_with_bom(path, out);
    super::write_atomic(path, bom.as_deref().unwrap_or(out))?;
    if bom.is_some() {
        msg.push_str(super::PS1_BOM_NOTE);
    }
    exec.host.clear_edit_failures(path);
    let fmt_note = crate::formatter::format_if_enabled(ctx.workspace, path);
    if let Some(edit) = tracked {
        edit.finish();
    }
    exec.host.note_read(path);
    if let Some(n) = fmt_note {
        msg.push_str(&n);
    }
    if let (Some(old), Ok(new)) = (before, std::str::from_utf8(out)) {
        if old != new {
            if let Some(diff) = crate::host::file_diff(old, new) {
                msg.push_str("\n\n[diff]\n");
                msg.push_str(diff.trim_end());
            }
        }
    }
    if let Some(diags) = crate::lsp::warm_diagnostics_for_edit(ctx.workspace, path) {
        msg.push_str(&format!("\n\n[diagnósticos LSP]\n{diags}"));
    } else if let Some(pc) = pc {
        crate::postcheck::append(&mut msg, path, pc);
    }
    Ok(msg)
}

/// The miss, with the running per-file count: after three failures the model
/// is told to stop varying the same `old_string` (Hermes' escalation).
fn missed(path: &std::path::Path, buf: &str, old: &str, new: &str, exec: &Exec<'_>) -> String {
    let n = exec.host.note_edit_failure(path);
    let mut msg = not_found(buf, old, path);
    // new_string is in the file but not provably this edit (a common line, or
    // written by someone else): say where, and let the model decide.
    let norm = buf.replace("\r\n", "\n");
    let want = new.replace("\r\n", "\n");
    let want = want.trim();
    if want.chars().count() >= 4 {
        if let Some(at) = norm.find(want) {
            let line = norm[..at].matches('\n').count() + 1;
            msg.push_str(&format!(
                "\nO new_string já aparece em {}:{line}. Se esta edição já foi feita, não há nada a mudar; senão releia o trecho com read_file e envie o old_string atual.",
                path.display()
            ));
        }
    }
    if n >= 3 {
        msg.push_str(&format!(
            "\n\nEsta é a falha #{n} de edição em {}. Pare de variar o mesmo old_string: releia o arquivo inteiro com read_file e reescreva com write_file, ou use um old_string maior e único com as linhas em volta.",
            path.display()
        ));
    } else if n == 2 {
        msg.push_str(
            "\n\nSegunda falha neste arquivo: releia o texto atual com read_file antes de tentar de novo.",
        );
    }
    msg
}

/// Whether a miss is an edit that already landed, so retrying it is a no-op.
/// `new_string` has to be in the file and be either one this session wrote
/// to this file, or distinctive enough that finding it is no coincidence
/// (several lines, or 40+ characters, found exactly once). A short line such
/// as `return None` that also exists elsewhere proves nothing: it used to be
/// answered "already applied" while the edit never happened.
fn already_applied(buf: &str, path: &std::path::Path, new: &str, exec: &Exec<'_>) -> bool {
    let norm = buf.replace("\r\n", "\n");
    let want = new.replace("\r\n", "\n");
    let want = want.trim();
    if want.chars().count() < 4 || !norm.contains(want) {
        return false;
    }
    if exec.host.applied_before(path, new) {
        return true;
    }
    let lines = want.lines().filter(|l| !l.trim().is_empty()).count();
    norm.matches(want).count() == 1 && (lines >= 2 || want.chars().count() >= 40)
}

/// The miss, plus a short snippet around the file line closest to `old`'s
/// first non-empty line, so the model can copy the real text immediately.
fn not_found(buf: &str, old: &str, path: &std::path::Path) -> String {
    let mut msg = format!("old_string não encontrado em {}", path.display());
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let first = norm(old.lines().find(|l| !l.trim().is_empty()).unwrap_or(""));
    if first.is_empty() {
        return msg;
    }
    let words: Vec<&str> = first.split(' ').collect();
    let lines: Vec<&str> = buf.lines().collect();
    let mut scored: Vec<(usize, usize)> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let n = norm(l);
            let hits = words.iter().filter(|w| n.contains(*w)).count();
            (hits * 2 >= words.len()).then_some((hits, i))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    if !scored.is_empty() {
        msg.push_str("\nlinhas mais parecidas (releia com read_file ou copie o trecho exato):");
        let mut shown = std::collections::HashSet::new();
        for (rank, &(_, idx)) in scored.iter().take(3).enumerate() {
            let from = if rank == 0 {
                idx.saturating_sub(1)
            } else {
                idx
            };
            let to = if rank == 0 {
                (idx + 1).min(lines.len().saturating_sub(1))
            } else {
                idx
            };
            for (j, line) in lines.iter().enumerate().take(to + 1).skip(from) {
                if shown.insert(j) {
                    let l: String = line.chars().take(200).collect();
                    msg.push_str(&format!("\n{}\t{l}", j + 1));
                }
            }
        }
    }
    msg
}

fn leading_ws(line: &str) -> &str {
    let n = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    &line[..n]
}

/// Adjusts `raw_new`'s indentation to match the indentation actually found in
/// `matched_slice` when a whitespace-normalized fallback matched `raw_old` at
/// a different indent level (prevents corrupting Python/YAML/Rust indentation).
pub(crate) fn reindent_replacement(matched_slice: &str, raw_old: &str, raw_new: &str) -> String {
    let actual_indent = matched_slice
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(leading_ws)
        .unwrap_or("");
    let old_indent = raw_old
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(leading_ws)
        .unwrap_or("");
    let new_indent = raw_new
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(leading_ws)
        .unwrap_or("");
    // Only re-indent when `old` and `new` share the same shifted indent frame
    // (e.g. model copied a block at 4 spaces instead of 8). If the model
    // already wrote `new` with the file's real indentation (or intentionally
    // changed the base indentation relative to `old`), keep `raw_new` verbatim.
    if actual_indent == old_indent || new_indent != old_indent {
        return raw_new.to_string();
    }
    let normalized = raw_new.replace("\r\n", "\n");
    let had_trailing_nl = normalized.ends_with('\n');
    let adjusted: Vec<String> = normalized
        .lines()
        .map(|line| {
            if line.trim().is_empty() {
                return String::new();
            }
            if let Some(extra) = actual_indent.strip_prefix(old_indent) {
                format!("{extra}{line}")
            } else if let Some(excess) = old_indent.strip_prefix(actual_indent) {
                line.strip_prefix(excess).unwrap_or(line).to_string()
            } else if let Some(rest) = line.strip_prefix(old_indent) {
                format!("{actual_indent}{rest}")
            } else {
                format!("{actual_indent}{}", line.trim_start_matches([' ', '\t']))
            }
        })
        .collect();
    let mut out = adjusted.join("\n");
    if had_trailing_nl {
        out.push('\n');
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
enum EscapeDrift {
    None,
    Corrected(String),
    Ambiguous,
}

/// Detects doubled-backslash serialization drift in `old` (Hermes
/// `escape_drift_autocorrect`): halves even backslash runs only when the
/// halved anchor appears verbatim in `content` and `new` carries no
/// backslashes; raises `Ambiguous` when `new` also has backslashes.
fn detect_escape_drift(old: &str, new: &str, content: &str) -> EscapeDrift {
    if !old.contains('\\') || content.contains(old) {
        return EscapeDrift::None;
    }
    let bytes = old.as_bytes();
    let mut i = 0;
    let mut halved = String::with_capacity(old.len());
    let mut saw_run = false;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'\\' {
                i += 1;
            }
            let run_len = i - start;
            if run_len % 2 != 0 {
                return EscapeDrift::None;
            }
            saw_run = true;
            for _ in 0..(run_len / 2) {
                halved.push('\\');
            }
        } else {
            let ch = old[i..].chars().next().unwrap();
            halved.push(ch);
            i += ch.len_utf8();
        }
    }
    if !saw_run {
        return EscapeDrift::None;
    }
    let crlf_halved = halved.replace("\r\n", "\n").replace('\n', "\r\n");
    let matched =
        content.contains(&halved) || (content.contains("\r\n") && content.contains(&crlf_halved));
    if !matched {
        return EscapeDrift::None;
    }
    if new.contains('\\') {
        EscapeDrift::Ambiguous
    } else {
        EscapeDrift::Corrected(halved)
    }
}

/// Maps typographic Unicode punctuation/spaces to ASCII equivalents so smart
/// quotes or NBSP copied by an LLM still match source lines cleanly.
fn normalize_unicode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\u{201c}' | '\u{201d}' => out.push('"'),
            '\u{2018}' | '\u{2019}' => out.push('\''),
            '\u{2014}' => out.push_str("--"),
            '\u{2013}' | '\u{2212}' => out.push('-'),
            '\u{2026}' => out.push_str("..."),
            '\u{00a0}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => {
                out.push(' ')
            }
            _ => out.push(ch),
        }
    }
    out
}

#[derive(Clone, Copy)]
enum WhitespaceFallback {
    Applied(usize, usize),
    None,
    Ambiguous(usize),
}

fn find_unique_whitespace_span(buf: &str, old: &str) -> WhitespaceFallback {
    let norm = |s: &str| {
        normalize_unicode(s)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let old_lines: Vec<String> = old.lines().map(norm).collect();
    if old_lines.is_empty() || old_lines.iter().all(String::is_empty) {
        return WhitespaceFallback::None;
    }
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut off = 0usize;
    for chunk in buf.split_inclusive('\n') {
        let len = chunk.len();
        let trimmed_end = chunk.trim_end_matches(['\r', '\n']);
        spans.push((off, off + trimmed_end.len()));
        off += len;
    }
    if !buf.ends_with('\n') && off < buf.len() {
        spans.push((off, buf.len()));
    }
    if spans.len() < old_lines.len() {
        return WhitespaceFallback::None;
    }
    let line_norms: Vec<String> = spans.iter().map(|&(s, e)| norm(&buf[s..e])).collect();
    let mut hits = Vec::new();
    for i in 0..=spans.len() - old_lines.len() {
        if line_norms[i..i + old_lines.len()] == old_lines[..] {
            hits.push((spans[i].0, spans[i + old_lines.len() - 1].1));
        }
    }
    match hits.len() {
        0 => WhitespaceFallback::None,
        1 => WhitespaceFallback::Applied(hits[0].0, hits[0].1),
        n => WhitespaceFallback::Ambiguous(n),
    }
}

pub(super) fn replace_files(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let entries = args["edits"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| ToolError::BadArguments("edits precisa ser um array não vazio".into()))?;
    let preview = args["preview"].as_bool().unwrap_or(false);
    let crlf = |t: &str| t.replace("\r\n", "\n").replace('\n', "\r\n");
    // Group by file, preserving the caller's order for the summary.
    let mut order: Vec<std::path::PathBuf> = Vec::new();
    let mut by_path: std::collections::HashMap<std::path::PathBuf, Vec<&Value>> =
        std::collections::HashMap::new();
    for (idx, item) in entries.iter().enumerate() {
        let p = ctx.resolve(item["path"].as_str().ok_or_else(|| {
            ToolError::BadArguments(format!("edits[{idx}].path precisa ser string"))
        })?);
        if item["old_string"].as_str().is_none() || item["new_string"].as_str().is_none() {
            return Err(ToolError::BadArguments(format!(
                "edits[{idx}] precisa de old_string e new_string"
            )));
        }
        if !by_path.contains_key(&p) {
            order.push(p.clone());
        }
        by_path.entry(p).or_default().push(item);
    }
    let mut paths = order.clone();
    paths.sort();
    let _held: Vec<_> = paths.iter().map(|p| crate::Host::lock_path(p)).collect();

    let mut writes = Vec::new();
    let mut summary = Vec::new();
    let mut diffs = Vec::new();
    // Edits skipped because they had already landed, and the texts written:
    // both are reported, so a skip is never silent.
    let mut landed: Vec<String> = Vec::new();
    let mut written: Vec<(std::path::PathBuf, String)> = Vec::new();
    for p in &order {
        exec.host.check_editable(p)?;
        let raw = std::fs::read(p)?;
        let Ok(mut buf) = String::from_utf8(raw) else {
            return Err(ToolError::Failed(format!(
                "{} não é UTF-8; use multi_edit para arquivo legado (Latin-1)",
                p.display()
            )));
        };
        let before = buf.clone();
        let has_crlf = buf.contains("\r\n");
        let mut changed = false;
        for (idx, item) in by_path[p].iter().enumerate() {
            let raw_old = item["old_string"].as_str().unwrap_or("");
            let raw_new = item["new_string"].as_str().unwrap_or("");
            let replace_all = item["replace_all"].as_bool().unwrap_or(false);
            if raw_old.is_empty() {
                return Err(ToolError::BadArguments(format!(
                    "edits[{idx}].old_string está vazio"
                )));
            }
            let (old_s, new_s) = match (buf.matches(raw_old).count(), has_crlf) {
                (0, true) => (crlf(raw_old), crlf(raw_new)),
                (_, true) => (raw_old.to_string(), crlf(raw_new)),
                _ => (raw_old.to_string(), raw_new.to_string()),
            };
            let n = buf.matches(&old_s).count();
            if n == 1 || (replace_all && n >= 1) {
                buf = if replace_all {
                    buf.replace(&old_s, &new_s)
                } else {
                    buf.replacen(&old_s, &new_s, 1)
                };
                changed = true;
                written.push((p.clone(), raw_new.to_string()));
            } else if n > 1 {
                return Err(ToolError::Failed(format!(
                    "{}: old_string aparece {n} vezes (use replace_all=true ou dê mais contexto)",
                    p.display()
                )));
            } else if !replace_all {
                match find_unique_whitespace_span(&buf, raw_old) {
                    WhitespaceFallback::Applied(start, end) => {
                        let reindented = reindent_replacement(&buf[start..end], raw_old, raw_new);
                        let rep = if has_crlf {
                            crlf(&reindented)
                        } else {
                            reindented
                        };
                        buf.replace_range(start..end, &rep);
                        changed = true;
                        written.push((p.clone(), raw_new.to_string()));
                    }
                    WhitespaceFallback::Ambiguous(k) => {
                        return Err(ToolError::Failed(format!(
                            "{}: {k} trechos compatíveis com espaços normalizados (ambíguo)",
                            p.display()
                        )));
                    }
                    WhitespaceFallback::None => {
                        if already_applied(&buf, p, raw_new, exec) {
                            landed.push(format!("{} edits[{idx}]", p.display()));
                            continue;
                        }
                        return Err(ToolError::Failed(missed(p, &buf, raw_old, raw_new, exec)));
                    }
                }
            } else if already_applied(&buf, p, raw_new, exec) {
                landed.push(format!("{} edits[{idx}]", p.display()));
                continue;
            } else {
                return Err(ToolError::Failed(missed(p, &buf, raw_old, raw_new, exec)));
            }
        }
        if changed {
            summary.push(format!("M {}", p.display()));
            if preview {
                if let Some(d) = crate::host::file_diff(&before, &buf) {
                    diffs.push(format!("{}:\n{}", p.display(), d.trim_end()));
                }
            } else {
                writes.push(crate::patch::Step::Write(p.clone(), buf.into_bytes()));
            }
        }
    }
    if summary.is_empty() {
        return Ok("já aplicado: nenhuma das edições mudaria os arquivos".into());
    }
    if preview {
        return Ok(format!(
            "prévia (nada gravado):\n{}\n\n[diff]{}",
            summary.join("\n"),
            if diffs.is_empty() {
                String::new()
            } else {
                format!("\n{}", diffs.join("\n"))
            }
        ));
    }
    let mut msg = crate::patch::execute(
        writes,
        format!("replace_files:\n{}", summary.join("\n")),
        &std::collections::HashMap::new(),
        ctx,
        exec,
    )?;
    for (p, new) in &written {
        exec.host.note_applied(p, new);
    }
    msg.push_str(&landed_note(&landed));
    msg.push_str(&super::verify_note(args, ctx, exec));
    Ok(msg)
}

/// Names the edits skipped because their text was already in the file.
fn landed_note(landed: &[String]) -> String {
    if landed.is_empty() {
        String::new()
    } else {
        format!("\n[já estavam no arquivo, puladas: {}]", landed.join(", "))
    }
}

pub(super) fn multi_edit(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let path = ctx.resolve(str_arg(args, "path")?);
    let _held = crate::Host::lock_path(&path);
    exec.host.check_editable(&path)?;
    let edits = args["edits"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| ToolError::BadArguments("edits precisa ser um array não vazio".into()))?;
    let raw = std::fs::read(&path)?;
    let (mut buf, is_latin1) = match String::from_utf8(raw) {
        Ok(s) => (s, false),
        Err(e) => (
            e.into_bytes().into_iter().map(|b| b as char).collect(),
            true,
        ),
    };
    let crlf = |t: &str| t.replace("\r\n", "\n").replace('\n', "\r\n");
    let has_crlf = buf.contains("\r\n");
    let before = buf.clone();
    let mut applied_count = 0usize;
    let mut changed = false;
    // Edits whose new text equals the old one: nothing to do, so they are
    // skipped instead of refusing the batch. A refused batch left the real
    // edits out and the model ran its tests against the unchanged file.
    let mut unchanged: Vec<usize> = Vec::new();
    let mut landed: Vec<String> = Vec::new();
    let mut written: Vec<&str> = Vec::new();
    for (idx, item) in edits.iter().enumerate() {
        let raw_old = item["old_string"].as_str().ok_or_else(|| {
            ToolError::BadArguments(format!("edits[{idx}].old_string precisa ser string"))
        })?;
        let raw_new = item["new_string"].as_str().ok_or_else(|| {
            ToolError::BadArguments(format!("edits[{idx}].new_string precisa ser string"))
        })?;
        let replace_all = item["replace_all"].as_bool().unwrap_or(false);
        if raw_old.is_empty() {
            return Err(ToolError::BadArguments(format!(
                "edits[{idx}].old_string está vazio"
            )));
        }
        if raw_old == raw_new {
            unchanged.push(idx);
            continue;
        }
        let (old_s, new_s) = match (buf.matches(raw_old).count(), has_crlf) {
            (0, true) => (crlf(raw_old), crlf(raw_new)),
            (_, true) => (raw_old.to_string(), crlf(raw_new)),
            _ => (raw_old.to_string(), raw_new.to_string()),
        };
        let n = buf.matches(&old_s).count();
        if n == 1 || (replace_all && n >= 1) {
            buf = if replace_all {
                buf.replace(&old_s, &new_s)
            } else {
                buf.replacen(&old_s, &new_s, 1)
            };
            applied_count += n;
            changed = true;
            written.push(raw_new);
        } else if n > 1 {
            return Err(ToolError::Failed(format!(
                "edits[{idx}] aparece {n} vezes (use replace_all=true ou dê mais contexto)"
            )));
        } else if !replace_all {
            match find_unique_whitespace_span(&buf, raw_old) {
                WhitespaceFallback::Applied(start, end) => {
                    let reindented = reindent_replacement(&buf[start..end], raw_old, raw_new);
                    let rep = if has_crlf {
                        crlf(&reindented)
                    } else {
                        reindented
                    };
                    buf.replace_range(start..end, &rep);
                    applied_count += 1;
                    changed = true;
                    written.push(raw_new);
                }
                WhitespaceFallback::Ambiguous(k) => {
                    return Err(ToolError::Failed(format!(
                        "edits[{idx}]: {k} trechos compatíveis com espaços normalizados (ambíguo)"
                    )));
                }
                WhitespaceFallback::None => {
                    // This edit already landed: skip it, keep the batch going.
                    if already_applied(&buf, &path, raw_new, exec) {
                        landed.push(format!("edits[{idx}]"));
                        continue;
                    }
                    return Err(ToolError::Failed(format!(
                        "edits[{idx}]: {}",
                        missed(&path, &buf, raw_old, raw_new, exec)
                    )));
                }
            }
        } else if already_applied(&buf, &path, raw_new, exec) {
            landed.push(format!("edits[{idx}]"));
            continue;
        } else {
            return Err(ToolError::Failed(format!(
                "edits[{idx}]: {}",
                missed(&path, &buf, raw_old, raw_new, exec)
            )));
        }
    }
    let skipped_note = if unchanged.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = unchanged.iter().map(|i| format!("edits[{i}]")).collect();
        format!(
            "\n[{} ignorada(s): old_string e new_string iguais, nada a mudar]",
            list.join(", ")
        )
    };
    if !changed {
        exec.host.clear_edit_failures(&path);
        if unchanged.len() == edits.len() {
            return Err(ToolError::BadArguments(
                "todas as edições têm old_string e new_string iguais: nada a mudar".into(),
            ));
        }
        return Ok(format!(
            "já aplicado em {}: todas as edições já estavam no arquivo; nenhuma alteração feita{skipped_note}",
            path.display()
        ));
    }
    let out_bytes = if is_latin1 {
        let mut bytes = Vec::with_capacity(buf.len());
        for ch in buf.chars() {
            let b = u8::try_from(ch as u32).map_err(|_| {
                ToolError::Failed("multi_edit: caractere fora de Latin-1 em arquivo legado".into())
            })?;
            bytes.push(b);
        }
        bytes
    } else {
        buf.into_bytes()
    };
    let msg = format!(
        "{} edição(ões) atômica(s) ({applied_count} substituição(ões)) em {}",
        edits.len(),
        path.display()
    );
    let mut msg = commit(&path, Some(&before), &out_bytes, msg, ctx, exec)?;
    for new in &written {
        exec.host.note_applied(&path, new);
    }
    msg.push_str(&skipped_note);
    msg.push_str(&landed_note(&landed));
    msg.push_str(&super::verify_note(args, ctx, exec));
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reindent_replacement_preserves_python_indentation_on_under_indent() {
        let matched = "        if ok:\n            return 1";
        let old = "    if ok:\n        return 1";
        let new = "    if ok:\n        log('yes')\n        return 2";
        assert_eq!(
            reindent_replacement(matched, old, new),
            "        if ok:\n            log('yes')\n            return 2"
        );
    }

    #[test]
    fn reindent_replacement_handles_over_indent_and_tabs() {
        let matched = "\tval = compute()\n\treturn val";
        let old = "    val = compute()\n    return val";
        let new = "    val = compute() + 1\n    return val";
        assert_eq!(
            reindent_replacement(matched, old, new),
            "\tval = compute() + 1\n\treturn val"
        );

        let matched2 = "  x = 1";
        let old2 = "      x = 1";
        let new2 = "      x = 2\n        y = 3";
        assert_eq!(
            reindent_replacement(matched2, old2, new2),
            "  x = 2\n    y = 3"
        );
    }

    #[test]
    fn not_found_includes_surrounding_context_around_closest_line() {
        let file = "def alpha():\n    x = compute_value(1)\n    return x\n";
        let msg = not_found(
            file,
            "    x = compute_value(99)",
            std::path::Path::new("a.py"),
        );
        assert!(msg.contains("1\tdef alpha():"), "{msg}");
        assert!(msg.contains("2\t    x = compute_value(1)"), "{msg}");
        assert!(msg.contains("3\t    return x"), "{msg}");
    }

    #[test]
    fn unicode_normalization_and_escape_drift_helpers_work() {
        // Curly quotes & em-dash normalize to ASCII equivalents for fallback matching.
        let file = "let msg = \"hello -- world\";\n";
        let curly = "let msg = “hello — world”;";
        assert!(matches!(
            find_unique_whitespace_span(file, curly),
            WhitespaceFallback::Applied(_, _)
        ));

        // Escape drift halves doubled backslashes when new_string has no backslashes.
        let src = r#"let p = "C:\Users\Joao";"#;
        let drifted_old = r#"let p = "C:\\Users\\Joao";"#;
        assert_eq!(
            detect_escape_drift(drifted_old, "let p = \"home\";", src),
            EscapeDrift::Corrected(src.to_string())
        );
        // When new_string also contains backslashes, refuse silently mutating it.
        assert_eq!(
            detect_escape_drift(drifted_old, r#"let p = "D:\\Other";"#, src),
            EscapeDrift::Ambiguous
        );
    }

    #[test]
    fn apply_model_fallback_applies_valid_merge_and_rejects_truncation() {
        use std::sync::Arc;
        use zerith_providers::Cancel;

        struct MockApplyServices(Option<String>);
        impl crate::Services for MockApplyServices {
            fn agent(
                &self,
                _: &str,
                _: crate::AgentRequest,
                _: &Cancel,
                _: std::time::Instant,
                _: crate::EventSink,
            ) -> std::result::Result<String, String> {
                Err("unused".into())
            }
            fn agent_result(
                &self,
                _: &str,
                _: &str,
                _: &Cancel,
                _: std::time::Instant,
            ) -> std::result::Result<String, String> {
                Err("unused".into())
            }
            fn tasks(&self, _: &str, _: &str, _: &Value) -> std::result::Result<String, String> {
                Err("unused".into())
            }
            fn skill(&self, _: &str) -> std::result::Result<crate::SkillLoad, String> {
                Err("unused".into())
            }
            fn apply_edit_fallback(
                &self,
                _: &std::path::Path,
                _: &str,
                _: &str,
                _: &str,
                _: &Cancel,
            ) -> std::result::Result<Option<String>, String> {
                Ok(self.0.clone())
            }
        }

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
        let target = dir.path().join("app.rs");
        let original =
            "fn header() {}\r\nfn middle() {\r\n    let x = 1;\r\n}\r\nfn footer() {}\r\n";
        std::fs::write(&target, original).unwrap();

        // 1. Truncated fallback merge (< 50% size) is rejected safely without touching disk.
        let host_bad = crate::Host::default();
        host_bad.bind(
            "s-bad",
            Arc::new(MockApplyServices(Some("fn x() {}".into()))),
        );
        host_bad.note_read(&target);
        let cancel = Cancel::default();
        let exec_bad = Exec {
            host: &host_bad,
            cancel: &cancel,
            timeout: std::time::Duration::from_secs(10),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(10),
        };
        let err = edit_file(
            &serde_json::json!({
                "path": "app.rs",
                "old_string": "fn middle() { let x = 999; }",
                "new_string": "fn middle() {\n    let x = 2;\n}",
            }),
            &ctx,
            &exec_bad,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("old_string não encontrado"),
            "{err}"
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), original);

        // 2. Valid fallback merge succeeds, preserves CRLF, and includes diff.
        let host_ok = crate::Host::default();
        host_ok.bind(
            "s-ok",
            Arc::new(MockApplyServices(Some(
                "fn header() {}\nfn middle() {\n    let x = 2;\n}\nfn footer() {}\n".into(),
            ))),
        );
        host_ok.note_read(&target);
        let exec_ok = Exec {
            host: &host_ok,
            cancel: &cancel,
            timeout: std::time::Duration::from_secs(10),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(10),
        };
        let res = edit_file(
            &serde_json::json!({
                "path": "app.rs",
                "old_string": "fn middle() { let x = 999; }",
                "new_string": "fn middle() {\n    let x = 2;\n}",
            }),
            &ctx,
            &exec_ok,
        )
        .unwrap();
        assert!(res.contains("via apply_model"), "{res}");
        assert!(res.contains("[diff]"), "{res}");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "fn header() {}\r\nfn middle() {\r\n    let x = 2;\r\n}\r\nfn footer() {}\r\n"
        );
    }
}
