use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;
use tokio::task::JoinHandle;

/// Test repository setup that creates a bare remote and a local clone
pub struct TestRepoSetup {
    pub temp_dir: TempDir,
    pub remote_path: PathBuf,
    pub local_path: PathBuf,
}

impl TestRepoSetup {
    /// Create a new test repository setup with a bare remote and local clone
    pub fn new() -> Result<Self> {
        let temp_dir = TempDir::new()?;
        let base_path = temp_dir.path();

        // Create paths
        let remote_path = base_path.join("remote.git");
        let local_path = base_path.join("local");

        // Initialize bare repository (acts as remote)
        run_git_command(
            base_path,
            &[
                "init",
                "--bare",
                "--initial-branch=master",
                remote_path.to_str().unwrap(),
            ],
        )?;

        // Clone to create local repository
        run_git_command(
            base_path,
            &[
                "clone",
                remote_path.to_str().unwrap(),
                local_path.to_str().unwrap(),
            ],
        )?;

        // Configure local repository
        configure_clone(&local_path)?;
        run_git_command(&local_path, &["config", "user.email", "test@example.com"])?;
        run_git_command(&local_path, &["config", "user.name", "Test User"])?;

        Ok(Self {
            temp_dir,
            remote_path,
            local_path,
        })
    }

    /// Create a second clone of the remote (simulates another user)
    pub fn create_second_clone(&self, name: &str) -> Result<PathBuf> {
        let second_path = self.temp_dir.path().join(name);
        run_git_command(
            self.temp_dir.path(),
            &[
                "clone",
                self.remote_path.to_str().unwrap(),
                second_path.to_str().unwrap(),
            ],
        )?;

        // Configure the second clone
        configure_clone(&second_path)?;
        run_git_command(&second_path, &["config", "user.email", "test2@example.com"])?;
        run_git_command(&second_path, &["config", "user.name", "Test User 2"])?;

        Ok(second_path)
    }

    /// Make a commit in the local repository
    #[allow(dead_code)]
    pub fn commit_file(&self, filename: &str, content: &str, message: &str) -> Result<()> {
        let file_path = self.local_path.join(filename);
        fs::write(&file_path, content)?;

        run_git_command(&self.local_path, &["add", filename])?;
        run_git_command(&self.local_path, &["commit", "-m", message])?;

        Ok(())
    }

    /// Make a commit in a specific repository
    #[allow(dead_code)]
    pub fn commit_file_in(
        &self,
        repo_path: &Path,
        filename: &str,
        content: &str,
        message: &str,
    ) -> Result<()> {
        let file_path = repo_path.join(filename);
        fs::write(&file_path, content)?;

        run_git_command(repo_path, &["add", filename])?;
        run_git_command(repo_path, &["commit", "-m", message])?;

        Ok(())
    }

    /// Push changes from local to remote
    pub fn push(&self) -> Result<()> {
        run_git_command(&self.local_path, &["push", "origin", "master"])
    }

    /// Push changes from a specific repository
    #[allow(dead_code)]
    pub fn push_from(&self, repo_path: &Path) -> Result<()> {
        run_git_command(repo_path, &["push", "origin", "master"])
    }

    /// Pull changes from remote to local
    #[allow(dead_code)]
    pub fn pull(&self) -> Result<()> {
        run_git_command(&self.local_path, &["pull", "origin", "master"])
    }

    /// Pull changes in a specific repository
    #[allow(dead_code)]
    pub fn pull_in(&self, repo_path: &Path) -> Result<()> {
        run_git_command(repo_path, &["pull", "origin", "master"])
    }

    /// Check if a file exists with expected content
    #[allow(dead_code)]
    pub fn assert_file_content(&self, filename: &str, expected: &str) -> Result<()> {
        let content = fs::read_to_string(self.local_path.join(filename))?;
        assert_eq!(content, expected, "File content mismatch for {}", filename);
        Ok(())
    }

    /// Check if a file exists with expected content in a specific repository
    #[allow(dead_code)]
    pub fn assert_file_content_in(
        &self,
        repo_path: &Path,
        filename: &str,
        expected: &str,
    ) -> Result<()> {
        let content = fs::read_to_string(repo_path.join(filename))?;
        assert_eq!(content, expected, "File content mismatch for {}", filename);
        Ok(())
    }

    /// Get the current branch name
    #[allow(dead_code)]
    pub fn get_current_branch(&self) -> Result<String> {
        get_current_branch(&self.local_path)
    }

    /// Get the current branch name in a specific repository
    #[allow(dead_code)]
    pub fn get_current_branch_in(&self, repo_path: &Path) -> Result<String> {
        get_current_branch(repo_path)
    }

