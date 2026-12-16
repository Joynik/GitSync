mod common;

use anyhow::Result;
use common::{TestRepoSetup, Watch};
use gitsync::{SyncConfig, WatchConfig};
use std::fs;
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn continuous_changes_do_not_starve_debounce() -> Result<()> {
    // Set up repositories
    let setup = TestRepoSetup::new()?;

    // Create initial commit and push
    setup.commit_file("README.md", "# Initial\n", "Initial commit")?;
    setup.push()?;

    // Create a second clone to observe remote state
    let second_clone = setup.create_second_clone("second")?;

    // Start watch mode in a background task with small debounce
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
        debounce_ms: 100, // short debounce to make behavior visible
        min_interval_ms: 200,
        sync_on_start: false,
        dry_run: false,
        ..Default::default()
    };

    let watch = Watch::start(&setup, sync_config, watch_config, None).await?;

    // Continuously modify a file faster than the debounce window.
    // While changes are continuous, we should still make progress (no starvation).
    let burst_file = setup.local_path.join("burst.txt");
    let writer = tokio::spawn({
        let burst_file = burst_file.clone();
        async move {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(3) {
                fs::write(&burst_file, format!("tick at {:?}\n", Instant::now()))?;
                tokio::time::sleep(Duration::from_millis(40)).await; // keep events flowing
            }
            Result::<()>::Ok(())
        }
    });

    setup.wait_for_push(&second_clone).await?;
    let observed = fs::read_to_string(second_clone.join("burst.txt"))?;
    assert!(observed.starts_with("tick at "));
    assert!(
        !writer.is_finished(),
        "sync did not progress during the burst"
    );
    writer.await??;
    watch.stop().await;
    Ok(())
}
