# agy-memory

Zero-daemon, 100% local dual-layer persistent memory plugin for Antigravity, combining **Engram** real-time SQLite FTS5 recall with **Codex-style** versioned Markdown handbooks.

## Architecture Overview

`agy-memory` pairs two complementary local memory layers with zero background daemons and zero external LLM APIs:

1. **Real-Time Full-Text Recall Layer (Engram)**:
   - Runs `/usr/local/bin/engram mcp --tools=agent,mem_timeline,mem_stats` over stdio MCP backed by SQLite FTS5 (`trigram` tokenizer with native Chinese and English substring recall) at `~/.engram/engram.db` (configurable via `ENGRAM_DATA_DIR`).
   - During everyday sessions, the model captures high-signal bugfixes, architecture decisions, and preferences via `mem_save` (`What`/`Why`/`Where`/`Learned`, `topic_key`) and retrieves cold history via 3-layer progressive disclosure (`mem_search` -> `mem_timeline` -> `mem_get_observation`).
   - Engram names projects natively (git remote repo name, else directory basename) and rejects unknown names such as the handbook Repo ID (`<repo_slug>__<hash8>`). The rules therefore bind each conversation with `mem_session_start(id=<conversation ID>, directory=<cwd>)` and save with `session_id`, leaving `project` unset.
   - Note: Engram v3.9.0 places `mem_timeline` and `mem_stats` in the `admin` profile, so `mcp_config.json` enables `--tools=agent,mem_timeline,mem_stats` to expose 3-layer progressive disclosure without enabling destructive admin tools like `mem_delete`.

2. **Consolidated Handbook Layer (Codex-Style Rust Core + `/consolidate-memory`)**:
   - Stores Git-versioned global and per-repository handbooks under `~/.agy-memory/`:
     - `global/{memory_summary.md, MEMORY.md, rollout_summaries/}` (`memory_summary.md` capped at `<= 1000` tokens / `~3500` chars)
     - `projects/<repo_id>/{memory_summary.md, MEMORY.md, rollout_summaries/}` (`memory_summary.md` capped at `<= 1500` tokens / `~5200` chars)
     - `state.db` (SQLite tracking session watermarks, `memory_usage` read heat, `consolidation_runs`, and `meta` auto-trigger cooldowns)
   - **Lifecycle Hooks (`hooks.json`)**:
     - `SessionStart` (5s timeout): injects global + current project `memory_summary.md` inside `<agy-memory-context>` and evaluates Plan B automatic threshold-triggered consolidation (emitting `<auto-consolidate-due>` when thresholds, anti-recursion, in-flight, and cooldown checks pass).
     - `PreToolUse` (3s timeout): returns `{"decision": "allow"}` for read-only Engram MCP tools (`mem_search`, `mem_context`, `mem_timeline`, `mem_get_observation`, `mem_stats`, ...) and `{}` for everything else, so writes and deletes keep normal permission checks.
     - `PostToolUse` (3s timeout): silently tracks reads of `~/.agy-memory/` handbooks and Engram observations in `state.db` without polluting replies with `<citation_entries>` XML.
   - **Manual (`/consolidate-memory`) & Automatic Background Consolidation**:
     - **Manual**: run `/consolidate-memory` on demand using `Gemini Helium (Medium)` subagents for Phase 1 extraction (with a No-op gate) and serialized Phase 2 consolidation, returning a full report.
     - **Automatic (Plan B)**: when `SessionStart` emits `<auto-consolidate-due>`, the main agent launches one non-blocking background `Memory Consolidator` subagent (`Gemini Helium (Low)`) in parallel with answering the user; it runs `prepare -> Phase 1 -> apply-phase1 -> Phase 2 -> finalize` directly inside itself (prioritizing reusable cross-project lessons in `global/`), redacts secrets twice, upserts curated summaries to Engram by `topic_key`, and commits `~/.agy-memory/`.

## Automatic Background Consolidation (Plan B)

`agy-memory` automatically schedules lightweight in-session background consolidation without any external daemon or cron job:

- **Trigger thresholds** (evaluated on `SessionStart`):
  - `unconsolidated_sessions >= 5` in the last 7 days, **or**
  - `unconsolidated_sessions >= 1` **and** either never consolidated or `>= 24` hours since the last finished consolidation for the repository.
  - Zero unconsolidated sessions never triggers.
