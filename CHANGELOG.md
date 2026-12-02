# Changelog

## Unreleased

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
