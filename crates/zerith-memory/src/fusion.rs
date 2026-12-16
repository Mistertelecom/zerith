//! Multi-arm retrieval fusion (Reciprocal Rank Fusion + rank-space boosting +
//! round-robin interleave fusion), adapted from Hindsight's search fusion.
//!
//! `zerith-memory` follows the convention that **lower `RecallHit::score` is a
//! better match** (matching SQLite FTS5 `bm25()`). All fused scores returned here
//! are negated so sorting ascending puts the strongest hits first.

use std::collections::{HashMap, HashSet};

use crate::backend::{Fact, RecallHit};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Arm {
    Bm25,
    Trigram,
    Semantic,
    Graph,
    Temporal,
}

#[derive(Debug, Clone, Copy)]
pub struct BoostConfig {
    /// Rank divisor for facts living in a `project:` or `workspace:` scope.
    pub project_rank_divisor: f64,
    /// Rank divisor for the temporal arm when the query carries a date window.
    pub temporal_rank_divisor: f64,
    /// Rank divisor for 1-hop graph neighbors.
    pub graph_rank_divisor: f64,
    /// Rank divisor for the offline semantic vector arm.
    pub semantic_rank_divisor: f64,
}

impl Default for BoostConfig {
    fn default() -> Self {
        Self {
            project_rank_divisor: 1.5,
            temporal_rank_divisor: 2.0,
            graph_rank_divisor: 1.25,
            semantic_rank_divisor: 1.35,
        }
    }
}

/// Fuses ranked lists from multiple retrieval arms using Reciprocal Rank Fusion
/// (`1 / (k + effective_rank)`), where boosting divides the arm's rank rather
/// than multiplying its score so one arm can never crush the top-1 of another.
///
/// `now_ms` is used as a gentle recency tie-breaker (`<= 5%` of a rank-1 score)
/// so fresher facts win ties without overriding stronger relevance.
pub fn rrf_fuse(
    arms: &[(Arm, Vec<Fact>)],
    k: f64,
    boosts: &BoostConfig,
    now_ms: i64,
) -> Vec<RecallHit> {
    struct Entry {
        fact: Fact,
        score: f64,
        from_hybrid_arm: bool,
    }

    let mut by_id: HashMap<i64, Entry> = HashMap::new();

    for (arm, facts) in arms {
        let arm_divisor = match arm {
            Arm::Bm25 | Arm::Trigram => 1.0,
            Arm::Semantic => boosts.semantic_rank_divisor.max(1.0),
            Arm::Temporal => boosts.temporal_rank_divisor.max(1.0),
            Arm::Graph => boosts.graph_rank_divisor.max(1.0),
        };
        let is_hybrid = !matches!(arm, Arm::Bm25);

        for (idx, fact) in facts.iter().enumerate() {
            let rank = (idx + 1) as f64;
            let scope_div =
                if fact.scope.starts_with("project:") || fact.scope.starts_with("workspace:") {
                    boosts.project_rank_divisor.max(1.0)
                } else {
                    1.0
                };
            let eff_rank = rank / (arm_divisor * scope_div);
            // Scale by 100.0 so fused scores live in a human-readable ~[-6.0, -0.5]
            // range comparable to FTS5 bm25 without triggering strong=-4.0 on 1-arm hits.
            let contrib = 100.0 / (k + eff_rank);

            let entry = by_id.entry(fact.id).or_insert_with(|| Entry {
                fact: fact.clone(),
                score: 0.0,
                from_hybrid_arm: false,
            });
            entry.score += contrib;
            entry.from_hybrid_arm |= is_hybrid;
        }
    }

    let mut out: Vec<RecallHit> = by_id
        .into_values()
        .map(|e| {
            let age_days = (now_ms - e.fact.updated_at).max(0) as f64 / 86_400_000.0;
            let recency = 0.08 / (1.0 + age_days / 30.0);
            let proof_bonus = ((e.fact.proof_count.max(1) - 1) as f64).min(5.0) * 0.02;
            RecallHit {
                fact: e.fact,
                score: -(e.score + recency + proof_bonus),
                hybrid_match: e.from_hybrid_arm,
            }
        })
        .collect();

    out.sort_by(|a, b| a.score.total_cmp(&b.score));
    out
}

