# Upstream `openai/codex` Memory Sync Playbook

This project reuses and adapts the two-phase memory architecture, Rust data/storage/workspace modules, and Phase 1 / Phase 2 prompt templates from `openai/codex` (`codex-rs/memories/`, Apache-2.0).

Upstream source files are **not** vendored in this repository. Instead, this playbook and [`upstream/codex-sync.json`](codex-sync.json) pin the exact `openai/codex` commit SHA (`52baeae2e1fde193e0f879f33ba5c5e39d385686`) and link directly to the corresponding GitHub locations under [`codex-rs/memories/`](https://github.com/openai/codex/tree/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories).

---

## 1. File Mapping: Upstream Codex (GitHub) -> `crates/codex-memory-core/`

| Upstream Path (`openai/codex` @ `52baeae2`) | Local Derived Path (`crates/codex-memory-core/...`) | Adaptation Summary |
| --- | --- | --- |
| [`write/src/phase1_output.rs`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/src/phase1_output.rs) | [`src/phase1_output.rs`](../crates/codex-memory-core/src/phase1_output.rs) | Decoupled from `codex_protocol::MemoryVersion`, `codex_secrets`, `codex_utils_output_truncation`. Keeps `Phase1Output` JSON contract, automatic secret redaction on parse, `is_empty()` No-op gate, and `Stage1Record` (standalone mirror of `codex_state::Stage1Output` plus heat fields). |
| [`write/src/prompts.rs`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/src/prompts.rs) | [`src/prompts.rs`](../crates/codex-memory-core/src/prompts.rs) | Decoupled from `codex_utils_template` and `ModelInfo`. Uses lightweight embedded template substitution for `render_phase1_system`, `render_phase1_input`, and `render_phase2_consolidation` with dual-layer (`global/` + `projects/<repo_id>/`) and token/char budget parameters. |
| [`write/templates/memories/stage_one_system.md`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/templates/memories/stage_one_system.md) (and [`_v2.md`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/templates/memories/stage_one_system_v2.md)) | [`templates/memories/stage_one_system.md`](../crates/codex-memory-core/templates/memories/stage_one_system.md) | Preserves Codex's No-op gate, task outcome triage, evidence-first `Preference signals:`, `rollout_summary` + `raw_memory` formats, and prompt-injection safety. Adds dual-layer scope awareness (`global` vs `project`) and strips Antigravity-specific noise. |
| [`write/templates/memories/stage_one_input.md`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/templates/memories/stage_one_input.md) (and [`_v2.md`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/templates/memories/stage_one_input_v2.md)) | [`templates/memories/stage_one_input.md`](../crates/codex-memory-core/templates/memories/stage_one_input.md) | Adds `repo_id`, `rollout_git_branch`, and optional `engram_observations` section while keeping rollout metadata as hints and treating rollout text as untrusted data. |
| [`write/templates/memories/consolidation.md`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/templates/memories/consolidation.md) (and [`_v2.md`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/templates/memories/consolidation_v2.md)) | [`templates/memories/consolidation.md`](../crates/codex-memory-core/templates/memories/consolidation.md) | Preserves Codex's INIT / INCREMENTAL UPDATE workflow, `phase2_workspace_diff.md` diff-first routing, `# Task Group` `MEMORY.md` schema, and `v1`-prefixed `memory_summary.md` schema. **Intentional divergence**: removes `skills/` auto-generation (handled by Antigravity `/learn`), adds dual-layer `global/` (<= 1000 tokens / 3500 chars) + `projects/<repo_id>/` (<= 1500 tokens / 5200 chars) hard budgets, and documents 30-day handbook-only pruning (never deleting from Engram). |
| [`write/src/storage.rs`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/src/storage.rs) & [`write/src/lib.rs`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/src/lib.rs) | [`src/storage.rs`](../crates/codex-memory-core/src/storage.rs) | Decoupled from `tokio`, `codex_state`, and `uuid`. Synchronous filesystem helpers for dual-layer layout (`MemoryPaths`), deterministic `<YYYY-MM-DD>_<slug>-<hash4>` rollout summary filenames, stable ascending `thread_id` ordering in `raw_memories.md`, stale rollout summary pruning, and `v1`-preserving token/char-capped summary truncation. |
| [`write/src/workspace.rs`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/src/workspace.rs) | [`src/workspace.rs`](../crates/codex-memory-core/src/workspace.rs) | Decoupled from `codex_git_utils` and `tokio`. Standard `git` CLI helpers for `phase2_workspace_diff.md`, symlink defense, strict consolidation whitelist/heading/budget validation (`validate_consolidation_workspace`), baseline restore on failure (`restore_git_baseline`), and single-commit baseline reset (`reset_git_repository`). |
| [`write/src/workspace_lock.rs`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/src/workspace_lock.rs) | [`src/workspace_lock.rs`](../crates/codex-memory-core/src/workspace_lock.rs) | Sibling OS advisory file lock (`<memory_root>.lock`) via `std::fs::File::try_lock()` so git resets never replace the locked inode. |
| [`README.md`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/README.md) & [`write/src/phase2.rs`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/src/phase2.rs) (Phase 2 selection rules) | [`src/selection.rs`](../crates/codex-memory-core/src/selection.rs) | Implements Codex's Phase 2 selection rules with layered windows (`project`: 30d, `global`: 180d) and `pinned` exemption from staleness/capacity pruning. |
| `codex_secrets::redact_secrets` (referenced in [`write/src/phase1_output.rs`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/write/src/phase1_output.rs#L4)) | [`src/redact.rs`](../crates/codex-memory-core/src/redact.rs) | Standalone regex redaction pipeline: strips `<agy-memory-context>...</agy-memory-context>`, masks `<private>...</private>` -> `[REDACTED_PRIVATE]`, and redacts API keys, tokens, JWTs, PEM keys, URL basic auth, and credential assignments -> `[REDACTED_SECRET]`. |
| [`read/src/citations.rs`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/read/src/citations.rs), [`read/src/usage.rs`](https://github.com/openai/codex/blob/52baeae2e1fde193e0f879f33ba5c5e39d385686/codex-rs/memories/read/src/usage.rs) | *(reference only — not ported)* | Intentionally omitted from runtime per `agy-memory` design: no `<citation_entries>` XML in assistant replies; read heat is tracked silently via Antigravity `PostToolUse` hook in `crates/agy-memory-cli`. |

---

## 2. How to Pull and Migrate a Future `openai/codex` Memory Upgrade

Follow this repeatable 4-step workflow whenever `openai/codex` updates [`codex-rs/memories/`](https://github.com/openai/codex/tree/main/codex-rs/memories):

### Step 1: Check Upstream Commits Since Pinned SHA

Read `upstream_commit_sha` from `upstream/codex-sync.json`, then inspect upstream changes touching `codex-rs/memories`:

```bash
OLD_SHA=$(jq -r '.upstream_commit_sha' upstream/codex-sync.json)
NEW_SHA=$(curl -fsSL -H "User-Agent: agy-memory" \
  https://api.github.com/repos/openai/codex/commits/main | jq -r '.sha')

echo "Pinned: $OLD_SHA -> Latest: $NEW_SHA"
echo "Compare: https://github.com/openai/codex/compare/${OLD_SHA}...${NEW_SHA}"
curl -fsSL -H "User-Agent: agy-memory" \
  "https://api.github.com/repos/openai/codex/compare/${OLD_SHA}...${NEW_SHA}" \
  | jq -r '.files[] | select(.filename | startswith("codex-rs/memories/")) | "\(.status)\t\(.filename)"'
```

If the output is empty, `codex-rs/memories/` has not changed — nothing to migrate.

### Step 2: Review the Exact Upstream Diff on GitHub

Open the compare URL printed above, or print the patches for `codex-rs/memories/` directly from the GitHub API:

```bash
curl -fsSL -H "User-Agent: agy-memory" \
  "https://api.github.com/repos/openai/codex/compare/${OLD_SHA}...${NEW_SHA}" \
  | jq -r '.files[] | select(.filename | startswith("codex-rs/memories/")) | "=== \(.filename) (\(.status)) ===\n\(.patch // "(no patch)")\n"'
```

Focus first on:
1. Prompt templates (`write/templates/memories/*.md`) — especially No-op gate criteria, `Preference signals:` wording, `memory_summary.md` schema version (`v1` vs future `v2`), and incremental forgetting rules.
2. Output schema (`write/src/phase1_output.rs`) — new or removed JSON keys or version bumps.
3. Storage & workspace invariants (`write/src/storage.rs`, `write/src/workspace.rs`) — diff limits, symlink guards, ordering rules, summary validation.

### Step 3: Port Relevant Changes into `crates/codex-memory-core/`

Apply upstream improvements to the corresponding files in `crates/codex-memory-core/` while preserving the intentional `agy-memory` invariants:
- No `codex-core` / `codex-state` / `codex-protocol` coupling.
- Dual-layer layout (`global/` + `projects/<repo_id>/`).
- Hard token/char caps (`global`: 1000 tokens / 3500 chars; `project`: 1500 tokens / 5200 chars).
- No auto-generated `skills/` directory.
- No `<citation_entries>` XML in user-visible responses.
- Keep `crates/agy-memory-cli/` untouched unless a public API signature intentionally evolves.

### Step 4: Verify & Update Pinned Links

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Update `upstream/codex-sync.json` (`upstream_commit_sha`, `upstream_commit_date`, `upstream_tree_url`, `synced_at`, and per-file `url` / `bytes` / `sha256` entries) and the pinned commit links in this table, then commit the metadata update and `crates/codex-memory-core/` adaptation together so `git show` documents the exact upstream-to-local migration.
