use super::*;

impl RepositorySynchronizer {
    /// Detect the repository's default branch
    pub fn detect_default_branch(&self) -> Result<String> {
        let remote = &self.config.remote_name;
        if let Ok(reference) = self
            .repo
            .find_reference(&format!("refs/remotes/{remote}/HEAD"))
        {
            if let Some(name) = reference
                .symbolic_target()?
                .and_then(|name| name.strip_prefix(&format!("refs/remotes/{remote}/")))
            {
                return Ok(name.to_string());
            }
        }
        for branch in ["main", "master"] {
            if self.remote_branch(branch).is_ok() {
                return Ok(branch.to_string());
            }
        }
        for branch in ["main", "master"] {
            if self.repo.find_branch(branch, BranchType::Local).is_ok() {
                return Ok(branch.to_string());
            }
        }

        // Last resort: use current branch
        self.get_current_branch()
    }

    /// Get the target branch (the branch we want to be on)
    pub fn get_target_branch(&self) -> Result<String> {
        if let Some(ref target) = self.config.target_branch {
            if !target.is_empty() {
                return Ok(target.clone());
            }
        }
        self.detect_default_branch()
    }

    /// Check if we're currently on a fallback branch
    pub fn is_on_fallback_branch(&self) -> Result<bool> {
        let current = self.get_current_branch()?;
        Ok(current.starts_with(FALLBACK_BRANCH_PREFIX))
    }

    /// Generate a fallback branch name
    fn generate_fallback_branch_name() -> String {
        let hostname = hostname::get()
            .map(|h| h.to_string_lossy().to_string())
            .unwrap_or_else(|_| "unknown".to_string());
        let timestamp = ZonedDateTime::now().strftime("%Y-%m-%d-%H%M%S");
        format!("{}{}-{}", FALLBACK_BRANCH_PREFIX, hostname, timestamp)
    }

    /// Create and switch to a fallback branch
    pub fn create_fallback_branch(&self) -> Result<String> {
        let branch_name = Self::generate_fallback_branch_name();
        info!("Creating fallback branch: {}", branch_name);

        // Get current HEAD commit
        let head_commit = self.repo.head()?.peel_to_commit()?;

        // Reserve the name before writing any configuration for it. A collision
        // must not remove another branch's pending publication.
        let mut branch = self
            .repo
            .branch(&branch_name, &head_commit, false)?
            .into_reference();
        let key = Self::pending_key(&branch_name);
        let refname = format!("refs/heads/{branch_name}");
        let prepare = (|| -> Result<()> {
            let mut config = self.repo.config()?;
            config.set_str(&key, &self.config.remote_name)?;
            if let Err(error) = self.repo.set_head(&refname) {
                config.remove(&key)?;
                return Err(error.into());
            }
            Ok(())
        })();
        if let Err(error) = prepare {
            branch.delete()?;
            return Err(error);
        }

        info!("Switched to fallback branch: {}", branch_name);
        Ok(branch_name)
    }

    /// Push a branch to remote (used for fallback branches)
    pub fn push_branch(&self, branch_name: &str) -> Result<()> {
        info!("Pushing branch {} to remote", branch_name);

        self.transport.push_branch_upstream(
            &self._repo_path,
            &self.config.remote_name,
            branch_name,
        )?;

        info!("Successfully pushed branch {} to remote", branch_name);
        Ok(())
    }

    /// Check if merging target branch into current HEAD would succeed (in-memory, no working tree changes)
    pub fn can_merge_cleanly(&self, target_branch: &str) -> Result<bool> {
        // Get the target branch reference
        let target_ref = format!("refs/remotes/{}/{}", self.config.remote_name, target_branch);
        let target_reference = self.repo.find_reference(&target_ref).map_err(|e| {
            SyncError::Other(format!(
                "Failed to find target branch {}: {}",
                target_branch, e
            ))
        })?;
        let target_commit = target_reference.peel_to_commit()?;

        // Get current HEAD
        let head_commit = self.repo.head()?.peel_to_commit()?;

        // Check if we're already ancestors (fast-forward possible)
        if self
            .repo
            .graph_descendant_of(target_commit.id(), head_commit.id())?
        {
            debug!(
                "Target branch {} is descendant of current HEAD, clean merge possible",
                target_branch
            );
            return Ok(true);
        }

        // Perform in-memory merge to check for conflicts
        let merge_opts = MergeOptions::new();
        let index = self
            .repo
            .merge_commits(&head_commit, &target_commit, Some(&merge_opts))
            .map_err(|e| SyncError::Other(format!("Failed to perform merge check: {}", e)))?;

        let has_conflicts = index.has_conflicts();
        debug!("In-memory merge check: has_conflicts={}", has_conflicts);

        Ok(!has_conflicts)
    }