/// Blends cross-encoder reranker order (65%) with the existing RRF order (35%)
/// on the reranked prefix while keeping Zerith's negative-is-better score
/// convention and leaving any un-reranked tail items ordered afterwards.
pub fn apply_rerank(mut hits: Vec<RecallHit>, rerank_scores: &[(usize, f32)]) -> Vec<RecallHit> {
    if hits.len() <= 1 || rerank_scores.is_empty() {
        return hits;
    }

    let mut ranked: Vec<(usize, f32)> = rerank_scores
        .iter()
        .copied()
        .filter(|&(idx, score)| idx < hits.len() && score.is_finite())
        .collect();
    if ranked.is_empty() {
        return hits;
    }

    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut rerank_pos: HashMap<usize, f64> = HashMap::new();
    for (pos, &(idx, _)) in ranked.iter().enumerate() {
        rerank_pos.entry(idx).or_insert((pos + 1) as f64);
    }

    let mut min_blended_neg = 0.0f64;
    for (idx, hit) in hits.iter_mut().enumerate() {
        if let Some(&r_rank) = rerank_pos.get(&idx) {
            let rrf_rank = (idx + 1) as f64;
            let blended = 0.65 * (100.0 / (60.0 + r_rank)) + 0.35 * (100.0 / (60.0 + rrf_rank));
            hit.score = -blended;
            if hit.score < min_blended_neg {
                min_blended_neg = hit.score;
            }
        }
    }

    // Push un-reranked tail below any reranked item while preserving tail order.
    let mut tail_offset = 0.001f64;
    for (idx, hit) in hits.iter_mut().enumerate() {
        if !rerank_pos.contains_key(&idx) {
            hit.score = 0.0f64.max(min_blended_neg.abs()) + tail_offset;
            tail_offset += 0.001;
        }
    }

    hits.sort_by(|a, b| a.score.total_cmp(&b.score));
    hits
}

/// Round-robin interleave fusion across retrieval arms: `#1` of each arm, then
/// `#2` of each arm, deduplicating by `fact.id`. Guarantees every arm's top
/// candidate gets a slot (ideal for dedup/consolidation lookup).
pub fn interleave_fuse(arms: &[Vec<Fact>], limit: usize) -> Vec<Fact> {
    let max_len = arms.iter().map(Vec::len).max().unwrap_or(0);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    'outer: for r in 0..max_len {
        for arm in arms {
            if let Some(f) = arm.get(r) {
                if seen.insert(f.id) {
                    out.push(f.clone());
                    if out.len() >= limit {
                        break 'outer;
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{Confidence, FactKind};

    fn fact(id: i64, scope: &str, text: &str) -> Fact {
        Fact {
            id,
            scope: scope.into(),
            kind: FactKind::Fact,
            text: text.into(),
            source: None,
            session_id: None,
            confidence: Confidence::Confirmed,
            created_at: 1000,
            updated_at: 1000,
            superseded_by: None,
            proof_count: 1,
            occurred_at: None,
        }
    }

    #[test]
    fn rrf_rank_space_boost_preserves_other_arms_top_hits() {
        let a = fact(1, "user:local", "top bm25");
        let b = fact(2, "user:local", "top trigram");
        let c = fact(3, "user:local", "deep temporal");
        let d = fact(4, "user:local", "top temporal");
        let temporal = vec![d.clone(), fact(5, "user:local", "t2"), c.clone()];
        let hits = rrf_fuse(
            &[
                (Arm::Bm25, vec![a.clone()]),
                (Arm::Trigram, vec![b]),
                (Arm::Temporal, temporal),
            ],
            60.0,
            &BoostConfig::default(),
            1000,
        );
        // Temporal #1 beats single-arm BM25 #1 because temporal divisor=2.0,
        // while BM25 #1 still beats deep temporal #3 (rank 1 vs rank 3/2 = 1.5).
        let pos = |id: i64| hits.iter().position(|h| h.fact.id == id).unwrap();
        assert!(pos(4) < pos(1));
        assert!(pos(1) < pos(3));
    }

    #[test]
    fn interleave_guarantees_every_arm_top_slot() {
        let f1 = fact(1, "u", "bm25 #1");
        let f2 = fact(2, "u", "bm25 #2");
        let f3 = fact(3, "u", "trigram #1");
        let f4 = fact(4, "u", "graph #1");
        let merged = interleave_fuse(&[vec![f1, f2], vec![f3], vec![f4]], 3);
        let ids: Vec<i64> = merged.iter().map(|f| f.id).collect();
        assert_eq!(ids, vec![1, 3, 4]);
    }

    #[test]
    fn apply_rerank_lifts_cross_encoder_winner_and_preserves_negative_scores() {
        let initial = vec![
            RecallHit {
                fact: fact(10, "u", "first"),
                score: -2.0,
                hybrid_match: false,
            },
            RecallHit {
                fact: fact(20, "u", "second"),
                score: -1.8,
                hybrid_match: true,
            },
            RecallHit {
                fact: fact(30, "u", "tail"),
                score: -0.5,
                hybrid_match: false,
            },
        ];
        // Cross-encoder strongly prefers index 1 ("second") over index 0 ("first").
        let out = apply_rerank(initial, &[(1, 0.95), (0, -0.20)]);
        assert_eq!(out[0].fact.id, 20);
        assert_eq!(out[1].fact.id, 10);
        assert_eq!(out[2].fact.id, 30);
        assert!(out[0].score < out[1].score);
        assert!(out[1].score < out[2].score);
        assert!(out[0].score < 0.0);
    }
}
