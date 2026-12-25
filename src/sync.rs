mod commit;
pub mod history;
mod inspect;
mod plan;
pub use plan::ChangeSummary;
mod merge;
mod recovery;
mod state;
mod transport;

enum RebaseOutcome {
    Rebased,
    FallbackPublished,
}

use crate::command::CommandTimeout;
use crate::error::{Result, SyncError};
use git2::{BranchType, MergeOptions, Oid, Repository, StatusOptions};
use jiff::ZonedDateTime;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{debug, error, info, warn};

pub use transport::{CommandGitTransport, CommitOutcome, GitTransport};

/// Prefix for fallback branches created by git-sync
pub const FALLBACK_BRANCH_PREFIX: &str = "git-sync/";

/// Configuration for the synchronizer
#[derive(Debug, Clone, PartialEq)]
pub struct SyncConfig {
    /// Whether to sync new/untracked files
    pub sync_new_files: bool,

    /// Whether to skip git hooks when committing
    pub skip_hooks: bool,

    /// Custom commit message (can include {hostname} and {timestamp} placeholders)
    pub commit_message: Option<String>,

    /// Remote name to sync with (e.g., "origin")
    pub remote_name: String,

    /// Branch name to sync (current working branch)
    pub branch_name: String,

    /// When true, create a fallback branch on merge conflicts instead of failing
    pub conflict_branch: bool,

    /// The target branch we want to track (used for returning from fallback)
    /// If None, defaults to the repository's default branch
    pub target_branch: Option<String>,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            sync_new_files: true, // Default to syncing untracked files
            skip_hooks: false,
            commit_message: None,
            remote_name: "origin".to_string(),
            branch_name: "main".to_string(),
            conflict_branch: false,
            target_branch: None,
        }
    }
}

/// Repository state that might prevent syncing
#[derive(Debug, Clone, PartialEq)]
pub enum RepositoryState {
    /// Repository is clean and ready
    Clean,

    /// Repository has uncommitted changes
    Dirty,

    /// Repository is in the middle of a rebase
    Rebasing,

    /// Repository is in the middle of a merge
    Merging,

    /// Repository is cherry-picking
    CherryPicking,

    /// Repository is bisecting
    Bisecting,

    /// Repository is applying patches (git am)
    ApplyingPatches,

    /// Repository is in the middle of a revert
    Reverting,

    /// HEAD is detached
    DetachedHead,
}

/// Sync state relative to remote
#[derive(Debug, Clone, PartialEq)]
pub enum SyncState {
    /// Local and remote are equal
    Equal,

    /// Local is ahead of remote
    Ahead(usize),

    /// Local is behind remote
    Behind(usize),

    /// Local and remote have diverged
    Diverged { ahead: usize, behind: usize },

    /// No upstream branch
    NoUpstream,
}

/// Unhandled file state that prevents sync
#[derive(Debug, Clone, PartialEq)]
pub enum UnhandledFileState {
    /// File has merge conflicts
    Conflicted { path: String },
}

/// State for tracking fallback branch return attempts (in-memory only)
#[derive(Debug, Clone, Default)]
pub struct FallbackState {
    /// The OID of the target branch when we last checked if return was possible
    /// Used to avoid redundant merge checks when target hasn't moved
    pub last_checked_target_oid: Option<Oid>,
}

/// Main synchronizer struct
pub struct RepositorySynchronizer {
    repo: Repository,
    config: SyncConfig,
    _repo_path: PathBuf,
    policy: crate::config::Safety,
    changes: std::cell::Cell<ChangeSummary>,
    exchange: std::cell::Cell<Option<(usize, usize)>>,
    pub(crate) failed_return: Option<(Oid, Oid)>,
    transport: Arc<dyn GitTransport>,
}

impl RepositorySynchronizer {
    /// Create a new synchronizer for the given repository path
    pub fn new(repo_path: impl AsRef<Path>, config: SyncConfig) -> Result<Self> {
        Self::new_with_transport(repo_path, config, Arc::new(CommandGitTransport))
    }

