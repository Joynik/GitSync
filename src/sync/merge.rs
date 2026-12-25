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

        let local_oid = self.repo.head()?.peel_to_commit()?.id();
        self.validate_committed(&self.repo, upstream_oid, local_oid)?;
        self.install_tip(&branch_name, local_oid, upstream_oid)?;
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

        self.validate_committed(&self.repo, upstream_commit.id(), local_commit.id())?;
        let Some(destination) = self.replay_commits(local_commit.id(), upstream_commit.id())?
        else {
            if self.config.conflict_branch {
                self.handle_conflict_with_fallback()?;
                return Ok(RebaseOutcome::FallbackPublished);
            }
            return Err(SyncError::ManualInterventionRequired {
                reason: "Rebase conflicts detected. Please resolve manually.".into(),
            });
        };
        self.install_tip(&branch_name, local_commit.id(), destination)?;
        Ok(RebaseOutcome::Rebased)
    }

    // Validate the original tip under the branch lock before touching the worktree.
    fn install_tip(&self, branch: &str, previous: Oid, destination: Oid) -> Result<()> {
        let name = format!("refs/heads/{branch}");
        let mut transaction = self.repo.transaction()?;
        transaction.lock_ref(&name)?;
        transaction.lock_ref("HEAD")?;
        if self.get_current_branch()? != branch || self.repo.refname_to_id(&name)? != previous {
            return Err(SyncError::Other("Branch changed during sync".into()));
        }
        transaction.set_target(&name, destination, None, "git-sync: update branch")?;
        let mut checkout = git2::build::CheckoutBuilder::new();
        checkout.safe().overwrite_ignored(false);
        let target = self.repo.find_object(destination, None)?;
        self.repo.checkout_tree(&target, Some(&mut checkout))?;
        if let Err(error) = transaction.commit() {
            self.restore_tree(destination, previous)?;
            return Err(error.into());
        }
        Ok(())
    }

    pub(super) fn restore_tree(&self, destination: Oid, previous: Oid) -> Result<()> {
        let rollback = crate::command::cleanup_output(
            std::process::Command::new("git")
                .current_dir(&self._repo_path)
                .args([
                    "read-tree",
                    "-m",
                    "-u",
                    &destination.to_string(),
                    &previous.to_string(),
                ]),
        )?;
        if !rollback.status.success() {
            return Err(SyncError::ManualInterventionRequired {
                reason: "Failed to restore the checkout. Check git status.".into(),
            });
        }
        Ok(())
    }

    // Git's three-way merge can overwrite ignored files even with --no-overwrite-ignore.
    // Check incoming additions and any file blocking their parent directories.
    fn check_incoming_paths(&self) -> Result<()> {
        let local = self.repo.head()?.peel_to_commit()?;
        let remote = self.remote_branch("main")?.get().peel_to_commit()?;
        self.validate_committed(&self.repo, remote.id(), local.id())?;
        let (local, remote) = (local.tree()?, remote.tree()?);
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
            Err(error) => return self.offline(error),
        };
        if upstream_exists && self.is_head_unborn()? {
            return Err(SyncError::ManualInterventionRequired {
                reason: "Local main has no commits but origin/main has history. Clone into an empty folder".into(),
            });
        }
        self.commit_changes()?;
        if !upstream_exists {
            if !self.is_head_unborn()? {
                self.exchange.set(Some((1, 0)));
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
                    match self.get_sync_state()? {
                        SyncState::Equal => Ok(()),
                        SyncState::Ahead(_) => self.push(),
                        _ => Err(SyncError::Other(
                            "Unexpected branch state after merge".into(),
                        )),
                    }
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
