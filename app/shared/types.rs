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

/// Who sets the play settings: the user, or Auto (see `stats::History`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Tuning {
    /// The settings stay as the user set them.
    #[default]
    Manual,
    /// Auto tries one small change at a time and keeps it only when the numbers show it earns
    /// more gold per hour.
    Auto,
}

/// What Auto may change. All on is "Full access". Nothing it may change spends gems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoScope {
    /// When to surcharge and discount customers.
    pub selling: bool,
    /// Whether to visit the market, and how well a request must pay to be filled.
    pub market: bool,
    /// The wait after each click.
    pub timing: bool,
    /// Furniture and shop additions.
    pub building: bool,
}

impl Default for AutoScope {
    fn default() -> Self {
        Self::FULL
    }
}

impl AutoScope {
    pub const FULL: Self = Self {
        selling: true,
        market: true,
        timing: true,
        building: true,
    };

    pub fn is_full(&self) -> bool {
        *self == Self::FULL
    }
}

/// How often Auto may correct the settings (minutes per test), as offered in the GUI.
pub const AUTO_EVERY_MINS: &[u32] = &[30, 60, 120, 240, 480, 1440];

/// How often the bot may look for furniture to upgrade (hours), as offered in the GUI.
pub const UPGRADE_EVERY_HOURS: &[u32] = &[1, 2, 3, 6, 12, 24];

/// Everything the user can change in the GUI. Saved as TOML in the OS config dir.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: PlayMode,
    /// Use the market once the shop reaches `market_level`.
    pub use_market: bool,
    pub market_level: u32,
    /// Fill a buyer's request on the market (from stock, for gold) only when it pays at least
    /// this % of the item's value. Auto may change it (see `stats::Knob::RequestPay`).
    pub request_min_pct: u32,
    /// Keep at least this many of an item for customers: a request is filled, and an offer
    /// put up, only with as many left after.
    pub market_keep: u32,
    /// A buyer's request paying at least [`REQUEST_LAST_PCT`] of the item's value may take the
    /// last of it, below `market_keep` (a customer rarely pays that much).
    pub request_sell_last: bool,
    /// Put an offer up only when the whole listing brings at least this much gold after tax
    /// (a cheap stack would hold a trade slot for 12 hours). 0 = any.
    pub market_min_listing: u64,
    /// Market offers are priced at this % of the item's base value (100 = the game's own
    /// suggestion), never under 100 nor over [`MARKUP_MAX_PCT`]. Auto may tune it.
    pub market_markup_pct: u16,
    /// Buy another market trade slot (gold only, within the building limits) while one costs
    /// at most this much gold. 0 = never.
    pub market_slot_max_price: u64,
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
    /// Random extra delay (0..=this) added to the pause after each click, in ms.
    pub click_jitter_ms: u64,
    /// Seconds to wait for the game window after launching it before giving up.
    pub launch_timeout_secs: u64,
    /// Per-channel colour difference (0-255) still counted as a pixel match.
    pub pixel_tolerance: u8,
    /// Restart the game if the screen hasn't changed for this many seconds (0 = never).
    pub stuck_restart_secs: u64,

    // ---- Auto ----
    /// Who sets the play settings (Manual or Auto).
    pub tuning: Tuning,
    /// Auto: how long each test of one change runs, in minutes (so at most one correction per
    /// this long). One of [`AUTO_EVERY_MINS`].
    pub auto_every_mins: u32,
    /// Auto: which settings it may change.
    pub auto_scope: AutoScope,

    // ---- Building (furniture upgrades and shop expansions, gold only) ----
    /// How the bot decides what to build.
    pub build_mode: BuildMode,
    /// [`BuildMode::Settings`]: upgrade furniture, and expand the shop.
    pub build_upgrades: bool,
    pub build_expand: bool,
    /// [`BuildMode::Settings`]: only upgrade these kinds of furniture (empty = every kind).
    pub build_prefer: Vec<Furniture>,
    /// Every mode: never spend more than this % of the gold on hand on one thing...
    pub build_max_pct: u8,
    /// ...nor go below this much gold.
    pub build_keep_gold: u64,
    /// [`BuildMode::List`]: the things to build, and nothing else.
    pub build_list: Vec<BuildTask>,
    /// [`BuildMode::Auto`]: how much each kind of build is worth (0 = never).
    pub build_weights: BuildWeights,
    /// Look for furniture to upgrade at most this often, in hours (every mode). One of
    /// [`UPGRADE_EVERY_HOURS`]. A look taps the shop floor to find a piece, and each tap can
    /// select furniture or move the camera, time the counter isn't served: so only now and then.
    pub upgrade_every_hours: u32,

    // ---- Trading (buying on the market to sell again; see `bot::trade`) ----
    /// Whether, and by whose rules, the bot trades.
    pub trade_mode: TradeMode,
    /// [`TradeMode::Auto`]: how much risk to take (sets every limit).
    pub trade_risk: Risk,
    /// [`TradeMode::Manual`]: the user's own limits.
    pub trade_rules: TradeRules,
    /// Trades may be in gems as well as gold (gems already owned only: nothing is ever bought
    /// with real money). Every mode.
    pub trade_gems: bool,
    /// With [`Self::trade_gems`] on: spend at most this many gems on trades a day (0 = none at
    /// all).
    pub trade_gem_cap: u32,
}

