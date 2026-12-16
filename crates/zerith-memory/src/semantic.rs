//! Offline semantic vector search (`sqlite-vec`) and optional local ONNX
//! embeddings + cross-encoder reranking (`fastembed`).
//!
//! Designed with strict CI / offline safety:
//! - Opening a database attaches `FastEmbedEngine::new_cache_only`, which NEVER
//!   downloads models from Hugging Face automatically during `open()`,
//!   `remember()`, or `recall()`.
//! - Users opt into local model download once via `zerith memory semantic-init`
//!   (or `FastEmbedEngine::download_and_init`).
//! - All `sqlite-vec` vector indexing, cosine KNN queries, and incremental
//!   backfill work deterministically through the [`TextEmbedder`] and
//!   [`CandidateReranker`] traits.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension};
use zerith_sessions::migrations::now_ms;

use crate::backend::{Fact, MemoryError, Result, Scope};
use crate::sqlite::SqliteMemory;

pub const EMBEDDING_DIM: usize = 384;
pub const DEFAULT_MODEL_ID: &str = "intfloat/multilingual-e5-small";
pub const DEFAULT_RERANKER_ID: &str = "jinaai/jina-reranker-v2-base-multilingual";
pub const DEFAULT_MIN_SIMILARITY: f64 = 0.35;

