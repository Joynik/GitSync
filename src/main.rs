mod diagnostics;
mod service;
#[cfg(target_os = "macos")]
mod service_macos;
mod service_status;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use gitsync::{
    Config, ConfigLoader, DefaultConfig, RepositoryConfig, RepositorySynchronizer, SyncError,
    WatchConfig,
};
use std::env;
use std::path::{Path, PathBuf};
use std::process;
use tracing::{error, info};

const CLI_VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (git commit ",
    env!("GIT_COMMIT_HASH"),
    ")"
);

#[derive(Parser)]
#[command(name = "gitsync")]
#[command(version = CLI_VERSION, about = "Automatically sync git repositories", long_about = None)]
struct Cli {
    /// Repository path to sync (defaults to current directory)
    #[arg(value_name = "PATH")]
    path: Option<String>,

    /// Enable verbose output
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Suppress non-error output
    #[arg(short, long, global = true)]
    quiet: bool,

    /// Sync new/untracked files (compatible with original git-sync -n flag)
    #[arg(
        short = 'n',
        long,
        global = true,
        num_args = 0..=1,
        default_missing_value = "true"
    )]
    new_files: Option<bool>,

    /// Dry run mode - detect changes but don't sync (for default watch mode)
    #[arg(long, global = true)]
    dry_run: bool,

    /// Remote name to sync with
    #[arg(short = 'r', long, global = true)]
    remote: Option<String>,

    /// Repository path (overrides positional PATH)
    #[arg(short = 'd', long, global = true)]
    directory: Option<String>,

    /// Use alternate config file
    #[arg(long, global = true)]
    config: Option<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Perform one-time synchronization
    Sync {
        /// Only check if sync is possible
        #[arg(long)]
        check_only: bool,
        /// Inspect changes without modifying the checkout
        #[arg(long, conflicts_with_all=["check_only","allow_deletions"])]
        preview: bool,
        /// Approve mass deletions for a single checkout this time
        #[arg(long, conflicts_with = "check_only")]
        allow_deletions: bool,
    },

    /// Verify repository is ready to sync
    Check,

    /// Start watching mode with automatic sync (default)
    Watch {
        /// Debounce period in seconds (can use decimals like 0.5)
        #[arg(long)]
        debounce: Option<f64>,

        /// Minimum interval between syncs in seconds
        #[arg(long)]
        min_interval: Option<f64>,

        /// Periodic sync interval in seconds (optional)
        #[arg(long)]
        interval: Option<u64>,

        /// Don't sync on startup
        #[arg(long)]
        no_initial_sync: bool,

        /// Repository-relative path to watch (repeatable; defaults to the whole repository)
        #[arg(long = "watch-path", value_name = "PATH")]
        watch_paths: Vec<PathBuf>,

        /// Show system tray indicator (requires tray feature)
        #[cfg(feature = "tray")]
        #[arg(long)]
        tray: bool,

        /// Custom tray icon: a freedesktop icon name (e.g. "git") or path to an image file
        #[cfg(feature = "tray")]
        #[arg(long)]
        tray_icon: Option<String>,
    },

    /// Check Git, permissions, filters, watching and remote access
    Doctor,
    /// Show recent synchronization attempts
    History {
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },

    /// Initialize config file with example
    Init {
        /// Force overwrite existing config
        #[arg(long)]
        force: bool,
    },

    /// Show the running watch service status
    Status {
        /// Output the service version and PID as JSON
        #[arg(long)]
        json: bool,
    },

    /// Show version information
    Version,
}

#[tokio::main]
async fn main() -> process::ExitCode {
    let cli = Cli::parse();

    let status_command = matches!(cli.command, Some(Commands::Status { .. }));

    // Initialize logging (default to INFO unless overridden)
    let filter_level = if cli.verbose {
        tracing::Level::DEBUG
    } else if cli.quiet {
        tracing::Level::ERROR
    } else {
        tracing::Level::INFO
    };

    // Use RUST_LOG env var if set, otherwise use our calculated level
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(filter_level.to_string()));

    let logger = tracing_subscriber::fmt().with_env_filter(env_filter);
    if matches!(
        cli.command,
        Some(Commands::History { json: true, .. } | Commands::Status { json: true })
    ) {
        logger.with_writer(std::io::stderr).init();
    } else {
        logger.init();
    }

    let result = run(cli).await;
    if gitsync::command::cancelled() {
        return process::ExitCode::from(gitsync::command::exit_code());
    }
    if let Err(e) = result {
        if status_command {
            eprintln!("GitSync status: {e:#}");
        } else {
            error!("Error: {}", e);
        }

        // Exit with appropriate code
        let exit_code = if let Some(sync_error) = e.downcast_ref::<SyncError>() {
            sync_error.exit_code()
        } else {
            1
        };

        return process::ExitCode::from(exit_code as u8);
    }
    process::ExitCode::SUCCESS
}

