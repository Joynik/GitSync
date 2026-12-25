# Changelog

## Unreleased

## 0.16.0 — 2026-12-25

### Added

- Preview a sync, run repository diagnostics and view recent sync attempts with `sync --preview`,
  `doctor` and `history`.
- Control syncing and inspect recent attempts, folders and local changes from the macOS menu.
- Guard against mass deletions and oversized files. Configure exclusions, offline commits and a
  limit on concurrent syncs.

### Fixed

- Preserve ignored files, merge commits, checked-out branches and the original conflict target
  during recovery. Apply Git clean filters and report hook failures.
- Retry failed startup syncs and interrupted first pushes. Keep pending work on configuration
  reload, handle lost file events and stop active Git commands on termination.
- Respect custom configuration paths and existing error logs. Keep service files outside checkouts.
- Check remote settings without cloning. Handle branch names, tags and custom fetch mappings.
- Avoid redundant pushes after fast-forward updates. Bound Git diagnostic output in memory.
- Quit the watch service from the aggregate Linux tray.

## 0.15.2 — 2026-12-23

### Fixed

- Cancel active Git commands and hooks on Ctrl+C without logging a false sync failure.
- Keep the current branch and local changes available when Git cannot lock HEAD or save a pending
  fallback push. Retry after the lock clears.
- Keep fallback work available if replay fails. Retry an interrupted first push without sending
  successful pushes twice or recreating previously published branches.
- Recheck fallback conflicts after local commits and detect changes to tracked files even when they
  match ignore rules.
- Stop stalled Git and GitHub CLI commands after 120 seconds by default. Set
  `GITSYNC_GIT_TIMEOUT_SECS` to a positive number of seconds to override the limit.

## 0.15.1 — 2026-12-17

### Fixed

- Restore macOS builds across SDK versions by using async notification delegate methods.

## 0.15.0 — 2026-12-17

### Added

- Show the running version in the macOS menu and add Exit to close the menu independently.
- Restart the macOS Homebrew service and menu after an upgrade once active syncs finish.

### Fixed

- Verify the service start time before showing its status in the macOS menu.
- Keep the menu open during temporary status errors and notify when a repository error changes.
- Limit Homebrew commands to 30 seconds and avoid rebuilding an unchanged menu every second.

## 0.14.2 — 2026-12-16

### Fixed

- Stop managed merges when an incoming file would overwrite an ignored local file.
- Recheck configured fetch and push addresses on each sync in single-repository watch mode.
- Disable periodic sync for a zero interval without stopping file monitoring.
- Keep watch previews from modifying service status, error logs, configuration or checkouts.

### Changed

- Reduce working tree scans and serialize service status writes in a dedicated worker.

## 0.14.1 — 2026-12-12

### Fixed

- Preserve local edits and unpublished commits when returning from a fallback branch.
- Stop fast-forward updates that would overwrite local untracked or ignored files.
- Check fetch and push addresses against the configured URI before manual synchronization.
- Reject `sync --dry-run` before changing files or publishing commits.
- Allow the CLI to check and publish the first commit of an empty clone.
- Use the selected remote consistently for comparison, updates and pushes.
- Detect renames across ignore boundaries and reuse the repository handle between watch events.

## 0.14.0 — 2026-12-03

### Added

- Report the running watch service version and PID with `gitsync status --json`.

## 0.13.0 — 2026-12-02

### Changed

- Give GitSync its own application and tray icons, with theme-aware macOS menu bar icons.
- Show distinct syncing, paused, and error indicators.

## 0.12.0 — 2026-12-02

### Added

- Start, restart, or stop the Homebrew service from the macOS menu.

### Changed

- Recommend GitHub HTTPS with GitHub CLI credentials in the sample configuration.
- Keep only active errors in the error log.

### Fixed

- Use the same bundled Git icon for the Linux and macOS menus.
- Explain SSH, HTTPS, and network failures when checking remote repositories.

## 0.11.0 — 2026-12-02

### Added

- Create a missing configuration file automatically when starting watch mode.
- Reload TOML changes automatically and populate missing defaults without replacing user settings.
- Connect folders to `origin/main` and optionally create missing private GitHub repositories.
- Show sync conflicts in the macOS menu bar and log commands for resolving them.

### Changed

- Merge concurrent changes on `main` and resume synchronization after the user resolves a conflict.
- Keep the service running while it waits for the first repository configuration.

## 0.10.0 — 2026-12-02

### Added

- Import the Rust command-line tool for one-time and automatic Git synchronization.

### Changed

- Rename the command to `gitsync`.
- Use `~/.config/gitsync/config.toml` as the default configuration file.
- Update Rust dependencies to current stable versions.

### Security

- Replace the unmaintained `chrono` dependency with `jiff` (RUSTSEC-2026-0543).
