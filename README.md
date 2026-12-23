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
     - `state.db` (SQLite tracking session watermarks, `memory_usage` read heat, and `consolidation_runs`)
   - **Lifecycle Hooks (`hooks.json`)**:
     - `SessionStart` (5s timeout): injects global + current project `memory_summary.md` inside `<agy-memory-context>` plus a lightweight backlog hint when `>= 5` unconsolidated sessions accumulate.
     - `PreToolUse` (3s timeout): returns `{"decision": "allow"}` for read-only Engram MCP tools (`mem_search`, `mem_context`, `mem_timeline`, `mem_get_observation`, `mem_stats`, ...) and `{}` for everything else, so writes and deletes keep normal permission checks.
     - `PostToolUse` (3s timeout): silently tracks reads of `~/.agy-memory/` handbooks and Engram observations in `state.db` without polluting replies with `<citation_entries>` XML.
   - **Manual In-Session Consolidation (`/consolidate-memory`)**:
     - Triggered strictly on demand using in-session `Gemini Helium (Medium)` subagents: Phase 1 extracts structured memory with a No-op gate; Phase 2 runs serially against `phase2_workspace_diff.md` to merge handbooks, prune `> 30`-day low-heat handbook items (never deleting from Engram), redact secrets twice, upsert curated summaries back to Engram by `topic_key`, and commit `~/.agy-memory/`.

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

- **Check workspace memory status**:
  ```bash
  /usr/local/bin/agy-memory status --cwd .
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
