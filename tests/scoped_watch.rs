mod common;

use anyhow::Result;
use common::{TestRepoSetup, Watch};
use gitsync::{SyncConfig, WatchConfig};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

#[tokio::test]
async fn scoped_watch_ignores_events_outside_selected_paths() -> Result<()> {
    let setup = TestRepoSetup::new()?;
    setup.commit_file("README.md", "# Initial\n", "Initial commit")?;
    fs::create_dir_all(setup.local_path.join("sessions"))?;
    setup.commit_file("sessions/.keep", "", "Add sessions directory")?;
    setup.push()?;
    let second_clone = setup.create_second_clone("second")?;

    let watch_config = WatchConfig {
        debounce_ms: 100,
        min_interval_ms: 200,
        sync_on_start: false,
        watch_paths: vec![PathBuf::from("sessions")],
        ..Default::default()
    };
    let sync_config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Scoped watch sync".to_string()),
        remote_name: "origin".to_string(),
        branch_name: "master".to_string(),
        conflict_branch: false,
        target_branch: None,
    };
    let watch = Watch::start(&setup, sync_config, watch_config, None).await?;
    fs::write(setup.local_path.join("outside.txt"), "outside\n")?;
    // A negative assertion needs an observation window. Fail immediately
    // if the watcher starts a sync for the outside event.
    assert!(
        tokio::time::timeout(
            Duration::from_millis(800),
            watch.wait_for("Changes detected, triggering sync")
        )
        .await
        .is_err(),
        "unexpected sync or watcher exit"
    );
    setup.pull_in(&second_clone)?;
    assert!(
        !second_clone.join("outside.txt").exists(),
        "an event outside the configured watch paths triggered a sync"
    );

    fs::write(setup.local_path.join("sessions/inside.txt"), "inside\n")?;
    setup.wait_for_push(&second_clone).await?;
    setup.assert_file_content_in(&second_clone, "sessions/inside.txt", "inside\n")?;

    watch.stop().await;
    Ok(())
}
