mod control;
#[cfg(feature = "tray")]
mod dbus;
mod scheduler;
#[cfg(feature = "tray")]
mod tray_controller;
mod worker;
pub use control::WatchControl;
use scheduler::SyncScheduler;
#[cfg(feature = "tray")]
pub use tray_controller::run_aggregate_tray;
mod event_filter;

use self::event_filter::EventFilter;
use crate::error::{Result, SyncError};
use crate::runtime_state::SuspensionStore;
use crate::sync::{RepositorySynchronizer, SyncConfig};
#[cfg(feature = "tray")]
use crate::tray::{AggregateTrayState, GitSyncTray, TrayCommand, TrayState, TrayStatus};
#[cfg(feature = "tray")]
use ksni::TrayMethods;
use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::future::pending;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch as tokio_watch;
#[cfg(feature = "tray")]
use tokio::sync::RwLock;
use tokio::time;
use tracing::{debug, error, info, warn};

/// Watch mode configuration
#[derive(Debug, Clone, PartialEq)]
pub struct WatchConfig {
    /// How long to wait after changes before syncing (milliseconds)
    pub debounce_ms: u64,

    /// Minimum interval between syncs (milliseconds)
    pub min_interval_ms: u64,

    /// Whether to sync on startup
    pub sync_on_start: bool,

    /// Dry run mode - detect changes but don't sync
    pub dry_run: bool,

    /// Enable system tray indicator (requires `tray` feature)
    pub enable_tray: bool,

    /// Custom tray icon: a freedesktop icon name or a path to an image file
    pub tray_icon: Option<String>,

    /// Optional periodic sync interval in milliseconds.
    /// When set, sync attempts are triggered even without filesystem events.
    pub periodic_sync_interval_ms: Option<u64>,

    /// Repository-relative paths to watch. An empty list watches the entire repository.
    ///
    /// Scoping watches is useful for repositories whose worktree contains large ignored
    /// trees, since native recursive watchers may still allocate resources for ignored
    /// files before event filtering occurs.
    pub watch_paths: Vec<PathBuf>,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            debounce_ms: 500,
            min_interval_ms: 1000,
            sync_on_start: true,
            dry_run: false,
            enable_tray: false,
            tray_icon: None,
            periodic_sync_interval_ms: None,
            watch_paths: Vec::new(),
        }
    }
}

/// Lifecycle events for the synchronization attempt observed by the service.
pub enum ServiceSyncEvent<'a> {
    Started,
    Finished(&'a Result<()>),
}

