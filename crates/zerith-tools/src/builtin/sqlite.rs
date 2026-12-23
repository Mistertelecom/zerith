//! `read_file` on a SQLite database: its tables and columns, or the rows of
//! one query. Always read-only.

use std::path::Path;
use std::time::Duration;

use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;
use rusqlite::{Batch, Connection, OpenFlags};
use serde_json::Value;

use crate::{Exec, Result, ToolError};

/// The first bytes of every SQLite 3 file.
pub(super) const MAGIC: &[u8] = b"SQLite format 3\0";
const ROWS: usize = 100;
const MAX_ROWS: usize = 2000;
/// One long cell (a JSON payload, a message) must not hide the other rows.
const CELL_CHARS: usize = 500;

fn failed(e: rusqlite::Error) -> ToolError {
    ToolError::Failed(format!("sqlite: {e}"))
}

pub(super) fn read(path: &Path, args: &Value, exec: &Exec<'_>, cap: usize) -> Result<String> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(failed)?;
    // `ATTACH` would open a file whose path nobody checked.
    db.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0);
    db.busy_timeout(Duration::from_secs(3)).map_err(failed)?;
    db.pragma_update(None, "query_only", true).map_err(failed)?;

    let Some(sql) = args["sql"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(format!(
            "[banco SQLite; consulte com `sql`, somente leitura]\n{}",
            schema(&db, None, cap)?
        ));
    };
    let limit = args["limit"]
        .as_u64()
        .map_or(ROWS, |n| n as usize)
        .clamp(1, MAX_ROWS);
    // A cancel or the deadline stops a query that scans a huge table.
    let done = std::sync::atomic::AtomicBool::new(false);
    let stop = db.get_interrupt_handle();
    std::thread::scope(|s| {
        let watch = s.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                if exec.check().is_err() {
                    stop.interrupt();
                }
                std::thread::park_timeout(Duration::from_millis(100));
            }
        });
        let out = rows(&db, sql, limit, cap);
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        watch.thread().unpark();
        out
    })
    .map_err(|e| {
        if let Err(stopped) = exec.check() {
            return stopped;
        }
        let msg = e.to_string();
        // A guessed name: the real ones save the next try.
        let hint = if msg.contains("no such column") || msg.contains("no such table") {
            schema(&db, Some(sql), 6000).unwrap_or_default()
        } else {
            String::new()
        };
        ToolError::Failed(format!("sqlite: {msg}\n{hint}").trim_end().to_string())
    })
}

