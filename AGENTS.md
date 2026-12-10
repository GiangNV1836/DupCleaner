# DupCleaner

Windows portable duplicate-file finder built with Rust and Tauri v2.

- Core crate: `crates/dupcleaner-core`; keep it independent of Tauri and testable on Linux.
- Frontend: plain HTML, CSS, and JavaScript modules in `web/`; no bundler, framework, or CDN.
- Build: `cargo build --workspace`; test: `cargo test --workspace`; lint: `cargo fmt --check` and `cargo clippy --workspace -- -D warnings`.
- File deletion and renaming must only be implemented through a tested core `actions` module. The MVP intentionally only scans and reports.
- Do not follow symlinks or junctions. Only report duplicates after exact byte-for-byte verification.
- Do not add crates beyond those listed in the product specification without asking first.
- No network access, listening server, HTTP or shell plugin. Keep Tauri capabilities minimal.
- UI strings belong in `web/i18n/*.json`; use Pointer Events for internal drag-and-drop.
- Keep portable data under `data/` beside the executable.
