//! Runtime context: every filesystem location the CLI touches, resolved once.
//!
//! All paths derive from `HOME` (plus a few explicit env overrides) so tests can
//! run against an isolated temporary home without touching real user data.

use std::env;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use codex_memory_core::storage::MemoryPaths;

/// Env var overriding the memory workspace root (default `$HOME/.agy-memory`).
pub const ENV_MEMORY_HOME: &str = "AGY_MEMORY_HOME";
/// Env var overriding the Antigravity brain directories (`:`-separated).
pub const ENV_BRAIN_DIRS: &str = "AGY_MEMORY_BRAIN_DIRS";
/// Env var overriding the `engram` binary location.
pub const ENV_ENGRAM_BIN: &str = "AGY_MEMORY_ENGRAM_BIN";
/// Engram's own data-dir override (shared with the `engram` binary).
pub const ENV_ENGRAM_DATA_DIR: &str = "ENGRAM_DATA_DIR";
/// Env var enabling/disabling Plan B automatic background consolidation (`0`/`false`/`off` disables).
pub const ENV_AUTO_CONSOLIDATE: &str = "AGY_MEMORY_AUTO_CONSOLIDATE";
/// Env var overriding the backlog threshold for automatic consolidation (default `5`).
pub const ENV_AUTO_CONSOLIDATE_MIN_SESSIONS: &str = "AGY_MEMORY_AUTO_CONSOLIDATE_MIN_SESSIONS";
/// Env var overriding the max hours since last consolidation before triggering (default `24`).
pub const ENV_AUTO_CONSOLIDATE_MAX_HOURS: &str = "AGY_MEMORY_AUTO_CONSOLIDATE_MAX_HOURS";
/// Env var overriding the per-repo cooldown window in minutes (default `60`).
pub const ENV_AUTO_CONSOLIDATE_COOLDOWN_MINUTES: &str = "AGY_MEMORY_AUTO_CONSOLIDATE_COOLDOWN_MINUTES";

pub const DEFAULT_AUTO_CONSOLIDATE_ENABLED: bool = true;
pub const DEFAULT_AUTO_CONSOLIDATE_MIN_SESSIONS: usize = 5;
pub const DEFAULT_AUTO_CONSOLIDATE_MAX_HOURS: u64 = 24;
pub const DEFAULT_AUTO_CONSOLIDATE_COOLDOWN_MINUTES: u64 = 60;
/// Unfinished consolidation runs started within this window suppress auto-triggers.
pub const IN_FLIGHT_RUN_WINDOW_MINUTES: i64 = 30;

/// Default location of the Engram binary installed by the plugin.
pub const DEFAULT_ENGRAM_BIN: &str = "/usr/local/bin/engram";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoConsolidateConfig {
    pub enabled: bool,
    pub min_sessions: usize,
    pub max_hours: u64,
    pub cooldown_minutes: u64,
}

impl Default for AutoConsolidateConfig {
    fn default() -> Self {
        Self {
            enabled: DEFAULT_AUTO_CONSOLIDATE_ENABLED,
            min_sessions: DEFAULT_AUTO_CONSOLIDATE_MIN_SESSIONS,
            max_hours: DEFAULT_AUTO_CONSOLIDATE_MAX_HOURS,
            cooldown_minutes: DEFAULT_AUTO_CONSOLIDATE_COOLDOWN_MINUTES,
        }
    }
}

impl AutoConsolidateConfig {
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Some(raw) = non_empty_env(ENV_AUTO_CONSOLIDATE) {
            cfg.enabled = parse_auto_consolidate_enabled(&raw);
        }
        if let Some(raw) = non_empty_env(ENV_AUTO_CONSOLIDATE_MIN_SESSIONS)
            && let Ok(val) = raw.trim().parse::<usize>()
            && val >= 1
        {
            cfg.min_sessions = val;
        }
        if let Some(raw) = non_empty_env(ENV_AUTO_CONSOLIDATE_MAX_HOURS)
            && let Ok(val) = raw.trim().parse::<u64>()
        {
            cfg.max_hours = val;
        }
        if let Some(raw) = non_empty_env(ENV_AUTO_CONSOLIDATE_COOLDOWN_MINUTES)
            && let Ok(val) = raw.trim().parse::<u64>()
        {
            cfg.cooldown_minutes = val;
        }
        cfg
    }
}

