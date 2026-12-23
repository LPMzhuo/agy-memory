//! `agy-memory status --cwd <dir> [--json]`.

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use codex_memory_core::prompts::{
    DEFAULT_GLOBAL_MAX_CHARS, DEFAULT_GLOBAL_MAX_TOKENS, DEFAULT_PROJECT_MAX_CHARS, DEFAULT_PROJECT_MAX_TOKENS,
};
use codex_memory_core::redact::estimate_tokens;
use serde_json::{Value, json};

use crate::config::Ctx;
use crate::engram::EngramReader;
use crate::hooks::{BACKLOG_WINDOW_DAYS, evaluate_auto_consolidate};
use crate::repo_id::resolve_repo;
use crate::sessions::count_backlog;
use crate::state_db::StateDb;

fn file_stats(path: &Path, max_tokens: Option<usize>, max_chars: Option<usize>) -> Value {
    match fs::read_to_string(path) {
        Ok(text) => {
            let chars = text.chars().count();
            let tokens = estimate_tokens(&text);
            let over = max_tokens.is_some_and(|t| tokens > t) || max_chars.is_some_and(|c| chars > c);
            json!({
                "path": path, "exists": true, "chars": chars, "tokens_estimate": tokens,
                "max_tokens": max_tokens, "max_chars": max_chars, "over_budget": over,
            })
        }
        Err(_) => json!({ "path": path, "exists": false }),
    }
}

fn count_md(dir: &Path) -> usize {
    fs::read_dir(dir)
        .map(|it| it.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "md")).count())
        .unwrap_or(0)
}

fn git_last_commit(root: &Path) -> Value {
    if !root.join(".git").exists() {
        return Value::Null;
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["log", "-1", "--format=%H%x1f%cI%x1f%s"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            let mut parts = s.splitn(3, '\u{1f}');
            json!({ "sha": parts.next(), "date": parts.next(), "subject": parts.next() })
        }
        _ => Value::Null,
    }
}

fn engram_version(bin: &Path) -> Option<String> {
    let out = Command::new(bin).arg("version").env("ENGRAM_NO_UPDATE_CHECK", "1").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then(|| text.lines().next().unwrap_or("").to_string())
}

pub fn status(ctx: &Ctx, cwd: &Path) -> Result<Value> {
    let repo = resolve_repo(cwd);
    let paths = ctx.memory_paths();
    let global_dir = ctx.global_dir();
    let project_dir = ctx.project_dir(&repo.repo_id);

    let engram_bin = ctx.engram_bin();
    let engram_db = ctx.engram_db_path();
    let (engram_total, engram_repo, engram_err) = match EngramReader::open(&engram_db) {
        Ok(Some(r)) => (r.count_all().ok(), r.count_for_projects(&repo.engram_aliases()).ok(), None),
        Ok(None) => (None, None, None),
        Err(e) => (None, None, Some(format!("{e:#}"))),
    };

    let (last_run_repo, last_run_any) = match StateDb::open_readonly(&ctx.state_db_path()) {
        Ok(Some(db)) => (
            db.last_finished_run(Some(&repo.repo_id)).ok().flatten(),
            db.last_finished_run(None).ok().flatten(),
        ),
        Ok(None) | Err(_) => (None, None),
    };

    let unconsolidated = count_backlog(ctx, Some(&repo.repo_id), None, BACKLOG_WINDOW_DAYS);
    let auto_eval = evaluate_auto_consolidate(ctx, Some(&repo.repo_id), unconsolidated, false);

    Ok(json!({
        "repo": repo,
        "memory_root": { "path": paths.root(), "exists": paths.root().is_dir(), "last_commit": git_last_commit(paths.root()) },
        "state_db": { "path": ctx.state_db_path(), "exists": ctx.state_db_path().is_file() },
        "engram": {
            "binary": engram_bin,
            "version": engram_bin.as_deref().and_then(engram_version),
            "db_path": engram_db,
            "db_exists": engram_db.is_file(),
            "observations_total": engram_total,
            "observations_repo": engram_repo,
            "error": engram_err,
        },
        "global": {
            "memory_summary": file_stats(&global_dir.join("memory_summary.md"), Some(DEFAULT_GLOBAL_MAX_TOKENS), Some(DEFAULT_GLOBAL_MAX_CHARS)),
            "memory_md": file_stats(&global_dir.join("MEMORY.md"), None, None),
            "rollout_summaries": count_md(&global_dir.join("rollout_summaries")),
        },
        "project": {
            "dir": project_dir,
            "memory_summary": file_stats(&project_dir.join("memory_summary.md"), Some(DEFAULT_PROJECT_MAX_TOKENS), Some(DEFAULT_PROJECT_MAX_CHARS)),
            "memory_md": file_stats(&project_dir.join("MEMORY.md"), None, None),
            "rollout_summaries": count_md(&project_dir.join("rollout_summaries")),
        },
        "backlog": {
            "window_days": BACKLOG_WINDOW_DAYS,
            "unconsolidated_sessions": unconsolidated,
        },
        "last_consolidation": { "repo": last_run_repo, "any": last_run_any },
        "auto_consolidate_due": auto_eval.due,
        "auto_consolidate_reason": auto_eval.reason,
        "last_auto_trigger_at": auto_eval.last_auto_trigger_at,
        "models": {
            "manual": ctx.manual_model,
            "auto": ctx.auto_consolidate.model,
        },
    }))
}

