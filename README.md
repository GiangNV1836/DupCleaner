# DupCleaner

DupCleaner is a portable Windows desktop app for finding duplicate files by
their exact contents. It scans folders, verifies candidate files byte-for-byte,
and shows paged duplicate groups and summary statistics. Selected files can be
reviewed in a dry-run plan, then sent to the Recycle Bin or quarantined on the
same drive. Permanent deletion is disabled by default, must be enabled in
Settings, and requires a separate confirmation. Scan filters, cleanup settings,
language, theme, and recent folders are stored beside the executable.

## Requirements

- Rust stable (`rustup` installs the toolchain in `rust-toolchain.toml`).
- Windows 10/11 x64 and the Microsoft Edge WebView2 Runtime to run the desktop
  app.
- Linux is supported for core tests.

## Development

```sh
cargo test -p dupcleaner-core
cargo fmt --check
```

For a reproducible scan benchmark, generate a dataset in a new empty directory
and run the core scanner example:

```sh
python tools/gendata/generate.py /path/to/empty/benchmark-data --files 100000 --duplicate-ratio 0.1
cargo run --release -p dupcleaner-core --example scan_bench -- /path/to/empty/benchmark-data
```

Pass `--size-variants 128` for a spread of file sizes; the default single-size
dataset is a deliberately difficult stress case.

The desktop shell uses Tauri v2 and the plain HTML/CSS/JavaScript frontend in
`web/`. Build the portable executable on Windows (where the desktop system
dependencies are available) without an installer with:

```sh
cargo build --release -p dupcleaner
```

## GitHub Actions

Pushes and pull requests run Linux core checks and Windows workspace checks.
The Windows job uploads `DupCleaner.exe` as a workflow artifact. Pushing a
version tag such as `v0.1.0` runs the Windows release workflow, which publishes
the portable executable, a ZIP archive, and a SHA-256 file.

For issue-driven work, use the **Implementation task** issue form with bounded
acceptance criteria and assign the issue to GitHub Copilot coding agent. The
agent instructions are in `.github/copilot-instructions.md`; review and merge
its pull request only after required checks pass.

## Safety

- The scanner never writes to, renames, or deletes scanned files.
- Candidate groups are first grouped by size and BLAKE3 hash, then verified by
  comparing file bytes.
- Symlinks are not followed. Unreadable files are reported and skipped.
- Cleanup is available only through the tested core `actions` module. It
  rechecks file identity, size, modification time, and exact bytes against a
  retained copy immediately before acting. Protected and system locations are
  rejected, and an action journal is committed before file operations begin.
- Renames use a dry-run preview, reject existing targets, and run through the
  tested core `actions` module. Configured external tools receive each path as
  a separate argument; no shell is invoked.
- Duplicate results can be exported to CSV or JSON under `data/exports`.
- DupCleaner does not use a network service or shell plugin.

See [AGENTS.md](AGENTS.md) for project constraints and the supplied product
specification for the full roadmap.
