use std::path::PathBuf;
use std::process::ExitCode;

use agy_memory_cli::config::Ctx;
use agy_memory_cli::consolidate::{self, PrepareOpts};
use agy_memory_cli::gateway;
use agy_memory_cli::hooks::{HookKind, run_hook_stdio};
use agy_memory_cli::mcp_ui;
use agy_memory_cli::repo_id::resolve_repo;
use agy_memory_cli::status;
use agy_memory_cli::updater;
use clap::{Parser, Subcommand};
use serde_json::json;

#[derive(Parser)]
#[command(name = "agy-memory", version, about = "Antigravity dual-layer memory runtime (Engram + Codex-style consolidation)")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Lifecycle hook handlers (JSON on stdin, JSON on stdout; never fail).
    Hook {
        /// session-start | pre-tool-use | post-tool-use
        event: String,
    },
    /// Two-phase consolidation pipeline driven by /consolidate-memory.
    Consolidate {
        #[command(subcommand)]
        step: ConsolidateStep,
    },
    /// Show Repo ID, Engram availability, summary budgets, backlog and last run.
    Status {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Print the canonical Repo ID for a directory.
    RepoId {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Inspect external/local LLM gateways and fetch their exact available models.
    Gateway {
        #[command(subcommand)]
        action: GatewayAction,
    },
    /// Run the MCP App stdio server (memory dashboard UI + app-only tools).
    McpUi,
    /// Check for or apply updates for agy-memory and optionally engram.
    Update {
        /// Check only without installing.
        #[arg(long)]
        check: bool,
        /// Release channel override: stable | beta.
        #[arg(long)]
        channel: Option<String>,
        /// Also check/update the engram binary (`agy_memory` | `engram` | `all`).
        #[arg(long, default_value = "agy_memory")]
        target: String,
        /// Reinstall even if already up to date.
        #[arg(long)]
        force: bool,
        /// Silent non-blocking background auto-update check (used by SessionStart).
        #[arg(long)]
        background: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum GatewayAction {
    /// Connect to a gateway endpoint and fetch its live `/v1/models` catalog verbatim.
    Models {
        /// Gateway base URL (defaults to `phase1.gateway_url` in config.json).
        #[arg(long)]
        url: Option<String>,
        /// Optional environment variable name providing the API key.
        #[arg(long)]
        api_key_env: Option<String>,
    },
}

#[derive(Subcommand)]
enum ConsolidateStep {
    /// Select eligible sessions + new Engram observations and stage Phase 1 inputs.
    Prepare {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long, default_value_t = 7)]
        days: i64,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Conversation running the consolidation (always skipped).
        #[arg(long)]
        current_conversation: Option<String>,
        /// Also consider subagent conversations (skipped by default).
        #[arg(long)]
        include_subagents: bool,
        /// Consider sessions from every repository, not only the current one.
        #[arg(long)]
        all_repos: bool,
    },
    /// Run Phase 1 extraction directly via the configured gateway API (or report native subagent fallback).
    #[command(name = "run-phase1")]
    RunPhase1 {
        #[arg(long)]
        run_id: String,
        /// Optional concurrency override (`1..=8`).
        #[arg(long)]
        concurrency: Option<usize>,
    },
    /// Ingest Phase 1 JSON results, rebuild raw memories and write the Phase 2 diff.
    #[command(name = "apply-phase1")]
    ApplyPhase1 {
        #[arg(long)]
        run_id: String,
        #[arg(long)]
        input: PathBuf,
    },
    /// Redact + strictly validate handbooks, sync Engram, reset single-commit baseline and advance watermarks.
    Finalize {
        #[arg(long)]
        run_id: String,
        #[arg(long)]
        no_engram_sync: bool,
    },
    /// Strictly validate Phase 2 handbooks without committing or restoring (for agent self-check).
    Validate {
        #[arg(long)]
        run_id: String,
    },
    /// Abort an active consolidation run, restore the last valid baseline, and release its lease.
    Fail {
        #[arg(long)]
        run_id: String,
        #[arg(long)]
        reason: String,
    },
}

fn hook_kind(event: &str) -> Option<HookKind> {
    match event.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "session-start" | "sessionstart" => Some(HookKind::SessionStart),
        "pre-tool-use" | "pretooluse" => Some(HookKind::PreToolUse),
        "post-tool-use" | "posttooluse" => Some(HookKind::PostToolUse),
        _ => None,
    }
}

fn cwd_or_current(cwd: Option<PathBuf>) -> PathBuf {
    cwd.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")))
}