async fn run(cli: Cli) -> Result<()> {
    if cli.dry_run && !matches!(cli.command, None | Some(Commands::Watch { .. })) {
        anyhow::bail!(
            "--dry-run is only supported in watch mode. Use sync --check-only to check readiness"
        );
    }
    // Handle init command first (doesn't need repo)
    if let Some(Commands::Init { force }) = &cli.command {
        let config_path = match &cli.config {
            Some(path) => PathBuf::from(path),
            None => gitsync::config::default_config_path()?,
        };
        if !write_config(&config_path, *force)? {
            anyhow::bail!(
                "Config file already exists at {:?}. Use --force to overwrite.",
                config_path
            );
        }
        return Ok(());
    }
    if let Some(Commands::Version) = &cli.command {
        return print_version();
    }

    // Get repository path (priority: -d flag > positional arg > env var > config)
    let repo_path = resolve_repo_path(&cli);

    // Create config loader
    let mut loader = ConfigLoader::new();
    if let Some(config_path) = &cli.config {
        loader = loader.with_config_path(config_path);
    }

    if let Some(Commands::Status { json }) = cli.command {
        return service_status::print(&loader.config_path()?, json);
    }

    if let Some(Commands::History { json, limit }) = cli.command {
        return diagnostics::history(repo_path, &loader, json, limit);
    }
    if repo_path.is_none()
        && matches!(
            cli.command,
            Some(Commands::Sync {
                allow_deletions: true,
                ..
            })
        )
    {
        anyhow::bail!("Select one repository path to confirm deletions");
    }
    if !cli.dry_run && matches!(cli.command, None | Some(Commands::Watch { .. })) {
        let config_path = loader.config_path()?;
        if let Some(repo) = &repo_path {
            diagnostics::check_location(repo, &config_path)?;
        }
        write_config(&config_path, false)
            .with_context(|| format!("Could not initialize config at {}", config_path.display()))?;
    }

    if repo_path.is_none() && matches!(cli.command, None | Some(Commands::Watch { .. })) {
        return service::run(&cli, loader.config_path()?).await;
    }

    let operation = async {
        if let Some(path) = repo_path {
            run_for_single_repo(&cli, &loader, path).await
        } else {
            run_for_configured_repositories(&cli, &loader).await
        }
    };
    let interrupt = shutdown_signal()?;
    tokio::select! {
        result=operation=>result,
        result=interrupt=>{result?;Ok(())}
    }
}

// Cancel active commands even while the caller waits for workers to finish a reload.
fn shutdown_signal() -> Result<tokio::task::JoinHandle<()>> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        Ok(tokio::spawn(async move {
            tokio::select! {
                _ = term.recv() => gitsync::command::terminate_commands(),
                _ = interrupt.recv() => gitsync::command::cancel_commands(),
            }
        }))
    }
    #[cfg(not(unix))]
    Ok(tokio::spawn(async {
        if tokio::signal::ctrl_c().await.is_ok() {
            gitsync::command::cancel_commands();
        }
    }))
}

fn resolve_repo_path(cli: &Cli) -> Option<PathBuf> {
    if let Some(dir) = &cli.directory {
        Some(PathBuf::from(shellexpand::tilde(dir).to_string()))
    } else if let Some(path) = &cli.path {
        Some(PathBuf::from(shellexpand::tilde(path).to_string()))
    } else if let Ok(dir) = env::var("GIT_SYNC_DIRECTORY") {
        Some(PathBuf::from(shellexpand::tilde(&dir).to_string()))
    } else {
        None
    }
}

fn configured_repositories_for_command(
    config: &Config,
    command: &Option<Commands>,
) -> Vec<PathBuf> {
    match command {
        None | Some(Commands::Watch { .. }) => {
            let watched: Vec<PathBuf> = config
                .repositories
                .iter()
                .filter(|repo| repo.watch)
                .map(|repo| repo.path.clone())
                .collect();
            if watched.is_empty() {
                config
                    .repositories
                    .iter()
                    .map(|repo| repo.path.clone())
                    .collect()
            } else {
                watched
            }
        }
        Some(
            Commands::Doctor | Commands::History { .. } | Commands::Check | Commands::Sync { .. },
        ) => config
            .repositories
            .iter()
            .map(|repo| repo.path.clone())
            .collect(),
        Some(Commands::Init { .. } | Commands::Version | Commands::Status { .. }) => vec![],
    }
}

