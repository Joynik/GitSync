mod common;

use anyhow::Result;
use common::{TestRepoSetup, Watch};
use gitsync::{SyncConfig, WatchConfig};
use std::fs;
use std::process::Command;

#[tokio::test]
async fn retryable_initial_sync_error_keeps_watch_running() -> Result<()> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("README.md", "# Initial\n", "Initial commit")?;
    setup.push()?;

    let status = Command::new("git")
        .current_dir(&setup.local_path)
        .args(["checkout", "--detach", "HEAD"])
        .status()?;
    assert!(status.success(), "Failed to detach HEAD");

    let sync_config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Auto-sync: {hostname} at {timestamp}".to_string()),
        remote_name: "origin".to_string(),
        branch_name: "master".to_string(),
        conflict_branch: false,
        target_branch: None,
    };
    let watch_config = WatchConfig {
        debounce_ms: 100,
        min_interval_ms: 200,
        sync_on_start: true,
        dry_run: false,
        ..Default::default()
    };

    let watch = Watch::start(&setup, sync_config, watch_config, None).await?;
    watch.wait_for("Sync failed: detached HEAD").await?;
    watch.stop().await;
    Ok(())
}

#[tokio::test]
async fn sync_stuck_after_error_during_watch() -> Result<()> {
    // Set up repositories
    let setup = TestRepoSetup::new()?;

    // Create initial commit and push
    setup.commit_file("README.md", "# Initial\n", "Initial commit")?;
    setup.push()?;

    // Create a second clone to observe remote state
    let second_clone = setup.create_second_clone("second")?;

    // Put local repo into a state that makes sync() return an error (detached HEAD)
    let status = Command::new("git")
        .current_dir(&setup.local_path)
        .args(["checkout", "--detach", "HEAD"])
        .status()?;
    assert!(status.success(), "Failed to detach HEAD");

    // Start watch mode in a background task
    let sync_config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Auto-sync: {hostname} at {timestamp}".to_string()),
        remote_name: "origin".to_string(),
        branch_name: "master".to_string(),
        conflict_branch: false,
        target_branch: None,
    };

    let watch_config = WatchConfig {
        debounce_ms: 100,
        min_interval_ms: 200,
        sync_on_start: false,
        dry_run: false,
        ..Default::default()
    };

    let watch = Watch::start(&setup, sync_config, watch_config, None).await?;

    // Create a file to trigger sync
    let fname = "deadlock.txt";
    fs::write(setup.local_path.join(fname), "content\n")?;

    watch.wait_for("Sync failed: detached HEAD").await?;

    // Repair repo state (reattach to master) so future syncs should be allowed
    let status = Command::new("git")
        .current_dir(&setup.local_path)
        .args(["checkout", "-f", "master"]) // force to avoid conflicts
        .status()?;
    assert!(status.success(), "Failed to reattach to master");

    // Nudge the watcher with another change after repair to ensure pending
    std::fs::write(setup.local_path.join(fname), "content2\n")?;

    setup.wait_for_push(&second_clone).await?;
    setup.assert_file_content_in(&second_clone, fname, "content2\n")?;

    watch.stop().await;
    Ok(())
}
