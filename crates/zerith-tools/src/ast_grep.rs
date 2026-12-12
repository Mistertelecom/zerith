//! `ast_grep`: busca e reescrita estrutural com os crates `ast-grep-core` e
//! `ast-grep-language` (MIT), sobre as gramáticas tree-sitter já embutidas.
//! Um padrão é código com metavariáveis (`$X` um nó, `$$$ARGS` vários):
//! `foo($A, $B)` casa qualquer chamada de `foo` com dois argumentos, não o
//! texto. Com `rewrite`, o padrão padrão é a prévia (`dry_run`), como o
//! ast-grep-mcp; aplicar passa pela política, leitura antes de editar e
//! checkpoint de `apply_patch`.

use std::collections::HashMap;
use std::path::PathBuf;

use ast_grep_core::Pattern;
use ast_grep_language::{Language, LanguageExt, SupportLang};
use serde_json::{json, Value};
use zerith_security::{Action, Verdict};

use crate::fntool::{make_with, str_arg};
use crate::patch::{execute, Step};
use crate::{CallCtx, Exec, Permission, Result, Tool, ToolError};

const MAX_FILES: usize = 20_000;
const MAX_SHOWN: usize = 200;

fn lang_of(name: &str) -> Result<SupportLang> {
    name.parse().map_err(|_| {
        ToolError::BadArguments(format!(
            "language `{name}` is not built in; use rust, python, javascript, typescript, tsx, go, c or cpp"
        ))
    })
}

/// Files under `path` (or that file) whose extension belongs to `lang`.
fn files(
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
    args: &Value,
    lang: SupportLang,
) -> Result<Vec<(String, PathBuf)>> {
    let base = ctx.resolve(args["path"].as_str().unwrap_or("."));
    let filter = args["glob"].as_str();
    let mut out = Vec::new();
    for item in crate::builtin::walk_files(&base, exec) {
        let (rel, path) = item?;
        if SupportLang::from_path(&path) != Some(lang) {
            continue;
        }
        if let Some(g) = filter {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            if !crate::builtin::file_glob(g, &rel) && !crate::builtin::file_glob(g, &name) {
                continue;
            }
        }
        let shown = if base.is_file() {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(rel)
        } else {
            rel
        };
        out.push((shown, path));
        if out.len() >= MAX_FILES {
            break;
        }
    }
    Ok(out)
}

/// Linha (a partir de 1) do byte `at`.
fn line_at(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

fn first_line(s: &str) -> String {
    let l = s.lines().next().unwrap_or("").trim_end();
    let mut t: String = l.chars().take(160).collect();
    if s.lines().nth(1).is_some() || l.chars().count() > 160 {
        t.push_str(" …");
    }
    t
}

fn run(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let lang = lang_of(str_arg(args, "language")?)?;
    let pat_src = str_arg(args, "pattern")?;
    let pattern = Pattern::try_new(pat_src, lang).map_err(|e| {
        ToolError::BadArguments(format!(
            "pattern does not parse as {lang}: {e}. Write it as one valid code node with $VARS (e.g. `$OBJ.unwrap()`)"
        ))
    })?;
    let rewrite = args["rewrite"].as_str();
    let dry = args["dry_run"].as_bool().unwrap_or(true);
    let files = files(ctx, exec, args, lang)?;

    let mut shown = Vec::new();
    let mut total = 0usize;
    let mut plan = Vec::new();
    let mut touched = Vec::new();
    const MAX_AST_FILE_BYTES: u64 = 4 * 1024 * 1024;
    for (rel, path) in &files {
        exec.check()?;
        if std::fs::metadata(path).map_or(true, |m| m.len() > MAX_AST_FILE_BYTES) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let root = lang.ast_grep(&text);
        let hits: Vec<_> = root.root().find_all(&pattern).collect();
        if hits.is_empty() {
            continue;
        }
        total += hits.len();
        let edits = rewrite.map(|r| root.root().replace_all(&pattern, r));
        for (i, m) in hits.iter().enumerate() {
            if shown.len() >= MAX_SHOWN {
                break;
            }
            let at = m.range().start;
            let mut line = format!("{rel}:{}: {}", line_at(&text, at), first_line(&m.text()));
            if let Some(e) = edits.as_ref().and_then(|e| e.get(i)) {
                let new = String::from_utf8_lossy(&e.inserted_text);
                line.push_str(&format!("\n  → {}", first_line(&new)));
            }
            shown.push(line);
        }
        if let Some(mut edits) = edits.filter(|e| !e.is_empty()) {
            // De trás para a frente: as posições das anteriores não mudam.
            edits.sort_by_key(|e| std::cmp::Reverse(e.position));
            let mut new = text.clone().into_bytes();
            for e in edits {
                new.splice(e.position..e.position + e.deleted_length, e.inserted_text);
            }
            if new != text.as_bytes() {
                touched.push(rel.clone());
                plan.push(Step::Write(path.clone(), new));
            }
        }
    }
    if total == 0 {
        return Ok(format!(
            "no match for `{pat_src}` in {} {lang} file(s)",
            files.len()
        ));
    }
    let mut out = shown.join("\n");
    if total > shown.len() {
        out.push_str(&format!(
            "\n[{} more matches not shown]",
            total - shown.len()
        ));
    }
    let Some(_) = rewrite else {
        out.push_str(&format!("\n[{total} match(es) in {} file(s)]", files.len()));
        return Ok(out);
    };
    if dry {
        out.push_str(&format!(
            "\n[dry run: {total} match(es) would change {} file(s); call again with dry_run=false to write]",
            touched.len()
        ));
        return Ok(out);
    }
    for s in &plan {
        if let Step::Write(p, _) = s {
            if let Verdict::Deny(why) = ctx.policy.check_tool("ast_grep", &Action::Write(p.clone()))
            {
                return Err(ToolError::Denied(format!("{}: {why}", p.display())));
            }
            exec.host.check_editable(p)?;
        }
    }
    let mut paths: Vec<PathBuf> = plan
        .iter()
        .map(|(Step::Write(p, _) | Step::Remove(p))| {
            std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())
        })
        .collect();
    paths.sort();
    let _held: Vec<_> = paths.iter().map(|p| crate::Host::lock_path(p)).collect();
    execute(
        plan,
        format!(
            "ast_grep rewrote {total} match(es) in:\n{}",
            touched.join("\n")
        ),
        &HashMap::new(),
        ctx,
        exec,
    )
}

