//! Antigravity transcript discovery, repo association, eligibility and parsing.
//!
//! Layout: `<appDataDir>/brain/<conversation-id>/.system_generated/logs/transcript.jsonl`
//! where `appDataDir` is `~/.gemini/antigravity` (App) or
//! `~/.gemini/antigravity-cli` (CLI). Each line is one step:
//! `{"step_index", "source", "type", "status", "created_at", "content",
//!   "tool_calls"?, "exit_code"?, "error"?, ...}` with `type` one of
//! `USER_INPUT`, `PLANNER_RESPONSE`, `GENERIC` (tool results), `SYSTEM_MESSAGE`,
//! `ERROR_MESSAGE`, `CHECKPOINT`.
//!
//! Workspace association comes from `<appDataDir>/conversation_summaries.db`
//! (`workspace_uris`, `parent_conversation_id`), opened read-only, with a
//! fallback heuristic over absolute paths seen in tool-call arguments.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use codex_memory_core::redact::redact_text;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::Value;

use crate::repo_id::{find_git_root, resolve_repo};
use crate::state_db::SessionRow;

/// Sessions modified more recently than this are considered still active.
pub const MIN_IDLE_SECS: f64 = 120.0;
const USER_MAX_CHARS: usize = 4000;
const ASSISTANT_MAX_CHARS: usize = 3000;
const TOOL_ERROR_MAX_CHARS: usize = 500;
const CHECKPOINT_MAX_CHARS: usize = 3000;
const TOOL_ARG_MAX_CHARS: usize = 160;
const MAX_TOOLS_PER_STEP: usize = 6;
/// Orchestration/bookkeeping tools that carry no durable signal.
const NOISE_TOOLS: &[&str] = &[
    "update_focus",
    "read_board",
    "post_message",
    "swarm_wait",
    "swarm",
    "manage_task",
    "schedule",
    "list_plugin_accounts",
    "task_boundary",
    "notify_user",
];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionFile {
    pub conversation_id: String,
    pub transcript_path: PathBuf,
    /// `<appDataDir>` (parent of the `brain` dir).
    pub app_data_dir: PathBuf,
    /// Seconds since the Unix epoch.
    pub mtime: f64,
    pub size: u64,
}

