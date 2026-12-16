#![cfg(target_os = "macos")]

use std::process::Command;

#[test]
fn swift_menu_state_notifications_and_service_commands() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let binary = dir.path().join("MenuTests");
    let build = Command::new("xcrun")
        .args([
            "swiftc",
            "-swift-version",
            "6",
            "-warnings-as-errors",
            "macos/MenuCore.swift",
            "tests/MenuTests.swift",
            "-o",
        ])
        .arg(&binary)
        .output()?;
    anyhow::ensure!(build.status.success(), "{build:?}");
    let result = Command::new(binary).current_dir(dir.path()).output()?;
    anyhow::ensure!(result.status.success(), "{result:?}");
    Ok(())
}
