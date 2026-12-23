//! Joining skills that teach the same thing.
//!
//! The learning review writes a skill per discovery, and three of them ended
//! up covering one procedure: each request loaded one, with a third of what
//! was known. [`groups`] finds them by the words they share, a model writes
//! the joined text, and [`Library::merge_skills`] puts it in place.
//!
//! What does not depend on the model:
//! - nothing is lost: a line of a source whose commands or words are not in
//!   the joined text is put back ([`lost_lines`]), and a text that lost most
//!   of a source is refused;
//! - nothing is deleted: the sources stay on disk, disabled, and removing the
//!   joined skill brings them back;
//! - an old name keeps working: it loads the joined skill.

use std::collections::{HashMap, HashSet};

use crate::author::{AuthorError, NewSkill, AI_SOURCE};
use crate::install::{Installed, Library, Status};
use crate::search::tokens;

/// Cosine from which two skills are worth asking a model about. In a real
/// library of 186, three copies of one procedure scored 0.61 or more, a pair
/// that does two steps of one job 0.46, and every other pair under 0.39.
const SIMILAR: f64 = 0.42;
const MAX_GROUP: usize = 4;
/// Share of a source's lines that may be missing before the joined text is
/// taken as a bad one.
const MAX_LOST: f64 = 0.4;
/// Share of a line's words that must be in the joined text.
const LINE_WORDS: f64 = 0.6;

type Vector = HashMap<String, f64>;

fn vectors(texts: &[String]) -> Vec<Vector> {
    let counts: Vec<HashMap<String, f64>> = texts
        .iter()
        .map(|t| {
            let mut c = HashMap::new();
            for w in tokens(t) {
                *c.entry(w).or_insert(0.0) += 1.0;
            }
            c
        })
        .collect();
    let mut df: HashMap<&str, f64> = HashMap::new();
    for c in &counts {
        for w in c.keys() {
            *df.entry(w).or_default() += 1.0;
        }
    }
    let n = texts.len() as f64;
    counts
        .iter()
        .map(|c| {
            let mut v: Vector = c
                .iter()
                .map(|(w, tf)| (w.clone(), (1.0 + tf.ln()) * (1.0 + n / df[w.as_str()]).ln()))
                .collect();
            let norm = v.values().map(|x| x * x).sum::<f64>().sqrt().max(1e-9);
            v.values_mut().for_each(|x| *x /= norm);
            v
        })
        .collect()
}

fn cosine(a: &Vector, b: &Vector) -> f64 {
    let (a, b) = if a.len() < b.len() { (a, b) } else { (b, a) };
    a.iter().filter_map(|(w, x)| Some(x * b.get(w)?)).sum()
}

fn text_of(lib: &Library, row: &Installed) -> String {
    format!(
        "{} {}\n{}",
        row.name.replace('-', " "),
        row.description,
        lib.load_body(&row.name).unwrap_or_default()
    )
}

/// The enabled skills the model wrote, most like `text` first.
pub fn closest_ai_skills(lib: &Library, text: &str, limit: usize) -> Vec<Installed> {
    let rows: Vec<Installed> = lib
        .manifest()
        .map(|m| m.skills)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.source.starts_with(AI_SOURCE) && s.merged_into.is_none())
        .collect();
    let mut texts: Vec<String> = rows.iter().map(|r| text_of(lib, r)).collect();
    texts.push(text.to_string());
    let mut vecs = vectors(&texts);
    let Some(wanted) = vecs.pop() else {
        return Vec::new();
    };
    let mut ranked: Vec<(f64, Installed)> = vecs
        .iter()
        .zip(rows)
        .map(|(v, r)| (cosine(v, &wanted), r))
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    ranked.into_iter().take(limit).map(|(_, r)| r).collect()
}

