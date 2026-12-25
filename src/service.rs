use super::service_status::{self, ServiceIdentity};
use super::{configured_repositories_for_command, Cli};
use anyhow::Result;
use gitsync::watch::ServiceSyncEvent;
use gitsync::{provision, ConfigLoader, SyncError, WatchManager};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;
use tokio::{sync::watch, time};
mod workers;
use tracing::{error, info};
use workers::Workers;

#[derive(Clone)]
struct Journal(mpsc::Sender<JournalEvent>);

enum JournalEvent {
    Update(PathBuf, RepositoryStatus),
    Syncing(PathBuf, bool),
    Paused(PathBuf, bool),
    Clear(PathBuf),
    Retain(PathBuf, Vec<PathBuf>),
}

struct JournalWriter {
    dry_run: bool,
    path: PathBuf,
    identity: Option<ServiceIdentity>,
    status_path: PathBuf,
    #[cfg(target_os = "macos")]
    menu_snapshot: Option<PathBuf>,
}

#[derive(serde::Serialize)]
struct RepositoryStatus {
    name: String,
    message: Option<String>,
    notify: bool,
    syncing: bool,
    paused: bool,
    last_success: Option<i64>,
    recent: Vec<gitsync::sync::history::Entry>,
    #[serde(skip)]
    action: String,
    #[serde(skip)]
    since: jiff::Timestamp,
}

#[derive(serde::Serialize)]
struct ServiceSnapshot<'a> {
    #[serde(flatten)]
    identity: &'a ServiceIdentity,
    repositories: &'a BTreeMap<PathBuf, RepositoryStatus>,
}

impl Journal {
    fn report(&self, key: &Path, name: &str, message: Option<&str>, action: &str) {
        self.update(key, name, message, action, false);
    }

    fn update(&self, key: &Path, name: &str, message: Option<&str>, action: &str, notify: bool) {
        self.send(JournalEvent::Update(
            key.to_owned(),
            RepositoryStatus {
                name: name.into(),
                message: message.map(str::to_owned),
                notify,
                syncing: false,
                paused: false,
                last_success: None,
                recent: Vec::new(),
                action: action.into(),
                since: jiff::Timestamp::now(),
            },
        ));
    }

    fn send(&self, event: JournalEvent) {
        if self.0.send(event).is_err() {
            error!("Journal writer stopped");
        }
    }

    fn sync_result(&self, path: &Path, name: &str, result: &gitsync::Result<()>) {
        let (message, action) = match result {
            Ok(()) => return self.report(path, name, None, ""),
            Err(SyncError::MergeConflict { paths }) => (
                format!("Conflict in {} file(s): {}", paths.len(), paths.iter().map(|path| format!("{path:?}")).collect::<Vec<_>>().join(", ")),
                "In this folder run git status. Edit the conflicted files or use git checkout --ours -- <file> for the local version and git checkout --theirs -- <file> for the GitHub version. Stage the result with git add -- <file>, or confirm deletion with git rm -- <file>. Run git commit to finish. To cancel the merge, run git merge --abort.",
            ),
            Err(SyncError::ManualInterventionRequired { reason }) => (
                reason.clone(), "Complete the Git operation. GitSync will check again automatically.",
            ),
            Err(SyncError::AuthenticationFailed { .. }) => (
                "Git authentication failed".into(),
                "Check SSH or HTTPS credentials as the service user. For HTTPS with GitHub CLI use gh auth status and gh auth setup-git.",
            ),
            Err(SyncError::NetworkError(_)) => (
                "Network unavailable".into(), "GitSync will retry automatically.",
            ),
            Err(SyncError::HookRejected { .. }) => (
                "A Git hook rejected the commit".into(), "Run git status and check the repository hooks.",
            ),
            Err(_) => (
                "Git could not synchronize this repository".into(),
                "Run git status and git fetch origin in the repository to diagnose the error. GitSync will retry.",
            ),
        };
        self.update(
            path,
            name,
            Some(&message),
            action,
            matches!(
                result,
                Err(SyncError::MergeConflict { .. }
                    | SyncError::AuthenticationFailed { .. }
                    | SyncError::HookRejected { .. })
            ),
        );
    }
}

