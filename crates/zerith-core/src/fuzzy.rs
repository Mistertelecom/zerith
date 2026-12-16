//! Helix-style Smith-Waterman fuzzy search helpers backed by `nucleo-matcher`.
//!
//! Shared across `zerith-desktop` (`@` file mention ranking), `zerith-tools`
//! (`glob` fuzzy ordering and inventory device typo suggestions), and future CLI
//! pickers.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

fn make_config(prefer_paths: bool) -> Config {
    if prefer_paths {
        Config::DEFAULT.match_paths()
    } else {
        Config::DEFAULT
    }
}

/// Scores a single `candidate` against `query` (`None` if no match).
/// Empty/whitespace queries return `Some(0)`.
pub fn fuzzy_score(query: &str, candidate: &str, prefer_paths: bool) -> Option<u32> {
    let q = query.trim();
    if q.is_empty() {
        return Some(0);
    }
    let pattern = Pattern::parse(q, CaseMatching::Smart, Normalization::Smart);
    let mut matcher = Matcher::new(make_config(prefer_paths));
    let mut buf = Vec::new();
    pattern.score(Utf32Str::new(candidate, &mut buf), &mut matcher)
}

/// Ranks `items` against `query` using the string projected by `key`, returning
/// `(item_ref, score)` pairs sorted by descending score (then shorter key, then
/// lexicographically) capped at `limit`.
pub fn fuzzy_rank<'a, T, F>(
    query: &str,
    items: &'a [T],
    mut key: F,
    limit: usize,
) -> Vec<(&'a T, u32)>
where
    F: FnMut(&'a T) -> &'a str,
{
    if limit == 0 || items.is_empty() {
        return Vec::new();
    }
    let q = query.trim();
    if q.is_empty() {
        return items.iter().take(limit).map(|it| (it, 0)).collect();
    }

    let pattern = Pattern::parse(q, CaseMatching::Smart, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buf = Vec::new();

    let mut scored: Vec<(&'a T, &str, u32)> = Vec::new();
    for item in items {
        let k = key(item);
        buf.clear();
        if let Some(score) = pattern.score(Utf32Str::new(k, &mut buf), &mut matcher) {
            scored.push((item, k, score));
        }
    }
    scored.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| a.1.len().cmp(&b.1.len()))
            .then_with(|| a.1.cmp(b.1))
    });
    scored.truncate(limit);
    scored.into_iter().map(|(it, _, s)| (it, s)).collect()
}

/// Ranks file paths using `nucleo-matcher`'s path-aware boundary bonuses.
pub fn fuzzy_rank_paths(query: &str, paths: &[String], limit: usize) -> Vec<String> {
    if limit == 0 || paths.is_empty() {
        return Vec::new();
    }
    let q = query.trim();
    if q.is_empty() {
        return paths.iter().take(limit).cloned().collect();
    }

    let pattern = Pattern::parse(q, CaseMatching::Smart, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    let mut buf = Vec::new();

    let mut scored: Vec<(&str, u32)> = Vec::new();
    for p in paths {
        buf.clear();
        if let Some(score) = pattern.score(Utf32Str::new(p.as_str(), &mut buf), &mut matcher) {
            scored.push((p.as_str(), score));
        }
    }
    scored.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.len().cmp(&b.0.len()))
            .then_with(|| a.0.cmp(b.0))
    });
    scored.truncate(limit);
    scored.into_iter().map(|(s, _)| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_abbreviated_workspace_paths_with_boundary_priority() {
        let paths = vec![
            "crates/zerith-cli/src/main.rs".to_string(),
            "crates/zerith-tools/src/network/ssh_native.rs".to_string(),
            "crates/zerith-tools/src/network/state.rs".to_string(),
            "crates/zerith-core/src/settings.rs".to_string(),
        ];
        let ranked = fuzzy_rank_paths("sshn", &paths, 5);
        assert_eq!(
            ranked.first().map(String::as_str),
            Some("crates/zerith-tools/src/network/ssh_native.rs")
        );
    }

    #[test]
    fn folds_case_and_unicode_accents_and_suggests_devices() {
        assert!(fuzzy_score("conexao", "Conexão-Borda-SP", false).is_some());
        assert!(fuzzy_score("acao", "Ação-Roteador", false).is_some());

        let devices = vec![
            "Core/borda-amauri".to_string(),
            "AlphanNet/sw-playnet-10g".to_string(),
            "AlphanNet/concentrador-pppoe".to_string(),
        ];
        let ranked = fuzzy_rank("playnt10", &devices, |s| s.as_str(), 3);
        assert_eq!(
            ranked.first().map(|(s, _)| s.as_str()),
            Some("AlphanNet/sw-playnet-10g")
        );
    }
}