pub trait TextEmbedder: Send + Sync {
    fn model_id(&self) -> &str;
    fn dim(&self) -> usize {
        EMBEDDING_DIM
    }
    /// True only when embeddings can be generated locally without triggering
    /// unexpected network downloads.
    fn is_ready(&self) -> bool;
    fn embed_passages(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    fn embed_query(&self, query: &str) -> Result<Vec<f32>>;
}

pub trait CandidateReranker: Send + Sync {
    fn model_id(&self) -> &str;
    fn is_ready(&self) -> bool;
    fn rerank(&self, query: &str, documents: &[String]) -> Result<Vec<(usize, f32)>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticStats {
    pub total_active_facts: usize,
    pub indexed_facts: usize,
    pub model: Option<String>,
    pub vec_version: Option<String>,
}

/// Serializes an `f32` embedding vector as raw little-endian bytes for `sqlite-vec`.
pub fn vec_to_le_bytes(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(std::mem::size_of_val(v));
    for &f in v {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

/// Deterministic 64-bit FNV-1a hex digest for detecting text edits that require re-embedding.
pub fn text_hash(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in text.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Inserts or replaces a fact's embedding in `vec_facts` and updates `memory_vec_meta`.
pub fn upsert_fact_embedding(
    conn: &Connection,
    fact_id: i64,
    model: &str,
    text: &str,
    vec: &[f32],
    ts: i64,
) -> Result<()> {
    if vec.len() != EMBEDDING_DIM {
        return Err(MemoryError::Semantic(format!(
            "embedding tem {} dimensões; esperado {EMBEDDING_DIM}",
            vec.len()
        )));
    }
    let blob = vec_to_le_bytes(vec);
    let hash = text_hash(text);
    conn.execute("DELETE FROM vec_facts WHERE fact_id = ?1", params![fact_id])?;
    conn.execute(
        "INSERT INTO vec_facts(fact_id, embedding) VALUES (?1, ?2)",
        params![fact_id, blob],
    )?;
    conn.execute(
        "INSERT INTO memory_vec_meta(fact_id, model, text_hash, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(fact_id) DO UPDATE SET
             model = excluded.model,
             text_hash = excluded.text_hash,
             updated_at = excluded.updated_at",
        params![fact_id, model, hash, ts],
    )?;
    Ok(())
}

/// Removes a fact's vector and metadata (e.g. on `forget` or before backfill after offline edit).
pub fn delete_fact_embedding(conn: &Connection, fact_id: i64) -> Result<()> {
    conn.execute("DELETE FROM vec_facts WHERE fact_id = ?1", params![fact_id])?;
    conn.execute(
        "DELETE FROM memory_vec_meta WHERE fact_id = ?1",
        params![fact_id],
    )?;
    Ok(())
}

/// Clears only `memory_vec_meta` so incremental backfill re-embeds the updated text cleanly.
pub fn invalidate_fact_meta(conn: &Connection, fact_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM memory_vec_meta WHERE fact_id = ?1",
        params![fact_id],
    )?;
    Ok(())
}

/// Runs a cosine KNN search via `sqlite-vec` joined with active facts in `scope`.
pub fn search_semantic(
    conn: &Connection,
    scope: &Scope,
    query_vec: &[f32],
    limit: usize,
    min_similarity: f64,
) -> Result<Vec<Fact>> {
    if limit == 0 || query_vec.len() != EMBEDDING_DIM {
        return Ok(Vec::new());
    }
    let blob = vec_to_le_bytes(query_vec);
    let k = (limit.saturating_mul(4)).clamp(32, 200) as i64;
    // sqlite-vec cosine distance = 1.0 - cosine_similarity (in [0.0, 2.0]).
    let max_dist = (1.0 - min_similarity).clamp(0.0, 2.0);

    let sql = "SELECT f.id, f.scope, f.kind, f.text, f.source, f.session_id, f.confidence,
                      f.created_at, f.updated_at, f.superseded_by, f.proof_count, f.occurred_at
               FROM (
                   SELECT fact_id, distance
                   FROM vec_facts
                   WHERE embedding MATCH ?1 AND k = ?2
               ) v
               JOIN memory_facts f ON f.id = v.fact_id
               WHERE (?3 = '*' OR instr('|' || ?3 || '|', '|' || f.scope || '|') > 0)
                 AND f.deleted = 0 AND f.superseded_by IS NULL AND f.archived_at IS NULL
                 AND v.distance <= ?4
               ORDER BY v.distance ASC
               LIMIT ?5";
    let mut st = conn.prepare(sql)?;
    let rows = st.query_map(
        params![blob, k, scope.as_str(), max_dist, limit as i64],
        SqliteMemory::row_to_fact,
    )?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Embeds up to `batch_size` active facts lacking an up-to-date vector for `embedder.model_id()`.
pub fn backfill_embeddings(
    conn: &Connection,
    embedder: &dyn TextEmbedder,
    batch_size: usize,
) -> Result<usize> {
    if !embedder.is_ready() || batch_size == 0 {
        return Ok(0);
    }
    let model = embedder.model_id();
    let rows: Vec<(i64, String)> = {
        let mut st = conn.prepare(
            "SELECT f.id, f.text
             FROM memory_facts f
             LEFT JOIN memory_vec_meta m ON m.fact_id = f.id
             WHERE f.deleted = 0 AND f.superseded_by IS NULL AND f.archived_at IS NULL
               AND (m.fact_id IS NULL OR m.model != ?1)
             ORDER BY f.updated_at DESC
             LIMIT ?2",
        )?;
        let it = st.query_map(params![model, batch_size as i64], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        it.collect::<rusqlite::Result<Vec<_>>>()?
    };

    if rows.is_empty() {
        return Ok(0);
    }

    let texts: Vec<String> = rows.iter().map(|(_, t)| t.clone()).collect();
    let vecs = embedder.embed_passages(&texts)?;
    if vecs.len() != rows.len() {
        return Err(MemoryError::Semantic(format!(
            "embed_passages retornou {} vetores para {} fatos",
            vecs.len(),
            rows.len()
        )));
    }

    let ts = now_ms();
    let mut done = 0usize;
    for ((fact_id, text), vec) in rows.into_iter().zip(vecs) {
        upsert_fact_embedding(conn, fact_id, model, &text, &vec, ts)?;
        done += 1;
    }
    Ok(done)
}

/// Summarizes vector coverage for active facts in this SQLite database.
pub fn semantic_stats(conn: &Connection) -> Result<SemanticStats> {
    let total_active_facts: i64 = conn.query_row(
        "SELECT COUNT(*) FROM memory_facts
         WHERE deleted = 0 AND superseded_by IS NULL AND archived_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    let indexed_facts: i64 = conn.query_row(
        "SELECT COUNT(*)
         FROM memory_facts f
         JOIN memory_vec_meta m ON m.fact_id = f.id
         WHERE f.deleted = 0 AND f.superseded_by IS NULL AND f.archived_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    let model: Option<String> = conn
        .query_row(
            "SELECT model FROM memory_vec_meta ORDER BY updated_at DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let vec_version: Option<String> = conn
        .query_row("SELECT vec_version()", [], |r| r.get(0))
        .optional()?;

    Ok(SemanticStats {
        total_active_facts: total_active_facts.max(0) as usize,
        indexed_facts: indexed_facts.max(0) as usize,
        model,
        vec_version,
    })
}

pub struct LocalCacheStatus {
    pub enabled: bool,
    pub cache_dir: PathBuf,
    pub embedder_cached: bool,
    pub reranker_cached: bool,
}

pub fn inspect_local_cache(root_dir: &Path) -> LocalCacheStatus {
    #[cfg(feature = "semantic-fastembed")]
    {
        let cache_dir = local::FastEmbedEngine::default_cache_dir(root_dir);
        let eng = local::FastEmbedEngine::new_cache_only(cache_dir.clone());
        LocalCacheStatus {
            enabled: true,
            cache_dir,
            embedder_cached: eng.is_embedder_cached(),
            reranker_cached: eng.is_reranker_cached(),
        }
    }
    #[cfg(not(feature = "semantic-fastembed"))]
    {
        LocalCacheStatus {
            enabled: false,
            cache_dir: root_dir.join("models").join("fastembed"),
            embedder_cached: false,
            reranker_cached: false,
        }
    }
}

pub fn init_local_models_and_backfill(
    root_dir: &Path,
    db_path: &Path,
) -> Result<(PathBuf, usize, SemanticStats)> {
    #[cfg(not(feature = "semantic-fastembed"))]
    {
        let _ = (root_dir, db_path);
        Err(MemoryError::Semantic(
            "compilado sem feature `semantic-fastembed`".into(),
        ))
    }
    #[cfg(feature = "semantic-fastembed")]
    {
        let cache_dir = local::FastEmbedEngine::default_cache_dir(root_dir);
        let eng = local::FastEmbedEngine::new_cache_only(cache_dir.clone());
        eng.download_and_init()?;
        let mem = SqliteMemory::open(db_path)?.with_semantic(
            Some(Arc::clone(&eng) as Arc<dyn TextEmbedder>),
            Some(eng as Arc<dyn CandidateReranker>),
        );
        let mut total_indexed = 0usize;
        loop {
            let n = mem.backfill_semantic(64)?;
            if n == 0 {
                break;
            }
            total_indexed += n;
        }
        let stats = mem.semantic_stats()?;
        Ok((cache_dir, total_indexed, stats))
    }
}

#[cfg(feature = "semantic-fastembed")]
pub mod local {
    use super::*;
    use fastembed::{
        EmbeddingModel, RerankInitOptions, RerankerModel, TextEmbedding, TextInitOptions,
        TextRerank,
    };

    /// Local offline ONNX engine backed by `fastembed` (`MultilingualE5Small` +
    /// `JINARerankerV2BaseMultilingual`).
    pub struct FastEmbedEngine {
        cache_dir: PathBuf,
        allow_download: AtomicBool,
        embed_model: Mutex<Option<TextEmbedding>>,
        rerank_model: Mutex<Option<TextRerank>>,
    }

    impl FastEmbedEngine {
        pub fn default_cache_dir(db_dir: &Path) -> PathBuf {
            if let Ok(over) = std::env::var("ZERITH_FASTEMBED_CACHE_DIR") {
                let t = over.trim();
                if !t.is_empty() {
                    return PathBuf::from(t);
                }
            }
            db_dir.join("models").join("fastembed")
        }

        /// Creates a cache-only engine that stays inactive until local ONNX weights exist
        /// on disk (never triggers automatic downloads on open/recall).
        pub fn new_cache_only(cache_dir: impl Into<PathBuf>) -> Arc<Self> {
            Arc::new(Self {
                cache_dir: cache_dir.into(),
                allow_download: AtomicBool::new(false),
                embed_model: Mutex::new(None),
                rerank_model: Mutex::new(None),
            })
        }

        pub fn cache_dir(&self) -> &Path {
            &self.cache_dir
        }

        pub fn is_embedder_cached(&self) -> bool {
            is_hf_model_cached(&self.cache_dir, DEFAULT_MODEL_ID)
        }

        pub fn is_reranker_cached(&self) -> bool {
            is_hf_model_cached(&self.cache_dir, DEFAULT_RERANKER_ID)
        }

        /// Explicitly downloads (if absent) and initializes both embedding and reranking
        /// ONNX models into `cache_dir` so all future sessions run 100% offline.
        pub fn download_and_init(&self) -> Result<()> {
            std::fs::create_dir_all(&self.cache_dir)?;
            self.allow_download.store(true, Ordering::SeqCst);
            self.with_embedder(|_| Ok(()))?;
            self.with_reranker(|_| Ok(()))?;
            Ok(())
        }

        fn with_embedder<T>(&self, f: impl FnOnce(&mut TextEmbedding) -> Result<T>) -> Result<T> {
            let mut guard = self
                .embed_model
                .lock()
                .map_err(|_| MemoryError::Semantic("mutex do embedder corrompido".into()))?;
            if guard.is_none() {
                let allow_dl = self.allow_download.load(Ordering::SeqCst);
                if !allow_dl && !self.is_embedder_cached() {
                    return Err(MemoryError::Semantic(
                        "modelo de embedding não baixado (execute `zerith memory semantic-init`)"
                            .into(),
                    ));
                }
                std::fs::create_dir_all(&self.cache_dir)?;
                let opts = TextInitOptions::new(EmbeddingModel::MultilingualE5Small)
                    .with_cache_dir(self.cache_dir.clone())
                    .with_show_download_progress(allow_dl);
                let model = TextEmbedding::try_new(opts)
                    .map_err(|e| MemoryError::Semantic(format!("fastembed init: {e}")))?;
                *guard = Some(model);
            }
            let model = guard
                .as_mut()
                .ok_or_else(|| MemoryError::Semantic("embedder indisponível".into()))?;
            f(model)
        }

        fn with_reranker<T>(&self, f: impl FnOnce(&mut TextRerank) -> Result<T>) -> Result<T> {
            let mut guard = self
                .rerank_model
                .lock()
                .map_err(|_| MemoryError::Semantic("mutex do reranker corrompido".into()))?;
            if guard.is_none() {
                let allow_dl = self.allow_download.load(Ordering::SeqCst);
                if !allow_dl && !self.is_reranker_cached() {
                    return Err(MemoryError::Semantic(
                        "modelo reranker não baixado (execute `zerith memory semantic-init`)"
                            .into(),
                    ));
                }
                std::fs::create_dir_all(&self.cache_dir)?;
                let opts = RerankInitOptions::new(RerankerModel::JINARerankerV2BaseMultilingual)
                    .with_cache_dir(self.cache_dir.clone())
                    .with_show_download_progress(allow_dl);
                let model = TextRerank::try_new(opts)
                    .map_err(|e| MemoryError::Semantic(format!("fastembed rerank init: {e}")))?;
                *guard = Some(model);
            }
            let model = guard
                .as_mut()
                .ok_or_else(|| MemoryError::Semantic("reranker indisponível".into()))?;
            f(model)
        }
    }

    impl TextEmbedder for FastEmbedEngine {
        fn model_id(&self) -> &str {
            DEFAULT_MODEL_ID
        }

        fn is_ready(&self) -> bool {
            self.allow_download.load(Ordering::SeqCst) || self.is_embedder_cached()
        }

        fn embed_passages(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            if texts.is_empty() {
                return Ok(Vec::new());
            }
            // E5 models expect "passage: " prefix for stored passages.
            let prefixed: Vec<String> = texts.iter().map(|t| format!("passage: {t}")).collect();
            self.with_embedder(|m| {
                m.embed(prefixed, None)
                    .map_err(|e| MemoryError::Semantic(format!("embed passages: {e}")))
            })
        }

        fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
            // E5 models expect "query: " prefix for search queries.
            let prefixed = vec![format!("query: {query}")];
            let mut out = self.with_embedder(|m| {
                m.embed(prefixed, None)
                    .map_err(|e| MemoryError::Semantic(format!("embed query: {e}")))
            })?;
            out.pop()
                .ok_or_else(|| MemoryError::Semantic("embed query retornou vazio".into()))
        }
    }

    impl CandidateReranker for FastEmbedEngine {
        fn model_id(&self) -> &str {
            DEFAULT_RERANKER_ID
        }

        fn is_ready(&self) -> bool {
            self.allow_download.load(Ordering::SeqCst) || self.is_reranker_cached()
        }

        fn rerank(&self, query: &str, documents: &[String]) -> Result<Vec<(usize, f32)>> {
            if documents.is_empty() {
                return Ok(Vec::new());
            }
            let doc_refs: Vec<&str> = documents.iter().map(String::as_str).collect();
            let res = self.with_reranker(|m| {
                m.rerank(query, &doc_refs, false, None)
                    .map_err(|e| MemoryError::Semantic(format!("rerank: {e}")))
            })?;
            Ok(res.into_iter().map(|r| (r.index, r.score)).collect())
        }
    }

    fn is_hf_model_cached(cache_dir: &Path, model_code: &str) -> bool {
        let folder = cache_dir.join(format!("models--{}", model_code.replace('/', "--")));
        let snapshots = folder.join("snapshots");
        let Ok(entries) = std::fs::read_dir(&snapshots) else {
            return false;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && dir_has_onnx_recursive(&p, 0) && dir_has_tokenizer_recursive(&p, 0) {
                return true;
            }
        }
        false
    }

    fn dir_has_onnx_recursive(dir: &Path, depth: usize) -> bool {
        if depth > 3 {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if dir_has_onnx_recursive(&p, depth + 1) {
                    return true;
                }
            } else if p.extension().and_then(|e| e.to_str()) == Some("onnx")
                && std::fs::metadata(&p).is_ok_and(|m| m.len() > 1024)
            {
                return true;
            }
        }
        false
    }

    fn dir_has_tokenizer_recursive(dir: &Path, depth: usize) -> bool {
        if depth > 3 {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if dir_has_tokenizer_recursive(&p, depth + 1) {
                    return true;
                }
            } else if p.file_name().and_then(|n| n.to_str()) == Some("tokenizer.json") {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{Confidence, FactKind, MemoryBackend};

    #[test]
    fn sqlite_vec_v14_extension_and_knn_search_work() {
        let mem = SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("u1");
        let f1 = mem
            .remember(
                &s,
                FactKind::Fact,
                "roteador Cisco IOS-XE principal",
                Confidence::Confirmed,
                None,
            )
            .unwrap();
        let f2 = mem
            .remember(
                &s,
                FactKind::Fact,
                "servidor Postgres de billing",
                Confidence::Confirmed,
                None,
            )
            .unwrap();

        let mut v1 = vec![0.0f32; EMBEDDING_DIM];
        v1[0] = 1.0;
        let mut v2 = vec![0.0f32; EMBEDDING_DIM];
        v2[1] = 1.0;

        upsert_fact_embedding(
            &mem.conn,
            f1,
            "mock-v1",
            "roteador Cisco IOS-XE principal",
            &v1,
            100,
        )
        .unwrap();
        upsert_fact_embedding(
            &mem.conn,
            f2,
            "mock-v1",
            "servidor Postgres de billing",
            &v2,
            100,
        )
        .unwrap();

        let mut q = vec![0.0f32; EMBEDDING_DIM];
        q[0] = 0.99;
        q[1] = 0.05;

        let hits = search_semantic(&mem.conn, &s, &q, 5, 0.5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, f1);

        let stats = semantic_stats(&mem.conn).unwrap();
        assert_eq!(stats.total_active_facts, 2);
        assert_eq!(stats.indexed_facts, 2);
        assert!(stats
            .vec_version
            .as_deref()
            .is_some_and(|v| v.starts_with('v')));
    }
}
