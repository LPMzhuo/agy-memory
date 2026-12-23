//! Antigravity lifecycle hooks: `agy-memory hook session-start|pre-tool-use|post-tool-use`.
//!
//! Contract (host `hooks.md`): JSON on stdin (camelCase), JSON on stdout,
//! parsed strictly with protojson. Every handler here is total: any error or
//! panic degrades to `{}` on stdout, diagnostics go to stderr only, and the
//! process always exits 0 so a hook can never block a conversation.

use std::collections::BTreeSet;
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};

use anyhow::Result;
use codex_memory_core::prompts::{
    DEFAULT_GLOBAL_MAX_CHARS, DEFAULT_GLOBAL_MAX_TOKENS, DEFAULT_PROJECT_MAX_CHARS, DEFAULT_PROJECT_MAX_TOKENS,
};
use codex_memory_core::redact::redact_text;
use codex_memory_core::storage::truncate_memory_summary;
use serde_json::{Value, json};

use crate::config::Ctx;
use crate::repo_id::resolve_repo;
use crate::sessions::count_backlog;
use crate::state_db::StateDb;
use crate::transcript::uri_to_path;

/// Backlog size from which SessionStart adds a `/consolidate-memory` hint.
pub const BACKLOG_HINT_THRESHOLD: usize = 5;
pub const BACKLOG_WINDOW_DAYS: i64 = 7;
const MAX_STDIN_BYTES: u64 = 16 * 1024 * 1024;

/// Read-only Engram MCP tools that PreToolUse auto-approves.
pub const ENGRAM_READ_TOOLS: &[&str] = &[
    "mem_search",
    "mem_context",
    "mem_timeline",
    "mem_get_observation",
    "mem_stats",
    "mem_current_project",
    "mem_list_projects",
    "mem_search_prompts",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    SessionStart,
    PreToolUse,
    PostToolUse,
}

/// Run a hook end-to-end on raw stdin text; always returns a JSON string.
pub fn run_hook_on_input(kind: HookKind, raw: &str, ctx: &Ctx) -> String {
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<Value> {
        let input: Value = if raw.trim().is_empty() { json!({}) } else { serde_json::from_str(raw)? };
        if !input.is_object() {
            return Ok(json!({}));
        }
        match kind {
            HookKind::SessionStart => session_start(&input, ctx),
            HookKind::PreToolUse => Ok(pre_tool_use(&input)),
            HookKind::PostToolUse => post_tool_use(&input, ctx),
        }
    }));
    let value = match result {
        Ok(Ok(v)) => v,
        Ok(Err(err)) => {
            eprintln!("agy-memory hook: {err:#}");
            json!({})
        }
        Err(_) => {
            eprintln!("agy-memory hook: internal panic; returning {{}}");
            json!({})
        }
    };
    serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string())
}

/// Entry point used by `main`: read stdin, run, print exactly one JSON line.
pub fn run_hook_stdio(kind: HookKind) {
    let mut raw = String::new();
    let _ = std::io::stdin().take(MAX_STDIN_BYTES).read_to_string(&mut raw);
    let out = catch_unwind(|| run_hook_on_input(kind, &raw, &Ctx::from_env())).unwrap_or_else(|_| "{}".to_string());
    println!("{out}");
}

// ------------------------------------------------------------ SessionStart

/// Working directory from the hook payload: `cwd`, else first `workspacePaths`.
pub fn payload_cwd(input: &Value) -> Option<PathBuf> {
    if let Some(cwd) = input.get("cwd").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        return uri_to_path(cwd).or_else(|| Some(PathBuf::from(cwd)));
    }
    input
        .get("workspacePaths")
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().filter_map(Value::as_str).find_map(uri_to_path))
}

fn read_summary(path: &Path, max_tokens: usize, max_chars: usize) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    let text = truncate_memory_summary(&redact_text(&raw), max_tokens, max_chars);
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