- **Safety guards**:
  - **Anti-recursion**: `SessionStart` checks `rootConversationId` vs `conversationId` in its hook payload. Subagent sessions (`rootConversationId` present and different from `conversationId`) never receive `<auto-consolidate-due>` and never touch cooldown state.
  - **Per-repo cooldown**: when a trigger fires, `SessionStart` records `auto_trigger:<repo_id>` in `state.db`'s `meta` table and suppresses repeat triggers for that repository for `60` minutes.
  - **In-flight guard**: any unfinished `consolidation_runs` row (`finished_at IS NULL`) started within the last `30` minutes suppresses new triggers.
  - **Non-blocking**: `rules/AGENTS.md` instructs the main agent to launch one background `Memory Consolidator` (`Gemini Helium (Low)`) subagent in parallel and answer the user without waiting.

### Environment Variable Knobs

| Variable | Default | Purpose |
|---|---|---|
| `AGY_MEMORY_AUTO_CONSOLIDATE` | enabled (`1`) | Set to `0`, `false`, or `off` to disable automatic background triggers (manual `/consolidate-memory` still works) |
| `AGY_MEMORY_AUTO_CONSOLIDATE_MIN_SESSIONS` | `5` | Minimum unconsolidated sessions in the 7-day window to trigger immediately |
| `AGY_MEMORY_AUTO_CONSOLIDATE_MAX_HOURS` | `24` | Max hours since last finished run before `>= 1` unconsolidated session triggers |
| `AGY_MEMORY_AUTO_CONSOLIDATE_COOLDOWN_MINUTES` | `60` | Minimum minutes between automatic triggers for the same repository |

To opt out completely and use manual `/consolidate-memory` only:

```bash
export AGY_MEMORY_AUTO_CONSOLIDATE=0
```

## Repository Layout

```text
agy-memory/
├── plugin.json                        # Antigravity plugin manifest
├── mcp_config.json                    # Engram stdio MCP server config
├── hooks.json                         # SessionStart / PreToolUse / PostToolUse hooks
├── rules/AGENTS.md                    # Always-on dual-layer read/write memory protocol
├── skills/consolidate-memory/SKILL.md # /consolidate-memory in-session orchestration skill
├── upstream/                          # Pinned openai/codex memory snapshots & sync guide
│   ├── codex/
│   ├── codex-sync.json
│   └── UPSTREAM_SYNC.md
└── crates/
    ├── codex-memory-core/             # Decoupled Rust mirror of openai/codex memory core
    └── agy-memory-cli/                # Antigravity hooks, transcript parser, SQLite state, consolidation CLI
```

## Install & Rebuild

### 1. Install `engram` (Linux x64)

Download the latest `Gentleman-Programming/engram` release (`v3.9.0+`), verify `checksums.txt`, and install to `/usr/local/bin/engram`:

```bash
engram version
```

### 2. Build & Install `agy-memory` Rust Binary

```bash
cargo test --workspace
cargo build --release -p agy-memory-cli
install -m 0755 target/release/agy-memory /usr/local/bin/agy-memory
```

### 3. Validate & Install the Antigravity Plugin

```bash
agy plugin validate --strict /path/to/agy-memory
agy plugin install /path/to/agy-memory
agy plugin list
```

Expected `agy plugin list` components: `1 skill, 1 rule, 1 MCP server, 1 hook`.

## Usage

- **Check workspace memory status** (includes `auto_consolidate_due`, `auto_consolidate_reason`, and `last_auto_trigger_at` in both human and `--json` output):
  ```bash
  /usr/local/bin/agy-memory status --cwd .
  /usr/local/bin/agy-memory status --cwd . --json
  ```
- **Real-time recall & save**: Automatic via `rules/AGENTS.md` and the `engram` MCP server during normal Antigravity sessions.
- **Consolidate recent sessions**: Run `/consolidate-memory` in Antigravity (default window: last `7` days, up to `20` sessions). Pass `--no-engram-sync` during `finalize` if you only want local Markdown updates.
- **Audit or roll back handbook changes**:
  ```bash
  git -C ~/.agy-memory log --oneline -n 10
  git -C ~/.agy-memory diff HEAD~1
  ```
- **Isolate Engram database (optional)**: Set `ENGRAM_DATA_DIR` in `mcp_config.json` or your shell environment; by default `~/.engram/engram.db` is shared cleanly across local agents.

## Upstream Codex Memory Sync

`crates/codex-memory-core/` intentionally mirrors `openai/codex` (`codex-rs/memories/`) with clean Antigravity decoupling so future upstream Codex memory improvements can be diffed and migrated systematically. See [`upstream/UPSTREAM_SYNC.md`](upstream/UPSTREAM_SYNC.md) and [`upstream/codex-sync.json`](upstream/codex-sync.json) for the pinned commit SHA, file mapping, and upgrade checklist.

## License

Licensed under the [Apache License 2.0](LICENSE), with attribution to `openai/codex` for derived memory prompts and core consolidation architecture.
