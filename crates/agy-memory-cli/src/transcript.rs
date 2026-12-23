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

use std::collections::{HashMap, HashSet, VecDeque};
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
use crate::state_db::{SessionRow, parse_utc_timestamp};

/// Sessions modified more recently than this are considered still active.
pub const MIN_IDLE_SECS: f64 = 120.0;
/// Default UTF-8 byte budget for a rendered Phase 1 session transcript
/// (fits inside one `read_file` 46,080-byte / 800-line window with prompt framing).
pub const DEFAULT_PHASE1_MAX_CHARS: usize = crate::config::DEFAULT_PHASE1_MAX_CHARS;
/// Default rendered line ceiling per Phase 1 transcript so staged files stay <= 760 lines.
pub const DEFAULT_PHASE1_MAX_LINES: usize = 720;
/// Max characters retained for a single successful tool output (~1k tokens).
pub const TOOL_OUTPUT_MAX_CHARS: usize = 4_000;
/// Max lines retained for a single successful tool output so one tool call cannot starve the line budget.
pub const TOOL_OUTPUT_MAX_LINES: usize = 120;
/// Max characters for any single rendered evidence row.
pub const MAX_ROW_CHARS: usize = 6_000;
/// Skip pathological JSONL lines exceeding 1 MiB.
const MAX_LINE_BYTES: usize = 1024 * 1024;
const USER_MAX_CHARS: usize = 6_000;
const ASSISTANT_MAX_CHARS: usize = 4_000;
const TOOL_ERROR_MAX_CHARS: usize = 3_000;
const CHECKPOINT_MAX_CHARS: usize = 4_000;
const TOOL_ARG_MAX_CHARS: usize = 160;
const MAX_TOOLS_PER_STEP: usize = 6;
const OMITTED_MARKER: &str = "[... response items omitted ...]";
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

fn is_windows_drive_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
}

/// `file:///a%20b` -> `/a b`, `file:///C%3A/a%20b` -> `C:\a b` (on Windows) / `C:/a b` (on Unix);
/// plain absolute paths pass through.
pub fn uri_to_path(s: &str) -> Option<PathBuf> {
    let s = s.trim();
    let mut path = if let Some(rest) = s.strip_prefix("file://") {
        // Drop an optional authority (`file://localhost/abs`).
        let rest = if rest.starts_with('/') { rest } else { rest.find('/').map(|i| &rest[i..])? };
        let decoded = percent_decode(rest);
        if decoded.len() >= 4 && decoded.starts_with('/') && is_windows_drive_path(&decoded[1..]) {
            decoded[1..].to_string()
        } else {
            decoded
        }
    } else if s.starts_with('/') || is_windows_drive_path(s) {
        s.to_string()
    } else {
        return None;
    };
    let is_drive = is_windows_drive_path(&path);
    if is_drive && cfg!(windows) {
        path = path.replace('/', "\\");
    }
    let trimmed = if is_drive {
        let t = path.trim_end_matches(['/', '\\']);
        if t.len() == 2 && t.ends_with(':') {
            format!("{t}{}", if cfg!(windows) { '\\' } else { '/' })
        } else {
            t.to_string()
        }
    } else {
        let t = path.trim_end_matches('/');
        if t.is_empty() { "/".to_string() } else { t.to_string() }
    };
    Some(PathBuf::from(trimmed))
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
            let mtime_advanced = row.last_mtime.is_none_or(|last| file.mtime > last + 0.5);
            if let Some(retry_str) = row.retry_after.as_deref()
                && let Some(retry_at) = parse_utc_timestamp(retry_str)
                && retry_at > opts.now
                && !mtime_advanced
            {
                return false;
            }
            row.consolidated_at.is_none() || mtime_advanced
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
        if dir.as_os_str().is_empty() || dir.parent().is_none() || dir == home {
            continue;
        }
        let root = dir_cache.entry(dir.clone()).or_insert_with(|| find_git_root(&dir)).clone();
        if let Some(root) = root
            && root != home && root.parent().is_some() {
                *counts.entry(root).or_default() += 1;
            }
    }
    counts.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))).map(|(root, _)| root)
}

// ---------------------------------------------------------------- parsing