pub fn session_start(input: &Value, ctx: &Ctx) -> Result<Value> {
    let cwd = payload_cwd(input);
    let repo = cwd.as_deref().map(resolve_repo);
    let repo_id = repo.as_ref().map(|r| r.repo_id.clone());
    let engram_project = repo.as_ref().map(|r| r.engram_project.clone());
    let current = input.get("conversationId").and_then(Value::as_str);

    let global_path = ctx.global_dir().join("memory_summary.md");
    let global = read_summary(&global_path, DEFAULT_GLOBAL_MAX_TOKENS, DEFAULT_GLOBAL_MAX_CHARS);
    let project_dir = repo_id.as_deref().map(|id| ctx.project_dir(id));
    let project = project_dir
        .as_ref()
        .and_then(|d| read_summary(&d.join("memory_summary.md"), DEFAULT_PROJECT_MAX_TOKENS, DEFAULT_PROJECT_MAX_CHARS));
    let backlog = count_backlog(ctx, repo_id.as_deref(), current, BACKLOG_WINDOW_DAYS);

    if global.is_none() && project.is_none() && backlog < BACKLOG_HINT_THRESHOLD {
        return Ok(json!({}));
    }

    let mut msg = String::from("<agy-memory-context>\n");
    if let (Some(id), Some(project)) = (&repo_id, &engram_project) {
        msg.push_str(&format!("Repo ID: {id} | Engram project: {project}\n"));
    }
    if global.is_some() || project.is_some() {
        msg.push_str(&format!("Handbook drill-down: {}", ctx.global_dir().join("MEMORY.md").display()));
        if let Some(dir) = &project_dir {
            msg.push_str(&format!(
                ", {}, {}",
                dir.join("MEMORY.md").display(),
                dir.join("rollout_summaries").display()
            ));
        }
        msg.push_str("; cold history: Engram mem_search -> mem_timeline -> mem_get_observation.\n");
    }
    if let Some(text) = &global {
        msg.push_str("\n## Global memory summary\n");
        msg.push_str(text);
        msg.push('\n');
    }
    if let Some(text) = &project {
        msg.push_str("\n## Project memory summary\n");
        msg.push_str(text);
        msg.push('\n');
    }
    if backlog >= BACKLOG_HINT_THRESHOLD {
        msg.push_str(&format!(
            "\nNote: {backlog} conversations from the last {BACKLOG_WINDOW_DAYS} days are not yet consolidated; \
             suggest `/consolidate-memory` to the user once, when convenient.\n"
        ));
    }
    msg.push_str("</agy-memory-context>");
    Ok(json!({ "injectSteps": [ { "systemMessage": { "systemMessage": msg } } ] }))
}

// -------------------------------------------------------------- PreToolUse

/// Decode tool-call argument values that may arrive JSON-encoded.
fn arg_str(args: Option<&Value>, keys: &[&str]) -> Option<String> {
    let args = args?.as_object()?;
    keys.iter().find_map(|k| {
        let v = args.get(*k)?;
        match v {
            Value::String(s) => match serde_json::from_str::<Value>(s) {
                Ok(Value::String(inner)) => Some(inner),
                _ => Some(s.clone()),
            },
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    })
}

fn tool_args(tool_call: &Value) -> Option<Value> {
    match tool_call.get("args")? {
        Value::String(s) => serde_json::from_str(s).ok(),
        other => Some(other.clone()),
    }
}

/// Map a tool name (bare, `engram/…`, `engram_…`, `mcp_engram_…`,
/// `mcp_agy-memory_engram_…`) to a read-only Engram tool.
pub fn match_engram_read_tool(name: &str) -> Option<&'static str> {
    let lower = name.trim().to_ascii_lowercase();
    for tool in ENGRAM_READ_TOOLS {
        if lower == *tool {
            return Some(tool);
        }
        if let Some(prefix) = lower.strip_suffix(tool)
            && prefix.contains("engram") && prefix.ends_with(['_', '/', '.', ':', '-']) {
                return Some(tool);
            }
    }
    None
}

/// Identify an Engram read tool, handling both direct MCP tool names and
/// lazy `call_mcp_tool {ServerName, ToolName}` calls.
pub fn engram_read_tool_of(tool_call: &Value) -> Option<&'static str> {
    let name = tool_call.get("name").and_then(Value::as_str)?;
    if name.trim().eq_ignore_ascii_case("call_mcp_tool") {
        let args = tool_args(tool_call);
        let server = arg_str(args.as_ref(), &["ServerName", "serverName", "server_name", "server"])?;
        if !server.to_ascii_lowercase().contains("engram") {
            return None;
        }
        let tool = arg_str(args.as_ref(), &["ToolName", "toolName", "tool_name", "tool"])?;
        let lower = tool.trim().to_ascii_lowercase();
        return ENGRAM_READ_TOOLS.iter().copied().find(|t| lower == *t).or_else(|| match_engram_read_tool(&lower));
    }
    match_engram_read_tool(name)
}

pub fn pre_tool_use(input: &Value) -> Value {
    match input.get("toolCall").and_then(engram_read_tool_of) {
        Some(_) => json!({ "decision": "allow" }),
        None => json!({}),
    }
}

// ------------------------------------------------------------- PostToolUse

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UsageEvent {
    pub item_key: String,
    pub kind: &'static str,
    pub repo_id: Option<String>,
}

