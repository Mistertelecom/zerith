//! SQLite FTS5 backend over the database file owned by `zerith-sessions`.
//!
//! Dedupe is enforced by the unique index `memory_facts_dedupe` on live rows:
//! storing the same sentence twice updates the timestamp instead of creating a
//! second memory.

use std::sync::Arc;

use crate::backend::{
    Confidence, Fact, FactKind, MemoryBackend, MemoryError, RecallHit, Result, Scope,
};
use crate::semantic::{CandidateReranker, SemanticStats, TextEmbedder};
use rusqlite::{params, Connection, OptionalExtension};
use zerith_sessions::migrations::now_ms;

const PAUSED_KEY: &str = "memory.paused";
const EXCLUDE_PREFIX: &str = "memory.exclude:";
/// The Zerith version whose facts about itself were last checked.
const ZERITH_VERSION_KEY: &str = "memory.zerith_version";
const ZERITH_VERSION: &str = env!("CARGO_PKG_VERSION");

/// A fact that describes a limitation of Zerith itself ("o mascaramento do
/// Zerith reescreve...", "o preenchimento do Zerith não acha..."). Such a
/// fact taught the workaround long after the bug was fixed. Preferences and
/// instructions about Zerith are not this: only facts are. It names Zerith,
/// "the harness" or one of its tools: "a ferramenta de subagentes (agent) na
/// versão 0.4.45 do harness só aceita isolation=worktree" and "write_file
/// recusa sobrescrever arquivo lido parcial" both slipped past a check that
/// looked for the word "zerith" alone.
pub fn about_zerith_limitation(text: &str) -> bool {
    let t = text.to_lowercase();
    let names_zerith = [
        "zerith",
        "harness",
        "[redacted]",
        "fill_secret",
        "mascaramento",
        "ferramenta de subagente",
        "isolation=",
        "write_file",
        "edit_file",
        "read_file",
        "multi_edit",
        "apply_patch",
        "replace_files",
        "desktop_inspect",
        "view_image",
        "net_connect",
        "terminal_batch",
        "list_dir",
        "web_fetch",
    ]
    .iter()
    .any(|w| t.contains(w));
    let limitation = [
        "não ",
        "nao ",
        "nunca ",
        "bug",
        "quebra",
        "falha",
        "recusa",
        "bloqueia",
        "contorn",
        "workaround",
        "reescreve",
        "em vez de",
        "doesn't",
        "does not",
        "cannot",
        "can't",
        "broken",
        "fails",
    ]
    .iter()
    .any(|w| t.contains(w));
    names_zerith && limitation
}

/// A fact that is the state of a task, not something durable: the order of
/// the next phases, the next steps, a numbered list of stages. "Ordem
/// aprovada das próximas fases do Orion: 1) menus, 2) coleta, 3) …" went
/// into the memory every conversation reads, and was stale as soon as the
/// phases were done. The memory tool already said "nunca progresso de
/// tarefa"; this holds it. The plan belongs in the task list.
pub fn about_task_progress(text: &str) -> bool {
    let t: String = text
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' => 'a',
            'é' | 'ê' => 'e',
            'í' => 'i',
            'ó' | 'ô' | 'õ' => 'o',
            'ú' => 'u',
            'ç' => 'c',
            other => other,
        })
        .collect();
    let markers = [
        "proximas fases",
        "proxima fase",
        "proximas etapas",
        "proxima etapa",
        "proximos passos",
        "proximo passo",
        "ordem aprovada",
        "ordem das fases",
        "fases seguintes",
        "fase atual",
        "etapa atual",
        "next steps",
        "next step",
        "next phase",
        "in progress",
        "remaining tasks",
    ];
    if markers.iter().any(|m| t.contains(m)) {
        return true;
    }
    // "1) …, 2) …, 3) …": a plan written out as stages.
    let b = t.as_bytes();
    let stages = (1..b.len())
        .filter(|&i| {
            b[i] == b')'
                && b[i - 1].is_ascii_digit()
                && (i < 2 || !b[i - 2].is_ascii_alphanumeric())
        })
        .count();
    stages >= 3
}

/// `text` with every occurrence of the folder `old` (either slash, any
/// case: a Windows path) replaced by `new`: as given where `old` was written
/// with backslashes, with forward slashes where it was written with them.
fn replace_folder(text: &str, old: &str, new: &str) -> String {
    let mut out = text.to_string();
    for (o, n) in [
        (old.replace('/', "\\"), new.to_string()),
        (old.replace('\\', "/"), new.replace('\\', "/")),
    ] {
        if o.is_empty() {
            continue;
        }
        let needle = o.to_ascii_lowercase();
        let mut done = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(at) = rest.to_ascii_lowercase().find(&needle) {
            done.push_str(&rest[..at]);
            done.push_str(&n);
            rest = &rest[at + o.len()..];
        }
        done.push_str(rest);
        out = done;
    }
    out
}

/// What a line of a profile file (another agent's `USER.md`) is: a rule the
/// person gave, how they want to be served, or a plain fact about them. The
/// Hermes import filed every non-rule line as a confirmed preference, the
/// kind that rides every turn, so a 3D printer, a game project and a video
/// channel went into every request. Not "exige": "White Silence exige
/// assets reais" is that project's requirement, not a standing rule.
pub fn profile_kind(text: &str) -> FactKind {
    let t = text.to_lowercase();
    const RULE: &[&str] = &[
        "regra",
        "sempre",
        "nunca",
        "antes de",
        "só voltar",
        "so voltar",
        "não faça",
        "nao faca",
        "cobra isso",
    ];
    const SERVED: &[&str] = &[
        "prefere",
        "preferência",
        "preferencia",
        "quer que",
        "gosta de",
        "não gosta",
        "nao gosta",
        "não quer",
        "nao quer",
        "odeia",
        "estilo de",
        "tom das",
        "respostas",
    ];
    if RULE.iter().any(|w| t.contains(w)) {
        FactKind::Instruction
    } else if SERVED.iter().any(|w| t.contains(w)) {
        FactKind::Preference
    } else {
        FactKind::Fact
    }
}

/// Whether two facts are about the same subject: they share at least three
/// words that name something (no filler, no single letters, no short
/// numbers: two hosts on 10.77.76.x share three octets and nothing else).
/// Near duplicates are a stricter case of this; a fact that moved ("o
/// projeto mudou de F: para D:") is this but not a near duplicate.
pub fn same_subject(a: &str, b: &str) -> bool {
    // Words most facts carry ("O usuário ... fica em ..."): not a subject.
    const COMMON: &[&str] = &[
        "usuario", "usuarios", "user", "fica", "ficam", "esta", "tem", "pelo", "pela", "sobre",
        "como", "mais", "quando", "onde", "qual", "sem", "seu", "sua", "usa",
    ];
    let words = |t: &str| {
        let mut w = crate::curate::words(t);
        w.retain(|x| {
            let short_number = x.len() <= 3 && x.chars().all(|c| c.is_ascii_digit());
            x.chars().count() >= 2 && !short_number && !COMMON.contains(&x.as_str())
        });
        w
    };
    let (wa, wb) = (words(a), words(b));
    wa.intersection(&wb).count() >= 3
}

pub struct SqliteMemory {
    pub(crate) conn: Connection,
    embedder: Option<Arc<dyn TextEmbedder>>,
    reranker: Option<Arc<dyn CandidateReranker>>,
}

const COLUMNS: &str = "id, scope, kind, text, source, session_id, confidence, \
                       created_at, updated_at, superseded_by, proof_count, occurred_at";

impl SqliteMemory {
    /// Takes a connection whose schema `zerith-sessions` already migrated.
    pub fn new(conn: Connection) -> Self {
        Self {
            conn,
            embedder: None,
            reranker: None,
        }
    }

