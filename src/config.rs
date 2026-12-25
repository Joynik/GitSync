use crate::error::{Result, SyncError};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{debug, info};

/// Return the default configuration file under the user's home directory.
pub fn default_config_path() -> Result<PathBuf> {
    let dirs = BaseDirs::new()
        .ok_or_else(|| SyncError::Other("Could not determine home directory".to_string()))?;
    Ok(dirs
        .home_dir()
        .join(".config")
        .join("gitsync")
        .join("config.toml"))
}

/// Complete configuration for gitsync
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Config {
    #[serde(default)]
    pub defaults: DefaultConfig,

    #[serde(default)]
    pub repositories: Vec<RepositoryConfig>,
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        self.defaults.policy(&RepositoryConfig::default())?;
        for repo in &self.repositories {
            self.defaults.policy(repo)?;
            if repo.path.as_os_str().is_empty() {
                return Err(SyncError::Other("Empty repository path".into()));
            }
        }
        Ok(())
    }
}

/// Default configuration values
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DefaultConfig {
    #[serde(flatten)]
    pub safety: Safety,
    #[serde(default = "parallel_default")]
    pub max_parallel_syncs: usize,
    #[serde(default = "default_sync_interval")]
    pub sync_interval: u64, // seconds

    #[serde(default = "default_sync_new_files")]
    pub sync_new_files: bool,

    #[serde(default)]
    pub skip_hooks: bool,

    #[serde(default = "default_commit_message")]
    pub commit_message: String,

    #[serde(default = "default_remote")]
    pub remote: String,

    /// When true, create a fallback branch on merge conflicts instead of failing
    #[serde(default)]
    pub conflict_branch: bool,

    #[serde(default = "default_watch_debounce")]
    pub debounce: f64,

    #[serde(default = "default_watch_min_interval")]
    pub min_interval: f64,

    #[serde(default = "default_initial_sync")]
    pub initial_sync: bool,
}

impl Default for DefaultConfig {
    fn default() -> Self {
        Self {
            safety: Safety::default(),
            max_parallel_syncs: parallel_default(),
            sync_interval: default_sync_interval(),
            sync_new_files: default_sync_new_files(),
            skip_hooks: false,
            commit_message: default_commit_message(),
            remote: default_remote(),
            conflict_branch: false,
            debounce: default_watch_debounce(),
            min_interval: default_watch_min_interval(),
            initial_sync: default_initial_sync(),
        }
    }
}

