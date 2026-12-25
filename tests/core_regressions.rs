mod common;

use anyhow::Result;
use common::{run_git_command, TestRepoSetup};
use gitsync::{RepositoryState, RepositorySynchronizer, SyncConfig, SyncError};
use std::process::Command;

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
    check_blocked_checkout(false)
}

#[test]
fn ignored_file_blocking_upstream_directory_survives_checkout() -> Result<()> {
    check_blocked_checkout(true)
}

fn check_blocked_checkout(file_obstruction: bool) -> Result<()> {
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
    // If the process bypasses directory permissions, exercise a real
    // checkout obstruction instead of reporting success without syncing.
    let use_file = if file_obstruction {
        true
    } else {
        std::fs::create_dir(&locked_dir)?;
        std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o555))?;
        let probe = locked_dir.join("probe");
        match std::fs::write(&probe, "") {
            Ok(()) => {
                std::fs::remove_file(probe)?;
                std::fs::remove_dir(&locked_dir)?;
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => false,
            Err(e) => return Err(e.into()),
        }
    };
    if use_file {
        std::fs::write(setup.local_path.join(".git/info/exclude"), "/locked\n")?;
        std::fs::write(&locked_dir, "private")?;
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
    if use_file {
        setup.assert_file_content("locked", "private")?;
        std::fs::remove_file(&locked_dir)?;
    } else {
        std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o755))?;
    }
    assert!(result.is_err(), "blocked checkout should fail the sync");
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

fn cli(setup: &TestRepoSetup) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gitsync"));
    command
        .env_remove("GIT_SYNC_DIRECTORY")
        .env_remove("GIT_SYNC_REMOTE")
        .arg("--config")
        .arg(setup.local_path.parent().unwrap().join("config.toml"));
    command
}

#[test]
fn sync_rejects_dry_run_before_committing() -> Result<()> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("file", "initial", "initial")?;
    setup.push()?;
    let before = git_rev_parse(&setup.local_path, "HEAD")?;
    std::fs::write(setup.local_path.join("file"), "edited")?;
    let output = cli(&setup)
        .arg(&setup.local_path)
        .args(["sync", "--dry-run"])
        .output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--dry-run"));
    assert_eq!(before, git_rev_parse(&setup.local_path, "HEAD")?);
    assert_eq!(before, git_rev_parse(&setup.remote_path, "master")?);
    Ok(())
}

#[test]
fn cli_bootstraps_an_empty_clone() -> Result<()> {
    let setup = TestRepoSetup::new()?;
    std::fs::write(setup.local_path.join("file"), "first")?;
    for args in [&["check"][..], &["sync", "--check-only"], &["sync"]] {
        let output = cli(&setup).arg(&setup.local_path).args(args).output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(
        git_rev_parse(&setup.local_path, "HEAD")?,
        git_rev_parse(&setup.remote_path, "master")?
    );
    Ok(())
}

#[test]
fn configured_sync_rejects_other_push_destination() -> Result<()> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("file", "initial", "initial")?;
    setup.push()?;
    let before = git_rev_parse(&setup.local_path, "HEAD")?;
    std::fs::write(setup.local_path.join("file"), "edit")?;
    std::fs::write(
        setup.local_path.parent().unwrap().join("config.toml"),
        format!(
            "[[repositories]]\npath = {:?}\nuri = {:?}\n",
            setup.local_path, setup.remote_path
        ),
    )?;
    run_git_command(
        &setup.local_path,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            "/missing-other.git",
        ],
    )?;
    for explicit in [true, false] {
        let mut command = cli(&setup);
        if explicit {
            command.arg(setup.local_path.canonicalize()?);
        }
        let output = command.arg("sync").output()?;
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("TOML"),
            "{output:?}"
        );
        assert_eq!(before, git_rev_parse(&setup.local_path, "HEAD")?);
    }
    Ok(())
}