    /// Get the OID of the target branch on remote
    fn get_target_branch_oid(&self, target_branch: &str) -> Result<Oid> {
        let target_ref = format!("refs/remotes/{}/{}", self.config.remote_name, target_branch);
        let reference = self.repo.find_reference(&target_ref)?;
        reference
            .target()
            .ok_or_else(|| SyncError::Other("Target branch has no OID".to_string()))
    }

    /// Attempt to return to the target branch from a fallback branch
    pub fn try_return_to_target(&mut self) -> Result<bool> {
        if !self.is_on_fallback_branch()? {
            return Ok(false);
        }

        let target_branch = self.get_target_branch()?;
        info!(
            "On fallback branch, checking if we can return to {}",
            target_branch
        );

        // Get current target branch OID
        let target_oid = match self.get_target_branch_oid(&target_branch) {
            Ok(oid) => oid,
            Err(e) => {
                warn!("Could not find target branch {}: {}", target_branch, e);
                return Ok(false);
            }
        };

        let current_oid = self.repo.head()?.peel_to_commit()?.id();
        let tips = (current_oid, target_oid);
        if self.failed_return == Some(tips) {
            debug!("Both branch tips are unchanged, skipping merge check");
            return Ok(false);
        }

        if !self.can_merge_cleanly(&target_branch)? {
            info!(
                "Cannot cleanly merge {} into current branch, staying on fallback",
                target_branch
            );
            self.failed_return = Some(tips);
            return Ok(false);
        }

        info!(
            "Clean merge possible, returning to target branch {}",
            target_branch
        );

        // Get current branch commits that need to be rebased onto target
        let current_branch = self.get_current_branch()?;
        let (ahead, behind) = self.repo.graph_ahead_behind(current_oid, target_oid)?;

        // Checkout target branch
        let target_ref = format!("refs/heads/{}", target_branch);

        let local_target = match self.repo.find_reference(&target_ref) {
            Ok(local) => {
                let oid = local.peel_to_commit()?.id();
                // A conflict normally leaves the original tip on the fallback branch.
                if oid != target_oid
                    && oid != current_oid
                    && !self.repo.graph_descendant_of(target_oid, oid)?
                    && !self.repo.graph_descendant_of(current_oid, oid)?
                {
                    return Err(SyncError::ManualInterventionRequired {
                        reason: format!("Local {target_branch} has unpublished commits. Reconcile them before returning from {current_branch}"),
                    });
                }
                Some((local, oid))
            }
            Err(e) if e.code() == git2::ErrorCode::NotFound => None,
            Err(e) => return Err(e.into()),
        };

        // Replay before checkout so failed operations cannot strand HEAD on the target.
        let destination = if behind == 0 {
            current_oid
        } else if ahead > 0 {
            let Some(oid) = self.replay_fallback(current_oid, target_oid)? else {
                self.failed_return = Some(tips);
                return Ok(false);
            };
            oid
        } else {
            target_oid
        };
        // Lock HEAD before modifying the index, worktree or target reference.
        let mut head_update = self.repo.transaction()?;
        head_update.lock_ref("HEAD")?;
        head_update.set_symbolic_target(
            "HEAD",
            &target_ref,
            None,
            "git-sync: return to target branch",
        )?;
        let target_commit = self.repo.find_commit(destination)?;
        let mut checkout = git2::build::CheckoutBuilder::new();
        checkout.safe().overwrite_ignored(false);
        self.repo
            .checkout_tree(target_commit.as_object(), Some(&mut checkout))?;
        let previous = local_target.as_ref().map(|(_, oid)| *oid);
        let mut moved = false;
        let switch = (|| -> Result<()> {
            if let Some((mut local, oid)) = local_target {
                if oid != destination {
                    local.set_target(destination, "git-sync: return to target branch")?;
                    moved = true;
                }
            } else {
                self.repo.branch(&target_branch, &target_commit, false)?;
                moved = true;
            }
            head_update.commit()?;
            Ok(())
        })();
        if let Err(error) = switch {
            let restore_ref = if moved {
                self.restore_target(&target_ref, previous, destination)
            } else {
                Ok(())
            };
            let rollback = crate::command::cleanup_output(
                std::process::Command::new("git")
                    .current_dir(&self._repo_path)
                    .args([
                        "read-tree",
                        "-m",
                        "-u",
                        &destination.to_string(),
                        &current_oid.to_string(),
                    ]),
            )?;
            if !rollback.status.success() || restore_ref.is_err() {
                return Err(SyncError::ManualInterventionRequired {
                    reason: format!(
                        "Failed to restore {current_branch} after checkout error: {error}"
                    ),
                });
            }
            return Err(error);
        }

        // Clear fallback state
        self.failed_return = None;

        info!("Successfully returned to target branch {}", target_branch);
        Ok(true)
    }

