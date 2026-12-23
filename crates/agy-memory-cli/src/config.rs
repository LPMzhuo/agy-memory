//! Runtime context and persistent configuration (`~/.agy-memory/config.json`).
//!
//! All paths derive from `HOME` (plus a few explicit env overrides) so tests can
//! run against an isolated temporary home without touching real user data.
//! Configuration precedence is strictly:
//! `env vars > ~/.agy-memory/config.json > compiled defaults`.

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use codex_memory_core::storage::MemoryPaths;
use serde::{Deserialize, Serialize};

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
/// Env var overriding the automatic background consolidation model name.
pub const ENV_AUTO_MODEL: &str = "AGY_MEMORY_AUTO_MODEL";
/// Env var overriding the manual `/consolidate-memory` model name.
pub const ENV_MANUAL_MODEL: &str = "AGY_MEMORY_MANUAL_MODEL";
/// Env var overriding the embedded MCP App HTML with a local file path (dev hot-reload).
pub const ENV_UI_HTML: &str = "AGY_MEMORY_UI_HTML";
/// Env var enabling/disabling background auto-update checks (`0`/`false`/`off` disables).
pub const ENV_AUTO_UPDATE: &str = "AGY_MEMORY_AUTO_UPDATE";
/// Env var overriding the update channel (`stable` | `beta`).
pub const ENV_UPDATE_CHANNEL: &str = "AGY_MEMORY_UPDATE_CHANNEL";
/// Env var overriding the GitHub repository slug used for self-updates.
pub const ENV_UPDATE_REPO: &str = "AGY_MEMORY_UPDATE_REPO";
/// Env var overriding Phase 1 max rendered transcript characters per session.
pub const ENV_PHASE1_MAX_CHARS: &str = "AGY_MEMORY_PHASE1_MAX_CHARS";

pub const CONFIG_FILENAME: &str = "config.json";
pub const CONFIG_TMP_FILENAME: &str = "config.json.tmp";
pub const CONFIG_VERSION: u32 = 1;

pub const DEFAULT_AUTO_CONSOLIDATE_ENABLED: bool = true;
pub const DEFAULT_AUTO_MODEL: &str = "Gemini Helium (Low)";
pub const DEFAULT_MANUAL_MODEL: &str = "Gemini Helium (Medium)";
pub const DEFAULT_AUTO_CONSOLIDATE_MIN_SESSIONS: usize = 5;
pub const DEFAULT_AUTO_CONSOLIDATE_MAX_HOURS: u64 = 24;
pub const DEFAULT_AUTO_CONSOLIDATE_COOLDOWN_MINUTES: u64 = 60;
pub const DEFAULT_AUTO_UPDATE_ENABLED: bool = true;
pub const DEFAULT_UPDATE_CHANNEL: &str = "stable";
pub const DEFAULT_UPDATE_CHECK_INTERVAL_HOURS: u64 = 24;
pub const DEFAULT_UPDATE_REPO: &str = "sunstrikes/agy-memory";
pub const DEFAULT_PHASE1_MAX_CHARS: usize = 120_000;
/// Unfinished consolidation runs started within this window suppress auto-triggers.
pub const IN_FLIGHT_RUN_WINDOW_MINUTES: i64 = 30;

/// Default location of the Engram binary installed by the plugin.
pub const DEFAULT_ENGRAM_BIN: &str = "/usr/local/bin/engram";

/// Built-in model presets offered by the configuration UI (free-form custom strings also allowed).
pub const MODEL_PRESETS: &[&str] = &[
    "Gemini Helium (Low)",
    "Gemini Helium (Medium)",
    "Gemini Helium (High)",
    "Gemini Helium (XHigh)",
    "Gemini Hydrogen (Low)",
    "Gemini Hydrogen (Medium)",
    "Gemini Hydrogen (High)",
    "Gemini Carbon (Medium)",
    "Gemini Carbon (High)",
    "Gemini Neon (Medium)",
    "Gemini Neon (High)",
    "Gemini Neon (XHigh)",
    "inherit",
    "flash_lite",
    "flash",
    "pro",
];

