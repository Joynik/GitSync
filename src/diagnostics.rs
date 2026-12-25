use super::*;
use gitsync::command::CommandTimeout;
use gitsync::sync::history::History;
use std::{collections::BTreeMap, process::Command};

pub fn check_location(repo: &Path, config: &Path) -> Result<()> {
    let root = repo.canonicalize().or_else(|_| std::path::absolute(repo))?;
    let path = std::path::absolute(config)?;
    if path.starts_with(&root)
        || path.canonicalize().is_ok_and(|p| p.starts_with(&root))
        || path
            .parent()
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| p.starts_with(&root))
    {
        anyhow::bail!("Keep the configuration and service files outside the repository")
    }
    Ok(())
}

pub fn history(
    path: Option<PathBuf>,
    loader: &ConfigLoader,
    json: bool,
    limit: usize,
) -> Result<()> {
    let paths = match path {
        Some(path) => vec![path],
        None => loader
            .shared_config()?
            .repositories
            .iter()
            .map(|r| r.path.clone())
            .collect(),
    };
    let mut result = BTreeMap::new();
    let mut failures = Vec::new();
    for path in paths {
        let mut history = match History::read(&path) {
            Ok(history) => history,
            Err(error) => {
                failures.push(format!(
                    "Cannot read history for {} ({error})",
                    path.display()
                ));
                continue;
            }
        };
        history.entries.truncate(limit);
        result.insert(path, history);
    }
    if json {
        println!("{}", serde_json::to_string(&result)?);
    } else {
        for (repo, history) in result {
            println!(
                "{} · last successful sync: {}",
                repo.display(),
                history
                    .last_success
                    .and_then(|s| jiff::Timestamp::from_second(s).ok())
                    .map_or("never".into(), |s| s.to_string())
            );
            for e in history.entries {
                println!(
                    "{}  {}  {}  {}ms  +{} ~{} -{}  incoming {} outgoing {}  retry {}",
                    jiff::Timestamp::from_second(e.time)?,
                    e.branch,
                    e.result,
                    e.duration_ms,
                    e.changes.added,
                    e.changes.modified,
                    e.changes.deleted,
                    e.incoming,
                    e.outgoing,
                    e.retry
                );
            }
        }
    }
    anyhow::ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

pub fn doctor(
    path: &Path,
    loader: &ConfigLoader,
    cli: &Cli,
    repo: &RepositoryConfig,
    policy: gitsync::config::Safety,
) -> Result<()> {
    let mut failed = false;
    let mut report = |name: &str, check: Result<()>| match check {
        Ok(()) => println!("OK    {name}"),
        Err(e) => {
            failed = true;
            println!("FAIL  {name} — {e:#}");
        }
    };
    println!("Repository: {}", path.display());
    report(
        "configuration location",
        check_location(path, &loader.config_path()?),
    );
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(path)
            .args(args)
            .bounded_output()
    };
    report(
        "Git",
        git(&["--version"])
            .map(|o| o.status.success())
            .ok()
            .filter(|v| *v)
            .context("Install Git")
            .map(|_| ()),
    );
    let checkout = git2::Repository::open(path).context("Initialize or clone this checkout")?;
    report(
        "write access and locks",
        (|| {
            for dir in [path, checkout.path()] {
                #[cfg(unix)]
                {
                    let name = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes())?;
                    // SAFETY: name is a live, NUL-terminated path for the duration of access.
                    if unsafe { libc::access(name.as_ptr(), libc::W_OK | libc::X_OK) } != 0 {
                        return Err(std::io::Error::last_os_error().into());
                    }
                }
                #[cfg(not(unix))]
                anyhow::ensure!(
                    !dir.metadata()?.permissions().readonly(),
                    "Read-only folder"
                );
            }
            for lock in ["index.lock", "HEAD.lock", "config.lock"] {
                anyhow::ensure!(
                    !checkout.path().join(lock).exists(),
                    "Check active Git operations ({lock})"
                );
            }
            Ok(())
        })(),
    );
    let config = loader.sync_settings(repo, cli.new_files, cli.remote.clone())?;
    let remote = config.remote_name.clone();
    let address = repo
        .uri
        .as_deref()
        .map(|uri| gitsync::provision::verify_remote(path, &remote, uri))
        .transpose();
    let verified = address.is_ok();
    if repo.uri.is_some() {
        report("remote address", address.map(|_| ()));
    }
    let watch = watch_settings(cli, &loader.shared_config()?.defaults, repo);
    report(
        "watcher",
        gitsync::WatchManager::new(path, config.clone(), watch)
            .probe_watcher()
            .map_err(Into::into),
    );
    let mut sync =
        RepositorySynchronizer::new_with_detected_branch(path, config)?.with_policy(policy);
    report(
        "branch, operation state and file policy",
        sync.sync(true).map_err(Into::into),
    );
    report(
        "Git filters",
        (|| {
            let filters = git(&["config", "--name-only", "--get-regexp", "^filter\\."])?;
            anyhow::ensure!(
                matches!(filters.status.code(), Some(0 | 1)),
                "Cannot read Git filter settings"
            );
            if filters.status.success() {
                println!(
                    "      {} filter settings",
                    filters
                        .stdout
                        .split(|b| *b == b'\n')
                        .filter(|s| !s.is_empty())
                        .count()
                )
            }
            if checkout
                .config()?
                .get_bool("filter.lfs.required")
                .unwrap_or(false)
            {
                anyhow::ensure!(
                    git(&["lfs", "version"])?.status.success(),
                    "Install Git LFS"
                );
            }
            Ok(())
        })(),
    );
    report(
        "remote access (read)",
        (|| {
            anyhow::ensure!(
                verified,
                "Skipped because the remote address does not match"
            );
            sync.check_remote()?;
            anyhow::ensure!(
                git(&["ls-remote", "--", &remote, "HEAD"])?.status.success(),
                "Verify network and credentials for {remote}"
            );
            Ok(())
        })(),
    );
    anyhow::ensure!(!failed, "Some checks failed");
    Ok(())
}