#[test]
fn selected_remote_controls_pull_and_push() -> Result<()> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("file", "initial", "initial")?;
    setup.push()?;
    let before = git_rev_parse(&setup.remote_path, "master")?;
    let backup = setup.local_path.parent().unwrap().join("backup.git");
    run_git_command(
        &setup.local_path,
        &["clone", "--bare", ".", backup.to_str().unwrap()],
    )?;
    run_git_command(
        &setup.local_path,
        &["remote", "add", "backup", backup.to_str().unwrap()],
    )?;
    let other = setup.create_second_clone("other")?;
    setup.commit_file_in(&other, "file", "backup", "backup")?;
    run_git_command(&other, &["push", backup.to_str().unwrap(), "master"])?;
    let mut sync = RepositorySynchronizer::new(
        &setup.local_path,
        SyncConfig {
            remote_name: "backup".into(),
            ..Default::default()
        },
    )?;
    sync.sync(false)?;
    setup.assert_file_content("file", "backup")?;
    setup.commit_file("file", "edit", "edit")?;
    sync.sync(false)?;
    assert_eq!(
        git_rev_parse(&backup, "master")?,
        git_rev_parse(&setup.local_path, "HEAD")?
    );
    assert_eq!(before, git_rev_parse(&setup.remote_path, "master")?);
    Ok(())
}

#[test]
fn fast_forward_preserves_untracked_files() -> Result<()> {
    check_local_collision(false)
}

#[test]
fn fast_forward_preserves_ignored_files() -> Result<()> {
    check_local_collision(true)
}

fn check_local_collision(ignored: bool) -> Result<()> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("file", "initial", "initial")?;
    setup.push()?;
    let before = git_rev_parse(&setup.local_path, "HEAD")?;
    let other = setup.create_second_clone("other")?;
    setup.commit_file_in(&other, "new", "remote", "remote")?;
    setup.push_from(&other)?;
    if ignored {
        std::fs::write(setup.local_path.join(".git/info/exclude"), "new\n")?;
    }
    std::fs::write(setup.local_path.join("new"), "mine")?;
    let mut sync = RepositorySynchronizer::new(
        &setup.local_path,
        SyncConfig {
            sync_new_files: false,
            ..Default::default()
        },
    )?;
    assert!(sync.sync(false).is_err());
    setup.assert_file_content("new", "mine")?;
    assert_eq!(before, git_rev_parse(&setup.local_path, "HEAD")?);
    Ok(())
}

fn fallback_setup() -> Result<(TestRepoSetup, RepositorySynchronizer)> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("file", "initial", "initial")?;
    setup.push()?;
    setup.create_branch("git-sync/test")?;
    run_git_command(
        &setup.local_path,
        &["push", "-u", "origin", "git-sync/test"],
    )?;
    let sync = RepositorySynchronizer::new(
        &setup.local_path,
        SyncConfig {
            conflict_branch: true,
            target_branch: Some("master".into()),
            ..Default::default()
        },
    )?;
    Ok((setup, sync))
}

#[test]
fn fallback_return_keeps_worktree_edits() -> Result<()> {
    let (setup, mut sync) = fallback_setup()?;
    std::fs::write(setup.local_path.join("file"), "edited")?;
    sync.sync(false)?;
    assert_eq!(setup.get_current_branch()?, "master");
    setup.assert_file_content("file", "edited")?;
    assert_eq!(
        git_rev_parse(&setup.local_path, "HEAD")?,
        git_rev_parse(&setup.remote_path, "master")?
    );
    Ok(())
}

#[test]
fn fallback_return_preserves_independent_local_history() -> Result<()> {
    let (setup, mut sync) = fallback_setup()?;
    setup.checkout_branch("master")?;
    setup.commit_file("private", "local", "unpublished")?;
    let before = git_rev_parse(&setup.local_path, "master")?;
    setup.checkout_branch("git-sync/test")?;
    assert!(matches!(
        sync.sync(false),
        Err(SyncError::ManualInterventionRequired { .. })
    ));
    assert_eq!(setup.get_current_branch()?, "git-sync/test");
    assert_eq!(before, git_rev_parse(&setup.local_path, "master")?);
    Ok(())
}

#[cfg(unix)]
fn install_hook(setup: &TestRepoSetup, name: &str, script: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = setup.local_path.join(".git/hooks").join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n"))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(unix)]
fn conflicting_checkout() -> Result<(TestRepoSetup, RepositorySynchronizer)> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("file", "base", "base")?;
    setup.push()?;
    let other = setup.create_second_clone("other")?;
    setup.commit_file_in(&other, "file", "remote", "remote")?;
    setup.push_from(&other)?;
    setup.commit_file("file", "local", "local")?;
    let sync = RepositorySynchronizer::new(
        &setup.local_path,
        SyncConfig {
            conflict_branch: true,
            target_branch: Some("master".into()),
            ..Default::default()
        },
    )?;
    Ok((setup, sync))
}

