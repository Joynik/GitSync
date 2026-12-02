# Changelog

## Unreleased

## 0.10.0 — 2026-12-02

### Added

- Import the Rust command-line tool for one-time and automatic Git synchronization.

### Changed

- Rename the command to `gitsync`.
- Use `~/.config/gitsync/config.toml` as the default configuration file.
- Update Rust dependencies to current stable versions.

### Security

- Replace the unmaintained `chrono` dependency with `jiff` (RUSTSEC-2026-0543).
