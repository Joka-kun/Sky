use crate::types::{CheckResult, Receipt, SkyError, SkyResult};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

fn map_db(op: &str, e: rusqlite::Error) -> SkyError {
    SkyError::Store(format!("sqlite {op}: {e}"))
}

static POOL: OnceLock<Mutex<HashMap<PathBuf, Connection>>> = OnceLock::new();

// Release SQLite handles before removing temporary databases on Windows.
pub fn close_store(db_path: &Path) {
    if let Some(pool) = POOL.get()
        && let Ok(mut guard) = pool.lock()
    {
        guard.remove(db_path);
    }
}

fn with_store<T, F>(db_path: &Path, f: F) -> SkyResult<T>
where
    F: FnOnce(&Connection) -> SkyResult<T>,
{
    let pool = POOL.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = pool
        .lock()
        .map_err(|_| SkyError::Store("sqlite pool lock poisoned".into()))?;
    let key = db_path.to_path_buf();
    if !guard.contains_key(&key) {
        let conn = open_store_fresh(db_path)?;
        guard.insert(key.clone(), conn);
    }
    let conn = guard.get(&key).expect("connection just inserted");
    f(conn)
}

fn open_store_fresh(db_path: &Path) -> SkyResult<Connection> {
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| SkyError::Store(format!("mkdir '{}': {e}", parent.display())))?;
    }
    let conn = Connection::open(db_path).map_err(|e| map_db("open", e))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| map_db("busy_timeout", e))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA temp_store = MEMORY;
         CREATE TABLE IF NOT EXISTS runs (
             project TEXT NOT NULL,
             request_id TEXT NOT NULL,
             state TEXT NOT NULL,
             receipt_json TEXT NOT NULL,
             updated_at_ns INTEGER NOT NULL,
             PRIMARY KEY (project, request_id)
         );
         CREATE TABLE IF NOT EXISTS check_cache (
             cache_key TEXT PRIMARY KEY,
             result_json TEXT NOT NULL,
             updated_at_ns INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS task_cache (
             cache_key TEXT PRIMARY KEY,
             receipt_json TEXT NOT NULL,
             updated_at_ns INTEGER NOT NULL
         );",
    )
    .map_err(|e| map_db("init", e))?;
    Ok(conn)
}

pub fn init_store(db_path: &Path) -> SkyResult<()> {
    with_store(db_path, |_| Ok(()))
}

/// Admission and early cancellation race on the same unique key. Neither
/// may replace a receipt which has already reached a terminal state.
pub fn insert_receipt(db_path: &Path, receipt: &Receipt) -> SkyResult<bool> {
    let encoded = serde_json::to_string(receipt).map_err(|e| SkyError::Json(e.to_string()))?;
    with_store(db_path, |conn| {
        conn.execute(
            "INSERT INTO runs (project, request_id, state, receipt_json, updated_at_ns)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(project, request_id) DO NOTHING",
            params![
                receipt.project,
                receipt.request_id,
                receipt.state,
                encoded,
                receipt.updated_at_ns as i64
            ],
        )
        .map(|n| n == 1)
        .map_err(|e| map_db("insert_receipt", e))
    })
}

pub fn save_receipt(db_path: &Path, receipt: &Receipt) -> SkyResult<()> {
    let encoded = serde_json::to_string(receipt).map_err(|e| SkyError::Json(e.to_string()))?;
    with_store(db_path, |conn| {
        conn.execute(
            "INSERT INTO runs (project, request_id, state, receipt_json, updated_at_ns)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(project, request_id) DO UPDATE SET
                 state = excluded.state,
                 receipt_json = excluded.receipt_json,
                 updated_at_ns = excluded.updated_at_ns",
            params![
                receipt.project,
                receipt.request_id,
                receipt.state,
                encoded,
                receipt.updated_at_ns as i64
            ],
        )
        .map_err(|e| map_db("save_receipt", e))?;
        Ok(())
    })
}