fn resolve_watch_interval_ms(
    cli_interval: Option<u64>,
    repo_interval: Option<u64>,
    default_interval: u64,
) -> Option<u64> {
    cli_interval
        .or(repo_interval)
        .or(Some(default_interval))
        .filter(|secs| *secs != 0)
        .map(|secs| secs.saturating_mul(1000))
}

fn resolve_repo_watch_config(
    mut watch_config: WatchConfig,
    defaults: &DefaultConfig,
    repo: &RepositoryConfig,
    cli_debounce: Option<f64>,
    cli_min_interval: Option<f64>,
    cli_no_initial_sync: bool,
    cli_watch_paths: &[PathBuf],
) -> WatchConfig {
    watch_config.debounce_ms =
        (cli_debounce.or(repo.debounce).unwrap_or(defaults.debounce) * 1000.0) as u64;
    watch_config.min_interval_ms = (cli_min_interval
        .or(repo.min_interval)
        .unwrap_or(defaults.min_interval)
        * 1000.0) as u64;
    watch_config.sync_on_start = if cli_no_initial_sync {
        false
    } else {
        repo.initial_sync.unwrap_or(defaults.initial_sync)
    };
    watch_config.watch_paths = if cli_watch_paths.is_empty() {
        repo.watch_paths.clone()
    } else {
        cli_watch_paths.to_vec()
    };
    watch_config
}

#[cfg(feature = "tray")]
fn tray_options(cli: &Cli) -> (bool, Option<String>) {
    let (enabled, icon) = match &cli.command {
        Some(Commands::Watch {
            tray, tray_icon, ..
        }) => (*tray, tray_icon.clone()),
        _ => (false, None),
    };
    (
        enabled || std::env::var_os("GIT_SYNC_TRAY").is_some(),
        icon.or_else(|| std::env::var("GIT_SYNC_TRAY_ICON").ok()),
    )
}

fn watch_settings(cli: &Cli, defaults: &DefaultConfig, repo: &RepositoryConfig) -> WatchConfig {
    let (interval, debounce, min_interval, no_initial_sync, watch_paths) = match &cli.command {
        Some(Commands::Watch {
            interval,
            debounce,
            min_interval,
            no_initial_sync,
            watch_paths,
            ..
        }) => (
            *interval,
            *debounce,
            *min_interval,
            *no_initial_sync,
            watch_paths.as_slice(),
        ),
        _ => (None, None, None, false, &[][..]),
    };
    let mut config = resolve_repo_watch_config(
        WatchConfig {
            dry_run: cli.dry_run,
            ..WatchConfig::default()
        },
        defaults,
        repo,
        debounce,
        min_interval,
        no_initial_sync,
        watch_paths,
    );
    config.periodic_sync_interval_ms =
        resolve_watch_interval_ms(interval, repo.interval, defaults.sync_interval);
    config
}

