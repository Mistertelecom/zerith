//! The decision model chooses which skills and memories ride along with a
//! request. It reads the whole catalog, not the search hits: of the skills a
//! turn went on to load, word search listed 58% among its five suggestions
//! and this choice 83% (24 loads over 36 real requests, 2026-12-22), in 0.3 s.
//!
//! Additive and fail-open: the person's rules never depend on it, the search
//! results still fill the remaining places, and with no decision model or no
//! answer the search decides alone, as before.

use zerith_memory::{Fact, FactKind, MemoryBackend, Scope};
use zerith_providers::Cancel;

use crate::decision::DecisionClient;

/// Skills put ahead of the search results.
const SKILLS: usize = 4;
/// Memories put ahead of the search results.
const FACTS: usize = 8;
/// Below this share a pick is noise among hundreds of options.
const MIN_SHARE: f64 = 0.01;
/// Options in one question; the newest facts first.
// ponytail: one question; split and merge if a memory outgrows it.
const MAX_OPTIONS: usize = 300;
const OPTION_CHARS: usize = 160;

const SKILL_QUESTION: &str = "Which skill gives the procedure needed to do this request? Judge by what the person wants done and the equipment or system involved, not by words in common.";
const FACT_QUESTION: &str = "Which stored note helps to do this request? Judge by the client, equipment, system or project the request is about, not by words in common.";

#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Picks {
    pub skills: Vec<String>,
    pub facts: Vec<i64>,
}

fn clip(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(OPTION_CHARS)
        .collect()
}

/// The request with what came before it: "continue" alone names nothing.
pub(crate) fn state(title: &str, prior: &[String], prompt: &str) -> String {
    let mut s = String::from("Conversation so far:\n");
    s.extend(title.chars().take(80));
    for p in prior.iter().rev().take(3).rev() {
        s.push('\n');
        s.extend(p.chars().take(200));
    }
    s.push_str("\n\nRequest now:\n");
    s.extend(prompt.chars().take(1_000));
    s
}

fn best(ranked: Option<Vec<(String, f64)>>, take: usize) -> Vec<String> {
    ranked
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, p)| *p >= MIN_SHARE)
        .take(take)
        .map(|(n, _)| n)
        .collect()
}

/// Facts the choice covers: rules and preferences ride by their own logic.
fn selectable(f: &Fact) -> bool {
    f.superseded_by.is_none() && !matches!(f.kind, FactKind::Instruction | FactKind::Preference)
}

/// Asks both questions at the same time.
pub(crate) fn choose(
    decision: &DecisionClient,
    state: &str,
    skills: Option<&zerith_skills::Library>,
    memory: Option<(&dyn MemoryBackend, &Scope)>,
    cancel: &Cancel,
) -> Picks {
    let skills: Vec<(String, String)> = skills
        .and_then(|l| l.catalog().ok())
        .unwrap_or_default()
        .into_iter()
        .take(MAX_OPTIONS)
        .map(|(n, d)| (n, clip(&d)))
        .collect();
    let facts: Vec<(String, String)> = memory
        .and_then(|(m, s)| m.list(s, crate::MEMORY_SCAN).ok())
        .unwrap_or_default()
        .iter()
        .filter(|f| selectable(f))
        .take(MAX_OPTIONS)
        .map(|f| {
            (
                f.id.to_string(),
                clip(&zerith_security::redact_exact(&f.text)),
            )
        })
        .collect();
    let (skills, facts) = std::thread::scope(|s| {
        let a = s.spawn(|| decision.rank(SKILL_QUESTION, state, &skills, cancel));
        let b = decision.rank(FACT_QUESTION, state, &facts, cancel);
        (a.join().unwrap_or(None), b)
    });
    Picks {
        skills: best(skills, SKILLS),
        facts: best(facts, FACTS)
            .iter()
            .filter_map(|id| id.parse().ok())
            .collect(),
    }
}

/// `picked` first, then what the search found, without repeats.
pub(crate) fn merge(picked: &[String], found: Vec<String>, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in picked.iter().cloned().chain(found) {
        if out.len() < max && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_search_fills_what_the_choice_left_and_nothing_repeats() {
        let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            merge(&v(&["b", "x"]), v(&["a", "b", "c", "d"]), 4),
            ["b", "x", "a", "c"]
        );
        assert_eq!(merge(&[], v(&["a"]), 5), ["a"]);
        let ranked = Some(vec![("a".into(), 0.9), ("b".into(), 0.001)]);
        assert_eq!(best(ranked, 5), ["a"]);
        assert!(best(None, 5).is_empty());
    }

    #[test]
    fn a_bare_follow_up_carries_the_conversation() {
        let s = state("OLT", &["veja a pon 3".into()], "continue");
        assert!(s.contains("veja a pon 3") && s.ends_with("continue"));
    }
}
