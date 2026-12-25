use super::*;
use crate::config::Safety;
use std::process::Command;

#[derive(Debug, Default, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct ChangeSummary {
    pub added: usize,
    pub modified: usize,
    pub deleted: usize,
    pub excluded: usize,
}

#[derive(Default)]
pub(super) struct Plan {
    pub summary: ChangeSummary,
    pub paths: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub staged: bool,
    pub blocked: Option<String>,
    tracked: usize,
}

impl Plan {
    pub fn has_changes(&self) -> bool {
        self.staged || !self.paths.is_empty() || !self.removed.is_empty()
    }

    pub fn validate(&self, policy: &Safety) -> Result<()> {
        if let Some(reason) = &self.blocked {
            return Err(SyncError::ManualInterventionRequired {
                reason: reason.clone(),
            });
        }
        let n = self.summary.deleted;
        if !policy.allow_deletions
            && ((policy.max_deleted_files > 0 && n >= policy.max_deleted_files)
                || (n >= 2
                    && policy.max_deleted_percent > 0
                    && n * 100 >= self.tracked * usize::from(policy.max_deleted_percent)))
        {
            return Err(SyncError::ManualInterventionRequired {
                reason: format!(
                    "Deletion guard stopped {n} deletions out of {} files. Review sync --preview, \
                     then run sync --allow-deletions for this checkout.",
                    self.tracked
                ),
            });
        }
        Ok(())
    }
}

impl RepositorySynchronizer {
    pub fn with_policy(mut self, policy: Safety) -> Self {
        self.policy = policy;
        self
    }

    pub(super) fn offline(&self, error: SyncError) -> Result<()> {
        if self.policy.offline_commits
            && matches!(
                error,
                SyncError::NetworkError(_)
                    | SyncError::GitCommandFailed { .. }
                    | SyncError::Other(_)
            )
            && !crate::command::cancelled()
        {
            self.commit_changes()?;
        }
        Err(error)
    }

    // Include commits made outside GitSync and cumulative deletions made offline.
    pub(super) fn validate_publication(&self, branch: &str) -> Result<()> {
        if self.policy.allow_deletions {
            return Ok(());
        }
        let remote = self.remote_branch(branch)?.get().peel_to_commit()?;
        let local = self.repo.head()?.peel_to_commit()?;
        self.validate_committed(&self.repo, local.id(), remote.id())
    }

    pub(super) fn validate_committed(&self, repo: &Repository, tip: Oid, other: Oid) -> Result<()> {
        if self.policy.allow_deletions
            || (self.policy.max_deleted_files == 0 && self.policy.max_deleted_percent == 0)
        {
            return Ok(());
        }
        let base = repo.find_commit(repo.merge_base(tip, other)?)?.tree()?;
        let current = repo.find_commit(tip)?.tree()?;
        let diff = repo.diff_tree_to_tree(Some(&base), Some(&current), None)?;
        let deleted = diff
            .deltas()
            .filter(|d| d.status() == git2::Delta::Deleted)
            .count();
        if deleted == 0 {
            return Ok(());
        }
        let mut tracked = 0;
        base.walk(git2::TreeWalkMode::PreOrder, |_, entry| {
            if entry.kind() != Some(git2::ObjectType::Tree) {
                tracked += 1;
            }
            git2::TreeWalkResult::Ok
        })?;
        Plan {
            tracked,
            summary: ChangeSummary {
                deleted,
                ..Default::default()
            },
            ..Default::default()
        }
        .validate(&self.policy)
    }

    // Git status and git add honor the same attribute filters and ignore rules.
    pub(super) fn plan(&self) -> Result<Plan> {
        let output = Command::new("git")
            .current_dir(&self._repo_path)
            .args([
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "-z",
                "--no-renames",
                "--ignore-submodules=dirty",
                if self.config.sync_new_files {
                    "-uall"
                } else {
                    "-uno"
                },
            ])
            .bounded_output()?;
        if !output.status.success() {
            return Err(SyncError::Other("Cannot inspect working tree".into()));
        }
        let mut plan = Plan::default();
        if output.stdout.is_empty() {
            return Ok(plan);
        }
        let excluded = (!self.policy.exclude_patterns.is_empty())
            .then(|| git2::Pathspec::new(self.policy.exclude_patterns.iter().map(String::as_str)))
            .transpose()?;
        let mut index = self.repo.index()?;
        index.read(false)?;
        plan.tracked = index.len();
        for row in output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|s| !s.is_empty())
        {
            let [x, y, b' ', name @ ..] = row else {
                return Err(SyncError::Other("Invalid Git status".into()));
            };
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStrExt;
                Path::new(std::ffi::OsStr::from_bytes(name))
            };
            #[cfg(not(unix))]
            let path = Path::new(
                std::str::from_utf8(name)
                    .map_err(|_| SyncError::Other("Invalid file name".into()))?,
            );
            let staged = !matches!(x, b' ' | b'?');
            if *x == b'D' {
                plan.tracked += 1
            }
            if *x == b'A' {
                plan.tracked = plan.tracked.saturating_sub(1)
            }
            if (*x == b'?' && name.ends_with(b"/"))
                || excluded
                    .as_ref()
                    .is_some_and(|spec| spec.matches_path(path, git2::PathspecFlags::DEFAULT))
            {
                if staged {
                    plan.blocked = Some(format!(
                        "Unstage excluded path {} before syncing",
                        path.display()
                    ));
                }
                plan.summary.excluded += 1;
                continue;
            }
            if *x == b'D' || *y == b'D' {
                plan.summary.deleted += 1;
            } else {
                if matches!(x, b'?' | b'A') {
                    plan.summary.added += 1
                } else {
                    plan.summary.modified += 1
                }
                let limit = self.policy.max_file_size_mb;
                if limit > 0
                    && fs::symlink_metadata(self._repo_path.join(path))?.len()
                        > limit.saturating_mul(1024 * 1024)
                {
                    plan.blocked = Some(format!(
                        "{} exceeds max_file_size_mb ({limit})",
                        path.display()
                    ));
                }
            }
            plan.staged |= staged;
            if *y == b'D' {
                // An old file name can now name a directory. Never add its children recursively.
                plan.removed.push(path.to_owned());
            } else if *y != b' ' {
                plan.paths.push(path.to_owned());
            }
        }
        Ok(plan)
    }
}
