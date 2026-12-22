//! `lsp` without a language server: definitions, uses, callers and symbols
//! found by name with the built-in tree-sitter grammars and the cache of
//! `repo_map`. By name, not by type: two methods called `new` are both
//! listed, and the answer says so.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::builtin::{project_tags, FileSyms, Sym};
use crate::fntool::{opt_str, str_arg};
use crate::lsp::{lsp_pos_to_byte, Language};
use crate::{CallCtx, Exec, Result, ToolError};

const MAX_LINES: usize = 80;

/// The folder searched: the workspace, the local copy of a server's project,
/// or, outside both, only the file the call was allowed to read.
fn base_of(path: &Path, ctx: &CallCtx<'_>) -> PathBuf {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let real = canon(path);
    if real.starts_with(canon(ctx.workspace)) {
        return ctx.resolve(".");
    }
    let copies = canon(&zerith_core::Paths::remote_projects());
    if let Ok(rel) = real.strip_prefix(&copies) {
        // <device>/<project>
        let project: PathBuf = rel.components().take(2).collect();
        if project.components().count() == 2 {
            return copies.join(project);
        }
    }
    path.to_path_buf()
}

/// The identifier at the position, or the nearest one on the line: the
/// column is counted by the model and is often off by a few.
fn word_at(text: &str, line: usize, character: usize) -> Option<String> {
    let row = text.lines().nth(line)?;
    let at = lsp_pos_to_byte(row, 0, character);
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut best: Option<(usize, &str)> = None;
    for w in row.split(|c| !word(c)).filter(|w| !w.is_empty()) {
        if w.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let from = w.as_ptr() as usize - row.as_ptr() as usize;
        let far = from
            .saturating_sub(at)
            .max(at.saturating_sub(from + w.len()));
        if best.is_none_or(|(d, _)| far < d) {
            best = Some((far, w));
        }
    }
    best.map(|(_, w)| w.to_string())
}

/// `Store` in `Store::last_event(` on this line, for `last_event`. Only a
/// type (capital letter): `self` and variables say nothing without types.
fn owner_in(row: &str, name: &str) -> Option<String> {
    row.match_indices(name).find_map(|(at, _)| {
        let before = row[..at]
            .strip_suffix("::")
            .or_else(|| row[..at].strip_suffix('.'))?;
        let from = before
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map_or(0, |i| i + 1);
        let owner = &before[from..];
        owner
            .starts_with(char::is_uppercase)
            .then(|| owner.to_string())
    })
}

fn listed(mut lines: Vec<String>) -> String {
    let more = lines.len().saturating_sub(MAX_LINES);
    lines.truncate(MAX_LINES);
    if more > 0 {
        lines.push(format!("… e mais {more}"));
    }
    lines.join("\n")
}

/// The innermost named definition around `line`.
fn around(f: &FileSyms, line: usize) -> Option<&Sym> {
    f.syms
        .iter()
        .filter(|s| s.name.is_some() && s.line <= line && line <= s.end)
        .min_by_key(|s| s.end - s.line)
}

