use super::*;
static TRAY_DIRTY: tokio::sync::Notify = tokio::sync::Notify::const_new();
pub(super) fn refresh() {
    TRAY_DIRTY.notify_one();
}
#[cfg(feature = "tray")]
const TRAY_RETRY_FALLBACK_DELAY: Duration = Duration::from_secs(15);
#[cfg(feature = "tray")]
const TRAY_RETRY_SOON_DELAY: Duration = Duration::from_secs(1);

#[cfg(feature = "tray")]
pub async fn run_aggregate_tray(
    controls: Vec<WatchControl>,
    tray_icon: Option<String>,
) -> Result<()> {
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut tray_handle: Option<ksni::Handle<GitSyncTray>> = None;
    let mut spawn_task: Option<
        tokio::task::JoinHandle<std::result::Result<ksni::Handle<GitSyncTray>, ksni::Error>>,
    > = None;
    let mut next_attempt = time::Instant::now();
    let mut bus = WatchManager::setup_dbus_session_bus_watch();
    let mut refresh = time::interval(Duration::from_secs(1));
    let mut last_render_signature: Option<String> = None;

    loop {
        tokio::select! {
            _ = async {
                tokio::select! {
                    _=refresh.tick()=>{},
                    _=TRAY_DIRTY.notified()=>{},
                    result=async {match &mut bus {Some((_,rx))=>rx.recv().await,None=>pending().await}}=>{
                        if result.is_none(){bus=None;}else{next_attempt=time::Instant::now();}
                    }
                }
            } => {
                if let Some(task) = spawn_task.as_ref() {
                    if task.is_finished() {
                        match spawn_task.take().expect("checked Some").await {
                            Ok(Ok(handle)) => {
                                info!("Aggregate system tray indicator started");
                                tray_handle = Some(handle);
                            }
                            Ok(Err(error)) => {
                                warn!(%error, "Aggregate tray unavailable; will retry");
                                next_attempt = time::Instant::now() + TRAY_RETRY_FALLBACK_DELAY;
                            }
                            Err(error) => {
                                warn!(%error, "Aggregate tray spawn task failed; will retry");
                                next_attempt = time::Instant::now() + TRAY_RETRY_FALLBACK_DELAY;
                            }
                        }
                    }
                }

                let mut state = AggregateTrayState::default();
                for control in &controls {
                    state.update_repository(control.snapshot().await);
                }
                let render_signature = state.render_signature();

                if let Some(handle) = tray_handle.as_ref() {
                    if last_render_signature.as_ref() != Some(&render_signature) {
                        let update_state = state;
                        if handle.update(move |tray| {
                            tray.state = update_state;
                            tray.bump_icon_generation();
                        }).await.is_none() {
                            tray_handle = None;
                            last_render_signature = None;
                            next_attempt = time::Instant::now() + TRAY_RETRY_SOON_DELAY;
                        } else {
                            last_render_signature = Some(render_signature);
                        }
                    }
                } else if spawn_task.is_none() && time::Instant::now() >= next_attempt {
                    let tx = cmd_tx.clone();
                    let icon = tray_icon.clone();
                    spawn_task = Some(tokio::spawn(async move {
                        GitSyncTray::new_aggregate(state, tx, icon)
                            .assume_sni_available(true)
                            .spawn()
                            .await
                    }));
                    last_render_signature = Some(render_signature);
                }
            }
            Some(command) = cmd_rx.recv() => {
                match command {
                    TrayCommand::SyncNow | TrayCommand::SyncAll => {
                        for control in &controls {
                            if !control.is_suspended() { control.request_sync(); }
                        }
                    }
                    TrayCommand::Suspend | TrayCommand::SuspendAll => {
                        for control in &controls { control.set_suspended(true); }
                    }
                    TrayCommand::Resume | TrayCommand::ResumeAll => {
                        for control in &controls {
                            control.set_suspended(false);
                            control.request_sync();
                        }
                    }
                    TrayCommand::SyncRepository(path) => {
                        if let Some(control) = controls.iter().find(|control| control.repo_path() == path) {
                            if !control.is_suspended() { control.request_sync(); }
                        }
                    }
                    TrayCommand::SuspendRepository(path) => {
                        if let Some(control) = controls.iter().find(|control| control.repo_path() == path) {
                            control.set_suspended(true);
                        }
                    }
                    TrayCommand::ResumeRepository(path) => {
                        if let Some(control) = controls.iter().find(|control| control.repo_path() == path) {
                            control.set_suspended(false);
                            control.request_sync();
                        }
                    }
                    TrayCommand::Quit => {
                        for control in &controls { control.shutdown(); }
                        if let Some(task) = spawn_task.take() { task.abort(); }
                        if let Some(handle) = tray_handle { handle.shutdown().await; }
                        return Ok(());
                    }
                    TrayCommand::Respawn { reason } => {
                        warn!(%reason, "Aggregate tray respawn requested");
                        if let Some(task) = spawn_task.take() { task.abort(); }
                        if let Some(handle) = tray_handle.take() { handle.shutdown().await; }
                        last_render_signature = None;
                        next_attempt = time::Instant::now() + TRAY_RETRY_SOON_DELAY;
                    }
                }
            }
        }
    }
}
