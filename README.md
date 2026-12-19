# coinKeeper

coinKeeper plays Shop Titans for you. Open it, pick your settings, press **Start**. It launches the game (Steam or a local copy), watches the screen and clicks for you: serving every customer (sell, surcharge or discount by your energy settings, accept gifts, turn away out-of-stock requests), collecting finished crafts and filling every free crafting slot with the most valuable recipe you have everything for (from any category, never buying ingredients), collecting finished city buildings, sending heroes on quests and collecting them, listing items and collecting trades on the market, upgrading furniture (every few hours, as often as you set) and expanding the shop with gold (from your list, your limits, or let Auto pick), bringing the camera back to the counter when customers drop out of sight, claiming free rewards, closing popups, and recovering from anything unexpected, all without ever spending gems (unless you let market trading use them). It decides in about 20 ms per frame. A dashboard shows live stats, what the bot sees and what it did; **Open folder** next to the activity log shows the saved log and pictures of any screen the bot got stuck on. It works with the game's HUD Size set to Normal or Large. **Background** mode plays while you keep using your PC: on Windows it borrows the cursor for about 30 ms per click during a pause in your mouse use, out of sight (a stand-in shows your cursor where it rests), without changing which window you're in; on macOS and Linux each click briefly brings the game to the front and hands focus straight back (on Linux, run the game in gamescope for no hop at all). **Idle** mode plays only while you're away and stops the moment you touch the mouse or keyboard. The defaults work well out of the box (**Reset to default** brings them back); switch to **Auto** and it tests one setting change at a time and keeps it only when the gold per hour proves it better, with how often it tests and what it may change up to you. The **Stats** tab charts your results over time in either mode.

On the market it also fills buyers' requests for items you have, for gold only (never gems), when they pay at least 150% of the item's value (your choice, or Auto's) and leave the stock you keep; a request paying at least 3× the value may take the last one too (**Sell the last one to a generous buyer**, on by default). Every free trade slot gets an offer of your most valuable stack (value × count, as many as the game allows in one offer, still leaving the stock you keep), for gold, for 12 hours, priced at 130% of the item's base value (your choice or Auto's, never over 300%), as long as the whole offer brings at least 5,000 gold after tax (**Only list offers worth at least**; a cheap stack isn't worth a trade slot for 12 hours). The bot checks the gold coin, the quantity and the price on screen before each Next and Confirm, and closes the offer if any of them is off. When every slot is in use it buys another one, with gold only (never gems), when the slot costs no more than your limit and fits the **Building** spending limits. Gold from the market (trades collected and requests filled) is counted on its own: on the dashboard, and per hour on the **Stats** tab. If the gold on a finished trade can't be read, the bot still collects it and saves a picture of the screen (with the stuck-screen pictures, under **Open folder**) so it can be taught to read it.

Offers that expired unsold are put up again (free, same price, 12 more hours). **Market trading** (off by default) looks at the market's Offers every so often and buys items offered well under their base value, the gold customers pay for them, to sell on in the shop. Pick a **Risk** level (Low, Medium or High: higher risk takes thinner margins and spends more of your gold) or set the rules yourself: the least profit (in percent and in gold), the most of your gold for one item and for a day, how many of an item to hold, and the highest price. **Use gems** is off by default; with it on, a gem price is paid only within your daily gem cap and only when the item is worth at least your gold-per-gem. Every buy is checked on a fresh frame (price, gold or gems on hand, the button) right before the press, and counted only once the game shows one more in your inventory; if it doesn't (a full inventory), trading pauses for 30 minutes. It keeps a price history per item, and the dashboard counts what was bought, the gold and gems spent and their base value. It never buys gems or spends real money.

> Botting is against Shop Titans' terms of service and can get your account banned. Use at your own risk.

## Install

**Option 1: download and click.** Grab the file for your OS from the [latest release](https://github.com/JosiahHands/coinKeeper/releases/latest) and open it:

| OS | File |
| --- | --- |
| Windows | [`coinKeeper-windows-x86_64-setup.exe`](https://github.com/JosiahHands/coinKeeper/releases/latest/download/coinKeeper-windows-x86_64-setup.exe) |
| macOS (Apple Silicon and Intel) | [`coinKeeper-macos.dmg`](https://github.com/JosiahHands/coinKeeper/releases/latest/download/coinKeeper-macos.dmg), then drag coinKeeper to Applications |
| Linux (Debian/Ubuntu) | [`coinKeeper-linux-x86_64.deb`](https://github.com/JosiahHands/coinKeeper/releases/latest/download/coinKeeper-linux-x86_64.deb) |

The builds aren't code-signed yet. On Windows, click **More info > Run anyway**. On macOS, if it won't open, go to **System Settings > Privacy & Security** and click **Open Anyway**.

**Option 2: one line.**

macOS or Linux (installs to `/Applications` or `~/.local/bin`):

```sh
curl -fsSL https://github.com/JosiahHands/coinKeeper/releases/latest/download/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://github.com/JosiahHands/coinKeeper/releases/latest/download/install.ps1 | iex
```

**Updates** happen in the app. By default it tells you when one is out and you click to install; turn on **Install updates automatically** at the bottom of the window to skip that (it then restarts itself when the bot isn't playing). The `.deb` installs system-wide, so on Linux the in-app updater only works for the one-line install; with the `.deb`, install the new one from the release page. Because builds aren't signed yet, macOS may ask you to allow Screen Recording and Accessibility again after an update.

## Developers

Rust stable. `app/frontEnd` is the window (Tauri 2: `gui.rs` behind a plain HTML/CSS/JS page in `ui/`, shown by the system web view: WebView2 on Windows, WebKit on macOS and Linux; on Linux, building needs `libwebkit2gtk-4.1-dev`), `app/backEnd` is the bot, `app/shared` holds types both use, `tests/` holds tests, and `tools/` is for AI dev tooling only.

```sh
cargo run            # run the app
cargo test           # run tests
```

Pushing a `v*` tag builds Windows, macOS and Linux binaries and publishes a GitHub release (`.github/workflows/ci.yml`). Bump `version` in `Cargo.toml` first: the tag must match it, and the in-app updater compares against it.

```sh
git tag v0.2.0 && git push origin v0.2.0
```