    /// Attaches an offline semantic embedder and optional cross-encoder reranker.
    pub fn with_semantic(
        mut self,
        embedder: Option<Arc<dyn TextEmbedder>>,
        reranker: Option<Arc<dyn CandidateReranker>>,
    ) -> Self {
        self.embedder = embedder;
        self.reranker = reranker;
        self
    }

    /// Backfills missing embeddings for up to `batch_size` active facts.
    pub fn backfill_semantic(&self, batch_size: usize) -> Result<usize> {
        let Some(ref emb) = self.embedder else {
            return Ok(0);
        };
        crate::semantic::backfill_embeddings(&self.conn, emb.as_ref(), batch_size)
    }

    /// Returns active vs indexed semantic vector counts and loaded `sqlite-vec` version.
    pub fn semantic_stats(&self) -> Result<SemanticStats> {
        crate::semantic::semantic_stats(&self.conn)
    }

    /// Opens or creates the database, running the shared migrations. After
    /// a Zerith update, facts about Zerith's own limitations are archived
    /// ([`Self::archive_stale_zerith_facts`]); once, the profile lines an
    /// earlier import filed as preferences get their real kind
    /// ([`Self::reclassify_imported_profile`]).
    pub fn open(path: impl AsRef<std::path::Path>) -> std::result::Result<Self, MemoryError> {
        let path_ref = path.as_ref();
        let store = zerith_sessions::Store::open(path_ref)?;
        #[allow(unused_mut)]
        let mut mem = Self::new(store.into_conn());
        #[cfg(feature = "semantic-fastembed")]
        if std::env::var("ZERITH_DISABLE_SEMANTIC").as_deref() != Ok("1") {
            if let Some(dir) = path_ref.parent() {
                let cache_dir = crate::semantic::local::FastEmbedEngine::default_cache_dir(dir);
                let engine = crate::semantic::local::FastEmbedEngine::new_cache_only(cache_dir);
                mem = mem.with_semantic(
                    Some(Arc::clone(&engine) as Arc<dyn TextEmbedder>),
                    Some(engine as Arc<dyn CandidateReranker>),
                );
            }
        }
        let _ = mem.archive_stale_zerith_facts();
        let _ = mem.reclassify_imported_profile();
        let _ = mem.repair_orphan_user_scope();
        Ok(mem)
    }

    /// Migrates legacy rows saved with bare `scope = 'user'` (invisible to
    /// `Scope::workspace`, which queries `user:local`) into the active default
    /// user scope, skipping rows that would collide with an existing duplicate.
    pub fn repair_orphan_user_scope(&self) -> Result<usize> {
        let target = crate::default_scope();
        let ids: Vec<i64> = {
            let mut st = self
                .conn
                .prepare("SELECT id FROM memory_facts WHERE scope = 'user' AND deleted = 0")?;
            let it = st.query_map([], |r| r.get(0))?;
            it.collect::<rusqlite::Result<_>>()?
        };
        let mut moved = 0usize;
        for id in ids {
            if self
                .conn
                .execute(
                    "UPDATE memory_facts SET scope = ?1 WHERE id = ?2",
                    params![target.as_str(), id],
                )
                .is_ok()
            {
                moved += 1;
            }
        }
        Ok(moved)
    }

    /// Once per database: the lines imported from a `USER.md` that the old
    /// importer filed as preferences take the kind [`profile_kind`] gives
    /// them (a rule becomes an instruction, a project or a device a fact).
    /// Returns `(id, old kind, new kind)` for each change; the old kind is
    /// kept in the settings under the same key, so the change can be read
    /// back and undone.
    pub fn reclassify_imported_profile(&self) -> Result<Vec<(i64, String, String)>> {
        const KEY: &str = "memory.profile_reclassified";
        if self.setting(KEY)?.is_some() {
            return Ok(Vec::new());
        }
        let rows: Vec<(i64, String)> = {
            let mut st = self.conn.prepare(
                "SELECT id, text FROM memory_facts
                 WHERE kind = 'preference' AND deleted = 0 AND superseded_by IS NULL
                   AND source LIKE 'hermes%' AND source LIKE '%USER.md%'",
            )?;
            let it = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            it.collect::<rusqlite::Result<_>>()?
        };
        let mut changed = Vec::new();
        for (id, text) in rows {
            let kind = profile_kind(&text);
            if kind == FactKind::Preference {
                continue;
            }
            // A row identical in the new kind (the dedupe index) stays as it is.
            if self
                .conn
                .execute(
                    "UPDATE memory_facts SET kind = ?1 WHERE id = ?2",
                    params![kind.as_str(), id],
                )
                .is_ok()
            {
                changed.push((id, "preference".to_string(), kind.as_str().to_string()));
            }
        }
        let log: Vec<String> = changed
            .iter()
            .map(|(id, old, new)| format!("{id}:{old}->{new}"))
            .collect();
        self.set_setting(KEY, Some(&format!("done {}", log.join(","))))?;
        Ok(changed)
    }

    pub fn open_in_memory() -> std::result::Result<Self, MemoryError> {
        let store = zerith_sessions::Store::open_in_memory()?;
        Ok(Self::new(store.into_conn()))
    }

    pub(crate) fn row_to_fact(r: &rusqlite::Row) -> rusqlite::Result<Fact> {
        let kind: String = r.get(2)?;
        let confidence: String = r.get(6)?;
        Ok(Fact {
            id: r.get(0)?,
            scope: r.get(1)?,
            kind: FactKind::parse(&kind),
            text: r.get(3)?,
            source: r.get(4)?,
            session_id: r.get(5)?,
            confidence: if confidence == "inferred" {
                Confidence::Inferred
            } else {
                Confidence::Confirmed
            },
            created_at: r.get(7)?,
            updated_at: r.get(8)?,
            superseded_by: r.get(9)?,
            proof_count: r.get(10)?,
            occurred_at: r.get(11)?,
        })
    }

    fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    fn set_setting(&self, key: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(v) => self.conn.execute(
                "INSERT INTO settings(key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key, v, now_ms()],
            )?,
            None => self
                .conn
                .execute("DELETE FROM settings WHERE key = ?1", params![key])?,
        };
        Ok(())
    }

    /// Once per Zerith version: archives the facts that describe a
    /// limitation of Zerith itself, so a fixed bug stops teaching its
    /// workaround (a saved "the masking rewrites the password" kept the
    /// model building keys by concatenation after the fix), and the task
    /// progress the model saved as memory ([`about_task_progress`]; only
    /// its own, inferred ones). Archived, not deleted: `zerith memory
    /// unarchive <id>` brings one back, and a limitation that still holds
    /// is learned again. Returns the ids.
    pub fn archive_stale_zerith_facts(&self) -> Result<Vec<i64>> {
        if self.setting(ZERITH_VERSION_KEY)?.as_deref() == Some(ZERITH_VERSION) {
            return Ok(Vec::new());
        }
        let rows: Vec<(i64, String, String, String)> = {
            let mut st = self.conn.prepare(
                "SELECT id, text, kind, confidence FROM memory_facts
                 WHERE kind IN ('fact', 'project', 'entity', 'decision') AND deleted = 0
                   AND superseded_by IS NULL AND archived_at IS NULL",
            )?;
            let it = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            it.collect::<rusqlite::Result<_>>()?
        };
        let ts = now_ms();
        let mut archived = Vec::new();
        for (id, text, kind, confidence) in rows {
            let limitation = kind != "decision" && about_zerith_limitation(&text);
            let progress = kind != "entity"
                && confidence == Confidence::Inferred.as_str()
                && about_task_progress(&text);
            if limitation || progress {
                self.conn.execute(
                    "UPDATE memory_facts SET archived_at = ?1 WHERE id = ?2",
                    params![ts, id],
                )?;
                archived.push(id);
            }
        }
        self.set_setting(ZERITH_VERSION_KEY, Some(ZERITH_VERSION))?;
        Ok(archived)
    }

    /// The project facts of a folder found again elsewhere (`F:\x` is now
    /// `D:\x`): moved to the new folder's scope, with the old path in their
    /// text rewritten. Keyed by the old path, they stopped reaching the
    /// project's chats the moment the chat moved to the new drive. A
    /// sentence the new scope already holds is dropped instead of doubled.
    /// Returns how many moved.
    pub fn move_project(&self, old: &std::path::Path, new: &std::path::Path) -> Result<usize> {
        let from = Scope::workspace(old);
        let to = Scope::workspace(new);
        let (from, to) = (
            from.write_for(FactKind::Project).to_string(),
            to.write_for(FactKind::Project).to_string(),
        );
        if from == to {
            return Ok(0);
        }
        let rows: Vec<(i64, String)> = {
            let mut st = self
                .conn
                .prepare("SELECT id, text FROM memory_facts WHERE scope = ?1 AND deleted = 0")?;
            let it = st.query_map(params![from], |r| Ok((r.get(0)?, r.get(1)?)))?;
            it.collect::<rusqlite::Result<_>>()?
        };
        let (old_s, new_s) = (old.to_string_lossy(), new.to_string_lossy());
        let ts = now_ms();
        let mut moved = 0;
        for (id, text) in rows {
            let text = replace_folder(&text, &old_s, &new_s);
            let clash: Option<i64> = self
                .conn
                .query_row(
                    "SELECT id FROM memory_facts WHERE scope = ?1 AND text = ?2 AND deleted = 0",
                    params![to, text],
                    |r| r.get(0),
                )
                .optional()?;
            if clash.is_some() {
                self.conn.execute(
                    "UPDATE memory_facts SET deleted = 1, updated_at = ?1 WHERE id = ?2",
                    params![ts, id],
                )?;
                continue;
            }
            self.conn.execute(
                "UPDATE memory_facts SET scope = ?1, text = ?2, updated_at = ?3 WHERE id = ?4",
                params![to, text, ts, id],
            )?;
            moved += 1;
        }
        Ok(moved)
    }

    /// Pauses automatic extraction everywhere. Persisted; explicit
    /// `remember` calls still work.
    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.set_setting(PAUSED_KEY, paused.then_some("1"))
    }

    pub fn is_paused(&self) -> Result<bool> {
        Ok(self.setting(PAUSED_KEY)?.is_some())
    }

    /// Stops extraction from one session (e.g. a private chat).
    pub fn exclude_session(&self, session_id: &str) -> Result<()> {
        self.set_setting(&format!("{EXCLUDE_PREFIX}{session_id}"), Some("1"))
    }

    pub fn include_session(&self, session_id: &str) -> Result<()> {
        self.set_setting(&format!("{EXCLUDE_PREFIX}{session_id}"), None)
    }

    /// What the runtime checks before calling `extract` + `remember`.
    pub fn is_extraction_allowed(&self, session_id: &str) -> Result<bool> {
        Ok(!self.is_paused()?
            && self
                .setting(&format!("{EXCLUDE_PREFIX}{session_id}"))?
                .is_none())
    }

    /// Writes live facts (all scopes when `None`) as one JSON object per line.
    /// Superseded facts are left out: import cannot restore the link (ids are
    /// reassigned), so they would come back as live, contradicting facts.
    pub fn export_jsonl(&self, scope: Option<&Scope>, mut w: impl std::io::Write) -> Result<usize> {
        let mut facts = match scope {
            Some(s) => self.export(s)?,
            None => self.select_where(
                &format!("SELECT {COLUMNS} FROM memory_facts WHERE deleted = 0 ORDER BY id"),
                &[],
            )?,
        };
        facts.retain(|f| f.superseded_by.is_none());
        for f in &facts {
            serde_json::to_writer(&mut w, f).map_err(std::io::Error::from)?;
            w.write_all(b"\n")?;
        }
        Ok(facts.len())
    }

    /// Reads what `export_jsonl` wrote. Ids are reassigned; scope, kind,
    /// confidence, source and session survive. A fact already present is
    /// deduped, not duplicated. Returns how many lines were applied.
    pub fn import_jsonl(&self, r: impl std::io::BufRead) -> Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        let mut n = 0;
        for (i, line) in r.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let f: Fact = serde_json::from_str(&line).map_err(|e| MemoryError::Import {
                line: i + 1,
                message: e.to_string(),
            })?;
            let id = self.remember(
                &Scope(f.scope.clone()),
                f.kind,
                &f.text,
                f.confidence,
                f.source.as_deref(),
            )?;
            self.conn.execute(
                "UPDATE memory_facts SET session_id = COALESCE(session_id, ?1) WHERE id = ?2",
                params![f.session_id, id],
            )?;
            n += 1;
        }
        tx.commit()?;
        Ok(n)
    }

    fn select_where(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Fact>> {
        let mut st = self.conn.prepare(sql)?;
        let rows = st.query_map(args, Self::row_to_fact)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

impl SqliteMemory {
    /// The person vouched for fact `id` (edited it on the memory screen or
    /// with `zerith memory edit`): it becomes confirmed, so a rule rides on
    /// every turn. The model's own saves stay inferred until then.
    pub fn confirm(&self, id: i64) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE memory_facts SET confidence = 'confirmed', updated_at = ?1 WHERE id = ?2 AND deleted = 0",
            params![now_ms(), id],
        )?;
        if n == 0 {
            return Err(MemoryError::NotFound(id));
        }
        Ok(())
    }
}

impl MemoryBackend for SqliteMemory {
    fn remember(
        &self,
        scope: &Scope,
        kind: FactKind,
        text: &str,
        confidence: Confidence,
        source: Option<&str>,
    ) -> Result<i64> {
        let text = text.trim();
        if text.is_empty() {
            return Err(MemoryError::Empty);
        }
        if scope.as_str() == "*" {
            return Err(MemoryError::Empty);
        }
        if zerith_security::mentions_secret(text) {
            return Err(MemoryError::Secret);
        }
        let ts = now_ms();
        self.conn.execute(
            "INSERT INTO memory_facts(scope, kind, text, source, confidence, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
             ON CONFLICT(scope, text) WHERE deleted = 0
             DO UPDATE SET updated_at = excluded.updated_at,
                           proof_count = memory_facts.proof_count + 1,
                           superseded_by = NULL,
                           archived_at = NULL",
            params![scope.write_for(kind), kind.as_str(), text, source, confidence.as_str(), ts],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM memory_facts WHERE scope = ?1 AND text = ?2 AND deleted = 0",
            params![scope.write_for(kind), text],
            |r| r.get(0),
        )?;
        let _ =
            crate::graph::index_fact_entities(&self.conn, id, scope.write_for(kind), text, &[], ts);
        if let Some(ref emb) = self.embedder {
            if emb.is_ready() {
                if let Ok(mut vecs) = emb.embed_passages(&[text.to_string()]) {
                    if let Some(vec) = vecs.pop() {
                        let _ = crate::semantic::upsert_fact_embedding(
                            &self.conn,
                            id,
                            emb.model_id(),
                            text,
                            &vec,
                            ts,
                        );
                    }
                }
            }
        }
        let _ = self.mark_pages_dirty(scope.write_for(kind));
        Ok(id)
    }

