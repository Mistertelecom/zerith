//! Routines: scripts that already did a task, kept to be run again instead of
//! written again. One `.py` per routine in `<data>/routines`, run through
//! `execute_code`, so every tool call inside keeps the same rules, approvals
//! and masking as any other script.
//!
//! A skill tells the model how to do something, memory holds the facts; a
//! routine is the part that runs without the model working it out again.
//!
//! ponytail: the model picks the routine from a list in the prompt. A
//! shortcut that skips the model can come if picking it proves slow.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

/// Ends the lines that hand `ARGS` to the script.
const ARGS_END: &str = "# zerith-args-end\n";
const HEADER: &str = "# zerith-routine: ";
/// Size of the list in the prompt.
const LIST_BUDGET: usize = 1500;

pub fn dir() -> PathBuf {
    zerith_core::Paths::resolve().root().join("routines")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The last script of each conversation that ran well, for a `save_as` that
/// must not run it again (a change would be applied twice).
fn last_runs() -> std::sync::MutexGuard<'static, HashMap<String, String>> {
    static LAST: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    LAST.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Puts the code that will run into `args["code"]`, before rules and approval
/// look at it: the saved script for `routine`, with `args` as `ARGS`.
pub fn resolve(dir: &Path, args: &mut Value) -> Result<(), String> {
    let name = args["routine"].as_str().unwrap_or("").trim().to_string();
    let written = args["code"].as_str().unwrap_or("").to_string();
    let code = if name.is_empty() {
        written
    } else if !written.trim().is_empty() {
        return Err("erro: use `routine` ou `code`, não os dois".into());
    } else {
        if !valid_name(&name) {
            return Err(format!("erro: nome de rotina inválido: {name}"));
        }
        std::fs::read_to_string(dir.join(format!("{name}.py"))).map_err(|_| {
            let known: Vec<String> = list(dir).into_iter().map(|r| r.0).collect();
            format!(
                "erro: rotina `{name}` não existe. Disponíveis: {}",
                if known.is_empty() {
                    "nenhuma".into()
                } else {
                    known.join(", ")
                }
            )
        })?
    };
    if code.trim().is_empty() {
        return Ok(());
    }
    let given = match &args["args"] {
        Value::Null => Value::Object(Default::default()),
        // Some models send the object as a JSON string.
        Value::String(s) => {
            serde_json::from_str(s).map_err(|_| "erro: `args` precisa ser um objeto")?
        }
        v => v.clone(),
    };
    if !given.is_object() {
        return Err("erro: `args` precisa ser um objeto".into());
    }
    // A JSON string literal is also a Python string literal.
    let literal = serde_json::to_string(&given.to_string()).map_err(|e| e.to_string())?;
    args["code"] = Value::String(format!(
        "import json\nARGS = json.loads({literal})\n{ARGS_END}{code}"
    ));
    Ok(())
}

/// The script as written, without the `ARGS` lines.
fn original(code: &str) -> &str {
    code.split_once(ARGS_END).map_or(code, |(_, rest)| rest)
}

/// Writes routine `name`, keeping the version it replaces as `.bak`.
pub fn save(dir: &Path, name: &str, description: &str, code: &str) -> Result<String, String> {
    if !valid_name(name) {
        return Err(format!(
            "nome de rotina inválido: `{name}` (use letras minúsculas, números, - e _)"
        ));
    }
    let body = original(code);
    if body.trim().is_empty() {
        return Err("não há script para salvar".into());
    }
    let body = match body.strip_prefix(HEADER) {
        Some(rest) => rest.split_once('\n').map_or("", |(_, b)| b),
        None => body,
    };
    // A secret in a routine would be replayed and shown for ever.
    if zerith_security::redact(body) != body {
        return Err(
            "o script parece conter segredo: use o nome do equipamento e o cofre, sem senha escrita"
                .into(),
        );
    }
    let path = dir.join(format!("{name}.py"));
    let old_description = list(dir)
        .into_iter()
        .find(|r| r.0 == name)
        .map(|r| r.1)
        .unwrap_or_default();
    let description = match description.trim() {
        "" => old_description,
        d => d.replace(['\n', '\r'], " "),
    };
    if description.is_empty() {
        return Err("informe `description`: o que a rotina faz e quais `args` usa".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("erro criando {}: {e}", dir.display()))?;
    if path.is_file() {
        let _ = std::fs::copy(&path, dir.join(format!("{name}.py.bak")));
    }
    std::fs::write(&path, format!("{HEADER}{description}\n{body}"))
        .map_err(|e| format!("erro gravando {}: {e}", path.display()))?;
    Ok(format!(
        "rotina `{name}` salva. Da próxima vez: execute_code {{\"routine\": \"{name}\", \"args\": {{...}}}}"
    ))
}

/// `save_as` with nothing to run: saves the last script that ran well.
pub fn save_last(dir: &Path, session: &str, args: &Value) -> Option<Result<String, String>> {
    let name = args["save_as"].as_str().filter(|n| !n.trim().is_empty())?;
    let empty = |k: &str| args[k].as_str().is_none_or(|v| v.trim().is_empty());
    if !empty("code") || !empty("routine") {
        return None;
    }
    let Some(code) = last_runs().get(session).cloned() else {
        return Some(Err("nenhum script terminou bem nesta conversa".into()));
    };
    Some(save(
        dir,
        name.trim(),
        args["description"].as_str().unwrap_or(""),
        &code,
    ))
}

/// After a script ran: remembers it, saves it when asked, and otherwise offers
/// to, at the one moment the model knows it worked.
pub fn after_run(dir: &Path, session: &str, args: &Value, ok: bool, output: &mut String) {
    let code = args["code"].as_str().unwrap_or("");
    let save_as = args["save_as"].as_str().map(str::trim).unwrap_or("");
    if !ok {
        if !save_as.is_empty() {
            output.push_str("\n[rotina não salva: o script terminou com erro]");
        }
        return;
    }
    last_runs().insert(session.to_string(), code.to_string());
    if !save_as.is_empty() {
        let note = save(
            dir,
            save_as,
            args["description"].as_str().unwrap_or(""),
            code,
        )
        .unwrap_or_else(|e| format!("rotina não salva: {e}"));
        output.push_str(&format!("\n[{note}]"));
    } else if args["routine"].as_str().is_none_or(str::is_empty)
        && !output.contains("[0 chamada(s)")
    {
        output.push_str(
            "\n[Se esta tarefa tende a se repetir, guarde agora sem rodar de novo: execute_code \
             {\"save_as\": \"nome\", \"description\": \"o que faz e quais args usa\"}]",
        );
    }
}

/// `(name, description)` of every routine, by name.
pub fn list(dir: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.extension()? != "py" {
                return None;
            }
            let name = path.file_stem()?.to_str()?.to_string();
            if !valid_name(&name) {
                return None;
            }
            let text = std::fs::read_to_string(&path).ok()?;
            let description = text
                .lines()
                .next()
                .and_then(|l| l.strip_prefix(HEADER))
                .unwrap_or("")
                .to_string();
            Some((name, description))
        })
        .collect();
    out.sort();
    out
}

