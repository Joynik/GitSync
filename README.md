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

## Build from source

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

Pass `--watch-path` once per repository-relative path to limit what watch mode monitors. Use
`watch --help` for timing options.

## Configuration

Run `./target/debug/gitsync init` to create `~/.config/gitsync/config.toml`. GitSync reads this file
by default. Use `--config <path>` to read a different file.

```toml
[defaults]
remote = "origin"
sync_new_files = true

[[repositories]]
name = "notes"
path = "~/notes"
watch = true
initial_sync = false
watch_paths = ["notes", "index.md"]
```

With no repository path, `check` and `sync` use all configured repositories. In the same case,
`watch` uses repositories marked with `watch = true`, or all configured repositories if none have
that flag.

## Development

```sh
mise run verify
```

The optional `tray` Cargo feature uses the StatusNotifier protocol on Linux. The default build runs
without a tray indicator.

## License

GitSync uses the [MIT license](LICENSE). The Rust implementation comes from Ivan Malison's
[git-sync-rs at commit aa847d0](https://github.com/colonelpanic8/git-sync-rs/tree/aa847d0030ff36601c5ca32b9b6d767fe0f5a7f2).