impl JournalWriter {
    // A single consumer owns the state and publishes changes in arrival order.
    fn run(self, events: mpsc::Receiver<JournalEvent>) {
        let mut messages = BTreeMap::<PathBuf, RepositoryStatus>::new();
        while let Ok(first) = events.recv() {
            let mut log = false;
            let mut snapshot = false;
            for event in std::iter::once(first).chain(events.try_iter().take(255)) {
                match event {
                    JournalEvent::Update(path, mut status) => {
                        if let Some(previous) = messages.get(&path) {
                            status.paused = previous.paused;
                            if previous.message == status.message
                                && previous.name == status.name
                                && previous.action == status.action
                                && previous.notify == status.notify
                            {
                                status.since = previous.since;
                            } else {
                                log = true;
                            }
                        } else {
                            log = true;
                        }
                        if log {
                            if let Some(message) = &status.message {
                                error!(repository=status.name,%message,"{}",status.action);
                            }
                        }
                        if !self.dry_run && path.is_dir() {
                            if let Ok(mut history) = gitsync::sync::history::History::read(&path) {
                                history.entries.truncate(10);
                                status.last_success = history.last_success;
                                status.recent = history.entries;
                            }
                        }
                        messages.insert(path, status);
                    }
                    JournalEvent::Syncing(path, busy) => {
                        if let Some(status) = messages.get_mut(&path) {
                            status.syncing = busy;
                        }
                    }
                    JournalEvent::Paused(path, paused) => {
                        if let Some(status) = messages.get_mut(&path) {
                            status.paused = paused;
                        }
                    }
                    JournalEvent::Clear(path) => {
                        if messages.remove(&path).is_none() {
                            continue;
                        }
                        log = true;
                    }
                    JournalEvent::Retain(config, paths) => {
                        let keep = paths.into_iter().collect::<std::collections::BTreeSet<_>>();
                        messages.retain(|key, _| key == &config || keep.contains(key));
                        log = true;
                    }
                }
                snapshot = true;
            }
            if log {
                self.publish(&messages)
            } else if snapshot && !self.dry_run {
                self.publish_snapshot(&messages)
            }
        }
    }

    fn publish(&self, messages: &BTreeMap<PathBuf, RepositoryStatus>) {
        if self.dry_run {
            return;
        }
        let result = (|| -> Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
            for (path, status) in messages {
                if let Some(message) = &status.message {
                    writeln!(
                        file,
                        "{} {:?} ({path:?}): {message}\n  {}",
                        status.since, status.name, status.action,
                    )?;
                }
            }
            file.persist(&self.path)?;
            Ok(())
        })();
        if let Err(error) = result {
            error!(%error, path = %self.path.display(), "Could not update the error log");
        }

        self.publish_snapshot(messages);
    }

    fn publish_snapshot(&self, messages: &BTreeMap<PathBuf, RepositoryStatus>) {
        let Some(identity) = &self.identity else {
            #[cfg(target_os = "macos")]
            if let Some(path) = &self.menu_snapshot {
                #[derive(serde::Serialize)]
                struct MenuSnapshot<'a> {
                    pid: u32,
                    repositories: &'a BTreeMap<PathBuf, RepositoryStatus>,
                }
                Self::write_snapshot(
                    path,
                    &MenuSnapshot {
                        pid: std::process::id(),
                        repositories: messages,
                    },
                );
            }
            return;
        };
        let snapshot = ServiceSnapshot {
            identity,
            repositories: messages,
        };
        Self::write_snapshot(&self.status_path, &snapshot);
        #[cfg(target_os = "macos")]
        if let Some(path) = &self.menu_snapshot {
            Self::write_snapshot(path, &snapshot);
        }
    }

    fn write_snapshot(path: &Path, snapshot: &impl serde::Serialize) {
        let result = (|| -> Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
            serde_json::to_writer(&mut file, snapshot)?;
            file.persist(path)?;
            Ok(())
        })();
        if let Err(error) = result {
            error!(%error, path = %path.display(), "Could not write service status");
        }
    }
}

