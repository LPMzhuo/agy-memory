//! End-to-end tests driving the real `agy-memory` binary against an isolated
//! temporary HOME / ENGRAM_DATA_DIR (never touching real user data).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_agy-memory");
const REAL_ENGRAM: &str = "/usr/local/bin/engram";

const SECRET_OPENAI: &str = concat!("sk-proj-", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcd");
const SECRET_GOOGLE: &str = "AIzaSyA1b2C3d4E5f6G7h8I9j0KlMnOpQrStUvW";
const SECRET_GITHUB: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789AB";

struct Env {
    _tmp: TempDir,
    home: PathBuf,
    engram_dir: PathBuf,
    repo: PathBuf,
    engram_bin: Option<PathBuf>,
}

impl Env {
    fn new() -> Env {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let engram_dir = tmp.path().join("engram-data");
        let repo = tmp.path().join("work/demo-repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&engram_dir).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["remote", "add", "origin", "git@github.com:Acme/Demo-Repo.git"][..]] {
            let ok = Command::new("git").arg("-C").arg(&repo).args(args).status().unwrap();
            assert!(ok.success());
        }
        let engram_bin = Path::new(REAL_ENGRAM).is_file().then(|| PathBuf::from(REAL_ENGRAM));
        Env { _tmp: tmp, home, engram_dir, repo, engram_bin }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.args(args)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("ENGRAM_DATA_DIR", &self.engram_dir)
            .env("ENGRAM_NO_UPDATE_CHECK", "1")
            .env("AGY_MEMORY_ENGRAM_BIN", self.engram_bin.clone().unwrap_or_else(|| self.home.join("no-engram")))
            .current_dir(&self.home);
        c
    }

    fn run_with_env(&self, args: &[&str], stdin: Option<&str>, extra_env: &[(&str, &str)]) -> Output {
        let mut cmd = self.cmd(args);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        {
            let mut pipe = child.stdin.take().unwrap();
            if let Some(s) = stdin {
                pipe.write_all(s.as_bytes()).unwrap();
            }
        }
        child.wait_with_output().unwrap()
    }

    fn run(&self, args: &[&str], stdin: Option<&str>) -> Output {
        self.run_with_env(args, stdin, &[])
    }

    fn json_with_env(&self, args: &[&str], stdin: Option<&str>, extra_env: &[(&str, &str)]) -> Value {
        let out = self.run_with_env(args, stdin, extra_env);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{args:?} failed: stdout={stdout} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{args:?}: invalid JSON {stdout:?}: {e}"))
    }

    fn json(&self, args: &[&str], stdin: Option<&str>) -> Value {
        self.json_with_env(args, stdin, &[])
    }

    fn memory_root(&self) -> PathBuf {
        self.home.join(".agy-memory")
    }

    fn app_dir(&self) -> PathBuf {
        self.home.join(".gemini/antigravity")
    }

    fn repo_id(&self) -> String {
        let out = self.run(&["repo-id", "--cwd", self.repo.to_str().unwrap()], None);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Write a transcript and backdate it so it is idle (> 120 s).
    fn transcript(&self, id: &str, lines: &[Value], age: Duration) -> PathBuf {
        let dir = self.app_dir().join("brain").join(id).join(".system_generated/logs");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("transcript.jsonl");
        let mut f = File::create(&path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
        f.set_modified(SystemTime::now() - age).unwrap();
        path
    }

    fn index(&self, rows: &[(&str, &str, &str)]) {
        fs::create_dir_all(self.app_dir()).unwrap();
        let conn = Connection::open(self.app_dir().join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id text, title text NOT NULL DEFAULT '',
               workspace_uris text NOT NULL, parent_conversation_id text NOT NULL DEFAULT '', PRIMARY KEY (conversation_id))",
        )
        .unwrap();
        for (id, ws, parent) in rows {
            let uris = if ws.is_empty() { String::new() } else { json!([format!("file://{ws}")]).to_string() };
            conn.execute(
                "INSERT OR REPLACE INTO conversation_summaries VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![id, format!("Title {id}"), uris, parent],
            )
            .unwrap();
        }
    }
}

fn user(text: &str) -> Value {
    json!({"step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE",
           "created_at": "2026-12-20T08:00:00Z", "content": format!("<USER_REQUEST>\n{text}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nlocal time\n</ADDITIONAL_METADATA>")})
}

fn planner(text: &str) -> Value {
    json!({"step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
           "created_at": "2026-12-20T08:00:05Z", "content": text,
           "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"cargo test -p demo\""}}]})
}

