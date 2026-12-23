//! The SQLite store. One connection, WAL, foreign keys on.
//!
//! Keep one per process and pass `&Store`. Writes are explicit transactions
//! so a crash never leaves a session with half a turn.

use crate::migrations::{self, now_ms};
use crate::types::{Message, NewMessage, Role, Session, SessionSource};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid: {0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

pub struct Store {
    conn: Connection,
}

/// A heartbeat older than this means the turn's process crashed or hung; the
/// session can be claimed again. Live turns refresh every 20s.
pub const ACTIVE_TURN_STALE_MS: i64 = 120_000;

/// A turn currently running in a session, shared across processes via SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTurn {
    pub session_id: String,
    pub turn_id: String,
    pub owner: String,
    pub started_at: i64,
    pub heartbeat_at: i64,
}

/// Keeps an [`Store::claim_active_turn`] lease alive while a turn runs and
/// releases it when dropped. One background thread touches the heartbeat row
/// every 20s; the turn itself never needs to remember to update it.
pub struct ActiveTurnLease {
    db_path: PathBuf,
    session_id: String,
    turn_id: String,
    stop: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl ActiveTurnLease {
    pub fn start(
        db_path: impl Into<PathBuf>,
        session_id: impl Into<String>,
        turn_id: impl Into<String>,
    ) -> Self {
        let db_path = db_path.into();
        let session_id = session_id.into();
        let turn_id = turn_id.into();
        let (tx, rx) = mpsc::channel::<()>();
        let hb_db = db_path.clone();
        let hb_session = session_id.clone();
        let hb_turn = turn_id.clone();
        let worker = std::thread::Builder::new()
            .name("zerith-turn-heartbeat".into())
            .spawn(move || loop {
                match rx.recv_timeout(Duration::from_secs(20)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Ok(store) = Store::open(&hb_db) {
                            let _ = store.touch_active_turn(&hb_session, &hb_turn);
                        }
                    }
                }
            })
            .ok();
        Self {
            db_path,
            session_id,
            turn_id,
            stop: Some(tx),
            worker,
        }
    }
}

impl Drop for ActiveTurnLease {
    fn drop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Ok(store) = Store::open(&self.db_path) {
            let _ = store.release_active_turn(&self.session_id, &self.turn_id);
        }
    }
}

/// What [`Store::rewrite_text`] changed (or would change).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Rewritten {
    pub messages: usize,
    pub events: usize,
}

/// Registers the compiled `sqlite-vec` C extension once per process so every
/// newly opened SQLite connection (including read-only or in-memory ones)
/// natively supports `vec0` virtual tables and `vec_version()`.
pub fn ensure_sqlite_vec() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        // SAFETY: `sqlite3_vec_init` matches SQLite's `sqlite3_auto_extension` entry point ABI.
        unsafe {
            type AutoExtFn = unsafe extern "C" fn(
                *mut rusqlite::ffi::sqlite3,
                *mut *mut std::ffi::c_char,
                *const rusqlite::ffi::sqlite3_api_routines,
            ) -> std::ffi::c_int;
            let init_fn: AutoExtFn = std::mem::transmute::<*const (), AutoExtFn>(
                sqlite_vec::sqlite3_vec_init as *const (),
            );
            rusqlite::ffi::sqlite3_auto_extension(Some(init_fn));
        }
    });
}

impl Store {
    /// Opens (creating if needed) the database and runs migrations.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        ensure_sqlite_vec();
        let conn = Connection::open(path)?;
        Self::prepare(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        ensure_sqlite_vec();
        Self::prepare(Connection::open_in_memory()?)
    }

