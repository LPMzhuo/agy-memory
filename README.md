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
     - `SessionStart` (5s timeout): injects global + current project `memory_summary.md` inside `<agy-memory-context>`, increments summary injection counters in `state.db`, and evaluates Plan B automatic threshold-triggered consolidation (emitting `<auto-consolidate-due>` with the effective `Model` when thresholds, anti-recursion, in-flight, and cooldown checks pass).
     - `PreToolUse` (3s timeout): returns `{"decision": "allow"}` for read-only Engram MCP tools (`mem_search`, `mem_context`, `mem_timeline`, `mem_get_observation`, `mem_stats`, ...) and `{}` for everything else, so writes and deletes keep normal permission checks.
     - `PostToolUse` (3s timeout): silently tracks reads of `~/.agy-memory/` handbooks and Engram observations in `state.db` without polluting replies with `<citation_entries>` XML.
   - **Manual (`/consolidate-memory`) & Automatic Background Consolidation**:
     - **Manual**: run `/consolidate-memory` on demand using the configured manual model (default `Gemini Helium (Medium)`) for Phase 1 extraction (with a No-op gate) and serialized Phase 2 consolidation, returning a full report.
     - **Automatic (Plan B)**: when `SessionStart` emits `<auto-consolidate-due>`, the main agent launches one non-blocking background `Memory Consolidator` subagent using the configured auto model (default `Gemini Helium (Low)`) in parallel with answering the user; it runs `prepare -> Phase 1 -> apply-phase1 -> Phase 2 -> finalize` directly inside itself (prioritizing reusable cross-project lessons in `global/`), redacts secrets twice, upserts curated summaries to Engram by `topic_key`, and commits `~/.agy-memory/`.

3. **Native Left-Sidebar Memory Dashboard (`agy-memory mcp-ui`)**:
   - Registers a second stdio MCP server (`memory-ui`) in `mcp_config.json` exposing a single Antigravity MCP App `global` entrypoint titled **「记忆」** (full-page view in the left sidebar; no side-pane `aux_pane` clutter, no resident HTTP daemon, natively compatible with SSH remote sessions).
   - Serves a zero-CDN single-file HTML bundle embedded directly in `/usr/local/bin/agy-memory` (`ui/dist/index.html`, overrideable via `AGY_MEMORY_UI_HTML` during UI development).
   - All dashboard data reads and mutations run through `visibility: ["app"]` tools (invisible to the model, zero conversation token overhead):
     - **记忆总览**: KPI overview, recall counts & creation timestamps, search/filter/sort, pinning with delete guard, soft-delete recycle bin, restore, and FTS5-safe hard delete.
     - **双层手册**: Browse `global` and per-project `memory_summary.md` (with budget bars & injection counts), `MEMORY.md`, `rollout_summaries/` (with safe deletion + optional paired Engram soft-delete), and `~/.agy-memory` Git history with forward-commit revert.
     - **配置**: Configure auto/manual consolidation models and trigger thresholds persisted atomically to `~/.agy-memory/config.json`.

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

### Persistent Configuration (`~/.agy-memory/config.json`) & Environment Overrides

Settings are stored in `~/.agy-memory/config.json` (gitignored inside `~/.agy-memory/`, written atomically via `config.json.tmp` -> `rename`, and editable from the **「记忆」->「配置」** tab):

```json
{
  "version": 1,
  "auto_consolidate": {
    "enabled": true,
    "model": "Gemini Helium (Low)",
    "min_sessions": 5,
    "max_hours": 24
  },
  "manual_consolidate": {
    "model": "Gemini Helium (Medium)"
  }
}
```

Resolution precedence is strictly **Environment Variables > `~/.agy-memory/config.json` > Compiled Defaults** (if `config.json` is missing or corrupt, defaults are used safely):

| Variable | Default | Purpose |
|---|---|---|
| `AGY_MEMORY_AUTO_CONSOLIDATE` | enabled (`1`) | Set to `0`, `false`, or `off` to disable automatic background triggers (manual `/consolidate-memory` still works) |
| `AGY_MEMORY_AUTO_MODEL` | `Gemini Helium (Low)` | Override model used for automatic background consolidation (`<auto-consolidate-due>`) |
| `AGY_MEMORY_MANUAL_MODEL` | `Gemini Helium (Medium)` | Override model used for manual `/consolidate-memory` runs (`consolidate prepare`) |
| `AGY_MEMORY_AUTO_CONSOLIDATE_MIN_SESSIONS` | `5` | Minimum unconsolidated sessions in the 7-day window to trigger immediately |
| `AGY_MEMORY_AUTO_CONSOLIDATE_MAX_HOURS` | `24` | Max hours since last finished run before `>= 1` unconsolidated session triggers |
| `AGY_MEMORY_AUTO_CONSOLIDATE_COOLDOWN_MINUTES` | `60` | Minimum minutes between automatic triggers for the same repository |
| `AGY_MEMORY_UI_HTML` | embedded `ui/dist/index.html` | Optional local HTML file path for hot-reloading the MCP App UI without rebuilding Rust |