/// Skills the model wrote that look like the same subject, the closest group
/// first, no skill in two groups. A candidate, not a verdict: who reads them
/// decides.
pub fn groups(lib: &Library) -> Vec<Vec<String>> {
    let rows = lib.manifest().map(|m| m.skills).unwrap_or_default();
    let texts: Vec<String> = rows.iter().map(|r| text_of(lib, r)).collect();
    // Weighed against the whole library, compared only among the model's own.
    let vecs = vectors(&texts);
    let ours: Vec<usize> = (0..rows.len())
        .filter(|&i| rows[i].source.starts_with(AI_SOURCE) && rows[i].status == Status::Enabled)
        .collect();
    let mut pairs = Vec::new();
    for (n, &a) in ours.iter().enumerate() {
        for &b in &ours[n + 1..] {
            let s = cosine(&vecs[a], &vecs[b]);
            if s >= SIMILAR {
                pairs.push((s, a, b));
            }
        }
    }
    pairs.sort_by(|x, y| y.0.total_cmp(&x.0));
    let alike: HashSet<(usize, usize)> = pairs
        .iter()
        .flat_map(|&(_, a, b)| [(a, b), (b, a)])
        .collect();
    let mut used = HashSet::new();
    let mut out = Vec::new();
    for &(_, a, b) in &pairs {
        if used.contains(&a) || used.contains(&b) {
            continue;
        }
        let mut group = vec![a, b];
        for &c in &ours {
            // Like every one of them, not a chain that drifts.
            if group.len() < MAX_GROUP
                && !used.contains(&c)
                && !group.contains(&c)
                && group.iter().all(|&g| alike.contains(&(g, c)))
            {
                group.push(c);
            }
        }
        used.extend(group.iter().copied());
        out.push(group.into_iter().map(|i| rows[i].name.clone()).collect());
    }
    out
}

/// Words of a command, the `<placeholders>` out: two skills name the same
/// blank in different ways.
fn command_words(code: &str) -> Vec<String> {
    let mut bare = String::new();
    let mut depth = 0usize;
    for c in code.chars() {
        match c {
            '<' => {
                depth += 1;
                bare.push(' ');
            }
            '>' if depth > 0 => depth -= 1,
            _ if depth == 0 => bare.push(c),
            _ => {}
        }
    }
    // An unclosed `<` is a redirection, not a blank.
    every_word(if depth == 0 { &bare } else { code })
}

/// Unlike [`tokens`], keeps words of one character: `port 1` is not `port 3`.
fn every_word(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

/// The lines of `source` (a skill body) that `merged` does not say: a command
/// that no line there has, or most of the words missing.
pub fn lost_lines(source: &str, merged: &str) -> Vec<String> {
    let there: Vec<HashSet<String>> = merged
        .lines()
        .map(|l| every_word(l).into_iter().collect())
        .collect();
    let all: HashSet<String> = tokens(merged).into_iter().collect();
    let has_command = |code: &str| {
        let words = command_words(code);
        words.is_empty() || there.iter().any(|l| words.iter().all(|w| l.contains(w)))
    };
    let mut fenced = false;
    let mut out = Vec::new();
    for line in source.lines() {
        let l = line.trim();
        if l.starts_with("```") {
            fenced = !fenced;
            continue;
        }
        // A heading, or a "Steps:" before a list, teaches nothing by itself.
        let lead = l.starts_with('#') || (l.ends_with(':') && !l.contains('`'));
        if l.is_empty() || (lead && !fenced) {
            continue;
        }
        let commands_there = if fenced {
            has_command(l)
        } else {
            l.split('`').skip(1).step_by(2).all(has_command)
        };
        let words: Vec<String> = tokens(l)
            .into_iter()
            .filter(|w| w.chars().count() >= 4)
            .collect();
        let found = words.iter().filter(|w| all.contains(*w)).count();
        let said = words.len() < 3 || found as f64 >= LINE_WORDS * words.len() as f64;
        if !commands_there || !said {
            out.push(if fenced {
                format!("`{l}`")
            } else {
                l.trim_start_matches(['-', '*', ' ']).to_string()
            });
        }
    }
    out
}

fn content_lines(body: &str) -> usize {
    body.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("```"))
        .count()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub name: String,
    /// Lines of the sources the written text had left out, put back.
    pub put_back: usize,
    /// In use already. `false`: a source is the person's own, so nothing
    /// changes until they turn the joined skill on.
    pub enabled: bool,
}

