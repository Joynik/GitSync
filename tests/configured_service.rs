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

#[test]
fn preserves_unrelated_log_and_keeps_config_out_of_commits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let config = root.join("local/config.toml");
    fs::rename(root.join("config.toml"), &config)?;
    let log = root.join("local/errors.log");
    fs::write(&log, "unrelated")?;
    let output = root.join("stdout");
    let _service = Service(
        watch_command(&config)
            .args(["watch", "--interval", "0"])
            .stdout(fs::File::create(&output)?)
            .spawn()?,
    );
    wait_for("status published", || {
        config.with_added_extension("status.json").exists()
    });
    assert_eq!(fs::read_to_string(&log)?, "unrelated");
    wait_for("unsafe directory reported", || {
        fs::read_to_string(&output).is_ok_and(|s| s.contains("outside the repository"))
    });
    assert_eq!(
        git(&root.join("remote"), &["ls-tree", "--name-only", "main"])?,
        "file\n"
    );
    Ok(())
}

#[test]
fn service_does_not_push_after_pure_fast_forward() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    git(root, &["clone", "remote", "other"])?;
    fs::write(root.join("other/file"), "remote")?;
    git(&root.join("other"), &["commit", "-am", "next"])?;
    git(&root.join("other"), &["push"])?;
    let hook = root.join("local/.git/hooks/pre-push");
    fs::write(&hook, "#!/bin/sh\ntouch .git/extra-push\nexit 1\n")?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    let config = root.join("config.toml");
    let _service = Service(
        watch_command(&config)
            .arg("watch")
            .stdout(Stdio::null())
            .spawn()?,
    );
    wait_for("completed", || {
        fs::read_to_string(root.join("local/file")).is_ok_and(|x| x == "remote")
            && fs::read_to_string(config.with_added_extension("status.json"))
                .is_ok_and(|x| x.contains("\"syncing\":false"))
    });
    assert!(!root.join("local/.git/extra-push").exists());
    Ok(())
}

#[test]
fn service_handles_termination_during_hook() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let hook = root.join("local/.git/hooks/pre-push");
    fs::write(&hook, "#!/bin/sh\ntouch .git/busy\nsleep 2\n")?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    fs::write(root.join("local/file"), "pending")?;
    let mut service = Service(
        watch_command(&root.join("config.toml"))
            .arg("watch")
            .stdout(Stdio::null())
            .spawn()?,
    );
    wait_for("hook running", || root.join("local/.git/busy").exists());
    assert!(Command::new("kill")
        .arg("-TERM")
        .arg(service.0.id().to_string())
        .status()?
        .success());
    assert_eq!(service.0.wait()?.code(), Some(143));
    assert_eq!(
        git(&root.join("remote"), &["show", "main:file"])?,
        "initial"
    );
    Ok(())
}

#[test]
fn reload_keeps_pending_work_when_only_a_comment_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let config = root.join("config.toml");
    let output = root.join("watch.log");
    let _service = Service(
        watch_command(&config)
            .args([
                "watch",
                "--interval",
                "0",
                "--no-initial-sync",
                "--debounce",
                "2",
            ])
            .stdout(fs::File::create(&output)?)
            .spawn()?,
    );
    wait_for("ready", || {
        fs::read_to_string(&output).is_ok_and(|s| s.contains("Watching for changes"))
    });
    fs::write(root.join("local/file"), "queued")?;
    let updated = fs::read_to_string(&config)? + "\n# note\n";
    fs::write(&config, updated)?;
    wait_for("queued update", || {
        git(&root.join("remote"), &["show", "main:file"]).is_ok_and(|s| s == "queued")
    });
    assert_eq!(
        fs::read_to_string(&output)?
            .matches("Watching for changes")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn preview_limits_history_and_confirmation_are_consistent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let config = root.join("config.toml");
    let local = root.join("local");
    let run = |args: &[&str]| watch_command(&config).arg(&local).args(args).output();
    let old = git(&local, &["rev-parse", "HEAD"])?;
    fs::write(&config,format!("[defaults]\nmax_deleted_files=1\nexclude_patterns=['*.skip']\n[[repositories]]\npath={local:?}\n"))?;
    fs::remove_file(local.join("file"))?;
    fs::write(local.join("private.skip"), "excluded")?;
    let preview = run(&["sync", "--preview"])?;
    assert!(preview.status.success(), "{preview:?}");
    let report = String::from_utf8(preview.stdout)?;
    assert!(
        report.contains("Deleted: 1")
            && report.contains("Excluded: 1")
            && report.contains("Deletion guard"),
        "{report}"
    );
    assert!(!local.join(".git/gitsync-history.json").exists());
    assert!(!run(&["sync"])?.status.success());
    assert_eq!(old, git(&local, &["rev-parse", "HEAD"])?);
    git(&local, &["diff", "--cached", "--quiet"])?;
    assert!(run(&["sync", "--allow-deletions"])?.status.success());
    assert!(git(&root.join("remote"), &["ls-tree", "--name-only", "main"])?.is_empty());
    let json: serde_json::Value = serde_json::from_slice(&run(&["history", "--json"])?.stdout)?;
    let entries = json.as_object().unwrap().values().next().unwrap()["entries"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["changes"]["deleted"], 1);
    assert_eq!(entries[0]["result"], "ok");
    assert!(run(&["doctor"])?.status.success());
    Ok(())
}