pub fn parse_auto_consolidate_enabled(raw: &str) -> bool {
    !matches!(raw.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off")
}

#[derive(Debug, Clone)]
pub struct Ctx {
    pub home: PathBuf,
    /// `~/.agy-memory`
    pub memory_root: PathBuf,
    /// Antigravity `<appDataDir>/brain` directories to scan for transcripts.
    pub brain_dirs: Vec<PathBuf>,
    /// Engram data dir (contains `engram.db`).
    pub engram_data_dir: PathBuf,
    /// Explicit Engram binary override (`None` = auto-detect).
    pub engram_bin_override: Option<PathBuf>,
    /// Automatic threshold-triggered background consolidation knobs.
    pub auto_consolidate: AutoConsolidateConfig,
    pub now: DateTime<Utc>,
}

impl Ctx {
    /// Build the context from the process environment.
    pub fn from_env() -> Ctx {
        let home = env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/root"));
        let mut ctx = Ctx::for_home(&home);
        if let Some(root) = non_empty_env(ENV_MEMORY_HOME) {
            ctx.memory_root = expand_tilde(&root, &home);
        }
        if let Some(dirs) = non_empty_env(ENV_BRAIN_DIRS) {
            ctx.brain_dirs = dirs
                .split(':')
                .filter(|s| !s.trim().is_empty())
                .map(|s| expand_tilde(s.trim(), &home))
                .collect();
        }
        if let Some(dir) = non_empty_env(ENV_ENGRAM_DATA_DIR) {
            ctx.engram_data_dir = expand_tilde(&dir, &home);
        }
        if let Some(bin) = non_empty_env(ENV_ENGRAM_BIN) {
            ctx.engram_bin_override = Some(expand_tilde(&bin, &home));
        }
        ctx.auto_consolidate = AutoConsolidateConfig::from_env();
        ctx
    }

    /// Context rooted at an explicit home directory (used by tests).
    pub fn for_home(home: &Path) -> Ctx {
        Ctx {
            home: home.to_path_buf(),
            memory_root: home.join(".agy-memory"),
            brain_dirs: vec![
                home.join(".gemini").join("antigravity").join("brain"),
                home.join(".gemini").join("antigravity-cli").join("brain"),
            ],
            engram_data_dir: home.join(".engram"),
            engram_bin_override: None,
            auto_consolidate: AutoConsolidateConfig::default(),
            now: Utc::now(),
        }
    }

    pub fn state_db_path(&self) -> PathBuf {
        self.memory_root.join("state.db")
    }

    pub fn engram_db_path(&self) -> PathBuf {
        self.engram_data_dir.join("engram.db")
    }

    pub fn staging_root(&self) -> PathBuf {
        self.memory_root.join(".staging")
    }

    pub fn memory_paths(&self) -> MemoryPaths {
        MemoryPaths::new(&self.memory_root)
    }

    pub fn global_dir(&self) -> PathBuf {
        self.memory_paths().global_dir()
    }

    pub fn project_dir(&self, repo_id: &str) -> PathBuf {
        self.memory_paths().project_dir(repo_id)
    }

    /// Resolve the `engram` binary: explicit override, the default install
    /// location, then `$PATH`.
    pub fn engram_bin(&self) -> Option<PathBuf> {
        if let Some(bin) = &self.engram_bin_override {
            return is_executable(bin).then(|| bin.clone());
        }
        let default = PathBuf::from(DEFAULT_ENGRAM_BIN);
        if is_executable(&default) {
            return Some(default);
        }
        let path = env::var_os("PATH")?;
        env::split_paths(&path)
            .map(|dir| dir.join("engram"))
            .find(|candidate| is_executable(candidate))
    }

    /// Expand `~` / `$HOME` prefixes against this context's home.
    pub fn expand(&self, raw: &str) -> PathBuf {
        expand_tilde(raw, &self.home)
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.trim().is_empty())
}

pub fn expand_tilde(raw: &str, home: &Path) -> PathBuf {
    let raw = raw.trim();
    if raw == "~" || raw == "$HOME" || raw == "${HOME}" {
        return home.to_path_buf();
    }
    for prefix in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn for_home_layout() {
        let ctx = Ctx::for_home(Path::new("/tmp/h"));
        assert_eq!(ctx.memory_root, PathBuf::from("/tmp/h/.agy-memory"));
        assert_eq!(ctx.state_db_path(), PathBuf::from("/tmp/h/.agy-memory/state.db"));
        assert_eq!(ctx.engram_db_path(), PathBuf::from("/tmp/h/.engram/engram.db"));
        assert_eq!(ctx.brain_dirs.len(), 2);
        assert!(ctx.brain_dirs[1].ends_with(".gemini/antigravity-cli/brain"));
    }

    #[test]
    fn tilde_expansion() {
        let home = Path::new("/home/u");
        assert_eq!(expand_tilde("~/.agy-memory/x", home), PathBuf::from("/home/u/.agy-memory/x"));
        assert_eq!(expand_tilde("$HOME/a", home), PathBuf::from("/home/u/a"));
        assert_eq!(expand_tilde("~", home), PathBuf::from("/home/u"));
        assert_eq!(expand_tilde("/abs", home), PathBuf::from("/abs"));
    }

    #[test]
    fn auto_consolidate_config_defaults_and_bool_parsing() {
        let cfg = AutoConsolidateConfig::default();
        assert!(cfg.enabled);
        assert_eq!(cfg.min_sessions, 5);
        assert_eq!(cfg.max_hours, 24);
        assert_eq!(cfg.cooldown_minutes, 60);

        for disabled in ["0", "false", "FALSE", "off", " Off "] {
            assert!(!parse_auto_consolidate_enabled(disabled), "{disabled:?}");
        }
        for enabled in ["1", "true", "on", "yes", "anything"] {
            assert!(parse_auto_consolidate_enabled(enabled), "{enabled:?}");
        }
    }
}