#[cfg(unix)]
#[test]
fn audit_fallback_push_once() -> Result<()> {
    let (setup, mut sync) = conflicting_checkout()?;
    install_hook(&setup, "pre-push", "echo push >> .git/pushes")?;
    sync.sync(false)?;
    assert_eq!(
        std::fs::read_to_string(setup.local_path.join(".git/pushes"))?,
        "push\n"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn audit_fallback_retry_after_restart() -> Result<()> {
    let (setup, mut sync) = conflicting_checkout()?;
    install_hook(&setup, "pre-push", "exit 1")?;
    assert!(sync.sync(false).is_err());
    let branch = setup.get_current_branch()?;
    assert!(branch.starts_with("git-sync/"));
    std::fs::remove_file(setup.local_path.join(".git/hooks/pre-push"))?;
    let mut restarted = RepositorySynchronizer::new(
        &setup.local_path,
        SyncConfig {
            conflict_branch: true,
            target_branch: Some("master".into()),
            ..Default::default()
        },
    )?;
    restarted.sync(false)?;
    assert_eq!(
        git_rev_parse(&setup.remote_path, &branch)?,
        git_rev_parse(&setup.local_path, "HEAD")?
    );
    Ok(())
}

#[test]
fn audit_missing_identity_keeps_fallback_checked_out() -> Result<()> {
    let (setup, _) = fallback_setup()?;
    let other = setup.create_second_clone("other")?;
    setup.commit_file_in(&other, "independent", "upstream", "remote")?;
    setup.push_from(&other)?;
    setup.commit_file("unique", "local", "local")?;
    for key in ["user.name", "user.email"] {
        run_git_command(&setup.local_path, &["config", "--unset", key])?;
    }
    std::fs::write(
        setup.temp_dir.path().join("config.toml"),
        "[defaults]\nconflict_branch=true\n",
    )?;
    let result = cli(&setup)
        .env("HOME", setup.temp_dir.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", setup.temp_dir.path().join("empty"))
        .arg(&setup.local_path)
        .arg("sync")
        .output()?;
    assert!(!result.status.success(), "{result:?}");
    assert_eq!(setup.get_current_branch()?, "git-sync/test");
    setup.assert_file_content("unique", "local")?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn audit_timeout_stops_hook_and_prevents_push() -> Result<()> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("file", "base", "base")?;
    setup.push()?;
    let before = git_rev_parse(&setup.remote_path, "master")?;
    setup.commit_file("file", "edit", "edit")?;
    install_hook(
        &setup,
        "pre-push",
        "sleep 3; echo completed > .git/finished",
    )?;
    let output = cli(&setup)
        .env("GITSYNC_GIT_TIMEOUT_SECS", "1")
        .arg(&setup.local_path)
        .arg("sync")
        .output()?;
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("timed out"),
        "{output:?}"
    );
    assert!(!setup.local_path.join(".git/finished").exists());
    assert_eq!(git_rev_parse(&setup.remote_path, "master")?, before);
    Ok(())
}

#[cfg(unix)]
#[test]
fn external_commit_invalidates_failed_return_check() -> Result<()> {
    let (setup, mut sync) = conflicting_checkout()?;
    sync.sync(false)?;
    sync.sync(false)?;
    assert!(setup.get_current_branch()?.starts_with("git-sync/"));
    run_git_command(
        &setup.local_path,
        &["merge", "-s", "ours", "--no-edit", "origin/master"],
    )?;
    sync.sync(false)?;
    assert_eq!(setup.get_current_branch()?, "master");
    setup.assert_file_content("file", "local")?;
    Ok(())
}

#[test]
fn deleted_remote_fallback_is_not_recreated() -> Result<()> {
    let (setup, mut sync) = fallback_setup()?;
    run_git_command(
        &setup.local_path,
        &["push", "origin", "--delete", "git-sync/test"],
    )?;
    assert!(matches!(
        sync.sync(false),
        Err(SyncError::RemoteBranchNotFound { .. })
    ));
    assert!(git_rev_parse(&setup.remote_path, "git-sync/test").is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn config_path_aliases_keep_first_match_and_cli_precedence() -> Result<()> {
    use gitsync::{Config, ConfigLoader, RepositoryConfig};
    let dir = tempfile::tempdir()?;
    let alias = dir.path().join("alias");
    let real = dir.path().join("real");
    std::fs::create_dir(&real)?;
    std::os::unix::fs::symlink(&real, &alias)?;
    let loader = ConfigLoader::from_config(Config {
        repositories: vec![
            RepositoryConfig {
                path: alias,
                branch: Some("first".into()),
                ..Default::default()
            },
            RepositoryConfig {
                path: real.clone(),
                branch: Some("second".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    });
    let sync = loader.to_sync_config(&real, Some(false), Some("cli".into()))?;
    assert_eq!(sync.target_branch.as_deref(), Some("first"));
    assert_eq!(sync.remote_name, "cli");
    assert!(!sync.sync_new_files);
    Ok(())
}

#[test]
fn locked_target_keeps_fallback_index_and_worktree() -> Result<()> {
    let (setup, mut sync) = fallback_setup()?;
    let other = setup.create_second_clone("other")?;
    setup.commit_file_in(&other, "incoming", "remote", "incoming")?;
    setup.push_from(&other)?;
    setup.commit_file("unique", "local", "local")?;
    let before = git_rev_parse(&setup.local_path, "HEAD")?;
    std::fs::write(setup.local_path.join(".git/refs/heads/master.lock"), "busy")?;
    assert!(sync.sync(false).is_err());
    assert_eq!(setup.get_current_branch()?, "git-sync/test");
    assert_eq!(git_rev_parse(&setup.local_path, "HEAD")?, before);
    assert!(!setup.local_path.join("incoming").exists());
    setup.assert_file_content("unique", "local")?;
    assert!(!sync.has_local_changes()?);
    Ok(())
}

#[test]
fn recovery_locked_head_restores_both_tips_and_retries() -> Result<()> {
    let (setup, mut sync) = fallback_setup()?;
    let other = setup.create_second_clone("other")?;
    setup.commit_file_in(&other, "incoming", "remote", "incoming")?;
    setup.push_from(&other)?;
    setup.commit_file("unique", "local", "local")?;
    let fallback = git_rev_parse(&setup.local_path, "HEAD")?;
    let master = git_rev_parse(&setup.local_path, "master")?;
    let lock = setup.local_path.join(".git/HEAD.lock");
    std::fs::write(&lock, "busy")?;
    assert!(sync.sync(false).is_err());
    std::fs::remove_file(lock)?;
    assert_eq!(setup.get_current_branch()?, "git-sync/test");
    assert_eq!(git_rev_parse(&setup.local_path, "master")?, master);
    assert_eq!(git_rev_parse(&setup.local_path, "HEAD")?, fallback);
    assert!(!sync.has_local_changes()?);
    sync.sync(false)?;
    assert_eq!(setup.get_current_branch()?, "master");
    setup.assert_file_content("unique", "local")?;
    setup.assert_file_content("incoming", "remote")?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn recovery_config_lock_preserves_original_branch_and_retries() -> Result<()> {
    let (setup, mut sync) = conflicting_checkout()?;
    let before = git_rev_parse(&setup.local_path, "HEAD")?;
    let lock = setup.local_path.join(".git/config.lock");
    std::fs::write(&lock, "busy")?;
    assert!(sync.sync(false).is_err());
    std::fs::remove_file(lock)?;
    assert_eq!(setup.get_current_branch()?, "master");
    assert_eq!(git_rev_parse(&setup.local_path, "HEAD")?, before);
    let repo = git2::Repository::open(&setup.local_path)?;
    assert_eq!(repo.branches(Some(git2::BranchType::Local))?.count(), 1);
    sync.sync(false)?;
    let branch = setup.get_current_branch()?;
    assert!(branch.starts_with("git-sync/"));
    assert_eq!(git_rev_parse(&setup.remote_path, &branch)?, before);
    Ok(())
}

#[cfg(unix)]
#[test]
fn recovery_sigint_cancels_push_and_hook() -> Result<()> {
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};
    let setup = TestRepoSetup::new()?;
    setup.commit_file("file", "base", "base")?;
    setup.push()?;
    let before = git_rev_parse(&setup.remote_path, "master")?;
    setup.commit_file("file", "new", "change")?;
    install_hook(
        &setup,
        "pre-push",
        "echo $$ > .git/hook-pid\nsleep 3\ntouch .git/finished",
    )?;
    let mut child = cli(&setup)
        .arg(&setup.local_path)
        .arg("sync")
        .process_group(0)
        .spawn()?;
    let pid_path = setup.local_path.join(".git/hook-pid");
    let deadline = Instant::now() + Duration::from_secs(8);
    let hook = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_path)
            .ok()
            .and_then(|s| s.trim().parse::<libc::pid_t>().ok())
        {
            break pid;
        }
        if child.try_wait()?.is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("pre-push hook did not start");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // SAFETY: the test started the CLI in its own process group.
    assert_eq!(
        unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGINT) },
        0
    );
    let status = child.wait()?;
    assert_eq!(status.code(), Some(130));
    // SAFETY: signal zero only checks whether the hook still exists.
    while unsafe { libc::kill(hook, 0) } == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !setup.local_path.join(".git/finished").exists(),
        "hook ran after SIGINT"
    );
    assert_eq!(git_rev_parse(&setup.remote_path, "master")?, before);
    Ok(())
}

#[cfg(unix)]
#[test]
fn service_sigint_does_not_report_sync_failure() -> Result<()> {
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};
    let setup = TestRepoSetup::new()?;
    setup.commit_file("file", "base", "base")?;
    setup.push()?;
    setup.commit_file("file", "edit", "edit")?;
    install_hook(&setup, "pre-push", "touch .git/pushing\nsleep 5")?;
    let root = setup.temp_dir.path();
    std::fs::write(
        root.join("config.toml"),
        format!(
            "[[repositories]]\npath = {:?}\nwatch = true\n",
            setup.local_path
        ),
    )?;
    let mut child = cli(&setup)
        .env("GIT_SYNC_NO_MENU", "1")
        .env("RUST_LOG", "error")
        .arg("watch")
        .process_group(0)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !setup.local_path.join(".git/pushing").exists() {
        if child.try_wait()?.is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("service did not reach pre-push");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: this child leads the test's isolated process group.
    assert_eq!(
        unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGINT) },
        0
    );
    let output = child.wait_with_output()?;
    assert_eq!(output.status.code(), Some(130));
    assert_eq!(std::fs::read_to_string(root.join("errors.log"))?, "");
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "{output:?}"
    );
    Ok(())
}

