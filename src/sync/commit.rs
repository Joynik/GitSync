use super::*;

impl RepositorySynchronizer {
    /// Auto-commit local changes
    pub fn auto_commit(&self) -> Result<()> {
        self.commit_changes().map(|_| ())
    }

    pub(super) fn commit_changes(&self) -> Result<bool> {
        use std::io::Write;
        let plan = self.plan()?;
        // A conflict can require a second pass on the fallback branch.
        let previous = self.changes.get();
        self.changes.set(ChangeSummary {
            added: previous.added + plan.summary.added,
            modified: previous.modified + plan.summary.modified,
            deleted: previous.deleted + plan.summary.deleted,
            excluded: previous.excluded.max(plan.summary.excluded),
        });
        plan.validate(&self.policy)?;
        if !plan.has_changes() {
            return Ok(false);
        }
        for (mode, names) in [("-u", &plan.removed), ("-A", &plan.paths)] {
            if names.is_empty() {
                continue;
            }
            let mut paths = tempfile::NamedTempFile::new()?;
            for path in names {
                paths.write_all(path.as_os_str().as_encoded_bytes())?;
                paths.write_all(&[0])?;
            }
            let mut file = std::ffi::OsString::from("--pathspec-from-file=");
            file.push(paths.path());
            let added = std::process::Command::new("git")
                .current_dir(&self._repo_path)
                .args(["--literal-pathspecs", "add", mode, "--pathspec-file-nul"])
                .arg(file)
                .bounded_output()?;
            if !added.status.success() {
                return Err(SyncError::GitCommandFailed {
                    command: "git add".into(),
                    stderr: String::from_utf8_lossy(&added.stderr).into_owned(),
                });
            }
            self.repo.index()?.read(true)?;
        }

        // Prepare commit message
        let message = if let Some(ref msg) = self.config.commit_message {
            msg.replace("{hostname}", &hostname::get()?.to_string_lossy())
                .replace(
                    "{timestamp}",
                    &ZonedDateTime::now()
                        .strftime("%Y-%m-%d %I:%M:%S %p %:z")
                        .to_string(),
                )
        } else {
            format!(
                "changes from {} on {}",
                hostname::get()?.to_string_lossy(),
                ZonedDateTime::now().strftime("%Y-%m-%d %I:%M:%S %p %:z")
            )
        };

        match self
            .transport
            .commit(&self._repo_path, &message, self.config.skip_hooks)?
        {
            CommitOutcome::Created => info!("Created auto-commit: {}", message),
            CommitOutcome::NoChanges => {
                return Ok(false);
            }
        }

        Ok(true)
    }
}