To opt out completely and use manual `/consolidate-memory` only:

```bash
export AGY_MEMORY_AUTO_CONSOLIDATE=0
```

## Repository Layout

```text
agy-memory/
├── plugin.json                        # Antigravity plugin manifest
├── mcp_config.json                    # Engram + memory-ui stdio MCP servers
├── hooks.json                         # SessionStart / PreToolUse / PostToolUse hooks
├── rules/AGENTS.md                    # Always-on dual-layer read/write memory protocol
├── skills/consolidate-memory/SKILL.md # /consolidate-memory in-session orchestration skill
├── ui/                                # Single-file MCP App frontend (Vite + ext-apps -> ui/dist/index.html)
├── upstream/                          # Pinned openai/codex GitHub links & sync guide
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

Expected `agy plugin list` components: `1 skill, 1 rule, 2 MCP servers, 1 hook` (`engram`, `memory-ui`).

### Windows (Build & Install)

1. **Prerequisites**: Install Rust stable (`1.89+`, `edition = "2024"`) with the `x86_64-pc-windows-gnu` or `x86_64-pc-windows-msvc` target.
   - Tip: if linking on Windows 11 with an older MinGW-w64 GCC fails at runtime with `0xC0000139` (missing `WaitOnAddress` / `WakeByAddress*`), set:
     ```powershell
     $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS = "-C link-self-contained=yes"
     ```
2. **Install `engram.exe`**: Download `engram_<ver>_windows_amd64.zip` and `checksums.txt` from `Gentleman-Programming/engram` releases (`v3.9.0+`), verify the SHA-256 hash (`Get-FileHash -Algorithm SHA256`), and extract `engram.exe` into your chosen install directory.
3. **Test & Build `agy-memory.exe`**:
   ```powershell
   cargo test --workspace
   cargo build --release -p agy-memory-cli
   ```
4. **Deploy the Antigravity Plugin**:
   ```powershell
   .\scripts\install.ps1 `
     -InstallDir "<path-to-bin>" `
     -DataDir "<path-to-agy-memory-data>" `
     -EngramDataDir "<path-to-engram-data>" `
     -DisableAutoConsolidate
   ```
   Pass `-Build` to run the release build inside the script, and omit `-DisableAutoConsolidate` if you want automatic background consolidation enabled. The script leaves `%USERPROFILE%\.gemini\config\config.json` untouched; enable the plugin via `customization://agy-memory`.

## Usage

- **Check workspace memory status** (includes `auto_consolidate_due`, `auto_consolidate_reason`, and `last_auto_trigger_at` in both human and `--json` output):
  ```bash
  /usr/local/bin/agy-memory status --cwd .
  /usr/local/bin/agy-memory status --cwd . --json
  ```
- **Real-time recall & save**: Automatic via `rules/AGENTS.md` and the `engram` MCP server during normal Antigravity sessions.
- **Consolidate recent sessions**: Run `/consolidate-memory` in Antigravity (default window: last `7` days, up to `20` sessions). Pass `--no-engram-sync` during `finalize` if you only want local Markdown updates.
- **Strict validation & single-commit baseline**: `finalize` strictly validates `v1` + 4 required headings + whitelist paths + zero symlinks + token/char budgets (never silently truncates; restores previous valid baseline on failure) and resets `~/.agy-memory/.git` to a single commit so deleted memories never linger in git history.
- **Audit or check status**:
  ```bash
  /usr/local/bin/agy-memory status --cwd . --json
  /usr/local/bin/agy-memory update --check --target all
  /usr/local/bin/agy-memory update --target agy_memory
  /usr/local/bin/agy-memory update --target engram
  ```
- **Background & one-click updates**: supports `stable` / `beta` channels via `~/.agy-memory/config.json` (`update.{auto_enabled,channel,check_interval_hours}` or `AGY_MEMORY_AUTO_UPDATE` / `AGY_MEMORY_UPDATE_CHANNEL`), SHA-256 verification, anti-retag checks, smoke tests, and automatic rollback on failure. GitHub Actions (`.github/workflows/release.yml`) publishes `linux-x86_64` and `darwin-arm64` archives plus `SHA256SUMS.txt` on `v*` tags.
- **Isolate Engram database (optional)**: Set `ENGRAM_DATA_DIR` in `mcp_config.json` or your shell environment; by default `~/.engram/engram.db` is shared cleanly across local agents.

## Upstream Codex Memory Sync

`crates/codex-memory-core/` intentionally mirrors [`openai/codex` (`codex-rs/memories/`)](https://github.com/openai/codex/tree/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories) with clean Antigravity decoupling without vendoring upstream source files. See [`upstream/UPSTREAM_SYNC.md`](upstream/UPSTREAM_SYNC.md) and [`upstream/codex-sync.json`](upstream/codex-sync.json) for the pinned commit SHA, GitHub links, file mapping, and upgrade checklist.

## License

Licensed under the [Apache License 2.0](LICENSE), with attribution to `openai/codex` for derived memory prompts and core consolidation architecture.
