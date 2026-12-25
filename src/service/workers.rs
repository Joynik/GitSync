use super::*;
use gitsync::{config::Safety, watch::WatchControl, SyncConfig, WatchConfig};
use std::sync::Arc;
use tokio::sync::Semaphore;

#[derive(PartialEq, Clone)]
struct Settings {
    sync: SyncConfig,
    watch: WatchConfig,
    policy: Safety,
    uri: Option<String>,
    create: bool,
    name: String,
}

impl Settings {
    async fn prepare(&self, path: &Path, dry_run: bool) -> Result<()> {
        let Some(uri) = self.uri.clone().filter(|_| !dry_run) else {
            anyhow::ensure!(
                path.join(".git").exists(),
                "No Git checkout available. Configure uri or initialize the checkout"
            );
            return Ok(());
        };
        let path = path.to_owned();
        let create = self.create;
        let offline = self.policy.offline_commits;
        tokio::task::spawn_blocking(move || {
            // A configured checkout can start offline. Each attempt still checks both URLs and upstream.
            if offline
                && git2::Repository::open(&path).is_ok_and(|repo| {
                    repo.find_remote("origin").is_ok()
                        && repo.config().is_ok_and(|c| {
                            c.get_string("branch.main.remote").as_deref().ok() == Some("origin")
                                && c.get_string("branch.main.merge").as_deref().ok()
                                    == Some("refs/heads/main")
                        })
                })
            {
                return Ok(());
            }
            provision::prepare(&path, &uri, create)
        })
        .await?
    }
}

struct Worker {
    control: WatchControl,
    settings: Settings,
    stop: watch::Sender<bool>,
    handle: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
pub(super) struct Workers {
    active: BTreeMap<PathBuf, Worker>,
    permits: Option<(usize, Arc<Semaphore>)>,
    #[cfg(feature = "tray")]
    suspension: Option<gitsync::runtime_state::SuspensionStore>,
}

impl Workers {
    pub(super) fn quitting(&self) -> bool {
        self.active
            .values()
            .any(|worker| worker.control.is_shutdown_requested())
    }

    pub(super) fn stopped(&self) -> bool {
        self.active
            .values()
            .any(|worker| worker.handle.is_finished() && !worker.control.is_shutdown_requested())
    }

    pub(super) async fn stop_all(&mut self) {
        for worker in self.active.values() {
            worker.stop.send_replace(true);
        }
        for (_, worker) in std::mem::take(&mut self.active) {
            if let Err(error) = worker.handle.await {
                error!(%error,"Repository worker stopped unexpectedly");
            }
        }
    }

    #[cfg(feature = "tray")]
    pub(super) fn controls(&self) -> Vec<WatchControl> {
        self.active.values().map(|w| w.control.clone()).collect()
    }

