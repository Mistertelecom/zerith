//! Living memory pages (Mental Models), inspired by Hindsight's Mental Models / Pages.
//!
//! A page is a synthesized Markdown summary of a scope (`user:local/perfil`,
//! `project:<path>/arquitetura`, or topic-filtered via `source_query`). Reading
//! pages at turn start is an O(1) SQLite query — zero search or LLM cost — and
//! writing/updating facts marks pages in that scope `dirty = 1` for refresh.

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use zerith_sessions::migrations::now_ms;

use crate::backend::{Fact, FactKind, MemoryBackend, MemoryError, Result, Scope};
use crate::sqlite::SqliteMemory;

const PAGE_MAX_CHARS: usize = 1800;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryPage {
    pub id: i64,
    pub scope: String,
    pub slug: String,
    pub title: String,
    pub source_query: String,
    pub content: String,
    pub updated_at: i64,
    pub last_fact_id: i64,
    pub dirty: bool,
}

fn row_to_page(r: &rusqlite::Row) -> rusqlite::Result<MemoryPage> {
    let dirty: i64 = r.get(8)?;
    Ok(MemoryPage {
        id: r.get(0)?,
        scope: r.get(1)?,
        slug: r.get(2)?,
        title: r.get(3)?,
        source_query: r.get(4)?,
        content: r.get(5)?,
        updated_at: r.get(6)?,
        last_fact_id: r.get(7)?,
        dirty: dirty != 0,
    })
}

const PAGE_COLS: &str =
    "id, scope, slug, title, source_query, content, updated_at, last_fact_id, dirty";

fn normalize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let folded = crate::trigram::fold_latin(ch.to_ascii_lowercase());
        if folded.is_ascii_alphanumeric() {
            out.push(folded);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn kind_heading(kind: FactKind) -> &'static str {
    match kind {
        FactKind::Instruction => "Instruções",
        FactKind::Preference => "Preferências",
        FactKind::Decision => "Decisões",
        FactKind::Project => "Projeto",
        FactKind::Entity => "Entidades & Infra",
        FactKind::Fact => "Fatos",
    }
}

fn synthesize_markdown(facts: &[Fact], max_chars: usize) -> String {
    if facts.is_empty() {
        return String::new();
    }
    let order = [
        FactKind::Instruction,
        FactKind::Preference,
        FactKind::Decision,
        FactKind::Project,
        FactKind::Entity,
        FactKind::Fact,
    ];
    let mut out = String::new();
    for kind in order {
        let matching: Vec<&Fact> = facts.iter().filter(|f| f.kind == kind).collect();
        if matching.is_empty() {
            continue;
        }
        let header = format!("### {}\n", kind_heading(kind));
        if out.chars().count() + header.chars().count() + 16 > max_chars {
            break;
        }
        let mut section = header;
        let mut added = 0;
        for f in matching {
            let line = if f.proof_count > 1 {
                format!("- {} ({}x)\n", f.text.trim(), f.proof_count)
            } else {
                format!("- {}\n", f.text.trim())
            };
            if out.chars().count() + section.chars().count() + line.chars().count() > max_chars {
                break;
            }
            section.push_str(&line);
            added += 1;
        }
        if added > 0 {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&section);
        }
    }
    out.trim().to_string()
}