    fn recall(&self, scope: &Scope, query: &str, limit: usize) -> Result<Vec<RecallHit>> {
        if limit == 0 || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let fetch = (limit.saturating_mul(3)).clamp(20, 120);
        let now = now_ms();
        let mut arms: Vec<(crate::fusion::Arm, Vec<Fact>)> = Vec::new();

        // 1. BM25 (FTS5) arm
        let bm25_facts = if let Some(q) = fts_query(query) {
            let sql = "SELECT f.id, f.scope, f.kind, f.text, f.source, f.session_id, f.confidence,
                              f.created_at, f.updated_at, f.superseded_by, f.proof_count, f.occurred_at
                       FROM memory_fts
                       JOIN memory_facts f ON f.id = memory_fts.rowid
                       WHERE memory_fts MATCH ?1
                         AND (?2 = '*' OR instr('|' || ?2 || '|', '|' || f.scope || '|') > 0)
                         AND f.deleted = 0 AND f.superseded_by IS NULL AND f.archived_at IS NULL
                       ORDER BY bm25(memory_fts) LIMIT ?3";
            let mut st = self.conn.prepare(sql)?;
            let rows = st.query_map(params![q, scope.as_str(), fetch as i64], Self::row_to_fact)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        if !bm25_facts.is_empty() {
            arms.push((crate::fusion::Arm::Bm25, bm25_facts.clone()));
        }

        // Load active facts in scope (bounded) once for Trigram + Temporal arms.
        let active = self.list(scope, 2000)?;

        // 2. Trigram fuzzy arm (handles typos, accents, partial identifiers)
        let mut trgm_scored: Vec<(f64, Fact)> = active
            .iter()
            .filter_map(|f| {
                let s = crate::trigram::trigram_query_score(query, &f.text);
                (s >= 0.28).then(|| (s, f.clone()))
            })
            .collect();
        trgm_scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        let trgm_facts: Vec<Fact> = trgm_scored
            .into_iter()
            .take(fetch)
            .map(|(_, f)| f)
            .collect();
        if !trgm_facts.is_empty() {
            arms.push((crate::fusion::Arm::Trigram, trgm_facts.clone()));
        }

        // 3. Deterministic temporal arm (only when query mentions a date/time window)
        if let Some(win) = crate::temporal::extract_temporal_window(query, now) {
            let mut temp_scored: Vec<(f64, Fact)> = active
                .iter()
                .filter_map(|f| {
                    let ts = f.occurred_at.unwrap_or(f.updated_at);
                    let p = crate::temporal::temporal_proximity(ts, &win);
                    (p > 0.0).then(|| (p, f.clone()))
                })
                .collect();
            temp_scored.sort_by(|a, b| b.0.total_cmp(&a.0));
            let temp_facts: Vec<Fact> = temp_scored
                .into_iter()
                .take(fetch)
                .map(|(_, f)| f)
                .collect();
            if !temp_facts.is_empty() {
                arms.push((crate::fusion::Arm::Temporal, temp_facts));
            }
        }

        // 5. Offline semantic vector arm (sqlite-vec + local embedder when ready)
        let mut semantic_facts: Vec<Fact> = Vec::new();
        if let Some(ref emb) = self.embedder {
            if emb.is_ready() {
                let _ = crate::semantic::backfill_embeddings(&self.conn, emb.as_ref(), 32);
                if let Ok(qvec) = emb.embed_query(query) {
                    if let Ok(found) = crate::semantic::search_semantic(
                        &self.conn,
                        scope,
                        &qvec,
                        fetch,
                        crate::semantic::DEFAULT_MIN_SIMILARITY,
                    ) {
                        if !found.is_empty() {
                            semantic_facts = found.clone();
                            arms.push((crate::fusion::Arm::Semantic, found));
                        }
                    }
                }
            }
        }

        // 4. Lightweight 1-hop entity/link graph arm seeded by strong lexical/semantic hits
        let q_terms: Vec<String> = crate::trigram::words(query)
            .into_iter()
            .filter(|w| w.chars().count() >= 3 && !STOPWORDS.contains(&w.as_str()))
            .collect();
        let min_seed_terms = q_terms.len().min(2);
        let strong_bm25 = bm25_facts.iter().filter(|f| {
            if min_seed_terms <= 1 {
                return true;
            }
            let f_words: std::collections::HashSet<String> =
                crate::trigram::words(&f.text).into_iter().collect();
            q_terms.iter().filter(|t| f_words.contains(*t)).count() >= min_seed_terms
        });
        let mut seed_ids: Vec<i64> = Vec::new();
        for f in strong_bm25
            .take(5)
            .chain(trgm_facts.iter().take(5))
            .chain(semantic_facts.iter().take(2))
        {
            if !seed_ids.contains(&f.id) {
                seed_ids.push(f.id);
                if seed_ids.len() >= 8 {
                    break;
                }
            }
        }
        if !seed_ids.is_empty() {
            if let Ok(graph_facts) =
                crate::graph::expand_one_hop(&self.conn, scope, &seed_ids, fetch)
            {
                if !graph_facts.is_empty() {
                    arms.push((crate::fusion::Arm::Graph, graph_facts));
                }
            }
        }

        if arms.is_empty() {
            return Ok(Vec::new());
        }

        let mut hits =
            crate::fusion::rrf_fuse(&arms, 60.0, &crate::fusion::BoostConfig::default(), now);
        if let Some(ref rr) = self.reranker {
            if rr.is_ready() && hits.len() > 1 {
                let rerank_n = hits.len().min(limit.max(12));
                let docs: Vec<String> = hits[..rerank_n]
                    .iter()
                    .map(|h| h.fact.text.clone())
                    .collect();
                if let Ok(scores) = rr.rerank(query, &docs) {
                    hits = crate::fusion::apply_rerank(hits, &scores);
                }
            }
        }
        hits.truncate(limit);
        Ok(hits)
    }

    fn list(&self, scope: &Scope, limit: usize) -> Result<Vec<Fact>> {
        self.select_where(
            &format!(
                "SELECT {COLUMNS} FROM memory_facts
                 WHERE (?1 = '*' OR instr('|' || ?1 || '|', '|' || scope || '|') > 0) AND deleted = 0 AND superseded_by IS NULL AND archived_at IS NULL
                 ORDER BY updated_at DESC LIMIT ?2"
            ),
            &[&scope.as_str(), &(limit as i64)],
        )
    }

    fn get(&self, id: i64) -> Result<Fact> {
        self.conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM memory_facts WHERE id = ?1"),
                params![id],
                Self::row_to_fact,
            )
            .optional()?
            .ok_or(MemoryError::NotFound(id))
    }

    fn update(&self, id: i64, text: &str) -> Result<()> {
        let text = text.trim();
        if text.is_empty() {
            return Err(MemoryError::Empty);
        }
        if zerith_security::mentions_secret(text) {
            return Err(MemoryError::Secret);
        }
        let ts = now_ms();
        let n = self.conn.execute(
            "UPDATE memory_facts SET text = ?1, updated_at = ?2 WHERE id = ?3 AND deleted = 0",
            params![text, ts, id],
        )?;
        if n == 0 {
            return Err(MemoryError::NotFound(id));
        }
        if let Ok(fact) = self.get(id) {
            let _ = crate::graph::index_fact_entities(&self.conn, id, &fact.scope, text, &[], ts);
            let mut updated_vec = false;
            if let Some(ref emb) = self.embedder {
                if emb.is_ready() {
                    if let Ok(mut vecs) = emb.embed_passages(&[text.to_string()]) {
                        if let Some(vec) = vecs.pop() {
                            updated_vec = crate::semantic::upsert_fact_embedding(
                                &self.conn,
                                id,
                                emb.model_id(),
                                text,
                                &vec,
                                ts,
                            )
                            .is_ok();
                        }
                    }
                }
            }
            if !updated_vec {
                let _ = crate::semantic::invalidate_fact_meta(&self.conn, id);
            }
            let _ = self.mark_pages_dirty(&fact.scope);
        }
        Ok(())
    }

