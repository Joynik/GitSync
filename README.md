# GitSync

GitSync is a Rust command-line tool for keeping Git repositories in sync. It can run once or watch
for file changes and sync automatically.

## Features

- Commit local changes and exchange commits with a Git remote.
- Watch file changes and batch rapid edits into one sync.
- Respect Git ignore rules and limit watching to selected paths.
- Manage multiple repositories from one TOML file.
- Clone a missing repository and optionally use a fallback branch after a conflict.
- Preview watch events in dry-run mode.

## Installation

Install GitSync with Homebrew:

```sh
brew install joynik/tap/gitsync
```

### Build from source

From the project root, with Rust, Cargo, and Mise available:

```sh
mise run build
./target/debug/gitsync --help
```

## Usage

```sh
# Check whether a repository is ready to sync.
./target/debug/gitsync /path/to/repo check

# Check whether a one-time sync can run.
./target/debug/gitsync /path/to/repo sync --check-only

# Inspect local changes, remote commits and possible conflicts.
./target/debug/gitsync /path/to/repo sync --preview

# Sync once.
./target/debug/gitsync /path/to/repo sync

# Check Git, permissions, filters, file monitoring and remote read access.
./target/debug/gitsync /path/to/repo doctor

# Show the last successful sync and the ten latest attempts.
./target/debug/gitsync /path/to/repo history --limit 10

# Watch without syncing.
./target/debug/gitsync /path/to/repo watch --dry-run

# Watch and sync automatically.
./target/debug/gitsync /path/to/repo watch
```

Each Git or GitHub CLI command has a 120-second timeout. Set `GITSYNC_GIT_TIMEOUT_SECS` to a
positive whole number of seconds for slow networks, large clones or long-running hooks. On macOS and
Linux, GitSync stops the command and its process group when the timeout expires.

Use `watch --interval 0` to disable periodic sync while keeping file events enabled. Only watch mode
accepts `--dry-run`. Preview requires an existing repository or configuration. It leaves the
configuration, service status and error log unchanged. Use `sync --check-only` to check readiness.
When a repository has a configured `uri`, the selected remote must use that address for both fetch
and push. GitSync compares the current branch with the same branch on that remote.

Pass `--watch-path` once per repository-relative path to limit what watch mode monitors. Use
`watch --help` for timing options.

Use `sync --preview` to inspect the remote without moving local references or changing the index.
GitSync downloads missing commits into temporary storage. Conflict estimates compare committed
trees. Review uncommitted edits separately. Use `check` for a local readiness check.

GitSync stores up to 100 attempts per checkout in the Git directory. Each entry includes the time,
branch, result, duration, file counts and commit counts. Use `history --json` for scripts. Without a
path, GitSync reports available histories and returns an error if any checkout is unavailable.

## Configuration

Outside preview mode, watch creates `~/.config/gitsync/config.toml` if it is missing. This also
applies when a service starts GitSync with no subcommand. Use `--config <path>` to use a different
file, or run `gitsync init` to create the default file before starting GitSync.

The new file contains commented repository examples.

If you start without a repository path, the service waits for entries in the file. It reloads valid
changes automatically and adds missing default settings while preserving your values and comments.

```toml
[defaults]
remote = "origin"
sync_new_files = true
max_parallel_syncs = 4
max_deleted_files = 100
max_deleted_percent = 30
max_file_size_mb = 100
exclude_patterns = []
offline_commits = false

[[repositories]]
name = "notes"
path = "~/notes"
uri = "https://github.com/your-account/notes.git"
create = false
watch = true
```

Keep the configuration outside every watched folder. The service limits concurrent operations with
`max_parallel_syncs`. Override the other settings per repository as needed.

- GitSync stops at 100 deletions or 30% of tracked files by default. The percentage applies from two
  deletions. GitSync checks local edits, outgoing commits and incoming changes. Review the preview
  and run `gitsync /path/to/repo sync --allow-deletions` to approve one sync.
- GitSync stops before staging files over 100 MiB. Set any individual size or deletion limit to zero
  to disable that limit.
- Use `exclude_patterns = ["*.tmp", "cache/*"]` to exclude paths from automatic commits. Unstage
  excluded files before syncing. These patterns do not remove files from Git history.
- Enable `offline_commits` to save local commits when a fetch fails in an existing checkout. Watch
  mode retries automatically. The attempt remains unsuccessful until sync completes.

With no repository path, `check` and `sync` use all configured repositories. In the same case,
`watch` uses repositories marked with `watch = true`, or all configured repositories if none have
that flag.

For an entry with a repository URL, the service synchronizes `main` with `origin/main`. It clones
into an empty folder when the remote has history. If the remote is empty, the service can initialize
the local folder and publish its files. If both sides already have files and the folder is not
connected, the service asks you to decide how to combine them.

Use HTTPS for GitHub repositories. Run the following commands once as the user who runs GitSync.

```sh
gh auth login --hostname github.com --git-protocol https
gh auth setup-git --hostname github.com
```

Set `create = true` to allow GitSync to create a missing GitHub repository as private. The service
reuses an existing repository even when `create = true`. GitSync also supports configured SSH URLs.

GitSync commits new files and deletions. Add local-only files to `.gitignore`. If Git cannot merge
changes, GitSync leaves the merge in progress and records the affected files and resolution commands
in `<config path>.errors.log`. Finish the merge and the service resumes synchronization. The error
log shows current errors and clears each entry once GitSync confirms recovery.

On macOS, the service opens a GitSync icon in the menu bar. Allow notifications for conflict alerts.
Click the notification or **Open Error Log** in the menu to see what to do. Set `GIT_SYNC_NO_MENU=1`
in the service environment if you run without a graphical session.

Open a repository submenu to see the last successful sync and ten recent attempts. Use it to sync,
pause, resume, open the folder or review local changes. The menu also has controls for all
repositories. Pausing lets an active operation finish. The macOS pause lasts for the service
session.

If you installed GitSync with Homebrew, the macOS menu can start, restart, or stop the service. The
menu stays available when you stop the service. The heading shows the running service version or the
menu version when stopped. If the two versions differ, the menu lists both. **Exit** closes the menu
and its notifications without stopping synchronization. Restart the service to reopen the menu.

On macOS, the Homebrew watch service detects when Homebrew links a different GitSync version. It
finishes active syncs, restarts with the same options and opens the updated menu unless
`GIT_SYNC_NO_MENU=1` is set. A stopped service stays stopped. After upgrading from a release without
this feature, run `brew services restart gitsync` once to load the new service.

## Service status

On macOS and Linux, run the following command to get the running watch service's version and PID:

```sh
gitsync status --json
```

The service writes the snapshot to `~/.config/gitsync/config.toml.status.json` even when the menu is
disabled. If you start the service with `--config <path>`, pass the same path to `status`. GitSync
appends `.status.json` to that path. The command exits with an error if the snapshot is missing,
stale, or invalid.

## Development

```sh
mise run verify
```

The macOS menu icon follows the system appearance. The optional `tray` Cargo feature on Linux uses
StatusNotifier with a high-contrast GitSync icon. If your Linux icon theme supports symbolic icons,
install `assets/gitsync-symbolic.svg` in that theme and pass `--tray-icon gitsync-symbolic`.

Building the macOS menu requires Xcode command-line tools with Swift 6.

## License

GitSync uses the [MIT license](LICENSE). The Rust implementation comes from Ivan Malison's
[git-sync-rs at commit aa847d0](https://github.com/colonelpanic8/git-sync-rs/tree/aa847d0030ff36601c5ca32b9b6d767fe0f5a7f2).