/// A routine as a screen shows it.
pub struct Routine {
    pub name: String,
    pub description: String,
    /// `(name, optional)` of each arg.
    pub params: Vec<(String, bool)>,
    pub code: String,
    pub path: PathBuf,
    pub modified: Option<std::time::SystemTime>,
}

/// Every routine with its script, by name.
pub fn details(dir: &Path) -> Vec<Routine> {
    list(dir)
        .into_iter()
        .filter_map(|(name, description)| {
            let path = dir.join(format!("{name}.py"));
            let code = std::fs::read_to_string(&path).ok()?;
            Some(Routine {
                params: params(&description, &code),
                modified: std::fs::metadata(&path).and_then(|m| m.modified()).ok(),
                name,
                description,
                code,
                path,
            })
        })
        .collect()
}

/// The args a routine takes: what its description declares (`args: olt,
/// serial?`), then any `ARGS` key the script reads that it left out.
fn params(description: &str, code: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut add = |name: &str, optional: bool| {
        let ident = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if ident && out.iter().all(|p| p.0 != name) {
            out.push((name.to_string(), optional));
        }
    };
    if let Some((_, declared)) = description.split_once("args:") {
        // The declaration ends with its sentence; "(gpon1/1)" is an example.
        let declared = declared.split(['.', ';']).next().unwrap_or("");
        let mut plain = String::new();
        let mut depth = 0;
        for c in declared.chars() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                c if depth == 0 => plain.push(c),
                _ => {}
            }
        }
        for piece in plain.split(',') {
            let either = piece.contains(" e/ou ");
            for part in piece.split(" e/ou ").flat_map(|p| p.split(" e ")) {
                if let Some(word) = part.split_whitespace().next() {
                    add(word.trim_end_matches('?'), either || word.ends_with('?'));
                }
            }
        }
    }
    for (opening, optional) in [("ARGS[", false), ("ARGS.get(", true)] {
        for rest in original(code).split(opening).skip(1) {
            let mut chars = rest.chars();
            if let Some(quote @ ('"' | '\'')) = chars.next() {
                add(chars.as_str().split(quote).next().unwrap_or(""), optional);
            }
        }
    }
    out
}

/// Takes `name` off the list. The script stays beside it as `.bak`.
pub fn remove(dir: &Path, name: &str) -> Result<(), String> {
    if !valid_name(name) {
        return Err(format!("nome de rotina inválido: `{name}`"));
    }
    std::fs::rename(
        dir.join(format!("{name}.py")),
        dir.join(format!("{name}.py.bak")),
    )
    .map_err(|e| format!("erro excluindo a rotina `{name}`: {e}"))
}

