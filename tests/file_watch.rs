mod common;

use anyhow::Result;
use common::{TestRepoSetup, Watch};
use gitsync::{SyncConfig, WatchConfig};
use std::fs;

#[tokio::test]
async fn file_changes_trigger_sync() -> Result<()> {
    // Setup repositories
    let setup = TestRepoSetup::new()?;

    // Create initial commit and push
    setup.commit_file("README.md", "# Initial\n", "Initial commit")?;
    setup.push()?;

    // Create a second clone to verify syncs
    let second_clone = setup.create_second_clone("second")?;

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
        debounce_ms: 100, // Short debounce for testing
        min_interval_ms: 200,
        sync_on_start: false,
        dry_run: false,
        ..Default::default()
    };

    let watch = Watch::start(&setup, sync_config, watch_config, None).await?;

    // Create a new file
    fs::write(
        setup.local_path.join("newfile.txt"),
        "Content added during watch\n",
    )?;

    setup.wait_for_push(&second_clone).await?;
    setup.assert_file_content_in(&second_clone, "newfile.txt", "Content added during watch\n")?;

    watch.stop().await;

    Ok(())
}
