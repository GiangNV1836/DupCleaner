# Copilot coding instructions

Read `AGENTS.md` and the product specification before making changes.

- Keep `dupcleaner-core` independent of Tauri and testable on Linux.
- Do not add crates or npm packages without asking first.
- Keep the app offline: no network client, listening server, HTTP plugin, or shell plugin.
- Never follow symlinks or Windows reparse points; only report duplicates after exact byte comparison.
- All file deletion and renaming must go through the tested core `actions` module.
- Keep UI text in `web/i18n/*.json`; use Pointer Events for internal drag-and-drop.
- Update the specification's IPC contract when changing an IPC command or payload.
- Preserve unrelated worktree changes. Do not commit or merge unless explicitly requested.
- Validate changes with `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`,
  `cargo test --workspace`, and `cargo build --workspace` as applicable.
