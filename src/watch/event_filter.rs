use git2::Repository;
use notify::{Event, EventKind};
use std::path::PathBuf;
use tracing::debug;

pub(super) struct EventFilter {
    root: PathBuf,
    repo: Option<Repository>,
}

impl EventFilter {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            root: path.canonicalize().unwrap_or(path),
            repo: None,
        }
    }

    pub(super) fn should_process_event(&mut self, event: &Event) -> bool {
        if event.need_rescan() {
            self.repo = None;
            return true;
        }
        if !Self::is_relevant_change(event) {
            return false;
        }

        // A rename may cross an ignore boundary. Either endpoint can require a sync.
        event.paths.iter().any(|path| {
            let Ok(relative) = path.strip_prefix(&self.root) else {
                return false;
            };
            if relative.components().any(|part| part.as_os_str() == ".git") {
                return false;
            }
            if self.repo.is_none() {
                self.repo = Repository::open(&self.root).ok();
            }
            let Some(repo) = &self.repo else {
                return false;
            };
            match repo.status_should_ignore(relative) {
                Ok(false) => true,
                // Ignore rules do not apply to files already tracked in the index.
                Ok(true) => repo
                    .index()
                    .and_then(|mut index| {
                        index.read(false)?;
                        Ok(index.get_path(relative, 0).is_some())
                    })
                    .unwrap_or(true),
                Err(error) => {
                    debug!(%error, "Could not check ignore rules");
                    true
                }
            }
        })
    }

    pub(super) fn is_relevant_change(event: &Event) -> bool {
        event.need_rescan()
            || matches!(
                event.kind,
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{ModifyKind, RenameMode};

    #[test]
    fn rename_checks_both_paths_and_refreshes_ignore_rules() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Repository::init(&root).unwrap();
        let mut filter = EventFilter::new(root.clone());
        let rename = |a: &str, b: &str| {
            Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
                .add_path(root.join(a))
                .add_path(root.join(b))
        };
        assert!(
            !filter.should_process_event(&Event::new(EventKind::Other).add_path(root.join("file")))
        );
        assert!(filter.repo.is_none());
        std::fs::write(root.join(".gitignore"), "*.tmp\n").unwrap();
        assert!(!filter.should_process_event(&rename("a.tmp", "b.tmp")));
        assert!(filter.should_process_event(&rename("a.tmp", "file")));
        assert!(filter.should_process_event(&rename("file", "b.tmp")));
        std::fs::write(root.join(".gitignore"), "*.tmp\nfile\n").unwrap();
        assert!(!filter.should_process_event(&rename("file", "b.tmp")));
    }
}

#[cfg(test)]
#[test]
fn rescan_without_paths_triggers_sync() {
    let mut filter = EventFilter::new(PathBuf::from("."));
    assert!(filter
        .should_process_event(&Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan)));
}