pub fn load_receipt(db_path: &Path, project: &str, request_id: &str) -> SkyResult<Option<Receipt>> {
    with_store(db_path, |conn| {
        let raw: Option<String> = conn
            .query_row(
                "SELECT receipt_json FROM runs WHERE project = ?1 AND request_id = ?2",
                params![project, request_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| map_db("load_receipt", e))?;
        match raw {
            Some(s) => {
                let rec: Receipt =
                    serde_json::from_str(&s).map_err(|e| SkyError::Json(e.to_string()))?;
                Ok(Some(rec))
            }
            None => Ok(None),
        }
    })
}

// Atomic across processes sharing the same base. A stale cancellation may
// never overwrite a finished run, nor may a late worker undo cancellation.
pub fn transition(db_path: &Path, receipt: &Receipt, expected: &str) -> SkyResult<bool> {
    let encoded = serde_json::to_string(receipt).map_err(|e| SkyError::Json(e.to_string()))?;
    with_store(db_path, |conn| {
        conn.execute(
            "UPDATE runs SET state=?1,receipt_json=?2,updated_at_ns=?3
          WHERE project=?4 AND request_id=?5 AND state=?6",
            params![
                receipt.state,
                encoded,
                receipt.updated_at_ns as i64,
                receipt.project,
                receipt.request_id,
                expected
            ],
        )
        .map(|n| n == 1)
        .map_err(|e| map_db("transition", e))
    })
}

pub fn cancelled(db_path: &Path, c: &crate::types::Contract) -> SkyResult<bool> {
    with_store(db_path, |conn| {
        conn.query_row(
            "SELECT state='CANCELLED' FROM runs WHERE project=?1 AND request_id=?2",
            params![c.project, c.request_id],
            |row| row.get(0),
        )
        .map_err(|e| map_db("cancelled", e))
    })
}

pub fn cancel_run(db_path: &Path, project: &str, request_id: &str, now_ns: u64) -> SkyResult<bool> {
    // Patch the latest persisted receipt in the same statement as the
    // transition. A concurrent progress update must not lose its counters.
    with_store(db_path, |conn| {
        conn.execute(
            "UPDATE runs SET state='CANCELLED', updated_at_ns=?3,
                receipt_json=json_set(receipt_json,
                    '$.state','CANCELLED', '$.updated_at_ns',?3,
                    '$.error_code','CANCELLED',
                    '$.summary','cancelled by operator',
                    '$.error_message','cancelled by operator')
             WHERE project=?1 AND request_id=?2 AND state='RUNNING'",
            params![project, request_id, now_ns as i64],
        )
        .map(|n| n == 1)
        .map_err(|e| map_db("cancel_run", e))
    })
}

pub fn list_receipts(db_path: &Path, limit: usize) -> SkyResult<Vec<Receipt>> {
    with_store(db_path, |conn| {
        let mut stmt = conn
            .prepare("SELECT receipt_json FROM runs ORDER BY updated_at_ns DESC LIMIT ?1")
            .map_err(|e| map_db("list_receipts", e))?;
        let rows = stmt
            .query_map(params![limit as i64], |r| r.get::<_, String>(0))
            .map_err(|e| map_db("list_receipts", e))?;
        let mut out = Vec::new();
        for r in rows {
            let s = r.map_err(|e| map_db("list_receipts_row", e))?;
            let rec: Receipt =
                serde_json::from_str(&s).map_err(|e| SkyError::Json(e.to_string()))?;
            out.push(rec);
        }
        Ok(out)
    })
}

pub fn store_check_cache(
    db_path: &Path,
    cache_key: &str,
    result: &CheckResult,
    now_ns: u64,
) -> SkyResult<()> {
    let encoded = serde_json::to_string(result).map_err(|e| SkyError::Json(e.to_string()))?;
    with_store(db_path, |conn| {
        conn.execute(
            "INSERT INTO check_cache (cache_key, result_json, updated_at_ns)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(cache_key) DO UPDATE SET
                 result_json = excluded.result_json,
                 updated_at_ns = excluded.updated_at_ns",
            params![cache_key, encoded, now_ns as i64],
        )
        .map_err(|e| map_db("store_check_cache", e))?;
        Ok(())
    })
}

pub fn lookup_check_cache(db_path: &Path, cache_key: &str) -> SkyResult<Option<CheckResult>> {
    with_store(db_path, |conn| {
        let raw: Option<String> = conn
            .query_row(
                "SELECT result_json FROM check_cache WHERE cache_key = ?1",
                params![cache_key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| map_db("lookup_check_cache", e))?;
        Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
    })
}

pub fn store_task_cache(
    db_path: &Path,
    cache_key: &str,
    receipt: &Receipt,
    now_ns: u64,
) -> SkyResult<()> {
    let encoded = serde_json::to_string(receipt).map_err(|e| SkyError::Json(e.to_string()))?;
    with_store(db_path, |conn| {
        conn.execute(
            "INSERT INTO task_cache (cache_key, receipt_json, updated_at_ns)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(cache_key) DO UPDATE SET
                 receipt_json = excluded.receipt_json,
                 updated_at_ns = excluded.updated_at_ns",
            params![cache_key, encoded, now_ns as i64],
        )
        .map_err(|e| map_db("store_task_cache", e))?;
        Ok(())
    })
}

pub fn lookup_task_cache(db_path: &Path, cache_key: &str) -> SkyResult<Option<Receipt>> {
    with_store(db_path, |conn| {
        let raw: Option<String> = conn
            .query_row(
                "SELECT receipt_json FROM task_cache WHERE cache_key = ?1",
                params![cache_key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| map_db("lookup_task_cache", e))?;
        Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
    })
}