/// Codex V2-style evidence provenance tiers, ordered highest to lowest priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceTier {
    Human,
    Final,
    OtherAgent,
    Commentary,
    ToolError,
    Tool,
}

impl EvidenceTier {
    pub const ALL_BY_PRIORITY: [EvidenceTier; 6] = [
        EvidenceTier::Human,
        EvidenceTier::Final,
        EvidenceTier::OtherAgent,
        EvidenceTier::Commentary,
        EvidenceTier::ToolError,
        EvidenceTier::Tool,
    ];

    fn label(self) -> &'static str {
        match self {
            EvidenceTier::Human => "human user",
            EvidenceTier::Final => "assistant final",
            EvidenceTier::OtherAgent => "other agent",
            EvidenceTier::Commentary => "assistant commentary",
            EvidenceTier::ToolError => "tool error",
            EvidenceTier::Tool => "tool",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranscriptEntry {
    pub step_index: i64,
    pub tier: EvidenceTier,
    pub created_at: Option<String>,
    /// Already redacted.
    pub text: String,
}

#[derive(Debug, Clone, Default)]
struct PendingToolCall {
    name: String,
    question_summary: Option<String>,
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
    let mut pending_calls: VecDeque<PendingToolCall> = VecDeque::new();
    for line in reader.split(b'\n') {
        let Ok(bytes) = line else { break };
        if bytes.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        out.line_count += 1;
        if bytes.len() > MAX_LINE_BYTES {
            out.bad_lines += 1;
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        match serde_json::from_str::<Value>(&text) {
            Ok(step) => parse_step(&step, &mut out, &mut pending_calls),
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

fn summarize_ask_question(args: Option<&serde_json::Map<String, Value>>) -> Option<String> {
    let raw = args?.get("questions")?;
    let parsed: Value = match raw {
        Value::String(s) => serde_json::from_str(s).ok()?,
        other => other.clone(),
    };
    let arr = parsed.as_array()?;
    let qs: Vec<String> = arr
        .iter()
        .filter_map(|item| item.get("question").and_then(Value::as_str).map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .collect();
    (!qs.is_empty()).then(|| qs.join(" | "))
}

fn looks_like_ask_question_reply(body: &str) -> bool {
    let trimmed = body.trim_start();
    trimmed.starts_with("Duration:") && trimmed.contains("\nA1:")
}

fn looks_like_subagent_notification(body: &str) -> bool {
    let trimmed = body.trim_start();
    trimmed.starts_with("<subagent_notification>")
        || (trimmed.starts_with("Message Type:") && trimmed.contains("Sender:"))
}

fn parse_step(step: &Value, out: &mut ParsedTranscript, pending_calls: &mut VecDeque<PendingToolCall>) {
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
    let push = |out: &mut ParsedTranscript, tier: EvidenceTier, raw: String| {
        let clipped = clip(raw.trim(), MAX_ROW_CHARS);
        let text = redact_text(&clipped).trim().to_string();
        if !text.is_empty() {
            out.entries.push(TranscriptEntry { step_index, tier, created_at: created_at.clone(), text });
        }
    };
    match step_type {
        "USER_INPUT" => {
            pending_calls.clear();
            let cleaned = clean_user_input(content);
            if looks_like_subagent_notification(&cleaned) {
                push(out, EvidenceTier::OtherAgent, clip(&cleaned, CHECKPOINT_MAX_CHARS));
            } else {
                out.user_turns += 1;
                push(out, EvidenceTier::Human, clip(&cleaned, USER_MAX_CHARS));
            }
        }
        "PLANNER_RESPONSE" => {
            pending_calls.clear();
            let calls = step.get("tool_calls").and_then(Value::as_array);
            let has_calls = calls.is_some_and(|c| !c.is_empty());
            let mut text = clip(content.trim(), ASSISTANT_MAX_CHARS);
            if let Some(calls) = calls {
                collect_path_hints(calls, &mut out.path_hints);
                for call in calls {
                    let name = call.get("name").and_then(Value::as_str).unwrap_or("tool").to_string();
                    let question_summary = if name == "ask_question" {
                        summarize_ask_question(call.get("args").and_then(Value::as_object))
                    } else {
                        None
                    };
                    pending_calls.push_back(PendingToolCall { name, question_summary });
                }
                let summary = summarize_tool_calls(calls);
                if !summary.is_empty() {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str("[tools] ");
                    text.push_str(&summary);
                }
            }
            let tier = if has_calls { EvidenceTier::Commentary } else { EvidenceTier::Final };
            push(out, tier, text);
        }
        "GENERIC" => {
            let pending = pending_calls.pop_front();
            let exit_code = step.get("exit_code").and_then(Value::as_i64);
            let status = step.get("status").and_then(Value::as_str).unwrap_or("");
            let error = step.get("error").and_then(Value::as_str).unwrap_or("");
            let failed = exit_code.is_some_and(|c| c != 0) || status == "ERROR" || !error.is_empty();
            let body = if !error.is_empty() {
                error.to_string()
            } else {
                tool_output_body(content)
            };
            let trimmed_body = body.trim();
            if failed {
                let mut text = String::new();
                if let Some(code) = exit_code.filter(|c| *c != 0) {
                    text.push_str(&format!("exit_code={code}: "));
                }
                text.push_str(&clip(trimmed_body, TOOL_ERROR_MAX_CHARS));
                push(out, EvidenceTier::ToolError, text);
            } else if pending.as_ref().is_some_and(|p| p.name == "ask_question")
                || looks_like_ask_question_reply(trimmed_body)
            {
                let text = match pending.and_then(|p| p.question_summary) {
                    Some(q) => format!("Assistant question: {q}\nHuman reply: {}", clip(trimmed_body, USER_MAX_CHARS)),
                    None => format!("Human reply: {}", clip(trimmed_body, USER_MAX_CHARS)),
                };
                push(out, EvidenceTier::Human, text);
            } else if pending
                .as_ref()
                .is_some_and(|p| matches!(p.name.as_str(), "invoke_subagent" | "send_message"))
                || looks_like_subagent_notification(trimmed_body)
            {
                push(out, EvidenceTier::OtherAgent, clip(trimmed_body, TOOL_OUTPUT_MAX_CHARS));
            } else if let Some(p) = pending.as_ref().filter(|p| NOISE_TOOLS.contains(&p.name.as_str())) {
                let _ = p;
            } else if !trimmed_body.is_empty() {
                let prefix = pending
                    .as_ref()
                    .map(|p| format!("[{}] ", p.name))
                    .unwrap_or_default();
                let line_capped = clip_lines(trimmed_body, TOOL_OUTPUT_MAX_LINES);
                push(
                    out,
                    EvidenceTier::Tool,
                    format!("{prefix}{}", clip(&line_capped, TOOL_OUTPUT_MAX_CHARS)),
                );
            }
        }
        "CHECKPOINT" => {
            pending_calls.clear();
            push(out, EvidenceTier::OtherAgent, clip(content.trim(), CHECKPOINT_MAX_CHARS));
        }
        "SYSTEM_MESSAGE" if looks_like_subagent_notification(content) => {
            push(out, EvidenceTier::OtherAgent, clip(content.trim(), CHECKPOINT_MAX_CHARS));
        }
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
            let trimmed = value.trim().trim_end_matches(['"', '\'', ',', ';']);
            let first = value.split_whitespace().next().unwrap_or("");
            if hints.len() < 2000 {
                if first.starts_with('/') && first.len() > 1 {
                    hints.push(PathBuf::from(first.trim_end_matches(['"', '\'', ',', ';'])));
                } else if is_windows_drive_path(trimmed) {
                    hints.push(PathBuf::from(trimmed));
                }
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

/// Line-count clip keeping head + tail lines when a verbose tool output exceeds `max_lines`.
pub fn clip_lines(s: &str, max_lines: usize) -> String {
    if max_lines == 0 {
        return String::new();
    }
    let lines: Vec<&str> = s.lines().collect();
    if lines.len() <= max_lines {
        return s.to_string();
    }
    let head = max_lines / 2;
    let tail = max_lines.saturating_sub(head + 1);
    let mut out = Vec::with_capacity(max_lines);
    out.extend_from_slice(&lines[..head]);
    out.push("…[lines omitted]…");
    if tail > 0 {
        out.extend_from_slice(&lines[lines.len() - tail..]);
    }
    out.join("\n")
}

/// UTF-8 byte-boundary-safe clip with an ellipsis marker, guaranteeing `out.len() <= max_bytes`.
fn clip_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    const SUFFIX: &str = " …[truncated]";
    if max_bytes <= SUFFIX.len() {
        let mut end = max_bytes;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        return s[..end].to_string();
    }
    let mut end = max_bytes - SUFFIX.len();
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    out.push_str(SUFFIX);
    out
}

fn count_str_lines(s: &str) -> usize {
    if s.is_empty() { 0 } else { s.bytes().filter(|&b| b == b'\n').count() + 1 }
}

/// Render parsed transcript using Codex V2-style tiered provenance budgeting:
/// selects newest evidence first within each priority tier (`Human > Final >
/// OtherAgent > Commentary > ToolError > Tool`), then renders selected items in
/// original chronological order while collapsing omitted gaps.
///
/// Enforces BOTH a UTF-8 byte ceiling (`max_bytes`) and a line ceiling
/// (`DEFAULT_PHASE1_MAX_LINES`) so staged files fit inside a single `read_file` call.
pub fn render_transcript(parsed: &ParsedTranscript, max_bytes: usize) -> String {
    render_transcript_bounded(parsed, max_bytes, DEFAULT_PHASE1_MAX_LINES)
}

pub fn render_transcript_bounded(parsed: &ParsedTranscript, max_bytes: usize, max_lines: usize) -> String {
    let rows: Vec<(EvidenceTier, String)> = parsed
        .entries
        .iter()
        .map(|e| {
            let ts = e.created_at.as_deref().unwrap_or("?");
            let formatted = format!("[{} | {ts}]\n{}", e.tier.label(), e.text);
            (e.tier, clip(&formatted, MAX_ROW_CHARS))
        })
        .collect();

    if rows.is_empty() || max_bytes == 0 || max_lines == 0 {
        return String::new();
    }

    let separator_bytes = 2usize; // "\n\n"
    let separator_lines = 1usize; // one blank line between chunks
    let omitted_bytes = OMITTED_MARKER.len() + separator_bytes;
    let total_bytes: usize = rows
        .iter()
        .map(|(_, s)| s.len() + separator_bytes)
        .sum::<usize>()
        .saturating_sub(separator_bytes);
    let total_lines: usize = rows
        .iter()
        .map(|(_, s)| count_str_lines(s) + separator_lines)
        .sum::<usize>()
        .saturating_sub(separator_lines);
    if total_bytes <= max_bytes && total_lines <= max_lines {
        return rows.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join("\n\n");
    }

    // Reserve headroom for omitted markers inserted between dropped spans.
    let mut remaining_bytes = max_bytes.saturating_sub(omitted_bytes);
    let mut remaining_lines = max_lines.saturating_sub(2);
    let mut selected: Vec<Option<String>> = vec![None; rows.len()];

    for tier in EvidenceTier::ALL_BY_PRIORITY {
        for (idx, (row_tier, text)) in rows.iter().enumerate().rev() {
            if *row_tier != tier || remaining_bytes < 24 || remaining_lines < 2 {
                continue;
            }
            let row_lines = count_str_lines(text);
            let chosen = if text.len() + separator_bytes <= remaining_bytes && row_lines + separator_lines <= remaining_lines {
                text.clone()
            } else if tier == EvidenceTier::Tool && remaining_bytes > 64 && remaining_lines > 4 {
                // Only trim low-tier tool outputs to fill residual budget.
                let line_trimmed = clip_lines(text, remaining_lines.saturating_sub(separator_lines + 1));
                clip_bytes(&line_trimmed, remaining_bytes.saturating_sub(separator_bytes))
            } else {
                continue;
            };
            let used_bytes = chosen.len() + separator_bytes;
            let used_lines = count_str_lines(&chosen) + separator_lines;
            if used_bytes > remaining_bytes || used_lines > remaining_lines {
                continue;
            }
            remaining_bytes = remaining_bytes.saturating_sub(used_bytes);
            remaining_lines = remaining_lines.saturating_sub(used_lines);
            selected[idx] = Some(chosen);
        }
    }

    let mut chunks = Vec::new();
    let mut in_gap = false;
    for slot in selected {
        match slot {
            Some(text) => {
                chunks.push(text);
                in_gap = false;
            }
            None if !in_gap => {
                chunks.push(OMITTED_MARKER.to_string());
                in_gap = true;
            }
            None => {}
        }
    }
    let mut rendered = chunks.join("\n\n");
    if count_str_lines(&rendered) > max_lines {
        rendered = clip_lines(&rendered, max_lines);
    }
    if rendered.len() > max_bytes {
        return clip_bytes(&rendered, max_bytes);
    }
    rendered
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
                "tool_calls":[{"name":"run_command","args":{"CommandLine":"\"cargo test\"","Cwd":"\"/work/repo\""}},{"name":"update_focus","args":{"focus":"\"x\""}},{"name":"read_file","args":{"Path":"\"/work/repo/src/lib.rs\""}},{"name":"ask_question","args":{"questions":[{"question":"用哪种策略？"}]}}]}),
            serde_json::json!({"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","exit_code":101,"created_at":"2026-12-23T08:00:02Z",
                "content":"Created At: a\nCompleted At: b\nCommand exited with code 101.\n\nCommand output:\nerror[E0308]: mismatched types\r\n"}),
            serde_json::json!({"step_index":3,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-12-23T08:00:03Z","content":"ok update_focus"}),
            serde_json::json!({"step_index":4,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-12-23T08:00:04Z","content":"Created At: a\nCompleted At: b\npub fn demo() -> i32 { 42 }"}),
            serde_json::json!({"step_index":5,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-12-23T08:00:05Z","content":"Duration: 5s\nA1: (Recommended) 分层保留"}),
            serde_json::json!({"step_index":6,"source":"MODEL","type":"GENERIC","status":"ERROR","error":"GenerateContent failed","created_at":"2026-12-23T08:00:06Z","content":"x"}),
            serde_json::json!({"step_index":7,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-12-23T08:00:07Z","content":"noise"}),
            serde_json::json!({"step_index":8,"source":"SYSTEM","type":"CHECKPOINT","status":"DONE","created_at":"2026-12-23T08:00:08Z","content":"# Resuming\nsummary <agy-memory-context>old memory</agy-memory-context> done"}),
        ];
        let path = write_transcript(tmp.path(), "c1", &lines);
        // A corrupt line must not abort parsing.
        fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{not json\n").unwrap();

        let parsed = parse_transcript(&path).unwrap();
        assert_eq!(parsed.line_count, 10);
        assert_eq!(parsed.bad_lines, 1);
        assert_eq!(parsed.user_turns, 1);
        assert_eq!(parsed.first_ts.as_deref(), Some("2026-12-23T08:00:00Z"));
        let tiers: Vec<_> = parsed.entries.iter().map(|e| e.tier).collect();
        assert_eq!(
            tiers,
            vec![
                EvidenceTier::Human,
                EvidenceTier::Commentary,
                EvidenceTier::ToolError,
                EvidenceTier::Tool,
                EvidenceTier::Human,
                EvidenceTier::ToolError,
                EvidenceTier::OtherAgent,
            ]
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
        assert!(!rendered.contains("ok update_focus"));
        assert!(rendered.contains("exit_code=101: error[E0308]: mismatched types"));
        assert!(rendered.contains("[read_file] pub fn demo() -> i32 { 42 }"));
        assert!(rendered.contains("Assistant question: 用哪种策略？"));
        assert!(rendered.contains("Human reply: Duration: 5s\nA1: (Recommended) 分层保留"));
        assert!(rendered.contains("GenerateContent failed"));
        assert!(!rendered.contains("noise"));
        assert!(parsed.path_hints.contains(&PathBuf::from("/work/repo")));
        assert_eq!(count_lines(&path), 10);
    }

    #[test]
    fn render_prioritizes_tiers_and_keeps_chronological_order() {
        let parsed = ParsedTranscript {
            entries: vec![
                TranscriptEntry {
                    step_index: 0,
                    tier: EvidenceTier::Human,
                    created_at: Some("t0".into()),
                    text: "HUMAN_EARLY_REQUEST".into(),
                },
                TranscriptEntry {
                    step_index: 1,
                    tier: EvidenceTier::Tool,
                    created_at: Some("t1".into()),
                    text: format!("TOOL_BULK {}", "x".repeat(600)),
                },
                TranscriptEntry {
                    step_index: 2,
                    tier: EvidenceTier::Human,
                    created_at: Some("t2".into()),
                    text: "HUMAN_LATE_CORRECTION".into(),
                },
                TranscriptEntry {
                    step_index: 3,
                    tier: EvidenceTier::Final,
                    created_at: Some("t3".into()),
                    text: "ASSISTANT_FINAL_ANSWER".into(),
                },
            ],
            ..Default::default()
        };
        let out = render_transcript(&parsed, 195);
        assert!(out.chars().count() <= 195, "len={}", out.chars().count());
        assert!(out.contains("HUMAN_EARLY_REQUEST"), "{out}");
        assert!(out.contains("HUMAN_LATE_CORRECTION"), "{out}");
        assert!(out.contains("ASSISTANT_FINAL_ANSWER"), "{out}");
        assert!(!out.contains("TOOL_BULK"), "low-tier tool output should drop first when budget only fits high tiers: {out}");
        assert!(out.contains(OMITTED_MARKER), "{out}");
        let p0 = out.find("HUMAN_EARLY_REQUEST").unwrap();
        let p2 = out.find("HUMAN_LATE_CORRECTION").unwrap();
        let p3 = out.find("ASSISTANT_FINAL_ANSWER").unwrap();
        assert!(p0 < p2 && p2 < p3, "chronological order must be preserved");
    }

    #[test]
    fn render_enforces_utf8_byte_and_line_limits_for_single_read_file() {
        let mut entries = Vec::new();
        for i in 0..40 {
            entries.push(TranscriptEntry {
                step_index: i * 2,
                tier: EvidenceTier::Human,
                created_at: Some(format!("t{i}")),
                text: format!("中文需求第{i}条：请保持简洁并输出验证命令。"),
            });
            entries.push(TranscriptEntry {
                step_index: i * 2 + 1,
                tier: EvidenceTier::Tool,
                created_at: Some(format!("t{i}b")),
                text: (0..40).map(|l| format!("log line {i}-{l}: {}", "中文日志".repeat(12))).collect::<Vec<_>>().join("\n"),
            });
        }
        let parsed = ParsedTranscript { entries, ..Default::default() };
        let rendered = render_transcript(&parsed, DEFAULT_PHASE1_MAX_CHARS);
        assert!(rendered.len() <= DEFAULT_PHASE1_MAX_CHARS, "bytes={} > {}", rendered.len(), DEFAULT_PHASE1_MAX_CHARS);
        assert!(rendered.lines().count() <= DEFAULT_PHASE1_MAX_LINES, "lines={} > {}", rendered.lines().count(), DEFAULT_PHASE1_MAX_LINES);
        assert!(rendered.contains("中文需求第39条"), "latest human message must be retained");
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
        assert!(b.app_data_dir.ends_with(Path::new(".gemini").join("antigravity-cli")));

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
            fail_count: 0,
            retry_after: None,
            last_error: None,
        };
        assert!(!is_eligible(&a, Some(&row), &index, &opts));
        row.last_mtime = Some(a.mtime - 10.0);
        assert!(is_eligible(&a, Some(&row), &index, &opts));
        // Retry backoff blocks until retry_after passes or file mtime advances.
        row.last_mtime = Some(a.mtime);
        row.consolidated_at = None;
        row.retry_after = Some((opts.now + chrono::Duration::seconds(600)).to_rfc3339());
        assert!(!is_eligible(&a, Some(&row), &index, &opts));
        row.last_mtime = Some(a.mtime - 10.0);
        assert!(is_eligible(&a, Some(&row), &index, &opts));
        row.last_mtime = Some(a.mtime);
        row.retry_after = Some((opts.now - chrono::Duration::seconds(10)).to_rfc3339());
        assert!(is_eligible(&a, Some(&row), &index, &opts));
        row.retry_after = None;
        // Pending (abandoned run) rows stay eligible.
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
        let expected_win = if cfg!(windows) {
            PathBuf::from(r"C:\work\my repo")
        } else {
            PathBuf::from("C:/work/my repo")
        };
        assert_eq!(uri_to_path("file:///C%3A/work/my%20repo/"), Some(expected_win.clone()));
        assert_eq!(uri_to_path("C:/work/my repo/"), Some(expected_win));
        assert_eq!(uri_to_path(r"C:\work\repo\"), Some(PathBuf::from(r"C:\work\repo")));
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