type SyncObserver = dyn Fn(ServiceSyncEvent<'_>) + Send + Sync;

#[derive(Clone)]
enum WatchTarget {
    Branch(Option<String>),
    ManagedMain(String),
}

/// Manages file system watching and automatic synchronization.
pub struct WatchManager {
    service_observer: Option<Box<SyncObserver>>,
    target: WatchTarget,
    policy: crate::config::Safety,
    permits: Option<Arc<tokio::sync::Semaphore>>,
    failed_return: Arc<std::sync::Mutex<Option<(git2::Oid, git2::Oid)>>>,
    repo_path: String,
    sync_config: SyncConfig,
    watch_config: WatchConfig,
    is_syncing: Arc<AtomicBool>,
    sync_suspended: Arc<AtomicBool>,
    last_successful_sync_unix_secs: Arc<AtomicI64>,
    #[cfg(feature = "tray")]
    last_sync_error: Arc<RwLock<Option<String>>>,
    pending: Arc<AtomicBool>,
    wakeup: Arc<tokio::sync::Notify>,
    manual_sync_requested: Arc<AtomicBool>,
    shutdown_requested: Arc<AtomicBool>,
    #[cfg(feature = "tray")]
    watch_started: Arc<AtomicBool>,
    suspension_store: Option<SuspensionStore>,
}

/// Event handler for file system changes
struct FileEventHandler {
    filter: EventFilter,
    pending: Arc<AtomicBool>,
    tx: tokio_watch::Sender<time::Instant>,
}

impl FileEventHandler {
    fn new(
        repo_path: PathBuf,
        pending: Arc<AtomicBool>,
        tx: tokio_watch::Sender<time::Instant>,
    ) -> Self {
        Self {
            pending,
            filter: EventFilter::new(repo_path),
            tx,
        }
    }

    fn handle_event(&mut self, res: std::result::Result<Event, notify::Error>) {
        let event = match res {
            Ok(event) => event,
            Err(e) => {
                error!("Watch error: {}", e);
                return;
            }
        };

        debug!("Raw file event received: {:?}", event);

        if !self.filter.should_process_event(&event) {
            return;
        }

        self.pending.store(true, Ordering::Release);
        self.tx.send_replace(time::Instant::now());
    }
}

impl WatchManager {
    /// Create a new watch manager
    pub fn new(
        repo_path: impl AsRef<Path>,
        sync_config: SyncConfig,
        watch_config: WatchConfig,
    ) -> Self {
        // Expand tilde in path
        let path_str = repo_path.as_ref().to_string_lossy();
        let expanded = shellexpand::tilde(&path_str).to_string();

        Self {
            service_observer: None,
            target: WatchTarget::Branch(None),
            policy: Default::default(),
            permits: None,
            failed_return: Default::default(),
            repo_path: expanded,
            sync_config,
            watch_config,
            is_syncing: Arc::new(AtomicBool::new(false)),
            sync_suspended: Arc::new(AtomicBool::new(false)),
            last_successful_sync_unix_secs: Arc::new(AtomicI64::new(0)),
            #[cfg(feature = "tray")]
            last_sync_error: Arc::new(RwLock::new(None)),
            pending: Default::default(),
            wakeup: Default::default(),
            manual_sync_requested: Arc::new(AtomicBool::new(false)),
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            #[cfg(feature = "tray")]
            watch_started: Arc::new(AtomicBool::new(false)),
            suspension_store: None,
        }
    }

    pub fn with_policy(
        mut self,
        policy: crate::config::Safety,
        permits: Option<Arc<tokio::sync::Semaphore>>,
    ) -> Self {
        self.policy = policy;
        self.permits = permits;
        self
    }

    pub fn with_service_observer(
        mut self,
        managed_uri: Option<String>,
        observer: impl Fn(ServiceSyncEvent<'_>) + Send + Sync + 'static,
    ) -> Self {
        if let Some(uri) = managed_uri {
            self.target = WatchTarget::ManagedMain(uri);
        }
        self.service_observer = Some(Box::new(observer));
        self
    }

    /// Start watching for changes
    pub async fn watch(&self) -> Result<()> {
        self.watch_until(None).await
    }

    /// Stop after the current sync completes when the stop signal changes.
    pub async fn watch_until(
        &self,
        stop: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> Result<()> {
        info!("Starting watch mode for: {}", self.repo_path);
        #[cfg(feature = "tray")]
        {
            self.watch_started.store(false, Ordering::Release);
            tray_controller::refresh();
        }

        // Create channel for file events
        let (tx, rx) = tokio_watch::channel(time::Instant::now());

        // Setup file watcher
        let _watcher = self.setup_watcher(tx)?;
        #[cfg(feature = "tray")]
        {
            self.watch_started.store(true, Ordering::Release);
            *self.last_sync_error.write().await = None;
            tray_controller::refresh();
        }

        info!(
            "Watching for changes (debounce: {}s)",
            self.watch_config.debounce_ms as f64 / 1000.0
        );

        // Process events
        #[cfg(feature = "tray")]
        if self.watch_config.enable_tray {
            let worker = self.process_events(rx, stop);
            let tray =
                run_aggregate_tray(vec![self.control()], self.watch_config.tray_icon.clone());
            tokio::pin!(worker);
            return tokio::select! {result=&mut worker=>result, result=tray=>{result?;worker.await}};
        }
        self.process_events(rx, stop).await
    }

    /// Test the same paths and native watcher used by the service, without starting sync.
    pub fn probe_watcher(&self) -> Result<()> {
        let (tx, _rx) = tokio_watch::channel(time::Instant::now());
        self.setup_watcher(tx)?;
        Ok(())
    }

    /// Setup the file system watcher
    fn setup_watcher(&self, tx: tokio_watch::Sender<time::Instant>) -> Result<RecommendedWatcher> {
        let repo_path_clone = PathBuf::from(&self.repo_path);
        let mut handler = FileEventHandler::new(repo_path_clone, self.pending.clone(), tx);

        let mut watcher =
            RecommendedWatcher::new(move |res| handler.handle_event(res), Config::default())?;

        for watch_path in self.resolved_watch_paths()? {
            let recursive_mode = if watch_path.is_dir() {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            info!(path = %watch_path.display(), "Adding filesystem watch");
            watcher.watch(&watch_path, recursive_mode)?;
        }

        Ok(watcher)
    }

    fn resolved_watch_paths(&self) -> Result<Vec<PathBuf>> {
        let repo_path = PathBuf::from(&self.repo_path);

        let canonical_repo = repo_path.canonicalize().map_err(|error| {
            SyncError::WatchError(format!(
                "failed to resolve repository path {}: {error}",
                repo_path.display()
            ))
        })?;
        if self.watch_config.watch_paths.is_empty() {
            return Ok(vec![canonical_repo]);
        }
        let mut resolved = Vec::with_capacity(self.watch_config.watch_paths.len());

        for configured_path in &self.watch_config.watch_paths {
            let candidate = if configured_path.is_absolute() {
                configured_path.clone()
            } else {
                canonical_repo.join(configured_path)
            };
            let canonical_path = candidate.canonicalize().map_err(|error| {
                SyncError::WatchError(format!(
                    "failed to resolve watch path {}: {error}",
                    candidate.display()
                ))
            })?;

            if !canonical_path.starts_with(&canonical_repo) {
                return Err(SyncError::WatchError(format!(
                    "watch path {} is outside repository {}",
                    canonical_path.display(),
                    canonical_repo.display()
                )));
            }

            if !resolved.contains(&canonical_path) {
                resolved.push(canonical_path);
            }
        }

        Ok(resolved)
    }

    /// Process file system events
    async fn process_events(
        &self,
        mut rx: tokio_watch::Receiver<time::Instant>,
        mut stop: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> Result<()> {
        let mut sync_state = SyncScheduler::new(
            self.watch_config.debounce_ms,
            self.watch_config.min_interval_ms,
        );

        // Periodic interval prevents starvation under continuous events
        let tick_ms = self
            .watch_config
            .debounce_ms
            .min(self.watch_config.min_interval_ms)
            .max(50);
        let mut interval = time::interval(Duration::from_millis(tick_ms));
        interval.tick().await; // align first tick

        let mut periodic_interval = self
            .watch_config
            .periodic_sync_interval_ms
            .filter(|ms| *ms > 0)
            .map(|interval_ms| {
                info!(
                    "Periodic sync enabled (interval: {}s)",
                    interval_ms as f64 / 1000.0
                );
                time::interval(Duration::from_millis(interval_ms))
            });
        if let Some(interval) = periodic_interval.as_mut() {
            interval.tick().await; // Skip first immediate tick
        }

        if self.watch_config.sync_on_start {
            info!("Performing initial sync");
            match self.perform_sync().await {
                Ok(()) => sync_state.on_sync_success(),
                Err(error) => {
                    sync_state.on_sync_failure(&error);
                    self.log_sync_error(&error);
                }
            }
        }

        self.process_events_loop(
            &mut rx,
            &mut sync_state,
            &mut interval,
            &mut periodic_interval,
            &mut stop,
        )
        .await
    }

    /// Shared event loop for service, CLI and tray commands.
    async fn process_events_loop(
        &self,
        rx: &mut tokio_watch::Receiver<time::Instant>,
        sync_state: &mut SyncScheduler,
        interval: &mut time::Interval,
        periodic_interval: &mut Option<time::Interval>,
        stop: &mut Option<tokio::sync::watch::Receiver<bool>>,
    ) -> Result<()> {
        loop {
            tokio::select! {
                biased;
                _ = async {
                    match stop {
                        Some(stop) => { let _ = stop.wait_for(|stop| *stop).await; }
                        None => std::future::pending::<()>().await,
                    }
                } => return Ok(()),
                _ = async {tokio::select!{_=interval.tick()=>{},_=self.wakeup.notified()=>{}}} => {
                    if self.shutdown_requested.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    if self.manual_sync_requested.swap(false, Ordering::AcqRel) {
                        sync_state.request_sync_now();
                    }
                    let suspended = self.is_sync_suspended();
                    if !suspended {
                        self.handle_timeout(sync_state).await;
                    }
                }
                Ok(()) = rx.changed() => {
                    if !self.is_sync_suspended() {
                        sync_state.mark_file_event_at(*rx.borrow_and_update());
                    }
                }
                _ = Self::tick_optional_interval(periodic_interval) => {
                    if !self.is_sync_suspended() {
                        sync_state.request_sync_now();
                        self.handle_timeout(sync_state).await;
                    }
                }
            }
        }
    }

    async fn tick_optional_interval(interval: &mut Option<time::Interval>) {
        match interval {
            Some(i) => {
                i.tick().await;
            }
            None => pending::<()>().await,
        }
    }

    #[cfg(all(test, feature = "tray"))]
    fn set_sync_suspended(&self, suspended: bool) {
        self.control().set_suspended(suspended);
    }
}

/// Run watch mode with periodic sync.
pub async fn watch_with_periodic_sync(
    repo_path: impl AsRef<Path>,
    sync_config: SyncConfig,
    watch_config: WatchConfig,
    sync_interval_ms: Option<u64>,
) -> Result<()> {
    watch_with_remote(repo_path, sync_config, watch_config, sync_interval_ms, None).await
}

/// Watch the current branch and validate its configured destination on every sync.
pub async fn watch_with_remote(
    repo_path: impl AsRef<Path>,
    sync_config: SyncConfig,
    watch_config: WatchConfig,
    sync_interval_ms: Option<u64>,
    expected_uri: Option<String>,
) -> Result<()> {
    watch_with_policy(
        repo_path,
        sync_config,
        watch_config,
        sync_interval_ms,
        expected_uri,
        Default::default(),
    )
    .await
}

pub async fn watch_with_policy(
    repo_path: impl AsRef<Path>,
    sync_config: SyncConfig,
    mut watch_config: WatchConfig,
    sync_interval_ms: Option<u64>,
    expected_uri: Option<String>,
    policy: crate::config::Safety,
) -> Result<()> {
    watch_config.periodic_sync_interval_ms = sync_interval_ms;
    let enable_tray = watch_config.enable_tray;
    let mut manager =
        WatchManager::new(repo_path, sync_config, watch_config).with_policy(policy, None);
    manager.target = WatchTarget::Branch(expected_uri);
    #[cfg(feature = "tray")]
    let manager = if enable_tray {
        match SuspensionStore::load_default() {
            Ok(store) => manager.with_suspension_store(store),
            Err(error) => {
                warn!(%error, "Unable to load persistent suspension state; continuing with in-memory state");
                manager
            }
        }
    } else {
        manager
    };
    #[cfg(not(feature = "tray"))]
    let _ = enable_tray;
    manager.watch().await
}

#[cfg(test)]
mod watch_path_tests {
    use super::{WatchConfig, WatchManager};
    use crate::sync::SyncConfig;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::tempdir;

    #[test]
    fn scoped_watch_paths_are_resolved_and_deduplicated() {
        let repo = tempdir().expect("create repository directory");
        fs::create_dir(repo.path().join("sessions")).expect("create watch directory");
        fs::write(repo.path().join("history.jsonl"), "").expect("create watch file");

        let manager = WatchManager::new(
            repo.path(),
            SyncConfig::default(),
            WatchConfig {
                watch_paths: vec![
                    PathBuf::from("sessions"),
                    PathBuf::from("history.jsonl"),
                    PathBuf::from("sessions"),
                ],
                ..Default::default()
            },
        );

        assert_eq!(
            manager.resolved_watch_paths().expect("resolve watch paths"),
            vec![
                repo.path()
                    .join("sessions")
                    .canonicalize()
                    .expect("canonical sessions path"),
                repo.path()
                    .join("history.jsonl")
                    .canonicalize()
                    .expect("canonical history path"),
            ]
        );
    }

    #[test]
    fn scoped_watch_paths_must_remain_inside_repository() {
        let parent = tempdir().expect("create parent directory");
        let repo = parent.path().join("repo");
        let outside = parent.path().join("outside");
        fs::create_dir(&repo).expect("create repository directory");
        fs::create_dir(&outside).expect("create outside directory");

        let manager = WatchManager::new(
            &repo,
            SyncConfig::default(),
            WatchConfig {
                watch_paths: vec![outside],
                ..Default::default()
            },
        );

        let error = manager
            .resolved_watch_paths()
            .expect_err("outside path should be rejected");
        assert!(error.to_string().contains("outside repository"));
    }
}

#[cfg(all(test, feature = "tray"))]
mod tests {
    use super::{WatchConfig, WatchManager};
    use crate::sync::SyncConfig;
    use std::fs::File;
    use std::sync::atomic::Ordering;
    use tempfile::tempdir;
    use tokio::time::{timeout, Duration};

    #[test]
    fn parse_dbus_unix_path_finds_path_with_extra_parameters() {
        let address =
            "unix:abstract=/tmp/dbus-XXXX,guid=abcdef;unix:path=/tmp/dbus-test-socket,guid=1234";
        let parsed = WatchManager::parse_dbus_unix_path(address);
        assert_eq!(
            parsed.as_deref(),
            Some(std::path::Path::new("/tmp/dbus-test-socket"))
        );
    }

    #[test]
    fn parse_dbus_unix_path_ignores_malformed_parts() {
        let address = "unix:guid=abc,broken,other=123,another;unix:path=/tmp/dbus-test";
        let parsed = WatchManager::parse_dbus_unix_path(address);
        assert_eq!(
            parsed.as_deref(),
            Some(std::path::Path::new("/tmp/dbus-test"))
        );
    }

    #[tokio::test]
    async fn setup_dbus_socket_watch_emits_on_socket_file_activity() {
        let dir = tempdir().expect("create tempdir");
        let socket_path = dir.path().join("bus");

        let (_watcher, mut rx) = WatchManager::setup_dbus_socket_watch(socket_path.clone())
            .expect("watcher should initialize for valid path");

        // Creating the bus socket path (or regular file in tests) should trigger a retry signal.
        File::create(&socket_path).expect("create watched file");

        let received = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for watcher event");
        assert_eq!(received, Some(()));
    }

    #[tokio::test]
    async fn perform_sync_is_noop_when_suspended() {
        let manager = WatchManager::new(
            "/tmp/not-a-repo",
            SyncConfig::default(),
            WatchConfig::default(),
        );
        manager.set_sync_suspended(true);

        manager
            .perform_sync()
            .await
            .expect("suspended sync should be a no-op");

        assert_eq!(
            manager
                .last_successful_sync_unix_secs
                .load(Ordering::Acquire),
            0
        );
        assert!(!manager.is_syncing.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn aggregate_control_reports_named_repository_state_and_accepts_commands() {
        let temp = tempfile::tempdir().expect("temporary directory");
        let repo_path = temp.path().join("repo");
        let state_path = temp.path().join("state.toml");
        let store = crate::runtime_state::SuspensionStore::load(state_path.clone())
            .expect("load suspension state");
        store
            .set_suspended(&repo_path, true)
            .expect("persist initial suspension");
        let manager = WatchManager::new(&repo_path, SyncConfig::default(), WatchConfig::default())
            .with_suspension_store(store);
        let control = manager.control_named(Some("notes".into()));

        let starting = control.snapshot().await;
        assert_eq!(starting.repo_name(), "notes");
        assert_eq!(starting.status, crate::tray::TrayStatus::Starting);
        assert!(starting.paused);

        control.set_suspended(false);
        control.request_sync();
        let resumed = control.snapshot().await;
        assert!(!resumed.paused);
        assert!(manager.manual_sync_requested.load(Ordering::Acquire));
        let reloaded = crate::runtime_state::SuspensionStore::load(state_path)
            .expect("reload suspension state");
        assert!(!reloaded.is_suspended(&repo_path));

        control.set_watch_error("watch failed".into()).await;
        let failed = control.snapshot().await;
        assert_eq!(
            failed.status,
            crate::tray::TrayStatus::Error("watch failed".into())
        );
    }
}