fn refuse<T>(msg: impl Into<String>) -> Result<T, AuthorError> {
    Err(AuthorError::Refused(msg.into()))
}

impl Library {
    /// Puts `new`, written from `sources`, in their place. All of them the
    /// model's own: at once. Any other: it waits, disabled, for the person to
    /// turn it on, and only then the sources go off.
    pub fn merge_skills(
        &self,
        new: &NewSkill,
        sources: &[String],
        session: &str,
    ) -> Result<Merged, AuthorError> {
        let rows = self.manifest()?.skills;
        let mut from: Vec<&Installed> = Vec::new();
        for name in sources {
            let Some(row) = rows.iter().find(|r| r.name == *name) else {
                return refuse(format!("não há skill instalada chamada {name:?}"));
            };
            if let Some(at) = &row.merged_into {
                return refuse(format!("{name:?} já foi juntada em {at:?}"));
            }
            if !from.iter().any(|f| f.name == row.name) {
                from.push(row);
            }
        }
        if from.len() < 2 {
            return refuse("juntar pede pelo menos duas skills diferentes");
        }
        let mut new = new.clone();
        let mut extra: Vec<String> = Vec::new();
        for row in &from {
            let full = self.load_body(&row.name)?;
            let body = crate::parse(&full).map_or(full.as_str(), |(_, b)| b);
            let lost = lost_lines(body, &new.instructions);
            if lost.len() > 1 && lost.len() as f64 > MAX_LOST * content_lines(body).max(1) as f64 {
                return refuse(format!(
                    "o texto junto deixou de fora {} de {} linhas de {:?}; releia a skill e traga o que falta",
                    lost.len(),
                    content_lines(body),
                    row.name
                ));
            }
            extra.extend(lost);
            for (path, text) in self.support_files(row)? {
                match new.files.iter().find(|(p, _)| *p == path) {
                    Some((_, same)) if *same == text => {}
                    Some(_) => {
                        return refuse(format!(
                            "duas das skills têm um {path:?} diferente; junte os arquivos em `references` antes"
                        ))
                    }
                    None => new.files.push((path, text)),
                }
            }
        }
        let mut seen = HashSet::new();
        extra.retain(|l| seen.insert(tokens(l)));
        if !extra.is_empty() {
            new.instructions = format!(
                "{}\n\n## Outros detalhes\n\n- {}",
                new.instructions.trim_end(),
                extra.join("\n- ")
            );
        }
        let made = self.create_ai_skill(&new, session)?;
        let names: Vec<String> = from.iter().map(|r| r.name.clone()).collect();
        let uses = from.iter().map(|r| r.use_count).sum();
        self.record_merge(&made.name, &names, uses)?;
        let ours = from.iter().all(|r| r.source.starts_with(AI_SOURCE));
        let enabled = ours && made.notes.is_empty();
        if enabled {
            self.set_status(&made.name, Status::Enabled)?;
        }
        Ok(Merged {
            name: made.name,
            put_back: extra.len(),
            enabled,
        })
    }

    /// The text files next to a skill's `SKILL.md`. A script or a file of
    /// another kind stops the merge: the joined skill could not carry it.
    fn support_files(&self, row: &Installed) -> Result<Vec<(String, String)>, AuthorError> {
        let dir = self.root().join(&row.dir);
        let mut out = Vec::new();
        let mut stack = vec![dir.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(d)?.flatten() {
                let path = e.path();
                if e.file_type()?.is_dir() {
                    stack.push(path);
                    continue;
                }
                let rel = path
                    .strip_prefix(&dir)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                if rel == "SKILL.md" {
                    continue;
                }
                let Some(text) = crate::author::check_rel_path(&rel)
                    .ok()
                    .and_then(|_| std::fs::read_to_string(&path).ok())
                else {
                    return refuse(format!(
                        "{:?} traz {rel:?}, que uma skill escrita pela IA não pode levar (script ou arquivo que não é texto)",
                        row.name
                    ));
                };
                out.push((rel, text));
            }
        }
        out.sort();
        Ok(out)
    }