fn fmt_file(label: &str, v: &Value) -> String {
    if v["exists"].as_bool() != Some(true) {
        return format!("  {label}: (missing)");
    }
    let mut s = format!("  {label}: {} chars, ~{} tokens", v["chars"], v["tokens_estimate"]);
    if let (Some(t), Some(c)) = (v["max_tokens"].as_u64(), v["max_chars"].as_u64()) {
        s.push_str(&format!(" (budget {t} tokens / {c} chars)"));
    }
    if v["over_budget"].as_bool() == Some(true) {
        s.push_str(" OVER BUDGET");
    }
    s
}

pub fn render_human(v: &Value) -> String {
    let mut out = Vec::new();
    out.push(format!("Repo ID: {}", v["repo"]["repo_id"].as_str().unwrap_or("?")));
    out.push(format!("  Engram project: {}", v["repo"]["engram_project"].as_str().unwrap_or("?")));
    out.push(format!("  source: {} {}", v["repo"]["source"]["kind"].as_str().unwrap_or(""), v["repo"]["source"]["value"].as_str().unwrap_or("")));
    let root = &v["memory_root"];
    out.push(format!("Memory root: {} ({})", root["path"].as_str().unwrap_or(""), if root["exists"].as_bool() == Some(true) { "exists" } else { "missing" }));
    if let Some(sha) = root["last_commit"]["sha"].as_str() {
        out.push(format!("  last commit: {} {} {}", &sha[..sha.len().min(12)], root["last_commit"]["date"].as_str().unwrap_or(""), root["last_commit"]["subject"].as_str().unwrap_or("")));
    }
    let e = &v["engram"];
    out.push(format!(
        "Engram: binary {} ({}), db {} ({})",
        e["binary"].as_str().unwrap_or("not found"),
        e["version"].as_str().unwrap_or("?"),
        e["db_path"].as_str().unwrap_or(""),
        if e["db_exists"].as_bool() == Some(true) {
            format!("{} observations, {} for this repo", e["observations_total"], e["observations_repo"])
        } else {
            "missing".to_string()
        }
    ));
    out.push("Global memory:".into());
    out.push(fmt_file("memory_summary.md", &v["global"]["memory_summary"]));
    out.push(fmt_file("MEMORY.md", &v["global"]["memory_md"]));
    out.push(format!("  rollout_summaries: {}", v["global"]["rollout_summaries"]));
    out.push(format!("Project memory ({}):", v["project"]["dir"].as_str().unwrap_or("")));
    out.push(fmt_file("memory_summary.md", &v["project"]["memory_summary"]));
    out.push(fmt_file("MEMORY.md", &v["project"]["memory_md"]));
    out.push(format!("  rollout_summaries: {}", v["project"]["rollout_summaries"]));
    out.push(format!(
        "Backlog: {} unconsolidated sessions in the last {} days",
        v["backlog"]["unconsolidated_sessions"], v["backlog"]["window_days"]
    ));
    let run = &v["last_consolidation"]["repo"];
    if run.is_null() {
        out.push("Last consolidation (this repo): never".into());
    } else {
        out.push(format!(
            "Last consolidation (this repo): {} at {} ({} sessions, {} Engram upserts, commit {})",
            run["run_id"].as_str().unwrap_or(""),
            run["finished_at"].as_str().unwrap_or(""),
            run["sessions_processed"],
            run["engram_synced"],
            run["commit_sha"].as_str().unwrap_or("-")
        ));
    }
    let last_trigger = v["last_auto_trigger_at"].as_str().unwrap_or("never");
    if v["auto_consolidate_due"].as_bool() == Some(true) {
        out.push(format!(
            "Auto-consolidate: due ({}, last auto-trigger: {last_trigger})",
            v["auto_consolidate_reason"].as_str().unwrap_or("threshold met")
        ));
    } else {
        out.push(format!("Auto-consolidate: not due (last auto-trigger: {last_trigger})"));
    }
    if let Some(models) = v.get("models") {
        out.push(format!(
            "Models: manual={}, auto={}",
            models["manual"].as_str().unwrap_or("?"),
            models["auto"].as_str().unwrap_or("?"),
        ));
    }
    out.join("\n")
}