    fn forget(&self, id: i64) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE memory_facts SET deleted = 1, text = '', updated_at = ?1 WHERE id = ?2",
            params![now_ms(), id],
        )?;
        if n == 0 {
            return Err(MemoryError::NotFound(id));
        }
        let _ = crate::semantic::delete_fact_embedding(&self.conn, id);
        Ok(())
    }

    fn supersede(&self, old_id: i64, by: i64) -> Result<()> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM memory_facts WHERE id = ?1",
                params![by],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(MemoryError::NotFound(by));
        }
        // `by` (or what replaced it, transitively) must not be `old_id`:
        // a cycle would hide every fact in it from recall and list.
        let cycle: bool = self.conn.query_row(
            "WITH RECURSIVE chain(id) AS (
                 SELECT ?1
                 UNION SELECT f.superseded_by FROM memory_facts f JOIN chain ON f.id = chain.id
                 WHERE f.superseded_by IS NOT NULL
             )
             SELECT EXISTS(SELECT 1 FROM chain WHERE id = ?2)",
            params![by, old_id],
            |r| r.get(0),
        )?;
        if cycle {
            return Err(MemoryError::Cycle);
        }
        self.conn.execute(
            "UPDATE memory_facts SET superseded_by = ?1, updated_at = ?2 WHERE id = ?3",
            params![by, now_ms(), old_id],
        )?;
        Ok(())
    }

    fn is_extraction_allowed(&self, session_id: &str) -> Result<bool> {
        SqliteMemory::is_extraction_allowed(self, session_id)
    }

    fn touch(&self, ids: &[i64]) -> Result<()> {
        let ts = now_ms();
        let mut st = self
            .conn
            .prepare_cached("UPDATE memory_facts SET last_used_at = ?1 WHERE id = ?2")?;
        for id in ids {
            st.execute(params![ts, id])?;
        }
        Ok(())
    }

    fn confirm_proof(&self, id: i64) -> Result<()> {
        let ts = now_ms();
        let n = self.conn.execute(
            "UPDATE memory_facts
             SET proof_count = proof_count + 1, updated_at = ?1, last_used_at = ?1
             WHERE id = ?2 AND deleted = 0",
            params![ts, id],
        )?;
        if n == 0 {
            return Err(MemoryError::NotFound(id));
        }
        Ok(())
    }

    fn remember_redacted(
        &self,
        scope: &Scope,
        kind: FactKind,
        text: &str,
        confidence: Confidence,
        source: Option<&str>,
    ) -> Result<i64> {
        let trimmed = text.trim();
        if !zerith_security::mentions_secret(trimmed) {
            return self.remember(scope, kind, trimmed, confidence, source);
        }
        let scrubbed = zerith_security::redact_exact(trimmed);
        if scrubbed == trimmed || zerith_security::mentions_secret(&scrubbed) {
            return Err(MemoryError::Secret);
        }
        // Ensure meaningful non-secret context remains after redacting.
        let non_redacted_alnum: usize = scrubbed
            .split_whitespace()
            .filter(|w| !w.to_ascii_lowercase().contains("redacted"))
            .map(|w| w.chars().filter(|c| c.is_alphanumeric()).count())
            .sum();
        if non_redacted_alnum < 12 {
            return Err(MemoryError::Secret);
        }
        self.remember(scope, kind, &scrubbed, confidence, source)
    }

    fn live_pages(&self, scope: &Scope) -> Result<Vec<crate::pages::MemoryPage>> {
        Ok(self
            .list_pages(scope)?
            .into_iter()
            .filter(|p| !p.content.trim().is_empty())
            .collect())
    }

    fn refresh_dirty_pages(&self, scope: &Scope) -> Result<usize> {
        SqliteMemory::refresh_dirty_pages(self, scope)
    }

    fn export(&self, scope: &Scope) -> Result<Vec<Fact>> {
        self.select_where(
            &format!(
                "SELECT {COLUMNS} FROM memory_facts WHERE (?1 = '*' OR instr('|' || ?1 || '|', '|' || scope || '|') > 0) AND deleted = 0 ORDER BY id"
            ),
            &[&scope.as_str()],
        )
    }
}

const STOPWORDS: &[&str] = &[
    // PT-BR
    "a", "ao", "aos", "as", "com", "como", "da", "das", "de", "do", "dos", "e", "em", "na", "nas",
    "no", "nos", "o", "os", "ou", "para", "por", "qual", "quando", "que", "se", "sem", "ser",
    "seu", "sua", "um", "uma", "uns", "umas", "esta", "está", "isso", "esse", "essa", "este",
    "foi", "tem", "não", "nao", "mais", "pra", "meu", "minha", "você", "voce", // EN
    "an", "and", "are", "as", "at", "be", "by", "for", "from", "how", "in", "is", "it", "of", "on",
    "or", "that", "the", "this", "to", "was", "were", "what", "when", "where", "which", "who",
    "will", "with",
];

const MAX_FTS_TERMS: usize = 12;