/// Whether, and by whose rules, the bot trades on the market for profit. Selling its own stock
/// and filling requests (the Market settings) go on either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TradeMode {
    /// No trading.
    #[default]
    Off,
    /// By [`Settings::trade_rules`].
    Manual,
    /// By [`Settings::trade_risk`]: the bot sets the limits itself.
    Auto,
}

impl TradeMode {
    pub const ALL: [TradeMode; 3] = [TradeMode::Off, TradeMode::Manual, TradeMode::Auto];

    pub fn name(self) -> &'static str {
        match self {
            TradeMode::Off => "Off",
            TradeMode::Manual => "My rules",
            TradeMode::Auto => "Auto (pick a risk level)",
        }
    }
}

/// How much risk [`TradeMode::Auto`] takes. Like trading stocks: higher risk aims at a higher
/// return, with thinner margins, more of the gold spent and more stock held, which may sit
/// unsold (or sell for less, with a discount), so it can lose more gold too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Risk {
    Low,
    #[default]
    Medium,
    High,
}

impl Risk {
    pub const ALL: [Risk; 3] = [Risk::Low, Risk::Medium, Risk::High];

    pub fn name(self) -> &'static str {
        match self {
            Risk::Low => "Low",
            Risk::Medium => "Medium",
            Risk::High => "High",
        }
    }
}

/// The user's trading limits ([`TradeMode::Manual`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TradeRules {
    /// Buy only what sells at its base value (what a customer pays) for at least this % over
    /// its price...
    pub min_profit_pct: u16,
    /// ...and at least this much gold more (a place in the inventory is worth something).
    pub min_gain: u64,
    /// Spend at most this % of the gold on hand on one item at a time, and this % of the
    /// gold the day began with on trades in a day.
    pub per_item_pct: u8,
    pub daily_pct: u8,
    /// Buy none of an item the shop already has this many of (they sell one at a time).
    pub max_stock: u32,
    /// With gems allowed: spend gems only on an item worth at least this much gold a gem.
    pub gold_per_gem: u64,
    /// Never pay more than this much gold for one item (0 = no limit).
    pub max_price: u64,
}

impl Default for TradeRules {
    fn default() -> Self {
        Self {
            min_profit_pct: 35,
            min_gain: 500,
            per_item_pct: 2,
            daily_pct: 8,
            max_stock: 5,
            gold_per_gem: 20_000,
            max_price: 0,
        }
    }
}

/// How the bot decides what to build. Whatever the mode, it pays in gold only (never gems)
/// and keeps to [`Settings::build_max_pct`] and [`Settings::build_keep_gold`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BuildMode {
    /// Build nothing.
    Off,
    /// Only what is on [`Settings::build_list`].
    List,
    /// Upgrades and expansions as the Building settings say.
    #[default]
    Settings,
    /// Whatever [`Settings::build_score`] rates high enough ([`BuildWeights`]).
    Auto,
}

impl BuildMode {
    pub const ALL: [BuildMode; 4] = [
        BuildMode::Off,
        BuildMode::Settings,
        BuildMode::List,
        BuildMode::Auto,
    ];

    pub fn name(self) -> &'static str {
        match self {
            BuildMode::Off => "Off",
            BuildMode::List => "My list",
            BuildMode::Settings => "Follow settings",
            BuildMode::Auto => "Let Auto decide",
        }
    }
}