fn seeded() -> Result<TestRepoSetup> {
    let s = TestRepoSetup::new()?;
    s.commit_file("file", "base", "base")?;
    s.push()?;
    Ok(s)
}

fn sync_repo(s: &TestRepoSetup) -> gitsync::Result<()> {
    RepositorySynchronizer::new(&s.local_path, SyncConfig::default())?.sync(false)
}

#[test]
fn rebase_preserves_private_file() -> Result<()> {
    let s = seeded()?;
    s.commit_file(".gitignore", "private\n", "ignore")?;
    s.push()?;
    let other = s.create_second_clone("other")?;
    std::fs::write(other.join("private"), "remote")?;
    run_git_command(&other, &["add", "-f", "private"])?;
    run_git_command(&other, &["commit", "-m", "remote"])?;
    s.push_from(&other)?;
    std::fs::write(s.local_path.join("private"), "secret")?;
    s.commit_file("file", "local", "local")?;
    let before = s.tips()?;
    let status = || -> Result<Vec<_>> {
        Ok(git2::Repository::open(&s.local_path)?
            .statuses(None)?
            .iter()
            .map(|entry| (entry.path_bytes().to_owned(), entry.status()))
            .collect())
    };
    let initial = status()?;
    assert!(sync_repo(&s).is_err());
    assert_eq!(s.tips()?, before);
    assert_eq!(s.get_current_branch()?, "master");
    s.assert_file_content("private", "secret")?;
    assert_eq!(
        git2::Repository::open(&s.local_path)?.state(),
        git2::RepositoryState::Clean
    );
    assert_eq!(status()?, initial);
    Ok(())
}