    #[cfg(target_os = "macos")]
    pub(super) fn commands(&self, dir: &Path, journal: &Journal) {
        #[derive(serde::Deserialize)]
        struct Request {
            action: String,
            path: Option<PathBuf>,
        }
        let Ok(files) = fs::read_dir(dir) else { return };
        let mut paths: Vec<_> = files
            .flatten()
            .map(|f| f.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        paths.sort();
        for file in paths {
            let request = fs::read(&file)
                .ok()
                .and_then(|data| serde_json::from_slice::<Request>(&data).ok());
            if fs::remove_file(&file).is_err() {
                continue;
            }
            let Some(request) = request else { continue };
            for (path, worker) in &self.active {
                if request.path.as_ref().is_some_and(|p| p != path) {
                    continue;
                }
                let control = &worker.control;
                match request.action.as_str() {
                    "sync" if !control.is_suspended() => control.request_sync(),
                    "pause" | "resume" => {
                        let paused = request.action == "pause";
                        control.set_suspended(paused);
                        journal.send(JournalEvent::Paused(path.clone(), paused));
                        if !paused {
                            control.request_sync();
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) async fn reload(
        &mut self,
        cli: &Cli,
        loader: &ConfigLoader,
        config_path: &Path,
        journal: &Journal,
    ) -> Result<bool> {
        let config = loader.shared_config()?;
        let paths = configured_repositories_for_command(&config, &cli.command);
        let mut wanted = BTreeMap::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut invalid = Vec::new();
        for configured in paths {
            // The menu runs in a different working directory. Keep its action keys absolute.
            let path = std::path::absolute(&configured)?;
            let identity = path.canonicalize().unwrap_or_else(|_| path.clone());
            if !seen.insert(identity) {
                continue;
            }
            let repo = loader.load_for_repo(&configured)?;
            let name = repo.name.clone().unwrap_or_else(|| {
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned()
            });
            if let Err(reason) = crate::diagnostics::check_location(&path, config_path) {
                invalid.push((path, name, reason.to_string()));
                continue;
            }
            let mut sync = loader.sync_settings(&repo, cli.new_files, cli.remote.clone())?;
            if repo.uri.is_some() {
                sync.remote_name = "origin".into();
                sync.branch_name = "main".into();
                sync.target_branch = Some("main".into());
                sync.conflict_branch = false;
            }
            let watch = crate::watch_settings(cli, &config.defaults, &repo);
            let policy = config.defaults.policy(&repo)?;
            wanted.insert(
                path,
                Settings {
                    sync,
                    watch,
                    policy,
                    uri: repo.uri,
                    create: repo.create,
                    name,
                },
            );
        }
        if wanted.is_empty() {
            info!("Waiting for repositories. Add a repository to the TOML configuration");
        }
        let limit = config.defaults.max_parallel_syncs;
        let resized = self
            .permits
            .as_ref()
            .is_none_or(|(previous, _)| *previous != limit);
        if resized {
            self.permits = Some((limit, Arc::new(Semaphore::new(limit))));
        }
        let permits = self.permits.as_ref().unwrap().1.clone();
        let mut replaced = BTreeMap::new();
        for (path, worker) in &self.active {
            if resized || worker.handle.is_finished() || wanted.get(path) != Some(&worker.settings)
            {
                worker.stop.send_replace(true);
                replaced.insert(path.clone(), worker.control.clone());
            }
        }
        for path in replaced.keys() {
            if let Some(worker) = self.active.remove(path) {
                if let Err(error) = worker.handle.await {
                    error!(%error,"Repository worker stopped unexpectedly");
                }
            }
        }
        let paths = wanted
            .keys()
            .cloned()
            .chain(invalid.iter().map(|(p, _, _)| p.clone()))
            .collect();
        journal.send(JournalEvent::Retain(config_path.to_owned(), paths));
        for (path, name, error) in invalid {
            journal.report(
                &path,
                &name,
                Some(&error),
                "Move the TOML file outside all watched folders.",
            );
        }
        let changed = !replaced.is_empty() || wanted.len() != self.active.len();
        #[cfg(feature = "tray")]
        if crate::tray_options(cli).0 && self.suspension.is_none() {
            self.suspension = gitsync::runtime_state::SuspensionStore::load_default().ok();
        }
        for (path, settings) in wanted {
            if self.active.contains_key(&path) {
                continue;
            }
            let (sender, mut stop) = watch::channel(false);
            let name = settings.name.clone();
            let permits = permits.clone();
            let location = path.clone();
            let dry_run = cli.dry_run;
            let journal = journal.clone();
            let observer = (journal.clone(), path.clone(), name.clone());
            let manager = WatchManager::new(&path, settings.sync.clone(), settings.watch.clone())
                .with_policy(settings.policy.clone(), Some(permits.clone()))
                .with_service_observer(settings.uri.clone(), move |event| match event {
                    ServiceSyncEvent::Started => {
                        observer
                            .0
                            .send(JournalEvent::Syncing(observer.1.clone(), true));
                    }
                    ServiceSyncEvent::Finished(Err(error)) if error.is_cancelled() => {
                        // Keep earlier diagnostics intact. Cancellation is neither success nor failure.
                        observer
                            .0
                            .send(JournalEvent::Syncing(observer.1.clone(), false));
                    }
                    ServiceSyncEvent::Finished(result) => {
                        observer.0.sync_result(&observer.1, &observer.2, result);
                    }
                });
            #[cfg(feature = "tray")]
            let manager = match &self.suspension {
                Some(store) => manager.with_suspension_store(store.clone()),
                None => manager,
            };
            let control = manager.control_named(Some(name.clone()));
            if let Some(old) = replaced.get(&path) {
                if old.is_suspended() {
                    control.set_suspended(true)
                }
                if old.has_pending() {
                    control.request_sync()
                }
            }
            let worker_control = control.clone();
            let repository = settings.clone();
            let handle = tokio::spawn(async move {
                while !*stop.borrow() && !worker_control.is_shutdown_requested() {
                    let permit = tokio::select! {res=permits.acquire()=>res.expect("active semaphore"), _=stop.changed()=>break};
                    let preparation = repository.prepare(&path, dry_run).await;
                    drop(permit);
                    if *stop.borrow() {
                        break;
                    }
                    #[cfg(feature = "tray")]
                    if let Err(error) = &preparation {
                        worker_control.set_watch_error(format!("{error:#}")).await;
                    }
                    match preparation {
                        Ok(()) => {
                            journal.report(&path, &name, None, "");
                            journal.send(JournalEvent::Paused(
                                path.clone(),
                                worker_control.is_suspended(),
                            ));
                            if manager.watch_until(Some(stop.clone())).await.is_ok() {
                                break;
                            }
                            journal.report(
                                &path,
                                &name,
                                Some("Cannot watch the local folder"),
                                "Check the folder path and access permissions. GitSync will retry.",
                            );
                        }
                        Err(error) => journal.report(
                            &path,
                            &name,
                            Some(&format!("{error:#}")),
                            "Check the repository settings. GitSync will retry.",
                        ),
                    }
                    tokio::select! {
                        _ = time::sleep(Duration::from_secs(5)) => {}
                        _ = stop.changed() => {}
                    }
                }
            });
            self.active.insert(
                location,
                Worker {
                    control,
                    settings,
                    stop: sender,
                    handle,
                },
            );
        }
        Ok(changed)
    }
}

#[cfg(all(test, any(target_os = "macos", feature = "tray")))]
mod tests {
    use super::*;
    use clap::Parser;
    #[cfg(feature = "tray")]
    #[tokio::test]
    async fn tray_quit_does_not_trigger_a_worker_restart() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("repo");
        git2::Repository::init(&path)?;
        let mut config = gitsync::Config::default();
        config.repositories.push(gitsync::RepositoryConfig {
            path: path.clone(),
            ..Default::default()
        });
        let cli = Cli::parse_from(["gitsync", "watch", "--no-initial-sync", "--interval", "0"]);
        let (sender, _events) = mpsc::channel();
        let mut workers = Workers::default();
        workers
            .reload(
                &cli,
                &ConfigLoader::from_config(config),
                &root.path().join("config.toml"),
                &Journal(sender),
            )
            .await?;
        for control in workers.controls() {
            control.shutdown();
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while !workers.active[&path].handle.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        assert!(
            !workers.stopped(),
            "intentional shutdown must not restart the worker"
        );
        workers.stop_all().await;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn menu_commands_target_only_the_requested_checkout() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let config = dir.join("config.toml");
        let cli = Cli::parse_from(["gitsync", "watch", "--no-initial-sync", "--interval", "0"]);
        let first = dir.join("a");
        let second = dir.join("b");
        let mut settings = gitsync::Config::default();
        for path in [&first, &second] {
            git2::Repository::init(path)?;
            settings.repositories.push(gitsync::RepositoryConfig {
                path: path.clone(),
                ..Default::default()
            });
        }
        let loader = ConfigLoader::from_config(settings);
        let (sender, _events) = mpsc::channel();
        let journal = Journal(sender);
        let mut workers = Workers::default();
        workers.reload(&cli, &loader, &config, &journal).await?;
        let request = dir.join("cmd.json");
        fs::write(
            &request,
            serde_json::to_vec(&serde_json::json!({"action":"pause","path":first}))?,
        )?;
        workers.commands(dir, &journal);
        assert!(workers.active[&first].control.is_suspended());
        assert!(!workers.active[&second].control.is_suspended());
        fs::write(&request, r#"{"action":"resume"}"#)?;
        workers.commands(dir, &journal);
        for worker in workers.active.values() {
            assert!(!worker.control.is_suspended());
            assert!(worker.control.has_pending());
        }
        assert!(!request.exists());
        workers.stop_all().await;
        Ok(())
    }
}
