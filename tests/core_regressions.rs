mod common;

use anyhow::Result;
use common::TestRepoSetup;
use gitsync::{RepositoryState, RepositorySynchronizer, SyncConfig, SyncError};
use std::process::Command;

fn run_git_command(cwd: &std::path::Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git").current_dir(cwd).args(args).output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("Git command failed: git {} - {}", args.join(" "), stderr);
    }
    Ok(())
}

#[test]
fn staged_changes_should_be_auto_committed_and_synced() -> Result<()> {
    let setup = TestRepoSetup::new()?;

    // Create an initial tracked file and publish it.
    setup.commit_file("tracked.txt", "v1\n", "initial")?;
    setup.push()?;

    let second_clone = setup.create_second_clone("second")?;

    // Create a staged-only change: index is dirty, working tree is clean.
    std::fs::write(setup.local_path.join("tracked.txt"), "v2\n")?;
    run_git_command(&setup.local_path, &["add", "tracked.txt"])?;

    let sync_config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Sync staged change".to_string()),
        remote_name: "origin".to_string(),
        branch_name: "master".to_string(),
        conflict_branch: false,
        target_branch: None,
    };

    let mut synchronizer =
        RepositorySynchronizer::new_with_detected_branch(&setup.local_path, sync_config)?;
    synchronizer.sync(false)?;

    setup.pull_in(&second_clone)?;
    setup.assert_file_content_in(&second_clone, "tracked.txt", "v2\n")?;

    Ok(())
}

#[test]
fn new_files_flag_should_not_require_an_explicit_boolean_value() -> Result<()> {
    // The CLI says -n/--new-files is compatible with the original git-sync flag.
    // Compatibility implies this should parse as a boolean flag, not require "true/false".
    let output = Command::new(env!("CARGO_BIN_EXE_gitsync"))
        .args(["version", "-n"])
        .output()?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "Expected -n to parse as a flag:\n{}",
        stderr
    );

    Ok(())
}

#[cfg(unix)]
#[test]
fn watch_initializes_config_without_enabling_example_repositories() -> Result<()> {
    let home = tempfile::tempdir()?;
    let config = home.path().join(".config/gitsync/config.toml");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gitsync"))
            .args(args)
            .env("HOME", home.path())
            .env_remove("GIT_SYNC_DIRECTORY")
            .env("RUST_LOG", "error")
            .output()
    };

    for args in [&["check"][..], &["sync"][..]] {
        assert!(!run(args)?.status.success());
        assert!(!config.exists());
    }

    let start = |args: &[&str], config: &std::path::Path| -> Result<()> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_gitsync"))
            .args(args)
            .env("HOME", home.path())
            .env_remove("GIT_SYNC_DIRECTORY")
            .env("GIT_SYNC_NO_MENU", "1")
            .stdout(std::process::Stdio::null())
            .spawn()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !config.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let running = child.try_wait()?.is_none();
        if running {
            child.kill()?;
            child.wait()?;
        }
        assert!(running, "service must wait for TOML entries");
        assert!(config.exists());
        Ok(())
    };
    start(&["watch"], &config)?;
    let contents = std::fs::read_to_string(&config)?;
    assert!(toml::from_str::<gitsync::Config>(&contents)?
        .repositories
        .is_empty());

    let existing = "# My config\n[defaults]\nremote = \"backup\" # preserve this\n";
    std::fs::write(&config, existing)?;
    start(&[], &config)?;
    let updated = std::fs::read_to_string(&config)?;
    assert!(updated.starts_with(existing));

    let alternate = home.path().join("alternate/config.toml");
    start(&["--config", alternate.to_str().unwrap()], &alternate)?;
    assert_eq!(std::fs::read_to_string(alternate)?, contents);
    assert_eq!(std::fs::read_to_string(&config)?, updated);
    Ok(())
}

#[cfg(unix)]
#[test]
fn init_and_check_use_the_same_default_config_file() -> Result<()> {
    let home = tempfile::tempdir()?;
    let config = home.path().join(".config/gitsync/config.toml");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gitsync"))
            .args(args)
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join("other-config"))
            .env_remove("GIT_SYNC_DIRECTORY")
            .env("RUST_LOG", "error")
            .output()
    };

    assert!(run(&["init"])?.status.success());
    let original = std::fs::read_to_string(&config)?;
    assert!(original.contains("[defaults]"));

    let invalid = "[invalid";
    std::fs::write(&config, invalid)?;
    assert!(!run(&["init"])?.status.success());
    assert_eq!(std::fs::read_to_string(&config)?, invalid);

    let check = run(&["check"])?;
    assert!(!check.status.success());
    let logs = String::from_utf8_lossy(&check.stdout);
    assert!(logs.contains("Failed to parse config"), "{logs}");

    assert!(run(&["init", "--force"])?.status.success());
    assert_eq!(std::fs::read_to_string(&config)?, original);
    Ok(())
}

