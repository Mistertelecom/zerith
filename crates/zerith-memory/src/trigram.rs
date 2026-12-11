//! In-memory `pg_trgm`-compatible trigram similarity and fuzzy query scoring.
//!
//! Used in three places without external dependencies:
//! 1. Fuzzy retrieval arm in [`crate::sqlite::SqliteMemory::recall`] (handles typos,
//!    accents, partial hostnames and technical IDs like `mikrotk` -> `MikroTik`).
//! 2. Entity name deduplication in [`crate::graph`].
//! 3. Near-duplicate detection in [`crate::curate`] and `zerith-runtime::learn`.

use std::collections::HashSet;

pub fn fold_latin(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        'ñ' => 'n',
        other => other,
    }
}

/// Splits `text` into maximal alphanumeric runs (excluding `_`, matching
/// PostgreSQL `pg_trgm`'s `[^\W_]+` word definition), lowercased and accent-folded.
pub fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() && ch != '_' {
            for lc in ch.to_lowercase() {
                cur.push(fold_latin(lc));
            }
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `pg_trgm` trigrams for a single normalized word: `"  {word} "` sliced into
/// overlapping 3-character windows.
pub fn word_trigrams(word: &str) -> HashSet<String> {
    if word.is_empty() {
        return HashSet::new();
    }
    let padded = format!("  {word} ");
    let chars: Vec<char> = padded.chars().collect();
    chars.windows(3).map(|w| w.iter().collect()).collect()
}

/// Builds the full trigram set of `text` (`pg_trgm` compatible).
pub fn trigram_set(text: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for w in words(text) {
        set.extend(word_trigrams(&w));
    }
    set
}

/// Jaccard index of two precomputed trigram sets. Returns `0.0` when both are empty.
pub fn trigram_set_similarity(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

/// Symmetric `pg_trgm` similarity between `a` and `b` in `[0.0, 1.0]`.
pub fn trigram_similarity(a: &str, b: &str) -> f64 {
    trigram_set_similarity(&trigram_set(a), &trigram_set(b))
}

/// Asymmetric query-to-document fuzzy score in `[0.0, 1.0]`.
///
/// Full-document Jaccard penalizes short queries against long facts (a 1-word
/// query against a 15-word fact can score `< 0.1` even on an exact match).
/// This scores each non-trivial query word (`>= 3` chars) by its best trigram
/// match against any word in `doc`, averaging across the query words.
pub fn trigram_query_score(query: &str, doc: &str) -> f64 {
    let q_words: Vec<String> = words(query)
        .into_iter()
        .filter(|w| w.chars().count() >= 3)
        .collect();
    if q_words.is_empty() {
        return trigram_similarity(query, doc);
    }
    let d_sets: Vec<HashSet<String>> = words(doc)
        .into_iter()
        .filter(|w| w.chars().count() >= 2)
        .map(|w| word_trigrams(&w))
        .collect();
    if d_sets.is_empty() {
        return 0.0;
    }
    let mut total = 0.0;
    let mut matched = 0usize;
    for qw in &q_words {
        let qs = word_trigrams(qw);
        let best = d_sets
            .iter()
            .map(|ds| trigram_set_similarity(&qs, ds))
            .fold(0.0_f64, f64::max);
        if best >= 0.35 {
            matched += 1;
        }
        total += best;
    }
    if matched == 0 {
        return 0.0;
    }
    // Weight average similarity by the fraction of query words that actually matched.
    let avg = total / q_words.len() as f64;
    let coverage = matched as f64 / q_words.len() as f64;
    avg * (0.5 + 0.5 * coverage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_and_accent_folded_similarity() {
        assert!((trigram_similarity("MikroTik RB3011", "mikrotik rb3011") - 1.0).abs() < 1e-9);
        assert!((trigram_similarity("roteador padrão", "roteador padrao") - 1.0).abs() < 1e-9);
        assert_eq!(trigram_similarity("", ""), 0.0);
        assert_eq!(trigram_similarity("...", "abc"), 0.0);
    }

    #[test]
    fn handles_typos_in_short_and_long_facts() {
        assert!(trigram_similarity("mikrotk", "MikroTik") > 0.4);
        let s = trigram_query_score("mikrotk", "Cliente Alpha usa MikroTik RB3011 em 10.77.1.2");
        assert!(s > 0.35, "expected fuzzy query hit, got {s}");
        let unrelated = trigram_query_score("mikrotk", "O gato se chama Rex");
        assert!(unrelated < 0.15, "unexpected match: {unrelated}");
    }
}