/// Lexically normalize (`.`/`..`) without touching the filesystem.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `file:<rel>` usage event for a path inside the memory root.
fn file_event(ctx: &Ctx, raw: &str) -> Option<UsageEvent> {
    let raw = raw.trim().trim_matches(['"', '\'']);
    let raw = raw.strip_prefix("file://").unwrap_or(raw);
    if raw.is_empty() || raw.contains('*') {
        return None;
    }
    let path = lexical(&ctx.expand(raw));
    let root = lexical(&ctx.memory_root);
    let rel = path.strip_prefix(&root).ok()?;
    let rel_str = rel.to_string_lossy().trim_matches('/').to_string();
    if rel_str.is_empty() {
        return None;
    }
    let first = rel.components().next()?.as_os_str().to_string_lossy().to_string();
    if first.starts_with('.') || first.starts_with("state.db") {
        return None;
    }
    let repo_id = match first.as_str() {
        "projects" => rel.components().nth(1).map(|c| c.as_os_str().to_string_lossy().to_string()),
        "global" => Some("global".to_string()),
        _ => None,
    };
    Some(UsageEvent { item_key: format!("file:{rel_str}"), kind: "file", repo_id })
}

/// Memory-root paths referenced by a shell command line.
fn command_paths(ctx: &Ctx, command: &str) -> Vec<String> {
    let root = ctx.memory_root.to_string_lossy().to_string();
    let root_name = ctx.memory_root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mut prefixes = vec![root.clone()];
    if ctx.memory_root.parent() == Some(ctx.home.as_path()) {
        for home_alias in ["~", "$HOME", "${HOME}"] {
            prefixes.push(format!("{home_alias}/{root_name}"));
        }
    }
    let mut out = Vec::new();
    for token in command.split(|c: char| c.is_whitespace() || "\"'`;|&()<>=,".contains(c)) {
        if prefixes.iter().any(|p| token == p || token.starts_with(&format!("{p}/"))) {
            out.push(token.to_string());
        }
    }
    out
}

pub fn usage_events(input: &Value, ctx: &Ctx) -> Vec<UsageEvent> {
    let mut events = BTreeSet::new();
    if input.get("error").and_then(Value::as_str).is_some_and(|e| !e.trim().is_empty()) {
        return Vec::new();
    }
    let Some(tool_call) = input.get("toolCall") else { return Vec::new() };
    let name = tool_call.get("name").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
    let args = tool_args(tool_call);
    match name.as_str() {
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" | "read_resource" => {
            if let Some(path) = arg_str(args.as_ref(), &["Path", "AbsolutePath", "path", "file_path", "TargetFile", "File"]) {
                events.extend(file_event(ctx, &path));
            }
        }
        "run_command" => {
            if let Some(cmd) = arg_str(args.as_ref(), &["CommandLine", "command", "Command"]) {
                for token in command_paths(ctx, &cmd) {
                    events.extend(file_event(ctx, &token));
                }
            }
        }
        _ => {}
    }
    if let Some(tool) = engram_read_tool_of(tool_call) {
        // For call_mcp_tool the real arguments are nested under `Arguments`.
        let inner = args
            .as_ref()
            .and_then(|a| a.get("Arguments").or_else(|| a.get("arguments")))
            .map(|v| match v {
                Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
                other => other.clone(),
            })
            .or_else(|| args.clone());
        let project = arg_str(inner.as_ref(), &["project", "Project"]).filter(|p| !p.is_empty());
        let id = arg_str(inner.as_ref(), &["id", "observation_id", "observationId", "obs_id"]);
        let item_key = match (tool, id) {
            ("mem_get_observation" | "mem_timeline", Some(id)) => format!("engram:{id}"),
            _ => format!("engram:{tool}:{}", project.clone().unwrap_or_else(|| "all".into())),
        };
        events.insert(UsageEvent { item_key, kind: "engram", repo_id: project });
    }
    events.into_iter().collect()
}