/// FTS5 has its own grammar: a bare `:` or a quote is a syntax error, and
/// returning `None` for an unusable query is better than surfacing a parse
/// failure to the agent. Common PT/EN stopwords are dropped unless nothing
/// else remains; long queries keep only the most selective terms (preferring
/// identifiers, digits, uppercase tokens, and longer words) before OR-joining.
fn fts_query(q: &str) -> Option<String> {
    let raw_words: Vec<&str> = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if raw_words.is_empty() {
        return None;
    }
    let filtered: Vec<(usize, &str)> = raw_words
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, w)| {
            let low = w.to_ascii_lowercase();
            !STOPWORDS.contains(&low.as_str())
        })
        .collect();
    if filtered.is_empty() {
        return Some(
            raw_words
                .into_iter()
                .take(MAX_FTS_TERMS)
                .map(|w| format!("\"{w}\""))
                .collect::<Vec<_>>()
                .join(" OR "),
        );
    }
    if filtered.len() <= MAX_FTS_TERMS {
        return Some(
            filtered
                .into_iter()
                .map(|(_, w)| format!("\"{w}\""))
                .collect::<Vec<_>>()
                .join(" OR "),
        );
    }
    let mut scored: Vec<(usize, usize, &str)> = filtered
        .into_iter()
        .map(|(idx, w)| {
            let mut s = w.chars().count().min(16);
            if w.chars().any(|c| c.is_ascii_digit()) {
                s += 8;
            }
            if w.chars().any(|c| c.is_uppercase()) {
                s += 4;
            }
            (s, idx, w)
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(MAX_FTS_TERMS);
    scored.sort_by_key(|x| x.1);
    Some(
        scored
            .into_iter()
            .map(|(_, _, w)| format!("\"{w}\""))
            .collect::<Vec<_>>()
            .join(" OR "),
    )
}

#[cfg(test)]
mod consolidation_tests {
    use super::*;

    /// Texts from the person's memory on 2026-12-08.
    #[test]
    fn a_fact_about_the_harness_or_its_tools_is_a_zerith_limitation() {
        assert!(about_zerith_limitation(
            "A ferramenta de subagentes (agent) na versão 0.4.45 do harness só aceita isolation=\"worktree\" — não há como omitir o campo"
        ));
        assert!(about_zerith_limitation(
            "write_file recusa sobrescrever arquivo lido parcial: ler inteiro ou mv antigo e gravar novo."
        ));
        // The person's own tools and setup are not.
        assert!(!about_zerith_limitation(
            "Ferramenta OLT Parks em C:\\Users\\Joao\\globenet-parks: parks_ont.py (CLI telnet, dry-run por padrão, não grava sem --apply)"
        ));
        assert!(!about_zerith_limitation(
            "A janela do WireGuard no Windows do usuário não renderiza off-screen"
        ));
    }

    /// Texts from a project chat on 2026-12-09: the order of the next
    /// phases is task state; the decision about where diagnostics run, a
    /// preference and a device are not.
    #[test]
    fn the_order_of_the_next_phases_is_task_progress() {
        assert!(about_task_progress(
            "Ordem aprovada das próximas fases do Orion: 1) base de menus de clique direito e painéis, 2) coleta de tráfego do link com seletor de interface SNMP (ifAlias), 3) dispositivo (editar IP, probes, disponibilidade), 4) ferramentas no servidor"
        ));
        assert!(about_task_progress("Próximo passo: deploy na VM 110."));
        assert!(about_task_progress(
            "Plano do redesign: 1) mapa 2) login 3) painel"
        ));
        assert!(!about_task_progress(
            "No Orion, ferramentas de diagnóstico (ping, traceroute etc.), testes de IP, probes e coleta SNMP rodam sempre no servidor do Orion que está na rede do cliente e devolvem o resultado ao app desktop; nunca a partir do computador do usuário."
        ));
        assert!(!about_task_progress("O usuário prefere respostas curtas."));
        assert!(!about_task_progress(
            "Enlace Norte na NE20: VLAN 1058, GigabitEthernet0/3/9 (porta 1) e gateway 198.51.100.149/30."
        ));
    }

    /// The chat's folder moved from F: to D:: its project facts follow it,
    /// the old path in their text becomes the new one, a sentence the new
    /// scope already holds is not doubled, and user facts stay put.
    #[test]
    fn a_moved_folder_takes_its_project_facts_along() {
        let mem = SqliteMemory::open_in_memory().unwrap();
        let old = std::path::Path::new(r"F:\PROJETOS TESTE\SAMPLE-APP");
        let new_dir = tempfile::tempdir().unwrap();
        let new = new_dir.path();
        let (from, to) = (Scope::workspace(old), Scope::workspace(new));
        let c = Confidence::Inferred;
        let stack = mem
            .remember(
                &from,
                FactKind::Project,
                r"O usuário desenvolve em F:\PROJETOS TESTE\SAMPLE-APP uma plataforma de monitoramento (f:/projetos teste/sample-app/apps).",
                c,
                None,
            )
            .unwrap();
        let both = "Stack decidida: servidor Go + cliente Tauri v2.";
        let dup = mem
            .remember(&from, FactKind::Project, both, c, None)
            .unwrap();
        let kept = mem.remember(&to, FactKind::Project, both, c, None).unwrap();
        let user = mem
            .remember(&from, FactKind::Preference, "Prefere tema escuro.", c, None)
            .unwrap();

        assert_eq!(mem.move_project(old, new).unwrap(), 1);
        let moved = mem.get(stack).unwrap();
        assert_eq!(moved.scope, to.write_for(FactKind::Project));
        let n = new.to_string_lossy();
        assert!(
            moved.text.contains(&format!("desenvolve em {n} uma")),
            "{}",
            moved.text
        );
        assert!(
            moved
                .text
                .contains(&format!("({}/apps)", n.replace('\\', "/"))),
            "{}",
            moved.text
        );
        assert!(
            mem.list(&to, 100).unwrap().iter().all(|f| f.id != dup),
            "a sentence already there is not doubled"
        );
        assert_eq!(mem.get(kept).unwrap().text, both);
        assert_eq!(mem.get(user).unwrap().scope, "user:local");
        assert_eq!(mem.move_project(new, new).unwrap(), 0);
    }

    #[test]
    fn profile_lines_get_their_real_kind() {
        let k = profile_kind;
        assert_eq!(
            k("Trabalho duro: agentes em paralelo; só voltar com resultado."),
            FactKind::Instruction
        );
        assert_eq!(
            k("Regra do usuário: ANTES de alocar qualquer IP, verificar se não está em uso."),
            FactKind::Instruction
        );
        assert_eq!(
            k("Impressora 3D: Elegoo Centauri Carbon (CC1, bico 0.4)."),
            FactKind::Fact
        );
        assert_eq!(
            k("App pessoal de macOS: Print3DCusto (custos de impressão 3D)."),
            FactKind::Fact
        );
        assert_eq!(
            k("Canal faceless: Relatos do Escuro, terror PT-BR; prioridade é monetizar."),
            FactKind::Fact
        );
        assert_eq!(
            k("Também desenvolve jogos: White Silence, Godot 4. Exige assets REAIS."),
            FactKind::Fact
        );
        assert_eq!(
            k("Prefere respostas curtas e diretas."),
            FactKind::Preference
        );
    }

    #[test]
    fn imported_profile_preferences_are_reclassified_once() {
        let mem = SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("local");
        let c = Confidence::Confirmed;
        let printer = mem
            .remember(
                &s,
                FactKind::Preference,
                "Impressora 3D: Elegoo Centauri Carbon.",
                c,
                Some("hermes:USER.md"),
            )
            .unwrap();
        let work = mem
            .remember(
                &s,
                FactKind::Preference,
                "Trabalho duro: agentes em paralelo; só voltar com resultado.",
                c,
                Some("hermes:default/memories/USER.md"),
            )
            .unwrap();
        let short = mem
            .remember(
                &s,
                FactKind::Preference,
                "Prefere respostas curtas.",
                c,
                Some("hermes:USER.md"),
            )
            .unwrap();
        // Saved by the person in Zerith: never touched.
        let own = mem
            .remember(
                &s,
                FactKind::Preference,
                "Impressora 3D nova: Bambu A1.",
                c,
                None,
            )
            .unwrap();
        let changed = mem.reclassify_imported_profile().unwrap();
        assert_eq!(changed.len(), 2, "{changed:?}");
        assert_eq!(mem.get(printer).unwrap().kind, FactKind::Fact);
        assert_eq!(mem.get(work).unwrap().kind, FactKind::Instruction);
        assert_eq!(mem.get(short).unwrap().kind, FactKind::Preference);
        assert_eq!(mem.get(own).unwrap().kind, FactKind::Preference);
        // Once: the log stays, a second run changes nothing.
        let log = mem.setting("memory.profile_reclassified").unwrap().unwrap();
        assert!(
            log.contains(&format!("{printer}:preference->fact")),
            "{log}"
        );
        assert!(mem.reclassify_imported_profile().unwrap().is_empty());
    }

    #[test]
    fn a_moved_project_is_the_same_subject_and_unrelated_facts_are_not() {
        assert!(same_subject(
            "O usuário desenvolve em F:\\PROJETOS TESTE\\SAMPLE-APP uma plataforma de monitoramento",
            "O projeto Orion mudou do drive F: para o D:; o caminho atual é D:\\PROJETOS TESTE\\SAMPLE-APP"
        ));
        assert!(same_subject(
            "Globenet Nexus N5K-C5548UP SWITCH_10G: SVI 10.77.76.2",
            "Globenet SW_CORE 10.77.76.2 (SVI) é um Cisco Nexus 5000"
        ));
        assert!(!same_subject(
            "O usuário tem a VPS GW-01 acessível por SSH via WireGuard",
            "Parks Centro 10.27.30.2 (sfp10); VLAN400 via VPS noc"
        ));
        assert!(!same_subject(
            "O usuário usa Windows e tem AutoCAD instalado",
            "O usuário usa Windows e mantém um bot do Telegram"
        ));
        // Two hosts on the same subnet are not the same subject.
        assert!(!same_subject(
            "Concentrador Norte em 10.77.76.20, MikroTik CCR",
            "Switch Datacom do POP Centro em 10.77.76.5"
        ));
    }

    #[test]
    fn a_merge_written_by_the_model_replaces_the_kept_text() {
        let mem = SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("local");
        let i = Confidence::Inferred;
        let old = mem
            .remember(
                &s,
                FactKind::Project,
                "O Orion fica em F:\\PROJETOS TESTE\\SAMPLE-APP.",
                i,
                None,
            )
            .unwrap();
        let new = mem
            .remember(
                &s,
                FactKind::Project,
                "O Orion mudou de F: para D:.",
                i,
                None,
            )
            .unwrap();
        let plan = crate::curate::Plan {
            merges: vec![crate::curate::Merge {
                keep: new,
                text: "O Orion fica em D:\\PROJETOS TESTE\\SAMPLE-APP (antes em F:).".into(),
                drop: vec![(old, String::new())],
            }],
            archives: Vec::new(),
        };
        let done = crate::curate::apply(&mem, &plan).unwrap();
        assert_eq!(done.merged, 1);
        assert!(mem.get(new).unwrap().text.starts_with("O Orion fica em D:"));
        assert_eq!(mem.get(old).unwrap().superseded_by, Some(new));
        let hits = mem.recall(&s, "Orion D:", 5).unwrap();
        assert!(
            hits.iter().any(|h| h.fact.id == new),
            "the index follows the new text"
        );
    }
}

#[cfg(test)]
mod stale_zerith_tests {
    use super::*;

    /// A fact about a limitation of Zerith itself is archived at the next
    /// version, instead of teaching its workaround forever; the rest stays,
    /// and the archived one can be brought back.
    #[test]
    fn facts_about_zerith_limitations_are_archived_once_per_version() {
        let mem = SqliteMemory::open_in_memory().unwrap();
        let scope = Scope::user("local");
        let save = |kind, text: &str| {
            mem.remember(&scope, kind, text, Confidence::Confirmed, Some("auto"))
                .unwrap()
        };
        let bug = save(
            FactKind::Fact,
            "O preenchimento automático do Zerith não acha os itens gravados pela CLI do cofre.",
        );
        let pref = save(
            FactKind::Preference,
            "O usuário não quer que o Zerith peça confirmação em projetos de teste.",
        );
        let device = save(
            FactKind::Entity,
            "O pve-acme é Proxmox 7.0 e não aceita boot order e disco no mesmo qm set.",
        );
        let live = |m: &SqliteMemory| -> Vec<i64> {
            m.list(&scope, 100)
                .unwrap()
                .into_iter()
                .map(|f| f.id)
                .collect()
        };

        // Task progress the model saved goes too; the person's own does not.
        let phases =
            "Ordem aprovada das próximas fases do Orion: 1) menus, 2) coleta, 3) ferramentas";
        let progress = mem
            .remember(
                &scope,
                FactKind::Decision,
                phases,
                Confidence::Inferred,
                None,
            )
            .unwrap();
        let theirs = mem
            .remember(
                &scope,
                FactKind::Decision,
                "Próximo passo do usuário: migrar o NE20.",
                Confidence::Confirmed,
                None,
            )
            .unwrap();

        // First check of this version: stamps it and archives the bug fact.
        assert_eq!(
            mem.archive_stale_zerith_facts().unwrap(),
            vec![bug, progress]
        );
        let now = live(&mem);
        assert!(!now.contains(&bug) && now.contains(&pref) && now.contains(&device));
        assert!(!now.contains(&progress) && now.contains(&theirs));
        // Same version again: nothing.
        assert!(mem.unarchive(bug).unwrap());
        assert!(mem.archive_stale_zerith_facts().unwrap().is_empty());
        assert!(live(&mem).contains(&bug), "brought back stays back");

        // A newer version checks again.
        mem.set_setting(ZERITH_VERSION_KEY, Some("0.0.1")).unwrap();
        assert_eq!(mem.archive_stale_zerith_facts().unwrap(), vec![bug]);
    }

    #[test]
    fn only_a_limitation_of_zerith_counts() {
        assert!(about_zerith_limitation(
            "O mascaramento do Zerith reescreve a senha como [redacted] no script."
        ));
        assert!(about_zerith_limitation(
            "fill_secret does not find vault items"
        ));
        assert!(!about_zerith_limitation(
            "O Zerith roda no notebook do escritório."
        ));
        assert!(!about_zerith_limitation(
            "O roteador da filial não responde a ping."
        ));
    }
}

#[cfg(test)]
mod fts_tests {
    use super::*;

    #[test]
    fn fts_query_drops_pt_en_stopwords_unless_all_are_stopwords() {
        assert_eq!(
            fts_query("como configurar o BGP no roteador").as_deref(),
            Some("\"configurar\" OR \"BGP\" OR \"roteador\"")
        );
        assert_eq!(
            fts_query("the with for").as_deref(),
            Some("\"the\" OR \"with\" OR \"for\"")
        );
        assert_eq!(fts_query("... :::"), None);
    }

    #[test]
    fn recall_boosts_recent_project_scope_over_older_user_scope() {
        let mem = SqliteMemory::open_in_memory().unwrap();
        let old_id = mem
            .remember(
                &Scope::user("local"),
                FactKind::Fact,
                "vlan 100 trunk gateway",
                Confidence::Confirmed,
                None,
            )
            .unwrap();
        mem.conn
            .execute(
                "UPDATE memory_facts SET updated_at = ?1 WHERE id = ?2",
                params![now_ms() - 90 * 86_400_000, old_id],
            )
            .unwrap();
        mem.remember(
            &Scope::project("rede"),
            FactKind::Fact,
            "vlan 100 trunk gateway",
            Confidence::Confirmed,
            None,
        )
        .unwrap();

        let hits = mem.recall(&Scope::all(), "vlan trunk", 10).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].fact.scope, "project:rede");
        assert_eq!(hits[1].fact.scope, "user:local");
    }

    #[test]
    fn hybrid_recall_handles_typos_temporal_queries_and_one_hop_graph() {
        let mem = SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("t");

        // Graph 1-hop: A and B share entity "MA5800", query only mentions "Cliente Alpha".
        let a = mem
            .remember(
                &s,
                FactKind::Entity,
                "Cliente Alpha usa OLT Huawei MA5800 em 10.77.1.2",
                Confidence::Confirmed,
                None,
            )
            .unwrap();
        let b = mem
            .remember(
                &s,
                FactKind::Entity,
                "OLT Huawei MA5800 exige commit explícito após configurar",
                Confidence::Confirmed,
                None,
            )
            .unwrap();
        let alpha_hits = mem.recall(&s, "Cliente Alpha", 10).unwrap();
        let alpha_ids: Vec<i64> = alpha_hits.iter().map(|h| h.fact.id).collect();
        assert!(
            alpha_ids.contains(&a) && alpha_ids.contains(&b),
            "{alpha_ids:?}"
        );

        // Trigram typo tolerance: "mikrotk" finds "MikroTik".
        mem.remember(
            &s,
            FactKind::Entity,
            "Borda principal roda MikroTik CCR2116",
            Confidence::Confirmed,
            None,
        )
        .unwrap();
        let typo_hits = mem.recall(&s, "mikrotk", 10).unwrap();
        assert!(
            typo_hits.iter().any(|h| h.fact.text.contains("CCR2116")),
            "{typo_hits:?}"
        );

        // Temporal arm: "semana passada" surfaces a fact updated ~10 days ago over one from 60 days ago.
        let recent_id = mem
            .remember(
                &s,
                FactKind::Decision,
                "Migração de ASN agendada na janela",
                Confidence::Confirmed,
                None,
            )
            .unwrap();
        let old_id = mem
            .remember(
                &s,
                FactKind::Decision,
                "Política antiga de firewall revisada",
                Confidence::Confirmed,
                None,
            )
            .unwrap();
        let now = now_ms();
        mem.conn
            .execute(
                "UPDATE memory_facts SET updated_at = ?1 WHERE id = ?2",
                params![now - 9 * 86_400_000, recent_id],
            )
            .unwrap();
        mem.conn
            .execute(
                "UPDATE memory_facts SET updated_at = ?1 WHERE id = ?2",
                params![now - 60 * 86_400_000, old_id],
            )
            .unwrap();
        let temp_hits = mem
            .recall(&s, "o que decidimos semana passada?", 10)
            .unwrap();
        assert!(
            temp_hits.iter().any(|h| h.fact.id == recent_id),
            "{temp_hits:?}"
        );
        assert!(
            !temp_hits.iter().any(|h| h.fact.id == old_id),
            "{temp_hits:?}"
        );
    }

    #[test]
    fn proof_count_increments_and_remember_redacted_masks_inline_tokens() {
        let mem = SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("t");
        let id1 = mem
            .remember(
                &s,
                FactKind::Fact,
                "o editor é Helix",
                Confidence::Confirmed,
                None,
            )
            .unwrap();
        assert_eq!(mem.get(id1).unwrap().proof_count, 1);
        mem.confirm_proof(id1).unwrap();
        assert_eq!(mem.get(id1).unwrap().proof_count, 2);

        let id2 = mem
            .remember_redacted(
                &s,
                FactKind::Entity,
                "Servidor Orion usa API com token sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                Confidence::Inferred,
                None,
            )
            .unwrap();
        let saved = mem.get(id2).unwrap();
        assert!(saved.text.contains("Servidor Orion"));
        assert!(!saved.text.contains("sk-ant-api03"));
    }

    struct MockEmbedder {
        ready: bool,
    }

    impl MockEmbedder {
        fn basis(text: &str) -> Vec<f32> {
            let mut v = vec![0.0f32; crate::semantic::EMBEDDING_DIM];
            let t = text.to_ascii_lowercase();
            if t.contains("fibra")
                || t.contains("óptico")
                || t.contains("rompimento")
                || t.contains("onu")
            {
                v[0] = 1.0;
            } else if t.contains("bgp") || t.contains("asn") || t.contains("peering") {
                v[1] = 1.0;
            } else if t.contains("postgres") || t.contains("database") {
                v[2] = 1.0;
            } else {
                v[3] = 1.0;
            }
            v
        }
    }

    impl crate::semantic::TextEmbedder for MockEmbedder {
        fn model_id(&self) -> &str {
            "mock-e5"
        }
        fn is_ready(&self) -> bool {
            self.ready
        }
        fn embed_passages(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            Ok(texts.iter().map(|t| Self::basis(t)).collect())
        }
        fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
            Ok(Self::basis(query))
        }
    }

    struct MockReranker {
        ready: bool,
        prefer_substring: &'static str,
    }

    impl crate::semantic::CandidateReranker for MockReranker {
        fn model_id(&self) -> &str {
            "mock-reranker"
        }
        fn is_ready(&self) -> bool {
            self.ready
        }
        fn rerank(&self, _query: &str, documents: &[String]) -> Result<Vec<(usize, f32)>> {
            Ok(documents
                .iter()
                .enumerate()
                .map(|(idx, d)| {
                    let s = if d.contains(self.prefer_substring) {
                        5.0
                    } else {
                        -1.0
                    };
                    (idx, s)
                })
                .collect())
        }
    }

    #[test]
    fn fifth_semantic_arm_recalls_zero_lexical_overlap_facts() {
        let mem = SqliteMemory::open_in_memory()
            .unwrap()
            .with_semantic(Some(Arc::new(MockEmbedder { ready: true })), None);
        let s = Scope::user("u");
        let target_id = mem
            .remember(
                &s,
                FactKind::Fact,
                "rompimento recorrente na caixa óptica da avenida central",
                Confidence::Confirmed,
                None,
            )
            .unwrap();
        mem.remember(
            &s,
            FactKind::Fact,
            "postgres usa porta padrão 5432 no billing",
            Confidence::Confirmed,
            None,
        )
        .unwrap();

        // Query has ZERO lexical/trigram overlap with `target_id` (only "ONU"),
        // yet semantic embedding lands cleanly on dimension 0.
        let hits = mem.recall(&s, "ONU", 5).unwrap();
        assert_eq!(hits.len(), 1, "expected only the semantic hit: {hits:?}");
        assert_eq!(hits[0].fact.id, target_id);
        assert!(hits[0].hybrid_match);
    }

    #[test]
    fn reranker_reorders_fused_candidates_and_preserves_negative_scores() {
        let mem = SqliteMemory::open_in_memory().unwrap().with_semantic(
            Some(Arc::new(MockEmbedder { ready: true })),
            Some(Arc::new(MockReranker {
                ready: true,
                prefer_substring: "backup ASN269000",
            })),
        );
        let s = Scope::user("u");
        // Both match "bgp"; id1 has more lexical repetition, id2 is what the cross-encoder prefers.
        mem.remember(
            &s,
            FactKind::Fact,
            "bgp bgp peering bgp geral de testes",
            Confidence::Confirmed,
            None,
        )
        .unwrap();
        let preferred_id = mem
            .remember(
                &s,
                FactKind::Fact,
                "peering bgp backup ASN269000 ativo na borda",
                Confidence::Confirmed,
                None,
            )
            .unwrap();

        let hits = mem.recall(&s, "bgp", 5).unwrap();
        assert!(hits.len() >= 2);
        assert_eq!(hits[0].fact.id, preferred_id);
        assert!(hits[0].score < 0.0 && hits[0].score < hits[1].score);
    }

    #[test]
    fn update_and_forget_sync_vec_facts_and_backfill_catches_existing_facts() {
        // Save facts BEFORE attaching semantic embedder (simulates existing database).
        let mem = SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("u");
        let id = mem
            .remember(
                &s,
                FactKind::Fact,
                "banco postgres antigo na porta 5432",
                Confidence::Confirmed,
                None,
            )
            .unwrap();
        assert_eq!(mem.semantic_stats().unwrap().indexed_facts, 0);

        let mem = mem.with_semantic(Some(Arc::new(MockEmbedder { ready: true })), None);
        let filled = mem.backfill_semantic(10).unwrap();
        assert_eq!(filled, 1);
        assert_eq!(mem.semantic_stats().unwrap().indexed_facts, 1);

        // Update moves fact semantics from database (dim 2) to BGP/ASN (dim 1)
        mem.update(id, "sessão BGP ASN principal no núcleo")
            .unwrap();
        let bgp_hits = mem.recall(&s, "peering", 5).unwrap();
        assert_eq!(bgp_hits.first().map(|h| h.fact.id), Some(id));

        // Forget removes vector row too
        mem.forget(id).unwrap();
        assert_eq!(mem.semantic_stats().unwrap().indexed_facts, 0);
        assert!(mem.recall(&s, "peering", 5).unwrap().is_empty());
    }

    #[test]
    fn recall_degrades_gracefully_when_embedder_not_ready() {
        let mem = SqliteMemory::open_in_memory().unwrap().with_semantic(
            Some(Arc::new(MockEmbedder { ready: false })),
            Some(Arc::new(MockReranker {
                ready: false,
                prefer_substring: "never",
            })),
        );
        let s = Scope::user("u");
        let id = mem
            .remember(
                &s,
                FactKind::Fact,
                "MikroTik RouterOS 7 na borda",
                Confidence::Confirmed,
                None,
            )
            .unwrap();
        assert_eq!(mem.backfill_semantic(10).unwrap(), 0);
        let hits = mem.recall(&s, "RouterOS", 5).unwrap();
        assert_eq!(hits.first().map(|h| h.fact.id), Some(id));
    }
}