/// Kinds of furniture, as the game's upgrade dialog labels them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Furniture {
    /// Displays (tables, shelves, racks, mannequins): more max energy and item capacity.
    Rack,
    /// Trunks: a bigger inventory.
    Storage,
    /// Resource bins: more of a resource kept.
    Bin,
}

impl Furniture {
    pub const ALL: [Furniture; 3] = [Furniture::Rack, Furniture::Storage, Furniture::Bin];

    pub fn name(self) -> &'static str {
        match self {
            Furniture::Rack => "Displays (racks, tables, shelves)",
            Furniture::Storage => "Storage (trunks)",
            Furniture::Bin => "Resource bins",
        }
    }
}

/// One thing the bot can build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuildTask {
    /// Upgrade a piece of furniture of this kind.
    Upgrade(Furniture),
    /// Expand the shop (more furniture space).
    Expand,
    /// One more market trade slot. Not a build the modes choose: bought (gold only) while it
    /// costs no more than [`Settings::market_slot_max_price`], within the same spending limits
    /// (see [`Settings::build_wants`]).
    TradeSlot,
}

impl BuildTask {
    /// Every task, for the GUI's list editor.
    pub fn all() -> impl Iterator<Item = BuildTask> {
        Furniture::ALL
            .into_iter()
            .map(BuildTask::Upgrade)
            .chain([BuildTask::Expand])
    }

    pub fn name(self) -> String {
        match self {
            BuildTask::Upgrade(k) => format!("Upgrade {}", k.name().to_lowercase()),
            BuildTask::Expand => "Expand the shop".into(),
            BuildTask::TradeSlot => "Buy a market trade slot".into(),
        }
    }
}

/// What each kind of build is worth to [`BuildMode::Auto`] (see [`Settings::build_score`]).
/// 0 means never. (Auto itself tunes [`Settings::build_max_pct`]: see `stats::Knob`.)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BuildWeights {
    pub rack: f32,
    pub storage: f32,
    pub bin: f32,
    pub expand: f32,
    /// Build only what scores at least this.
    pub min_score: f32,
}

impl Default for BuildWeights {
    fn default() -> Self {
        Self {
            rack: 1.2,
            storage: 1.0,
            bin: 0.8,
            expand: 1.0,
            min_score: 3.0,
        }
    }
}

impl BuildWeights {
    pub fn of(&self, task: BuildTask) -> f32 {
        match task {
            BuildTask::Upgrade(Furniture::Rack) => self.rack,
            BuildTask::Upgrade(Furniture::Storage) => self.storage,
            BuildTask::Upgrade(Furniture::Bin) => self.bin,
            BuildTask::Expand => self.expand,
            // (Never scored: see `Settings::build_wants`.)
            BuildTask::TradeSlot => 0.0,
        }
    }
}

impl Settings {
    /// Spending `price` keeps to the limits every build mode keeps.
    pub fn build_affordable(&self, price: u64, gold: u64) -> bool {
        price > 0
            && price <= gold.saturating_mul(self.build_max_pct as u64) / 100
            && gold - price >= self.build_keep_gold
    }

    /// [`BuildMode::Auto`]'s rating of `task` at `price` with `gold` on hand: its weight times
    /// how many times over the gold covers the price (on a log scale), so cheap builds of
    /// valued kinds come first. With the default weights a display upgrade scores 3 (the
    /// default [`BuildWeights::min_score`]) at about 8% of the gold.
    pub fn build_score(&self, task: BuildTask, price: u64, gold: u64) -> f32 {
        if price == 0 || gold <= price {
            return 0.0;
        }
        self.build_weights.of(task) * (gold as f32 / price as f32).ln()
    }

    /// Would the bot spend `price` of its `gold` on `task`? The mode's own choice, within
    /// [`Self::build_affordable`]. A trade slot: whenever it costs at most
    /// [`Self::market_slot_max_price`] (and the market is used and building isn't off).
    pub fn build_wants(&self, task: BuildTask, price: u64, gold: u64) -> bool {
        self.build_affordable(price, gold) && self.build_considers(task, price, gold)
    }

    /// Would the bot look into buying a trade slot at all (whatever it costs)?
    pub fn slot_may(&self) -> bool {
        self.use_market && self.build_mode != BuildMode::Off && self.market_slot_max_price > 0
    }

