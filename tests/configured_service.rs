#![cfg(unix)]

use anyhow::{bail, Result};
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn isolated_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env_remove("GIT_SYNC_DIRECTORY")
        .env_remove("GIT_SYNC_REMOTE")
        .env("GIT_SYNC_NO_MENU", "1");
    cmd
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = isolated_command("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()?;
    if !output.status.success() {
        bail!("git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn wait_for(description: &str, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !predicate() {
        assert!(Instant::now() < deadline, "{description}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn service_reloads_prepares_and_resumes_after_a_merge_conflict() -> Result<()> {
    let root = tempfile::tempdir()?;
    let remote = root.path().join("remote.git");
    let first = root.path().join("first");
    let second = root.path().join("second");
    let blocked = root.path().join("blocked");
    let config = root.path().join("config.toml");
    let log = root.path().join("errors.log");
    git(
        root.path(),
        &[
            "init",
            "--bare",
            "--initial-branch=main",
            remote.to_str().unwrap(),
        ],
    )?;
    fs::create_dir(&first)?;
    fs::write(first.join("shared.txt"), "initial text\n")?;
    fs::write(first.join(".gitignore"), "*.secret\n")?;
    fs::write(first.join("local.secret"), "local only\n")?;

    let _first_service = Service(
        isolated_command(env!("CARGO_BIN_EXE_gitsync"))
            .args([
                "--config",
                config.to_str().unwrap(),
                "watch",
                "--interval",
                "1",
            ])
            .stdout(Stdio::null())
            .spawn()?,
    );
    wait_for("initial template", || config.exists());
    fs::write(&config, "[broken")?;
    wait_for("clear TOML error", || {
        fs::read_to_string(&log).is_ok_and(|text| text.contains("Invalid TOML"))
    });
    fs::write(
        &config,
        format!(
            "# custom configuration\n[defaults]\nsync_interval = 7 # keep this\n[[repositories]]\nname = \"BM\"\npath = {:?}\nuri = {:?}\n",
            first, remote
        ),
    )?;
    wait_for("first publish on main", || {
        git(&remote, &["show", "main:shared.txt"]).is_ok_and(|text| text == "initial text\n")
    });
    let migrated = fs::read_to_string(&config)?;
    assert!(migrated.contains("create = false"));
    assert!(migrated.contains("sync_interval = 7 # keep this"));
    assert!(migrated.contains("# custom configuration"));
    assert!(git(&remote, &["show", "main:local.secret"]).is_err());

    fs::create_dir(&second)?;
    fs::create_dir(&blocked)?;
    fs::write(blocked.join("keep.txt"), "do not touch")?;
    let second_config_dir = root.path().join("second-config");
    fs::create_dir(&second_config_dir)?;
    let second_config = second_config_dir.join("config.toml");
    let second_log = second_config_dir.join("errors.log");
    fs::write(&second_config, format!("[[repositories]]\nname = \"BM\"\npath = {:?}\nuri = {:?}\ncreate = true\n[[repositories]]\npath = {:?}\nuri = {:?}\n", second, remote, blocked, remote))?;
    let second_service = Service(
        isolated_command(env!("CARGO_BIN_EXE_gitsync"))
            .args([
                "--config",
                second_config.to_str().unwrap(),
                "watch",
                "--interval",
                "1",
            ])
            .stdout(Stdio::null())
            .spawn()?,
    );
    wait_for("second checkout matches the remote", || {
        fs::read_to_string(second.join("shared.txt")).is_ok_and(|text| text == "initial text\n")
    });
    wait_for("populated directory is rejected", || {
        fs::read_to_string(&second_log)
            .is_ok_and(|text| text.contains("Local folder contains files"))
    });
    assert_eq!(
        fs::read_to_string(blocked.join("keep.txt"))?,
        "do not touch"
    );
    assert!(!blocked.join(".git").exists());

    let second_pid = second_service.0.id().to_string();
    assert!(Command::new("kill")
        .args(["-STOP", &second_pid])
        .status()?
        .success());
    fs::write(second.join("shared.txt"), "Second version\n")?;
    git(&second, &["commit", "-am", "Second edit"])?;
    fs::write(first.join("shared.txt"), "First version\n")?;
    wait_for("first version from the online computer", || {
        git(&remote, &["show", "main:shared.txt"]).is_ok_and(|text| text == "First version\n")
    });
    assert!(Command::new("kill")
        .args(["-CONT", &second_pid])
        .status()?
        .success());
    wait_for("conflict instructions name the folder and file", || {
        fs::read_to_string(&second_log).is_ok_and(|text| {
            text.contains("\"BM\"")
                && text.contains("shared.txt")
                && text.contains("git checkout --theirs")
        })
    });
    let conflicted = [&first, &second]
        .into_iter()
        .find(|path| path.join(".git/MERGE_HEAD").exists())
        .expect("a pending merge");
    fs::write(conflicted.join("shared.txt"), "Resolved\n")?;
    git(conflicted, &["add", "--", "shared.txt"])?;
    git(conflicted, &["commit", "--no-edit"])?;
    wait_for("both computers receive the resolution", || {
        [&first, &second].into_iter().all(|path| {
            fs::read_to_string(path.join("shared.txt")).is_ok_and(|text| text == "Resolved\n")
        })
    });
    wait_for("only the other folder's active error remains", || {
        fs::read_to_string(&second_log).is_ok_and(|text| {
            text.contains("Local folder contains files") && !text.contains("git checkout --theirs")
        })
    });
    assert!(fs::read_to_string(&log)?.is_empty());
    fs::remove_file(first.join("shared.txt"))?;
    wait_for("deletion reaches the other computer", || {
        !second.join("shared.txt").exists()
    });
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn status_reports_the_watch_process_and_rejects_invalid_snapshots() -> Result<()> {
    let root = tempfile::tempdir()?;
    let config = root.path().join("custom.toml");
    let snapshot = config.with_added_extension("status.json");
    let command = || {
        let mut command = isolated_command(env!("CARGO_BIN_EXE_gitsync"));
        command.args(["--config"]).arg(&config);
        command
    };
    let status = || command().args(["status", "--json"]).output();
    let check_error = |message: &str| -> Result<()> {
        let output = status()?;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(stderr.contains(message), "{stderr}");
        Ok(())
    };

    check_error("No watch service status")?;
    assert!(!config.exists());
    fs::write(&config, "")?;
    let mut service = Service(command().arg("watch").stdout(Stdio::null()).spawn()?);
    wait_for("watch snapshot", || snapshot.is_file());

    let output = status()?;
    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout)?,
        serde_json::json!({ "version": env!("CARGO_PKG_VERSION"), "pid": service.0.id() })
    );
    let mut saved: serde_json::Value = serde_json::from_slice(&fs::read(&snapshot)?)?;
    assert!(saved["repositories"].is_object());

    service.0.kill()?;
    service.0.wait()?;
    check_error("Stale service status")?;

    // A different live process can occupy the PID from a stale snapshot.
    saved["pid"] = serde_json::json!(std::process::id());
    saved["process_start"] = serde_json::json!("previous-process-start");
    fs::write(&snapshot, serde_json::to_vec(&saved)?)?;
    check_error("Stale service status")?;

    fs::write(&snapshot, b"{broken")?;
    check_error("Invalid service status")?;
    Ok(())
}

fn watch_command(config: &Path) -> Command {
    let mut cmd = isolated_command(env!("CARGO_BIN_EXE_gitsync"));
    cmd.arg("--config").arg(config).env("RUST_LOG", "info");
    cmd
}

fn checkout(root: &Path) -> Result<()> {
    git(root, &["init", "--bare", "--initial-branch=main", "remote"])?;
    git(
        root,
        &["clone", root.join("remote").to_str().unwrap(), "local"],
    )?;
    let local = root.join("local");
    fs::write(local.join("file"), "initial")?;
    git(&local, &["add", "file"])?;
    git(&local, &["commit", "-m", "initial"])?;
    git(&local, &["push", "-u", "origin", "main"])?;
    fs::write(
        root.join("config.toml"),
        format!(
            "[[repositories]]\npath = {:?}\nuri = {:?}\n",
            local,
            root.join("remote")
        ),
    )?;
    Ok(())
}

fn check_ignored_collision(diverged: bool) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    git(root, &["clone", "remote", "other"])?;
    let other = root.join("other");
    fs::write(other.join("notes"), "incoming")?;
    git(&other, &["add", "notes"])?;
    git(&other, &["commit", "-m", "incoming"])?;
    git(&other, &["push"])?;
    let local = root.join("local");
    if diverged {
        git(&local, &["commit", "--allow-empty", "-m", "independent"])?;
    }
    let before = git(&local, &["rev-parse", "HEAD"])?;
    fs::write(local.join(".git/info/exclude"), "notes\n")?;
    fs::write(local.join("notes"), "private")?;
    let _service = Service(
        watch_command(&root.join("config.toml"))
            .arg("watch")
            .stdout(Stdio::null())
            .spawn()?,
    );
    wait_for("report collision", || {
        fs::read_to_string(root.join("errors.log")).is_ok_and(|log| log.contains("notes"))
    });
    assert_eq!(fs::read_to_string(local.join("notes"))?, "private");
    assert_eq!(git(&local, &["rev-parse", "HEAD"])?, before);
    Ok(())
}

#[test]
fn service_preserves_ignored_files_on_fast_forward() -> Result<()> {
    check_ignored_collision(false)
}

#[test]
fn service_preserves_ignored_files_on_three_way_merge() -> Result<()> {
    check_ignored_collision(true)
}

#[test]
fn preview_leaves_config_status_and_log_untouched() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let config = root.join("config.toml");
    let snapshot = config.with_added_extension("status.json");
    let log = root.join("errors.log");
    let output = root.join("output");
    fs::write(&config, "# original")?;
    fs::write(&snapshot, "active")?;
    fs::write(&log, "previous error")?;
    let _preview = Service(
        watch_command(&config)
            .args(["watch", "--dry-run"])
            .stdout(fs::File::create(&output)?)
            .spawn()?,
    );
    wait_for("preview loaded config", || {
        fs::read_to_string(&output).is_ok_and(|text| text.contains("Waiting for repositories"))
    });
    assert_eq!(fs::read_to_string(config)?, "# original");
    assert_eq!(fs::read_to_string(snapshot)?, "active");
    assert_eq!(fs::read_to_string(log)?, "previous error");
    Ok(())
}

