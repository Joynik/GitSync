use super::*;
use std::process::Command;

impl RepositorySynchronizer {
    /// Probe remote history in a disposable object store, leaving HEAD, refs and the index untouched.
    pub fn preview(&self) -> Result<String> {
        self.check_remote()?;
        let branch = self.get_current_branch()?;
        let plan = self.plan()?;
        let c = plan.summary;
        let mut guard = plan
            .validate(&self.policy)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "clear".into());
        let remote = &self.config.remote_name;
        let reference = format!("refs/heads/{branch}");
        let probe = Command::new("git")
            .current_dir(&self._repo_path)
            .args(["ls-remote", "--refs", "--", remote, &reference])
            .bounded_output()?;
        if !probe.status.success() {
            return Err(SyncError::NetworkError(
                "Remote query failed. Check the connection and credentials.".into(),
            ));
        }
        let mut report = format!(
            "Repository: {}\nBranch: {branch}\nRemote: {remote}\n\
             New files: {}\nModified: {}\nDeleted: {}\nExcluded: {}",
            self._repo_path.display(),
            c.added,
            c.modified,
            c.deleted,
            c.excluded
        );
        let state = self.operation_state()?;
        if state != RepositoryState::Clean || self.check_unhandled_files()?.is_some() {
            report.push_str("\nConflicts: pending Git operation or unmerged files");
        } else if probe.stdout.is_empty() {
            report.push_str("\nIncoming: 0\nRemote branch: missing");
        } else if self.is_head_unborn()? {
            report.push_str(
                "\nRemote has history but local HEAD is unborn. Clone into an empty folder.",
            );
        } else {
            let local = self.repo.head()?.peel_to_commit()?.id();
            let oid = String::from_utf8_lossy(&probe.stdout)
                .split_whitespace()
                .next()
                .and_then(|s| Oid::from_str(s).ok())
                .ok_or_else(|| SyncError::Other("Invalid remote response".into()))?;
            if oid == local {
                report.push_str("\nIncoming: 0\nOutgoing: 0\nConflicts: none");
            } else {
                let temp = tempfile::tempdir()?;
                let repo = Repository::init_bare(temp.path())?;
                let objects = self.repo.commondir().join("objects").canonicalize()?;
                let alternate = objects
                    .to_str()
                    .filter(|p| !p.contains('\n'))
                    .ok_or_else(|| SyncError::Other("Unsupported Git object path".into()))?;
                fs::write(
                    temp.path().join("objects/info/alternates"),
                    format!("{alternate}\n"),
                )?;
                if repo.find_commit(oid).is_err() {
                    let url = self.repo.find_remote(remote)?;
                    let fetched = Command::new("git")
                        .current_dir(&self._repo_path)
                        .arg("--git-dir")
                        .arg(temp.path())
                        .args([
                            "fetch",
                            "--no-tags",
                            "--no-recurse-submodules",
                            "--",
                            url.url()?,
                            &reference,
                        ])
                        .bounded_output()?;
                    if !fetched.status.success() {
                        return Err(SyncError::NetworkError(
                            "Cannot inspect remote commits".into(),
                        ));
                    }
                }
                let (ahead, behind) = repo.graph_ahead_behind(local, oid)?;
                if ahead > 0 {
                    if let Err(reason) = self.validate_committed(&repo, local, oid) {
                        guard = reason.to_string();
                    }
                }
                if behind > 0 {
                    if let Err(reason) = self.validate_committed(&repo, oid, local) {
                        guard = format!("Incoming changes. {reason}");
                    }
                }
                let from = repo.find_commit(local)?;
                let to = repo.find_commit(oid)?;
                let conflicts = repo.merge_commits(&from, &to, None)?.has_conflicts();
                let pending = c.modified + c.added + c.deleted > 0;
                let risk = if conflicts {
                    "detected"
                } else if pending && behind > 0 {
                    "local edits need review"
                } else {
                    "none in committed trees"
                };
                report.push_str(&format!(
                    "\nIncoming: {behind}\nOutgoing: {ahead}\nConflicts: {risk}"
                ));
            }
        }
        report.push_str(&format!("\nGuard: {guard}"));
        Ok(report)
    }
}