#[test]
fn preview_fetches_new_commits_outside_original_repository() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let local = root.join("local");
    let old = git(&local, &["rev-parse", "origin/main"])?;
    git(root, &["clone", "remote", "other"])?;
    fs::write(root.join("other/file"), "other")?;
    git(&root.join("other"), &["commit", "-am", "change"])?;
    git(&root.join("other"), &["push"])?;
    let preview = watch_command(&root.join("config.toml"))
        .arg(&local)
        .args(["sync", "--preview"])
        .output()?;
    assert!(preview.status.success(), "{preview:?}");
    assert!(String::from_utf8(preview.stdout)?.contains("Incoming: 1"));
    assert_eq!(git(&local, &["rev-parse", "origin/main"])?, old);
    assert_eq!(fs::read_to_string(local.join("file"))?, "initial");
    Ok(())
}

#[test]
fn offline_commits_wait_for_the_same_remote_and_resume() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let config = root.join("config.toml");
    let local = root.join("local");
    git(&local, &["config", "user.name", "Test"])?;
    git(&local, &["config", "user.email", "test@example.com"])?;
    let run = || watch_command(&config).arg(&local).arg("sync").output();
    let before = git(&local, &["rev-parse", "HEAD"])?;
    fs::rename(root.join("remote"), root.join("away"))?;
    fs::write(local.join("file"), "offline")?;
    assert!(!run()?.status.success());
    assert_eq!(git(&local, &["rev-parse", "HEAD"])?, before);
    fs::write(
        &config,
        fs::read_to_string(&config)? + "\noffline_commits=true\n",
    )?;
    assert!(!run()?.status.success());
    assert_ne!(git(&local, &["rev-parse", "HEAD"])?, before);
    fs::rename(root.join("away"), root.join("remote"))?;
    assert!(run()?.status.success());
    assert_eq!(
        git(&root.join("remote"), &["show", "main:file"])?,
        "offline"
    );
    Ok(())
}

#[test]
fn size_and_percentage_guards_block_unattended_publication() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let config = root.join("config.toml");
    let local = root.join("local");
    fs::write(
        &config,
        fs::read_to_string(&config)? + "\nmax_file_size_mb=1\nmax_deleted_percent=50\n",
    )?;
    let run = || watch_command(&config).arg(&local).arg("sync").output();
    let before = git(&local, &["rev-parse", "HEAD"])?;
    fs::File::create(local.join("large"))?.set_len(1024 * 1024 + 1)?;
    assert!(!run()?.status.success());
    assert_eq!(git(&local, &["rev-parse", "HEAD"])?, before);
    fs::remove_file(local.join("large"))?;
    for name in ["a", "b", "c"] {
        fs::write(local.join(name), name)?;
    }
    assert!(run()?.status.success());
    let before = git(&local, &["rev-parse", "HEAD"])?;
    for name in ["a", "b"] {
        fs::remove_file(local.join(name))?;
    }
    assert!(!run()?.status.success());
    assert_eq!(git(&local, &["rev-parse", "HEAD"])?, before);
    git(&local, &["commit", "-am", "delete"])?;
    assert!(!run()?.status.success());
    assert_eq!(git(&root.join("remote"), &["rev-parse", "main"])?, before);
    Ok(())
}

#[test]
fn history_json_with_config_is_machine_readable_and_bounded() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let config = root.join("config.toml");
    for _ in 0..11 {
        assert!(watch_command(&config)
            .arg("sync")
            .output()?
            .status
            .success());
    }
    let output = watch_command(&config)
        .args(["history", "--json"])
        .output()?;
    let rows: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let row = rows.as_object().unwrap().values().next().unwrap();
    assert_eq!(row["entries"].as_array().unwrap().len(), 10);
    assert!(row["last_success"].is_number());
    Ok(())
}

#[test]
fn preview_reports_committed_deletions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let local = root.join("local");
    let config = root.join("config.toml");
    fs::write(
        &config,
        fs::read_to_string(&config)? + "max_deleted_files=1\n",
    )?;
    git(&local, &["rm", "file"])?;
    git(&local, &["commit", "-m", "remove"])?;
    let output = watch_command(&config)
        .arg(&local)
        .args(["sync", "--preview"])
        .output()?;
    let report = String::from_utf8(output.stdout)?;
    assert!(report.contains("Deletion guard"), "{report}");
    Ok(())
}

