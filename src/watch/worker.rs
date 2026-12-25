use super::*;
impl WatchManager {
    /// Handle timeout expiration
    pub(super) async fn handle_timeout(&self, sync_state: &mut SyncScheduler) {
        if self.is_sync_suspended() {
            return;
        }

        if !sync_state.should_sync_now() {
            return;
        }

        // Check if already syncing
        if self.is_syncing.load(Ordering::Acquire) {
            debug!("Sync already in progress, skipping");
            return;
        }

        info!("Changes detected, triggering sync");
        let span = tracing::info_span!(
            "perform_sync_attempt",
            repo = %self.repo_path,
            branch = %self.sync_config.branch_name,
            remote = %self.sync_config.remote_name,
            dry_run = self.watch_config.dry_run
        );
        use tracing::Instrument;
        match self.perform_sync().instrument(span).await {
            Ok(()) => {
                debug!("perform_sync succeeded");
                sync_state.on_sync_success();
            }
            Err(e) => {
                sync_state.on_sync_failure(&e);
                self.log_sync_error(&e);
            }
        }
    }

    pub(super) fn log_sync_error(&self, e: &SyncError) {
        if self.service_observer.is_some() || e.is_cancelled() {
            return;
        }
        match e {
            SyncError::DetachedHead => {
                error!("Sync failed: detached HEAD. Repository must be on a branch; will retry.")
            }
            SyncError::UnsafeRepositoryState { state } => error!(
                state = %state,
                "Sync failed: repository in unsafe state; will retry"
            ),
            SyncError::ManualInterventionRequired { reason } => warn!(
                reason = %reason,
                "Sync requires manual intervention; pending will remain set"
            ),
            SyncError::NoRemoteConfigured { branch } => error!(
                branch = %branch,
                "Sync failed: no remote configured for branch"
            ),
            SyncError::NetworkError(msg) => error!(
                error = %msg,
                "Network error during sync; will retry"
            ),
            SyncError::TaskError(msg) => error!(
                error = %msg,
                "Background task error during sync; will retry"
            ),
            SyncError::GitError(err) => error!(
                code = ?err.code(),
                klass = ?err.class(),
                message = %err.message(),
                "Git error during sync; will retry"
            ),
            other => error!(error = %other, "Sync failed; will retry"),
        }
    }

    /// Perform a synchronization
    pub(super) async fn perform_sync(&self) -> Result<()> {
        if self.is_sync_suspended() {
            debug!("Sync is suspended, skipping sync attempt");
            return Ok(());
        }

        let _permit = match &self.permits {
            Some(permits) => Some(
                permits
                    .acquire()
                    .await
                    .map_err(|_| SyncError::Other("Service stopped".into()))?,
            ),
            None => None,
        };
        if self.is_sync_suspended() || crate::command::cancelled() {
            return Ok(());
        }
        self.pending.store(false, Ordering::Release);
        // Set syncing flag (lock-free)
        if self.is_syncing.swap(true, Ordering::AcqRel) {
            debug!("Sync already in progress");
            return Ok(());
        }
        #[cfg(feature = "tray")]
        tray_controller::refresh();

        if let Some(observer) = &self.service_observer {
            observer(ServiceSyncEvent::Started);
        }

        // Run the sync and ensure we clear the syncing flag regardless of outcome
        let result: Result<()> = if self.watch_config.dry_run {
            info!("DRY RUN: Would perform sync now");
            Ok(())
        } else {
            // Perform sync in blocking task
            let repo_path = self.repo_path.clone();
            let sync_config = self.sync_config.clone();
            let target = self.target.clone();
            let cache = self.failed_return.clone();
            let policy = self.policy.clone();

            debug!("Spawning blocking sync task");
            match tokio::task::spawn_blocking(move || {
                if let WatchTarget::Branch(Some(uri)) = &target {
                    crate::provision::verify_remote(
                        Path::new(&repo_path),
                        &sync_config.remote_name,
                        uri,
                    )
                    .map_err(|error| {
                        let reason = error.to_string();
                        SyncError::remote_check(error, reason)
                    })?;
                }
                // Create synchronizer
                let mut synchronizer =
                    RepositorySynchronizer::new_with_detected_branch(&repo_path, sync_config)?
                        .with_policy(policy);

                // Perform sync
                if let WatchTarget::ManagedMain(uri) = target {
                    synchronizer.sync_recorded(Some(&uri))
                } else {
                    synchronizer.failed_return = *cache.lock().unwrap_or_else(|e| e.into_inner());
                    let result = synchronizer.sync_recorded(None);
                    *cache.lock().unwrap_or_else(|e| e.into_inner()) = synchronizer.failed_return;
                    result
                }
            })
            .await
            {
                Ok(inner) => inner,
                Err(e) => {
                    error!("Join error waiting for sync task: {}", e);
                    Err(e.into())
                }
            }
        };

        // Clear syncing flag (finally-like)
        self.is_syncing.store(false, Ordering::Release);

        if result.is_err() {
            self.pending.store(true, Ordering::Release);
        }
        if result.is_ok() {
            self.last_successful_sync_unix_secs
                .store(jiff::Timestamp::now().as_second(), Ordering::Release);
        }
        #[cfg(feature = "tray")]
        {
            let mut last_error = self.last_sync_error.write().await;
            *last_error = result.as_ref().err().map(ToString::to_string);
        }
        #[cfg(feature = "tray")]
        tray_controller::refresh();

        if let Some(observer) = &self.service_observer {
            observer(ServiceSyncEvent::Finished(&result));
        } else if let Err(ref err) = result {
            if !err.is_cancelled() {
                error!(error = %err, "perform_sync finished with error");
            }
        } else {
            debug!("perform_sync finished successfully");
        }
        result
    }

    pub(super) fn is_sync_suspended(&self) -> bool {
        self.sync_suspended.load(Ordering::Acquire)
    }
}