async fn run_for_single_repo(cli: &Cli, loader: &ConfigLoader, repo_path: PathBuf) -> Result<()> {
    // Ensure the repository exists (clone if needed)
    let repo_config = loader.load_for_repo(&repo_path)?;
    let mut policy = loader.shared_config()?.defaults.policy(&repo_config)?;
    if matches!(cli.command, Some(Commands::Doctor)) {
        return diagnostics::doctor(&repo_path, loader, cli, &repo_config, policy);
    }
    let inspect = cli.dry_run
        || matches!(
            cli.command,
            Some(
                Commands::Check
                    | Commands::Sync {
                        check_only: true,
                        ..
                    }
                    | Commands::Sync { preview: true, .. }
            )
        );
    if inspect && !repo_path.join(".git").exists() {
        anyhow::bail!("Preview or check requires an existing local Git repository");
    }
    if !inspect {
        diagnostics::check_location(&repo_path, &loader.config_path()?)?;
    }
    ensure_repository_exists(&repo_path, repo_config.uri.as_deref())?;

    // Log which repository we're working with
    info!("Working with repository: {}", repo_path.display());

    // Load configuration with proper precedence:
    // CLI args > env vars > config file > defaults
    let sync_config = loader.sync_settings(
        &repo_config,
        cli.new_files,      // CLI override for new_files
        cli.remote.clone(), // CLI override for remote
    )?;

    if let Some(uri) = repo_config.uri.as_deref() {
        gitsync::provision::verify_remote(&repo_path, &sync_config.remote_name, uri)?;
    }

    match &cli.command {
        Some(Commands::Check | Commands::Sync { .. }) => {
            policy.allow_deletions = matches!(
                cli.command,
                Some(Commands::Sync {
                    allow_deletions: true,
                    ..
                })
            );
            let mut sync =
                RepositorySynchronizer::new_with_detected_branch(&repo_path, sync_config)?
                    .with_policy(policy);
            match cli.command {
                Some(Commands::Sync { preview: true, .. }) => println!("{}", sync.preview()?),
                Some(Commands::Sync {
                    check_only: false, ..
                }) => {
                    sync.sync_recorded(None)?;
                    println!("Sync completed successfully");
                }
                _ => {
                    sync.sync(true)?;
                    println!("Check passed - repository is ready to sync");
                }
            }
            Ok(())
        }
        Some(Commands::Doctor | Commands::History { .. }) => unreachable!(),
        None | Some(Commands::Watch { .. }) => {
            let config = loader.shared_config()?;
            let watch_config = watch_settings(cli, &config.defaults, &repo_config);
            #[cfg(feature = "tray")]
            let watch_config = {
                let (enable_tray, tray_icon) = tray_options(cli);
                WatchConfig {
                    enable_tray,
                    tray_icon,
                    ..watch_config
                }
            };
            let interval_ms = watch_config.periodic_sync_interval_ms;
            info!(dry_run = cli.dry_run, "Starting watch mode");
            gitsync::watch::watch_with_policy(
                &repo_path,
                sync_config,
                watch_config,
                interval_ms,
                repo_config.uri,
                policy,
            )
            .await
            .map_err(|e| anyhow::anyhow!(e))
        }
        Some(Commands::Init { .. } | Commands::Version | Commands::Status { .. }) => unreachable!(),
    }
}

async fn run_for_configured_repositories(cli: &Cli, loader: &ConfigLoader) -> Result<()> {
    let config = loader.shared_config()?;
    let repo_paths = configured_repositories_for_command(&config, &cli.command);

    if repo_paths.is_empty() {
        return Err(anyhow::anyhow!(
            "No repository specified and no repositories configured. Use -d, provide a path, set GIT_SYNC_DIRECTORY, or add [[repositories]] to config."
        ));
    }

    info!(
        "No explicit repository path provided; using {} configured repositories",
        repo_paths.len()
    );

    let mut failures = 0;
    for path in repo_paths {
        if let Err(error) = run_for_single_repo(cli, loader, path).await {
            if !matches!(cli.command, Some(Commands::Doctor)) {
                return Err(error);
            }
            eprintln!("{error:#}");
            failures += 1;
        }
    }
    anyhow::ensure!(failures == 0, "{failures} repositories failed diagnostics");
    Ok(())
}

fn print_version() -> Result<()> {
    println!("gitsync {CLI_VERSION}");
    Ok(())
}

