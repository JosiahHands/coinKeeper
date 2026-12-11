# Notes for AI agents

- This folder holds AI development tooling only. No app source code here.
- Keep the layout flat: `app/frontEnd`, `app/backEnd`, `app/shared`, `tests`. Prefer adding to an existing file over creating a new one.
- All code is Rust. Before committing: `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` must pass.
- The game is Shop Titans (Steam app 1258080, Unity, `ShopTitan.exe`). The bot only reads pixels and sends clicks; it never reads or changes game memory or files.
