//! Engram integration.
//!
//! * [`EngramReader`]: read-only access to `$ENGRAM_DATA_DIR/engram.db`
//!   (default `~/.engram/engram.db`) to pull observations added/updated since
//!   the last consolidation watermark. Column sets are probed at runtime so
//!   schema drift degrades gracefully; a missing DB is simply "no data".
//! * [`engram_save`]: upserts curated summaries through the real CLI
//!   (`engram save <title> <content> --type T --project P [--scope S] --topic K`),
//!   where saving twice with the same `--topic` updates the observation in place.

use std::collections::HashSet;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, params_from_iter};
use serde::{Deserialize, Serialize};

/// Prefix of topic keys written by `consolidate finalize`; such observations
/// are excluded when reading so consolidation never feeds on its own output.
pub const CONSOLIDATED_TOPIC_PREFIX: &str = "consolidated/";
/// Linux `MAX_ARG_STRLEN` is 128 KiB; Windows `CreateProcessW` limits command lines to ~32 KiB.
#[cfg(not(windows))]
const MAX_CONTENT_BYTES: usize = 100 * 1024;
#[cfg(windows)]
const MAX_CONTENT_BYTES: usize = 24 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EngramObservation {
    pub id: i64,
    #[serde(rename = "type")]
    pub obs_type: Option<String>,
    pub title: Option<String>,
    pub content: String,
    pub project: Option<String>,
    pub scope: Option<String>,
    pub topic_key: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EngramWatermark {
    pub max_id: Option<i64>,
    pub max_updated_at: Option<String>,
}

pub struct EngramReader {
    conn: Connection,
    cols: HashSet<String>,
}

impl EngramReader {
    /// `Ok(None)` when the DB file or the `observations` table does not exist.
    pub fn open(db_path: &Path) -> Result<Option<EngramReader>> {
        if !db_path.is_file() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .with_context(|| format!("open {}", db_path.display()))?;
        conn.busy_timeout(Duration::from_millis(2000))?;
        let mut cols = HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(observations)")?;
            for name in stmt.query_map([], |r| r.get::<_, String>(1))? {
                cols.insert(name?.to_lowercase());
            }
        }
        if !cols.contains("id") || !cols.contains("content") {
            return Ok(None);
        }
        Ok(Some(EngramReader { conn, cols }))
    }

    fn col(&self, name: &str) -> String {
        if self.cols.contains(name) { name.to_string() } else { format!("NULL AS {name}") }
    }

    fn base_filters(&self) -> Vec<String> {
        let mut filters = Vec::new();
        if self.cols.contains("deleted_at") {
            filters.push("deleted_at IS NULL".to_string());
        }
        if self.cols.contains("topic_key") {
            filters.push(format!("(topic_key IS NULL OR topic_key NOT LIKE '{CONSOLIDATED_TOPIC_PREFIX}%')"));
        }
        filters
    }

    /// Scope filter: the repo's project names (see `RepoInfo::engram_aliases`)
    /// plus cross-project observations (no project, `global`, or `personal` scope).
    fn scope_filter(&self, projects: &[String], params: &mut Vec<String>) -> Option<String> {
        let mut ors = Vec::new();
        if self.cols.contains("project") {
            let placeholders: Vec<String> = projects
                .iter()
                .map(|a| {
                    params.push(a.to_lowercase());
                    format!("?{}", params.len())
                })
                .collect();
            if !placeholders.is_empty() {
                ors.push(format!("LOWER(project) IN ({})", placeholders.join(", ")));
            }
            ors.push("project IS NULL OR project = '' OR LOWER(project) = 'global'".to_string());
        }
        if self.cols.contains("scope") {
            ors.push("LOWER(scope) IN ('personal', 'global', 'user')".to_string());
        }
        (!ors.is_empty()).then(|| format!("({})", ors.join(" OR ")))
    }

    pub fn watermark(&self) -> Result<EngramWatermark> {
        let updated = if self.cols.contains("updated_at") { "MAX(updated_at)" } else { "NULL" };
        let (max_id, max_updated_at) = self.conn.query_row(
            &format!("SELECT MAX(id), {updated} FROM observations"),
            [],
            |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?)),
        )?;
        Ok(EngramWatermark { max_id, max_updated_at })
    }

    /// Observations for `repo_id` (+ global scope) created or updated after
    /// the watermark: the newest `limit` ones, returned oldest first.
    pub fn fetch_since(&self, projects: &[String], since: &EngramWatermark, limit: usize) -> Result<Vec<EngramObservation>> {
        let mut params: Vec<String> = Vec::new();
        let mut filters = self.base_filters();
        if let Some(scope) = self.scope_filter(projects, &mut params) {
            filters.push(scope);
        }
        let mut since_ors = Vec::new();
        if let Some(id) = since.max_id {
            since_ors.push(format!("id > {id}"));
        }
        if let (Some(ts), true) = (&since.max_updated_at, self.cols.contains("updated_at")) {
            params.push(ts.clone());
            since_ors.push(format!("updated_at > ?{}", params.len()));
        }
        if !since_ors.is_empty() {
            filters.push(format!("({})", since_ors.join(" OR ")));
        }
        let where_clause = if filters.is_empty() { String::new() } else { format!("WHERE {}", filters.join(" AND ")) };
        let sql = format!(
            "SELECT id, {}, {}, content, {}, {}, {}, {}, {} FROM observations {where_clause} ORDER BY id DESC LIMIT {}",
            self.col("type"),
            self.col("title"),
            self.col("project"),
            self.col("scope"),
            self.col("topic_key"),
            self.col("created_at"),
            self.col("updated_at"),
            limit.max(1)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |r| {
            Ok(EngramObservation {
                id: r.get(0)?,
                obs_type: text_col(r, 1)?,
                title: text_col(r, 2)?,
                content: text_col(r, 3)?.unwrap_or_default(),
                project: text_col(r, 4)?,
                scope: text_col(r, 5)?,
                topic_key: text_col(r, 6)?,
                created_at: text_col(r, 7)?,
                updated_at: text_col(r, 8)?,
            })
        })?;
        let mut out = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        out.reverse();
        Ok(out)
    }

    /// Number of live observations for the repo (status reporting).
    pub fn count_for_projects(&self, projects: &[String]) -> Result<i64> {
        let mut params = Vec::new();
        let mut filters = Vec::new();
        if self.cols.contains("deleted_at") {
            filters.push("deleted_at IS NULL".to_string());
        }
        if self.cols.contains("project") && !projects.is_empty() {
            let ph: Vec<String> = projects
                .iter()
                .map(|a| {
                    params.push(a.to_lowercase());
                    format!("?{}", params.len())
                })
                .collect();
            filters.push(format!("LOWER(project) IN ({})", ph.join(", ")));
        }
        let where_clause = if filters.is_empty() { String::new() } else { format!("WHERE {}", filters.join(" AND ")) };
        Ok(self.conn.query_row(
            &format!("SELECT COUNT(*) FROM observations {where_clause}"),
            params_from_iter(params.iter()),
            |r| r.get(0),
        )?)
    }

    pub fn count_all(&self) -> Result<i64> {
        let filter = if self.cols.contains("deleted_at") { "WHERE deleted_at IS NULL" } else { "" };
        Ok(self.conn.query_row(&format!("SELECT COUNT(*) FROM observations {filter}"), [], |r| r.get(0))?)
    }

    /// Fast primary-key lookup of an observation's `topic_key` (used by PostToolUse heat attribution).
    pub fn topic_key_for_id(&self, id: i64) -> Result<Option<String>> {
        if !self.cols.contains("topic_key") {
            return Ok(None);
        }
        let mut sql = "SELECT topic_key FROM observations WHERE id = ?1".to_string();
        if self.cols.contains("deleted_at") {
            sql.push_str(" AND deleted_at IS NULL");
        }
        let res = self.conn.query_row(&sql, [id], |r| text_col(r, 0));
        match res {
            Ok(v) => Ok(v.filter(|s| !s.trim().is_empty())),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Returns all active pinned `consolidated/*` topic keys so cold pruning skips them.
    pub fn pinned_consolidated_topics(&self) -> Result<HashSet<String>> {
        if !self.cols.contains("topic_key") || !self.cols.contains("pinned") {
            return Ok(HashSet::new());
        }
        let mut filters = vec![
            "pinned = 1".to_string(),
            format!("topic_key LIKE '{CONSOLIDATED_TOPIC_PREFIX}%'"),
        ];
        if self.cols.contains("deleted_at") {
            filters.push("deleted_at IS NULL".to_string());
        }
        let sql = format!("SELECT topic_key FROM observations WHERE {}", filters.join(" AND "));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| text_col(r, 0))?;
        let mut out = HashSet::new();
        for row in rows {
            if let Some(tk) = row?.filter(|s| !s.trim().is_empty()) {
                out.insert(tk);
            }
        }
        Ok(out)
    }
}

