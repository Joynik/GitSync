use super::*;
#[derive(Clone)]
pub struct WatchControl {
    repo_path: PathBuf,
    #[cfg(feature = "tray")]
    display_name: Option<String>,
    #[cfg(feature = "tray")]
    is_syncing: Arc<AtomicBool>,
    sync_suspended: Arc<AtomicBool>,
    #[cfg(feature = "tray")]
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

impl WatchControl {
    pub fn repo_path(&self) -> &Path {
        &self.repo_path
    }

    pub fn has_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire) || self.manual_sync_requested.load(Ordering::Acquire)
    }
    pub fn request_sync(&self) {
        self.manual_sync_requested.store(true, Ordering::Release);
        self.notify_changed();
    }

    pub fn set_suspended(&self, suspended: bool) {
        if let Some(store) = &self.suspension_store {
            if let Err(error) = store.set_suspended(&self.repo_path, suspended) {
                warn!(
                    repo = %self.repo_path.display(),
                    %error,
                    "Unable to persist repository suspension state"
                );
            }
        }
        self.sync_suspended.store(suspended, Ordering::Release);
        self.notify_changed();
    }

    pub fn is_suspended(&self) -> bool {
        self.sync_suspended.load(Ordering::Acquire)
    }

    pub fn shutdown(&self) {
        self.shutdown_requested.store(true, Ordering::Release);
        self.notify_changed();
    }

    pub fn is_shutdown_requested(&self) -> bool {
        self.shutdown_requested.load(Ordering::Acquire)
    }

    #[cfg(feature = "tray")]
    pub async fn set_watch_error(&self, error: String) {
        *self.last_sync_error.write().await = Some(error);
        self.watch_started.store(false, Ordering::Release);
        self.notify_changed();
    }

    #[cfg(feature = "tray")]
    pub async fn snapshot(&self) -> TrayState {
        let mut state = TrayState::new(self.repo_path.clone());
        state.display_name = self.display_name.clone();
        state.paused = self.sync_suspended.load(Ordering::Acquire);
        state.last_error = self.last_sync_error.read().await.clone();
        state.status = if !self.watch_started.load(Ordering::Acquire) && state.last_error.is_none()
        {
            TrayStatus::Starting
        } else if self.is_syncing.load(Ordering::Acquire) {
            TrayStatus::Syncing
        } else if let Some(error) = &state.last_error {
            TrayStatus::Error(error.clone())
        } else {
            TrayStatus::Idle
        };
        let unix_secs = self.last_successful_sync_unix_secs.load(Ordering::Acquire);
        if unix_secs > 0 {
            state.last_sync = jiff::Timestamp::from_second(unix_secs).ok();
        }
        state
    }

    fn notify_changed(&self) {
        self.wakeup.notify_one();
        #[cfg(feature = "tray")]
        tray_controller::refresh();
    }
}

impl WatchManager {
    pub fn with_suspension_store(mut self, store: SuspensionStore) -> Self {
        self.sync_suspended.store(
            store.is_suspended(Path::new(&self.repo_path)),
            Ordering::Release,
        );
        self.suspension_store = Some(store);
        self
    }

    pub fn control(&self) -> WatchControl {
        self.control_named(None)
    }

    pub fn control_named(&self, display_name: Option<String>) -> WatchControl {
        #[cfg(not(feature = "tray"))]
        let _ = display_name;
        WatchControl {
            repo_path: PathBuf::from(&self.repo_path),
            #[cfg(feature = "tray")]
            display_name,
            #[cfg(feature = "tray")]
            is_syncing: self.is_syncing.clone(),
            sync_suspended: self.sync_suspended.clone(),
            #[cfg(feature = "tray")]
            last_successful_sync_unix_secs: self.last_successful_sync_unix_secs.clone(),
            #[cfg(feature = "tray")]
            last_sync_error: self.last_sync_error.clone(),
            pending: self.pending.clone(),
            wakeup: self.wakeup.clone(),
            manual_sync_requested: self.manual_sync_requested.clone(),
            shutdown_requested: self.shutdown_requested.clone(),
            #[cfg(feature = "tray")]
            watch_started: self.watch_started.clone(),
            suspension_store: self.suspension_store.clone(),
        }
    }
}