    fn prepare(mut conn: Connection) -> Result<Self> {
        // Several connections open the same file at once (the window opens one
        // per screen). Without a timeout the second one fails at once with
        // "database is locked" instead of waiting its turn.
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "cache_size", -16000)?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        let current_mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap_or_default();
        if !current_mode.eq_ignore_ascii_case("wal") {
            let mut tries = 0;
            loop {
                match conn.pragma_update(None, "journal_mode", "WAL") {
                    Ok(()) => break,
                    Err(e) if is_locked(&e) && tries < 20 => {
                        tries += 1;
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let applied: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM schema_migrations WHERE version BETWEEN 1 AND ?1",
                [migrations::CURRENT_VERSION],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if applied < migrations::CURRENT_VERSION {
            migrations::run(&mut conn)?;
        }
        Ok(Self { conn })
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// A write transaction that takes the write lock up front (`BEGIN
    /// IMMEDIATE`), so it waits on the busy timeout. A deferred one that reads
    /// first and then writes fails at once with SQLITE_BUSY when another
    /// connection committed in between, which parallel subagents (one
    /// connection each) make routine.
    pub(crate) fn write_tx(&self) -> rusqlite::Result<rusqlite::Transaction<'_>> {
        rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)
    }

    /// Hands the connection to another crate that shares this schema
    /// (`zerith-memory`). The store stops existing afterwards.
    pub fn into_conn(self) -> Connection {
        self.conn
    }

    /// The non-stale active turn of `session_id`, if any process/device holds it.
    pub fn active_turn(&self, session_id: &str) -> Result<Option<ActiveTurn>> {
        let stale_before = now_ms() - ACTIVE_TURN_STALE_MS;
        Ok(self
            .conn
            .query_row(
                "SELECT session_id, turn_id, owner, started_at, heartbeat_at \
                 FROM active_turns WHERE session_id = ?1 AND heartbeat_at >= ?2",
                params![session_id, stale_before],
                |r| {
                    Ok(ActiveTurn {
                        session_id: r.get(0)?,
                        turn_id: r.get(1)?,
                        owner: r.get(2)?,
                        started_at: r.get(3)?,
                        heartbeat_at: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// Sessions with a non-stale active turn, for list views in one query.
    pub fn active_turn_ids(&self) -> Result<HashSet<String>> {
        let stale_before = now_ms() - ACTIVE_TURN_STALE_MS;
        let mut st = self
            .conn
            .prepare("SELECT session_id FROM active_turns WHERE heartbeat_at >= ?1")?;
        let rows = st.query_map(params![stale_before], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<HashSet<_>>>()?)
    }

    /// Claims the running-turn slot of `session_id`. `Ok(None)` means claimed;
    /// `Ok(Some(existing))` means another live turn owns the slot. Stale rows
    /// (crashed process) are replaced atomically under `BEGIN IMMEDIATE`.
    pub fn claim_active_turn(
        &self,
        session_id: &str,
        turn_id: &str,
        owner: &str,
    ) -> Result<Option<ActiveTurn>> {
        let tx = self.write_tx()?;
        let now = now_ms();
        let stale_before = now - ACTIVE_TURN_STALE_MS;
        let existing: Option<ActiveTurn> = tx
            .query_row(
                "SELECT session_id, turn_id, owner, started_at, heartbeat_at \
                 FROM active_turns WHERE session_id = ?1 AND heartbeat_at >= ?2",
                params![session_id, stale_before],
                |r| {
                    Ok(ActiveTurn {
                        session_id: r.get(0)?,
                        turn_id: r.get(1)?,
                        owner: r.get(2)?,
                        started_at: r.get(3)?,
                        heartbeat_at: r.get(4)?,
                    })
                },
            )
            .optional()?;
        if let Some(existing) = existing {
            if existing.turn_id == turn_id && existing.owner == owner {
                tx.commit()?;
                return Ok(None);
            }
            return Ok(Some(existing));
        }
        tx.execute(
            "INSERT INTO active_turns(session_id, turn_id, owner, started_at, heartbeat_at) \
             VALUES (?1, ?2, ?3, ?4, ?4) \
             ON CONFLICT(session_id) DO UPDATE SET \
               turn_id = excluded.turn_id, owner = excluded.owner, \
               started_at = excluded.started_at, heartbeat_at = excluded.heartbeat_at",
            params![session_id, turn_id, owner, now],
        )?;
        tx.commit()?;
        Ok(None)
    }

    /// Refreshes the lease heartbeat. Returns false when the row no longer
    /// belongs to this turn (released or taken over after going stale).
    pub fn touch_active_turn(&self, session_id: &str, turn_id: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE active_turns SET heartbeat_at = ?1 WHERE session_id = ?2 AND turn_id = ?3",
            params![now_ms(), session_id, turn_id],
        )?;
        Ok(changed > 0)
    }

    /// Removes the lease of `turn_id` (never another turn's row).
    pub fn release_active_turn(&self, session_id: &str, turn_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM active_turns WHERE session_id = ?1 AND turn_id = ?2",
            params![session_id, turn_id],
        )?;
        Ok(())
    }

    /// Removes every active-turn row of a deleted session immediately (the
    /// ON DELETE CASCADE also covers it, but delete_session may bypass FK in
    /// old databases).
    pub fn clear_active_turn(&self, session_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM active_turns WHERE session_id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    pub fn schema_version(&self) -> Result<i32> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn create_session(&self, title: &str, source: SessionSource) -> Result<Session> {
        let id = new_id();
        let ts = now_ms();
        self.conn.execute(
            "INSERT INTO sessions(id, title, source, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![id, title, source.as_str(), ts],
        )?;
        Ok(Session {
            id,
            title: title.to_string(),
            source,
            source_id: None,
            source_profile: None,
            model: None,
            provider: None,
            created_at: ts,
            updated_at: ts,
            archived: false,
        })
    }

    /// Returns the single session keyed by `(source, source_id, source_profile)`
    /// — unarchiving it if it was archived — or creates a fresh one. Used for
    /// dedicated singleton conversations such as the iOS Voice Mode session.
    pub fn ensure_tagged_session(
        &self,
        title: &str,
        source: SessionSource,
        source_id: &str,
        source_profile: &str,
    ) -> Result<(Session, bool)> {
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM sessions WHERE source = ?1 AND source_id = ?2 AND source_profile IS ?3",
                params![source.as_str(), source_id, source_profile],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            let ts = now_ms();
            self.conn.execute(
                "UPDATE sessions SET archived = 0, updated_at = ?1 WHERE id = ?2 AND archived != 0",
                params![ts, id],
            )?;
            if source_profile == "voice" {
                // Hide any old untagged legacy "Voz" duplicates sharing this singleton.
                self.archive_legacy_voice_duplicates(title, source, &id)?;
            }
            if let Some(s) = self.session(&id)? {
                return Ok((s, false));
            }
        }
        // Adopt a legacy untagged "Voz" session instead of creating duplicates.
        // When several legacy duplicates exist (created before the iOS app sent
        // `profile: "voice"`), keep the one with the most messages as the
        // canonical singleton and archive the rest so the chat list isn't
        // cluttered and the main history is preserved.
        if source_profile == "voice" {
            let mut st = self.conn.prepare(
                "SELECT s.id, (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id) AS cnt \
                 FROM sessions s \
                 WHERE s.source = ?1 AND s.source_id IS NULL AND s.source_profile IS NULL \
                   AND s.archived = 0 AND lower(trim(s.title)) = lower(trim(?2)) \
                 ORDER BY cnt DESC, s.updated_at DESC",
            )?;
            let candidates: Vec<String> = st
                .query_map(params![source.as_str(), title], |r| r.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            drop(st);
            if let Some(id) = candidates.first() {
                let ts = now_ms();
                self.conn.execute(
                    "UPDATE sessions SET source_id = ?1, source_profile = ?2, updated_at = ?3 WHERE id = ?4",
                    params![source_id, source_profile, ts, id],
                )?;
                for other in candidates.iter().skip(1) {
                    self.conn.execute(
                        "UPDATE sessions SET archived = 1 WHERE id = ?1",
                        params![other],
                    )?;
                }
                if let Some(s) = self.session(id)? {
                    return Ok((s, false));
                }
            }
        }
        let id = new_id();
        let ts = now_ms();
        self.conn.execute(
            "INSERT INTO sessions(id, title, source, source_id, source_profile, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![id, title, source.as_str(), source_id, source_profile, ts],
        )?;
        Ok((
            Session {
                id,
                title: title.to_string(),
                source,
                source_id: Some(source_id.to_string()),
                source_profile: Some(source_profile.to_string()),
                model: None,
                provider: None,
                created_at: ts,
                updated_at: ts,
                archived: false,
            },
            true,
        ))
    }

    /// Inserts a session that came from another system, or returns the id of
    /// the one already imported under the same (source, source_id, profile).
    /// This is what makes an interrupted import resumable and repeatable.
    fn archive_legacy_voice_duplicates(
        &self,
        title: &str,
        source: SessionSource,
        keep_id: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET archived = 1 \
             WHERE source = ?1 AND source_id IS NULL AND source_profile IS NULL \
               AND archived = 0 AND lower(trim(title)) = lower(trim(?2)) AND id != ?3",
            params![source.as_str(), title, keep_id],
        )?;
        Ok(())
    }

    pub fn upsert_imported(&self, s: &Session) -> Result<(String, bool)> {
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM sessions WHERE source = ?1 AND source_id = ?2 AND source_profile IS ?3",
                params![s.source.as_str(), s.source_id, s.source_profile],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok((id, false));
        }
        self.conn.execute(
            "INSERT INTO sessions(id, title, source, source_id, source_profile, model, provider, created_at, updated_at, archived) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                s.id,
                s.title,
                s.source.as_str(),
                s.source_id,
                s.source_profile,
                s.model,
                s.provider,
                s.created_at,
                s.updated_at,
                s.archived as i64
            ],
        )?;
        Ok((s.id.clone(), true))
    }

    pub fn session(&self, id: &str) -> Result<Option<Session>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, title, source, source_id, source_profile, model, provider, created_at, updated_at, archived FROM sessions WHERE id = ?1",
                params![id],
                row_to_session,
            )
            .optional()?)
    }

    /// The folder a session works in. `None`: never set (CLI, pre-v8 rows).
    pub fn workspace(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT workspace FROM sessions WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Points a session at a folder. Leaves `updated_at` alone: picking a
    /// folder is not a message, so the session keeps its place in the list.
    pub fn set_workspace(&self, id: &str, dir: &str) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE sessions SET workspace = ?1 WHERE id = ?2",
            params![dir, id],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// Distinct session folders, most recently used first.
    pub fn recent_workspaces(&self, limit: usize) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT workspace FROM sessions WHERE workspace IS NOT NULL AND workspace != '' GROUP BY workspace ORDER BY MAX(updated_at) DESC LIMIT ?1",
        )?;
        let rows = st.query_map(params![limit as i64], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Every session that has a folder, as `(id, folder)`.
    pub fn workspaces(&self) -> Result<std::collections::HashMap<String, String>> {
        let mut st = self
            .conn
            .prepare("SELECT id, workspace FROM sessions WHERE workspace IS NOT NULL")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_sessions(&self, limit: usize) -> Result<Vec<Session>> {
        let mut st = self.conn.prepare(
            "SELECT id, title, source, source_id, source_profile, model, provider, created_at, updated_at, archived FROM sessions ORDER BY updated_at DESC LIMIT ?1",
        )?;
        let rows = st.query_map(params![limit as i64], row_to_session)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Appends one message in its own transaction and bumps the session clock.
    pub fn append(&self, session_id: &str, m: &NewMessage) -> Result<i64> {
        let tx = self.write_tx()?;
        tx.execute(
            "INSERT INTO messages(session_id, role, content, tool_name, tool_calls, reasoning, token_count, created_at, raw) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                session_id,
                m.role.as_str(),
                m.content,
                m.tool_name,
                m.tool_calls.as_ref().map(|v| v.to_string()),
                m.reasoning,
                m.token_count,
                now_ms(),
                m.raw.as_ref().map(|v| v.to_string())
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now_ms(), session_id],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// The text of every user message of `session` (of every session with
    /// `None`): where a typed password is looked for before a scrub.
    pub fn user_texts(&self, session: Option<&str>) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT content FROM messages WHERE role = 'user' AND (?1 IS NULL OR session_id = ?1)",
        )?;
        let rows = st.query_map(params![session], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Passes every stored text of `session` (of every session with `None`)
    /// through `mask`: message content, tool calls, reasoning and raw, and
    /// the payload of the audit events. `mask` returns the new text, or
    /// `None` when nothing in it changes. With `apply` false only counts.
    ///
    /// Applied, the rows change in one transaction with `secure_delete` on,
    /// so the freed pages are zeroed; the search index follows its trigger
    /// and is then merged, which drops the old tokens; the WAL is folded
    /// back into the file. A password typed before the vault existed then
    /// stays nowhere on disk.
    pub fn rewrite_text(
        &self,
        session: Option<&str>,
        apply: bool,
        mask: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Rewritten> {
        type MsgRow = (i64, String, Option<String>, Option<String>, Option<String>);
        let rows: Vec<MsgRow> = {
            let mut st = self.conn.prepare(
                "SELECT id, content, tool_calls, reasoning, raw FROM messages
                 WHERE ?1 IS NULL OR session_id = ?1",
            )?;
            let it = st.query_map(params![session], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?;
            it.collect::<rusqlite::Result<_>>()?
        };
        let events: Vec<(i64, String)> = {
            let mut st = self
                .conn
                .prepare("SELECT id, payload FROM events WHERE ?1 IS NULL OR session_id = ?1")?;
            let it = st.query_map(params![session], |r| Ok((r.get(0)?, r.get(1)?)))?;
            it.collect::<rusqlite::Result<_>>()?
        };
        let opt = |v: &Option<String>| -> Option<Option<String>> {
            v.as_deref().and_then(mask).map(Some)
        };
        let mut out = Rewritten::default();
        let mut msg_updates = Vec::new();
        for (id, content, calls, reasoning, raw) in &rows {
            let c = mask(content);
            let (tc, re, rw) = (opt(calls), opt(reasoning), opt(raw));
            if c.is_none() && tc.is_none() && re.is_none() && rw.is_none() {
                continue;
            }
            out.messages += 1;
            msg_updates.push((
                *id,
                c.unwrap_or_else(|| content.clone()),
                tc.unwrap_or_else(|| calls.clone()),
                re.unwrap_or_else(|| reasoning.clone()),
                rw.unwrap_or_else(|| raw.clone()),
            ));
        }
        let ev_updates: Vec<(i64, String)> = events
            .iter()
            .filter_map(|(id, p)| mask(p).map(|m| (*id, m)))
            .collect();
        out.events = ev_updates.len();
        if !apply || (msg_updates.is_empty() && ev_updates.is_empty()) {
            return Ok(out);
        }
        self.conn.pragma_update(None, "secure_delete", "ON")?;
        let tx = self.write_tx()?;
        for (id, c, tc, re, rw) in &msg_updates {
            tx.execute(
                "UPDATE messages SET content = ?1, tool_calls = ?2, reasoning = ?3, raw = ?4 WHERE id = ?5",
                params![c, tc, re, rw, id],
            )?;
        }
        for (id, p) in &ev_updates {
            tx.execute(
                "UPDATE events SET payload = ?1 WHERE id = ?2",
                params![p, id],
            )?;
        }
        tx.execute(
            "INSERT INTO messages_fts(messages_fts) VALUES('optimize')",
            [],
        )?;
        tx.commit()?;
        let _ = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok(out)
    }

    /// Replaces each of `values` in the text of message `message_id` with
    /// `[redacted]` (the search index follows through its update trigger).
    /// For a password the person typed in a prompt once it is in the vault
    /// or used for a device: the prompt had kept it in clear text at rest
    /// and in search. True when the row changed.
    pub fn mask_in_message(
        &self,
        session_id: &str,
        message_id: i64,
        values: &[String],
    ) -> Result<bool> {
        let pairs: Vec<(String, String)> = values
            .iter()
            .map(|v| (v.clone(), "[redacted]".to_string()))
            .collect();
        self.replace_in_message(session_id, message_id, &pairs)
    }

    /// Takes one message out of the conversation; the row stays, as after a
    /// rewind.
    pub fn supersede_message(&self, session_id: &str, message_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET superseded = 1 WHERE session_id = ?1 AND id = ?2",
            params![session_id, message_id],
        )?;
        Ok(())
    }

    /// Like [`Store::mask_in_message`], each value replaced by its own text
    /// (a typed password by its label). Empty values are skipped.
    pub fn replace_in_message(
        &self,
        session_id: &str,
        message_id: i64,
        pairs: &[(String, String)],
    ) -> Result<bool> {
        let content: Option<String> = self
            .conn
            .query_row(
                "SELECT content FROM messages WHERE session_id = ?1 AND id = ?2",
                params![session_id, message_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(content) = content else {
            return Ok(false);
        };
        let masked = pairs
            .iter()
            .filter(|(v, _)| !v.trim().is_empty())
            .fold(content.clone(), |t, (v, with)| t.replace(v.as_str(), with));
        if masked == content {
            return Ok(false);
        }
        self.conn.execute(
            "UPDATE messages SET content = ?1 WHERE session_id = ?2 AND id = ?3",
            params![masked, session_id, message_id],
        )?;
        Ok(true)
    }

    /// Persist the desktop's delegation cards without adding anything to the
    /// model's messages or replacing other metadata on the answer.
    pub fn set_subagent_activity(
        &self,
        session_id: &str,
        message_id: i64,
        activity: &Value,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET raw = json_set(COALESCE(raw, '{}'), '$.subagent_activity', json(?1))
             WHERE session_id = ?2 AND id = ?3 AND role = 'assistant'",
            params![activity.to_string(), session_id, message_id],
        )?;
        Ok(())
    }

    pub fn messages(&self, session_id: &str, limit: usize, offset: usize) -> Result<Vec<Message>> {
        let mut st = self.conn.prepare(
            "SELECT id, session_id, role, content, tool_name, tool_calls, reasoning, token_count, created_at, raw FROM messages WHERE session_id = ?1 AND superseded = 0 ORDER BY id LIMIT ?2 OFFSET ?3",
        )?;
        let rows = st.query_map(
            params![session_id, limit as i64, offset as i64],
            row_to_message,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The newest `limit` messages, oldest first: what a turn replays.
    pub fn recent_messages(&self, session_id: &str, limit: usize) -> Result<Vec<Message>> {
        let mut st = self.conn.prepare(
            "SELECT * FROM (SELECT id, session_id, role, content, tool_name, tool_calls, reasoning, token_count, created_at, raw FROM messages WHERE session_id = ?1 AND superseded = 0 ORDER BY id DESC LIMIT ?2) ORDER BY id",
        )?;
        let rows = st.query_map(params![session_id, limit as i64], row_to_message)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// What a turn replays, oldest first: every row from the `window`-th most
    /// recent user message on (tool calls and results ride free), plus the
    /// newest compaction summary when it is older than that, so a summary
    /// never falls out of the window. Synthetic user rows (summaries, hook
    /// and tool context, subagent reports) are not messages and do not count.
    pub fn history_rows(&self, session_id: &str, window: usize) -> Result<Vec<Message>> {
        // CASE, not OR: SQLite may evaluate both sides of an OR, and json_each
        // on a malformed `raw` would fail the whole query.
        let start: i64 = self
            .conn
            .query_row(
                "SELECT id FROM messages WHERE session_id = ?1 AND superseded = 0 AND role = 'user'
                 AND CASE WHEN raw IS NULL OR NOT json_valid(raw) THEN 1 ELSE NOT EXISTS (
                     SELECT 1 FROM json_each(raw) WHERE key IN
                     ('summary', 'hook_context', 'hook_stop', 'tool_context', 'subagents_joined', 'dynamic_reminder',
                      'cut_resume', 'malformed_resume', 'acp_reanchor', 'monitor', 'nudge')) END
                 ORDER BY id DESC LIMIT 1 OFFSET ?2",
                params![session_id, window.saturating_sub(1) as i64],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let mut st = self.conn.prepare(
            "SELECT id, session_id, role, content, tool_name, tool_calls, reasoning, token_count, created_at, raw FROM messages
             WHERE session_id = ?1 AND superseded = 0 AND (id >= ?2 OR id = (
                 SELECT id FROM messages WHERE session_id = ?1 AND superseded = 0
                 AND CASE WHEN raw IS NULL OR NOT json_valid(raw) THEN 0
                     ELSE json_type(raw, '$.summary.start_id') IS NOT NULL END
                 ORDER BY id DESC LIMIT 1))
             ORDER BY id",
        )?;
        let rows = st.query_map(params![session_id, start], row_to_message)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn message_count(&self, session_id: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1 AND superseded = 0",
            params![session_id],
            |r| r.get(0),
        )?)
    }

    /// PRAGMA integrity_check, run at startup and after a restore.
    pub fn integrity_ok(&self) -> Result<bool> {
        let v: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        Ok(v == "ok")
    }

    /// Consistent copy through SQLite backup API, never a raw file copy of a
    /// live WAL database.
    pub fn backup_to(&self, path: impl AsRef<Path>) -> Result<()> {
        let mut dst = Connection::open(path)?;
        let backup = rusqlite::backup::Backup::new(&self.conn, &mut dst)?;
        backup.run_to_completion(64, std::time::Duration::from_millis(20), None)?;
        Ok(())
    }
}

pub(crate) fn row_to_session(r: &rusqlite::Row) -> rusqlite::Result<Session> {
    let src: String = r.get(2)?;
    Ok(Session {
        id: r.get(0)?,
        title: r.get(1)?,
        source: SessionSource::parse(&src).unwrap_or(SessionSource::Native),
        source_id: r.get(3)?,
        source_profile: r.get(4)?,
        model: r.get(5)?,
        provider: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
        archived: r.get::<_, i64>(9)? != 0,
    })
}

pub(crate) fn row_to_message(r: &rusqlite::Row) -> rusqlite::Result<Message> {
    let role: String = r.get(2)?;
    let tool_calls: Option<String> = r.get(5)?;
    let raw: Option<String> = r.get(9)?;
    Ok(Message {
        id: r.get(0)?,
        session_id: r.get(1)?,
        role: Role::parse(&role).unwrap_or(Role::User),
        content: r.get(3)?,
        tool_name: r.get(4)?,
        tool_calls: tool_calls.and_then(|s| serde_json::from_str(&s).ok()),
        reasoning: r.get(6)?,
        token_count: r.get(7)?,
        created_at: r.get(8)?,
        raw: raw.and_then(|s| serde_json::from_str(&s).ok()),
    })
}

/// Random-enough id without a uuid dependency: two hashes of the clock. Not
/// time-ordered; ordering is the rowid.
pub(crate) fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    let a = h.finish();
    format!("{:016x}{:016x}", a, a.rotate_left(17))
}

fn is_locked(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(f, _)
            if f.code == rusqlite::ErrorCode::DatabaseBusy
                || f.code == rusqlite::ErrorCode::DatabaseLocked
    )
}

#[cfg(test)]
mod voice_session_tests {
    use super::*;

    #[test]
    fn ensure_tagged_session_is_singleton_and_unarchives() {
        let store = Store::open_in_memory().unwrap();
        let (first, created1) = store
            .ensure_tagged_session("Voz", SessionSource::Native, "ios-voice", "voice")
            .unwrap();
        assert!(created1);
        assert_eq!(first.source_profile.as_deref(), Some("voice"));

        let (second, created2) = store
            .ensure_tagged_session("Voz", SessionSource::Native, "ios-voice", "voice")
            .unwrap();
        assert!(!created2);
        assert_eq!(first.id, second.id);

        store.set_archived(&first.id, true).unwrap();
        assert!(store.session(&first.id).unwrap().unwrap().archived);

        let (third, created3) = store
            .ensure_tagged_session("Voz", SessionSource::Native, "ios-voice", "voice")
            .unwrap();
        assert!(!created3);
        assert_eq!(first.id, third.id);
        assert!(!third.archived);
    }

    #[test]
    fn ensure_tagged_session_adopts_legacy_voice_session() {
        let store = Store::open_in_memory().unwrap();
        let legacy = store.create_session("Voz", SessionSource::Native).unwrap();
        assert!(legacy.source_id.is_none());
        assert!(legacy.source_profile.is_none());

        let (adopted, created) = store
            .ensure_tagged_session("Voz", SessionSource::Native, "ios-voice", "voice")
            .unwrap();
        assert!(!created);
        assert_eq!(adopted.id, legacy.id);
        assert_eq!(adopted.source_id.as_deref(), Some("ios-voice"));
        assert_eq!(adopted.source_profile.as_deref(), Some("voice"));

        let (again, created2) = store
            .ensure_tagged_session("Voz", SessionSource::Native, "ios-voice", "voice")
            .unwrap();
        assert!(!created2);
        assert_eq!(again.id, legacy.id);
    }

    #[test]
    fn ensure_tagged_session_merges_legacy_duplicates_into_richest_and_archives_rest() {
        let store = Store::open_in_memory().unwrap();
        let old = store.create_session("Voz", SessionSource::Native).unwrap();
        store
            .append(&old.id, &NewMessage::new(Role::User, "comando antigo"))
            .unwrap();
        store
            .append(
                &old.id,
                &NewMessage::new(Role::Assistant, "resposta antiga"),
            )
            .unwrap();
        let dup = store.create_session("Voz", SessionSource::Native).unwrap();
        store
            .append(&dup.id, &NewMessage::new(Role::User, "duplicada"))
            .unwrap();

        let (adopted, created) = store
            .ensure_tagged_session("Voz", SessionSource::Native, "ios-voice", "voice")
            .unwrap();
        assert!(!created);
        assert_eq!(
            adopted.id, old.id,
            "deve preservar a sessão com mais histórico"
        );
        let room = store.session(&dup.id).unwrap().unwrap();
        assert!(room.archived, "duplicata legada deve ser arquivada");
        let archived_count: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE title = 'Voz' AND archived = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(archived_count, 1, "apenas uma Voz ativa");
    }
}

#[cfg(test)]
mod active_turn_tests {
    use super::*;

    #[test]
    fn claim_is_exclusive_release_frees_and_touch_keeps_lease() {
        let store = Store::open_in_memory().unwrap();
        let s = store.create_session("Chat", SessionSource::Native).unwrap();
        assert!(store.active_turn(&s.id).unwrap().is_none());

        // Primeiro turno (celular) ocupa a sessão.
        assert!(store
            .claim_active_turn(&s.id, "turn-mobile", "mobile")
            .unwrap()
            .is_none());
        let active = store.active_turn(&s.id).unwrap().unwrap();
        assert_eq!(active.owner, "mobile");
        assert_eq!(active.turn_id, "turn-mobile");
        assert!(store.active_turn_ids().unwrap().contains(&s.id));

        // O PC não pode iniciar outro turno enquanto o celular roda.
        let busy = store
            .claim_active_turn(&s.id, "turn-desktop", "desktop")
            .unwrap()
            .expect("deve retornar o turno ativo");
        assert_eq!(busy.owner, "mobile");

        // Reivindicar o próprio turno é idempotente.
        assert!(store
            .claim_active_turn(&s.id, "turn-mobile", "mobile")
            .unwrap()
            .is_none());
        assert!(store.touch_active_turn(&s.id, "turn-mobile").unwrap());
        // Outro turno não renova nem libera o lease alheio.
        assert!(!store.touch_active_turn(&s.id, "turn-desktop").unwrap());
        store.release_active_turn(&s.id, "turn-desktop").unwrap();
        assert_eq!(store.active_turn(&s.id).unwrap().unwrap().owner, "mobile");

        store.release_active_turn(&s.id, "turn-mobile").unwrap();
        assert!(store.active_turn(&s.id).unwrap().is_none());
        assert!(!store.active_turn_ids().unwrap().contains(&s.id));

        // Depois de liberado, o PC consegue iniciar.
        assert!(store
            .claim_active_turn(&s.id, "turn-desktop", "desktop")
            .unwrap()
            .is_none());
    }

    #[test]
    fn stale_active_turn_from_crashed_process_is_reclaimed() {
        let store = Store::open_in_memory().unwrap();
        let s = store.create_session("Chat", SessionSource::Native).unwrap();
        assert!(store
            .claim_active_turn(&s.id, "dead-turn", "mobile")
            .unwrap()
            .is_none());
        let stale = now_ms() - ACTIVE_TURN_STALE_MS - 1_000;
        store
            .conn()
            .execute(
                "UPDATE active_turns SET heartbeat_at = ?1 WHERE session_id = ?2",
                params![stale, s.id],
            )
            .unwrap();
        assert!(store.active_turn(&s.id).unwrap().is_none());
        assert!(!store.active_turn_ids().unwrap().contains(&s.id));
        assert!(store
            .claim_active_turn(&s.id, "fresh-turn", "desktop")
            .unwrap()
            .is_none());
        assert_eq!(
            store.active_turn(&s.id).unwrap().unwrap().turn_id,
            "fresh-turn"
        );
    }

    #[test]
    fn deleting_session_drops_active_turn_lease() {
        let store = Store::open_in_memory().unwrap();
        let s = store.create_session("Chat", SessionSource::Native).unwrap();
        assert!(store
            .claim_active_turn(&s.id, "t1", "desktop")
            .unwrap()
            .is_none());
        store.delete_session(&s.id).unwrap();
        assert!(store.active_turn_ids().unwrap().is_empty());
    }
}
