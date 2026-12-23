//! Session selection shared by `hook session-start` (backlog count) and
//! `consolidate prepare` (actual selection).

use std::collections::HashMap;
use std::path::PathBuf;

use serde::Serialize;

use crate::config::Ctx;
use crate::state_db::{SessionRow, StateDb};
use crate::transcript::{
    ConversationIndex, EligibilityOpts, RepoResolver, SessionFile, discover_sessions, infer_workspace_from_paths,
    is_eligible, parse_transcript,
};

#[derive(Debug, Clone, Serialize)]
pub struct CandidateSession {
    #[serde(flatten)]
    pub file: SessionFile,
    /// `None` = not associated with any repository (global scope only).
    pub repo_id: Option<String>,
    pub workspace: Option<PathBuf>,
    pub title: Option<String>,
}

/// Load session watermarks without creating or mutating `state.db`.
pub fn load_session_rows(ctx: &Ctx) -> HashMap<String, SessionRow> {
    let path = ctx.state_db_path();
    match StateDb::open_readonly(&path) {
        Ok(Some(db)) => match db.all_sessions() {
            Ok(rows) => rows,
            Err(err) => {
                eprintln!("agy-memory: cannot read state.db sessions: {err:#}");
                HashMap::new()
            }
        },
        Ok(None) => HashMap::new(),
        Err(err) => {
            eprintln!("agy-memory: cannot read state.db sessions: {err:#}");
            HashMap::new()
        }
    }
}

pub fn load_index(ctx: &Ctx) -> ConversationIndex {
    let app_dirs: Vec<PathBuf> = ctx.brain_dirs.iter().filter_map(|b| b.parent().map(PathBuf::from)).collect();
    ConversationIndex::load(&app_dirs)
}

/// Eligible sessions (newest first) belonging to `target_repo` or to no repo.
/// `target_repo == None` accepts every repo. With `infer_from_transcript`,
/// conversations without an indexed workspace are parsed to guess their repo
/// from tool-call paths (slower; used by `prepare`, not by hooks).
pub fn eligible_sessions(
    ctx: &Ctx,
    rows: &HashMap<String, SessionRow>,
    index: &ConversationIndex,
    target_repo: Option<&str>,
    opts: &EligibilityOpts,
    limit: usize,
    infer_from_transcript: bool,
) -> Vec<CandidateSession> {
    let mut resolver = RepoResolver::new();
    let ignore = vec![
        ctx.home.join(".gemini"),
        ctx.memory_root.clone(),
        std::env::temp_dir(),
        PathBuf::from("/tmp"),
        PathBuf::from("/proc"),
        PathBuf::from("/dev"),
    ];
    let mut out = Vec::new();
    for file in discover_sessions(&ctx.brain_dirs) {
        if out.len() >= limit {
            break;
        }
        if !is_eligible(&file, rows.get(&file.conversation_id), index, opts) {
            continue;
        }
        let mut workspace = index.workspace_for(&file.conversation_id);
        if workspace.is_none() && infer_from_transcript
            && let Ok(parsed) = parse_transcript(&file.transcript_path) {
                workspace = infer_workspace_from_paths(&parsed.path_hints, &ignore, &ctx.home);
            }
        let repo_id = workspace.as_deref().map(|ws| resolver.repo_for_workspace(ws));
        let matches = match (target_repo, repo_id.as_deref()) {
            (None, _) | (_, None) => true,
            (Some(target), Some(repo)) => target == repo,
        };
        if !matches {
            continue;
        }
        let title = index.get(&file.conversation_id).and_then(|m| m.title.clone());
        out.push(CandidateSession { file, repo_id, workspace, title });
    }
    out
}

/// Cheap backlog count reusing already-loaded `state.db` session rows.
pub fn count_backlog_with_rows(
    ctx: &Ctx,
    rows: &HashMap<String, SessionRow>,
    target_repo: Option<&str>,
    current: Option<&str>,
    days: i64,
) -> usize {
    let index = load_index(ctx);
    let mut opts = EligibilityOpts::new(days, ctx.now);
    opts.current_conversation = current.map(str::to_string);
    eligible_sessions(ctx, rows, &index, target_repo, &opts, usize::MAX, false).len()
}

/// Cheap backlog count for the SessionStart hint.
pub fn count_backlog(ctx: &Ctx, target_repo: Option<&str>, current: Option<&str>, days: i64) -> usize {
    let rows = load_session_rows(ctx);
    count_backlog_with_rows(ctx, &rows, target_repo, current, days)
}
