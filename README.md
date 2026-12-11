# coinKeeper

coinKeeper plays Shop Titans for you. Open it, pick your settings, press **Start**. It launches the game (Steam or a local copy), watches the screen and clicks for you: selling, surcharging, crafting and, once you unlock it, the market. **Background** mode lets you keep using your PC while it plays; **Idle** mode plays only while you're away. Settings have a **Basic** tab and an **Advanced** tab.

> Botting is against Shop Titans' terms of service and can get your account banned. Use at your own risk.

## Install

**Option 1: download and click.** Grab the file for your OS from the [latest release](https://github.com/JosiahHands/coinKeeper/releases/latest) and open it.

**Option 2: command line.**

```sh
# coming with the first release
```

**Updates** happen in the app. By default it tells you when one is out and you click to install; turn on auto-update in settings to skip that.

## Developers

Rust stable. `app/frontEnd` is the GUI (egui), `app/backEnd` is the bot, `app/shared` holds types both use, `tests/` holds tests, and `tools/` is for AI dev tooling only.

```sh
cargo run            # run the app
cargo test           # run tests
```

Pushing a `v*` tag builds Windows, macOS and Linux binaries and publishes a GitHub release.
