# Notes for AI agents

- This folder holds AI development tooling only. No app source code here.
- Keep the layout flat and the file count low: `app/lib.rs`, `app/frontEnd/gui.rs` (entry point), `app/backEnd/{bot,game,update}.rs`, `app/shared/types.rs`, `tests/tests.rs`. Add to an existing file instead of creating one; images go in the existing sheets (`app/backEnd/templates.png`, `tests/screens.png`).
- All code is Rust. Before committing: `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` must pass.
- The game is Shop Titans (Steam app 1258080, Unity, `ShopTitan.exe`). The bot only reads pixels and sends clicks; it never reads or changes game memory or files.