fn main() -> ExitCode {
    // Hooks bypass clap entirely so that no argument problem can ever produce
    // non-JSON output or a non-zero exit on the hook protocol channel.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("hook") {
        match args.get(2).and_then(|e| hook_kind(e)) {
            Some(kind) => run_hook_stdio(kind),
            None => {
                eprintln!("agy-memory hook: unknown event {:?}", args.get(2));
                println!("{{}}");
            }
        }
        return ExitCode::SUCCESS;
    }

    let cli = Cli::parse();
    let ctx = Ctx::from_env();
    let (label, result) = match cli.command {
        Command::Hook { .. } => unreachable!("handled above"),
        Command::Status { cwd, json } => {
            let cwd = cwd_or_current(cwd);
            match status::status(&ctx, &cwd) {
                Ok(v) if json => {
                    println!("{v}");
                    return ExitCode::SUCCESS;
                }
                Ok(v) => {
                    println!("{}", status::render_human(&v));
                    return ExitCode::SUCCESS;
                }
                Err(e) => ("status", Err(e)),
            }
        }
        Command::RepoId { cwd, json } => {
            let info = resolve_repo(&cwd_or_current(cwd));
            if json {
                println!("{}", serde_json::to_string(&info).unwrap_or_default());
            } else {
                println!("{}", info.repo_id);
            }
            return ExitCode::SUCCESS;
        }
        Command::Gateway { action } => match action {
            GatewayAction::Models { url, api_key_env } => {
                let target_url = url.as_deref().unwrap_or(&ctx.phase1.gateway_url);
                let key_env = api_key_env.as_deref().or_else(|| {
                    (!ctx.phase1.gateway_api_key_env.trim().is_empty())
                        .then_some(ctx.phase1.gateway_api_key_env.as_str())
                });
                let res = gateway::probe_gateway(target_url, key_env);
                ("gateway models", Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({}))))
            }
        },
        Command::McpUi => {
            if let Err(err) = mcp_ui::run_stdio_server(&ctx) {
                eprintln!("agy-memory mcp-ui: {err:#}");
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        Command::Update { check, channel, target, force, background, json: _ } => {
            if background {
                updater::run_background_update(&ctx);
                return ExitCode::SUCCESS;
            }
            let target_norm = target.trim().to_ascii_lowercase();
            let res = if check {
                let include_engram = matches!(target_norm.as_str(), "engram" | "all");
                updater::check_updates(&ctx, channel.as_deref(), include_engram)
                    .and_then(|r| Ok(serde_json::to_value(r)?))
            } else if target_norm == "engram" {
                updater::apply_engram_update(&ctx, force).and_then(|r| Ok(serde_json::to_value(r)?))
            } else if target_norm == "all" {
                let r1 = updater::apply_agy_memory_update(&ctx, channel.as_deref(), force);
                let r2 = updater::apply_engram_update(&ctx, force);
                match (r1, r2) {
                    (Ok(a), Ok(e)) => Ok(json!({ "agy_memory": a, "engram": e })),
                    (Err(err), _) | (_, Err(err)) => Err(err),
                }
            } else {
                updater::apply_agy_memory_update(&ctx, channel.as_deref(), force)
                    .and_then(|r| Ok(serde_json::to_value(r)?))
            };
            ("update", res)
        }
        Command::Consolidate { step } => match step {
            ConsolidateStep::Prepare { cwd, days, limit, current_conversation, include_subagents, all_repos } => {
                let opts = PrepareOpts {
                    cwd: agy_memory_cli::repo_id::canonical_or_lexical(&cwd_or_current(cwd)),
                    days,
                    limit,
                    current_conversation,
                    include_subagents,
                    all_repos,
                };
                ("consolidate prepare", consolidate::prepare(&ctx, &opts))
            }
            ConsolidateStep::RunPhase1 { run_id, concurrency } => {
                ("consolidate run-phase1", consolidate::run_phase1(&ctx, &run_id, concurrency))
            }
            ConsolidateStep::ApplyPhase1 { run_id, input } => {
                ("consolidate apply-phase1", consolidate::apply_phase1(&ctx, &run_id, &input))
            }
            ConsolidateStep::Validate { run_id } => {
                ("consolidate validate", consolidate::validate(&ctx, &run_id))
            }
            ConsolidateStep::Fail { run_id, reason } => {
                ("consolidate fail", consolidate::fail(&ctx, &run_id, &reason))
            }
            ConsolidateStep::Finalize { run_id, no_engram_sync } => {
                ("consolidate finalize", consolidate::finalize(&ctx, &run_id, no_engram_sync))
            }
        },
    };
    match result {
        Ok(v) => {
            println!("{v}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            println!("{}", json!({ "error": format!("{err:#}"), "command": label }));
            eprintln!("agy-memory {label}: {err:#}");
            ExitCode::FAILURE
        }
    }
}
