mod common;

use anyhow::{Context, Result};
use common::{TestRepoSetup, Watch};
use gitsync::{SyncConfig, WatchConfig};

#[tokio::test]
async fn periodic_sync_works() -> Result<()> {
    // Setup repositories
    let setup = TestRepoSetup::new()?;

    // Create initial commit
    setup.commit_file("README.md", "# Periodic Sync\n", "Initial")?;
    setup.push()?;

    // Create a second clone and make a change there
    let second_clone = setup.create_second_clone("second")?;

    // Start watch mode with periodic sync
    let sync_config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Periodic sync: {hostname} at {timestamp}".to_string()),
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

    let watch = Watch::start(&setup, sync_config, watch_config, Some(1000)).await?;

    // Make a change in the second clone and push
    setup.commit_file_in(
        &second_clone,
        "remote_change.txt",
        "From remote\n",
        "Remote change",
    )?;
    setup.push_from(&second_clone)?;

    // A file can appear before checkout finishes writing it. The local branch
    // advances only after checkout, so wait for the exact commit we pushed.
    let expected = git2::Repository::open(&second_clone)?.refname_to_id("HEAD")?;
    let local = git2::Repository::open(&setup.local_path)?;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while local.refname_to_id("refs/heads/master")? != expected {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        Result::<()>::Ok(())
    })
    .await
    .with_context(|| format!("Periodic sync did not advance master to {expected}"))??;

    // Verify the change was pulled
    setup.assert_file_content("remote_change.txt", "From remote\n")?;

    watch.stop().await;

    Ok(())
}
