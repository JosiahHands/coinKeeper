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

impl PlayMode {
    /// "Background" or "Idle", as the GUI names the mode.
    pub fn name(self) -> &'static str {
        match self {
            PlayMode::Background => "Background",
            PlayMode::Idle => "Idle",
        }
    }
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
    /// Sell with a discount (which gives energy back) when energy is below this % (0 = never).
    pub discount_below_energy_pct: u8,
    pub auto_update: bool,
    /// Idle mode: seconds without mouse/keyboard input before the bot takes over.
    pub idle_after_secs: u64,
    /// Key combination that stops the bot from anywhere: one of [`STOP_HOTKEYS`], or "" for none.
    /// The GUI only holds it while the bot plays, so other apps keep the shortcut otherwise.
    pub stop_hotkey: String,
    /// The first-run "Getting started" card has been dismissed.
    pub setup_done: bool,

    // ---- Advanced tab ----
    /// Path to ShopTitan executable when not installed through Steam.
    pub game_path: Option<PathBuf>,
    /// Pause between bot loop iterations (capture -> decide -> act), in ms.
    pub tick_ms: u64,
    /// Pause after each click so the game can react, in ms.
    pub click_delay_ms: u64,
    /// Random extra delay (0..=this) added to each click, in ms.
    pub click_jitter_ms: u64,
    /// Seconds to wait for the game window after launching it before giving up.
    pub launch_timeout_secs: u64,
    /// Per-channel colour difference (0-255) still counted as a pixel match.
    pub pixel_tolerance: u8,
    /// Restart the game if the screen hasn't changed for this many seconds (0 = never).
    pub stuck_restart_secs: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: PlayMode::Background,
            use_market: true,
            market_level: 10,
            surcharge_at_energy_pct: 80,
            discount_below_energy_pct: 25,
            auto_update: false,
            idle_after_secs: 120,
            stop_hotkey: STOP_HOTKEYS[0].into(),
            setup_done: false,
            game_path: None,
            tick_ms: 50,
            click_delay_ms: 150,
            click_jitter_ms: 60,
            launch_timeout_secs: 120,
            pixel_tolerance: 16,
            stuck_restart_secs: 300,
        }
    }
}

/// Stop-hotkey choices offered in the GUI, in `global_hotkey::HotKey` syntax; the first is the
/// default. None is an everyday shortcut, since it is taken system-wide while the bot plays.
pub const STOP_HOTKEYS: &[&str] = &["Ctrl+Shift+X", "Ctrl+Alt+X", "Ctrl+Shift+F12", "Pause"];

impl Settings {
    /// Put the Advanced-tab timing and screen-reading fields back to their defaults, keeping
    /// everything else (including the game location).
    pub fn reset_advanced(&mut self) {
        let d = Self::default();
        self.tick_ms = d.tick_ms;
        self.click_delay_ms = d.click_delay_ms;
        self.click_jitter_ms = d.click_jitter_ms;
        self.launch_timeout_secs = d.launch_timeout_secs;
        self.pixel_tolerance = d.pixel_tolerance;
        self.stuck_restart_secs = d.stuck_restart_secs;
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

impl BotStatus {
    /// One line describing the bot's state, as shown next to the Start/Stop button.
    pub fn describe(&self) -> String {
        match self {
            BotStatus::Stopped => "Stopped".into(),
            BotStatus::LaunchingGame => "Starting Shop Titans...".into(),
            BotStatus::GameNotFound(msg) => msg.clone(),
            BotStatus::Running(what) if what.is_empty() => "Playing".into(),
            BotStatus::Running(what) => format!("Playing: {what}"),
            BotStatus::PausedForUser => "Paused while you use the PC".into(),
            BotStatus::Error(e) => format!("Error: {e}"),
        }
    }
}

/// Live numbers the bot reports for the GUI dashboard, for the current session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BotStats {
    pub customers_served: u32,
    pub surcharged: u32,
    pub discounted: u32,
    pub refused: u32,
    pub crafts_collected: u32,
    pub crafts_started: u32,
    pub market_trips: u32,
    /// Finished market trades collected, and new offers put up.
    pub trades_collected: u32,
    pub offers_listed: u32,
    /// City buildings whose finished upgrade ("COMPLETE") was collected.
    pub buildings_completed: u32,
    /// Hero parties sent on quests, and finished quests collected.
    pub quests_started: u32,
    pub quests_collected: u32,
    /// Free goal, achievement and title rewards claimed.
    pub rewards_claimed: u32,
    pub clicks: u32,
    /// Last values read off the HUD, if visible.
    pub energy_pct: Option<u8>,
    pub shop_level: Option<u32>,
    pub gold: Option<u64>,
    pub gems: Option<u64>,
    /// Capture -> decision time of the last frame, and frames handled per second.
    pub frame_ms: f32,
    pub fps: f32,
    pub session_secs: u64,
}

/// What the bot saw last, for the GUI's live view: a downscaled RGBA picture of the game
/// plus labelled boxes (in the picture's pixels) around what it recognized.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Preview {
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Label and `[x, y, width, height]` (like `vision::Rect`), in this picture's pixels.
    pub boxes: Vec<(String, [u32; 4])>,
}