/// The list for the turn's reminder; empty when there is none.
pub fn prompt_block(dir: &Path) -> String {
    let routines = list(dir);
    if routines.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "Rotinas prontas (scripts que já funcionaram). Se o pedido é o de uma delas, rode \
         `execute_code` com `routine` e `args` em vez de refazer o passo a passo; se falhar, \
         corrija e salve de novo com o mesmo nome.",
    );
    for (i, (name, description)) in routines.iter().enumerate() {
        let line = format!("\n- {name}: {description}");
        if out.len() + line.len() > LIST_BUDGET {
            out.push_str(&format!("\n(+{} em {})", routines.len() - i, dir.display()));
            break;
        }
        out.push_str(&line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("routines-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_saved_script_runs_again_with_its_args_and_is_listed() {
        let dir = scratch("roundtrip");
        let code = "print(ARGS['olt'])";
        save(&dir, "ont-pendentes", "ONTs pendentes; args: olt", code).unwrap();
        assert_eq!(
            list(&dir),
            vec![("ont-pendentes".into(), "ONTs pendentes; args: olt".into())]
        );
        assert!(prompt_block(&dir).contains("- ont-pendentes: ONTs pendentes"));

        let mut args = json!({"routine": "ont-pendentes", "args": {"olt": "matriz \"1\""}});
        resolve(&dir, &mut args).unwrap();
        let run = args["code"].as_str().unwrap();
        assert!(
            run.starts_with("import json\nARGS = json.loads(\""),
            "{run}"
        );
        assert!(run.ends_with(code), "{run}");

        // Saving what ran keeps neither the old header nor the args.
        save(&dir, "ont-pendentes", "", run).unwrap();
        let text = std::fs::read_to_string(dir.join("ont-pendentes.py")).unwrap();
        assert_eq!(
            text,
            "# zerith-routine: ONTs pendentes; args: olt\nprint(ARGS['olt'])"
        );
        assert!(dir.join("ont-pendentes.py.bak").is_file());
    }

    #[test]
    fn a_screen_gets_the_args_to_ask_for_and_can_remove_a_routine() {
        let dir = scratch("details");
        save(
            &dir,
            "ont-sinal",
            "Sinal; args: olt, serial e/ou pon (gpon1/1), aplicar?. Só leitura",
            "print(ARGS['olt'], ARGS.get(\"porta\"), ARGS[0])",
        )
        .unwrap();
        let found = details(&dir);
        let args: Vec<(&str, bool)> = found[0]
            .params
            .iter()
            .map(|p| (p.0.as_str(), p.1))
            .collect();
        assert_eq!(
            args,
            [
                ("olt", false),
                ("serial", true),
                ("pon", true),
                ("aplicar", true),
                ("porta", true)
            ]
        );

        assert!(remove(&dir, "../fora").is_err());
        remove(&dir, "ont-sinal").unwrap();
        assert!(details(&dir).is_empty());
        assert!(dir.join("ont-sinal.py.bak").is_file());
    }

    /// What makes the model reuse one: it is told, in the turn's reminder.
    #[test]
    fn saved_routines_reach_the_model_beside_the_skills() {
        let data = scratch("prompt");
        let lib = zerith_skills::Library::open(data.join("skills")).unwrap();
        let ctx = || crate::TurnContext {
            skills: Some(&lib),
            no_project_instructions: true,
            ..Default::default()
        };
        let reminder = |c| {
            crate::build_prompt_context("t", c, true, "rotinas", "oi")
                .dynamic_reminder
                .unwrap_or_default()
        };
        assert!(!reminder(ctx()).contains("Rotinas prontas"));
        save(&data.join("routines"), "eco", "repete; args: x", "print(1)").unwrap();
        assert!(reminder(ctx()).contains("- eco: repete; args: x"));
    }

    #[test]
    fn bad_names_secrets_and_mixed_calls_are_refused() {
        let dir = scratch("refused");
        assert!(save(&dir, "../fora", "x", "print(1)").is_err());
        assert!(save(&dir, "ok", "", "print(1)").is_err(), "no description");
        let secret = "key = \"sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789\"";
        assert!(save(&dir, "ok", "x", secret).is_err());
        for mut args in [
            json!({"routine": "nao-existe"}),
            json!({"routine": "../x"}),
            json!({"routine": "a", "code": "print(1)"}),
            json!({"code": "print(1)", "args": [1]}),
        ] {
            assert!(resolve(&dir, &mut args).is_err(), "{args}");
        }
    }

    #[test]
    fn a_good_run_offers_to_be_saved_and_saving_does_not_run_it_again() {
        let dir = scratch("offer");
        let mut out = "42\n[2 chamada(s) de ferramenta]".to_string();
        after_run(&dir, "s1", &json!({"code": "print(42)"}), true, &mut out);
        assert!(out.contains("save_as"), "{out}");
        let ask = json!({"save_as": "resposta", "description": "diz 42"});
        save_last(&dir, "s1", &ask).unwrap().unwrap();
        assert_eq!(list(&dir).len(), 1);
        assert!(save_last(&dir, "outra", &ask).unwrap().is_err());
        assert!(save_last(&dir, "s1", &json!({"code": "x", "save_as": "n"})).is_none());

        // A failed script is neither remembered nor saved.
        let mut out = String::new();
        after_run(
            &dir,
            "s2",
            &json!({"code": "boom", "save_as": "falhou", "description": "x"}),
            false,
            &mut out,
        );
        assert!(out.contains("não salva"), "{out}");
        assert_eq!(list(&dir).len(), 1);
    }
}