#[test]
fn event_only_watch_rechecks_push_url_after_startup() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    git(root, &["clone", "--bare", "remote", "other"])?;
    let local = root.join("local");
    let output = root.join("output");
    let _watch = Service(
        watch_command(&root.join("config.toml"))
            .arg(&local)
            .args([
                "watch",
                "--interval",
                "0",
                "--min-interval",
                "0",
                "--debounce",
                "0.05",
            ])
            .stdout(fs::File::create(&output)?)
            .spawn()?,
    );
    let logged = |msg: &str| fs::read_to_string(&output).is_ok_and(|s| s.contains(msg));
    wait_for("initial sync", || logged("Sync completed successfully"));
    git(
        &local,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            root.join("other").to_str().unwrap(),
        ],
    )?;
    fs::write(local.join("file"), "edited")?;
    wait_for("destination check on event", || logged("TOML address"));
    assert_eq!(git(&root.join("other"), &["show", "main:file"])?, "initial");
    assert_eq!(git(&local, &["show", "HEAD:file"])?, "initial");
    Ok(())
}

#[test]
fn preview_does_not_commit_push_or_clone_configured_repositories() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let local = root.join("local");
    let remote = root.join("remote");
    let missing = root.join("missing");
    let config = root.join("config.toml");
    let original = format!(
        "{}\n[[repositories]]\npath = {missing:?}\nuri = {remote:?}\ncreate = true\n",
        fs::read_to_string(&config)?
    );
    fs::write(&config, &original)?;
    fs::write(local.join("file"), "private edit")?;
    let before = git(&local, &["rev-parse", "HEAD"])?;
    let output = root.join("preview");
    let _preview = Service(
        watch_command(&config)
            .args(["watch", "--dry-run"])
            .stdout(fs::File::create(&output)?)
            .spawn()?,
    );
    wait_for("both preview workers processed their repositories", || {
        fs::read_to_string(&output).is_ok_and(|text| {
            text.contains("DRY RUN: Would perform sync now")
                && text.contains("No Git checkout available")
        })
    });
    assert_eq!(git(&local, &["rev-parse", "HEAD"])?, before);
    assert_eq!(git(&remote, &["rev-parse", "main"])?, before);
    assert_eq!(fs::read_to_string(local.join("file"))?, "private edit");
    assert_eq!(git(&local, &["status", "--porcelain"])?, " M file\n");
    assert!(!missing.try_exists()?);
    assert_eq!(fs::read_to_string(&config)?, original);
    assert!(!config.with_added_extension("status.json").try_exists()?);
    assert!(!root.join("errors.log").try_exists()?);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn homebrew_upgrade_waits_for_push_and_preserves_watch_arguments() -> Result<()> {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let old = root.join("Cellar/gitsync/0.1.0");
    let new = root.join("Cellar/gitsync/0.2.0");
    for path in [&old, &new, root] {
        fs::create_dir_all(path.join("bin"))?;
    }
    fs::create_dir(root.join("opt"))?;
    let link = root.join("opt/gitsync");
    symlink(&old, &link)?;
    fs::write(root.join("bin/brew"), "")?;
    let binary = old.join("bin/gitsync");
    fs::copy(env!("CARGO_BIN_EXE_gitsync"), &binary)?;
    let install = |path: std::path::PathBuf, body: &str| -> Result<()> {
        fs::write(&path, body)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        Ok(())
    };
    install(
        new.join("bin/gitsync"),
        r#"#!/bin/sh
printf '%s\n' "$$" "$@" > "$FIXTURE/args.tmp"
mv "$FIXTURE/args.tmp" "$FIXTURE/args"
"#,
    )?;
    install(
        root.join("remote/hooks/pre-receive"),
        r#"#!/bin/sh
touch "$FIXTURE/pushing"
for i in $(seq 1 150); do
    if test -f "$FIXTURE/release"; then exit 0; fi
    sleep 0.1
done
exit 1
"#,
    )?;
    fs::write(root.join("local/file"), "pending")?;
    let config = root.join("config.toml");
    let log = root.join("output");
    let mut service = Service(
        Command::new(binary)
            .arg("--config")
            .arg(&config)
            .args(["watch", "--interval", "0"])
            .env("FIXTURE", root)
            .env("GIT_SYNC_NO_MENU", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("RUST_LOG", "info")
            .env_remove("GIT_SYNC_DIRECTORY")
            .env_remove("GIT_SYNC_REMOTE")
            .stdout(fs::File::create(&log)?)
            .spawn()?,
    );
    wait_for("push started", || root.join("pushing").exists());
    fs::remove_file(&link)?;
    symlink(&new, &link)?;
    wait_for("service noticed upgrade", || {
        fs::read_to_string(&log).is_ok_and(|s| s.contains("Homebrew update detected"))
    });
    assert!(!root.join("args").try_exists()?);
    assert_eq!(
        git(&root.join("remote"), &["show", "main:file"])?,
        "initial"
    );
    fs::write(root.join("release"), "")?;
    wait_for("replacement process exited", || {
        service.0.try_wait().unwrap().is_some()
    });
    assert!(service.0.wait()?.success());
    assert_eq!(
        fs::read_to_string(root.join("args"))?,
        format!(
            "{}\n--config\n{}\nwatch\n--interval\n0\n",
            service.0.id(),
            config.display()
        )
    );
    assert_eq!(
        git(&root.join("remote"), &["show", "main:file"])?,
        "pending"
    );
    Ok(())
}