    /// The gold price to list an item of base value `base` at: the markup on it, never under
    /// the base value nor over [`MARKUP_MAX_PCT`] of it.
    pub fn offer_price(&self, base: u64) -> u64 {
        let pct = self.market_markup_pct.clamp(MARKUP_MIN_PCT, MARKUP_MAX_PCT) as u64;
        base.saturating_mul(pct) / 100
    }

    /// Is a market offer bringing `after_tax` gold in all (every item sold, tax taken) worth
    /// a trade slot? At least [`Self::market_min_listing`].
    pub fn listing_pays(&self, after_tax: u64) -> bool {
        after_tax >= self.market_min_listing
    }

    /// Would the bot fill a market request that pays `gain` gold for an item worth `value`,
    /// with `stock` of it on hand? `Err` says why not. (One item per request.)
    pub fn request_worth(&self, gain: u64, value: u64, stock: u64) -> Result<(), String> {
        let want = value
            .saturating_mul(self.request_min_pct.into())
            .div_ceil(100);
        if value == 0 || gain < want {
            return Err(format!(
                "it pays {gain} gold, under {}% of the item's {value} value",
                self.request_min_pct
            ));
        }
        // A request paying several times the value may take what is kept for customers too.
        let generous = self.request_sell_last
            && gain >= value.saturating_mul(REQUEST_LAST_PCT.into()).div_ceil(100);
        if stock == 0 || (stock <= u64::from(self.market_keep) && !generous) {
            return Err(format!(
                "only {stock} in stock (keeping {})",
                self.market_keep
            ));
        }
        Ok(())
    }

    /// The mode's choice alone, before the spending limits.
    fn build_considers(&self, task: BuildTask, price: u64, gold: u64) -> bool {
        if task == BuildTask::TradeSlot {
            return self.slot_may() && price <= self.market_slot_max_price;
        }
        match self.build_mode {
            BuildMode::Off => false,
            BuildMode::List => self.build_list.contains(&task),
            BuildMode::Settings => match task {
                BuildTask::Upgrade(k) => {
                    self.build_upgrades
                        && (self.build_prefer.is_empty() || self.build_prefer.contains(&k))
                }
                BuildTask::Expand => self.build_expand,
                BuildTask::TradeSlot => false,
            },
            BuildMode::Auto => {
                self.build_weights.of(task) > 0.0
                    && self.build_score(task, price, gold) >= self.build_weights.min_score
            }
        }
    }

    /// Could the mode want `task` at all, whatever the price? Decides whether the bot goes
    /// looking.
    pub fn build_may(&self, task: BuildTask) -> bool {
        match self.build_mode {
            BuildMode::Auto => self.build_weights.of(task) > 0.0,
            _ => self.build_considers(task, 1, u64::MAX),
        }
    }

    /// How long between looks for furniture to upgrade ([`Self::upgrade_every_hours`]).
    pub fn upgrade_every(&self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::from(self.upgrade_every_hours.max(1)) * 60 * 60)
    }

    /// [`Self::build_may`] for upgrading some kind of furniture.
    pub fn build_may_upgrade(&self) -> bool {
        Furniture::ALL
            .into_iter()
            .any(|k| self.build_may(BuildTask::Upgrade(k)))
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: PlayMode::Background,
            use_market: true,
            market_level: 10,
            request_min_pct: 150,
            market_keep: 1,
            request_sell_last: true,
            market_min_listing: 5_000,
            // The game suggests the base value; other players' offers sit well above it (the
            // price step showed a "Trade Min. Value" of over 3x). 1.3x still sells.
            market_markup_pct: 130,
            market_slot_max_price: 1_000_000,
            // Energy keeps coming in while the bot plays (it rose while the bot only waited, and
            // sat full at 290/290), and whatever arrives on a full bar is lost: surcharging from
            // 40% spends it before it fills. Discounts trade gold for energy, so only as a floor.
            surcharge_at_energy_pct: 40,
            discount_below_energy_pct: 10,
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
            build_mode: BuildMode::Settings,
            build_upgrades: true,
            build_expand: true,
            build_prefer: Vec::new(),
            build_max_pct: 10,
            build_keep_gold: 0,
            build_list: vec![
                BuildTask::Upgrade(Furniture::Rack),
                BuildTask::Upgrade(Furniture::Storage),
            ],
            build_weights: BuildWeights::default(),
            upgrade_every_hours: 6,
            tuning: Tuning::Manual,
            auto_every_mins: 60,
            auto_scope: AutoScope::FULL,
            trade_mode: TradeMode::Off,
            trade_risk: Risk::Medium,
            trade_rules: TradeRules::default(),
            trade_gems: false,
            trade_gem_cap: 0,
        }
    }
}