#[test]
fn revert_in_progress_should_not_be_reported_as_clean() -> Result<()> {
    let setup = TestRepoSetup::new()?;

    setup.commit_file("tracked.txt", "v1\n", "initial")?;
    setup.push()?;
    setup.commit_file("tracked.txt", "v2\n", "second")?;

    // Leave the repository in an in-progress revert state.
    run_git_command(&setup.local_path, &["revert", "--no-commit", "HEAD"])?;

    let sync_config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Sync".to_string()),
        remote_name: "origin".to_string(),
        branch_name: "master".to_string(),
        conflict_branch: false,
        target_branch: None,
    };

    let synchronizer =
        RepositorySynchronizer::new_with_detected_branch(&setup.local_path, sync_config)?;
    let state = synchronizer.get_repository_state()?;

    assert_ne!(
        state,
        RepositoryState::Clean,
        "Repository with revert in progress must not be reported as clean"
    );

    Ok(())
}

#[test]
fn sync_should_handle_unborn_head_when_local_changes_exist() -> Result<()> {
    let setup = TestRepoSetup::new()?;

    // Repository is freshly cloned from an empty remote (unborn branch).
    std::fs::write(setup.local_path.join("first.txt"), "initial content\n")?;

    let sync_config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Initial sync".to_string()),
        remote_name: "origin".to_string(),
        branch_name: "master".to_string(),
        conflict_branch: false,
        target_branch: None,
    };

    let mut synchronizer =
        RepositorySynchronizer::new_with_detected_branch(&setup.local_path, sync_config)?;
    synchronizer.sync(false)?;

    let second_clone = setup.create_second_clone("second")?;
    setup.assert_file_content_in(&second_clone, "first.txt", "initial content\n")?;

    Ok(())
}

#[test]
fn syncing_local_branch_without_remote_ref_returns_typed_error() -> Result<()> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("tracked.txt", "v1\n", "initial")?;
    setup.push()?;

    run_git_command(&setup.local_path, &["checkout", "-b", "feature/local-only"])?;
    setup.commit_file("tracked.txt", "v2\n", "local branch change")?;

    let sync_config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Sync local-only branch".to_string()),
        remote_name: "origin".to_string(),
        branch_name: "master".to_string(),
        conflict_branch: false,
        target_branch: None,
    };

    let mut synchronizer =
        RepositorySynchronizer::new_with_detected_branch(&setup.local_path, sync_config)?;
    let result = synchronizer.sync(false);

    assert!(
        matches!(
            result,
            Err(SyncError::RemoteBranchNotFound {
                ref remote,
                ref branch
            }) if remote == "origin" && branch == "feature/local-only"
        ),
        "Expected typed missing-remote-branch error, got: {result:?}"
    );

    Ok(())
}

#[test]
fn sync_uses_checked_out_branch_even_with_stale_config_branch_name() -> Result<()> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("tracked.txt", "v1\n", "initial")?;
    setup.push()?;

    let second_clone = setup.create_second_clone("second")?;

    // Create and publish a feature branch.
    run_git_command(&setup.local_path, &["checkout", "-b", "feature/active"])?;
    run_git_command(
        &setup.local_path,
        &["push", "-u", "origin", "feature/active"],
    )?;
    run_git_command(&second_clone, &["fetch", "origin", "feature/active"])?;
    run_git_command(
        &second_clone,
        &["checkout", "-b", "feature/active", "origin/feature/active"],
    )?;

    // Remote advances feature branch.
    setup.commit_file_in(
        &second_clone,
        "feature.txt",
        "remote-v1\n",
        "remote feature change",
    )?;
    run_git_command(&second_clone, &["push", "origin", "feature/active"])?;

    // Intentionally pass stale branch config (master) and avoid auto-detection.
    let sync_config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Sync with stale branch config".to_string()),
        remote_name: "origin".to_string(),
        branch_name: "master".to_string(),
        conflict_branch: false,
        target_branch: None,
    };

    let mut synchronizer = RepositorySynchronizer::new(&setup.local_path, sync_config.clone())?;
    synchronizer.sync(false)?;
    setup.assert_file_content("feature.txt", "remote-v1\n")?;

    // Local advances feature branch; sync should push feature, not master.
    setup.commit_file("feature.txt", "local-v2\n", "local feature change")?;
    let mut synchronizer = RepositorySynchronizer::new(&setup.local_path, sync_config)?;
    synchronizer.sync(false)?;

    run_git_command(&second_clone, &["pull", "origin", "feature/active"])?;
    setup.assert_file_content_in(&second_clone, "feature.txt", "local-v2\n")?;

    Ok(())
}

