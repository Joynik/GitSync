mod common;

use anyhow::Result;
use common::{run_git_command, TestRepoSetup};
use gitsync::{RepositorySynchronizer, SyncConfig, SyncError};
use std::fs;

#[test]
fn handle_file_deleted_remotely() -> Result<()> {
    let setup = TestRepoSetup::new()?;

    // Create files
    setup.commit_file("keep.txt", "Keep this\n", "Add files")?;
    setup.commit_file("delete.txt", "Delete this\n", "Add delete file")?;
    setup.push()?;

    let second = setup.create_second_clone("second")?;

    // Delete file remotely
    fs::remove_file(second.join("delete.txt"))?;
    run_git_command(&second, &["add", "-A"])?;
    run_git_command(&second, &["commit", "-m", "Delete file"])?;
    setup.push_from(&second)?;

    // Modify locally
    setup.commit_file("delete.txt", "Modified locally\n", "Modify file")?;

    let config = SyncConfig {
        sync_new_files: true,
        skip_hooks: false,
        commit_message: Some("Sync deletion conflict".to_string()),
        remote_name: "origin".to_string(),
        branch_name: "master".to_string(),
        conflict_branch: false,
        target_branch: None,
    };

    let mut sync = RepositorySynchronizer::new_with_detected_branch(&setup.local_path, config)?;
    let before = setup.tips()?;
    let outcome = sync.sync(false);
    assert!(
        matches!(outcome, Err(SyncError::ManualInterventionRequired { .. })),
        "unexpected result {outcome:?}"
    );
    setup.assert_conflict_preserved(before, "delete.txt", b"Modified locally\n")?;
    setup.assert_file_content("keep.txt", "Keep this\n")?;
    Ok(())
}
