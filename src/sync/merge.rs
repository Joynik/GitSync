use super::*;

impl RepositorySynchronizer {
    /// Perform a fast-forward merge
    pub fn fast_forward_merge(&self) -> Result<()> {
        info!("Performing fast-forward merge");

        let branch_name = self.get_current_branch()?;
        let upstream = self.remote_branch(&branch_name)?;

        let upstream_oid = upstream
            .get()
            .target()
            .ok_or_else(|| SyncError::Other("Could not get upstream OID".to_string()))?;

        // Update the working tree and index *before* moving the branch ref. If the
        // checkout fails partway (ENOSPC, permissions, ...) the ref must stay where it
        // was; otherwise the next cycle sees the stale tree as local changes and
        // auto-commits a revert of everything upstream added.
        let object = self.repo.find_object(upstream_oid, None)?;
        let mut checkout_builder = git2::build::CheckoutBuilder::new();
        checkout_builder.safe().overwrite_ignored(false);
        self.repo
            .checkout_tree(&object, Some(&mut checkout_builder))?;

        // Fast-forward by moving the reference
        let mut reference = self.repo.head()?;
        reference.set_target(upstream_oid, "fast-forward merge")?;

        // Update HEAD to point to the new commit
        self.repo.set_head(&format!("refs/heads/{}", branch_name))?;

        info!("Fast-forward merge completed - working tree updated");
        Ok(())
    }

    /// Perform a rebase
    pub fn rebase(&self) -> Result<()> {
        self.rebase_current().map(|_| ())
    }

    pub(super) fn rebase_current(&self) -> Result<RebaseOutcome> {
        info!("Performing rebase");

        let branch_name = self.get_current_branch()?;
        let local_branch = self.repo.find_branch(&branch_name, BranchType::Local)?;
        let upstream = self.remote_branch(&branch_name)?;

        let upstream_commit = upstream.get().peel_to_commit()?;
        let local_commit = local_branch.get().peel_to_commit()?;

        // Find merge base
        let merge_base = self
            .repo
            .merge_base(local_commit.id(), upstream_commit.id())?;
        let _merge_base_commit = self.repo.find_commit(merge_base)?;

        // Create signature
        let sig = self.repo.signature()?;

        // Get annotated commits from references
        let local_annotated = self
            .repo
            .reference_to_annotated_commit(local_branch.get())?;
        let upstream_annotated = self.repo.reference_to_annotated_commit(upstream.get())?;

        // Start rebase
        let mut rebase = self.repo.rebase(
            Some(&local_annotated),
            Some(&upstream_annotated),
            None,
            None,
        )?;

        if !self.apply_rebase(&mut rebase, &sig)? {
            warn!("Conflicts detected during rebase");

            // If conflict_branch is enabled, create a fallback branch
            if self.config.conflict_branch {
                self.handle_conflict_with_fallback()?;
                return Ok(RebaseOutcome::FallbackPublished);
            }

            return Err(SyncError::ManualInterventionRequired {
                reason: "Rebase conflicts detected. Please resolve manually.".to_string(),
            });
        }

        // Finish the rebase
        rebase.finish(Some(&sig))?;

        info!("Rebase completed successfully - working tree updated");
        Ok(RebaseOutcome::Rebased)
    }