impl SqliteMemory {
    /// Lists living memory pages matching `scope` (`*` lists all scopes).
    pub fn list_pages(&self, scope: &Scope) -> Result<Vec<MemoryPage>> {
        let sql = format!(
            "SELECT {PAGE_COLS} FROM memory_pages
             WHERE (?1 = '*' OR instr('|' || ?1 || '|', '|' || scope || '|') > 0)
             ORDER BY scope, slug"
        );
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map(params![scope.as_str()], row_to_page)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn get_page(&self, scope: &str, slug: &str) -> Result<Option<MemoryPage>> {
        let slug = normalize_slug(slug);
        if slug.is_empty() {
            return Ok(None);
        }
        let sql = format!("SELECT {PAGE_COLS} FROM memory_pages WHERE scope = ?1 AND slug = ?2");
        Ok(self
            .conn
            .query_row(&sql, params![scope.trim(), slug], row_to_page)
            .optional()?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_page(
        &self,
        scope: &str,
        slug: &str,
        title: &str,
        source_query: &str,
        content: &str,
        last_fact_id: i64,
        dirty: bool,
    ) -> Result<MemoryPage> {
        let scope = scope.trim();
        let slug = normalize_slug(slug);
        let title = title.trim();
        if scope.is_empty() || scope == "*" || slug.is_empty() || title.is_empty() {
            return Err(MemoryError::Empty);
        }
        if zerith_security::mentions_secret(content) {
            return Err(MemoryError::Secret);
        }
        let ts = now_ms();
        self.conn.execute(
            "INSERT INTO memory_pages(scope, slug, title, source_query, content, updated_at, last_fact_id, dirty)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(scope, slug) DO UPDATE SET
                 title = excluded.title,
                 source_query = excluded.source_query,
                 content = excluded.content,
                 updated_at = excluded.updated_at,
                 last_fact_id = excluded.last_fact_id,
                 dirty = excluded.dirty",
            params![
                scope,
                slug,
                title,
                source_query.trim(),
                content.trim(),
                ts,
                last_fact_id,
                i64::from(dirty)
            ],
        )?;
        self.get_page(scope, &slug)?.ok_or(MemoryError::Empty)
    }

    pub fn delete_page(&self, id: i64) -> Result<()> {
        let n = self
            .conn
            .execute("DELETE FROM memory_pages WHERE id = ?1", params![id])?;
        if n == 0 {
            return Err(MemoryError::NotFound(id));
        }
        Ok(())
    }

    /// Marks every living page belonging to `scope` as stale (`dirty = 1`).
    pub fn mark_pages_dirty(&self, scope: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE memory_pages SET dirty = 1 WHERE scope = ?1 AND dirty = 0",
            params![scope],
        )?)
    }

    /// Deterministically synthesizes (or refreshes) a living memory page from
    /// active facts in `scope` with zero LLM latency. When `source_query` is
    /// non-empty, ranks facts using hybrid `recall`; otherwise groups top active
    /// facts by `FactKind`.
    pub fn refresh_page_deterministic(
        &self,
        scope: &str,
        slug: &str,
        title: &str,
        source_query: &str,
    ) -> Result<MemoryPage> {
        let scope_obj = Scope(scope.trim().to_string());
        let q = source_query.trim();
        let facts = if q.is_empty() {
            let mut list = self.list(&scope_obj, 60)?;
            // Prioritize confirmed and higher-proof facts.
            list.sort_by(|a, b| {
                (b.confidence == crate::Confidence::Confirmed)
                    .cmp(&(a.confidence == crate::Confidence::Confirmed))
                    .then_with(|| b.proof_count.cmp(&a.proof_count))
                    .then_with(|| b.updated_at.cmp(&a.updated_at))
            });
            list
        } else {
            self.recall(&scope_obj, q, 25)?
                .into_iter()
                .map(|h| h.fact)
                .collect()
        };
        let max_id = facts.iter().map(|f| f.id).max().unwrap_or(0);
        let body = synthesize_markdown(&facts, PAGE_MAX_CHARS);
        self.upsert_page(scope, slug, title, q, &body, max_id, false)
    }

    /// Ensures a default `"perfil"` page exists for the user component of
    /// `scope` when at least 3 active facts are stored and no page exists yet.
    pub fn ensure_default_pages(&self, scope: &Scope) -> Result<Vec<MemoryPage>> {
        let user_scope = scope.rsplit_user_or_first();
        if !user_scope.is_empty()
            && user_scope != "*"
            && self.get_page(user_scope, "perfil")?.is_none()
        {
            let count = self.list(&Scope(user_scope.to_string()), 5)?.len();
            if count >= 3 {
                let _ =
                    self.refresh_page_deterministic(user_scope, "perfil", "Perfil do usuário", "");
            }
        }
        self.list_pages(scope)
    }

    /// Refreshes every `dirty = 1` living page visible in `scope` using
    /// deterministic synthesis (zero LLM latency).
    pub fn refresh_dirty_pages(&self, scope: &Scope) -> Result<usize> {
        let dirty: Vec<(String, String, String, String)> = {
            let mut st = self.conn.prepare(
                "SELECT scope, slug, title, source_query FROM memory_pages
                 WHERE dirty = 1
                   AND (?1 = '*' OR instr('|' || ?1 || '|', '|' || scope || '|') > 0)",
            )?;
            let it = st.query_map(params![scope.as_str()], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
            it.collect::<rusqlite::Result<_>>()?
        };
        let mut refreshed = 0usize;
        for (p_scope, slug, title, source_query) in dirty {
            if self
                .refresh_page_deterministic(&p_scope, &slug, &title, &source_query)
                .is_ok()
            {
                refreshed += 1;
            }
        }
        Ok(refreshed)
    }

    /// Ensures a deterministic entity/client dossier page (`client-<slug>`) in
    /// `user_scope` once at least 3 active facts match `entity`.
    pub fn ensure_entity_page(&self, user_scope: &str, entity: &str) -> Result<Option<MemoryPage>> {
        let name = entity.trim();
        let norm = normalize_slug(name);
        if user_scope.trim().is_empty() || user_scope == "*" || norm.len() < 3 {
            return Ok(None);
        }
        let slug = format!("client-{norm}");
        if let Some(existing) = self.get_page(user_scope, &slug)? {
            if !existing.dirty {
                return Ok(Some(existing));
            }
        }
        let matches = self.recall(&Scope(user_scope.to_string()), name, 25)?;
        let exact_count = matches
            .iter()
            .filter(|h| h.fact.text.to_lowercase().contains(&name.to_lowercase()))
            .count();
        if exact_count < 3 {
            return Ok(None);
        }
        let title = format!("Ficha: {name}");
        Ok(Some(self.refresh_page_deterministic(
            user_scope, &slug, &title, name,
        )?))
    }
}

impl Scope {
    fn rsplit_user_or_first(&self) -> &str {
        self.0.rsplit(crate::SEP).next().unwrap_or(self.0.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Confidence;

    #[test]
    fn pages_crud_dirty_tracking_and_deterministic_refresh() {
        let mem = SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("local");
        mem.remember(
            &s,
            FactKind::Instruction,
            "Sempre rodar testes antes de entregar",
            Confidence::Confirmed,
            None,
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Preference,
            "Prefere respostas diretas em PT-BR",
            Confidence::Confirmed,
            None,
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Entity,
            "OLT Huawei MA5800 em 10.77.1.2",
            Confidence::Confirmed,
            None,
        )
        .unwrap();

        let page = mem
            .refresh_page_deterministic("user:local", "perfil", "Perfil do usuário", "")
            .unwrap();
        assert!(!page.dirty);
        assert!(page.content.contains("### Instruções"));
        assert!(page.content.contains("Huawei MA5800"));

        // Storing a new fact marks existing pages in that scope dirty.
        mem.remember(
            &s,
            FactKind::Fact,
            "Usa Windows com Rust",
            Confidence::Confirmed,
            None,
        )
        .unwrap();
        let reloaded = mem.get_page("user:local", "perfil").unwrap().unwrap();
        assert!(reloaded.dirty);

        // Secrets are rejected in page content.
        let secret = mem.upsert_page(
            "user:local",
            "segredo",
            "Segredo",
            "",
            "token sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            0,
            false,
        );
        assert!(matches!(secret, Err(MemoryError::Secret)));
    }

    #[test]
    fn refresh_dirty_pages_and_ensure_entity_page_work() {
        let mem = SqliteMemory::open_in_memory().unwrap();
        let s = Scope::user("local");
        mem.remember(
            &s,
            FactKind::Entity,
            "Amauri usa OLT Parks CGP.30-2 em 10.27.30.2",
            Confidence::Inferred,
            None,
        )
        .unwrap();
        mem.remember(
            &s,
            FactKind::Entity,
            "Amauri acesso via túnel SSH 192.0.2.10:9090",
            Confidence::Inferred,
            None,
        )
        .unwrap();
        // Only 2 facts: no client page yet.
        assert!(mem
            .ensure_entity_page("user:local", "amauri")
            .unwrap()
            .is_none());

        mem.remember(
            &s,
            FactKind::Entity,
            "Amauri PON gpon2/1 usa VLAN 401",
            Confidence::Inferred,
            None,
        )
        .unwrap();
        let page = mem
            .ensure_entity_page("user:local", "amauri")
            .unwrap()
            .expect("client page should be created at 3+ facts");
        assert_eq!(page.slug, "client-amauri");
        assert!(!page.dirty);
        assert!(page.content.contains("10.27.30.2"));

        // Adding another fact marks it dirty; refresh_dirty_pages clears it.
        mem.remember(
            &s,
            FactKind::Entity,
            "Amauri telnet reinicia apos copy run start",
            Confidence::Inferred,
            None,
        )
        .unwrap();
        assert!(
            mem.get_page("user:local", "client-amauri")
                .unwrap()
                .unwrap()
                .dirty
        );
        assert_eq!(mem.refresh_dirty_pages(&s).unwrap(), 1);
        let refreshed = mem
            .get_page("user:local", "client-amauri")
            .unwrap()
            .unwrap();
        assert!(!refreshed.dirty);
        assert!(refreshed.content.contains("copy run start"));
    }
}