#[test]
fn replacing_a_file_with_a_directory_does_not_stage_excluded_children() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let config = root.join("config.toml");
    fs::write(
        &config,
        fs::read_to_string(&config)? + "exclude_patterns=['*.skip']\n",
    )?;
    let local = root.join("local");
    fs::remove_file(local.join("file"))?;
    fs::create_dir(local.join("file"))?;
    fs::write(local.join("file/private.skip"), "private")?;
    let output = watch_command(&config).arg(&local).arg("sync").output()?;
    let tree = git(
        &root.join("remote"),
        &["ls-tree", "-r", "--name-only", "main"],
    )?;
    assert!(!tree.contains("private.skip"), "{tree}");
    assert!(output.status.success(), "{output:?}");
    assert!(local.join("file/private.skip").exists());
    Ok(())
}

#[test]
fn history_keeps_available_entries_if_a_checkout_is_missing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let config = root.join("config.toml");
    assert!(watch_command(&config)
        .arg("sync")
        .output()?
        .status
        .success());
    fs::write(
        &config,
        fs::read_to_string(&config)?
            + &format!("\n[[repositories]]\npath={:?}\n", root.join("missing")),
    )?;
    let output = watch_command(&config)
        .args(["history", "--json"])
        .output()?;
    let rows: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        rows[root.join("local").to_str().unwrap()]["entries"][0]["result"],
        "ok"
    );
    assert!(!output.status.success());
    Ok(())
}

#[test]
fn incoming_deletions_need_confirmation_before_checkout() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let local = root.join("local");
    let config = root.join("config.toml");
    fs::write(
        &config,
        fs::read_to_string(&config)? + "max_deleted_files=1\n",
    )?;
    git(root, &["clone", "remote", "peer"])?;
    let peer = root.join("peer");
    git(&peer, &["rm", "file"])?;
    git(&peer, &["commit", "-m", "remote delete"])?;
    git(&peer, &["push"])?;
    let run = |args: &[&str]| {
        watch_command(&config)
            .arg(&local)
            .arg("sync")
            .args(args)
            .output()
    };
    assert!(!run(&[])?.status.success());
    assert_eq!(fs::read_to_string(local.join("file"))?, "initial");
    assert!(String::from_utf8(run(&["--preview"])?.stdout)?.contains("Deletion guard"));
    assert!(run(&["--allow-deletions"])?.status.success());
    assert!(!local.join("file").exists());
    Ok(())
}

#[test]
fn service_cancels_active_push_during_reload() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let config = root.join("config.toml");
    let hook = root.join("local/.git/hooks/pre-push");
    fs::write(&hook, "#!/bin/sh\ntouch .git/active\nsleep 4\n")?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    fs::write(root.join("local/file"), "pending")?;
    let mut service = Service(
        watch_command(&config)
            .arg("watch")
            .stdout(Stdio::null())
            .spawn()?,
    );
    wait_for("hook", || root.join("local/.git/active").exists());
    fs::write(&config, "# removed\n")?;
    wait_for("reloaded defaults", || {
        fs::read_to_string(&config).is_ok_and(|s| s.contains("sync_interval"))
    });
    assert!(Command::new("kill")
        .arg("-TERM")
        .arg(service.0.id().to_string())
        .status()?
        .success());
    assert_eq!(service.0.wait()?.code(), Some(143));
    assert_eq!(
        git(&root.join("remote"), &["show", "main:file"])?,
        "initial"
    );
    Ok(())
}

#[test]
fn menu_can_open_a_relative_checkout_from_a_different_working_directory() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    checkout(root)?;
    let config = root.join("config.toml");
    fs::write(&config, "[[repositories]]\npath='local'\n")?;
    let _service = Service(
        watch_command(&config)
            .current_dir(root)
            .args(["watch", "--no-initial-sync", "--interval", "0"])
            .stdout(Stdio::null())
            .spawn()?,
    );
    let read = || -> Option<serde_json::Value> {
        let data = fs::read(config.with_added_extension("status.json")).ok()?;
        serde_json::from_slice(&data).ok()
    };
    wait_for("first checkout in snapshot", || {
        read().is_some_and(|v| v["repositories"].as_object().is_some_and(|r| !r.is_empty()))
    });
    let snapshot = read().unwrap();
    let paths = snapshot["repositories"].as_object().unwrap();
    let path = Path::new(paths.keys().next().unwrap());
    assert!(path.is_absolute(), "{path:?}");
    assert_eq!(path.canonicalize()?, root.join("local").canonicalize()?);
    Ok(())
}
