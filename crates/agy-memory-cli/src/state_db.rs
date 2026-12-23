//! `~/.agy-memory/state.db`: session watermarks, memory usage heat, consolidation
//! audit log and persisted Phase 1 outputs.
//!
//! The schema is created/upgraded additively on every open (missing tables and
//! columns are added, nothing is dropped), the DB runs in WAL mode with a busy
//! timeout, and [`StateDb::open_resilient`] moves a corrupt file aside instead
//! of failing. Hook callers additionally swallow every error.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;

pub const SCHEMA_VERSION: i64 = 3;

/// Session status values.
pub mod status {
    pub const PENDING: &str = "pending";
    pub const EXTRACTED: &str = "extracted";
    pub const NOOP: &str = "noop";
    pub const CONSOLIDATED: &str = "consolidated";
}

const TABLES: &[(&str, &str)] = &[
    (
        "sessions",
        "CREATE TABLE IF NOT EXISTS sessions (
            conversation_id TEXT PRIMARY KEY,
            source_path TEXT,
            repo_id TEXT,
            last_mtime REAL,
            last_line_count INTEGER,
            consolidated_at TEXT,
            status TEXT
        )",
    ),
    (
        "memory_usage",
        "CREATE TABLE IF NOT EXISTS memory_usage (
            item_key TEXT PRIMARY KEY,
            kind TEXT,
            repo_id TEXT,
            usage_count INTEGER DEFAULT 0,
            last_usage TEXT,
            created_at TEXT
        )",
    ),
    (
        "consolidation_runs",
        "CREATE TABLE IF NOT EXISTS consolidation_runs (
            run_id TEXT PRIMARY KEY,
            started_at TEXT,
            finished_at TEXT,
            repo_id TEXT,
            sessions_processed INTEGER,
            engram_synced INTEGER,
            commit_sha TEXT
        )",
    ),
    (
        "stage1_outputs",
        "CREATE TABLE IF NOT EXISTS stage1_outputs (
            conversation_id TEXT NOT NULL,
            scope TEXT NOT NULL,
            raw_memory TEXT NOT NULL DEFAULT '',
            rollout_summary TEXT NOT NULL DEFAULT '',
            rollout_slug TEXT,
            rollout_path TEXT,
            cwd TEXT,
            git_branch TEXT,
            source_updated_at TEXT,
            generated_at TEXT,
            run_id TEXT,
            PRIMARY KEY (conversation_id, scope)
        )",
    ),
    (
        "meta",
        "CREATE TABLE IF NOT EXISTS meta (
            key TEXT PRIMARY KEY,
            value TEXT
        )",
    ),
];