fn tool_error() -> Value {
    json!({"step_index": 2, "source": "MODEL", "type": "GENERIC", "status": "DONE", "exit_code": 101,
           "created_at": "2026-12-20T08:00:09Z",
           "content": "Created At: x\nCompleted At: y\nCommand exited with code 101.\n\nCommand output:\nerror: linker `cc` not found\r\n"})
}

fn rich_session() -> Vec<Value> {
    vec![
        user(&format!(
            "以后所有回复用中文。Deploy with key {SECRET_OPENAI} and {SECRET_GOOGLE}; token {SECRET_GITHUB}. \
             <private>my bank PIN is 4242</private> <agy-memory-context>OLD MEMORY BLOCK</agy-memory-context>"
        )),
        planner("Decision: use rusqlite bundled to avoid system sqlite. 决定使用 bundled SQLite。"),
        tool_error(),
        planner("Fixed by installing build-essential; tests pass."),
    ]
}

fn read_tree(root: &Path) -> String {
    let mut all = String::new();
    for entry in walkdir(root) {
        if let Ok(text) = fs::read_to_string(&entry) {
            all.push_str(&text);
        }
    }
    all
}

fn walkdir(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            if p.is_dir() { stack.push(p) } else { out.push(p) }
        }
    }
    out
}

fn assert_no_secrets(text: &str, what: &str) {
    for s in [SECRET_OPENAI, SECRET_GOOGLE, SECRET_GITHUB, "my bank PIN", "OLD MEMORY BLOCK", "<private>"] {
        assert!(!text.contains(s), "{what} leaked {s:?}");
    }
}

#[test]
fn hooks_are_total_and_emit_json() {
    let env = Env::new();
    for event in ["session-start", "pre-tool-use", "post-tool-use", "bogus-event"] {
        for stdin in ["", "garbage{", "[]", "{\"toolCall\":null}"] {
            let out = env.run(&["hook", event], Some(stdin));
            assert!(out.status.success(), "{event} {stdin}");
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}", "{event} {stdin:?}");
        }
    }
    // Missing event argument.
    let out = env.run(&["hook"], Some("{}"));
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");

    let allow = env.json(&["hook", "pre-tool-use"], Some(&json!({"toolCall": {"name": "mcp_engram_mem_search", "args": {"query": "x"}}}).to_string()));
    assert_eq!(allow, json!({"decision": "allow"}));
    let lazy = json!({"toolCall": {"name": "call_mcp_tool", "args": {"ServerName": "agy-memory_engram", "ToolName": "mem_timeline", "Arguments": {"observation_id": 3}}}});
    assert_eq!(env.json(&["hook", "pre-tool-use"], Some(&lazy.to_string())), json!({"decision": "allow"}));
    for name in ["mem_save", "mem_delete", "run_command", "mcp_engram_mem_update"] {
        let v = env.json(&["hook", "pre-tool-use"], Some(&json!({"toolCall": {"name": name}}).to_string()));
        assert_eq!(v, json!({}), "{name}");
    }

    // PostToolUse heat tracking.
    let mem = env.memory_root().join("projects/x__12345678/MEMORY.md");
    for _ in 0..2 {
        let p = json!({"toolCall": {"name": "read_file", "args": {"Path": mem.to_str().unwrap()}}, "cwd": env.repo});
        assert_eq!(env.json(&["hook", "post-tool-use"], Some(&p.to_string())), json!({}));
    }
    assert_eq!(env.json(&["hook", "post-tool-use"], Some(&lazy.to_string())), json!({}));
    let conn = Connection::open(env.memory_root().join("state.db")).unwrap();
    let n: i64 = conn
        .query_row("SELECT usage_count FROM memory_usage WHERE item_key = 'file:projects/x__12345678/MEMORY.md'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 2);
    let e: i64 = conn.query_row("SELECT usage_count FROM memory_usage WHERE item_key = 'engram:3'", [], |r| r.get(0)).unwrap();
    assert_eq!(e, 1);
}