fn default_config_version() -> u32 {
    CONFIG_VERSION
}
fn default_auto_enabled() -> bool {
    DEFAULT_AUTO_CONSOLIDATE_ENABLED
}
fn default_auto_model() -> String {
    DEFAULT_AUTO_MODEL.to_string()
}
fn default_manual_model() -> String {
    DEFAULT_MANUAL_MODEL.to_string()
}
fn default_min_sessions() -> usize {
    DEFAULT_AUTO_CONSOLIDATE_MIN_SESSIONS
}
fn default_max_hours() -> u64 {
    DEFAULT_AUTO_CONSOLIDATE_MAX_HOURS
}
fn default_update_enabled() -> bool {
    DEFAULT_AUTO_UPDATE_ENABLED
}
fn default_update_channel() -> String {
    DEFAULT_UPDATE_CHANNEL.to_string()
}
fn default_update_interval_hours() -> u64 {
    DEFAULT_UPDATE_CHECK_INTERVAL_HOURS
}

pub fn normalize_update_channel(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "stable" | "release" => Some("stable"),
        "beta" | "prerelease" | "pre" => Some("beta"),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateConfigData {
    #[serde(default = "default_update_enabled")]
    pub auto_enabled: bool,
    #[serde(default = "default_update_channel")]
    pub channel: String,
    #[serde(default = "default_update_interval_hours")]
    pub check_interval_hours: u64,
}

impl Default for UpdateConfigData {
    fn default() -> Self {
        Self {
            auto_enabled: DEFAULT_AUTO_UPDATE_ENABLED,
            channel: DEFAULT_UPDATE_CHANNEL.to_string(),
            check_interval_hours: DEFAULT_UPDATE_CHECK_INTERVAL_HOURS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoConsolidateData {
    #[serde(default = "default_auto_enabled")]
    pub enabled: bool,
    #[serde(default = "default_auto_model")]
    pub model: String,
    #[serde(default = "default_min_sessions")]
    pub min_sessions: usize,
    #[serde(default = "default_max_hours")]
    pub max_hours: u64,
}

impl Default for AutoConsolidateData {
    fn default() -> Self {
        Self {
            enabled: DEFAULT_AUTO_CONSOLIDATE_ENABLED,
            model: DEFAULT_AUTO_MODEL.to_string(),
            min_sessions: DEFAULT_AUTO_CONSOLIDATE_MIN_SESSIONS,
            max_hours: DEFAULT_AUTO_CONSOLIDATE_MAX_HOURS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualConsolidateData {
    #[serde(default = "default_manual_model")]
    pub model: String,
}

impl Default for ManualConsolidateData {
    fn default() -> Self {
        Self {
            model: DEFAULT_MANUAL_MODEL.to_string(),
        }
    }
}

/// User-facing config structure shared between `~/.agy-memory/config.json` and the UI contract.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConfigData {
    #[serde(default)]
    pub auto_consolidate: AutoConsolidateData,
    #[serde(default)]
    pub manual_consolidate: ManualConsolidateData,
    #[serde(default)]
    pub update: UpdateConfigData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedConfigFile {
    #[serde(default = "default_config_version")]
    pub version: u32,
    #[serde(default)]
    pub auto_consolidate: AutoConsolidateData,
    #[serde(default)]
    pub manual_consolidate: ManualConsolidateData,
    #[serde(default)]
    pub update: UpdateConfigData,
}

impl From<&ConfigData> for PersistedConfigFile {
    fn from(data: &ConfigData) -> Self {
        Self {
            version: CONFIG_VERSION,
            auto_consolidate: data.auto_consolidate.clone(),
            manual_consolidate: data.manual_consolidate.clone(),
            update: data.update.clone(),
        }
    }
}

impl From<PersistedConfigFile> for ConfigData {
    fn from(file: PersistedConfigFile) -> Self {
        Self {
            auto_consolidate: file.auto_consolidate,
            manual_consolidate: file.manual_consolidate,
            update: file.update,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvOverride {
    pub env_var: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigState {
    /// Values persisted in `~/.agy-memory/config.json` (or defaults if absent/corrupt).
    pub config: ConfigData,
    /// Effective values after applying environment variable overrides.
    pub effective: ConfigData,
    /// Map of config field dot-paths to the active overriding env var and raw value.
    pub env_overrides: BTreeMap<String, EnvOverride>,
    /// Effective cooldown window (env override or default; not exposed in `config.json`).
    #[serde(skip)]
    pub cooldown_minutes: u64,
    pub config_path: String,
    pub model_presets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoConsolidateConfig {
    pub enabled: bool,
    pub model: String,
    pub min_sessions: usize,
    pub max_hours: u64,
    pub cooldown_minutes: u64,
}

impl Default for AutoConsolidateConfig {
    fn default() -> Self {
        Self {
            enabled: DEFAULT_AUTO_CONSOLIDATE_ENABLED,
            model: DEFAULT_AUTO_MODEL.to_string(),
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
        if let Some(raw) = non_empty_env(ENV_AUTO_MODEL) {
            cfg.model = raw.trim().to_string();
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

/// Sanitize loaded config fields so malformed/empty values fall back to defaults safely.
fn sanitize_loaded_config(mut data: ConfigData) -> ConfigData {
    let auto_model = data.auto_consolidate.model.trim().to_string();
    if auto_model.is_empty() || auto_model.chars().any(char::is_control) {
        data.auto_consolidate.model = DEFAULT_AUTO_MODEL.to_string();
    } else {
        data.auto_consolidate.model = auto_model;
    }
    if data.auto_consolidate.min_sessions < 1 {
        data.auto_consolidate.min_sessions = DEFAULT_AUTO_CONSOLIDATE_MIN_SESSIONS;
    }
    let manual_model = data.manual_consolidate.model.trim().to_string();
    if manual_model.is_empty() || manual_model.chars().any(char::is_control) {
        data.manual_consolidate.model = DEFAULT_MANUAL_MODEL.to_string();
    } else {
        data.manual_consolidate.model = manual_model;
    }
    data.update.channel = normalize_update_channel(&data.update.channel)
        .unwrap_or(DEFAULT_UPDATE_CHANNEL)
        .to_string();
    if data.update.check_interval_hours < 1 {
        data.update.check_interval_hours = DEFAULT_UPDATE_CHECK_INTERVAL_HOURS;
    }
    data
}

/// Strictly validate user-supplied config before writing `config.json`.
pub fn validate_config_data(data: &ConfigData) -> Result<ConfigData> {
    let auto_model = data.auto_consolidate.model.trim();
    if auto_model.is_empty() || auto_model.len() > 200 || auto_model.chars().any(char::is_control) {
        bail!("auto_consolidate.model must be a non-empty single-line string (<= 200 chars)");
    }
    let manual_model = data.manual_consolidate.model.trim();
    if manual_model.is_empty() || manual_model.len() > 200 || manual_model.chars().any(char::is_control) {
        bail!("manual_consolidate.model must be a non-empty single-line string (<= 200 chars)");
    }
    if data.auto_consolidate.min_sessions < 1 {
        bail!("auto_consolidate.min_sessions must be >= 1");
    }
    let Some(channel) = normalize_update_channel(&data.update.channel) else {
        bail!("update.channel must be `stable` or `beta`");
    };
    if data.update.check_interval_hours < 1 {
        bail!("update.check_interval_hours must be >= 1");
    }
    Ok(ConfigData {
        auto_consolidate: AutoConsolidateData {
            enabled: data.auto_consolidate.enabled,
            model: auto_model.to_string(),
            min_sessions: data.auto_consolidate.min_sessions,
            max_hours: data.auto_consolidate.max_hours,
        },
        manual_consolidate: ManualConsolidateData {
            model: manual_model.to_string(),
        },
        update: UpdateConfigData {
            auto_enabled: data.update.auto_enabled,
            channel: channel.to_string(),
            check_interval_hours: data.update.check_interval_hours,
        },
    })
}

/// Load `~/.agy-memory/config.json` with graceful fallback to defaults if missing or corrupt.
pub fn load_file_config(config_path: &Path) -> ConfigData {
    let raw = match fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return ConfigData::default(),
        Err(err) => {
            eprintln!("agy-memory: failed to read {}: {err}; falling back to defaults", config_path.display());
            return ConfigData::default();
        }
    };
    match serde_json::from_str::<PersistedConfigFile>(&raw) {
        Ok(file) => sanitize_loaded_config(file.into()),
        Err(err) => {
            eprintln!("agy-memory: corrupt {}: {err}; falling back to defaults", config_path.display());
            ConfigData::default()
        }
    }
}

/// Resolve file config + env overrides using a custom env lookup (testable without mutating global env).
pub fn load_config_state_with_env<F>(config_path: &Path, mut env_get: F) -> ConfigState
where
    F: FnMut(&str) -> Option<String>,
{
    let file_cfg = load_file_config(config_path);
    let mut effective = file_cfg.clone();
    let mut env_overrides = BTreeMap::new();
    let mut cooldown_minutes = DEFAULT_AUTO_CONSOLIDATE_COOLDOWN_MINUTES;

    if let Some(raw) = env_get(ENV_AUTO_CONSOLIDATE) {
        effective.auto_consolidate.enabled = parse_auto_consolidate_enabled(&raw);
        env_overrides.insert(
            "auto_consolidate.enabled".to_string(),
            EnvOverride { env_var: ENV_AUTO_CONSOLIDATE.to_string(), value: raw },
        );
    }
    if let Some(raw) = env_get(ENV_AUTO_MODEL) {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
            effective.auto_consolidate.model = trimmed.clone();
            env_overrides.insert(
                "auto_consolidate.model".to_string(),
                EnvOverride { env_var: ENV_AUTO_MODEL.to_string(), value: trimmed },
            );
        }
    }
    if let Some(raw) = env_get(ENV_AUTO_CONSOLIDATE_MIN_SESSIONS)
        && let Ok(val) = raw.trim().parse::<usize>()
        && val >= 1
    {
        effective.auto_consolidate.min_sessions = val;
        env_overrides.insert(
            "auto_consolidate.min_sessions".to_string(),
            EnvOverride { env_var: ENV_AUTO_CONSOLIDATE_MIN_SESSIONS.to_string(), value: raw.trim().to_string() },
        );
    }
    if let Some(raw) = env_get(ENV_AUTO_CONSOLIDATE_MAX_HOURS)
        && let Ok(val) = raw.trim().parse::<u64>()
    {
        effective.auto_consolidate.max_hours = val;
        env_overrides.insert(
            "auto_consolidate.max_hours".to_string(),
            EnvOverride { env_var: ENV_AUTO_CONSOLIDATE_MAX_HOURS.to_string(), value: raw.trim().to_string() },
        );
    }
    if let Some(raw) = env_get(ENV_AUTO_CONSOLIDATE_COOLDOWN_MINUTES)
        && let Ok(val) = raw.trim().parse::<u64>()
    {
        cooldown_minutes = val;
    }
    if let Some(raw) = env_get(ENV_MANUAL_MODEL) {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
            effective.manual_consolidate.model = trimmed.clone();
            env_overrides.insert(
                "manual_consolidate.model".to_string(),
                EnvOverride { env_var: ENV_MANUAL_MODEL.to_string(), value: trimmed },
            );
        }
    }
    if let Some(raw) = env_get(ENV_AUTO_UPDATE) {
        effective.update.auto_enabled = parse_auto_consolidate_enabled(&raw);
        env_overrides.insert(
            "update.auto_enabled".to_string(),
            EnvOverride { env_var: ENV_AUTO_UPDATE.to_string(), value: raw },
        );
    }
    if let Some(raw) = env_get(ENV_UPDATE_CHANNEL)
        && let Some(chan) = normalize_update_channel(&raw)
    {
        effective.update.channel = chan.to_string();
        env_overrides.insert(
            "update.channel".to_string(),
            EnvOverride { env_var: ENV_UPDATE_CHANNEL.to_string(), value: chan.to_string() },
        );
    }

    ConfigState {
        config: file_cfg,
        effective,
        env_overrides,
        cooldown_minutes,
        config_path: config_path.display().to_string(),
        model_presets: MODEL_PRESETS.iter().map(|s| (*s).to_string()).collect(),
    }
}

/// Resolve file config + process environment overrides.
pub fn load_config_state(config_path: &Path) -> ConfigState {
    load_config_state_with_env(config_path, non_empty_env)
}

/// Ensure `<memory_root>/.gitignore` ignores `config.json` and `config.json.tmp`
/// so configuration edits never pollute memory handbook git commits.
pub fn ensure_config_gitignored(memory_root: &Path) -> Result<()> {
    let gitignore_path = memory_root.join(".gitignore");
    let mut existing = match fs::read_to_string(&gitignore_path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            "state.db*\n.staging/\nphase2_workspace_diff.md\n".to_string()
        }
        Err(err) => return Err(err).with_context(|| format!("read {}", gitignore_path.display())),
    };
    let mut changed = !gitignore_path.exists();
    for entry in [CONFIG_FILENAME, CONFIG_TMP_FILENAME, "update-state.json*", "update.lock", "*.lock"] {
        let already = existing.lines().any(|line| line.trim() == entry);
        if !already {
            if !existing.is_empty() && !existing.ends_with('\n') {
                existing.push('\n');
            }
            existing.push_str(entry);
            existing.push('\n');
            changed = true;
        }
    }
    if changed {
        fs::write(&gitignore_path, existing).with_context(|| format!("write {}", gitignore_path.display()))?;
    }
    Ok(())
}

/// Validate and atomically write `<memory_root>/config.json` (`config.json.tmp` -> `rename`).
pub fn save_config_data(memory_root: &Path, data: &ConfigData) -> Result<ConfigData> {
    let validated = validate_config_data(data)?;
    fs::create_dir_all(memory_root).with_context(|| format!("create {}", memory_root.display()))?;
    ensure_config_gitignored(memory_root)?;

    let target = memory_root.join(CONFIG_FILENAME);
    let tmp = memory_root.join(CONFIG_TMP_FILENAME);
    let persisted = PersistedConfigFile::from(&validated);
    let mut payload = serde_json::to_string_pretty(&persisted)?;
    payload.push('\n');

    {
        let mut file = File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        file.write_all(payload.as_bytes()).with_context(|| format!("write {}", tmp.display()))?;
        file.sync_all().with_context(|| format!("sync {}", tmp.display()))?;
    }
    fs::rename(&tmp, &target).with_context(|| format!("rename {} -> {}", tmp.display(), target.display()))?;
    Ok(validated)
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
    /// Effective model used for manual `/consolidate-memory` runs.
    pub manual_model: String,
    /// Auto-update preferences.
    pub auto_update: UpdateConfigData,
    /// GitHub repo slug (`owner/repo`) for self-updates.
    pub update_repo: String,
    /// Max rendered transcript chars per Phase 1 session.
    pub phase1_max_chars: usize,
    pub now: DateTime<Utc>,
}

impl Ctx {
    /// Build the context from the process environment and `~/.agy-memory/config.json`.
    pub fn from_env() -> Ctx {
        let home = env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/root"));
        let mut ctx = Ctx::for_home(&home);
        // Enable auto-update by default in real runtime; `for_home` defaults to off so unit tests stay offline.
        ctx.auto_update.auto_enabled = DEFAULT_AUTO_UPDATE_ENABLED;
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
        if let Some(repo) = non_empty_env(ENV_UPDATE_REPO) {
            ctx.update_repo = repo.trim().to_string();
        }
        if let Some(raw) = non_empty_env(ENV_PHASE1_MAX_CHARS)
            && let Ok(val) = raw.trim().parse::<usize>()
            && val >= 2_000
        {
            ctx.phase1_max_chars = val;
        }
        let cfg_state = load_config_state(&ctx.config_path());
        ctx.apply_config_state(&cfg_state);
        ctx
    }

    /// Context rooted at an explicit home directory (used by tests; reads `config.json` if present, no env vars).
    pub fn for_home(home: &Path) -> Ctx {
        let memory_root = home.join(".agy-memory");
        let cfg_path = memory_root.join(CONFIG_FILENAME);
        let cfg_exists = cfg_path.is_file();
        let cfg_state = load_config_state_with_env(&cfg_path, |_| None);
        let mut ctx = Ctx {
            home: home.to_path_buf(),
            memory_root,
            brain_dirs: vec![
                home.join(".gemini").join("antigravity").join("brain"),
                home.join(".gemini").join("antigravity-cli").join("brain"),
            ],
            engram_data_dir: home.join(".engram"),
            engram_bin_override: None,
            auto_consolidate: AutoConsolidateConfig::default(),
            manual_model: DEFAULT_MANUAL_MODEL.to_string(),
            auto_update: UpdateConfigData {
                auto_enabled: false,
                ..UpdateConfigData::default()
            },
            update_repo: DEFAULT_UPDATE_REPO.to_string(),
            phase1_max_chars: DEFAULT_PHASE1_MAX_CHARS,
            now: Utc::now(),
        };
        ctx.apply_config_state(&cfg_state);
        if !cfg_exists {
            ctx.auto_update.auto_enabled = false;
        }
        ctx
    }

    fn apply_config_state(&mut self, state: &ConfigState) {
        self.auto_consolidate = AutoConsolidateConfig {
            enabled: state.effective.auto_consolidate.enabled,
            model: state.effective.auto_consolidate.model.clone(),
            min_sessions: state.effective.auto_consolidate.min_sessions,
            max_hours: state.effective.auto_consolidate.max_hours,
            cooldown_minutes: state.cooldown_minutes,
        };
        self.manual_model = state.effective.manual_consolidate.model.clone();
        self.auto_update = state.effective.update.clone();
    }

    pub fn config_path(&self) -> PathBuf {
        self.memory_root.join(CONFIG_FILENAME)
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
    use std::collections::HashMap;
    use tempfile::TempDir;

    #[test]
    fn for_home_layout() {
        let ctx = Ctx::for_home(Path::new("/tmp/h"));
        assert_eq!(ctx.memory_root, PathBuf::from("/tmp/h/.agy-memory"));
        assert_eq!(ctx.config_path(), PathBuf::from("/tmp/h/.agy-memory/config.json"));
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
        assert_eq!(cfg.model, DEFAULT_AUTO_MODEL);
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

    #[test]
    fn config_persistence_overrides_and_corrupt_fallback() {
        let tmp = TempDir::new().unwrap();
        let mem_root = tmp.path().join(".agy-memory");
        let cfg_path = mem_root.join(CONFIG_FILENAME);

        // Missing file -> defaults.
        let s0 = load_config_state_with_env(&cfg_path, |_| None);
        assert_eq!(s0.effective, ConfigData::default());
        assert!(s0.env_overrides.is_empty());

        // Atomic save + gitignore update.
        let custom = ConfigData {
            auto_consolidate: AutoConsolidateData {
                enabled: false,
                model: "Gemini Hydrogen (Low)".into(),
                min_sessions: 9,
                max_hours: 48,
            },
            manual_consolidate: ManualConsolidateData {
                model: "Gemini Neon (High)".into(),
            },
            update: UpdateConfigData {
                auto_enabled: false,
                channel: "beta".into(),
                check_interval_hours: 12,
            },
        };
        save_config_data(&mem_root, &custom).unwrap();
        assert!(cfg_path.is_file());
        assert!(!mem_root.join(CONFIG_TMP_FILENAME).exists());
        let raw = fs::read_to_string(&cfg_path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["version"], 1);
        let ignore = fs::read_to_string(mem_root.join(".gitignore")).unwrap();
        assert!(ignore.lines().any(|l| l.trim() == "config.json"));
        assert!(ignore.lines().any(|l| l.trim() == "config.json.tmp"));

        // File values loaded when no env vars set.
        let s1 = load_config_state_with_env(&cfg_path, |_| None);
        assert_eq!(s1.config, custom);
        assert_eq!(s1.effective, custom);
        assert!(s1.env_overrides.is_empty());

        // Env vars override file config and surface in env_overrides.
        let envs: HashMap<&str, &str> = HashMap::from([
            (ENV_AUTO_CONSOLIDATE, "1"),
            (ENV_AUTO_MODEL, "Gemini Carbon (Medium)"),
            (ENV_AUTO_CONSOLIDATE_MIN_SESSIONS, "3"),
            (ENV_AUTO_CONSOLIDATE_MAX_HOURS, "12"),
            (ENV_MANUAL_MODEL, "inherit"),
            (ENV_AUTO_CONSOLIDATE_COOLDOWN_MINUTES, "15"),
        ]);
        let s2 = load_config_state_with_env(&cfg_path, |k| envs.get(k).map(|v| (*v).to_string()));
        assert_eq!(s2.config, custom, "file config preserved separately from effective");
        assert!(s2.effective.auto_consolidate.enabled);
        assert_eq!(s2.effective.auto_consolidate.model, "Gemini Carbon (Medium)");
        assert_eq!(s2.effective.auto_consolidate.min_sessions, 3);
        assert_eq!(s2.effective.auto_consolidate.max_hours, 12);
        assert_eq!(s2.effective.manual_consolidate.model, "inherit");
        assert_eq!(s2.cooldown_minutes, 15);
        assert_eq!(s2.env_overrides.len(), 5);
        assert_eq!(s2.env_overrides["auto_consolidate.model"].env_var, ENV_AUTO_MODEL);
        assert_eq!(s2.env_overrides["manual_consolidate.model"].env_var, ENV_MANUAL_MODEL);

        // Corrupt JSON gracefully falls back to defaults.
        fs::write(&cfg_path, "{not valid json!!!").unwrap();
        let s3 = load_config_state_with_env(&cfg_path, |_| None);
        assert_eq!(s3.effective, ConfigData::default());

        // Invalid save inputs rejected.
        let mut bad = custom.clone();
        bad.auto_consolidate.min_sessions = 0;
        assert!(save_config_data(&mem_root, &bad).is_err());
        let mut bad_model = custom;
        bad_model.manual_consolidate.model = "   ".into();
        assert!(save_config_data(&mem_root, &bad_model).is_err());
    }
}