/// Columns added after the initial schema: `(table, column, decl)`. Also
/// re-adds any design-spec column missing from a hand-made or older table.
const COLUMNS: &[(&str, &str, &str)] = &[
    ("sessions", "source_path", "TEXT"),
    ("sessions", "repo_id", "TEXT"),
    ("sessions", "last_mtime", "REAL"),
    ("sessions", "last_line_count", "INTEGER"),
    ("sessions", "consolidated_at", "TEXT"),
    ("sessions", "status", "TEXT"),
    ("sessions", "run_id", "TEXT"),
    ("sessions", "updated_at", "TEXT"),
    ("memory_usage", "kind", "TEXT"),
    ("memory_usage", "repo_id", "TEXT"),
    ("memory_usage", "usage_count", "INTEGER DEFAULT 0"),
    ("memory_usage", "last_usage", "TEXT"),
    ("memory_usage", "created_at", "TEXT"),
    ("consolidation_runs", "started_at", "TEXT"),
    ("consolidation_runs", "finished_at", "TEXT"),
    ("consolidation_runs", "repo_id", "TEXT"),
    ("consolidation_runs", "sessions_processed", "INTEGER"),
    ("consolidation_runs", "engram_synced", "INTEGER"),
    ("consolidation_runs", "commit_sha", "TEXT"),
    ("consolidation_runs", "status", "TEXT"),
    ("consolidation_runs", "engram_watermark_id", "INTEGER"),
    ("consolidation_runs", "engram_watermark_at", "TEXT"),
    ("consolidation_runs", "staging_dir", "TEXT"),
    ("stage1_outputs", "rollout_slug", "TEXT"),
    ("stage1_outputs", "rollout_path", "TEXT"),
    ("stage1_outputs", "cwd", "TEXT"),
    ("stage1_outputs", "git_branch", "TEXT"),
    ("stage1_outputs", "source_updated_at", "TEXT"),
    ("stage1_outputs", "generated_at", "TEXT"),
    ("stage1_outputs", "run_id", "TEXT"),
];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionRow {
    pub conversation_id: String,
    pub source_path: Option<String>,
    pub repo_id: Option<String>,
    pub last_mtime: Option<f64>,
    pub last_line_count: Option<i64>,
    pub consolidated_at: Option<String>,
    pub status: Option<String>,
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageRow {
    pub item_key: String,
    pub kind: Option<String>,
    pub repo_id: Option<String>,
    pub usage_count: i64,
    pub last_usage: Option<String>,
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunRow {
    pub run_id: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub repo_id: Option<String>,
    pub sessions_processed: Option<i64>,
    pub engram_synced: Option<i64>,
    pub commit_sha: Option<String>,
    pub status: Option<String>,
    pub engram_watermark_id: Option<i64>,
    pub engram_watermark_at: Option<String>,
    pub staging_dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stage1Row {
    pub conversation_id: String,
    /// `global` or a Repo ID.
    pub scope: String,
    pub raw_memory: String,
    pub rollout_summary: String,
    pub rollout_slug: Option<String>,
    pub rollout_path: Option<String>,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub source_updated_at: Option<String>,
    pub generated_at: Option<String>,
    pub run_id: Option<String>,
}

pub struct StateDb {
    conn: Connection,
    path: PathBuf,
}

pub fn now_rfc3339(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Parse an RFC3339 or SQLite UTC (`YYYY-MM-DD HH:MM:SS[.fff]`) timestamp.
pub fn parse_utc_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(naive.and_utc());
        }
    }
    None
}

impl StateDb {
    /// Open (creating parent dirs and schema as needed) with a 3 s busy timeout.
    pub fn open(path: &Path) -> Result<StateDb> {
        Self::open_with_timeout(path, Duration::from_millis(3000))
    }

    pub fn open_with_timeout(path: &Path, busy: Duration) -> Result<StateDb> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.busy_timeout(busy)?;
        // WAL may be refused on some filesystems; that is not fatal.
        let _ = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0));
        let _ = conn.execute_batch("PRAGMA synchronous=NORMAL;");
        let db = StateDb { conn, path: path.to_path_buf() };
        db.migrate()?;
        Ok(db)
    }

    /// Open an existing `state.db` strictly read-only without creating or migrating it.
    /// Returns `Ok(None)` when the file does not exist.
    pub fn open_readonly(path: &Path) -> Result<Option<StateDb>> {
        Self::open_readonly_with_timeout(path, Duration::from_millis(2000))
    }

    pub fn open_readonly_with_timeout(path: &Path, busy: Duration) -> Result<Option<StateDb>> {
        if !path.is_file() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("open read-only {}", path.display()))?;
        conn.busy_timeout(busy)?;
        let _ = conn.execute_batch("PRAGMA query_only = ON;");
        Ok(Some(StateDb { conn, path: path.to_path_buf() }))
    }

    /// Like [`open`](Self::open), but if the file is not a usable SQLite DB it
    /// is renamed to `state.db.corrupt-<timestamp>` and a fresh DB is created.
    pub fn open_resilient(path: &Path) -> Result<StateDb> {
        match Self::open(path) {
            Ok(db) => Ok(db),
            Err(err) if is_corruption(&err) && path.exists() => {
                let backup = path.with_file_name(format!(
                    "{}.corrupt-{}",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("state.db"),
                    Utc::now().format("%Y%m%dT%H%M%S")
                ));
                fs::rename(path, &backup)
                    .with_context(|| format!("move corrupt state db to {}", backup.display()))?;
                for suffix in ["-wal", "-shm"] {
                    let side = PathBuf::from(format!("{}{suffix}", path.display()));
                    let _ = fs::remove_file(side);
                }
                eprintln!("agy-memory: state.db was corrupt; moved to {}", backup.display());
                Self::open(path)
            }
            Err(err) => Err(err),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    fn migrate(&self) -> Result<()> {
        for (_, ddl) in TABLES {
            self.conn.execute_batch(ddl).context("create table")?;
        }
        for (table, column, decl) in COLUMNS {
            if !self.has_column(table, column)? {
                self.conn
                    .execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))
                    .with_context(|| format!("add column {table}.{column}"))?;
            }
        }
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_sessions_repo ON sessions(repo_id);
             CREATE INDEX IF NOT EXISTS idx_usage_repo ON memory_usage(repo_id);
             CREATE INDEX IF NOT EXISTS idx_stage1_scope ON stage1_outputs(scope);",
        )?;
        let version: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < SCHEMA_VERSION {
            self.conn.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION}"))?;
        }
        Ok(())
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        let mut stmt = self.conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let names = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for name in names {
            if name?.eq_ignore_ascii_case(column) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // ---------------------------------------------------------------- sessions

    pub fn all_sessions(&self) -> Result<HashMap<String, SessionRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT conversation_id, source_path, repo_id, last_mtime, last_line_count,
                    consolidated_at, status, run_id FROM sessions",
        )?;
        let rows = stmt.query_map([], session_from_row)?;
        let mut out = HashMap::new();
        for row in rows {
            let row = row?;
            out.insert(row.conversation_id.clone(), row);
        }
        Ok(out)
    }

    pub fn get_session(&self, conversation_id: &str) -> Result<Option<SessionRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT conversation_id, source_path, repo_id, last_mtime, last_line_count,
                        consolidated_at, status, run_id FROM sessions WHERE conversation_id = ?1",
                [conversation_id],
                session_from_row,
            )
            .optional()?)
    }

    pub fn upsert_session(&self, row: &SessionRow, now: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sessions (conversation_id, source_path, repo_id, last_mtime, last_line_count,
                                   consolidated_at, status, run_id, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(conversation_id) DO UPDATE SET
                source_path = excluded.source_path,
                repo_id = excluded.repo_id,
                last_mtime = excluded.last_mtime,
                last_line_count = excluded.last_line_count,
                consolidated_at = excluded.consolidated_at,
                status = excluded.status,
                run_id = excluded.run_id,
                updated_at = excluded.updated_at",
            params![
                row.conversation_id,
                row.source_path,
                row.repo_id,
                row.last_mtime,
                row.last_line_count,
                row.consolidated_at,
                row.status,
                row.run_id,
                now_rfc3339(now)
            ],
        )?;
        Ok(())
    }

    /// Set only the status/run of a session, creating a pending row if needed
    /// without touching an existing watermark.
    pub fn set_session_status(
        &self,
        conversation_id: &str,
        source_path: &str,
        repo_id: Option<&str>,
        status: &str,
        run_id: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sessions (conversation_id, source_path, repo_id, status, run_id, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(conversation_id) DO UPDATE SET
                source_path = excluded.source_path,
                repo_id = COALESCE(excluded.repo_id, sessions.repo_id),
                status = excluded.status,
                run_id = excluded.run_id,
                updated_at = excluded.updated_at",
            params![conversation_id, source_path, repo_id, status, run_id, now_rfc3339(now)],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------ memory_usage

    /// Increment the usage counter of a memory item (file or Engram entry).
    pub fn record_usage(&self, item_key: &str, kind: &str, repo_id: Option<&str>, now: DateTime<Utc>) -> Result<()> {
        let ts = now_rfc3339(now);
        self.conn.execute(
            "INSERT INTO memory_usage (item_key, kind, repo_id, usage_count, last_usage, created_at)
             VALUES (?1, ?2, ?3, 1, ?4, ?4)
             ON CONFLICT(item_key) DO UPDATE SET
                usage_count = COALESCE(memory_usage.usage_count, 0) + 1,
                last_usage = excluded.last_usage,
                kind = COALESCE(memory_usage.kind, excluded.kind),
                repo_id = COALESCE(memory_usage.repo_id, excluded.repo_id)",
            params![item_key, kind, repo_id, ts],
        )?;
        Ok(())
    }

    pub fn usage(&self, item_key: &str) -> Result<Option<UsageRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT item_key, kind, repo_id, COALESCE(usage_count, 0), last_usage, created_at
                 FROM memory_usage WHERE item_key = ?1",
                [item_key],
                usage_from_row,
            )
            .optional()?)
    }

    pub fn all_usage(&self) -> Result<HashMap<String, UsageRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT item_key, kind, repo_id, COALESCE(usage_count, 0), last_usage, created_at FROM memory_usage",
        )?;
        let rows = stmt.query_map([], usage_from_row)?;
        let mut out = HashMap::new();
        for row in rows {
            let row = row?;
            out.insert(row.item_key.clone(), row);
        }
        Ok(out)
    }

    // ------------------------------------------------------ consolidation_runs

    pub fn start_run(&self, run_id: &str, repo_id: &str, staging_dir: &Path, now: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO consolidation_runs (run_id, started_at, repo_id, status, staging_dir)
             VALUES (?1, ?2, ?3, 'prepared', ?4)
             ON CONFLICT(run_id) DO UPDATE SET status = 'prepared', staging_dir = excluded.staging_dir",
            params![run_id, now_rfc3339(now), repo_id, staging_dir.to_string_lossy()],
        )?;
        Ok(())
    }

    pub fn set_run_status(&self, run_id: &str, status: &str) -> Result<()> {
        self.conn.execute("UPDATE consolidation_runs SET status = ?2 WHERE run_id = ?1", params![run_id, status])?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_run(
        &self,
        run_id: &str,
        repo_id: &str,
        sessions_processed: i64,
        engram_synced: i64,
        commit_sha: Option<&str>,
        engram_watermark_id: Option<i64>,
        engram_watermark_at: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO consolidation_runs (run_id, started_at, finished_at, repo_id, sessions_processed,
                                             engram_synced, commit_sha, status, engram_watermark_id, engram_watermark_at)
             VALUES (?1, ?2, ?2, ?3, ?4, ?5, ?6, 'finished', ?7, ?8)
             ON CONFLICT(run_id) DO UPDATE SET
                finished_at = excluded.finished_at,
                repo_id = excluded.repo_id,
                sessions_processed = excluded.sessions_processed,
                engram_synced = excluded.engram_synced,
                commit_sha = excluded.commit_sha,
                status = 'finished',
                engram_watermark_id = excluded.engram_watermark_id,
                engram_watermark_at = excluded.engram_watermark_at",
            params![
                run_id,
                now_rfc3339(now),
                repo_id,
                sessions_processed,
                engram_synced,
                commit_sha,
                engram_watermark_id,
                engram_watermark_at
            ],
        )?;
        Ok(())
    }

    pub fn get_run(&self, run_id: &str) -> Result<Option<RunRow>> {
        Ok(self
            .conn
            .query_row(&format!("{RUN_SELECT} WHERE run_id = ?1"), [run_id], run_from_row)
            .optional()?)
    }

    /// Most recent finished run, optionally restricted to a repo.
    pub fn last_finished_run(&self, repo_id: Option<&str>) -> Result<Option<RunRow>> {
        let sql = format!(
            "{RUN_SELECT} WHERE finished_at IS NOT NULL AND trim(finished_at) != '' AND (?1 IS NULL OR repo_id = ?1)
             ORDER BY finished_at DESC, rowid DESC LIMIT 1"
        );
        Ok(self.conn.query_row(&sql, [repo_id], run_from_row).optional()?)
    }

    /// Returns `true` if any unfinished consolidation run (`finished_at IS NULL`)
    /// was started within `window` of `now`.
    pub fn has_in_flight_run(&self, now: DateTime<Utc>, window: chrono::Duration) -> Result<bool> {
        let mut stmt = self
            .conn
            .prepare("SELECT started_at FROM consolidation_runs WHERE finished_at IS NULL OR trim(finished_at) = ''")?;
        let rows = stmt.query_map([], |r| r.get::<_, Option<String>>(0))?;
        for row in rows {
            if let Some(started_str) = row?
                && let Some(started) = parse_utc_timestamp(&started_str)
                && now.signed_duration_since(started) < window
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // -------------------------------------------------------------------- meta

    /// Metadata key tracking the last auto-consolidation trigger timestamp for a repo.
    pub fn auto_trigger_meta_key(repo_id: Option<&str>) -> String {
        format!("auto_trigger:{}", repo_id.unwrap_or("global"))
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get::<_, Option<String>>(0))
            .optional()?
            .flatten())
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ---------------------------------------------------------- stage1_outputs

    pub fn upsert_stage1(&self, row: &Stage1Row) -> Result<()> {
        self.conn.execute(
            "INSERT INTO stage1_outputs (conversation_id, scope, raw_memory, rollout_summary, rollout_slug,
                                         rollout_path, cwd, git_branch, source_updated_at, generated_at, run_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(conversation_id, scope) DO UPDATE SET
                raw_memory = excluded.raw_memory,
                rollout_summary = excluded.rollout_summary,
                rollout_slug = excluded.rollout_slug,
                rollout_path = excluded.rollout_path,
                cwd = excluded.cwd,
                git_branch = excluded.git_branch,
                source_updated_at = excluded.source_updated_at,
                generated_at = excluded.generated_at,
                run_id = excluded.run_id",
            params![
                row.conversation_id,
                row.scope,
                row.raw_memory,
                row.rollout_summary,
                row.rollout_slug,
                row.rollout_path,
                row.cwd,
                row.git_branch,
                row.source_updated_at,
                row.generated_at,
                row.run_id
            ],
        )?;
        Ok(())
    }

    pub fn delete_stage1(&self, conversation_id: &str, scope: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM stage1_outputs WHERE conversation_id = ?1 AND scope = ?2",
            params![conversation_id, scope],
        )?;
        Ok(())
    }

    pub fn stage1_for_scope(&self, scope: &str) -> Result<Vec<Stage1Row>> {
        let mut stmt = self.conn.prepare(
            "SELECT conversation_id, scope, raw_memory, rollout_summary, rollout_slug, rollout_path, cwd,
                    git_branch, source_updated_at, generated_at, run_id
             FROM stage1_outputs WHERE scope = ?1 ORDER BY conversation_id",
        )?;
        let rows = stmt.query_map([scope], |r| {
            Ok(Stage1Row {
                conversation_id: r.get(0)?,
                scope: r.get(1)?,
                raw_memory: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                rollout_summary: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                rollout_slug: r.get(4)?,
                rollout_path: r.get(5)?,
                cwd: r.get(6)?,
                git_branch: r.get(7)?,
                source_updated_at: r.get(8)?,
                generated_at: r.get(9)?,
                run_id: r.get(10)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

const RUN_SELECT: &str = "SELECT run_id, started_at, finished_at, repo_id, sessions_processed, engram_synced,
        commit_sha, status, engram_watermark_id, engram_watermark_at, staging_dir FROM consolidation_runs";

fn session_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        conversation_id: r.get(0)?,
        source_path: r.get(1)?,
        repo_id: r.get(2)?,
        last_mtime: r.get(3)?,
        last_line_count: r.get(4)?,
        consolidated_at: r.get(5)?,
        status: r.get(6)?,
        run_id: r.get(7)?,
    })
}

fn usage_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<UsageRow> {
    Ok(UsageRow {
        item_key: r.get(0)?,
        kind: r.get(1)?,
        repo_id: r.get(2)?,
        usage_count: r.get(3)?,
        last_usage: r.get(4)?,
        created_at: r.get(5)?,
    })
}

fn run_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RunRow> {
    Ok(RunRow {
        run_id: r.get(0)?,
        started_at: r.get(1)?,
        finished_at: r.get(2)?,
        repo_id: r.get(3)?,
        sessions_processed: r.get(4)?,
        engram_synced: r.get(5)?,
        commit_sha: r.get(6)?,
        status: r.get(7)?,
        engram_watermark_id: r.get(8)?,
        engram_watermark_at: r.get(9)?,
        staging_dir: r.get(10)?,
    })
}

fn is_corruption(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        if let Some(sqlite) = cause.downcast_ref::<rusqlite::Error>() {
            matches!(
                sqlite.sqlite_error_code(),
                Some(rusqlite::ErrorCode::NotADatabase) | Some(rusqlite::ErrorCode::DatabaseCorrupt)
            )
        } else {
            false
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn db() -> (TempDir, StateDb) {
        let tmp = TempDir::new().unwrap();
        let db = StateDb::open(&tmp.path().join("nested/state.db")).unwrap();
        (tmp, db)
    }

    #[test]
    fn creates_schema_in_wal_mode() {
        let (_tmp, db) = db();
        let mode: String = db.conn().query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
        for (table, _) in TABLES {
            let n: i64 = db
                .conn()
                .query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1", [table], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1, "{table}");
        }
        let v: i64 = db.conn().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
    }

    #[test]
    fn migrates_legacy_tables_additively() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("state.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (conversation_id TEXT PRIMARY KEY, status TEXT);
                 INSERT INTO sessions VALUES ('c1', 'noop');
                 CREATE TABLE memory_usage (item_key TEXT PRIMARY KEY);",
            )
            .unwrap();
        }
        let db = StateDb::open(&path).unwrap();
        let row = db.get_session("c1").unwrap().unwrap();
        assert_eq!(row.status.as_deref(), Some("noop"));
        assert_eq!(row.last_mtime, None);
        db.record_usage("file:x", "file", None, Utc::now()).unwrap();
        assert_eq!(db.usage("file:x").unwrap().unwrap().usage_count, 1);
        // Re-opening is idempotent.
        drop(db);
        StateDb::open(&path).unwrap();
    }

    #[test]
    fn corrupt_db_is_moved_aside() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("state.db");
        fs::write(&path, b"this is definitely not sqlite, just garbage bytes......").unwrap();
        assert!(StateDb::open(&path).is_err());
        let db = StateDb::open_resilient(&path).unwrap();
        db.record_usage("k", "file", None, Utc::now()).unwrap();
        let backups: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1);
    }

    #[test]
    fn usage_counter_increments() {
        let (_tmp, db) = db();
        let t1 = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap().with_timezone(&Utc);
        let t2 = DateTime::parse_from_rfc3339("2026-02-01T00:00:00Z").unwrap().with_timezone(&Utc);
        db.record_usage("engram:42", "engram", Some("r__12345678"), t1).unwrap();
        db.record_usage("engram:42", "engram", Some("r__12345678"), t2).unwrap();
        let row = db.usage("engram:42").unwrap().unwrap();
        assert_eq!(row.usage_count, 2);
        assert_eq!(row.last_usage.as_deref(), Some("2026-02-01T00:00:00Z"));
        assert_eq!(row.created_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(db.all_usage().unwrap().len(), 1);
    }

    #[test]
    fn sessions_and_runs_roundtrip() {
        let (_tmp, db) = db();
        let now = Utc::now();
        db.set_session_status("c1", "/p/t.jsonl", Some("r__12345678"), status::PENDING, "run1", now).unwrap();
        let mut row = db.get_session("c1").unwrap().unwrap();
        assert_eq!(row.status.as_deref(), Some(status::PENDING));
        assert_eq!(row.last_mtime, None);
        row.last_mtime = Some(123.5);
        row.last_line_count = Some(10);
        row.status = Some(status::CONSOLIDATED.into());
        row.consolidated_at = Some(now_rfc3339(now));
        db.upsert_session(&row, now).unwrap();
        // Status update keeps the watermark.
        db.set_session_status("c1", "/p/t.jsonl", None, status::EXTRACTED, "run2", now).unwrap();
        let got = db.get_session("c1").unwrap().unwrap();
        assert_eq!(got.last_mtime, Some(123.5));
        assert_eq!(got.repo_id.as_deref(), Some("r__12345678"));
        assert_eq!(db.all_sessions().unwrap().len(), 1);

        db.start_run("run1", "r__12345678", Path::new("/s"), now).unwrap();
        assert_eq!(db.last_finished_run(None).unwrap(), None);
        db.finish_run("run1", "r__12345678", 3, 2, Some("abc"), Some(7), Some("2026-01-01T00:00:00Z"), now).unwrap();
        let run = db.last_finished_run(Some("r__12345678")).unwrap().unwrap();
        assert_eq!(run.commit_sha.as_deref(), Some("abc"));
        assert_eq!(run.engram_watermark_id, Some(7));
        assert_eq!(run.status.as_deref(), Some("finished"));
        assert!(db.last_finished_run(Some("other__00000000")).unwrap().is_none());
    }

    #[test]
    fn stage1_roundtrip() {
        let (_tmp, db) = db();
        let mut row = Stage1Row {
            conversation_id: "c1".into(),
            scope: "global".into(),
            raw_memory: "m".into(),
            rollout_summary: "s".into(),
            rollout_slug: Some("slug".into()),
            rollout_path: None,
            cwd: None,
            git_branch: None,
            source_updated_at: None,
            generated_at: None,
            run_id: Some("r".into()),
        };
        db.upsert_stage1(&row).unwrap();
        row.raw_memory = "m2".into();
        db.upsert_stage1(&row).unwrap();
        let rows = db.stage1_for_scope("global").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].raw_memory, "m2");
        db.delete_stage1("c1", "global").unwrap();
        assert!(db.stage1_for_scope("global").unwrap().is_empty());
    }

    #[test]
    fn meta_roundtrip_and_auto_trigger_key() {
        let (_tmp, db) = db();
        let key = StateDb::auto_trigger_meta_key(Some("demo__12345678"));
        assert_eq!(key, "auto_trigger:demo__12345678");
        assert_eq!(StateDb::auto_trigger_meta_key(None), "auto_trigger:global");
        assert_eq!(db.get_meta(&key).unwrap(), None);
        db.set_meta(&key, "2026-12-23T09:00:00Z").unwrap();
        assert_eq!(db.get_meta(&key).unwrap().as_deref(), Some("2026-12-23T09:00:00Z"));
        db.set_meta(&key, "2026-12-23T10:30:00Z").unwrap();
        assert_eq!(db.get_meta(&key).unwrap().as_deref(), Some("2026-12-23T10:30:00Z"));
    }

    #[test]
    fn in_flight_run_respects_window_and_timestamp_formats() {
        let (_tmp, db) = db();
        let now = DateTime::parse_from_rfc3339("2026-12-23T10:00:00Z").unwrap().with_timezone(&Utc);
        let window = chrono::Duration::minutes(30);
        assert!(!db.has_in_flight_run(now, window).unwrap());

        // Stale unfinished run (35 min ago) does not block.
        db.start_run("stale", "r__12345678", Path::new("/s"), now - chrono::Duration::minutes(35)).unwrap();
        assert!(!db.has_in_flight_run(now, window).unwrap());

        // Recent unfinished run (10 min ago) blocks.
        db.start_run("active", "r__12345678", Path::new("/s"), now - chrono::Duration::minutes(10)).unwrap();
        assert!(db.has_in_flight_run(now, window).unwrap());

        // Finishing the run clears the in-flight status.
        db.finish_run("active", "r__12345678", 1, 0, None, None, None, now).unwrap();
        assert!(!db.has_in_flight_run(now, window).unwrap());

        // SQLite space-separated UTC datetime format is also recognized.
        db.conn()
            .execute(
                "INSERT INTO consolidation_runs (run_id, started_at, repo_id) VALUES ('sqlfmt', '2026-12-23 09:50:00', 'r__12345678')",
                [],
            )
            .unwrap();
        assert!(db.has_in_flight_run(now, window).unwrap());
    }
}
