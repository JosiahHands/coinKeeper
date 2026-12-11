//! coinKeeper: plays Shop Titans for you by watching the game window and clicking.
//!
//! app/frontEnd = GUI, app/backEnd = the bot, app/shared = types both sides use.

#[path = "shared/types.rs"]
pub mod types;

#[path = "frontEnd/gui.rs"]
pub mod gui;

#[path = "backEnd/bot.rs"]
pub mod bot;
#[path = "backEnd/game.rs"]
pub mod game;
#[path = "backEnd/screen.rs"]
pub mod screen;
#[path = "backEnd/update.rs"]
pub mod update;
#[path = "backEnd/vision.rs"]
pub mod vision;