/// List every conversation with a non-empty `transcript.jsonl`. When the same
/// conversation exists under several brain dirs the newest copy wins.
pub fn discover_sessions(brain_dirs: &[PathBuf]) -> Vec<SessionFile> {
    let mut by_id: HashMap<String, SessionFile> = HashMap::new();
    for brain in brain_dirs {
        let Ok(entries) = fs::read_dir(brain) else { continue };
        let app_data_dir = brain.parent().map(Path::to_path_buf).unwrap_or_else(|| brain.clone());
        for entry in entries.flatten() {
            let id = entry.file_name().to_string_lossy().to_string();
            if id.starts_with('.') {
                continue;
            }
            let transcript = entry.path().join(".system_generated").join("logs").join("transcript.jsonl");
            let Ok(meta) = fs::metadata(&transcript) else { continue };
            if !meta.is_file() || meta.len() == 0 {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let file = SessionFile {
                conversation_id: id.clone(),
                transcript_path: transcript,
                app_data_dir: app_data_dir.clone(),
                mtime,
                size: meta.len(),
            };
            match by_id.get(&id) {
                Some(existing) if existing.mtime >= mtime => {}
                _ => {
                    by_id.insert(id, file);
                }
            }
        }
    }
    let mut out: Vec<SessionFile> = by_id.into_values().collect();
    out.sort_by(|a, b| b.mtime.total_cmp(&a.mtime).then_with(|| a.conversation_id.cmp(&b.conversation_id)));
    out
}

// ------------------------------------------------------------------ index

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConversationMeta {
    pub workspace_paths: Vec<PathBuf>,
    pub parent_id: Option<String>,
    pub title: Option<String>,
    /// Antigravity reports the conversation as running or with background
    /// work in flight (`status` RUNNING or `not_fully_idle`).
    pub active: bool,
}

/// Read-only view over Antigravity's `conversation_summaries.db` files.
#[derive(Debug, Default)]
pub struct ConversationIndex {
    map: HashMap<String, ConversationMeta>,
}

impl ConversationIndex {
    /// Load every `<appDataDir>/conversation_summaries.db` that exists. Any
    /// error (missing file, locked, schema drift) degrades to an empty index.
    pub fn load(app_data_dirs: &[PathBuf]) -> ConversationIndex {
        let mut index = ConversationIndex::default();
        let mut seen = HashSet::new();
        for dir in app_data_dirs {
            if !seen.insert(dir.clone()) {
                continue;
            }
            let db = dir.join("conversation_summaries.db");
            if db.is_file()
                && let Err(err) = index.load_db(&db) {
                    eprintln!("agy-memory: skipping {}: {err:#}", db.display());
                }
        }
        index
    }

    fn load_db(&mut self, db: &Path) -> Result<()> {
        let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.busy_timeout(Duration::from_millis(250))?;
        let extended = "SELECT conversation_id, workspace_uris, parent_conversation_id, title,
                               (status LIKE '%RUNNING%' OR not_fully_idle) FROM conversation_summaries";
        let full = "SELECT conversation_id, workspace_uris, parent_conversation_id, title, 0 FROM conversation_summaries";
        let minimal = "SELECT conversation_id, workspace_uris, NULL, NULL, 0 FROM conversation_summaries";
        let mut stmt = match conn.prepare(extended).or_else(|_| conn.prepare(full)) {
            Ok(s) => s,
            Err(_) => conn.prepare(minimal)?,
        };
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<i64>>(4).unwrap_or(None).unwrap_or(0) != 0,
            ))
        })?;
        for row in rows.flatten() {
            let (Some(id), uris, parent, title, active) = row else { continue };
            let meta = ConversationMeta {
                workspace_paths: parse_workspace_uris(uris.as_deref().unwrap_or("")),
                parent_id: parent.filter(|p| !p.trim().is_empty()),
                title: title.filter(|t| !t.trim().is_empty()),
                active,
            };
            self.map.entry(id).or_insert(meta);
        }
        Ok(())
    }

    pub fn insert(&mut self, id: &str, meta: ConversationMeta) {
        self.map.insert(id.to_string(), meta);
    }

    pub fn get(&self, id: &str) -> Option<&ConversationMeta> {
        self.map.get(id)
    }

    pub fn is_subagent(&self, id: &str) -> bool {
        self.map.get(id).is_some_and(|m| m.parent_id.is_some())
    }

    pub fn is_active(&self, id: &str) -> bool {
        self.map.get(id).is_some_and(|m| m.active)
    }

    /// First workspace of the conversation, else of its nearest ancestor.
    pub fn workspace_for(&self, id: &str) -> Option<PathBuf> {
        let mut cur = id.to_string();
        for _ in 0..8 {
            let meta = self.map.get(&cur)?;
            if let Some(ws) = meta.workspace_paths.first() {
                return Some(ws.clone());
            }
            cur = meta.parent_id.clone()?;
        }
        None
    }
}

/// Parse a `workspace_uris` JSON array (`["file:///abs/path", ...]`); also
/// accepts plain paths and a single bare string.
pub fn parse_workspace_uris(raw: &str) -> Vec<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    let items: Vec<String> = match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(arr)) => arr.into_iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        Ok(Value::String(s)) => vec![s],
        _ => vec![raw.to_string()],
    };
    items.iter().filter_map(|s| uri_to_path(s)).collect()
}