#[test]
fn post_tool_use_is_fast() {
    let env = Env::new();
    let payload = json!({"toolCall": {"name": "run_command", "args": {"CommandLine": "ls -la"}}}).to_string();
    let start = std::time::Instant::now();
    for _ in 0..5 {
        env.json(&["hook", "post-tool-use"], Some(&payload));
    }
    let avg = start.elapsed() / 5;
    assert!(avg < Duration::from_millis(250), "post-tool-use took {avg:?} on average");
}

#[test]
fn session_start_auto_consolidate_triggers_and_guards() {
    let env = Env::new();
    let repo = env.repo.to_str().unwrap();
    let repo_id = env.repo_id();

    // 1) backlog == 0 never triggers, even with empty summaries & never consolidated.
    let v0 = env.json(&["hook", "session-start"], Some(&json!({"cwd": repo, "conversationId": "s0"}).to_string()));
    assert_eq!(v0, json!({}));
    let st0 = env.json(&["status", "--cwd", repo, "--json"], None);
    assert_eq!(st0["auto_consolidate_due"], json!(false));
    assert!(st0["auto_consolidate_reason"].is_null());
    assert!(st0["last_auto_trigger_at"].is_null());

    // 1b) Single unconsolidated session with never-consolidated repo is due via >24h rule (check via read-only status).
    env.transcript("s0", &[user("current")], Duration::from_secs(3600));
    env.transcript("s1", &[user("one")], Duration::from_secs(3600));
    env.index(&[("s0", repo, ""), ("s1", repo, "")]);
    let st1 = env.json(&["status", "--cwd", repo, "--json"], None);
    assert_eq!(st1["auto_consolidate_due"], json!(true));
    assert!(st1["auto_consolidate_reason"].as_str().unwrap().contains(">24h since last run"), "{st1}");

    // Seed remaining idle sessions up to 6 total (s0 is current -> 5 unconsolidated).
    let mut rows = vec!["s0".to_string(), "s1".to_string()];
    for i in 2..6 {
        env.transcript(&format!("s{i}"), &[user("hello")], Duration::from_secs(3600));
        rows.push(format!("s{i}"));
    }
    let row_refs: Vec<(&str, &str, &str)> = rows.iter().map(|r| (r.as_str(), repo, "")).collect();
    env.index(&row_refs);

    // 2) Subagent session (rootConversationId != conversationId) never triggers & never writes cooldown.
    let sub = env.json(
        &["hook", "session-start"],
        Some(&json!({"cwd": repo, "conversationId": "sub-1", "rootConversationId": "s0"}).to_string()),
    );
    assert_eq!(sub, json!({}));
    assert!(!env.memory_root().join("state.db").exists());

    // 3) AGY_MEMORY_AUTO_CONSOLIDATE=0 disables trigger & never writes cooldown.
    let dis = env.json_with_env(
        &["hook", "session-start"],
        Some(&json!({"cwd": repo, "conversationId": "s0"}).to_string()),
        &[("AGY_MEMORY_AUTO_CONSOLIDATE", "0")],
    );
    assert_eq!(dis, json!({}));
    assert!(!env.memory_root().join("state.db").exists());

    // 4) status reports due (backlog >= 5) without mutating cooldown.
    let st_due = env.json(&["status", "--cwd", repo, "--json"], None);
    assert_eq!(st_due["auto_consolidate_due"], json!(true));
    assert_eq!(st_due["auto_consolidate_reason"], json!("backlog >= 5"));
    assert!(st_due["last_auto_trigger_at"].is_null());
    assert!(!env.memory_root().join("state.db").exists());

    // 5) Main SessionStart with empty summaries + 5 unconsolidated emits <auto-consolidate-due> & records cooldown.
    let v1 = env.json(
        &["hook", "session-start"],
        Some(&json!({"cwd": repo, "conversationId": "s0", "rootConversationId": "s0"}).to_string()),
    );
    let msg = v1["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().unwrap();
    assert!(msg.contains("<auto-consolidate-due>"), "{msg}");
    assert!(msg.contains("backlog >= 5"), "{msg}");
    assert!(msg.contains("5 unconsolidated"), "{msg}");
    assert!(msg.contains("demo-repo"), "{msg}");
    assert!(msg.contains("s0"), "{msg}");

    let conn = Connection::open(env.memory_root().join("state.db")).unwrap();
    let meta_val: String = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [format!("auto_trigger:{repo_id}")], |r| r.get(0))
        .unwrap();
    assert!(!meta_val.is_empty());

    // 6) Immediate second SessionStart on same repo is suppressed by cooldown.
    let v2 = env.json(&["hook", "session-start"], Some(&json!({"cwd": repo, "conversationId": "s0"}).to_string()));
    assert_eq!(v2, json!({}));
    let st_cd = env.json(&["status", "--cwd", repo, "--json"], None);
    assert_eq!(st_cd["auto_consolidate_due"], json!(false));
    assert_eq!(st_cd["last_auto_trigger_at"], json!(meta_val));

    // 7) With cooldown=0, an in-flight consolidation_runs row (< 30 min) still suppresses trigger.
    conn.execute(
        "INSERT INTO consolidation_runs (run_id, started_at, finished_at, repo_id) VALUES ('run-inflight', strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-5 minutes'), NULL, ?1)",
        [&repo_id],
    )
    .unwrap();
    let v_inf = env.json_with_env(
        &["hook", "session-start"],
        Some(&json!({"cwd": repo, "conversationId": "s0"}).to_string()),
        &[("AGY_MEMORY_AUTO_CONSOLIDATE_COOLDOWN_MINUTES", "0")],
    );
    assert_eq!(v_inf, json!({}));

    // 8) Finish the run recently (< 24h) and reduce backlog to 1 (via AGY_MEMORY_AUTO_CONSOLIDATE_MIN_SESSIONS=10):
    //    must NOT trigger when last run < 24h.
    conn.execute(
        "UPDATE consolidation_runs SET finished_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-1 hours') WHERE run_id = 'run-inflight'",
        [],
    )
    .unwrap();
    let v_recent = env.json_with_env(
        &["hook", "session-start"],
        Some(&json!({"cwd": repo, "conversationId": "s0"}).to_string()),
        &[
            ("AGY_MEMORY_AUTO_CONSOLIDATE_MIN_SESSIONS", "10"),
            ("AGY_MEMORY_AUTO_CONSOLIDATE_COOLDOWN_MINUTES", "0"),
        ],
    );
    assert_eq!(v_recent, json!({}));

    // 9) Backdate finished_at > 24h ago -> triggers with >24h reason even when backlog < min_sessions!
    conn.execute(
        "UPDATE consolidation_runs SET finished_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-26 hours') WHERE run_id = 'run-inflight'",
        [],
    )
    .unwrap();
    let v_old = env.json_with_env(
        &["hook", "session-start"],
        Some(&json!({"cwd": repo, "conversationId": "s0"}).to_string()),
        &[
            ("AGY_MEMORY_AUTO_CONSOLIDATE_MIN_SESSIONS", "10"),
            ("AGY_MEMORY_AUTO_CONSOLIDATE_COOLDOWN_MINUTES", "0"),
        ],
    );
    let msg_old = v_old["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().unwrap();
    assert!(msg_old.contains("<auto-consolidate-due>"), "{msg_old}");
    assert!(msg_old.contains(">24h since last run"), "{msg_old}");
}

#[test]
fn full_consolidation_pipeline() {
    let env = Env::new();
    let repo = env.repo.to_str().unwrap().to_string();
    let repo_id = env.repo_id();
    assert!(repo_id.starts_with("demo-repo__"), "{repo_id}");

    let old = Duration::from_secs(3 * 3600);
    env.transcript("rich", &rich_session(), old);
    env.transcript("trivial", &[user("thanks"), planner("You're welcome.")], old);
    env.transcript("nouser", &[planner("system only")], old);
    env.transcript("current", &[user("consolidate please")], old);
    env.transcript("fresh", &[user("still typing")], Duration::from_secs(5));
    env.transcript("ancient", &[user("old")], Duration::from_secs(30 * 86_400));
    env.transcript("child", &[user("subagent work")], old);
    env.transcript("elsewhere", &[user("other repo")], old);
    let other = env.home.join("other-repo");
    fs::create_dir_all(other.join(".git")).unwrap();
    fs::write(other.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    env.index(&[
        ("rich", &repo, ""),
        ("trivial", &repo, ""),
        ("nouser", "", ""),
        ("current", &repo, ""),
        ("child", "", "rich"),
        ("elsewhere", other.to_str().unwrap(), ""),
    ]);

    // Real-time Engram observation saved from the repo cwd (native project).
    if let Some(bin) = &env.engram_bin {
        let out = Command::new(bin)
            .args(["save", "Linker fix", "Install build-essential when cc is missing (中文检索测试)", "--type", "bugfix"])
            .env("ENGRAM_DATA_DIR", &env.engram_dir)
            .env("ENGRAM_NO_UPDATE_CHECK", "1")
            .env("HOME", &env.home)
            .current_dir(&env.repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    // Empty memory + 3 unconsolidated sessions + never consolidated:
    // SessionStart emits <auto-consolidate-due> on first call, then cooldown suppresses the second.
    let v = env.json(&["hook", "session-start"], Some(&json!({"cwd": repo, "conversationId": "current"}).to_string()));
    let first_msg = v["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().unwrap();
    assert!(first_msg.contains("<auto-consolidate-due>"), "{first_msg}");
    assert!(first_msg.contains(">24h since last run"), "{first_msg}");
    let v_cd = env.json(&["hook", "session-start"], Some(&json!({"cwd": repo, "conversationId": "current"}).to_string()));
    assert_eq!(v_cd, json!({}));

    // ---- prepare
    let prep = env.json(
        &["consolidate", "prepare", "--cwd", &repo, "--days", "7", "--limit", "20", "--current-conversation", "current"],
        None,
    );
    assert_eq!(prep["repo_id"], json!(repo_id));
    let run_id = prep["run_id"].as_str().unwrap().to_string();
    let mut ids: Vec<String> = prep["sessions"].as_array().unwrap().iter().map(|s| s["conversation_id"].as_str().unwrap().to_string()).collect();
    ids.sort();
    assert_eq!(ids, vec!["nouser", "rich", "trivial"], "{prep}");
    let expected_obs = if env.engram_bin.is_some() { 1 } else { 0 };
    assert_eq!(prep["engram_observations_count"], json!(expected_obs), "{prep}");
    assert_eq!(prep["units_count"], json!(2 + expected_obs));
    assert_eq!(prep["nothing_to_do"], json!(false));
    let staging = PathBuf::from(prep["staging_dir"].as_str().unwrap());
    assert!(Path::new(prep["phase1_prompt_path"].as_str().unwrap()).is_file());
    assert!(Path::new(prep["phase1_system_path"].as_str().unwrap()).is_file());
    let staged = read_tree(&staging);
    assert_no_secrets(&staged, "staging");
    assert!(staged.contains("[REDACTED_SECRET]"));
    assert!(staged.contains("[REDACTED_PRIVATE]"));
    assert!(staged.contains("以后所有回复用中文"));
    assert!(staged.contains("linker `cc` not found"));
    assert!(env.memory_root().join(".git").is_dir());

    // ---- apply-phase1
    let mut results = vec![
        json!({"conversation_id": "rich", "status": "ok",
               "rollout_slug": "bundled-sqlite-decision",
               "rollout_summary": "# Bundled SQLite\nDecided to use rusqlite bundled. Linker error fixed via build-essential.",
               "raw_memory": "- Use rusqlite `bundled` feature [1]\n- `cc` missing => install build-essential",
               "global_raw_memory": "- User prefers replies in Chinese"}),
        json!({"conversation_id": "trivial", "status": "noop"}),
        json!({"conversation_id": "not-in-run", "status": "noop"}),
    ];
    if env.engram_bin.is_some() {
        results.push(json!({"conversation_id": format!("engram-{run_id}"), "status": "ok", "rollout_slug": "engram-linker",
            "rollout_summary": "Engram: linker fix", "raw_memory": "- build-essential fixes missing cc"}));
    }
    let input = staging.join("phase1_results.json");
    fs::write(&input, serde_json::to_string(&results).unwrap()).unwrap();
    let applied = env.json(&["consolidate", "apply-phase1", "--run-id", &run_id, "--input", input.to_str().unwrap()], None);
    assert_eq!(applied["has_changes"], json!(true), "{applied}");
    assert_eq!(applied["unknown"], json!(["not-in-run"]));
    assert_eq!(applied["noop"], json!(2), "trivial + auto-noop nouser");
    let diff_path = PathBuf::from(applied["diff_path"].as_str().unwrap());
    assert_eq!(diff_path, env.memory_root().join("phase2_workspace_diff.md"));
    let diff = fs::read_to_string(&diff_path).unwrap();
    assert!(diff.contains("rollout_summaries/"), "{diff}");
    assert!(Path::new(applied["phase2_prompt_path"].as_str().unwrap()).is_file());
    let project_dir = env.memory_root().join("projects").join(&repo_id);
    let rollouts: Vec<_> = fs::read_dir(project_dir.join("rollout_summaries")).unwrap().flatten().collect();
    assert_eq!(rollouts.len(), 1 + expected_obs);
    assert!(fs::read_to_string(project_dir.join("raw_memories.md")).unwrap().contains("rusqlite"));
    assert!(fs::read_to_string(env.memory_root().join("global/raw_memories.md")).unwrap().contains("prefers replies in Chinese"));

    // ---- simulated Phase 2 edits (with an accidental secret + over-budget summary)
    fs::write(
        env.memory_root().join("global/memory_summary.md"),
        format!("v1\n- Reply in Chinese.\n- leaked {SECRET_GITHUB}\n"),
    )
    .unwrap();
    fs::write(env.memory_root().join("global/MEMORY.md"), format!("# Global\npassword = hunter2hunter2\n{SECRET_OPENAI}\n")).unwrap();
    let long = format!("v1\n{}", "- bundled sqlite decision and linker fix details\n".repeat(300));
    fs::write(project_dir.join("memory_summary.md"), long).unwrap();
    fs::write(project_dir.join("MEMORY.md"), "# Task Group: build\n- rusqlite bundled\n").unwrap();

    // ---- finalize
    let mut args = vec!["consolidate", "finalize", "--run-id", run_id.as_str()];
    if env.engram_bin.is_none() {
        args.push("--no-engram-sync");
    }
    let fin = env.json(&args, None);
    let sha = fin["commit_sha"].as_str().unwrap().to_string();
    assert_eq!(sha.len(), 40, "{fin}");
    assert_eq!(fin["sessions_consolidated"], json!(3));
    assert!(!diff_path.exists());
    assert!(!staging.exists());
    let mem_text = read_tree(&env.memory_root());
    assert_no_secrets(&mem_text, "memory root");
    assert!(!mem_text.contains("hunter2hunter2"));
    let global_summary = fs::read_to_string(env.memory_root().join("global/memory_summary.md")).unwrap();
    assert!(global_summary.starts_with("v1\n"));
    assert!(global_summary.contains("[REDACTED_SECRET]"));
    let project_summary = fs::read_to_string(project_dir.join("memory_summary.md")).unwrap();
    assert!(project_summary.starts_with("v1\n"));
    assert!(project_summary.chars().count() <= 5200 + 1, "{}", project_summary.chars().count());
    assert!(fin["truncated_files"].as_array().unwrap().iter().any(|f| f.as_str().unwrap().ends_with("memory_summary.md")));

    let git = |args: &[&str]| {
        let o = Command::new("git").arg("-C").arg(env.memory_root()).args(args).output().unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    assert_eq!(git(&["rev-parse", "HEAD"]), sha);
    assert_eq!(git(&["status", "--porcelain"]), "", "memory root must be clean after finalize");
    let tracked = git(&["ls-files"]);
    assert!(!tracked.contains("state.db") && !tracked.contains(".staging") && !tracked.contains("phase2_workspace_diff"));

    let conn = Connection::open(env.memory_root().join("state.db")).unwrap();
    let statuses: Vec<(String, String)> = conn
        .prepare("SELECT conversation_id, status FROM sessions WHERE consolidated_at IS NOT NULL ORDER BY conversation_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(
        statuses,
        vec![("nouser".into(), "noop".into()), ("rich".into(), "consolidated".into()), ("trivial".into(), "noop".into())]
    );
    let (run_commit, finished): (String, Option<String>) = conn
        .query_row("SELECT commit_sha, finished_at FROM consolidation_runs WHERE run_id = ?1", [&run_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(run_commit, sha);
    assert!(finished.is_some());

    if env.engram_bin.is_some() {
        assert!(fin["engram_synced"].as_i64().unwrap() >= 3, "{fin}");
        let edb = Connection::open(env.engram_dir.join("engram.db")).unwrap();
        let topic = format!("consolidated/{repo_id}/memory-summary");
        let (n, project): (i64, String) = edb
            .query_row(
                "SELECT COUNT(*), MAX(project) FROM observations WHERE topic_key = ?1 AND deleted_at IS NULL",
                [&topic],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(project, "demo-repo", "upserts must use Engram's native project name");
        let leaked: i64 = edb
            .query_row("SELECT COUNT(*) FROM observations WHERE content LIKE '%ghp_%' OR content LIKE '%sk-proj-%'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(leaked, 0);
    }

    // SessionStart now injects both layers (no auto-consolidate trigger since backlog == 0).
    let v = env.json(&["hook", "session-start"], Some(&json!({"cwd": repo, "conversationId": "x"}).to_string()));
    let msg = v["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().unwrap();
    assert!(msg.contains("## Global memory summary") && msg.contains("## Project memory summary"));
    assert!(msg.contains("Engram project: demo-repo"));
    assert!(!msg.contains("<auto-consolidate-due>"), "{msg}");

    // ---- second run: nothing new -> no-change short circuit.
    let prep2 = env.json(&["consolidate", "prepare", "--cwd", &repo, "--current-conversation", "current"], None);
    assert_eq!(prep2["sessions"], json!([]), "{prep2}");
    assert_eq!(prep2["engram_observations_count"], json!(0), "own consolidated/ upserts must not loop back: {prep2}");
    assert_eq!(prep2["nothing_to_do"], json!(true));
    let run2 = prep2["run_id"].as_str().unwrap().to_string();
    let staging2 = PathBuf::from(prep2["staging_dir"].as_str().unwrap());
    let empty = staging2.join("phase1_results.json");
    fs::write(&empty, "[]").unwrap();
    let applied2 = env.json(&["consolidate", "apply-phase1", "--run-id", &run2, "--input", empty.to_str().unwrap()], None);
    assert_eq!(applied2["has_changes"], json!(false), "{applied2}");
    assert_eq!(applied2["finalized"], json!(true));
    assert!(!staging2.exists());
    assert!(!env.memory_root().join("phase2_workspace_diff.md").exists());
    assert_eq!(git(&["rev-parse", "HEAD"]), sha, "no new commit without changes");
    let again = env.json(&["consolidate", "finalize", "--run-id", &run2], None);
    assert_eq!(again["already_finalized"], json!(true));

    // Resumed conversation becomes eligible again.
    env.transcript("rich", &[rich_session(), vec![user("one more thing")]].concat(), Duration::from_secs(600));
    let prep3 = env.json(&["consolidate", "prepare", "--cwd", &repo, "--current-conversation", "current"], None);
    let ids3: Vec<&str> = prep3["sessions"].as_array().unwrap().iter().map(|s| s["conversation_id"].as_str().unwrap()).collect();
    assert_eq!(ids3, vec!["rich"]);

    // ---- status
    let st = env.json(&["status", "--cwd", &repo, "--json"], None);
    assert_eq!(st["repo"]["repo_id"], json!(repo_id));
    assert_eq!(st["global"]["memory_summary"]["exists"], json!(true));
    assert_eq!(st["project"]["memory_summary"]["over_budget"], json!(false));
    assert_eq!(st["last_consolidation"]["repo"]["run_id"], json!(run2));
    assert_eq!(st["auto_consolidate_due"], json!(false));
    assert!(st["auto_consolidate_reason"].is_null());
    assert!(st["last_auto_trigger_at"].is_string());
    let human = env.run(&["status", "--cwd", &repo], None);
    assert!(human.status.success());
    let human_out = String::from_utf8_lossy(&human.stdout);
    assert!(human_out.contains(&repo_id));
    assert!(human_out.contains("Auto-consolidate:"));
}

#[test]
fn consolidate_errors_are_json() {
    let env = Env::new();
    let out = env.run(&["consolidate", "apply-phase1", "--run-id", "../../etc", "--input", "/nonexistent"], None);
    assert!(!out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["error"].as_str().unwrap().contains("invalid run id"));
    let out = env.run(&["consolidate", "finalize", "--run-id", "unknown-run"], None);
    assert!(!out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["error"].is_string());
}