    /// Apply every operation of an in-progress rebase, skipping commits whose
    /// changes are already upstream. Returns `Ok(false)` on conflicts. On
    /// conflicts or errors the rebase is aborted, so it is never left in
    /// progress with a detached HEAD.
    fn apply_rebase(
        &self,
        rebase: &mut git2::Rebase<'_>,
        sig: &git2::Signature<'_>,
    ) -> Result<bool> {
        let result = (|| -> Result<bool> {
            while let Some(operation) = rebase.next() {
                let operation = operation?;

                if self.repo.index()?.has_conflicts() {
                    return Ok(false);
                }

                match rebase.commit(None, sig, None) {
                    Ok(_) => {}
                    Err(e) if e.code() == git2::ErrorCode::Applied => {
                        info!(
                            "Skipping commit {} during rebase: already applied upstream",
                            operation.id()
                        );
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(true)
        })();

        if !matches!(result, Ok(true)) {
            if let Err(e) = rebase.abort() {
                warn!("Failed to abort rebase: {}", e);
            }
        }
        result
    }

    // Git's three-way merge can overwrite ignored files even with --no-overwrite-ignore.
    // Check incoming additions and any file blocking their parent directories.
    fn check_incoming_paths(&self) -> Result<()> {
        let local = self.repo.head()?.peel_to_tree()?;
        let remote = self.remote_branch("main")?.get().peel_to_tree()?;
        let diff = self
            .repo
            .diff_tree_to_tree(Some(&local), Some(&remote), None)?;
        for delta in diff.deltas().filter(|d| d.status() == git2::Delta::Added) {
            let path = delta
                .new_file()
                .path()
                .ok_or_else(|| SyncError::Other("Cannot determine incoming file path".into()))?;
            let mut part = PathBuf::new();
            for component in path.components() {
                part.push(component);
                match fs::symlink_metadata(self._repo_path.join(&part)) {
                    Ok(meta) if part != path && meta.is_dir() => continue,
                    Ok(_) if local.get_path(&part).is_ok() && part != path => break,
                    Ok(_) => {
                        return Err(SyncError::ManualInterventionRequired {
                            reason: format!(
                                "Move the local file or directory '{}' before merging origin/main",
                                part.display()
                            ),
                        })
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }

    /// Synchronize a configured checkout without rebasing or creating fallback branches.
    pub(crate) fn sync_managed_main(&mut self, uri: &str) -> Result<()> {
        if self.repo.state() == git2::RepositoryState::Merge {
            if let Some(error) = self.managed_merge_conflict()? {
                return Err(error);
            }
            return Err(SyncError::ManualInterventionRequired {
                reason:
                    "Finish the pending merge with git commit, or cancel with git merge --abort"
                        .into(),
            });
        }
        if self.repo.state() != git2::RepositoryState::Clean || self.get_current_branch()? != "main"
        {
            return Err(SyncError::ManualInterventionRequired {
                reason: "Run git status, finish any pending Git operation, and switch to main"
                    .into(),
            });
        }

        if self.repo.index()?.has_conflicts() {
            return Err(SyncError::ManualInterventionRequired {
                reason: "Run git status and resolve the unmerged files before synchronizing".into(),
            });
        }

        crate::provision::verify_origin(&self._repo_path, uri).map_err(|error| {
            SyncError::remote_check(
                error,
                "origin no longer matches the TOML address. Check git remote -v".into(),
            )
        })?;
        let config = self.repo.config()?;
        if config.get_string("branch.main.remote").as_deref().ok() != Some("origin")
            || config.get_string("branch.main.merge").as_deref().ok() != Some("refs/heads/main")
        {
            return Err(SyncError::ManualInterventionRequired {
                reason: "main no longer tracks origin/main. Check git branch -vv".into(),
            });
        }

        let upstream_exists = match self
            .transport
            .fetch_branch(&self._repo_path, "origin", "main")
        {
            Ok(()) => true,
            Err(SyncError::RemoteBranchNotFound { .. })
                if self
                    .repo
                    .find_reference("refs/remotes/origin/main")
                    .is_err() =>
            {
                false
            }
            Err(error) => return Err(error),
        };
        if upstream_exists && self.is_head_unborn()? {
            return Err(SyncError::ManualInterventionRequired {
                reason: "Local main has no commits but origin/main has history. Clone into an empty folder".into(),
            });
        }
        if self.has_local_changes()? {
            self.auto_commit()?;
        }
        if !upstream_exists {
            if !self.is_head_unborn()? {
                self.push_branch("main")?;
            }
            return Ok(());
        }
        match self.get_sync_state()? {
            SyncState::Equal => Ok(()),
            SyncState::Ahead(_) => self.push(),
            SyncState::Behind(_) | SyncState::Diverged { .. } => {
                self.check_incoming_paths()?;
                let mut command = std::process::Command::new("git");
                command.current_dir(&self._repo_path);
                let has_identity = std::process::Command::new("git")
                    .args(["var", "GIT_COMMITTER_IDENT"])
                    .current_dir(&self._repo_path)
                    .bounded_output()?
                    .status
                    .success();
                if !has_identity {
                    let (name, email) = CommandGitTransport::fallback_commit_identity();
                    command.args([
                        "-c",
                        &format!("user.name={name}"),
                        "-c",
                        &format!("user.email={email}"),
                    ]);
                }
                let output = command
                    .args([
                        "merge",
                        "--ff",
                        "--no-edit",
                        "--no-overwrite-ignore",
                        "origin/main",
                    ])
                    .bounded_output()?;
                if output.status.success() {
                    self.push()
                } else {
                    match self.managed_merge_conflict()? {
                        Some(error) => Err(error),
                        None => Err(SyncError::ManualInterventionRequired {
                            reason: "Git could not merge origin/main. Run git status and git merge origin/main to inspect the failure".into(),
                        }),
                    }
                }
            }
            SyncState::NoUpstream => Err(SyncError::NoRemoteConfigured {
                branch: "main".into(),
            }),
        }
    }

    fn managed_merge_conflict(&self) -> Result<Option<SyncError>> {
        let mut paths = std::collections::BTreeSet::new();
        let mut index = self.repo.index()?;
        index.read(true)?;
        for conflict in index.conflicts()? {
            let conflict = conflict?;
            for entry in [conflict.ancestor, conflict.our, conflict.their]
                .into_iter()
                .flatten()
            {
                paths.insert(String::from_utf8_lossy(&entry.path).into_owned());
            }
        }
        Ok((!paths.is_empty()).then(|| SyncError::MergeConflict {
            paths: paths.into_iter().collect(),
        }))
    }
}
