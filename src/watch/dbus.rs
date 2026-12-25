use super::*;
impl WatchManager {
    #[cfg(feature = "tray")]
    pub(super) fn setup_dbus_session_bus_watch(
    ) -> Option<(RecommendedWatcher, tokio::sync::mpsc::UnboundedReceiver<()>)> {
        let Some(socket_path) = Self::dbus_session_bus_socket_path() else {
            debug!("DBUS_SESSION_BUS_ADDRESS not watchable (no unix:path=...); using periodic tray retry");
            return None;
        };
        Self::setup_dbus_socket_watch(socket_path)
    }

    #[cfg(feature = "tray")]
    pub(super) fn setup_dbus_socket_watch(
        socket_path: PathBuf,
    ) -> Option<(RecommendedWatcher, tokio::sync::mpsc::UnboundedReceiver<()>)> {
        let Some(parent_dir) = socket_path.parent() else {
            warn!(
                path = %socket_path.display(),
                "Unable to watch D-Bus session bus socket parent directory; using periodic tray retry"
            );
            return None;
        };

        let watched_name = socket_path.file_name().map(|n| n.to_os_string());
        let socket_path_for_cb = socket_path.clone();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();

        let mut watcher = match RecommendedWatcher::new(
            move |res: std::result::Result<Event, notify::Error>| match res {
                Ok(event) => {
                    let matches_path = event.paths.iter().any(|path| {
                        if *path == socket_path_for_cb {
                            return true;
                        }
                        match (&watched_name, path.file_name()) {
                            (Some(name), Some(file_name)) => file_name == name,
                            _ => false,
                        }
                    });
                    if matches_path {
                        let _ = tx.send(());
                    }
                }
                Err(e) => {
                    warn!(error = %e, "D-Bus session bus watcher error");
                }
            },
            Config::default(),
        ) {
            Ok(w) => w,
            Err(e) => {
                warn!(
                    path = %socket_path.display(),
                    error = %e,
                    "Failed to create D-Bus session bus watcher; using periodic tray retry"
                );
                return None;
            }
        };

        if let Err(e) = watcher.watch(parent_dir, RecursiveMode::NonRecursive) {
            warn!(
                path = %parent_dir.display(),
                error = %e,
                "Failed to watch D-Bus session bus directory; using periodic tray retry"
            );
            return None;
        }

        info!(
            path = %socket_path.display(),
            "Watching D-Bus session bus socket for tray reconnection triggers"
        );
        Some((watcher, rx))
    }

    #[cfg(feature = "tray")]
    pub(super) fn dbus_session_bus_socket_path() -> Option<PathBuf> {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok()?;
        Self::parse_dbus_unix_path(&address)
    }

    #[cfg(feature = "tray")]
    pub(super) fn parse_dbus_unix_path(address: &str) -> Option<PathBuf> {
        // Address list format: "transport:key=value,...;transport:key=value,..."
        for segment in address.split(';') {
            if !segment.starts_with("unix:") {
                continue;
            }

            let params = &segment["unix:".len()..];
            for param in params.split(',') {
                let Some((key, value)) = param.split_once('=') else {
                    continue;
                };
                if key == "path" && !value.is_empty() {
                    return Some(PathBuf::from(value));
                }
            }
        }

        None
    }
}