/// Read a column as text whatever its storage class (Engram timestamps are
/// TEXT, but be lenient about integers/reals).
fn text_col(r: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<String>> {
    use rusqlite::types::ValueRef;
    Ok(match r.get_ref(idx)? {
        ValueRef::Null => None,
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Real(f) => Some(f.to_string()),
        ValueRef::Text(t) | ValueRef::Blob(t) => Some(String::from_utf8_lossy(t).into_owned()),
    })
}

/// Render observations as compact Markdown for the Phase 1 prompt.
pub fn render_observations(observations: &[EngramObservation], max_chars_each: usize) -> String {
    let mut out = String::new();
    for o in observations {
        let title = o.title.as_deref().unwrap_or("(untitled)");
        let kind = o.obs_type.as_deref().unwrap_or("observation");
        let project = o.project.as_deref().filter(|p| !p.is_empty()).unwrap_or("global");
        let when = o.updated_at.as_deref().or(o.created_at.as_deref()).unwrap_or("?");
        out.push_str(&format!("### engram #{} [{kind}] {title}\n", o.id));
        out.push_str(&format!("project: {project}"));
        if let Some(topic) = o.topic_key.as_deref().filter(|t| !t.is_empty()) {
            out.push_str(&format!(" | topic_key: {topic}"));
        }
        out.push_str(&format!(" | updated: {when}\n\n"));
        out.push_str(&crate::transcript::clip(o.content.trim(), max_chars_each));
        out.push_str("\n\n");
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EngramUpsert {
    pub title: String,
    pub content: String,
    pub obs_type: String,
    pub project: String,
    pub scope: Option<String>,
    pub topic_key: String,
}

/// Deterministic topic key: `consolidated/<repo_id|global>/<slug>`.
pub fn topic_key(scope_id: &str, slug: &str) -> String {
    format!("{CONSOLIDATED_TOPIC_PREFIX}{scope_id}/{}", crate::repo_id::sanitize_slug(slug))
}

/// Upsert one observation through the `engram` CLI. `data_dir` is passed as
/// `ENGRAM_DATA_DIR` so the CLI writes to the same DB the reader sees.
pub fn engram_save(bin: &Path, data_dir: &Path, up: &EngramUpsert) -> Result<()> {
    let mut content = up.content.clone();
    if content.len() > MAX_CONTENT_BYTES {
        let mut cut = MAX_CONTENT_BYTES;
        while !content.is_char_boundary(cut) {
            cut -= 1;
        }
        content.truncate(cut);
        content.push_str("\n…[truncated]");
    }
    let mut cmd = Command::new(bin);
    cmd.arg("save")
        .arg(&up.title)
        .arg(&content)
        .arg("--type")
        .arg(&up.obs_type)
        .arg("--project")
        .arg(&up.project)
        .arg("--topic")
        .arg(&up.topic_key);
    if let Some(scope) = &up.scope {
        cmd.arg("--scope").arg(scope);
    }
    let fallback_dir = std::env::temp_dir();
    let output = cmd
        .env("ENGRAM_DATA_DIR", data_dir)
        .env("ENGRAM_NO_UPDATE_CHECK", "1")
        .current_dir(data_dir.parent().filter(|p| p.is_dir()).unwrap_or(&fallback_dir))
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("spawn {}", bin.display()))?;
    if !output.status.success() {
        bail!(
            "engram save failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn make_db(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("engram.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE observations (id INTEGER PRIMARY KEY AUTOINCREMENT, type TEXT, title TEXT, content TEXT,
                project TEXT, scope TEXT, topic_key TEXT, created_at TEXT, updated_at TEXT, deleted_at TEXT);
             INSERT INTO observations (type,title,content,project,scope,topic_key,created_at,updated_at) VALUES
              ('bugfix','fix a','A','proj_1234abcd','project',NULL,'2026-12-01 00:00:00','2026-12-01 00:00:00'),
              ('decision','other','B','other_00000000','project',NULL,'2026-12-01 00:00:01','2026-12-01 00:00:01'),
              ('preference','pref','C','misc','personal',NULL,'2026-12-01 00:00:02','2026-12-01 00:00:02'),
              ('summary','ours','D','proj_1234abcd','project','consolidated/proj__1234abcd/x','2026-12-01 00:00:03','2026-12-01 00:00:03'),
              ('bugfix','raw spelling','E','proj__1234abcd','project',NULL,'2026-12-01 00:00:04','2026-12-01 00:00:04');
             INSERT INTO observations (type,title,content,project,scope,created_at,updated_at,deleted_at) VALUES
              ('bugfix','deleted','F','proj_1234abcd','project','2026-12-01 00:00:05','2026-12-01 00:00:05','2026-12-02');
             INSERT INTO observations (type,title,content,project,scope,created_at,updated_at) VALUES
              ('decision','native','G','cool_repo','project','2026-12-01 00:00:06','2026-12-01 00:00:06');",
        )
        .unwrap();
        path
    }

    #[test]
    fn missing_db_is_none() {
        let tmp = TempDir::new().unwrap();
        assert!(EngramReader::open(&tmp.path().join("engram.db")).unwrap().is_none());
        // A DB without observations table is also "no data".
        let p = tmp.path().join("other.db");
        Connection::open(&p).unwrap().execute_batch("CREATE TABLE x(a)").unwrap();
        assert!(EngramReader::open(&p).unwrap().is_none());
    }

    #[test]
    fn fetches_repo_and_global_since_watermark() {
        let tmp = TempDir::new().unwrap();
        let path = make_db(tmp.path());
        let reader = EngramReader::open(&path).unwrap().unwrap();
        let projects = vec!["cool_repo".to_string(), "proj__1234abcd".to_string(), "proj_1234abcd".to_string()];
        let all = reader.fetch_since(&projects, &EngramWatermark::default(), 100).unwrap();
        let titles: Vec<_> = all.iter().map(|o| o.title.clone().unwrap()).collect();
        assert_eq!(titles, vec!["fix a", "pref", "raw spelling", "native"]);

        let wm = reader.watermark().unwrap();
        assert_eq!(wm.max_id, Some(7));
        assert!(reader.fetch_since(&projects, &wm, 100).unwrap().is_empty());

        // Upsert in place (same id, newer updated_at) is picked up again.
        drop(reader);
        Connection::open(&path)
            .unwrap()
            .execute("UPDATE observations SET content='A2', updated_at='2026-12-03 00:00:00.5' WHERE id=1", [])
            .unwrap();
        let reader = EngramReader::open(&path).unwrap().unwrap();
        let again = reader.fetch_since(&projects, &wm, 100).unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].content, "A2");
        assert_eq!(reader.count_for_projects(&projects).unwrap(), 4);
        assert_eq!(reader.count_all().unwrap(), 6);
        // Only the newest `limit` rows, still returned oldest first.
        let newest = reader.fetch_since(&projects, &EngramWatermark::default(), 2).unwrap();
        assert_eq!(newest.iter().map(|o| o.id).collect::<Vec<_>>(), vec![5, 7]);
        let rendered = render_observations(&again, 100);
        assert!(rendered.contains("engram #1 [bugfix] fix a"));
    }

    #[test]
    fn tolerates_minimal_schema() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("engram.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE observations (id INTEGER PRIMARY KEY, content TEXT); INSERT INTO observations VALUES (1,'x');")
            .unwrap();
        let reader = EngramReader::open(&path).unwrap().unwrap();
        let rows = reader.fetch_since(&["p".to_string()], &EngramWatermark::default(), 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(reader.watermark().unwrap().max_updated_at, None);
    }

    #[test]
    fn topic_keys_are_deterministic() {
        assert_eq!(topic_key("proj__1234abcd", "Fix Login_Bug"), "consolidated/proj__1234abcd/fix-login-bug");
        assert_eq!(topic_key("global", "memory-summary"), "consolidated/global/memory-summary");
    }

    /// Runs only when the real binary is installed; uses an isolated data dir.
    #[test]
    fn real_engram_cli_upsert_if_available() {
        let bin = crate::config::default_engram_bin();
        if !bin.is_file() {
            return;
        }
        let bin = bin.as_path();
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("engram");
        fs::create_dir_all(&data).unwrap();
        let mut up = EngramUpsert {
            title: "整理摘要".into(),
            content: "第一版 内容".into(),
            obs_type: "summary".into(),
            project: "proj__1234abcd".into(),
            scope: None,
            topic_key: topic_key("proj__1234abcd", "x"),
        };
        engram_save(bin, &data, &up).unwrap();
        up.content = "第二版 内容".into();
        engram_save(bin, &data, &up).unwrap();
        let conn = Connection::open(data.join("engram.db")).unwrap();
        let (n, content): (i64, String) = conn
            .query_row(
                "SELECT COUNT(*), MAX(content) FROM observations WHERE topic_key = ?1 AND deleted_at IS NULL",
                [&up.topic_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(content, "第二版 内容");
    }
}
