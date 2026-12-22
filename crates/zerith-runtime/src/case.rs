//! The case board behind `investigate`: symptom, hypotheses with their
//! evidence, verdict. Kept as `case/board` events of the session, so a
//! compaction does not lose what was already ruled out.
//!
//! Hypotheses run at the same time, one read-only child each, on the network
//! mode's executor model; the judge gets the answers together.

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zerith_providers::Cancel;
use zerith_sessions::Store;

const KIND: &str = "case/board";
/// Characters of evidence kept per hypothesis.
const EVIDENCE_CHARS: usize = 1_200;
/// One child's time: the slowest reads on a busy OLT take about a minute.
const CHECK_LIMIT: Duration = Duration::from_secs(240);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Board {
    pub symptom: String,
    pub hypotheses: Vec<Hypothesis>,
    pub verdict: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Hypothesis {
    pub id: usize,
    pub claim: String,
    pub state: String,
    pub evidence: String,
}

impl Board {
    pub fn load(store: &Store, session: &str) -> Option<Board> {
        let v = store.last_event(session, KIND).ok()??;
        serde_json::from_value(v).ok()
    }

    fn save(&self, store: &Store, session: &str) -> Result<(), String> {
        let v = serde_json::to_value(self).map_err(|e| e.to_string())?;
        store
            .append_event(session, None, KIND, &v)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn render(&self) -> String {
        let mut s = format!("# Quadro do caso\nSintoma: {}", self.symptom);
        for h in &self.hypotheses {
            s.push_str(&format!("\n\n## {} [{}] {}", h.id, h.state, h.claim));
            if !h.evidence.is_empty() {
                s.push('\n');
                s.push_str(&h.evidence);
            }
        }
        if let Some(v) = &self.verdict {
            s.push_str(&format!("\n\nVeredito: {v}"));
        }
        s
    }
}

/// The open case as a note for the model after a compaction.
pub(crate) fn open_note(store: &Store, session: &str) -> Option<String> {
    let b = Board::load(store, session).filter(|b| b.verdict.is_none())?;
    Some(format!(
        "[A conversa foi resumida. O caso em aberto continua de onde parou; não refaça o que já tem prova.]\n{}",
        b.render()
    ))
}

/// What the child is asked. Self-contained: it does not see the conversation.
fn task(symptom: &str, claim: &str, check: &str) -> String {
    format!("Sintoma: {symptom}\nHipótese: {claim}\nComo testar: {check}")
}

/// `Resultado: confirmada` (first such line) and the rest as evidence. An
/// answer without the line is inconclusive, never a guess.
fn parse(answer: &str) -> (&'static str, String) {
    let mut state = None;
    let mut rest = Vec::new();
    for l in answer.lines() {
        let low = l
            .trim()
            .trim_start_matches(['*', '#', '-', ' '])
            .to_lowercase();
        if state.is_none() {
            if let Some(v) = low.strip_prefix("resultado:") {
                state = Some(match v.trim_matches(['*', ' ', '.', '`']) {
                    v if v.starts_with("confirmada") => "confirmada",
                    v if v.starts_with("descartada") => "descartada",
                    _ => "inconclusiva",
                });
                continue;
            }
        }
        if !low.starts_with("estado:") {
            rest.push(l);
        }
    }
    let text = rest.join("\n");
    let mut out: String = text.trim().chars().take(EVIDENCE_CHARS).collect();
    if out.len() < text.trim().len() {
        out.push_str(" […]");
    }
    (state.unwrap_or("inconclusiva"), out)
}

/// Runs one `investigate` call. `ask` runs a child to its end and returns its
/// final text; `(description, prompt, deadline)`.
pub(crate) fn run(
    db: &Path,
    session: &str,
    args: &Value,
    cancel: &Cancel,
    deadline: Instant,
    ask: &(dyn Fn(String, String, Instant) -> Result<String, String> + Sync),
) -> Result<String, String> {
    let store = Store::open(db).map_err(|e| format!("banco: {e}"))?;
    let symptom = args["symptom"].as_str().map(str::trim).unwrap_or("");
    // A closed case stays in the history; a new symptom opens another.
    let mut board = Board::load(&store, session)
        .filter(|b| b.verdict.is_none() || symptom.is_empty())
        .unwrap_or_default();
    if !symptom.is_empty() {
        board.symptom = symptom.to_string();
    }
    if board.symptom.is_empty() {
        return Err("primeira chamada do caso: informe symptom".into());
    }
    for j in args["judge"].as_array().into_iter().flatten() {
        let id = j["id"].as_u64().unwrap_or(0) as usize;
        let Some(h) = board.hypotheses.iter_mut().find(|h| h.id == id) else {
            return Err(format!("não há hipótese {id} no quadro"));
        };
        let state = j["state"].as_str().unwrap_or("");
        if !["confirmada", "descartada", "inconclusiva"].contains(&state) {
            return Err(format!("estado inválido: {state}"));
        }
        h.state = state.into();
        if let Some(why) = j["why"].as_str() {
            h.evidence.push_str(&format!("\nJulgador: {why}"));
        }
    }
    let todo: Vec<(usize, String, String)> = args["hypotheses"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, h)| {
            let s = |k: &str| h[k].as_str().unwrap_or("").trim().to_string();
            (board.hypotheses.len() + 1 + i, s("claim"), s("check"))
        })
        .collect();
    let until = deadline.min(Instant::now() + CHECK_LIMIT);
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|s| {
        for (id, claim, check) in &todo {
            let (tx, symptom) = (tx.clone(), &board.symptom);
            s.spawn(move || {
                let title: String = claim.chars().take(60).collect();
                let r = ask(title, task(symptom, claim, check), until);
                let _ = tx.send((*id, r));
            });
        }
    });
    drop(tx);
    let mut answers: Vec<(usize, Result<String, String>)> = rx.iter().collect();
    answers.sort_by_key(|(id, _)| *id);
    for (id, claim, _) in todo {
        let (state, evidence) = match answers.iter().find(|(i, _)| *i == id).map(|(_, r)| r) {
            Some(Ok(t)) => parse(t),
            Some(Err(e)) => ("inconclusiva", format!("não testada: {e}")),
            None => ("inconclusiva", "não testada".into()),
        };
        board.hypotheses.push(Hypothesis {
            id,
            claim,
            state: state.into(),
            evidence,
        });
    }
    if let Some(v) = args["verdict"].as_str().map(str::trim) {
        if !v.is_empty() {
            board.verdict = Some(v.to_string());
        }
    }
    board.save(&store, session)?;
    if cancel.is_cancelled() {
        return Err("cancelado".into());
    }
    Ok(board.render())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use zerith_sessions::SessionSource;

    fn db() -> (tempfile::TempDir, std::path::PathBuf, String) {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = dir.path().join("t.db");
        let sid = Store::open(&path)
            .unwrap()
            .create_session("caso", SessionSource::Native)
            .unwrap()
            .id;
        (dir, path, sid)
    }

    #[test]
    fn hypotheses_run_together_and_the_board_survives_for_the_next_call() {
        let (_d, path, sid) = db();
        let far = Instant::now() + Duration::from_secs(60);
        let c = Cancel::default();
        let barrier = std::sync::Barrier::new(2);
        // Only returns when both checks are running: serial would hang.
        let ask = |_: String, p: String, _: Instant| {
            barrier.wait();
            Ok(if p.contains("Hipótese: fibra") {
                "Resultado: descartada\nsinal -21 dBm".to_string()
            } else {
                "**Resultado:** confirmada\nVLAN 200 fora do trunk".to_string()
            })
        };
        let args = json!({"symptom": "PPPoE não sobe", "hypotheses": [
            {"claim": "fibra", "check": "sinal"}, {"claim": "vlan", "check": "trunk"}]});
        run(&path, &sid, &args, &c, far, &ask).unwrap();
        let store = Store::open(&path).unwrap();
        let b = Board::load(&store, &sid).unwrap();
        assert_eq!(b.hypotheses[0].state, "descartada");
        assert_eq!(b.hypotheses[0].evidence, "sinal -21 dBm");
        assert!(open_note(&store, &sid).unwrap().contains("VLAN 200"));

        let never = |_: String, _: String, _: Instant| -> Result<String, String> { panic!() };
        let out = run(&path, &sid, &json!({"verdict": "VLAN"}), &c, far, &never).unwrap();
        assert!(out.contains("Veredito: VLAN") && out.contains("PPPoE não sobe"));
        assert!(open_note(&store, &sid).is_none());
    }

    #[test]
    fn an_answer_without_a_result_or_that_failed_is_inconclusive() {
        assert_eq!(parse("Estado: concluído\nachei algo").0, "inconclusiva");
        assert_eq!(parse("Estado: concluído\nachei algo").1, "achei algo");
        assert_eq!(parse("- Resultado: `confirmada`.").0, "confirmada");
        let (_d, path, sid) = db();
        let fail = |_: String, _: String, _: Instant| Err("sem acesso".to_string());
        let args = json!({"symptom": "x", "hypotheses": [{"claim": "a", "check": "b"}]});
        let far = Instant::now() + Duration::from_secs(5);
        let out = run(&path, &sid, &args, &Cancel::default(), far, &fail).unwrap();
        assert!(out.contains("[inconclusiva]") && out.contains("sem acesso"));
    }
}