/// Reescrita aplicada pede escrita no `path` base; busca e prévia só leem.
fn action(args: &Value, ctx: &CallCtx<'_>) -> Result<Option<Action>> {
    let base = ctx.resolve(args["path"].as_str().unwrap_or("."));
    let writes = args["rewrite"].is_string() && args["dry_run"].as_bool() == Some(false);
    Ok(Some(if writes {
        Action::Write(base)
    } else {
        Action::Read(base)
    }))
}

pub(crate) fn tool() -> Box<dyn Tool> {
    make_with(
        "ast_grep",
        "Structural code search and rewrite (ast-grep). The pattern is code with metavariables, matched on the syntax tree, not text: `$X` is one node, `$$$ARGS` any number. `$OBJ.unwrap()` finds every unwrap call; with rewrite `$OBJ.expect(\"why\")` it rewrites them, reusing the captured nodes. Rewrites are a preview unless dry_run=false; applied rewrites need the files read first, like edit_file. Use grep for plain text.",
        json!({"type": "object", "properties": {
            "pattern": {"type": "string", "description": "code pattern with $VARS / $$$VARS"},
            "language": {"type": "string", "description": "rust, python, javascript, typescript, tsx, go, c or cpp"},
            "path": {"type": "string", "description": "file or folder (default: workspace)"},
            "glob": {"type": "string", "description": "optional file filter, e.g. src/**/*.rs"},
            "rewrite": {"type": "string", "description": "replacement template; captured $VARS are substituted"},
            "dry_run": {"type": "boolean", "description": "default true: show the rewrite without writing"}
        }, "required": ["pattern", "language"]}),
        "lines \"path:N: match\" (with \"→ rewrite\" under each when rewriting)",
        Permission::Read,
        60,
        false,
        action,
        run,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Registry;
    use zerith_security::{preset, Mode, Policy};

    #[test]
    fn finds_by_structure_previews_by_default_and_rewrites_on_request() {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&p).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(p).unwrap();
        let root = dir.path();
        let src = "fn a(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\nfn b() {\n    let s = \"y.unwrap()\";\n    foo(1).unwrap();\n}\n";
        std::fs::write(root.join("a.rs"), src).unwrap();
        std::fs::write(root.join("b.py"), "x.unwrap()\n").unwrap();
        let pol = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, root);
        let ctx = CallCtx {
            workspace: pol.workspace.as_path(),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let reg = Registry::new();
        let call = |a: Value| reg.call("ast_grep", &a, &ctx);

        // Estrutura, não texto: a string com ".unwrap()" fica de fora, e o .py também.
        let out = call(json!({"pattern": "$X.unwrap()", "language": "rust"})).unwrap();
        assert!(out.contains("a.rs:2: x.unwrap()"), "{out}");
        assert!(out.contains("a.rs:6: foo(1).unwrap()"), "{out}");
        assert!(out.contains("[2 match(es)"), "{out}");

        // Prévia por padrão: nada gravado.
        let rw = json!({"pattern": "$X.unwrap()", "language": "rust", "rewrite": "$X.expect(\"checked\")"});
        let out = call(rw.clone()).unwrap();
        assert!(
            out.contains("→ x.expect(\"checked\")") && out.contains("dry run"),
            "{out}"
        );
        assert_eq!(std::fs::read_to_string(root.join("a.rs")).unwrap(), src);

        // Aplicar: a leitura antes só é exigida com o host ligado a uma
        // sessão (check_editable, igual a edit_file); aqui grava direto.
        let mut apply = rw;
        apply["dry_run"] = json!(false);
        let out = call(apply).unwrap();
        assert!(out.contains("rewrote 2 match(es)"), "{out}");
        let now = std::fs::read_to_string(root.join("a.rs")).unwrap();
        assert!(
            now.contains("x.expect(\"checked\")") && now.contains("foo(1).expect(\"checked\")"),
            "{now}"
        );
        assert!(now.contains("\"y.unwrap()\""), "{now}");

        let err = call(json!({"pattern": "a; b", "language": "rust"}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("does not parse"), "{err}");
        assert!(call(json!({"pattern": "x", "language": "cobol"})).is_err());
    }
}
