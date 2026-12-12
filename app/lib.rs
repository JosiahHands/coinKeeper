//! coinKeeper: plays Shop Titans for you by watching the game window and clicking.
//! app/frontEnd = the GUI (and the app's entry point), app/backEnd = the bot,
//! app/shared = types both use.

#[path = "backEnd/bot.rs"]
pub mod bot;
#[path = "backEnd/game.rs"]
pub mod game;
#[path = "shared/stats.rs"]
pub mod stats;
#[path = "shared/types.rs"]
pub mod types;
#[path = "backEnd/update.rs"]
pub mod update;