    /// The skill that answers for `name`: itself, or the one it was joined
    /// into, however many times.
    pub fn resolve(&self, name: &str) -> String {
        let rows = self.manifest().map(|m| m.skills).unwrap_or_default();
        let mut at = name.to_string();
        for _ in 0..8 {
            match rows.iter().find(|r| r.name == at) {
                Some(Installed {
                    status: Status::Disabled,
                    merged_into: Some(next),
                    ..
                }) => at = next.clone(),
                _ => break,
            }
        }
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn lib() -> (Library, PathBuf) {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../target/test-scratch/merge-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        (Library::open(root.join("lib")).unwrap(), root)
    }

    fn ai(l: &Library, name: &str, description: &str, body: &str) {
        l.create_ai_skill(&new(name, description, body), "s")
            .unwrap();
        l.set_status(name, Status::Enabled).unwrap();
    }

    fn new(name: &str, description: &str, body: &str) -> NewSkill {
        NewSkill {
            name: name.into(),
            description: description.into(),
            instructions: body.into(),
            ..NewSkill::default()
        }
    }

    const A: &str = "# Consulta de ONT\n\n1. Conecte na OLT e rode `show gpon onu <serial> summary` para achar a PON e a posição.\n2. Leia o MAC aprendido com `show interface gpon<PON> onu mac`.\n";
    const B: &str = "# Inspeção de ONT\n\n1. Rode `show gpon onu <sn> summary` na OLT para ver PON, posição e perfil da ONT.\n2. Veja erros de configuração com `show gpon onu <sn> config-errors`.\n- ONT INVALID não entra na contagem do perfil.\n";

    fn library() -> (Library, PathBuf) {
        let (l, root) = lib();
        ai(
            &l,
            "ont-consulta",
            "Use when consulting an ONT on the OLT: PON, posição, perfil, MAC.",
            A,
        );
        ai(
            &l,
            "ont-inspecao",
            "Use when inspecting an ONT on the OLT: PON, posição, perfil, erros.",
            B,
        );
        ai(&l, "tauri-build", "Use when the Tauri release build fails on Windows.", "# Build\n\n1. Rode `cargo tauri build --no-bundle`.\n2. Apague a pasta target se o linker falhar.\n");
        ai(
            &l,
            "sqlite-indice",
            "Use when a unique index must ignore deleted rows.",
            "# Índice parcial\n\n1. Crie com `CREATE UNIQUE INDEX i ON t(c) WHERE deleted = 0`.\n",
        );
        (l, root)
    }

    #[test]
    fn only_skills_on_the_same_subject_are_grouped() {
        let (l, _r) = library();
        let g = groups(&l);
        assert_eq!(g.len(), 1, "{g:?}");
        assert_eq!(g[0], ["ont-consulta", "ont-inspecao"]);
        let near = closest_ai_skills(&l, "ver o perfil de uma ONT na OLT", 2);
        assert!(near.iter().all(|r| r.name.starts_with("ont-")), "{near:?}");
    }

    #[test]
    fn a_command_left_out_of_the_joined_text_comes_back() {
        // Another name for the blank is the same command.
        assert!(lost_lines(
            "2. Rode `show gpon onu <serial> summary` agora",
            "Rode `show gpon onu <sn> summary` agora"
        )
        .is_empty());
        // The words are there, the command is not on any one line.
        let lost = lost_lines(B, "`show gpon onu <sn> summary`: PON, posição e perfil da ONT na OLT. INVALID não entra na contagem do perfil. erros de configuração");
        assert_eq!(lost.len(), 1, "{lost:?}");
        assert!(lost[0].contains("config-errors"));
        assert!(lost_lines("Passos (todos de leitura):", "x").is_empty());
        assert_eq!(lost_lines("- `show port 3`", "`show port 1`").len(), 1);
        let lost = lost_lines("```\nshow onu 1 detail\n```", "show onu summary");
        assert_eq!(lost, ["`show onu 1 detail`"]);
    }

    #[test]
    fn joining_keeps_everything_and_can_be_undone() {
        let (l, _r) = library();
        l.record_use("ont-consulta").unwrap();
        let joined = "# ONT na OLT\n\n1. `show gpon onu <serial> summary`: PON, posição e perfil da ONT; conecte na OLT para achar.\n2. MAC aprendido: `show interface gpon<PON> onu mac`; leia.\n3. Erros de configuração: `show gpon onu <serial> config-errors`; veja.\n";
        let sources = ["ont-consulta".to_string(), "ont-inspecao".to_string()];
        let m = l
            .merge_skills(
                &new("ont-na-olt", "Use when reading an ONT on the OLT.", joined),
                &sources,
                "s",
            )
            .unwrap();
        assert!(m.enabled);
        assert_eq!(m.put_back, 1, "the INVALID note was left out");
        let body = l.skill_body("ont-na-olt").unwrap();
        assert!(body.contains("ONT INVALID não entra"), "{body}");
        // The old name loads the joined skill; the old files are still there.
        assert_eq!(l.skill_body("ont-consulta").unwrap(), body);
        assert!(l
            .load_body("ont-consulta")
            .unwrap()
            .contains("Consulta de ONT"));
        let on: Vec<_> = l.enabled().unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(on, ["tauri-build", "sqlite-indice", "ont-na-olt"]);
        assert!(groups(&l).is_empty());
        let row = |n: &str| {
            let m = l.manifest().unwrap();
            m.skills.into_iter().find(|s| s.name == n).unwrap()
        };
        assert_eq!(row("ont-na-olt").use_count, 1);

        l.delete_ai_skill("ont-na-olt").unwrap();
        assert_eq!(row("ont-consulta").status, Status::Enabled);
        assert_eq!(row("ont-inspecao").merged_into, None);
        assert!(l
            .skill_body("ont-consulta")
            .unwrap()
            .contains("Consulta de ONT"));
    }

    #[test]
    fn a_text_that_lost_a_source_is_refused_and_changes_nothing() {
        let (l, _r) = library();
        let sources = ["ont-consulta".to_string(), "ont-inspecao".to_string()];
        let before = l.manifest().unwrap();
        let err = l
            .merge_skills(
                &new("ont-na-olt", "Use when x.", "Conecte na OLT."),
                &sources,
                "s",
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("deixou de fora"), "{err}");
        assert_eq!(l.manifest().unwrap(), before);
        assert!(!l.root().join("ont-na-olt").exists());
    }

    #[test]
    fn the_persons_own_skill_waits_for_them_to_turn_the_joined_one_on() {
        let (l, root) = library();
        let src = root.join("minha");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("SKILL.md"),
            format!("---\nname: minha-ont\ndescription: ONT na OLT\n---\n{A}"),
        )
        .unwrap();
        l.install(&src, "mine").unwrap();
        let sources = ["minha-ont".to_string(), "ont-consulta".to_string()];
        let m = l
            .merge_skills(&new("ont-unica", "Use when x.", A), &sources, "s")
            .unwrap();
        assert!(!m.enabled);
        assert!(l.skill_body("ont-unica").is_none());
        assert!(l.skill_body("minha-ont").is_some(), "still in use");
        l.set_status("ont-unica", Status::Enabled).unwrap();
        assert_eq!(l.resolve("minha-ont"), "ont-unica");
        // Turned back on by hand, it answers for itself again.
        l.set_status("minha-ont", Status::Enabled).unwrap();
        assert_eq!(l.resolve("minha-ont"), "minha-ont");

        // A script cannot ride in a skill the model writes.
        std::fs::create_dir_all(l.root().join("minha-ont/scripts")).unwrap();
        std::fs::write(l.root().join("minha-ont/scripts/x.py"), "print(1)").unwrap();
        let sources = ["minha-ont".to_string(), "tauri-build".to_string()];
        let err = l
            .merge_skills(&new("ont-outra", "Use when x.", A), &sources, "s")
            .unwrap_err()
            .to_string();
        assert!(err.contains("scripts/x.py"), "{err}");
    }
}