    fn restore_target(&self, name: &str, previous: Option<Oid>, destination: Oid) -> Result<()> {
        let mut transaction = self.repo.transaction()?;
        transaction.lock_ref(name)?;
        if self.repo.find_reference(name)?.target() != Some(destination) {
            return Err(SyncError::Other(format!("{name} changed during rollback")));
        }
        match previous {
            Some(oid) => transaction.set_target(
                name,
                oid,
                None,
                "git-sync: restore target after failed switch",
            )?,
            None => transaction.remove(name)?,
        }
        transaction.commit()?;
        Ok(())
    }

    fn replay_fallback(&self, current: Oid, target: Oid) -> Result<Option<Oid>> {
        let signature = self.repo.signature()?;
        let branch = self.repo.find_annotated_commit(current)?;
        let upstream = self.repo.find_annotated_commit(target)?;
        let mut options = git2::RebaseOptions::new();
        options.inmemory(true);
        let mut rebase =
            self.repo
                .rebase(Some(&branch), Some(&upstream), None, Some(&mut options))?;
        let mut tip = target;
        while let Some(operation) = rebase.next() {
            operation?;
            if rebase.inmemory_index()?.has_conflicts() {
                return Ok(None);
            }
            match rebase.commit(None, &signature, None) {
                Ok(oid) => tip = oid,
                Err(error) if error.code() == git2::ErrorCode::Applied => (),
                Err(error) => return Err(error.into()),
            }
        }
        rebase.finish(Some(&signature))?;
        Ok(Some(tip))
    }

    pub(super) fn fetch_fallback(&self, branch: &str) -> Result<()> {
        let key = Self::pending_key(branch);
        let mut config = self.repo.config()?;
        let pending = config
            .get_string(&key)
            .is_ok_and(|name| name == self.config.remote_name);
        match self.fetch_branch(branch) {
            Ok(()) => {
                // An interrupted push may have reached the server before we saw its response.
                if pending {
                    config.remove(&key)?;
                }
                Ok(())
            }
            Err(SyncError::RemoteBranchNotFound { .. })
                if pending
                    && matches!(self.remote_branch(branch), Err(e) if e.code()==git2::ErrorCode::NotFound) =>
            {
                self.publish_fallback(branch)
            }
            Err(error) => Err(error),
        }
    }

    fn pending_key(branch: &str) -> String {
        format!("branch.{branch}.gitsyncPendingRemote")
    }

    fn publish_fallback(&self, branch: &str) -> Result<()> {
        let key = Self::pending_key(branch);
        let mut config = self.repo.config()?;
        self.push_branch(branch)?;
        config.remove(&key)?;
        Ok(())
    }

    /// Handle a rebase conflict by creating a fallback branch (when conflict_branch is enabled)
    pub(super) fn handle_conflict_with_fallback(&self) -> Result<()> {
        if !self.config.conflict_branch {
            return Err(SyncError::ManualInterventionRequired {
                reason: "Rebase conflicts detected. Please resolve manually.".to_string(),
            });
        }

        info!("Conflict detected with conflict_branch enabled, creating fallback branch");

        // Create fallback branch from current state
        let fallback_branch = self.create_fallback_branch()?;

        // Commit any uncommitted changes on the fallback branch
        if self.has_local_changes()? {
            self.auto_commit()?;
        }

        // Push the fallback branch
        self.publish_fallback(&fallback_branch)?;

        info!(
            "Switched to fallback branch {} due to conflicts. \
             Will automatically return to target branch when conflicts are resolved.",
            fallback_branch
        );

        Ok(())
    }
}