    /// Create a new synchronizer with explicit git transport implementation
    pub fn new_with_transport(
        repo_path: impl AsRef<Path>,
        config: SyncConfig,
        transport: Arc<dyn GitTransport>,
    ) -> Result<Self> {
        let repo_path = repo_path.as_ref().to_path_buf();
        let repo = Repository::open(&repo_path).map_err(|_| SyncError::NotARepository {
            path: repo_path.display().to_string(),
        })?;

        Ok(Self {
            repo,
            config,
            _repo_path: repo_path,
            policy: Default::default(),
            changes: Default::default(),
            exchange: Default::default(),
            failed_return: None,
            transport,
        })
    }

    /// Create a new synchronizer with auto-detected branch name
    pub fn new_with_detected_branch(
        repo_path: impl AsRef<Path>,
        config: SyncConfig,
    ) -> Result<Self> {
        Self::new_with_detected_branch_and_transport(
            repo_path,
            config,
            Arc::new(CommandGitTransport),
        )
    }

    /// Create a new synchronizer with auto-detected branch and explicit git transport
    pub fn new_with_detected_branch_and_transport(
        repo_path: impl AsRef<Path>,
        config: SyncConfig,
        transport: Arc<dyn GitTransport>,
    ) -> Result<Self> {
        let mut sync = Self::new_with_transport(repo_path, config, transport)?;
        if let Ok(head) = sync.repo.head() {
            if head.is_branch() {
                if let Ok(branch_name) = head.shorthand() {
                    sync.config.branch_name = branch_name.to_string();
                }
            }
        }
        Ok(sync)
    }

    /// Fetch a specific branch from remote
    pub fn fetch_branch(&self, branch: &str) -> Result<()> {
        info!(
            "Fetching branch {} from remote: {}",
            branch, self.config.remote_name
        );

        if let Err(e) =
            self.transport
                .fetch_branch(&self._repo_path, &self.config.remote_name, branch)
        {
            if !e.is_cancelled() {
                error!("Git fetch failed: {}", e);
            }
            return Err(e);
        }

        info!(
            "Fetch completed successfully for branch {} from remote: {}",
            branch, self.config.remote_name
        );
        Ok(())
    }

    /// Fetch from remote
    pub fn fetch(&self) -> Result<()> {
        let current_branch = self.get_current_branch()?;
        if self.config.conflict_branch && current_branch.starts_with(FALLBACK_BRANCH_PREFIX) {
            self.fetch_fallback(&current_branch)?;
            let target = self.get_target_branch()?;
            if target != current_branch {
                // Never return to a stale target after a failed fetch.
                self.fetch_branch(&target)?;
            }
        } else {
            self.fetch_branch(&current_branch)?;
        }

        Ok(())
    }

    /// Push to remote
    pub fn push(&self) -> Result<()> {
        info!("Pushing to remote: {}", self.config.remote_name);

        let current_branch = self.get_current_branch()?;
        self.validate_publication(&current_branch)?;
        let refspec = format!("refs/heads/{current_branch}:refs/heads/{current_branch}");
        self.transport
            .push_refspec(&self._repo_path, &self.config.remote_name, &refspec)?;

        info!(
            "Push completed successfully to remote: {}",
            self.config.remote_name
        );
        Ok(())
    }