/// `file:///a%20b` -> `/a b`; plain absolute paths pass through.
pub fn uri_to_path(s: &str) -> Option<PathBuf> {
    let s = s.trim();
    let path = if let Some(rest) = s.strip_prefix("file://") {
        // Drop an optional authority (`file://localhost/abs`).
        let rest = if rest.starts_with('/') { rest } else { rest.find('/').map(|i| &rest[i..])? };
        percent_decode(rest)
    } else if s.starts_with('/') {
        s.to_string()
    } else {
        return None;
    };
    let trimmed = path.trim_end_matches('/');
    Some(PathBuf::from(if trimmed.is_empty() { "/" } else { trimmed }))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ------------------------------------------------------------ eligibility

#[derive(Debug, Clone)]
pub struct EligibilityOpts {
    pub days: i64,
    pub min_idle_secs: f64,
    pub current_conversation: Option<String>,
    pub include_subagents: bool,
    pub now: DateTime<Utc>,
}

impl EligibilityOpts {
    pub fn new(days: i64, now: DateTime<Utc>) -> Self {
        EligibilityOpts { days, min_idle_secs: MIN_IDLE_SECS, current_conversation: None, include_subagents: false, now }
    }
}

/// Is the session eligible for consolidation (ignoring repo association)?
pub fn is_eligible(
    file: &SessionFile,
    state: Option<&SessionRow>,
    index: &ConversationIndex,
    opts: &EligibilityOpts,
) -> bool {
    if file.size == 0 {
        return false;
    }
    if opts.current_conversation.as_deref() == Some(file.conversation_id.as_str()) {
        return false;
    }
    let now = opts.now.timestamp_millis() as f64 / 1000.0;
    let age = now - file.mtime;
    if age < opts.min_idle_secs {
        return false;
    }
    if age > (opts.days.max(0) as f64) * 86_400.0 {
        return false;
    }
    if !opts.include_subagents && index.is_subagent(&file.conversation_id) {
        return false;
    }
    if index.is_active(&file.conversation_id) {
        return false;
    }
    match state {
        None => true,
        Some(row) => {
            row.consolidated_at.is_none()
                || row.last_mtime.is_none_or(|last| file.mtime > last + 0.5)
        }
    }
}

/// Repo association using only the index (cheap; used by hooks).
pub struct RepoResolver {
    cache: HashMap<PathBuf, String>,
}

impl Default for RepoResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl RepoResolver {
    pub fn new() -> Self {
        RepoResolver { cache: HashMap::new() }
    }

    pub fn repo_for_workspace(&mut self, ws: &Path) -> String {
        if let Some(id) = self.cache.get(ws) {
            return id.clone();
        }
        let id = resolve_repo(ws).repo_id;
        self.cache.insert(ws.to_path_buf(), id.clone());
        id
    }
}

/// Pick the most frequent git root among absolute paths referenced by the
/// transcript, ignoring paths under `ignore` (Antigravity data dirs, temp dirs).
pub fn infer_workspace_from_paths(paths: &[PathBuf], ignore: &[PathBuf], home: &Path) -> Option<PathBuf> {
    let mut counts: HashMap<PathBuf, usize> = HashMap::new();
    let mut dir_cache: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    for p in paths {
        if ignore.iter().any(|i| p.starts_with(i)) {
            continue;
        }
        let mut dir = p.clone();
        while !dir.is_dir() {
            if !dir.pop() {
                break;
            }
        }
        if dir.as_os_str().is_empty() || dir == Path::new("/") || dir == home {
            continue;
        }
        let root = dir_cache.entry(dir.clone()).or_insert_with(|| find_git_root(&dir)).clone();
        if let Some(root) = root
            && root != home && root != Path::new("/") {
                *counts.entry(root).or_default() += 1;
            }
    }
    counts.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))).map(|(root, _)| root)
}

// ---------------------------------------------------------------- parsing

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryRole {
    User,
    Assistant,
    ToolError,
    Checkpoint,
}