fn git_rev_parse(cwd: &std::path::Path, rev: &str) -> Result<String> {
    let output = Command::new("git")
        .current_dir(cwd)
        .args(["rev-parse", rev])
        .output()?;
    if !output.status.success() {
        anyhow::bail!(
            "git rev-parse {rev} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

#[test]
fn failed_fast_forward_checkout_must_not_advance_the_branch() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let setup = TestRepoSetup::new()?;
    setup.commit_file("tracked.txt", "v1\n", "initial")?;
    setup.push()?;

    // Upstream adds a file inside a directory the local clone cannot write to.
    let second_clone = setup.create_second_clone("second")?;
    std::fs::create_dir_all(second_clone.join("locked"))?;
    setup.commit_file_in(
        &second_clone,
        "locked/new.txt",
        "upstream\n",
        "add locked file",
    )?;
    setup.push_from(&second_clone)?;
    let upstream_head = git_rev_parse(&second_clone, "HEAD")?;

    let locked_dir = setup.local_path.join("locked");
    std::fs::create_dir_all(&locked_dir)?;
    std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o555))?;
    if std::fs::write(locked_dir.join("probe"), "").is_ok() {
        // Running as root: the permission trap cannot make the checkout fail.
        return Ok(());
    }

    let before = git_rev_parse(&setup.local_path, "HEAD")?;
    let sync_config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Sync".to_string()),
        remote_name: "origin".to_string(),
        branch_name: "master".to_string(),
        conflict_branch: false,
        target_branch: None,
    };

    let mut synchronizer =
        RepositorySynchronizer::new_with_detected_branch(&setup.local_path, sync_config)?;
    let result = synchronizer.sync(false);
    std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o755))?;
    assert!(
        result.is_err(),
        "checkout into a read-only directory should fail the sync"
    );
    assert_eq!(
        git_rev_parse(&setup.local_path, "HEAD")?,
        before,
        "branch must not move when the checkout failed"
    );

    // Once the tree is writable again the next sync must fast-forward rather than
    // auto-commit the stale tree as a revert of everything upstream added.
    synchronizer.sync(false)?;
    setup.assert_file_content("locked/new.txt", "upstream\n")?;
    assert_eq!(git_rev_parse(&setup.local_path, "HEAD")?, upstream_head);

    Ok(())
}

#[test]
fn rebase_skips_local_commit_already_applied_upstream() -> Result<()> {
    let setup = TestRepoSetup::new()?;

    setup.commit_file("data.txt", "v1\n", "initial")?;
    setup.push()?;

    let second = setup.create_second_clone("second")?;

    // The same change lands on both sides as distinct commits.
    setup.commit_file("data.txt", "v2\n", "local edit")?;
    setup.commit_file_in(&second, "data.txt", "v2\n", "remote edit")?;
    setup.push_from(&second)?;

    let config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Sync".to_string()),
        remote_name: "origin".to_string(),
        branch_name: "master".to_string(),
        conflict_branch: true,
        target_branch: Some("master".to_string()),
    };

    let mut synchronizer =
        RepositorySynchronizer::new_with_detected_branch(&setup.local_path, config)?;
    synchronizer.sync(false)?;

    assert_eq!(setup.get_current_branch()?, "master");
    assert_eq!(
        git_rev_parse(&setup.local_path, "HEAD")?,
        git_rev_parse(&setup.local_path, "origin/master")?
    );
    assert_eq!(synchronizer.get_repository_state()?, RepositoryState::Clean);
    setup.assert_file_content("data.txt", "v2\n")?;

    Ok(())
}