/// The lowest and highest markup a market offer gets (% of the item's base value). The
/// highest is kept well under the 10x a misread could make of a price.
pub const MARKUP_MIN_PCT: u16 = 100;
pub const MARKUP_MAX_PCT: u16 = 300;

/// A buyer's request paying at least this % of the item's value may take its last one (see
/// [`Settings::request_sell_last`]).
pub const REQUEST_LAST_PCT: u32 = 300;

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

    /// Every play setting back to its default ("Reset to default"). Kept: the game location, the
    /// play mode (Background or Idle, which depends on the PC), the first-run card, the update
    /// choice, and Manual or Auto with Auto's own choices.
    pub fn reset_to_default(&mut self) {
        *self = Self {
            mode: self.mode,
            game_path: self.game_path.take(),
            setup_done: self.setup_done,
            auto_update: self.auto_update,
            tuning: self.tuning,
            auto_every_mins: self.auto_every_mins,
            auto_scope: self.auto_scope,
            ..Self::default()
        };
    }
}

impl Settings {
    /// `settings.toml` in the OS config dir's `coinKeeper` folder (the history, activity log and
    /// screen pictures go next to it), or in `COINKEEPER_DIR` when that is set (to try the app
    /// without touching a real setup).
    pub fn path() -> PathBuf {
        std::env::var_os("COINKEEPER_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::config_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("coinKeeper")
            })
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
    /// Market trade slots bought (with gold).
    pub slots_bought: u32,
    /// Buyers' requests filled from stock, and the gold the market brought in: trades
    /// collected (as their cards read) plus requests filled. Also part of `gold_earned`.
    pub requests_filled: u32,
    pub market_gold: u64,
    /// Trading: items bought, the gold and gems paid, and their base value in all (what
    /// customers pay for them); expired offers put up again.
    pub trades_bought: u32,
    pub trade_gold_spent: u64,
    pub trade_gems_spent: u64,
    pub trade_value_bought: u64,
    pub offers_relisted: u32,
    /// City buildings whose finished upgrade ("COMPLETE") was collected.
    pub buildings_completed: u32,
    /// Hero parties sent on quests, and finished quests collected.
    pub quests_started: u32,
    pub quests_collected: u32,
    /// Free goal, achievement and title rewards claimed.
    pub rewards_claimed: u32,
    /// Furniture upgrades and shop expansions started, and the gold they cost.
    pub furniture_upgrades: u32,
    pub shop_expansions: u32,
    pub build_gold_spent: u64,
    pub clicks: u32,
    /// Last values read off the HUD, if visible.
    pub energy_pct: Option<u8>,
    pub shop_level: Option<u32>,
    pub gold: Option<u64>,
    pub gems: Option<u64>,
    /// Gold that came in this session: every rise of the gold counter (see [`BotStats::see_gold`]).
    pub gold_earned: u64,
    /// The last gold reading trusted, and one that jumped too far to trust yet.
    pub gold_last: Option<u64>,
    pub gold_odd: Option<u64>,
    /// Capture -> decision time of the last frame, and frames handled per second.
    pub frame_ms: f32,
    pub fps: f32,
    pub session_secs: u64,
    /// What only the player can fix, as the bot last saw it (the inventory full, a finished
    /// furniture upgrade with no room): shown with the status until it is fixed.
    pub needs_player: Vec<String>,
}

impl BotStats {
    /// Take a reading of the gold counter: rises count as gold earned, drops (gold spent) don't.
    /// A reading that jumps more than 5% at once is a misread until the next reading agrees;
    /// then the whole jump counts, once.
    pub fn see_gold(&mut self, gold: Option<u64>) {
        let Some(g) = gold else {
            return;
        };
        self.gold = Some(g);
        let Some(last) = self.gold_last else {
            self.gold_last = Some(g);
            return;
        };
        let small = g.abs_diff(last) <= last / 20 + 1_000;
        let confirmed = self.gold_odd == Some(g);
        if small || confirmed {
            self.gold_earned += g.saturating_sub(last);
            self.gold_last = Some(g);
            self.gold_odd = None;
        } else {
            self.gold_odd = Some(g);
        }
    }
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