impl EntryRole {
    fn label(self) -> &'static str {
        match self {
            EntryRole::User => "USER",
            EntryRole::Assistant => "ASSISTANT",
            EntryRole::ToolError => "TOOL_ERROR",
            EntryRole::Checkpoint => "CHECKPOINT",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranscriptEntry {
    pub step_index: i64,
    pub role: EntryRole,
    pub created_at: Option<String>,
    /// Already redacted.
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ParsedTranscript {
    pub line_count: usize,
    pub bad_lines: usize,
    pub first_ts: Option<String>,
    pub last_ts: Option<String>,
    pub user_turns: usize,
    pub entries: Vec<TranscriptEntry>,
    /// Absolute paths seen in tool-call arguments (for repo inference).
    #[serde(skip)]
    pub path_hints: Vec<PathBuf>,
}

pub fn parse_transcript(path: &Path) -> Result<ParsedTranscript> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let reader = BufReader::new(file);
    let mut out = ParsedTranscript::default();
    for line in reader.split(b'\n') {
        let Ok(bytes) = line else { break };
        if bytes.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        out.line_count += 1;
        let text = String::from_utf8_lossy(&bytes);
        match serde_json::from_str::<Value>(&text) {
            Ok(step) => parse_step(&step, &mut out),
            Err(_) => out.bad_lines += 1,
        }
    }
    Ok(out)
}

/// Count non-blank lines (cheap watermark helper).
pub fn count_lines(path: &Path) -> usize {
    let Ok(file) = File::open(path) else { return 0 };
    BufReader::new(file).split(b'\n').flatten().filter(|l| !l.iter().all(u8::is_ascii_whitespace)).count()
}

fn parse_step(step: &Value, out: &mut ParsedTranscript) {
    let step_type = step.get("type").and_then(Value::as_str).unwrap_or("");
    let step_index = step.get("step_index").and_then(Value::as_i64).unwrap_or(-1);
    let created_at = step.get("created_at").and_then(Value::as_str).map(str::to_string);
    if let Some(ts) = &created_at {
        if out.first_ts.is_none() {
            out.first_ts = Some(ts.clone());
        }
        out.last_ts = Some(ts.clone());
    }
    let content = step.get("content").and_then(Value::as_str).unwrap_or("");
    let push = |out: &mut ParsedTranscript, role: EntryRole, raw: String| {
        let text = redact_text(&raw).trim().to_string();
        if !text.is_empty() {
            out.entries.push(TranscriptEntry { step_index, role, created_at: created_at.clone(), text });
        }
    };
    match step_type {
        "USER_INPUT" => {
            out.user_turns += 1;
            push(out, EntryRole::User, clip(&clean_user_input(content), USER_MAX_CHARS));
        }
        "PLANNER_RESPONSE" => {
            let mut text = clip(content.trim(), ASSISTANT_MAX_CHARS);
            if let Some(calls) = step.get("tool_calls").and_then(Value::as_array) {
                collect_path_hints(calls, &mut out.path_hints);
                let summary = summarize_tool_calls(calls);
                if !summary.is_empty() {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str("[tools] ");
                    text.push_str(&summary);
                }
            }
            push(out, EntryRole::Assistant, text);
        }
        "GENERIC" => {
            let exit_code = step.get("exit_code").and_then(Value::as_i64);
            let status = step.get("status").and_then(Value::as_str).unwrap_or("");
            let error = step.get("error").and_then(Value::as_str).unwrap_or("");
            let failed = exit_code.is_some_and(|c| c != 0) || status == "ERROR" || !error.is_empty();
            if failed {
                let mut text = String::new();
                if let Some(code) = exit_code.filter(|c| *c != 0) {
                    text.push_str(&format!("exit_code={code}: "));
                }
                let body = if !error.is_empty() { error.to_string() } else { tool_output_body(content) };
                text.push_str(&clip(body.trim(), TOOL_ERROR_MAX_CHARS));
                push(out, EntryRole::ToolError, text);
            }
        }
        "CHECKPOINT" => push(out, EntryRole::Checkpoint, clip(content.trim(), CHECKPOINT_MAX_CHARS)),
        _ => {}
    }
}

/// Keep the `<USER_REQUEST>` body; drop harness metadata blocks.
pub fn clean_user_input(content: &str) -> String {
    if let (Some(start), Some(end)) = (content.find("<USER_REQUEST>"), content.rfind("</USER_REQUEST>"))
        && end > start {
            return content[start + "<USER_REQUEST>".len()..end].trim().to_string();
        }
    let mut text = content.to_string();
    for tag in ["ADDITIONAL_METADATA", "USER_SETTINGS_CHANGE", "EPHEMERAL_MESSAGE", "SYSTEM_MESSAGE"] {
        text = strip_tag_blocks(&text, tag);
    }
    text.trim().to_string()
}

fn strip_tag_blocks(text: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        out.push_str(&rest[..start]);
        match rest[start..].find(&close) {
            Some(end) => rest = &rest[start + end + close.len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Tool step content starts with `Created At: ...\nCompleted At: ...\n`; for
/// commands the interesting part follows `Command output:`.
fn tool_output_body(content: &str) -> String {
    if let Some(idx) = content.find("Command output:") {
        return content[idx + "Command output:".len()..].replace('\r', "");
    }
    content
        .lines()
        .filter(|l| !l.starts_with("Created At:") && !l.starts_with("Completed At:"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Tool-call argument values are JSON-encoded strings (`"\"npm test\""`).
fn decode_arg(v: &Value) -> String {
    match v {
        Value::String(s) => match serde_json::from_str::<Value>(s) {
            Ok(Value::String(inner)) => inner,
            _ => s.clone(),
        },
        other => other.to_string(),
    }
}

fn summarize_tool_calls(calls: &[Value]) -> String {
    let mut parts = Vec::new();
    let mut skipped = 0usize;
    for call in calls {
        let name = call.get("name").and_then(Value::as_str).unwrap_or("tool");
        if NOISE_TOOLS.contains(&name) {
            continue;
        }
        if parts.len() >= MAX_TOOLS_PER_STEP {
            skipped += 1;
            continue;
        }
        let args = call.get("args").and_then(Value::as_object);
        let key_arg = args.and_then(|a| {
            ["CommandLine", "Path", "AbsolutePath", "TargetFile", "Query", "query", "Url", "SearchPath", "Pattern", "ToolName"]
                .iter()
                .find_map(|k| a.get(*k))
                .map(decode_arg)
        });
        match key_arg {
            Some(arg) => parts.push(format!("{name}({})", clip(&arg.replace('\n', " "), TOOL_ARG_MAX_CHARS))),
            None => parts.push(name.to_string()),
        }
    }
    if skipped > 0 {
        parts.push(format!("+{skipped} more"));
    }
    parts.join("; ")
}

fn collect_path_hints(calls: &[Value], hints: &mut Vec<PathBuf>) {
    for call in calls {
        let Some(args) = call.get("args").and_then(Value::as_object) else { continue };
        for (key, v) in args {
            let value = decode_arg(v);
            let lk = key.to_ascii_lowercase();
            if lk == "commandline" || lk == "content" || lk.contains("message") || lk.contains("prompt") {
                continue;
            }
            let first = value.split_whitespace().next().unwrap_or("");
            if first.starts_with('/') && first.len() > 1 && hints.len() < 2000 {
                hints.push(PathBuf::from(first.trim_end_matches(['"', '\'', ',', ';'])));
            }
        }
    }
}

/// Char-boundary-safe clip with an ellipsis marker.
pub fn clip(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push_str(" …[truncated]");
    out
}

/// Render the parsed transcript as compact text for the Phase 1 prompt,
/// keeping the head and the (more decisive) tail within `max_chars`.
pub fn render_transcript(parsed: &ParsedTranscript, max_chars: usize) -> String {
    let lines: Vec<String> = parsed
        .entries
        .iter()
        .map(|e| {
            let ts = e.created_at.as_deref().unwrap_or("?");
            format!("[{ts}] {}: {}", e.role.label(), e.text)
        })
        .collect();
    let full = lines.join("\n\n");
    let total = full.chars().count();
    if total <= max_chars {
        return full;
    }
    let head_budget = max_chars * 2 / 5;
    let tail_budget = max_chars - head_budget;
    let head: String = full.chars().take(head_budget).collect();
    let tail: String = full.chars().skip(total - tail_budget).collect();
    format!(
        "{head}\n\n[... {} chars of the middle of this transcript omitted ...]\n\n{tail}",
        total - head_budget - tail_budget
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn write_transcript(brain: &Path, id: &str, lines: &[Value]) -> PathBuf {
        let dir = brain.join(id).join(".system_generated/logs");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("transcript.jsonl");
        let mut f = File::create(&path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
        path
    }

    #[test]
    fn parses_real_shaped_steps_and_redacts() {
        let tmp = TempDir::new().unwrap();
        let lines = vec![
            serde_json::json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-23T08:00:00Z",
                "content":"<USER_REQUEST>\n修复 bug, key sk-proj-abcdefghijklmnopqrstuvwxyz0123456789 <private>my secret</private>\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: x\n</ADDITIONAL_METADATA>"}),
            serde_json::json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-23T08:00:01Z",
                "thinking":"hidden chain of thought","content":"先看代码。",
                "tool_calls":[{"name":"run_command","args":{"CommandLine":"\"cargo test\"","Cwd":"\"/work/repo\""}},{"name":"update_focus","args":{"focus":"\"x\""}},{"name":"read_file","args":{"Path":"\"/work/repo/src/lib.rs\""}}]}),
            serde_json::json!({"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","exit_code":101,"created_at":"2026-12-23T08:00:02Z",
                "content":"Created At: a\nCompleted At: b\nCommand exited with code 101.\n\nCommand output:\nerror[E0308]: mismatched types\r\n"}),
            serde_json::json!({"step_index":3,"source":"MODEL","type":"GENERIC","status":"DONE","exit_code":0,"created_at":"2026-12-23T08:00:03Z","content":"ok output"}),
            serde_json::json!({"step_index":4,"source":"MODEL","type":"GENERIC","status":"ERROR","error":"GenerateContent failed","created_at":"2026-12-23T08:00:04Z","content":"x"}),
            serde_json::json!({"step_index":5,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-12-23T08:00:05Z","content":"noise"}),
            serde_json::json!({"step_index":6,"source":"SYSTEM","type":"CHECKPOINT","status":"DONE","created_at":"2026-12-23T08:00:06Z","content":"# Resuming\nsummary <agy-memory-context>old memory</agy-memory-context> done"}),
        ];
        let path = write_transcript(tmp.path(), "c1", &lines);
        // A corrupt line must not abort parsing.
        fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{not json\n").unwrap();

        let parsed = parse_transcript(&path).unwrap();
        assert_eq!(parsed.line_count, 8);
        assert_eq!(parsed.bad_lines, 1);
        assert_eq!(parsed.user_turns, 1);
        assert_eq!(parsed.first_ts.as_deref(), Some("2026-12-23T08:00:00Z"));
        let roles: Vec<_> = parsed.entries.iter().map(|e| e.role).collect();
        assert_eq!(
            roles,
            vec![EntryRole::User, EntryRole::Assistant, EntryRole::ToolError, EntryRole::ToolError, EntryRole::Checkpoint]
        );
        let rendered = render_transcript(&parsed, 100_000);
        assert!(rendered.contains("修复 bug"));
        assert!(!rendered.contains("sk-proj-abcdefghijklmnopqrstuvwxyz0123456789"));
        assert!(!rendered.contains("my secret"));
        assert!(!rendered.contains("old memory"));
        assert!(!rendered.contains("ADDITIONAL_METADATA"));
        assert!(!rendered.contains("hidden chain of thought"));
        assert!(rendered.contains("run_command(cargo test)"));
        assert!(rendered.contains("read_file(/work/repo/src/lib.rs)"));
        assert!(!rendered.contains("update_focus"));
        assert!(rendered.contains("exit_code=101: error[E0308]: mismatched types"));
        assert!(rendered.contains("GenerateContent failed"));
        assert!(!rendered.contains("ok output"));
        assert!(!rendered.contains("noise"));
        assert!(parsed.path_hints.contains(&PathBuf::from("/work/repo")));
        assert_eq!(count_lines(&path), 8);
    }

    #[test]
    fn render_truncates_middle() {
        let mut parsed = ParsedTranscript::default();
        for i in 0..200 {
            parsed.entries.push(TranscriptEntry {
                step_index: i,
                role: EntryRole::User,
                created_at: None,
                text: format!("message number {i} {}", "x".repeat(50)),
            });
        }
        let out = render_transcript(&parsed, 2000);
        assert!(out.chars().count() < 2200);
        assert!(out.contains("message number 0 "));
        assert!(out.contains("message number 199 "));
        assert!(out.contains("omitted"));
    }

    #[test]
    fn discovery_and_eligibility() {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join(".gemini/antigravity/brain");
        let cli = tmp.path().join(".gemini/antigravity-cli/brain");
        let line = serde_json::json!({"type":"USER_INPUT","content":"hi"});
        write_transcript(&app, "a", std::slice::from_ref(&line));
        write_transcript(&cli, "b", std::slice::from_ref(&line));
        // Empty transcript and dir without transcript are ignored.
        let empty = app.join("e/.system_generated/logs");
        fs::create_dir_all(&empty).unwrap();
        File::create(empty.join("transcript.jsonl")).unwrap();
        fs::create_dir_all(app.join("no-transcript")).unwrap();

        let sessions = discover_sessions(&[app.clone(), cli.clone(), tmp.path().join("missing")]);
        let ids: HashSet<_> = sessions.iter().map(|s| s.conversation_id.as_str()).collect();
        assert_eq!(ids, HashSet::from(["a", "b"]));
        let b = sessions.iter().find(|s| s.conversation_id == "b").unwrap();
        assert!(b.app_data_dir.ends_with(".gemini/antigravity-cli"));

        let a = sessions.iter().find(|s| s.conversation_id == "a").unwrap().clone();
        let mut index = ConversationIndex::default();
        let now = DateTime::<Utc>::from_timestamp(a.mtime as i64, 0).unwrap();
        let mut opts = EligibilityOpts::new(7, now);
        // Too fresh.
        assert!(!is_eligible(&a, None, &index, &opts));
        opts.now = now + chrono::Duration::seconds(600);
        assert!(is_eligible(&a, None, &index, &opts));
        // Current conversation is skipped.
        opts.current_conversation = Some("a".into());
        assert!(!is_eligible(&a, None, &index, &opts));
        opts.current_conversation = None;
        // Outside the window.
        opts.now = now + chrono::Duration::days(8);
        assert!(!is_eligible(&a, None, &index, &opts));
        opts.now = now + chrono::Duration::seconds(600);
        // Already consolidated at this mtime -> not eligible; newer mtime -> eligible.
        let mut row = SessionRow {
            conversation_id: "a".into(),
            source_path: None,
            repo_id: None,
            last_mtime: Some(a.mtime),
            last_line_count: Some(1),
            consolidated_at: Some("2026-01-01T00:00:00Z".into()),
            status: Some("consolidated".into()),
            run_id: None,
        };
        assert!(!is_eligible(&a, Some(&row), &index, &opts));
        row.last_mtime = Some(a.mtime - 10.0);
        assert!(is_eligible(&a, Some(&row), &index, &opts));
        // Pending (abandoned run) rows stay eligible.
        row.last_mtime = Some(a.mtime);
        row.consolidated_at = None;
        assert!(is_eligible(&a, Some(&row), &index, &opts));
        // Subagent conversations are skipped by default.
        index.insert("a", ConversationMeta { parent_id: Some("p".into()), ..Default::default() });
        assert!(!is_eligible(&a, None, &index, &opts));
        opts.include_subagents = true;
        assert!(is_eligible(&a, None, &index, &opts));
        // Conversations Antigravity reports as running are skipped.
        index.insert("a", ConversationMeta { active: true, ..Default::default() });
        assert!(!is_eligible(&a, None, &index, &opts));
    }

    #[test]
    fn index_reads_summaries_db_and_inherits_parent_workspace() {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("app");
        fs::create_dir_all(&app).unwrap();
        let conn = Connection::open(app.join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id text, title text, workspace_uris text NOT NULL,
                parent_conversation_id text NOT NULL DEFAULT '', status text NOT NULL DEFAULT '',
                not_fully_idle numeric NOT NULL DEFAULT false, PRIMARY KEY(conversation_id));
             INSERT INTO conversation_summaries VALUES ('p', 'Parent', '[\"file:///root/my%20repo\"]', '', 'CASCADE_RUN_STATUS_IDLE', 0);
             INSERT INTO conversation_summaries VALUES ('c', '', '', 'p', 'CASCADE_RUN_STATUS_RUNNING', 0);
             INSERT INTO conversation_summaries VALUES ('n', '', '[]', '', 'CASCADE_RUN_STATUS_IDLE', 1);",
        )
        .unwrap();
        drop(conn);
        let index = ConversationIndex::load(&[app.clone(), app.clone(), tmp.path().join("missing")]);
        assert_eq!(index.workspace_for("p"), Some(PathBuf::from("/root/my repo")));
        assert_eq!(index.workspace_for("c"), Some(PathBuf::from("/root/my repo")));
        assert!(index.is_subagent("c"));
        assert!(!index.is_subagent("p"));
        assert_eq!(index.workspace_for("n"), None);
        assert_eq!(index.workspace_for("unknown"), None);
        assert_eq!(index.get("p").unwrap().title.as_deref(), Some("Parent"));
        assert!(!index.is_active("p"));
        assert!(index.is_active("c"));
        assert!(index.is_active("n"));
    }

    #[test]
    fn workspace_uri_parsing() {
        assert_eq!(parse_workspace_uris(r#"["file:///a/b/", "file://localhost/c"]"#), vec![PathBuf::from("/a/b"), PathBuf::from("/c")]);
        assert_eq!(parse_workspace_uris("/plain/path"), vec![PathBuf::from("/plain/path")]);
        assert!(parse_workspace_uris("").is_empty());
        assert!(parse_workspace_uris("[\"relative\"]").is_empty());
        assert_eq!(uri_to_path("file:///x%2"), Some(PathBuf::from("/x%2")));
    }

    #[test]
    fn infers_workspace_from_tool_paths() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("work/repo");
        crate::repo_id::tests::fake_git(&repo, None);
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(home.join(".gemini/x")).unwrap();
        crate::repo_id::tests::fake_git(&home.join(".gemini/x"), None);
        let paths = vec![
            repo.join("src/lib.rs"),
            repo.join("src/missing.rs"),
            repo.clone(),
            home.join(".gemini/x/y"),
            home.join(".gemini/x/z"),
            home.join(".gemini/x/w"),
            PathBuf::from("/proc/whatever"),
        ];
        let ignore = vec![home.join(".gemini"), PathBuf::from("/proc")];
        assert_eq!(infer_workspace_from_paths(&paths, &ignore, &home), Some(repo));
        assert_eq!(infer_workspace_from_paths(&[], &ignore, &home), None);
    }

    #[test]
    fn user_input_cleaning() {
        assert_eq!(clean_user_input("<USER_REQUEST>\n do it \n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>"), "do it");
        assert_eq!(clean_user_input("plain <ADDITIONAL_METADATA>meta</ADDITIONAL_METADATA> text"), "plain  text");
        assert_eq!(clip("你好世界", 2), "你好 …[truncated]");
    }
}
