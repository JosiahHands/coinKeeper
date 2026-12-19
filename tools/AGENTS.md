# Notes for AI agents

- This folder holds AI development tooling only. No app source code here.
- Keep the layout flat and the file count low: `app/lib.rs`, `app/frontEnd/gui.rs` (entry point), `app/frontEnd/build.rs` and `app/frontEnd/tauri.conf.json` (Tauri 2), `app/frontEnd/ui/{index.html,style.css,app.js}` (the window's page), `app/backEnd/{bot,game,update}.rs`, `app/shared/{types,stats}.rs`, `tests/tests.rs`. Add to an existing file instead of creating one; images go in the existing sheets (`app/backEnd/templates.png`, `tests/screens.png`). The app icon is drawn by `build.rs`, so there are no icon files.
- All code is Rust, except the window's page: plain HTML, CSS and JavaScript with no build step and no libraries (Tauri serves it from the binary). The page only shows what `gui.rs` sends and calls its commands; logic stays in Rust. Before committing: `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` must pass.
- The game is Shop Titans (Steam app 1258080, Unity, `ShopTitan.exe`). The bot only reads pixels and sends clicks; it never reads or changes game memory or files.