pub async fn run(cli: &Cli, config_path: PathBuf) -> Result<()> {
    let config_path = std::path::absolute(config_path)?;
    if cli.dry_run && !config_path.is_file() {
        anyhow::bail!("Dry run requires an existing configuration or a local repository path");
    }
    #[cfg(target_os = "macos")]
    {
        let mut homebrew = (!cli.dry_run)
            .then(super::service_macos::Homebrew::detect)
            .flatten();
        while run_session(cli, &config_path, homebrew.as_mut()).await? {
            let install = homebrew
                .as_mut()
                .expect("only a Homebrew update requests restart");
            if let Err(error) = install.restart() {
                error!(%error, "Could not restart after Homebrew update, resuming current version");
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    run_session(cli, &config_path).await?;
    Ok(())
}

async fn run_session(
    cli: &Cli,
    config_path: &Path,
    #[cfg(target_os = "macos")] mut homebrew: Option<&mut super::service_macos::Homebrew>,
) -> Result<bool> {
    let config_path = config_path.to_path_buf();
    let log = config_path.with_added_extension("errors.log");
    // Keep the legacy shortcut only when we can create it without replacing anything.
    #[cfg(unix)]
    if !cli.dry_run && config_path.ends_with("config.toml") {
        let shortcut = config_path.with_file_name("errors.log");
        if let Err(e) = std::os::unix::fs::symlink(log.file_name().unwrap(), &shortcut) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                error!(%e,"Could not create error log shortcut");
            }
        }
    }
    #[cfg(target_os = "macos")]
    let menu_enabled = !cli.dry_run && std::env::var_os("GIT_SYNC_NO_MENU").is_none();
    #[cfg(target_os = "macos")]
    let brew = if menu_enabled {
        homebrew.as_ref().map(|install| install.brew.clone())
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let commands = menu_enabled.then(tempfile::tempdir).transpose()?;
    #[cfg(target_os = "macos")]
    let menu_dir = if menu_enabled && brew.is_none() {
        tempfile::tempdir().ok()
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let menu_snapshot = if brew.is_some() {
        super::service_macos::application_directory()
            .and_then(|dir| {
                fs::create_dir_all(&dir)?;
                Ok(dir.join("HomebrewStatus.json"))
            })
            .ok()
    } else {
        menu_dir.as_ref().map(|dir| dir.path().join("status.json"))
    };
    let identity = (!cli.dry_run)
        .then(|| {
            ServiceIdentity::current()
                .map_err(|error| error!(%error, "Could not identify the watch process"))
                .ok()
        })
        .flatten();
    let writer = JournalWriter {
        dry_run: cli.dry_run,
        identity,
        status_path: service_status::path(&config_path),
        path: log,
        #[cfg(target_os = "macos")]
        menu_snapshot,
    };
    writer.publish(&BTreeMap::new());
    #[cfg(target_os = "macos")]
    if let Some(snapshot) = &writer.menu_snapshot {
        if let Err(error) = super::service_macos::launch(
            snapshot,
            &writer.path,
            brew.as_deref(),
            commands.as_ref().unwrap().path(),
            &config_path,
        ) {
            error!(%error, "Could not launch the GitSync menu");
        }
    }
    let (sender, events) = mpsc::channel();
    let journal = Journal(sender);
    let writer_task = tokio::task::spawn_blocking(move || writer.run(events));
    let mut last_contents = None;
    let mut workers = Workers::default();
    let mut tick = time::interval(Duration::from_secs(1));
    #[cfg(feature = "tray")]
    let mut tray: Option<tokio::task::JoinHandle<()>> = None;
    let (_quit, mut quitting) = watch::channel(false);
    let mut interrupt = super::shutdown_signal()?;
    let restart = loop {
        tokio::select! {
            _ = &mut interrupt => break false,
            _ = quitting.changed() => break false,
            _ = tick.tick() => {}
        }
        #[cfg(target_os = "macos")]
        if homebrew
            .as_deref_mut()
            .is_some_and(|install| install.update_ready())
        {
            info!("Homebrew update detected. Finishing active syncs before restart");
            break true;
        }
        if workers.quitting() {
            break false;
        }
        if workers.stopped() {
            last_contents = None;
        }
        #[cfg(target_os = "macos")]
        if let Some(dir) = &commands {
            workers.commands(dir.path(), &journal);
        }
        let contents = match fs::read_to_string(&config_path) {
            Ok(contents) => contents,
            Err(_) => {
                journal.report(
                    &config_path,
                    "Configuration",
                    Some("Cannot read TOML file"),
                    "Restore the file. GitSync is keeping the last valid configuration.",
                );
                continue;
            }
        };
        if last_contents.as_ref() == Some(&contents) {
            journal.send(JournalEvent::Clear(config_path.clone()));
            continue;
        }
        let config = match toml::from_str::<gitsync::Config>(&contents) {
            Ok(config) => config,
            Err(error) => {
                let line = error.span().map_or(1, |span| {
                    contents.as_bytes()[..span.start.min(contents.len())]
                        .iter()
                        .filter(|byte| **byte == b'\n')
                        .count()
                        + 1
                });
                journal.report(
                    &config_path,
                    "Configuration",
                    Some(&format!("Invalid TOML near line {line}")),
                    "Fix the file. GitSync is keeping the last valid configuration.",
                );
                continue;
            }
        };
        if let Err(reason) = config.validate() {
            journal.report(
                &config_path,
                "Configuration",
                Some(&reason.to_string()),
                "Fix the settings. Keeping the last valid configuration.",
            );
            continue;
        }
        let contents = if cli.dry_run {
            contents
        } else {
            match refresh_config(&config_path, &contents) {
                Ok(Some(updated)) => updated,
                Ok(None) => continue, // An editor saved a new version during migration.
                Err(error) => {
                    error!(%error, "Could not update TOML defaults");
                    contents
                }
            }
        };
        let loader = ConfigLoader::from_config(config);
        let changed = workers.reload(cli, &loader, &config_path, &journal).await?;
        #[cfg(not(feature = "tray"))]
        let _ = changed;
        #[cfg(feature = "tray")]
        if changed && super::tray_options(cli).0 {
            if let Some(handle) = tray.take() {
                handle.abort();
                let _ = handle.await;
            }
            let controls = workers.controls();
            if !controls.is_empty() {
                let icon = super::tray_options(cli).1;
                let quit = _quit.clone();
                tray = Some(tokio::spawn(async move {
                    match gitsync::watch::run_aggregate_tray(controls, icon).await {
                        Ok(()) => {
                            let _ = quit.send(true);
                        }
                        Err(error) => error!(%error,"Linux tray stopped"),
                    }
                }));
            }
        }
        last_contents = Some(contents);
        journal.send(JournalEvent::Clear(config_path.clone()));
    };
    #[cfg(feature = "tray")]
    if let Some(handle) = tray {
        handle.abort();
    }
    workers.stop_all().await;
    interrupt.abort();
    drop(journal);
    writer_task.await?;
    Ok(restart && !gitsync::command::cancelled())
}

fn refresh_config(path: &Path, contents: &str) -> Result<Option<String>> {
    use toml_edit::{value, DocumentMut, Table};

    let mut document = contents.parse::<DocumentMut>()?;
    let defaults = toml::to_string(&gitsync::DefaultConfig::default())?.parse::<DocumentMut>()?;
    let settings = document
        .entry("defaults")
        .or_insert_with(|| toml_edit::Item::Table(Table::new()));
    let settings = settings
        .as_table_like_mut()
        .expect("validated default settings");
    let mut changed = false;
    for (key, item) in defaults.iter() {
        if !settings.contains_key(key) {
            settings.insert(key, item.clone());
            changed = true;
        }
    }

    if let Some(repositories) = document.get_mut("repositories") {
        if let Some(repositories) = repositories.as_array_of_tables_mut() {
            for repo in repositories.iter_mut() {
                if !repo.contains_key("create") {
                    repo.insert("create", value(false));
                    changed = true;
                }
            }
        } else if let Some(repositories) = repositories.as_array_mut() {
            for repo in repositories
                .iter_mut()
                .filter_map(toml_edit::Value::as_inline_table_mut)
            {
                if !repo.contains_key("create") {
                    repo.insert("create", toml_edit::Value::from(false));
                    changed = true;
                }
            }
        }
    }
    if !changed {
        return Ok(Some(contents.into()));
    }

    let updated = document.to_string();
    // Replace the file as a whole so other readers cannot see a partial document.
    let target = path.canonicalize()?;
    let metadata = fs::metadata(&target)?;
    let mut file = tempfile::NamedTempFile::new_in(target.parent().expect("config parent"))?;
    file.as_file().set_permissions(metadata.permissions())?;
    file.write_all(updated.as_bytes())?;
    if fs::read_to_string(path)? != contents || path.canonicalize()? != target {
        return Ok(None);
    }
    file.persist(target)?;
    Ok(Some(updated))
}
