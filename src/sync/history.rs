//! Local, per-worktree history. Never persist remote URLs or raw command output.
use super::*;
use serde::{Deserialize, Serialize};
use std::time::Instant;
const HISTORY: &str = "gitsync-history.json";
const CAPACITY: usize = 100;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub time: i64,
    pub duration_ms: u64,
    pub branch: String,
    pub changes: ChangeSummary,
    pub incoming: usize,
    pub outgoing: usize,
    pub result: String,
    pub retry: usize,
}

#[derive(Default, Serialize, Deserialize)]
pub struct History {
    pub last_success: Option<i64>,
    pub entries: Vec<Entry>,
}

impl History {
    pub fn read(path: &Path) -> Result<Self> {
        let repo = Repository::open(path)?;
        Self::load(repo.path())
    }
    fn load(dir: &Path) -> Result<Self> {
        match fs::File::open(dir.join(HISTORY)) {
            Ok(file) => serde_json::from_reader(std::io::BufReader::new(file))
                .map_err(|e| SyncError::Other(format!("Invalid history: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }
    fn append(dir: &Path, mut entry: Entry) -> Result<()> {
        let lock = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("gitsync-history.lock"))?;
        lock.lock()?;
        let mut history = Self::load(dir)?;
        if let Some(last) = history.entries.first().filter(|last| last.result != "ok") {
            entry.retry = last.retry.saturating_add(1);
        }
        if entry.result == "ok" {
            history.last_success = Some(entry.time);
        }
        history.entries.insert(0, entry);
        history.entries.truncate(CAPACITY);
        let mut out = tempfile::NamedTempFile::new_in(dir)?;
        let data = serde_json::to_vec(&history).map_err(|e| SyncError::Other(e.to_string()))?;
        std::io::Write::write_all(&mut out, &data)?;
        out.persist(dir.join(HISTORY)).map_err(|e| e.error)?;
        Ok(())
    }
}

impl RepositorySynchronizer {
    pub fn sync_recorded(&mut self, managed_uri: Option<&str>) -> Result<()> {
        self.changes.set(ChangeSummary::default());
        self.exchange.set(None);
        let started = Instant::now();
        let result = match managed_uri {
            Some(uri) => self.sync_managed_main(uri),
            None => self.sync(false),
        };
        let status = match &result {
            Ok(()) => "ok",
            Err(e) if e.is_cancelled() => "cancelled",
            Err(SyncError::MergeConflict { .. }) => "conflict",
            Err(SyncError::ManualInterventionRequired { .. }) => "manual intervention",
            Err(SyncError::AuthenticationFailed { .. }) => "authentication failed",
            Err(SyncError::HookRejected { .. }) => "hook rejected",
            Err(SyncError::NetworkError(_)) => "network failure",
            Err(SyncError::RemoteBranchNotFound { .. }) => "remote branch missing",
            Err(SyncError::GitCommandFailed { .. }) => "Git command failed",
            Err(_) => "failed",
        };
        let (outgoing, incoming) = self.exchange.get().unwrap_or_default();
        let entry = Entry {
            time: jiff::Timestamp::now().as_second(),
            duration_ms: started.elapsed().as_millis() as u64,
            branch: self
                .get_current_branch()
                .unwrap_or_else(|_| "detached".into()),
            changes: self.changes.get(),
            incoming,
            outgoing,
            result: status.into(),
            retry: 0,
        };
        if let Err(e) = History::append(self.repo.path(), entry) {
            warn!(%e,"Cannot save sync history");
        }
        result
    }
}
