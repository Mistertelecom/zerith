//! Lightweight 1-hop entity & link graph inside SQLite.
//!
//! Adapted from Hindsight's entity resolution and link-expansion ideas, without
//! requiring LLM calls on write:
//! - Extracts deterministic entities (IPv4/CIDR, ASNs, hostnames/models/files,
//!   capitalized multi-word proper nouns and client/vendor names) capped at 512
//!   chars to drop extraction artifacts.
//! - Resolves entity names per scope with case-insensitive exact match plus
//!   `pg_trgm`-style fuzzy matching (`>= 0.85`).
//! - Expands 1-hop neighbors in `SqliteMemory::recall` so asking about a client
//!   or project surfaces related devices, VLANs, and decisions even when query
//!   words do not overlap.

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension};

use crate::backend::{Fact, Result, Scope};
use crate::trigram::{fold_latin, trigram_similarity};

const MAX_ENTITY_NAME_CHARS: usize = 512;
const ENTITY_FUZZY_THRESHOLD: f64 = 0.85;
const MAX_SIBLING_LINKS: usize = 10;

/// Function words that must neither stand alone nor open a multi-word entity phrase.
const SKIP_PHRASE_START: &[&str] = &[
    "o", "a", "os", "as", "um", "uma", "de", "da", "do", "em", "no", "na", "para", "por", "com",
    "sem", "que", "se", "nao", "não", "sim", "mas", "ou", "e", "eu", "ele", "ela", "nos", "nós",
    "the", "an", "and", "or", "for", "with", "in", "on", "at", "by", "to", "of", "is", "are",
    "was", "were", "user", "usuario", "usuário", "regra", "rule", "nota", "note", "fact", "fato",
    "quando", "when", "onde", "where", "sempre", "always", "nunca", "never",
];

/// Generic domain nouns that can open a multi-word name ("Cliente Alpha",
/// "Projeto Orion"), but should not be indexed as standalone 1-word entities.
const SKIP_STANDALONE: &[&str] = &[
    "cliente", "client", "servidor", "server", "projeto", "project", "roteador", "router",
    "switch", "sistema", "system",
];

fn normalize_name(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn norm_key(name: &str) -> String {
    name.to_lowercase().chars().map(fold_latin).collect()
}

fn is_ipv4_or_cidr(tok: &str) -> bool {
    let (ip, cidr) = match tok.split_once('/') {
        Some((a, b)) => (a, Some(b)),
        None => (tok, None),
    };
    if let Some(mask) = cidr {
        let Ok(m) = mask.parse::<u8>() else {
            return false;
        };
        if m > 32 {
            return false;
        }
    }
    let parts: Vec<&str> = ip.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| p.parse::<u8>().is_ok())
}

fn is_asn(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    low.strip_prefix("asn")
        .or_else(|| low.strip_prefix("as"))
        .is_some_and(|num| {
            !num.is_empty() && num.len() <= 10 && num.bytes().all(|b| b.is_ascii_digit())
        })
}