    /// Create a new branch in local repository
    #[allow(dead_code)]
    pub fn create_branch(&self, branch_name: &str) -> Result<()> {
        run_git_command(&self.local_path, &["checkout", "-b", branch_name])
    }

    /// Switch to a branch in local repository
    #[allow(dead_code)]
    pub fn checkout_branch(&self, branch_name: &str) -> Result<()> {
        run_git_command(&self.local_path, &["checkout", branch_name])
    }
}

/// Helper function to run git commands
pub fn run_git_command(cwd: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .current_dir(cwd)
        .args(args)
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(
            "Git command failed: git {} in {:?}\nError: {}",
            args.join(" "),
            cwd,
            stderr
        );
    }

    Ok(())
}

/// Get the current branch name
#[allow(dead_code)]
fn get_current_branch(repo_path: &Path) -> Result<String> {
    let output = Command::new("git")
        .current_dir(repo_path)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("Failed to get current branch: {}", stderr);
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Helper to create a .gitignore file
#[allow(dead_code)]
pub fn create_gitignore(repo_path: &Path, patterns: &[&str]) -> Result<()> {
    let content = patterns.join("\n");
    fs::write(repo_path.join(".gitignore"), content)?;
    Ok(())
}

#[allow(dead_code)]
impl TestRepoSetup {
    pub async fn wait_for_push(&self, observer: &Path) -> Result<()> {
        let previous = git2::Repository::open(observer)?.refname_to_id("HEAD")?;
        let remote = git2::Repository::open_bare(&self.remote_path)?;
        // A detached HEAD delays retries by five seconds. Keep the original
        // six-second bound, and observe the actual ref update before pulling.
        tokio::time::timeout(std::time::Duration::from_secs(6), async {
            while remote.refname_to_id("refs/heads/master")? == previous {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            Result::<()>::Ok(())
        })
        .await??;
        self.pull_in(observer)
    }

    pub fn tips(&self) -> Result<(git2::Oid, git2::Oid)> {
        let local = git2::Repository::open(&self.local_path)?;
        let remote = git2::Repository::open_bare(&self.remote_path)?;
        Ok((
            local.refname_to_id("refs/heads/master")?,
            remote.refname_to_id("refs/heads/master")?,
        ))
    }

    pub fn assert_conflict_preserved(
        &self,
        before: (git2::Oid, git2::Oid),
        file: &str,
        bytes: &[u8],
    ) -> Result<()> {
        assert_eq!(self.tips()?, before);
        assert_eq!(self.get_current_branch()?, "master");
        assert_eq!(fs::read(self.local_path.join(file))?, bytes);
        let repo = git2::Repository::open(&self.local_path)?;
        assert_eq!(repo.state(), git2::RepositoryState::Clean);
        assert!(repo.statuses(None)?.is_empty());
        Ok(())
    }
}

fn configure_clone(path: &Path) -> Result<()> {
    for (key, value) in [
        ("commit.gpgSign", "false"),
        ("core.hooksPath", ".git/hooks"),
        ("core.excludesFile", "/dev/null"),
        ("core.autocrlf", "false"),
        ("pull.rebase", "false"),
    ] {
        run_git_command(path, &["config", key, value])?;
    }
    Ok(())
}

#[allow(dead_code)]
pub struct Watch {
    task: JoinHandle<gitsync::Result<()>>,
    log: tempfile::NamedTempFile,
}

#[allow(dead_code)]
impl Watch {
    pub async fn start(
        setup: &TestRepoSetup,
        sync: gitsync::SyncConfig,
        watch: gitsync::WatchConfig,
        interval: Option<u64>,
    ) -> Result<Self> {
        use tracing::instrument::WithSubscriber;
        let log = tempfile::NamedTempFile::new()?;
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_writer(log.reopen()?)
            .finish();
        let task = tokio::spawn(
            gitsync::watch_with_periodic_sync(setup.local_path.clone(), sync, watch, interval)
                .with_subscriber(subscriber),
        );
        let handle = Self { task, log };
        handle.wait_for("Watching for changes").await?;
        Ok(handle)
    }

    pub async fn wait_for(&self, event: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let log = fs::read_to_string(self.log.path())?;
            anyhow::ensure!(!self.task.is_finished(), "watch exited: {log}");
            if log.contains(event) {
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "missing {event}: {log}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    pub async fn stop(mut self) {
        self.task.abort();
        match (&mut self.task).await {
            Err(err) if err.is_cancelled() => {}
            result => panic!("unexpected watch exit: {result:?}"),
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.task.abort();
    }
}
