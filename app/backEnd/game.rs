//! Find Shop Titans (Steam or a local copy) and start it.

use crate::types::Settings;
use std::path::PathBuf;

pub const STEAM_APP_ID: u32 = 1258080;

#[derive(Debug, Clone, PartialEq)]
pub enum GameInstall {
    Steam,
    Local(PathBuf),
}

/// Locate the game. `Err` is a message for the user (e.g. "Shop Titans isn't installed...").
pub fn find(_settings: &Settings) -> Result<GameInstall, String> {
    Err("not implemented".into())
}

/// Start the game if it isn't already running.
pub fn launch(_install: &GameInstall) -> Result<(), String> {
    Err("not implemented".into())
}