/// `name(column type, ...)` per table and view; with `sql`, only those it
/// names, or all of them when it names none.
fn schema(db: &Connection, sql: Option<&str>, cap: usize) -> Result<String> {
    let mut st = db
        .prepare(
            "SELECT name, type FROM sqlite_master
             WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .map_err(failed)?;
    let all = st
        .query_map([], |r| {
            let (name, kind): (String, String) = (r.get(0)?, r.get(1)?);
            // One at a time: a virtual table of an extension that is not
            // here (`vec0`) fails, and must not take the others with it.
            let columns = db
                .query_row(
                    "SELECT group_concat(trim(name || ' ' || type), ', ')
                     FROM pragma_table_info(?1)",
                    [&name],
                    |c| c.get(0),
                )
                .unwrap_or_else(|_| "?".to_string());
            Ok((name, kind, columns))
        })
        .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
        .map_err(failed)?;
    let named: Vec<_> = sql.map_or_else(Vec::new, |sql| {
        let words: std::collections::HashSet<_> = sql
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map(str::to_lowercase)
            .collect();
        all.iter()
            .filter(|t| words.contains(&t.0.to_lowercase()))
            .collect()
    });
    let shown = if named.is_empty() {
        all.iter().collect()
    } else {
        named
    };
    let mut out = String::new();
    for (i, (name, kind, columns)) in shown.iter().enumerate() {
        if out.len() >= cap {
            out.push_str(&format!("[+{} tabelas]\n", shown.len() - i));
            break;
        }
        let view = if kind == "view" { " [view]" } else { "" };
        out.push_str(&format!("{name}({columns}){view}\n"));
    }
    Ok(out)
}

fn rows(db: &Connection, sql: &str, limit: usize, cap: usize) -> rusqlite::Result<String> {
    let mut all = Batch::new(db, sql);
    let Some(mut st) = all.next()? else {
        return Ok("[consulta vazia]\n".into());
    };
    // `prepare` drops whatever follows the first one without a word.
    if !matches!(all.next(), Ok(None)) {
        return Err(rusqlite::Error::MultipleStatement);
    }
    let n = st.column_count();
    let mut out = st.column_names().join(" | ");
    out.push('\n');
    let mut rows = st.query([])?;
    let mut shown = 0;
    while let Some(row) = rows.next()? {
        if shown == limit || out.len() >= cap {
            out.push_str(&format!(
                "[há mais linhas: {shown} mostradas; some/agrupe na consulta ou use `limit`]\n"
            ));
            return Ok(out);
        }
        for i in 0..n {
            if i > 0 {
                out.push_str(" | ");
            }
            match row.get_ref(i)? {
                ValueRef::Null => out.push_str("NULL"),
                ValueRef::Integer(v) => out.push_str(&v.to_string()),
                ValueRef::Real(v) => out.push_str(&v.to_string()),
                ValueRef::Blob(b) => out.push_str(&format!("[blob {} bytes]", b.len())),
                ValueRef::Text(t) => {
                    let t = String::from_utf8_lossy(t);
                    let long = t.chars().nth(CELL_CHARS).is_some();
                    for c in t.chars().take(CELL_CHARS) {
                        match c {
                            '\n' => out.push_str("\\n"),
                            '\r' => {}
                            c => out.push(c),
                        }
                    }
                    if long {
                        out.push_str(&format!("…[{} caracteres]", t.chars().count()));
                    }
                }
            }
        }
        out.push('\n');
        shown += 1;
    }
    out.push_str(&format!("[{shown} linha(s)]\n"));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CallCtx, Registry};
    use serde_json::json;

    #[test]
    fn a_database_is_read_and_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let db = Connection::open(dir.path().join("rede.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE onu(id INTEGER, serial TEXT, rx REAL);
             CREATE TABLE nota(texto TEXT);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 150)
             INSERT INTO onu SELECT i, 'SN' || i, -20.5 FROM n;",
        )
        .unwrap();
        db.execute("INSERT INTO nota VALUES (?1)", ["é\n".repeat(400)])
            .unwrap();
        // A table of an extension this build does not have.
        db.execute_batch(
            "PRAGMA writable_schema = 1;
             INSERT INTO sqlite_master VALUES
               ('table', 'vetor', 'vetor', 0, 'CREATE VIRTUAL TABLE vetor USING vec0(x)');",
        )
        .unwrap();
        drop(db);
        std::fs::write(dir.path().join("outro.db"), b"").unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            dir.path(),
        );
        let ctx = CallCtx {
            workspace: dir.path(),
            policy: &policy,
            memory: None,
            scope: None,
        };
        let ask = |sql: Option<&str>| {
            let mut args = json!({"path": "rede.db"});
            if let Some(s) = sql {
                args["sql"] = json!(s);
            }
            Registry::new()
                .call("read_file", &args, &ctx)
                .map_err(|e| e.to_string())
        };

        let tables = ask(None).unwrap();
        assert!(
            tables.contains("onu(id INTEGER, serial TEXT, rx REAL)") && tables.contains("vetor(?)"),
            "{tables}"
        );
        let got = ask(Some("SELECT id, serial, rx, NULL FROM onu WHERE id < 3")).unwrap();
        assert!(
            got.contains("1 | SN1 | -20.5 | NULL\n2 | SN2 | -20.5 | NULL\n[2 linha(s)]"),
            "{got}"
        );
        assert!(ask(Some("SELECT * FROM onu"))
            .unwrap()
            .contains("[há mais linhas: 100 mostradas"));
        let long = ask(Some("SELECT texto FROM nota")).unwrap();
        assert!(long.contains("é\\né") && long.contains("…[800 caracteres]"));

        // A wrong name answers with the right ones, of that table only.
        let err = ask(Some("SELECT sinal FROM onu")).unwrap_err();
        assert!(
            err.contains("no such column") && err.contains("serial TEXT") && !err.contains("nota("),
            "{err}"
        );
        for sql in [
            "DELETE FROM onu",
            "DROP TABLE onu",
            "PRAGMA query_only = 0; DELETE FROM onu",
            "ATTACH 'outro.db' AS o",
            "SELECT 1; SELECT 2",
        ] {
            assert!(ask(Some(sql)).is_err(), "{sql}");
        }
        assert!(ask(Some("SELECT count(*) FROM onu; -- fim"))
            .unwrap()
            .contains("150"));
    }
}