/// `definition`, `references`, `callers` or `symbols`; `why` is what the
/// language server said, when it was tried.
pub(crate) fn run(
    args: &Value,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
    why: Option<&str>,
) -> Result<String> {
    let path = ctx.resolve(str_arg(args, "path")?);
    let action = args["action"].as_str().unwrap_or("");
    let query = opt_str(args, "query")
        .map(str::trim)
        .filter(|q| !q.is_empty());
    let read = |p: &Path| {
        std::fs::read(p)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map_err(|e| ToolError::Failed(format!("{}: {e}", p.display())))
    };

    let whole_file = action == "symbols" && query.is_none();
    let base = if whole_file {
        path.clone()
    } else {
        base_of(&path, ctx)
    };
    let lang = Language::detect(&path);
    let (files, partial): (Vec<(String, PathBuf, Arc<FileSyms>)>, bool) =
        project_tags(&base, exec, |p| {
            lang.is_none() || Language::detect(p) == lang
        })?;

    let mut narrowed = None;
    let (title, lines) = if action == "symbols" {
        let wanted = query.unwrap_or("").to_lowercase();
        let mut hits: Vec<(bool, String)> = Vec::new();
        for (rel, _, f) in &files {
            for s in &f.syms {
                let Some(name) = s.name.as_deref() else {
                    continue;
                };
                let low = name.to_lowercase();
                if low.contains(&wanted) {
                    let at = if whole_file {
                        format!("L{}-{}", s.line, s.end)
                    } else {
                        format!("{rel}:{}", s.line)
                    };
                    hits.push((low != wanted, format!("{at}: {}", s.sig)));
                }
            }
        }
        // An exact name first; the files stay in order.
        hits.sort_by_key(|(partial, _)| *partial);
        let title = format!("{} símbolo(s)", hits.len());
        (title, hits.into_iter().map(|(_, l)| l).collect())
    } else {
        // `Store::last_event`, asked or written at the position, says which
        // `last_event`: the one inside something called `Store`.
        let owner: Option<String>;
        let name = match query {
            Some(q) => {
                let mut parts = q.rsplit([':', '.']).filter(|p| !p.is_empty());
                let name = parts.next().unwrap_or(q).to_string();
                owner = parts.next().map(str::to_string);
                name
            }
            None => {
                let line = args["line"].as_u64().filter(|n| *n > 0).ok_or_else(|| {
                    ToolError::BadArguments(
                        "informe `query` com o nome do símbolo, ou line e character".into(),
                    )
                })?;
                let ch = args["character"].as_u64().unwrap_or(0);
                let text = read(&path)?;
                let name = word_at(&text, line as usize - 1, ch as usize).ok_or_else(|| {
                    ToolError::Failed(format!(
                        "nenhum símbolo na linha {line} de {}",
                        path.display()
                    ))
                })?;
                let row = text.lines().nth(line as usize - 1).unwrap_or("");
                owner = owner_in(row, &name);
                name
            }
        };
        // Files that define `name` inside the owner, or that name the owner:
        // the others are about something else called the same.
        let cites = |sig: &str, w: &str| {
            sig.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|x| x == w)
        };
        let inside = |f: &FileSyms, s: &Sym, o: &str| {
            f.syms.iter().any(|c| {
                c.line <= s.line && s.end <= c.end && !std::ptr::eq(c, s) && cites(&c.sig, o)
            }) || cites(s.sig.split(name.as_str()).next().unwrap_or(""), o)
        };
        let is_def = |s: &Sym| s.name.as_deref() == Some(name.as_str());
        let owner = owner.filter(|o| {
            files
                .iter()
                .any(|(_, _, f)| f.syms.iter().any(|s| is_def(s) && inside(f, s, o)))
        });
        let about = |f: &FileSyms| {
            owner.as_ref().is_none_or(|o| {
                f.refs.contains_key(o)
                    || f.syms
                        .iter()
                        .any(|s| s.name.as_ref() == Some(o) || (is_def(s) && inside(f, s, o)))
            })
        };
        narrowed.clone_from(&owner);
        let mut lines = Vec::new();
        if action == "definition" {
            let mut hits: Vec<(bool, String)> = Vec::new();
            for (rel, p, f) in &files {
                for s in &f.syms {
                    if is_def(s) && owner.as_ref().is_none_or(|o| inside(f, s, o)) {
                        hits.push((*p != path, format!("{rel}:{}-{}: {}", s.line, s.end, s.sig)));
                    }
                }
            }
            // The file it was asked from comes first.
            hits.sort_by_key(|(other, _)| *other);
            lines.extend(hits.into_iter().map(|(_, l)| l));
        } else {
            for (rel, p, f) in files
                .iter()
                .filter(|(_, _, f)| f.refs.contains_key(&name) && about(f))
            {
                exec.check()?;
                let text = read(p)?;
                let rows: Vec<&str> = text.lines().collect();
                let own = |line: usize| {
                    f.syms
                        .iter()
                        .any(|s| s.line == line && s.name.as_deref() == Some(name.as_str()))
                };
                let uses = crate::syntax::uses(p, &text, &name);
                if action == "references" {
                    let mut last = 0;
                    for (line, _) in uses.into_iter().filter(|(l, _)| !own(*l)) {
                        if line != last {
                            let row: String = rows
                                .get(line - 1)
                                .map_or("", |r| r.trim())
                                .chars()
                                .take(160)
                                .collect();
                            lines.push(format!("{rel}:{line}: {row}"));
                            last = line;
                        }
                    }
                    continue;
                }
                // callers: one line per function, with where it calls.
                let mut by: Vec<(usize, String, Vec<String>)> = Vec::new();
                for (line, _) in uses.into_iter().filter(|(l, call)| *call && !own(*l)) {
                    let (at, sig) = around(f, line).map_or((0, "(fora de função)".into()), |s| {
                        (s.line, s.sig.clone())
                    });
                    match by.iter_mut().find(|(a, _, _)| *a == at) {
                        Some((_, _, calls)) => calls.push(line.to_string()),
                        None => by.push((at, sig, vec![line.to_string()])),
                    }
                }
                lines.extend(by.into_iter().map(|(at, sig, calls)| {
                    format!("{rel}:{}: {sig} [chama em {}]", at.max(1), calls.join(", "))
                }));
            }
        }
        let what = match action {
            "definition" => "definição(ões)",
            "references" => "linha(s) que usam",
            _ => "função(ões) que chamam",
        };
        (format!("{} {what} `{name}`", lines.len()), lines)
    };

    let mut out = format!("[busca por nome, não por tipo: {title}]");
    if let Some(o) = narrowed {
        out.push_str(&if action == "definition" {
            format!("\n[só as que ficam dentro de `{o}`]")
        } else {
            format!("\n[só arquivos que citam `{o}`; sem o prefixo a busca pega todos]")
        });
    }
    if partial {
        out.push_str(
            "\n[projeto grande: parte dos arquivos não foi lida a tempo; repita para completar]",
        );
    }
    if let Some(why) = why.filter(|w| !w.contains("nenhum servidor LSP")) {
        let first: String = why.lines().next().unwrap_or("").chars().take(160).collect();
        out.push_str(&format!("\n[servidor de linguagem falhou: {first}]"));
    }
    if !lines.is_empty() {
        out.push('\n');
        out.push_str(&listed(lines));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn with_project(files: &[(&str, &str)], f: impl FnOnce(&Path, &dyn Fn(Value) -> String)) {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let p = dir.path().join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            dir.path(),
        );
        let ctx = CallCtx {
            workspace: dir.path(),
            policy: &policy,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let call = |args: Value| {
            let exec = Exec {
                cancel: &cancel,
                deadline: Instant::now() + Duration::from_secs(30),
                timeout: Duration::from_secs(30),
                host: &host,
            };
            run(&args, &ctx, &exec, Some("nenhum servidor LSP encontrado")).unwrap()
        };
        f(dir.path(), &call);
    }

    #[test]
    fn a_name_is_followed_through_the_project_without_a_server() {
        with_project(
            &[
                (
                    "src/store.rs",
                    "pub struct Store;\nimpl Store {\n    pub fn last_event(&self) -> u8 {\n        1\n    }\n}\n",
                ),
                (
                    "src/main.rs",
                    "// last_event in a comment\nfn main() {\n    let s = Store;\n    println!(\"last_event {}\", s.last_event());\n    let f = Store::last_event;\n}\nfn other(s: &Store) {\n    s.last_event();\n    s.last_event();\n}\n",
                ),
                ("web/a.ts", "export function last_event() {}\nlast_event();\n"),
            ],
            |_, call| {
                // The column is off: the nearest name on the line is taken.
                let def = call(json!({"action": "definition", "path": "src/main.rs", "line": 8, "character": 9}));
                assert!(def.contains("por nome, não por tipo"), "{def}");
                assert!(def.contains("src/store.rs:3-5: pub fn last_event"), "{def}");
                assert!(!def.contains("web/a.ts"), "{def}");

                let refs = call(json!({"action": "references", "path": "src/main.rs", "query": "Store::last_event"}));
                let at: Vec<&str> = refs.lines().filter(|l| l.starts_with("src/")).map(|l| l.split(": ").next().unwrap()).collect();
                assert_eq!(at, ["src/main.rs:4", "src/main.rs:5", "src/main.rs:8", "src/main.rs:9"], "{refs}");

                let callers = call(json!({"action": "callers", "path": "src/store.rs", "line": 3, "character": 12}));
                assert!(callers.contains("src/main.rs:2: fn main()") && callers.contains("[chama em 4]"), "{callers}");
                assert!(callers.contains("[chama em 8, 9]"), "{callers}");

                let of_file = call(json!({"action": "symbols", "path": "src/store.rs"}));
                assert!(of_file.contains("L3-5: pub fn last_event"), "{of_file}");
                let found = call(json!({"action": "symbols", "path": "src/main.rs", "query": "last"}));
                assert!(found.contains("src/store.rs:3"), "{found}");
                let none = call(json!({"action": "definition", "path": "src/main.rs", "query": "nada_disso"}));
                assert!(none.contains("0 definição"), "{none}");
            },
        );
    }

    #[test]
    fn the_owner_of_a_name_tells_two_methods_apart() {
        with_project(
            &[
                (
                    "a.rs",
                    "pub struct Store;\nimpl Store {\n    pub fn new() -> Self { Store }\n}\n",
                ),
                (
                    "b.rs",
                    "pub struct Queue;\nimpl Queue {\n    pub fn new() -> Self { Queue }\n}\n",
                ),
                ("c.rs", "fn one() {\n    let s = Store::new();\n}\n"),
                ("d.rs", "fn two() {\n    let q = Queue::new();\n}\n"),
            ],
            |_, call| {
                for args in [
                    json!({"action": "definition", "path": "c.rs", "query": "Store::new"}),
                    json!({"action": "definition", "path": "c.rs", "line": 2, "character": 19}),
                ] {
                    let def = call(args);
                    assert!(def.contains("a.rs:3") && !def.contains("b.rs"), "{def}");
                }
                let callers =
                    call(json!({"action": "callers", "path": "a.rs", "query": "Store::new"}));
                assert!(
                    callers.contains("c.rs:1") && !callers.contains("d.rs"),
                    "{callers}"
                );
                // Without an owner, or with one that defines nothing, all.
                for q in ["new", "nada::new"] {
                    let all = call(json!({"action": "callers", "path": "a.rs", "query": q}));
                    assert!(all.contains("c.rs:1") && all.contains("d.rs:1"), "{all}");
                }
            },
        );
    }

    #[test]
    fn a_file_outside_the_workspace_is_searched_alone() {
        let out = tempfile::tempdir().unwrap();
        std::fs::write(out.path().join("a.rs"), "fn here() {}\n").unwrap();
        std::fs::write(out.path().join("b.rs"), "fn there() {}\n").unwrap();
        with_project(&[("x.rs", "fn x() {}\n")], |_, call| {
            let file = out.path().join("a.rs");
            let all = call(json!({"action": "symbols", "path": file, "query": "here"}));
            assert!(all.contains("fn here") && !all.contains("there"), "{all}");
        });
    }

    #[test]
    fn a_definition_in_a_thousand_files_is_quick_with_the_cache() {
        let files: Vec<(String, String)> = (0..1000)
            .map(|i| {
                let body: String = (0..20)
                    .map(|j| format!("pub fn f_{i}_{j}(x: u32) -> u32 {{\n    f_{j}_0(x)\n}}\n"))
                    .collect();
                (format!("src/m{}/f{i}.rs", i / 50), body)
            })
            .collect();
        let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (&**a, &**b)).collect();
        with_project(&refs, |_, call| {
            let ask = || {
                let t = Instant::now();
                let out = call(
                    json!({"action": "definition", "path": "src/m0/f1.rs", "query": "f_700_3"}),
                );
                assert!(out.contains("src/m14/f700.rs"), "{out}");
                t.elapsed()
            };
            let (first, second) = (ask(), ask());
            println!("MEDIDA definition em 1000 arquivos: primeira={first:?} com_cache={second:?}");
        });
    }
}