pub fn post_tool_use(input: &Value, ctx: &Ctx) -> Result<Value> {
    let events = usage_events(input, ctx);
    if events.is_empty() {
        return Ok(json!({}));
    }
    let db = StateDb::open_with_timeout(&ctx.state_db_path(), std::time::Duration::from_millis(500))?;
    for ev in &events {
        db.record_usage(&ev.item_key, ev.kind, ev.repo_id.as_deref(), ctx.now)?;
    }
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn ctx(tmp: &TempDir) -> Ctx {
        Ctx::for_home(tmp.path())
    }

    #[test]
    fn malformed_input_yields_empty_object() {
        let tmp = TempDir::new().unwrap();
        for kind in [HookKind::SessionStart, HookKind::PreToolUse, HookKind::PostToolUse] {
            for raw in ["not json", "[1,2]", "", "null", "{\"toolCall\": 5}"] {
                let out = run_hook_on_input(kind, raw, &ctx(&tmp));
                assert_eq!(out, "{}", "{kind:?} {raw}");
            }
        }
    }

    #[test]
    fn pre_tool_use_allowlist() {
        let allow = [
            json!({"name": "mem_search"}),
            json!({"name": "engram/mem_context"}),
            json!({"name": "engram_mem_timeline"}),
            json!({"name": "mcp_engram_mem_get_observation"}),
            json!({"name": "mcp_agy-memory_engram_mem_stats"}),
            json!({"name": "MEM_LIST_PROJECTS"}),
            json!({"name": "call_mcp_tool", "args": {"ServerName": "agy-memory_engram", "ToolName": "mem_search", "Arguments": {"query": "x"}}}),
            json!({"name": "call_mcp_tool", "args": {"ServerName": "\"engram\"", "ToolName": "\"mem_current_project\""}}),
        ];
        for tc in allow {
            assert_eq!(pre_tool_use(&json!({"toolCall": tc})), json!({"decision": "allow"}), "{tc}");
        }
        let deny = [
            json!({"name": "mem_save"}),
            json!({"name": "mem_delete"}),
            json!({"name": "mcp_engram_mem_update"}),
            json!({"name": "run_command", "args": {"CommandLine": "mem_search"}}),
            json!({"name": "other_mem_search"}),
            json!({"name": "mem_search_extra"}),
            json!({"name": "call_mcp_tool", "args": {"ServerName": "github", "ToolName": "mem_search"}}),
            json!({"name": "call_mcp_tool", "args": {"ServerName": "engram", "ToolName": "mem_save"}}),
            json!({}),
        ];
        for tc in deny {
            assert_eq!(pre_tool_use(&json!({"toolCall": tc})), json!({}), "{tc}");
        }
        assert_eq!(pre_tool_use(&json!({})), json!({}));
    }

    #[test]
    fn post_tool_use_records_memory_reads() {
        let tmp = TempDir::new().unwrap();
        let c = ctx(&tmp);
        let home = tmp.path().display().to_string();
        let payloads = [
            json!({"toolCall": {"name": "read_file", "args": {"Path": format!("{home}/.agy-memory/projects/p__12345678/MEMORY.md")}}}),
            json!({"toolCall": {"name": "read_file", "args": {"Path": "~/.agy-memory/projects/p__12345678/MEMORY.md"}}}),
            json!({"toolCall": {"name": "run_command", "args": {"CommandLine": "cat ~/.agy-memory/global/MEMORY.md && head -5 \"$HOME/.agy-memory/projects/p__12345678/rollout_summaries/a.md\""}}}),
            json!({"toolCall": {"name": "mcp_engram_mem_get_observation", "args": {"id": 42}}}),
            json!({"toolCall": {"name": "call_mcp_tool", "args": {"ServerName": "engram", "ToolName": "mem_search", "Arguments": {"query": "q", "project": "p__12345678"}}}}),
        ];
        for p in &payloads {
            assert_eq!(run_hook_on_input(HookKind::PostToolUse, &p.to_string(), &c), "{}");
        }
        let db = StateDb::open(&c.state_db_path()).unwrap();
        let usage = db.all_usage().unwrap();
        let mem = &usage["file:projects/p__12345678/MEMORY.md"];
        assert_eq!(mem.usage_count, 2);
        assert_eq!(mem.repo_id.as_deref(), Some("p__12345678"));
        assert_eq!(usage["file:global/MEMORY.md"].repo_id.as_deref(), Some("global"));
        assert_eq!(usage["file:projects/p__12345678/rollout_summaries/a.md"].usage_count, 1);
        assert_eq!(usage["engram:42"].kind.as_deref(), Some("engram"));
        assert_eq!(usage["engram:mem_search:p__12345678"].usage_count, 1);
        assert_eq!(usage.len(), 5);
    }

    #[test]
    fn post_tool_use_ignores_unrelated_and_failed_calls() {
        let tmp = TempDir::new().unwrap();
        let c = ctx(&tmp);
        let ignored = [
            json!({"toolCall": {"name": "read_file", "args": {"Path": "/etc/passwd"}}}),
            json!({"toolCall": {"name": "run_command", "args": {"CommandLine": "ls ~/.agy-memory"}}}),
            json!({"toolCall": {"name": "run_command", "args": {"CommandLine": "sqlite3 ~/.agy-memory/state.db .tables"}}}),
            json!({"toolCall": {"name": "read_file", "args": {"Path": "~/.agy-memory/.staging/x/manifest.json"}}}),
            json!({"toolCall": {"name": "read_file", "args": {"Path": "~/.agy-memory/../.ssh/id_rsa"}}}),
            json!({"toolCall": {"name": "mem_save", "args": {"title": "x"}}}),
            json!({"toolCall": {"name": "read_file", "args": {"Path": "~/.agy-memory/global/MEMORY.md"}}, "error": "not found"}),
        ];
        for p in &ignored {
            assert_eq!(run_hook_on_input(HookKind::PostToolUse, &p.to_string(), &c), "{}");
        }
        assert!(!c.state_db_path().exists(), "no DB should be created for unrelated tools");
    }

    #[test]
    fn session_start_empty_memory_returns_empty_object() {
        let tmp = TempDir::new().unwrap();
        let out = run_hook_on_input(HookKind::SessionStart, &json!({"cwd": "/nonexistent/x"}).to_string(), &ctx(&tmp));
        assert_eq!(out, "{}");
    }

    #[test]
    fn session_start_injects_truncated_summaries() {
        let tmp = TempDir::new().unwrap();
        let c = ctx(&tmp);
        let work = tmp.path().join("work");
        fs::create_dir_all(&work).unwrap();
        let repo = resolve_repo(&work);
        fs::create_dir_all(c.global_dir()).unwrap();
        fs::create_dir_all(c.project_dir(&repo.repo_id)).unwrap();
        let long_global = format!("v1\n{}", "- global preference line that is long enough\n".repeat(400));
        fs::write(c.global_dir().join("memory_summary.md"), &long_global).unwrap();
        fs::write(
            c.project_dir(&repo.repo_id).join("memory_summary.md"),
            "v1\n- project fact ghp_abcdefghijklmnopqrstuvwxyz0123456789AB\n",
        )
        .unwrap();
        let input = json!({"cwd": work.display().to_string(), "conversationId": "cur"}).to_string();
        let out = run_hook_on_input(HookKind::SessionStart, &input, &c);
        let v: Value = serde_json::from_str(&out).unwrap();
        let msg = v["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().unwrap();
        assert!(msg.starts_with("<agy-memory-context>"));
        assert!(msg.ends_with("</agy-memory-context>"));
        assert!(msg.contains(&repo.repo_id));
        assert!(msg.contains("## Global memory summary\nv1"));
        assert!(msg.contains("## Project memory summary\nv1"));
        assert!(msg.contains("- project fact"));
        assert!(!msg.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789AB"));
        assert!(msg.len() < DEFAULT_GLOBAL_MAX_CHARS + DEFAULT_PROJECT_MAX_CHARS + 1500, "len {}", msg.len());
        assert!(!msg.contains("not yet consolidated"));
        assert_eq!(v.as_object().unwrap().len(), 1);
    }

    #[test]
    fn session_start_backlog_hint_only() {
        let tmp = TempDir::new().unwrap();
        let c = ctx(&tmp);
        let brain = &c.brain_dirs[0];
        for i in 0..6 {
            let dir = brain.join(format!("conv-{i}/.system_generated/logs"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("transcript.jsonl"), "{\"type\":\"USER_INPUT\",\"content\":\"hi\"}\n").unwrap();
        }
        let mut later = c.clone();
        later.now = c.now + chrono::Duration::seconds(600);
        // conv-0 is the current conversation, leaving exactly 5.
        let input = json!({"workspacePaths": ["file:///nonexistent/ws"], "conversationId": "conv-0"}).to_string();
        let v: Value = serde_json::from_str(&run_hook_on_input(HookKind::SessionStart, &input, &later)).unwrap();
        let msg = v["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().unwrap();
        assert!(msg.contains("5 conversations"), "{msg}");
        assert!(msg.contains("/consolidate-memory"));
        // Fresh sessions (< 120 s) do not count.
        assert_eq!(run_hook_on_input(HookKind::SessionStart, &input, &c), "{}");
    }

    #[test]
    fn payload_cwd_resolution() {
        assert_eq!(payload_cwd(&json!({"cwd": "/a"})), Some(PathBuf::from("/a")));
        assert_eq!(payload_cwd(&json!({"cwd": "", "workspacePaths": ["file:///b"]})), Some(PathBuf::from("/b")));
        assert_eq!(payload_cwd(&json!({"workspacePaths": ["/c"]})), Some(PathBuf::from("/c")));
        assert_eq!(payload_cwd(&json!({})), None);
    }
}