    /// Main sync operation
    pub fn sync(&mut self, check_only: bool) -> Result<()> {
        info!("Starting sync operation (check_only: {})", check_only);

        // Check repository state
        let repo_state = self.operation_state()?;
        match repo_state {
            RepositoryState::Clean | RepositoryState::Dirty => {
                // These states are OK to continue
            }
            RepositoryState::DetachedHead => {
                return Err(SyncError::DetachedHead);
            }
            _ => {
                return Err(SyncError::UnsafeRepositoryState {
                    state: format!("{:?}", repo_state),
                });
            }
        }

        // Check for unhandled files
        if let Some(unhandled) = self.check_unhandled_files()? {
            let reason = match unhandled {
                UnhandledFileState::Conflicted { path } => format!("Conflicted file: {}", path),
            };
            return Err(SyncError::ManualInterventionRequired { reason });
        }

        // If we're only checking, we're done
        if check_only {
            self.check_remote()?;
            self.plan()?.validate(&self.policy)?;
            info!("Check passed, sync can proceed");
            return Ok(());
        }

        let branch = self.get_current_branch()?;
        let unborn = self.is_head_unborn()?;
        let key = Self::pending_key(&branch);
        let pending = self
            .repo
            .config()?
            .get_string(&key)
            .is_ok_and(|remote| remote == self.config.remote_name);
        if unborn || (pending && !self.is_on_fallback_branch()?) {
            match self.fetch_branch(&branch) {
                Ok(()) if unborn => {
                    return Err(SyncError::ManualInterventionRequired {
                        reason: "Remote branch has history. Clone it into an empty folder.".into(),
                    })
                }
                Ok(()) => self.repo.config()?.remove(&key)?,
                Err(SyncError::RemoteBranchNotFound { .. }) if matches!(self.remote_branch(&branch),Err(e) if e.code()==git2::ErrorCode::NotFound) =>
                {
                    if unborn {
                        self.repo
                            .config()?
                            .set_str(&key, &self.config.remote_name)?;
                        self.auto_commit()?;
                        if self.is_head_unborn()? {
                            self.repo.config()?.remove(&key)?;
                            return Ok(());
                        }
                    }
                    self.exchange.set(Some((1, 0)));
                    self.publish_pending(&branch)?;
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        } else {
            if let Err(error) = self.fetch() {
                return self.offline(error);
            }
        }

        // Save edits on their original branch before attempting any checkout.
        if self.commit_changes()? {
            self.failed_return = None;
        }

        // If we're on a fallback branch and conflict_branch is enabled,
        // try to return to the target branch
        if self.config.conflict_branch
            && self.is_on_fallback_branch()?
            && self.try_return_to_target()?
        {
            // Successfully returned to target, update branch name for sync state check
            info!("Returned to target branch, continuing with normal sync");
        }

        // Get sync state and handle accordingly
        let sync_state = self.get_sync_state()?;
        match sync_state {
            SyncState::Equal => {
                info!("Already in sync");
            }
            SyncState::Ahead(_) => {
                info!("Local is ahead, pushing");
                self.push()?;
            }
            SyncState::Behind(_) => {
                info!("Local is behind, fast-forwarding");
                self.fast_forward_merge()?;
            }
            SyncState::Diverged { .. } => {
                info!("Branches have diverged, rebasing");
                if matches!(self.rebase_current()?, RebaseOutcome::Rebased) {
                    self.push()?;
                }
            }
            SyncState::NoUpstream => {
                // If we're on a fallback branch that doesn't have upstream yet, push it
                if self.is_on_fallback_branch()? {
                    info!("Fallback branch has no upstream, pushing");
                    let branch = self.get_current_branch()?;
                    self.push_branch(&branch)?;
                } else {
                    let branch = self
                        .get_current_branch()
                        .unwrap_or_else(|_| "<unknown>".into());
                    return Err(SyncError::NoRemoteConfigured { branch });
                }
            }
        }

        // Verify we're in sync (skip for fallback branches that may not have upstream yet)
        let mut final_state = self.get_sync_state()?;
        if matches!(final_state, SyncState::Ahead(_) | SyncState::NoUpstream) {
            // A narrow remote.fetch mapping can leave the tracking ref stale after push.
            self.fetch_branch(&self.get_current_branch()?)?;
            final_state = self.get_sync_state()?;
        }
        if final_state != SyncState::Equal {
            warn!(
                "Sync completed but repository is not in sync: {:?}",
                final_state
            );
            return Err(SyncError::Other(
                "Sync completed but repository is not in sync".to_string(),
            ));
        }

        info!("Sync completed successfully");
        Ok(())
    }
}