#[test]
fn local_merge_changes_are_never_silently_dropped() -> Result<()> {
    let s = seeded()?;
    let other = s.create_second_clone("other")?;
    s.create_branch("side")?;
    s.commit_file("side", "side", "side")?;
    s.checkout_branch("master")?;
    s.commit_file("local", "local", "local")?;
    run_git_command(&s.local_path, &["merge", "--no-commit", "side"])?;
    s.commit_file("resolution", "manual", "manual")?;
    s.commit_file_in(&other, "remote", "remote", "remote")?;
    s.push_from(&other)?;
    let before = s.tips()?;
    assert!(matches!(
        sync_repo(&s),
        Err(SyncError::ManualInterventionRequired { .. })
    ));
    s.assert_conflict_preserved(before, "resolution", b"manual")?;
    Ok(())
}

#[test]
fn implicit_fallback_target_survives_restart() -> Result<()> {
    let s = seeded()?;
    let before = git_rev_parse(&s.remote_path, "master")?;
    s.create_branch("feature")?;
    run_git_command(&s.local_path, &["push", "-u", "origin", "feature"])?;
    let second = s.create_second_clone("other")?;
    run_git_command(&second, &["checkout", "feature"])?;
    s.commit_file_in(&second, "file", "other", "other")?;
    run_git_command(&second, &["push", "origin", "feature"])?;
    s.commit_file("file", "feature", "feature")?;
    for _ in 0..2 {
        RepositorySynchronizer::new(
            &s.local_path,
            SyncConfig {
                conflict_branch: true,
                ..Default::default()
            },
        )?
        .sync(false)?;
    }
    assert_eq!(git_rev_parse(&s.remote_path, "master")?, before);
    assert!(s.get_current_branch()?.starts_with("git-sync/"));
    Ok(())
}