fn write_config(config_path: &Path, force: bool) -> Result<bool> {
    use gitsync::config::create_example_config;
    use std::fs;
    use std::io::{ErrorKind, Write};

    if !force {
        match fs::symlink_metadata(config_path) {
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }

    let config_dir = config_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(config_dir)?;

    let contents = create_example_config();
    if force {
        fs::write(config_path, contents)?;
    } else {
        let mut file = tempfile::NamedTempFile::new_in(config_dir)?;
        file.write_all(contents.as_bytes())?;
        match file.persist_noclobber(config_path) {
            Ok(_) => {}
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => return Ok(false),
            Err(error) => return Err(error.error.into()),
        }
    }

    println!("Created config file at {:?}", config_path);
    println!("Edit this file to configure your repositories.");

    Ok(true)
}

/// Clone repository if it doesn't exist and GIT_SYNC_REPOSITORY is set
fn ensure_repository_exists(repo_path: &Path, configured_uri: Option<&str>) -> Result<()> {
    // Check if the directory exists
    if repo_path.exists() {
        // Directory exists, check if it's a git repo
        if repo_path.join(".git").exists() {
            return Ok(()); // Already a git repository
        } else {
            return Err(anyhow::anyhow!(
                "Directory {:?} exists but is not a git repository",
                repo_path
            ));
        }
    }

    // Directory doesn't exist, check for GIT_SYNC_REPOSITORY
    let repo_url = match configured_uri
        .map(str::to_owned)
        .or_else(|| env::var("GIT_SYNC_REPOSITORY").ok())
    {
        Some(url) => url,
        None => {
            return Err(anyhow::anyhow!(
                "Directory {:?} does not exist. Configure its uri or set GIT_SYNC_REPOSITORY to clone it.",
                repo_path
            ));
        }
    };

    info!("Cloning repository to {:?}", repo_path);

    gitsync::provision::clone_checkout(repo_path, &repo_url, None)?;
    info!("Successfully cloned repository to {:?}", repo_path);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitsync::{DefaultConfig, RepositoryConfig};

    #[cfg(feature = "tray")]
    fn watch_command() -> Option<Commands> {
        Some(Commands::Watch {
            debounce: Some(0.5),
            min_interval: Some(1.0),
            interval: None,
            no_initial_sync: false,
            watch_paths: Vec::new(),
            tray: false,
            tray_icon: None,
        })
    }

    #[cfg(not(feature = "tray"))]
    fn watch_command() -> Option<Commands> {
        Some(Commands::Watch {
            debounce: Some(0.5),
            min_interval: Some(1.0),
            interval: None,
            no_initial_sync: false,
            watch_paths: Vec::new(),
        })
    }

    fn config_with_repos(repos: Vec<RepositoryConfig>) -> Config {
        Config {
            defaults: DefaultConfig::default(),
            repositories: repos,
        }
    }

    fn repo(path: &str, watch: bool) -> RepositoryConfig {
        RepositoryConfig {
            path: PathBuf::from(path),
            watch,
            ..RepositoryConfig::default()
        }
    }

    #[test]
    fn watch_selects_only_watch_enabled_repositories_when_any_are_marked() {
        let config = config_with_repos(vec![repo("/tmp/repo-a", true), repo("/tmp/repo-b", false)]);

        let selected = configured_repositories_for_command(&config, &watch_command());
        assert_eq!(selected, vec![PathBuf::from("/tmp/repo-a")]);
    }

    #[test]
    fn default_command_uses_same_watch_repository_selection() {
        let config = config_with_repos(vec![repo("/tmp/repo-a", true), repo("/tmp/repo-b", false)]);

        let selected = configured_repositories_for_command(&config, &None);
        assert_eq!(selected, vec![PathBuf::from("/tmp/repo-a")]);
    }

    #[test]
    fn watch_selects_all_repositories_when_none_are_marked() {
        let config =
            config_with_repos(vec![repo("/tmp/repo-a", false), repo("/tmp/repo-b", false)]);

        let selected = configured_repositories_for_command(&config, &watch_command());
        assert_eq!(
            selected,
            vec![PathBuf::from("/tmp/repo-a"), PathBuf::from("/tmp/repo-b")]
        );
    }

    #[test]
    fn check_selects_all_configured_repositories() {
        let config = config_with_repos(vec![repo("/tmp/repo-a", true), repo("/tmp/repo-b", false)]);

        let selected = configured_repositories_for_command(&config, &Some(Commands::Check));
        assert_eq!(
            selected,
            vec![PathBuf::from("/tmp/repo-a"), PathBuf::from("/tmp/repo-b")]
        );
    }

    #[test]
    fn watch_interval_precedence_is_cli_then_repo_then_default() {
        assert_eq!(resolve_watch_interval_ms(Some(0), Some(10), 20), None);
        assert_eq!(resolve_watch_interval_ms(None, Some(0), 20), None);
        assert_eq!(resolve_watch_interval_ms(None, None, 0), None);
        assert_eq!(resolve_watch_interval_ms(Some(5), Some(10), 20), Some(5000));
        assert_eq!(resolve_watch_interval_ms(None, Some(10), 20), Some(10000));
        assert_eq!(resolve_watch_interval_ms(None, None, 20), Some(20000));
    }

    #[test]
    fn repository_watch_settings_override_defaults_and_cli_wins() {
        let defaults = DefaultConfig::default();
        let repository = RepositoryConfig {
            path: PathBuf::from("/tmp/repo"),
            debounce: Some(2.0),
            min_interval: Some(30.0),
            initial_sync: Some(false),
            watch_paths: vec![PathBuf::from("history")],
            ..RepositoryConfig::default()
        };

        let resolved = resolve_repo_watch_config(
            WatchConfig::default(),
            &defaults,
            &repository,
            None,
            Some(5.0),
            false,
            &[],
        );
        assert_eq!(resolved.debounce_ms, 2000);
        assert_eq!(resolved.min_interval_ms, 5000);
        assert!(!resolved.sync_on_start);
        assert_eq!(resolved.watch_paths, vec![PathBuf::from("history")]);
    }
}
