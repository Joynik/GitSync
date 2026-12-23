mod common;

use anyhow::Result;
use common::{TestRepoSetup, Watch};
use gitsync::{SyncConfig, WatchConfig};
use std::fs;

#[tokio::test]
async fn gitignored_files_not_synced() -> Result<()> {
    // Setup repositories
    let setup = TestRepoSetup::new()?;

    // Create gitignore
    setup.commit_file(".gitignore", "*.log\nbuild/\nsecret*\n", "Add gitignore")?;
    setup.push()?;

    // Create a second clone
    let second_clone = setup.create_second_clone("second")?;

    // Start watch mode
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

    // Create both ignored and non-ignored files
    fs::write(setup.local_path.join("debug.log"), "Log content\n")?;
    fs::write(setup.local_path.join("secret_key.txt"), "Secret\n")?;
    fs::create_dir_all(setup.local_path.join("build"))?;
    fs::write(setup.local_path.join("build/output.txt"), "Build output\n")?;
    fs::write(setup.local_path.join("normal.txt"), "Normal file\n")?;

    setup.wait_for_push(&second_clone).await?;
    setup.assert_file_content_in(&second_clone, "normal.txt", "Normal file\n")?;

    // Verify only non-ignored files were omitted from the clone after sync.
    assert!(
        !second_clone.join("debug.log").exists(),
        "Log file should not be synced"
    );
    assert!(
        !second_clone.join("secret_key.txt").exists(),
        "Secret file should not be synced"
    );
    assert!(
        !second_clone.join("build").exists(),
        "Build directory should not be synced"
    );

    watch.stop().await;

    Ok(())
}

#[tokio::test]
async fn audit_tracked_file_matching_ignore_rule_triggers_push() -> Result<()> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("tracked.log", "initial", "tracked")?;
    setup.commit_file(".gitignore", "*.log\n", "ignore")?;
    setup.push()?;
    let other = setup.create_second_clone("other")?;
    let watch = Watch::start(
        &setup,
        SyncConfig::default(),
        WatchConfig {
            sync_on_start: false,
            periodic_sync_interval_ms: None,
            ..Default::default()
        },
        None,
    )
    .await?;
    fs::write(setup.local_path.join("tracked.log"), "edited")?;
    setup.wait_for_push(&other).await?;
    setup.assert_file_content_in(&other, "tracked.log", "edited")?;
    watch.stop().await;
    Ok(())
}