fn is_tech_id(tok: &str) -> bool {
    if tok.len() < 3 || tok.len() > 80 {
        return false;
    }
    let has_alpha = tok.chars().any(|c| c.is_ascii_alphabetic());
    let has_digit = tok.chars().any(|c| c.is_ascii_digit());
    let has_sep = tok.contains('-') || tok.contains('_') || tok.contains('.');
    // Require alpha + (digit or separator), and avoid ordinary decimals or URLs.
    has_alpha
        && (has_digit || has_sep)
        && !tok.starts_with("http")
        && !tok.ends_with('.')
        && tok
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

fn strip_punct(tok: &str) -> &str {
    tok.trim_matches(|c: char| {
        matches!(
            c,
            ',' | ';' | ':' | '(' | ')' | '[' | ']' | '"' | '\'' | '!' | '?'
        )
    })
    .trim_end_matches('.')
}

/// Deterministically extracts entity names from `text` without an LLM call.
pub fn extract_entities(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push = |raw: &str| {
        let clean = normalize_name(raw);
        if clean.is_empty() || clean.chars().count() > MAX_ENTITY_NAME_CHARS {
            return;
        }
        // Skip base64/blob artifacts with long runs without spaces.
        if clean.len() > 64 && !clean.contains(' ') && !clean.contains('/') {
            return;
        }
        let key = norm_key(&clean);
        if key.chars().count() < 2
            || SKIP_PHRASE_START.contains(&key.as_str())
            || SKIP_STANDALONE.contains(&key.as_str())
        {
            return;
        }
        if seen.insert(key) {
            out.push(clean);
        }
    };

    let raw_tokens: Vec<&str> = text.split_whitespace().collect();
    let mut i = 0;
    while i < raw_tokens.len() {
        let tok = strip_punct(raw_tokens[i]);
        if is_ipv4_or_cidr(tok) || is_asn(tok) || is_tech_id(tok) {
            push(tok);
            i += 1;
            continue;
        }

        // Handle "ASN 262999" as a two-token entity.
        if tok.eq_ignore_ascii_case("asn") {
            if let Some(next) = raw_tokens.get(i + 1).map(|t| strip_punct(t)) {
                if !next.is_empty() && next.bytes().all(|b| b.is_ascii_digit()) {
                    push(&format!("AS{next}"));
                    i += 2;
                    continue;
                }
            }
        }

        // Multi-word capitalized phrases (e.g. "Cliente Alpha", "Huawei MA5800", "MikroTik").
        let starts_upper = tok.chars().next().is_some_and(char::is_uppercase);
        if starts_upper {
            let mut phrase = Vec::new();
            let mut j = i;
            while j < raw_tokens.len() && phrase.len() < 4 {
                let cand = strip_punct(raw_tokens[j]);
                let cand_low = norm_key(cand);
                let upper = cand.chars().next().is_some_and(char::is_uppercase);
                if upper || (is_tech_id(cand) && !phrase.is_empty()) {
                    // Don't start a phrase with a sentence-leading filler word ("O ", "A ").
                    if phrase.is_empty() && SKIP_PHRASE_START.contains(&cand_low.as_str()) {
                        break;
                    }
                    phrase.push(cand);
                    j += 1;
                    // Stop phrase at sentence punctuation.
                    if raw_tokens[j - 1].ends_with(['.', ',', ';', ':']) {
                        break;
                    }
                } else {
                    break;
                }
            }
            if phrase.len() >= 2 {
                push(&phrase.join(" "));
                // Also index strong individual tokens inside multi-word names (e.g. MA5800).
                for p in &phrase {
                    if is_tech_id(p) || p.chars().filter(|c| c.is_uppercase()).count() >= 2 {
                        push(p);
                    }
                }
                i = j;
                continue;
            } else if !SKIP_PHRASE_START.contains(&norm_key(tok).as_str())
                && !SKIP_STANDALONE.contains(&norm_key(tok).as_str())
                && tok.chars().count() >= 3
            {
                // Single capitalized proper noun / vendor / tool (e.g. "MikroTik", "Rust", "Proxmox").
                push(tok);
            }
        }
        i += 1;
    }

    out
}

fn resolve_or_create_entity(conn: &Connection, scope: &str, name: &str, ts: i64) -> Result<i64> {
    let clean = normalize_name(name);
    let norm = norm_key(&clean);

    if let Some(id) = conn
        .query_row(
            "SELECT id FROM memory_entities WHERE scope = ?1 AND norm_name = ?2",
            params![scope, norm],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok(id);
    }

    // Fuzzy trigram resolution within the same scope (e.g. "MikroTik" vs "Mikrotk").
    if clean.chars().count() >= 4 {
        let mut st = conn.prepare_cached(
            "SELECT id, canonical_name FROM memory_entities WHERE scope = ?1 ORDER BY id DESC LIMIT 200",
        )?;
        let existing: Vec<(i64, String)> = st
            .query_map(params![scope], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut best: Option<(i64, f64)> = None;
        for (id, canon) in existing {
            let sim = trigram_similarity(&clean, &canon);
            if sim >= ENTITY_FUZZY_THRESHOLD && best.is_none_or(|(_, bs)| sim > bs) {
                best = Some((id, sim));
            }
        }
        if let Some((id, _)) = best {
            return Ok(id);
        }
    }

    conn.execute(
        "INSERT OR IGNORE INTO memory_entities(scope, canonical_name, norm_name, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![scope, clean, norm, ts],
    )?;
    let id = conn.query_row(
        "SELECT id FROM memory_entities WHERE scope = ?1 AND norm_name = ?2",
        params![scope, norm],
        |r| r.get(0),
    )?;
    Ok(id)
}

/// Indexes extracted entities for `fact_id` and creates bidirectional `entity`
/// links to recent active facts sharing those entities in the same scope.
pub fn index_fact_entities(
    conn: &Connection,
    fact_id: i64,
    scope: &str,
    text: &str,
    extra_entities: &[String],
    ts: i64,
) -> Result<()> {
    let mut entities = extract_entities(text);
    for e in extra_entities {
        let clean = normalize_name(e);
        if !clean.is_empty()
            && clean.chars().count() <= MAX_ENTITY_NAME_CHARS
            && !entities.iter().any(|x| norm_key(x) == norm_key(&clean))
        {
            entities.push(clean);
        }
    }

    // Clear stale entity bindings on update before re-indexing.
    conn.execute(
        "DELETE FROM memory_fact_entities WHERE fact_id = ?1",
        params![fact_id],
    )?;
    conn.execute(
        "DELETE FROM memory_links WHERE (from_id = ?1 OR to_id = ?1) AND kind = 'entity'",
        params![fact_id],
    )?;

    for name in entities {
        let eid = resolve_or_create_entity(conn, scope, &name, ts)?;
        conn.execute(
            "INSERT OR IGNORE INTO memory_fact_entities(fact_id, entity_id) VALUES (?1, ?2)",
            params![fact_id, eid],
        )?;

        let mut st = conn.prepare_cached(
            "SELECT mfe.fact_id
             FROM memory_fact_entities mfe
             JOIN memory_facts f ON f.id = mfe.fact_id
             WHERE mfe.entity_id = ?1
               AND mfe.fact_id <> ?2
               AND f.deleted = 0
               AND f.superseded_by IS NULL
               AND f.archived_at IS NULL
             ORDER BY f.updated_at DESC
             LIMIT ?3",
        )?;
        let siblings: Vec<i64> = st
            .query_map(params![eid, fact_id, MAX_SIBLING_LINKS as i64], |r| {
                r.get(0)
            })?
            .collect::<rusqlite::Result<_>>()?;
        for sib in siblings {
            conn.execute(
                "INSERT OR IGNORE INTO memory_links(from_id, to_id, kind, weight, created_at)
                 VALUES (?1, ?2, 'entity', 1.0, ?3)",
                params![fact_id, sib, ts],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO memory_links(from_id, to_id, kind, weight, created_at)
                 VALUES (?1, ?2, 'entity', 1.0, ?3)",
                params![sib, fact_id, ts],
            )?;
        }
    }
    Ok(())
}

/// Expands 1-hop neighbors from `seed_ids` across `memory_fact_entities` and
/// `memory_links`, respecting `scope` visibility and excluding seeds/archived rows.
pub fn expand_one_hop(
    conn: &Connection,
    scope: &Scope,
    seed_ids: &[i64],
    limit: usize,
) -> Result<Vec<Fact>> {
    if seed_ids.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let placeholders: String = (0..seed_ids.len())
        .map(|i| format!("?{}", i + 3))
        .collect::<Vec<_>>()
        .join(", ");

    let sql = format!(
        "WITH neighbors AS (
            SELECT mfe2.fact_id AS id, COUNT(*) AS hits
            FROM memory_fact_entities mfe1
            JOIN memory_fact_entities mfe2 ON mfe2.entity_id = mfe1.entity_id
            WHERE mfe1.fact_id IN ({placeholders})
              AND mfe2.fact_id NOT IN ({placeholders})
            GROUP BY mfe2.fact_id
            UNION ALL
            SELECT l.to_id AS id, l.weight AS hits
            FROM memory_links l
            WHERE l.from_id IN ({placeholders})
              AND l.to_id NOT IN ({placeholders})
        ),
        ranked AS (
            SELECT id, SUM(hits) AS total_weight
            FROM neighbors
            GROUP BY id
        )
        SELECT f.id, f.scope, f.kind, f.text, f.source, f.session_id, f.confidence,
               f.created_at, f.updated_at, f.superseded_by, f.proof_count, f.occurred_at
        FROM ranked r
        JOIN memory_facts f ON f.id = r.id
        WHERE (?1 = '*' OR instr('|' || ?1 || '|', '|' || f.scope || '|') > 0)
          AND f.deleted = 0
          AND f.superseded_by IS NULL
          AND f.archived_at IS NULL
        ORDER BY r.total_weight DESC, f.updated_at DESC
        LIMIT ?2"
    );

    let limit_i64 = limit as i64;
    let scope_str = scope.as_str();
    let mut params_vec: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(2 + seed_ids.len());
    params_vec.push(&scope_str);
    params_vec.push(&limit_i64);
    for id in seed_ids {
        params_vec.push(id);
    }

    let mut st = conn.prepare(&sql)?;
    let rows = st.query_map(
        params_vec.as_slice(),
        crate::sqlite::SqliteMemory::row_to_fact,
    )?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_network_and_proper_noun_entities() {
        let ents = extract_entities(
            "Cliente Alpha usa OLT Huawei MA5800 em 10.77.1.2/30 com ASN 262999 e parks_ont.py",
        );
        assert!(ents.iter().any(|e| e == "Cliente Alpha"), "{ents:?}");
        assert!(ents.iter().any(|e| e == "MA5800"), "{ents:?}");
        assert!(ents.iter().any(|e| e == "10.77.1.2/30"), "{ents:?}");
        assert!(ents.iter().any(|e| e == "AS262999"), "{ents:?}");
        assert!(ents.iter().any(|e| e == "parks_ont.py"), "{ents:?}");
    }
}
