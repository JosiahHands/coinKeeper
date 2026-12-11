//! Types shared by the GUI and the bot.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How the bot drives the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PlayMode {
    /// Capture the game window and post clicks to it; the user keeps their mouse.
    #[default]
    Background,
    /// Real mouse/keyboard, only while the user is away; pauses on user input.
    Idle,
}

/// Everything the user can change in the GUI. Saved as TOML in the OS config dir.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: PlayMode,
    /// Use the market once the shop reaches `market_level`.
    pub use_market: bool,
    pub market_level: u32,
    /// Surcharge a customer when energy is at least this % of max (0 = never).
    pub surcharge_at_energy_pct: u8,
    pub auto_update: bool,
    /// Path to ShopTitan executable when not installed through Steam.
    pub game_path: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: PlayMode::Background,
            use_market: true,
            market_level: 10,
            surcharge_at_energy_pct: 80,
            auto_update: false,
            game_path: None,
        }
    }
}

impl Settings {
    pub fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("coinKeeper")
            .join("settings.toml")
    }

    /// Load saved settings, falling back to defaults on any error.
    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(
            path,
            toml::to_string_pretty(self).expect("settings serialize"),
        )
    }
}

/// What the bot is doing right now, shown in the GUI.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum BotStatus {
    #[default]
    Stopped,
    LaunchingGame,
    /// Game is not installed / could not be found; the message tells the user what to do.
    GameNotFound(String),
    Running(String),
    /// Idle mode is waiting for the user to stop using the PC.
    PausedForUser,
    Error(String),
}
