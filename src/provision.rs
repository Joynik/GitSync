use anyhow::{bail, Context, Result};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

pub fn prepare(path: &Path, uri: &str, create: bool) -> Result<()> {
    if path.exists() && !path.is_dir() {
        bail!("The configured path is not a folder. Check path in TOML");
    }
    let local = path.join(".git").exists();
    if local {
        let branch = checked(git(path).args(["symbolic-ref", "--quiet", "--short", "HEAD"]))
            .context("Switch the local checkout to main after completing any Git operation")?;
        if branch.trim() != "main" {
            bail!("Switch the local checkout to main before synchronizing");
        }
        let origin = git(path).args(["remote", "get-url", "origin"]).output()?;
        if origin.status.success() {
            verify_origin(path, uri)?;
        }
    }

    let mut refs = git(Path::new("."))
        .args(["ls-remote", "--heads", "--", uri])
        .output()?;
    if !refs.status.success() && create {
        create_private_repository(uri)?;
        refs = git(Path::new("."))
            .args(["ls-remote", "--heads", "--", uri])
            .output()?;
    }
    let refs = output_text(refs).context("Cannot read the remote repository")?;
    let remote_main = refs.lines().any(|line| line.ends_with("\trefs/heads/main"));
    if !remote_main && !refs.is_empty() {
        bail!("The remote has branches but no main. Configure main on the remote first");
    }

    if !local {
        if remote_main {
            if path.exists() && fs::read_dir(path)?.next().transpose()?.is_some() {
                bail!("Local folder contains files and remote main already has commits. Use an empty folder or clone next to this folder and copy the files manually");
            }
            if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                fs::create_dir_all(parent)?;
            }
            checked(
                git(Path::new("."))
                    .args(["clone", "--branch", "main", "--", uri])
                    .arg(path),
            )?;
            return Ok(());
        }
        fs::create_dir_all(path)?;
        checked(git(path).args(["init", "--initial-branch=main", "."]))?;
    }

    let origin = git(path).args(["remote", "get-url", "origin"]).output()?;
    if !origin.status.success() {
        if remote_main {
            bail!("Local Git history is not connected to origin. Compare both histories before setting origin");
        }
        checked(git(path).args(["remote", "add", "origin", uri]))?;
    }

    let upstream = git(path)
        .args(["rev-parse", "--abbrev-ref", "main@{upstream}"])
        .output()?;
    if upstream.status.success()
        && String::from_utf8_lossy(&upstream.stdout).trim() != "origin/main"
    {
        bail!("main tracks a different upstream. Check git branch -vv");
    }
    if remote_main {
        let local_head = git(path).args(["rev-parse", "--verify", "HEAD"]).output()?;
        if !local_head.status.success() {
            bail!(
                "Local main has no commits but origin/main has history. Clone into an empty folder"
            );
        }
        if !upstream.status.success() {
            checked(git(path).args(["fetch", "origin", "main"]))?;
            checked(git(path).args(["merge-base", "main", "origin/main"]))
                .context("Local main and origin/main do not share history. Review both histories before connecting them")?;
            checked(git(path).args(["branch", "--set-upstream-to=origin/main", "main"]))?;
        }
    } else {
        checked(git(path).args(["config", "branch.main.remote", "origin"]))?;
        checked(git(path).args(["config", "branch.main.merge", "refs/heads/main"]))?;
    }
    Ok(())
}

pub fn verify_origin(path: &Path, uri: &str) -> Result<()> {
    let fetch = checked(git(path).args(["remote", "get-url", "--all", "origin"]))?;
    let push = checked(git(path).args(["remote", "get-url", "--push", "--all", "origin"]))?;
    for addresses in [&fetch, &push] {
        let mut lines = addresses.lines();
        if !lines
            .next()
            .is_some_and(|address| same_repository(address, uri))
            || lines.next().is_some()
        {
            bail!("origin does not point exclusively at the TOML address. Check git remote -v");
        }
    }
    Ok(())
}

fn same_repository(left: &str, right: &str) -> bool {
    left == right
        || github_slug(left)
            .zip(github_slug(right))
            .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
}

fn github_slug(uri: &str) -> Option<&str> {
    let slug = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|prefix| uri.strip_prefix(prefix))?;
    let slug = slug.strip_suffix(".git").unwrap_or(slug);
    let (owner, repo) = slug.split_once('/')?;
    [owner, repo]
        .iter()
        .all(|part| {
            !part.is_empty()
                && !part.starts_with('-')
                && !matches!(*part, "." | "..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
        .then_some(slug)
}

fn create_private_repository(uri: &str) -> Result<()> {
    let slug =
        github_slug(uri).context("create = true requires a github.com repository address")?;
    let lookup = Command::new("gh")
        .args(["api", "--hostname", "github.com", &format!("repos/{slug}")])
        .output()
        .context("Install GitHub CLI and run gh auth login as the service user")?;
    if lookup.status.success() {
        bail!("The GitHub repository exists but Git cannot reach it. Check your SSH or HTTPS Git credentials");
    }
    if !String::from_utf8_lossy(&lookup.stderr).contains("(HTTP 404)") {
        bail!("GitHub could not check the repository. Verify connectivity and run gh auth status");
    }
    checked(Command::new("gh").args(["repo", "create", slug, "--private"]))
        .context("GitHub could not create the private repository. Check account permissions and gh auth status")?;
    Ok(())
}

fn git(path: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(path).env("GIT_TERMINAL_PROMPT", "0");
    command
}

fn checked(command: &mut Command) -> Result<String> {
    output_text(command.output()?)
}

fn output_text(output: Output) -> Result<String> {
    if !output.status.success() {
        // Git and gh can echo credentials embedded in an address.
        bail!("Command failed ({})", output.status);
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
