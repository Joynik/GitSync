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

# Sync once.
./target/debug/gitsync /path/to/repo sync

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

[[repositories]]
name = "notes"
path = "~/notes"
uri = "https://github.com/your-account/notes.git"
create = false
watch = true
```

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
in `errors.log` next to the TOML. Finish the merge and the service resumes synchronization. The
error log shows current errors and clears each entry once GitSync confirms recovery.

On macOS, the service opens a GitSync icon in the menu bar. Allow notifications for conflict alerts.
Click the notification or **Open Error Log** in the menu to see what to do. Set `GIT_SYNC_NO_MENU=1`
in the service environment if you run without a graphical session.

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