#[test]
fn return_refuses_a_branch_in_another_worktree() -> Result<()> {
    let (s, mut sync) = fallback_setup()?;
    let second = s.temp_dir.path().join("wt");
    run_git_command(
        &s.local_path,
        &["worktree", "add", second.to_str().unwrap(), "master"],
    )?;
    s.commit_file("new", "new", "new")?;
    assert!(sync.sync(false).is_err());
    assert_eq!(s.get_current_branch()?, "git-sync/test");
    run_git_command(&second, &["diff", "--cached", "--quiet"])?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn mandatory_clean_filter_runs_before_publication() -> Result<()> {
    let s = seeded()?;
    run_git_command(
        &s.local_path,
        &["config", "filter.test.clean", "tr a-z A-Z"],
    )?;
    run_git_command(
        &s.local_path,
        &["config", "filter.test.smudge", "tr A-Z a-z"],
    )?;
    run_git_command(&s.local_path, &["config", "filter.test.required", "true"])?;
    s.commit_file(".gitattributes", "*.txt filter=test\n", "attributes")?;
    std::fs::write(s.local_path.join("note.txt"), "lowercase")?;
    sync_repo(&s)?;
    let repo = git2::Repository::open_bare(&s.remote_path)?;
    assert_eq!(
        repo.revparse_single("master:note.txt")?
            .as_blob()
            .unwrap()
            .content(),
        b"LOWERCASE"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn first_push_retries_without_recreating_published_branch() -> Result<()> {
    let s = TestRepoSetup::new()?;
    std::fs::write(s.local_path.join("new"), "new")?;
    install_hook(&s, "pre-push", "exit 1")?;
    assert!(sync_repo(&s).is_err());
    std::fs::remove_file(s.local_path.join(".git/hooks/pre-push"))?;
    sync_repo(&s)?;
    assert_eq!(
        git_rev_parse(&s.local_path, "HEAD")?,
        git_rev_parse(&s.remote_path, "master")?
    );
    Ok(())
}

#[test]
fn unborn_local_head_must_not_report_success_with_remote_history() -> Result<()> {
    let s = TestRepoSetup::new()?;
    let second = s.create_second_clone("second")?;
    s.commit_file_in(&second, "file", "remote", "remote")?;
    s.push_from(&second)?;
    assert!(sync_repo(&s).is_err());
    Ok(())
}

#[test]
fn alternate_init_does_not_replace_default_config() -> Result<()> {
    let s = TestRepoSetup::new()?;
    let home = s.temp_dir.path();
    let default = home.join(".config/gitsync/config.toml");
    std::fs::create_dir_all(default.parent().unwrap())?;
    std::fs::write(&default, "original")?;
    assert!(cli(&s)
        .env("HOME", home)
        .args(["init", "--force"])
        .output()?
        .status
        .success());
    assert_eq!(std::fs::read_to_string(default)?, "original");
    assert!(home.join("config.toml").exists());
    Ok(())
}

#[test]
fn checks_do_not_clone_missing_checkout() -> Result<()> {
    let s = seeded()?;
    let missing = s.temp_dir.path().join("missing");
    std::fs::write(
        s.temp_dir.path().join("config.toml"),
        format!(
            "[[repositories]]\npath={missing:?}\nuri={:?}",
            s.remote_path
        ),
    )?;
    for args in [&["check"][..], &["sync", "--check-only"]] {
        let out = cli(&s).args(args).output()?;
        assert!(!missing.exists());
        assert!(!out.status.success());
    }
    Ok(())
}

#[test]
fn check_requires_selected_remote() -> Result<()> {
    let s = seeded()?;
    assert!(!cli(&s)
        .arg(&s.local_path)
        .args(["check", "--remote", "absent"])
        .output()?
        .status
        .success());
    Ok(())
}

#[cfg(unix)]
#[test]
fn rejected_hook_message_is_not_a_clean_tree() -> Result<()> {
    let s = seeded()?;
    install_hook(
        &s,
        "pre-commit",
        "echo 'pre-commit failed: nothing to commit until checks pass' >&2; exit 1",
    )?;
    std::fs::write(s.local_path.join("file"), "modified")?;
    assert!(sync_repo(&s).is_err());
    Ok(())
}

#[test]
fn push_with_narrow_fetch_mapping_updates_tracking_ref() -> Result<()> {
    let s = seeded()?;
    run_git_command(
        &s.local_path,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/other:refs/remotes/origin/other",
        ],
    )?;
    s.commit_file("file", "modified", "modified")?;
    sync_repo(&s)?;
    assert_eq!(
        git_rev_parse(&s.remote_path, "master")?,
        git_rev_parse(&s.local_path, "origin/master")?
    );
    Ok(())
}

#[test]
fn branch_and_tag_with_same_name_sync_independently() -> Result<()> {
    let s = seeded()?;
    run_git_command(&s.local_path, &["tag", "master"])?;
    s.commit_file("file", "modified", "modified")?;
    sync_repo(&s)?;
    assert_eq!(
        git_rev_parse(&s.remote_path, "master")?,
        git_rev_parse(&s.local_path, "HEAD")?
    );
    Ok(())
}

#[test]
fn clone_does_not_set_push_remote_on_unrelated_short_branch() -> Result<()> {
    let s = seeded()?;
    run_git_command(&s.local_path, &["push", "origin", "master:team/notes"])?;
    run_git_command(
        &s.remote_path,
        &["symbolic-ref", "HEAD", "refs/heads/team/notes"],
    )?;
    let path = s.temp_dir.path().join("new-clone");
    let out = cli(&s)
        .arg(&path)
        .env("GIT_SYNC_REPOSITORY", &s.remote_path)
        .arg("sync")
        .output()?;
    assert!(out.status.success(), "{out:?}");
    assert!(git2::Repository::open(&path)?
        .config()?
        .get_string("branch.notes.pushRemote")
        .is_err());
    Ok(())
}

#[test]
fn unstaged_removal_is_a_local_change() -> Result<()> {
    let s = seeded()?;
    std::fs::remove_file(s.local_path.join("file"))?;
    let sync = RepositorySynchronizer::new(&s.local_path, SyncConfig::default())?;
    assert!(sync.has_local_changes()?);
    Ok(())
}

#[cfg(unix)]
#[test]
fn fallback_history_keeps_changes_from_the_original_branch() -> Result<()> {
    let (setup, mut sync) = conflicting_checkout()?;
    std::fs::write(setup.local_path.join("pending"), "edit")?;
    sync.sync_recorded(None)?;
    let history = gitsync::sync::history::History::read(&setup.local_path)?;
    assert!(history.entries[0].branch.starts_with("git-sync/"));
    assert_eq!(history.entries[0].changes.added, 1);
    Ok(())
}