fn parallel_default() -> usize {
    4
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct Safety {
    pub max_deleted_files: usize,
    pub max_deleted_percent: u8,
    pub max_file_size_mb: u64,
    pub exclude_patterns: Vec<String>,
    pub offline_commits: bool,
    #[serde(skip)]
    pub allow_deletions: bool,
}

impl Default for Safety {
    fn default() -> Self {
        Self {
            max_deleted_files: 100,
            max_deleted_percent: 30,
            max_file_size_mb: 100,
            exclude_patterns: Vec::new(),
            offline_commits: false,
            allow_deletions: false,
        }
    }
}

impl DefaultConfig {
    pub fn policy(&self, repo: &RepositoryConfig) -> Result<Safety> {
        let mut policy = self.safety.clone();
        if let Some(x) = repo.max_deleted_files {
            policy.max_deleted_files = x;
        }
        if let Some(x) = repo.max_deleted_percent {
            policy.max_deleted_percent = x;
        }
        if let Some(x) = repo.max_file_size_mb {
            policy.max_file_size_mb = x;
        }
        if let Some(x) = &repo.exclude_patterns {
            policy.exclude_patterns.clone_from(x);
        }
        if let Some(x) = repo.offline_commits {
            policy.offline_commits = x;
        }
        if policy.max_deleted_percent > 100 || !(1..=1024).contains(&self.max_parallel_syncs) {
            return Err(SyncError::Other(
                "Use max_deleted_percent 0..100 and max_parallel_syncs 1..1024".into(),
            ));
        }
        Ok(policy)
    }
}

/// Repository-specific configuration
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RepositoryConfig {
    pub max_deleted_files: Option<usize>,
    pub max_deleted_percent: Option<u8>,
    pub max_file_size_mb: Option<u64>,
    pub exclude_patterns: Option<Vec<String>>,
    pub offline_commits: Option<bool>,
    #[serde(default)]
    pub name: Option<String>,

    pub path: PathBuf,

    /// Repository URL used to clone the checkout when `path` does not exist.
    #[serde(default)]
    pub uri: Option<String>,

    /// Allow creating a missing GitHub repository as private.
    #[serde(default)]
    pub create: bool,

    #[serde(default)]
    pub sync_new_files: Option<bool>,

    #[serde(default)]
    pub skip_hooks: Option<bool>,

    #[serde(default)]
    pub commit_message: Option<String>,

    #[serde(default)]
    pub remote: Option<String>,

    #[serde(default)]
    pub branch: Option<String>,

    #[serde(default)]
    pub watch: bool,

    #[serde(default)]
    pub interval: Option<u64>, // seconds

    #[serde(default)]
    pub debounce: Option<f64>,

    #[serde(default)]
    pub min_interval: Option<f64>,

    #[serde(default)]
    pub initial_sync: Option<bool>,

    #[serde(default)]
    pub watch_paths: Vec<PathBuf>,

    /// When true, create a fallback branch on merge conflicts instead of failing
    #[serde(default)]
    pub conflict_branch: Option<bool>,
}

// Default value functions for serde
fn default_sync_interval() -> u64 {
    60
}

fn default_sync_new_files() -> bool {
    true
}

fn default_commit_message() -> String {
    "changes from {hostname} on {timestamp}".to_string()
}

fn default_remote() -> String {
    "origin".to_string()
}

fn default_watch_debounce() -> f64 {
    0.5
}

fn default_watch_min_interval() -> f64 {
    1.0
}

fn default_initial_sync() -> bool {
    true
}

struct Snapshot {
    config: Arc<Config>,
    paths: HashMap<PathBuf, usize>,
}

impl Snapshot {
    fn new(config: Config) -> Self {
        let mut paths = HashMap::new();
        for (i, repo) in config.repositories.iter().enumerate() {
            paths.entry(repo.path.clone()).or_insert(i);
            if let Ok(real) = repo.path.canonicalize() {
                paths.entry(real).or_insert(i);
            }
        }
        Self {
            config: Arc::new(config),
            paths,
        }
    }

    fn repository(&self, path: &Path) -> RepositoryConfig {
        let direct = self.paths.get(path);
        let canonical = path.canonicalize().ok().and_then(|p| self.paths.get(&p));
        // Preserve the first configured match even when a later entry is an exact match.
        direct
            .into_iter()
            .chain(canonical)
            .min()
            .map(|i| self.config.repositories[*i].clone())
            .unwrap_or_else(|| RepositoryConfig {
                path: path.to_path_buf(),
                ..Default::default()
            })
    }
}

/// Configuration loader that merges multiple sources with correct precedence
pub struct ConfigLoader {
    config_path: Option<PathBuf>,
    cached_config: std::cell::OnceCell<Snapshot>,
}

impl ConfigLoader {
    /// Create a new config loader
    pub fn new() -> Self {
        Self {
            config_path: None,
            cached_config: std::cell::OnceCell::new(),
        }
    }

    /// Use a validated configuration snapshot, with environment overrides.
    pub fn from_config(mut config: Config) -> Self {
        Self::expand_repository_paths(&mut config);
        let loader = Self::new();
        loader.apply_env_vars(&mut config);
        loader.cached_config.get_or_init(|| Snapshot::new(config));
        loader
    }

    /// Set explicit config file path
    pub fn with_config_path(mut self, path: impl AsRef<Path>) -> Self {
        self.config_path = Some(path.as_ref().to_path_buf());
        self
    }

    /// Return the configured path or the default configuration path.
    pub fn config_path(&self) -> Result<PathBuf> {
        match &self.config_path {
            Some(path) => Ok(path.clone()),
            None => default_config_path(),
        }
    }
}

impl Default for ConfigLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigLoader {
    /// Load configuration from all sources and merge with correct precedence
    pub fn load(&self) -> Result<Config> {
        Ok((*self.shared_config()?).clone())
    }

    pub fn shared_config(&self) -> Result<Arc<Config>> {
        Ok(Arc::clone(&self.snapshot()?.config))
    }

    fn snapshot(&self) -> Result<&Snapshot> {
        if let Some(snapshot) = self.cached_config.get() {
            return Ok(snapshot);
        }
        // Start with defaults
        let mut config = Config::default();

        // Layer 1: Load from TOML config file (lowest priority)
        if let Some(toml_config) = self.load_toml_config()? {
            debug!("Loaded TOML configuration");
            config = toml_config;
        }

        // Layer 2: Apply environment variables (medium priority)
        self.apply_env_vars(&mut config);

        // Note: Command-line args are applied in main.rs (highest priority)

        Ok(self.cached_config.get_or_init(|| Snapshot::new(config)))
    }

    pub fn load_for_repo(&self, repo_path: &Path) -> Result<RepositoryConfig> {
        Ok(self.snapshot()?.repository(repo_path))
    }

    /// Convert to SyncConfig for the synchronizer
    pub fn to_sync_config(
        &self,
        repo_path: &Path,
        cli_new_files: Option<bool>,
        cli_remote: Option<String>,
    ) -> Result<crate::sync::SyncConfig> {
        let repo_config = self.load_for_repo(repo_path)?;
        self.sync_settings(&repo_config, cli_new_files, cli_remote)
    }

    pub fn sync_settings(
        &self,
        repo_config: &RepositoryConfig,
        cli_new_files: Option<bool>,
        cli_remote: Option<String>,
    ) -> Result<crate::sync::SyncConfig> {
        let config = &self.snapshot()?.config;

        // Merge with precedence: CLI > env > repo config > defaults
        Ok(crate::sync::SyncConfig {
            sync_new_files: cli_new_files
                .or(repo_config.sync_new_files)
                .unwrap_or(config.defaults.sync_new_files),

            skip_hooks: repo_config.skip_hooks.unwrap_or(config.defaults.skip_hooks),

            commit_message: repo_config
                .commit_message
                .as_ref()
                .unwrap_or(&config.defaults.commit_message)
                .clone()
                .into(),

            remote_name: cli_remote.unwrap_or_else(|| {
                repo_config
                    .remote
                    .as_ref()
                    .unwrap_or(&config.defaults.remote)
                    .clone()
            }),

            branch_name: repo_config.branch.clone().unwrap_or_default(), // Will be auto-detected

            conflict_branch: repo_config
                .conflict_branch
                .unwrap_or(config.defaults.conflict_branch),

            target_branch: repo_config.branch.clone(), // The branch we want to track
        })
    }

    /// Load TOML configuration file
    fn load_toml_config(&self) -> Result<Option<Config>> {
        let config_path = self.config_path()?;

        if !config_path.exists() {
            debug!("Config file not found at {:?}", config_path);
            return Ok(None);
        }

        info!("Loading config from {:?}", config_path);
        let contents = fs::read_to_string(&config_path)?;
        let mut config: Config = toml::from_str(&contents)
            .map_err(|e| SyncError::Other(format!("Failed to parse config: {}", e)))?;

        Self::expand_repository_paths(&mut config);
        config.validate()?;
        Ok(Some(config))
    }

    fn expand_repository_paths(config: &mut Config) {
        for repo in &mut config.repositories {
            let expanded = shellexpand::tilde(&repo.path.to_string_lossy()).to_string();
            repo.path = PathBuf::from(expanded);
        }
    }

    /// Apply environment variables to config
    fn apply_env_vars(&self, config: &mut Config) {
        // GIT_SYNC_INTERVAL
        if let Ok(interval) = env::var("GIT_SYNC_INTERVAL") {
            if let Ok(secs) = interval.parse::<u64>() {
                debug!("Setting sync interval from env: {}s", secs);
                config.defaults.sync_interval = secs;
            }
        }

        // GIT_SYNC_NEW_FILES
        if let Ok(new_files) = env::var("GIT_SYNC_NEW_FILES") {
            if let Ok(enabled) = new_files.parse::<bool>() {
                debug!("Setting sync_new_files from env: {}", enabled);
                config.defaults.sync_new_files = enabled;
                for repo in &mut config.repositories {
                    repo.sync_new_files = None;
                }
            }
        }

        // GIT_SYNC_REMOTE
        if let Ok(remote) = env::var("GIT_SYNC_REMOTE") {
            debug!("Setting remote from env: {}", remote);
            config.defaults.remote = remote;
            for repo in &mut config.repositories {
                repo.remote = None;
            }
        }

        // GIT_SYNC_COMMIT_MESSAGE
        if let Ok(msg) = env::var("GIT_SYNC_COMMIT_MESSAGE") {
            debug!("Setting commit message from env");
            config.defaults.commit_message = msg;
        }

        // GIT_SYNC_DIRECTORY - add as a repository if not already configured
        if let Ok(dir) = env::var("GIT_SYNC_DIRECTORY") {
            let expanded = shellexpand::tilde(&dir).to_string();
            let path = PathBuf::from(expanded);
            if !config.repositories.iter().any(|r| r.path == path) {
                debug!("Adding repository from GIT_SYNC_DIRECTORY env: {:?}", path);
                config.repositories.push(RepositoryConfig {
                    path,
                    watch: true, // Assume watch mode when using env var
                    ..RepositoryConfig::default()
                });
            }
        }
    }
}

/// Create an example config file
pub fn create_example_config() -> String {
    r#"# gitsync configuration file

[defaults]
# Default sync interval in seconds (for watch mode)
sync_interval = 60
max_parallel_syncs = 4
max_deleted_files = 100
max_deleted_percent = 30
max_file_size_mb = 100
exclude_patterns = []
offline_commits = false

# Whether to sync untracked files by default
sync_new_files = true

# Skip git hooks when committing
skip_hooks = false

# Commit message template
# Available placeholders: {hostname}, {timestamp}
# {timestamp} format: YYYY-MM-DD HH:MM:SS AM/PM TZ (e.g., 2024-03-15 02:30:45 PM -08:00)
commit_message = "changes from {hostname} on {timestamp}"

# Default remote name
remote = "origin"

# Create fallback branch on merge conflicts instead of failing
# When enabled, conflicts cause git-sync to switch to a branch like
# git-sync/{hostname}-{timestamp} and continue syncing there.
# It will automatically return to the target branch when possible.
conflict_branch = false

# File-watch behavior used when a repository does not override it
debounce = 0.5
min_interval = 1.0
initial_sync = true

# For GitHub, HTTPS is recommended. Run gh auth login and gh auth setup-git
# as the user who runs GitSync. Uncomment and edit the example below.
# [[repositories]]
# name = "notes"
# path = "~/notes"
# uri = "https://github.com/your-account/notes.git"
# create = false
# sync_new_files = true
# remote = "origin"
# branch = "main"
# watch = true
# interval = 30  # Override sync interval for this repo
# debounce = 1.0
# min_interval = 5.0
# initial_sync = false
# watch_paths = ["documents", "index.md"]
# conflict_branch = true  # Enable fallback branch for this repo

# [[repositories]]
# path = "~/dotfiles"
# sync_new_files = false
# watch = true
"#
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::{Config, DefaultConfig};
    use std::path::PathBuf;

    #[test]
    fn parses_per_repository_watch_and_clone_settings() {
        let config: Config = toml::from_str(
            r#"
                [[repositories]]
                name = "history"
                path = "/tmp/history"
                uri = "git@example.com:history.git"
                watch = true
                interval = 300
                debounce = 2.5
                min_interval = 30.0
                initial_sync = false
                watch_paths = ["sessions", "history.jsonl"]
            "#,
        )
        .expect("valid configuration");

        let repo = &config.repositories[0];
        assert_eq!(repo.name.as_deref(), Some("history"));
        assert_eq!(repo.uri.as_deref(), Some("git@example.com:history.git"));
        assert_eq!(repo.debounce, Some(2.5));
        assert_eq!(repo.min_interval, Some(30.0));
        assert_eq!(repo.initial_sync, Some(false));
        assert_eq!(
            repo.watch_paths,
            vec![PathBuf::from("sessions"), PathBuf::from("history.jsonl")]
        );
    }

    #[test]
    fn watch_defaults_preserve_existing_cli_behavior() {
        let defaults = DefaultConfig::default();
        assert_eq!(defaults.debounce, 0.5);
        assert_eq!(defaults.min_interval, 1.0);
        assert!(defaults.initial_sync);
    }
}
