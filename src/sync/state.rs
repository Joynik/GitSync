use super::*;

impl RepositorySynchronizer {
    /// Get the current repository state
    pub fn get_repository_state(&self) -> Result<RepositoryState> {
        let state = self.operation_state()?;
        if state != RepositoryState::Clean {
            return Ok(state);
        }
        let mut options = StatusOptions::new();
        options.include_untracked(true);
        if self.repo.statuses(Some(&mut options))?.is_empty() {
            Ok(RepositoryState::Clean)
        } else {
            Ok(RepositoryState::Dirty)
        }
    }

    // Sync only needs to rule out pending operations before fetching.
    pub(super) fn operation_state(&self) -> Result<RepositoryState> {
        // Check if HEAD is detached
        match self.repo.head_detached() {
            Ok(true) => return Ok(RepositoryState::DetachedHead),
            Ok(false) => {}
            // Unborn branches are valid in bootstrap flows.
            Err(e) if e.code() == git2::ErrorCode::UnbornBranch => {}
            Err(e) => return Err(e.into()),
        }

        // Check for various in-progress operations
        let state = self.repo.state();
        match state {
            git2::RepositoryState::Clean => Ok(RepositoryState::Clean),
            git2::RepositoryState::Merge => Ok(RepositoryState::Merging),
            git2::RepositoryState::Rebase
            | git2::RepositoryState::RebaseInteractive
            | git2::RepositoryState::RebaseMerge => Ok(RepositoryState::Rebasing),
            git2::RepositoryState::CherryPick | git2::RepositoryState::CherryPickSequence => {
                Ok(RepositoryState::CherryPicking)
            }
            git2::RepositoryState::Revert | git2::RepositoryState::RevertSequence => {
                Ok(RepositoryState::Reverting)
            }
            git2::RepositoryState::Bisect => Ok(RepositoryState::Bisecting),
            git2::RepositoryState::ApplyMailbox | git2::RepositoryState::ApplyMailboxOrRebase => {
                Ok(RepositoryState::ApplyingPatches)
            }
        }
    }

    /// Check if there are local changes that need to be committed
    pub fn has_local_changes(&self) -> Result<bool> {
        let mut status_opts = StatusOptions::new();
        status_opts.include_untracked(self.config.sync_new_files);

        let statuses = self.repo.statuses(Some(&mut status_opts))?;

        for entry in statuses.iter() {
            let status = entry.status();
            let tracked_or_staged_changes = Status::WT_MODIFIED
                | Status::WT_DELETED
                | Status::WT_RENAMED
                | Status::WT_TYPECHANGE
                | Status::INDEX_MODIFIED
                | Status::INDEX_DELETED
                | Status::INDEX_RENAMED
                | Status::INDEX_TYPECHANGE
                | Status::INDEX_NEW;

            if self.config.sync_new_files {
                // Check for any changes including new files
                if status.intersects(tracked_or_staged_changes | Status::WT_NEW) {
                    return Ok(true);
                }
            } else {
                // Only check for modifications to tracked files
                if status.intersects(tracked_or_staged_changes) {
                    return Ok(true);
                }
            }
        }

        Ok(false)
    }

    /// Check if there are unhandled file states that should prevent sync
    pub fn check_unhandled_files(&self) -> Result<Option<UnhandledFileState>> {
        let index = self.repo.index()?;
        if let Some(conflict) = index.conflicts()?.next() {
            let conflict = conflict?;
            let entry = conflict.our.or(conflict.their).or(conflict.ancestor);
            let path = entry
                .map(|entry| String::from_utf8_lossy(&entry.path).into_owned())
                .unwrap_or_else(|| "<unknown>".into());
            return Ok(Some(UnhandledFileState::Conflicted { path }));
        }

        Ok(None)
    }

    /// Get the current branch name
    pub fn get_current_branch(&self) -> Result<String> {
        let head = match self.repo.head() {
            Ok(head) => head,
            Err(e) if e.code() == git2::ErrorCode::UnbornBranch => {
                if let Some(branch) = self.unborn_head_branch_name()? {
                    return Ok(branch);
                }
                if !self.config.branch_name.is_empty() {
                    return Ok(self.config.branch_name.clone());
                }
                return Err(SyncError::Other(
                    "Repository HEAD is unborn and branch name could not be determined".to_string(),
                ));
            }
            Err(e) => return Err(e.into()),
        };

        if !head.is_branch() {
            return Err(SyncError::DetachedHead);
        }

        let branch_name = head
            .shorthand()
            .map_err(|_| SyncError::Other("Could not get branch name".to_string()))?;

        Ok(branch_name.to_string())
    }

    pub(super) fn remote_branch(
        &self,
        branch: &str,
    ) -> std::result::Result<git2::Branch<'_>, git2::Error> {
        self.repo.find_branch(
            &format!("{}/{}", self.config.remote_name, branch),
            BranchType::Remote,
        )
    }

    /// Compare against the same remote and branch used by fetch and push.
    pub fn get_sync_state(&self) -> Result<SyncState> {
        if self.is_head_unborn()? {
            return Ok(SyncState::NoUpstream);
        }
        let branch_name = self.get_current_branch()?;
        let local_branch = self.repo.find_branch(&branch_name, BranchType::Local)?;
        let upstream = match self.remote_branch(&branch_name) {
            Ok(branch) => branch,
            Err(e) if e.code() == git2::ErrorCode::NotFound => return Ok(SyncState::NoUpstream),
            Err(e) => return Err(e.into()),
        };

        // Get the OIDs for comparison
        let local_oid = local_branch
            .get()
            .target()
            .ok_or_else(|| SyncError::Other("Could not get local branch OID".to_string()))?;
        let upstream_oid = upstream
            .get()
            .target()
            .ok_or_else(|| SyncError::Other("Could not get upstream branch OID".to_string()))?;

        // If they're the same, we're in sync
        if local_oid == upstream_oid {
            return Ok(SyncState::Equal);
        }

        // Count commits ahead and behind
        let (ahead, behind) = self.repo.graph_ahead_behind(local_oid, upstream_oid)?;

        match (ahead, behind) {
            (0, 0) => Ok(SyncState::Equal),
            (a, 0) if a > 0 => Ok(SyncState::Ahead(a)),
            (0, b) if b > 0 => Ok(SyncState::Behind(b)),
            (a, b) if a > 0 && b > 0 => Ok(SyncState::Diverged {
                ahead: a,
                behind: b,
            }),
            _ => Ok(SyncState::Equal),
        }
    }

    /// Returns true when HEAD points at an unborn branch (no commit yet).
    pub(super) fn is_head_unborn(&self) -> Result<bool> {
        match self.repo.head() {
            Ok(head) => match head.peel_to_commit() {
                Ok(_) => Ok(false),
                Err(e) if e.code() == git2::ErrorCode::UnbornBranch => Ok(true),
                Err(e) => Err(e.into()),
            },
            Err(e) if e.code() == git2::ErrorCode::UnbornBranch => Ok(true),
            Err(e) => Err(e.into()),
        }
    }

    fn unborn_head_branch_name(&self) -> Result<Option<String>> {
        let head_path = self.repo.path().join("HEAD");
        let head_contents = fs::read_to_string(head_path)?;
        Ok(head_contents
            .trim()
            .strip_prefix("ref: refs/heads/")
            .map(|s| s.to_string()))
    }
}
