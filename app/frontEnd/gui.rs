#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! The window: a web page (`app/frontEnd/ui`) shown by Tauri 2 in the system's web view, and
//! the Rust behind it. The page draws the dashboard (Start/Stop, status, session stats, live
//! view, activity log), the first-run checklist, the Stats tab, the Basic and Advanced settings
//! tabs and the update bar; everything it shows comes from here, through a few commands:
//! [`state`] (polled), [`stats_page`], [`live_frame`] (the live view, one picture per call) and
//! the actions (Start/Stop, settings edits, updates...).
//!
//! The bot, the settings, the stats over time and the updater live in one [`App`] behind a
//! mutex. A driver thread ([`drive`]) keeps it going ten times a second: pulling the bot's
//! numbers, feeding Auto, holding the stop hotkey, saving settings, checking for updates.
//! This is the app's entry point; the bot and its types live in the `coinkeeper` library.

use coinkeeper::bot::{self, Bot, trade};
use coinkeeper::game::{self, GameInstall, screen};
use coinkeeper::stats::{self, History, Metric, Outcome};
use coinkeeper::types::{
    AUTO_EVERY_MINS, BotStats, BotStatus, BuildMode, BuildTask, Furniture, MARKUP_MAX_PCT,
    MARKUP_MIN_PCT, PlayMode, Preview, REQUEST_LAST_PCT, Risk, STOP_HOTKEYS, Settings, TradeMode,
    UPGRADE_EVERY_HOURS,
};
use coinkeeper::update::{self, Release};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, RunEvent, State};

/// Settings are written this long after the last change (so dragging a slider is one write).
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// How often to look for a new release while the app stays open.
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// How often the first-run checks (game installed/running, macOS permissions) are redone.
const RECHECK_EVERY: Duration = Duration::from_secs(4);
/// How often [`drive`] runs.
const DRIVE_EVERY: Duration = Duration::from_millis(100);
/// [`live_frame`] waits at most this long for a new picture before answering "none yet".
const LIVE_WAIT: Duration = Duration::from_secs(1);
/// JPEG quality of the live view (the picture is 480 wide; this keeps it ~30 KB).
const LIVE_QUALITY: u8 = 85;

/// Whether the bot is (still) working, i.e. the main button should read "Stop".
fn is_active(status: &BotStatus) -> bool {
    matches!(
        status,
        BotStatus::LaunchingGame | BotStatus::Running(_) | BotStatus::PausedForUser
    )
}

#[derive(Clone)]
enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Installing(String),
    /// Version installed, and whether it was installed automatically.
    Installed(String, bool),
    Failed(String),
}

/// First-run checks, redone every [`RECHECK_EVERY`].
struct Checks {
    game: Result<GameInstall, String>,
    game_running: bool,
    /// macOS: Screen Recording and Accessibility are allowed. Always true elsewhere.
    screen_recording: bool,
    accessibility: bool,
    /// `Settings::game_path` the checks ran with, and when.
    path: Option<PathBuf>,
    at: Instant,
}

impl Checks {
    fn run(settings: &Settings) -> Self {
        Self {
            game: game::find(settings),
            game_running: game::is_running(),
            screen_recording: mac::screen_recording_allowed(),
            accessibility: mac::accessibility_allowed(),
            path: settings.game_path.clone(),
            at: Instant::now(),
        }
    }

    fn all_ok(&self) -> bool {
        self.game.is_ok() && self.screen_recording && self.accessibility
    }
}

/// Time ranges on the Stats tab: seconds covered (`None` = everything) and seconds per chart
/// point, by the name the page uses.
fn range_span(range: &str) -> (&'static str, Option<u64>, u64) {
    match range {
        "week" => ("7 days", Some(7 * 86_400), 4 * 3_600),
        "month" => ("30 days", Some(30 * 86_400), 86_400),
        "all" => ("All", None, 86_400),
        _ => ("24 hours", Some(86_400), 1_800),
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Everything behind the window.
struct App {
    settings: Settings,
    /// What is on disk; differs from `settings` while a save is pending.
    saved: Settings,
    dirty_since: Option<Instant>,
    save_error: Option<String>,
    /// `screen::background_supported()`, asked once at startup.
    background: Result<(), String>,
    /// How Background mode clicks here (seamless or a brief focus hop), asked at startup.
    background_style: screen::BackgroundStyle,
    /// The running bot; it plays by `settings` as they are edited (see [`drive`]).
    bot: Option<Bot>,
    /// A bot being stopped on a helper thread (stopping joins its thread, which may take a moment).
    stopping: Option<JoinHandle<()>>,
    /// The latest session's numbers, log and picture; kept after Stop so the summary stays up.
    stats: BotStats,
    log: Vec<String>,
    preview: Option<Arc<Preview>>,
    /// Counts sessions, so the page tells a new session's pictures from the last one's.
    live_session: u64,
    /// When this session started, and how long it ran once it ended.
    session: Option<(Instant, Option<Duration>)>,
    /// One-line note under the status, e.g. "Stopped with Ctrl+Shift+X."
    notice: Option<String>,
    checks: Checks,
    /// The stop hotkey asked of the main thread (see [`hotkey`]), and why it couldn't be held.
    hotkey_wanted: Option<String>,
    hotkey_error: Option<String>,
    update: Arc<Mutex<UpdateState>>,
    last_update_check: Instant,
    relaunch_on_exit: bool,
    /// Stats over time and Auto (see `coinkeeper::stats`), fed while the bot runs.
    history: History,
}

/// Shared by the commands, the driver thread and the live-view waker.
struct Core {
    app: Mutex<App>,
    /// Bumped (and waited on) for each new live-view picture.
    frames: Mutex<u64>,
    new_frame: Condvar,
    /// The window is closing: the driver stops.
    closing: AtomicBool,
}

type Shared = Arc<Core>;

impl Core {
    fn app(&self) -> MutexGuard<'_, App> {
        self.app.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn frame_arrived(&self) {
        *self.frames.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.new_frame.notify_all();
    }
}

/// Make `settings` something the window can show and the bot can play by.
fn sanitize(settings: &mut Settings, background: &Result<(), String>) {
    if background.is_err() && settings.mode == PlayMode::Background {
        settings.mode = PlayMode::Idle;
    }
    // "" is "Off", a choice of its own; anything else must be a key we offer.
    if !settings.stop_hotkey.is_empty() && !STOP_HOTKEYS.contains(&settings.stop_hotkey.as_str()) {
        settings.stop_hotkey = Settings::default().stop_hotkey;
    }
    if !AUTO_EVERY_MINS.contains(&settings.auto_every_mins) {
        settings.auto_every_mins = Settings::default().auto_every_mins;
    }
    if !UPGRADE_EVERY_HOURS.contains(&settings.upgrade_every_hours) {
        settings.upgrade_every_hours = Settings::default().upgrade_every_hours;
    }
}

impl App {
    fn new(mut settings: Settings) -> Self {
        let saved = settings.clone();
        let background = screen::background_supported();
        let background_style = screen::background_style();
        sanitize(&mut settings, &background);
        // A test Auto was in the middle of when the app closed: back to the setting before it.
        let mut history = History::load();
        history.recover(&mut settings);
        Self {
            history,
            checks: Checks::run(&settings),
            settings,
            saved,
            dirty_since: None,
            save_error: None,
            background,
            background_style,
            bot: None,
            stopping: None,
            stats: BotStats::default(),
            log: Vec::new(),
            preview: None,
            live_session: 0,
            session: None,
            notice: None,
            hotkey_wanted: None,
            hotkey_error: None,
            update: Arc::new(Mutex::new(UpdateState::Idle)),
            last_update_check: Instant::now(),
            relaunch_on_exit: false,
        }
    }

    // ---- bot ----

    fn status(&self) -> BotStatus {
        self.bot.as_ref().map(Bot::status).unwrap_or_default()
    }

    fn active(&self) -> bool {
        is_active(&self.status()) && self.stopping.is_none()
    }

    fn start_bot(&mut self, core: &Shared) {
        self.stop_bot();
        self.save();
        self.stats = BotStats::default();
        self.log.clear();
        self.preview = None;
        self.live_session += 1;
        self.notice = None;
        self.session = Some((Instant::now(), None));
        let bot = Bot::start(self.settings.clone());
        let core = Arc::downgrade(core);
        bot.on_preview(move || {
            if let Some(core) = core.upgrade() {
                core.frame_arrived();
            }
        });
        self.bot = Some(bot);
    }

    fn stop_bot(&mut self) {
        if let Some(bot) = self.bot.take() {
            // Keep the session's last numbers on screen.
            self.stats = bot.stats();
            self.log = bot.log();
            self.end_session();
            self.history
                .end_session(unix_now(), &self.stats, &mut self.settings);
            self.stopping = Some(std::thread::spawn(move || bot.stop()));
        }
    }

    /// Stop the session clock (on Stop, or once the bot stopped by itself, e.g. on an error).
    /// Freezes it at what it showed: the bot's own count if it reported one.
    fn end_session(&mut self) {
        let bots = self.stats.session_secs;
        if let Some((start, end @ None)) = &mut self.session {
            *end = Some(if bots > 0 {
                Duration::from_secs(bots)
            } else {
                start.elapsed()
            });
        }
    }

    /// Pull the bot's latest numbers, log lines and picture.
    fn poll_bot(&mut self) {
        let Some(bot) = &self.bot else { return };
        self.stats = bot.stats();
        self.log = bot.log();
        if let Some(p) = bot.preview() {
            self.preview = Some(p);
        }
        let status = bot.status();
        let now = unix_now();
        if is_active(&status) {
            // Stats over time, and Auto's next step (which may change a setting; the bot gets
            // it in `drive`, like any edit).
            let playing = matches!(status, BotStatus::Running(_));
            self.history
                .tick(now, &self.stats, playing, &mut self.settings);
        } else {
            self.end_session();
            self.history
                .end_session(now, &self.stats, &mut self.settings);
        }
    }

    fn session_secs(&self) -> u64 {
        match self.session {
            // Ended: frozen. (A bot that stopped on an error still reports a growing count.)
            Some((_, Some(d))) => d.as_secs(),
            Some(_) if self.stats.session_secs > 0 => self.stats.session_secs,
            Some((start, None)) => start.elapsed().as_secs(),
            None => 0,
        }
    }

    // ---- settings ----

    fn save(&mut self) {
        match self.settings.save() {
            Ok(()) => {
                self.saved = self.settings.clone();
                self.dirty_since = None;
                self.save_error = None;
            }
            Err(e) => {
                // Retry after another SAVE_DELAY.
                self.dirty_since = Some(Instant::now());
                self.save_error = Some(format!("Couldn't save settings: {e}"));
            }
        }
    }

    fn save_if_changed(&mut self) {
        if self.settings == self.saved {
            self.dirty_since = None;
            return;
        }
        let since = *self.dirty_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= SAVE_DELAY {
            self.save();
        }
    }

    /// Apply an edit from the page: `patch` holds the changed fields only (nested ones as
    /// objects), merged over the current settings, so a change Auto just made elsewhere stays.
    fn patch_settings(&mut self, patch: Value) -> Result<(), String> {
        let mut now = serde_json::to_value(&self.settings).map_err(|e| e.to_string())?;
        merge(&mut now, patch);
        let mut next: Settings = serde_json::from_value(now).map_err(|e| e.to_string())?;
        sanitize(&mut next, &self.background);
        self.settings = next;
        Ok(())
    }

    // ---- updates ----

    fn update_state(&self) -> UpdateState {
        self.update
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn check_for_update(&mut self) {
        self.last_update_check = Instant::now();
        *self.update.lock().unwrap_or_else(|e| e.into_inner()) = UpdateState::Checking;
        let state = self.update.clone();
        std::thread::spawn(move || {
            let next = match update::check() {
                Ok(Some(release)) => UpdateState::Available(release),
                Ok(None) => UpdateState::UpToDate,
                Err(e) => UpdateState::Failed(e),
            };
            *state.lock().unwrap_or_else(|e| e.into_inner()) = next;
        });
    }

    fn install_update(&self, release: Release, auto: bool) {
        *self.update.lock().unwrap_or_else(|e| e.into_inner()) =
            UpdateState::Installing(release.version.clone());
        let state = self.update.clone();
        std::thread::spawn(move || {
            let next = match update::install(&release) {
                Ok(()) => UpdateState::Installed(release.version, auto),
                Err(e) => UpdateState::Failed(e),
            };
            *state.lock().unwrap_or_else(|e| e.into_inner()) = next;
        });
    }

    /// Periodic checks and auto-update. True when the app should restart into a new version.
    fn drive_updates(&mut self) -> bool {
        let state = self.update_state();
        if matches!(state, UpdateState::UpToDate | UpdateState::Failed(_))
            && self.last_update_check.elapsed() >= UPDATE_CHECK_EVERY
        {
            self.check_for_update();
        }
        if !self.settings.auto_update {
            return false;
        }
        match state {
            UpdateState::Available(release) if release.download_url.is_some() => {
                self.install_update(release, true);
                false
            }
            // Restart into the new version, but never in the middle of a game session.
            UpdateState::Installed(_, true) => {
                !is_active(&self.status()) && self.stopping.is_none()
            }
            _ => false,
        }
    }

    fn on_close(&mut self) {
        if let Some(bot) = self.bot.take() {
            self.history
                .end_session(unix_now(), &bot.stats(), &mut self.settings);
            bot.stop();
        }
        if let Some(t) = self.stopping.take() {
            let _ = t.join();
        }
        if self.settings != self.saved {
            self.save();
        }
        if self.relaunch_on_exit {
            let _ = update::relaunch();
        }
    }

    // ---- what the page shows ----

    /// Tone ("muted", "info", "good", "bad"), title and detail line for the current state.
    fn status_look(&self) -> (&'static str, String, String) {
        if self.stopping.is_some() {
            return ("muted", "Stopping...".into(), String::new());
        }
        let away = fmt_duration(self.settings.idle_after_secs);
        match self.status() {
            BotStatus::Stopped => (
                "muted",
                "Ready".into(),
                match self.settings.mode {
                    PlayMode::Idle => format!(
                        "Press Start, then leave your PC alone. coinKeeper starts playing after \
                         {away} and hands control back the moment you touch the mouse or keyboard."
                    ),
                    PlayMode::Background => {
                        "Press Start. coinKeeper plays in the game window while you keep using \
                         your PC."
                            .into()
                    }
                },
            ),
            BotStatus::LaunchingGame => (
                "info",
                "Starting Shop Titans".into(),
                "Opening the game and waiting for its window...".into(),
            ),
            BotStatus::Running(what) => (
                "good",
                "Playing".into(),
                if what.is_empty() {
                    "Watching the shop.".into()
                } else {
                    what
                },
            ),
            BotStatus::PausedForUser => (
                "info",
                "Waiting for you to step away".into(),
                format!(
                    "You're using the PC, so the bot is holding off. It plays after {away} \
                     without mouse or keyboard input."
                ),
            ),
            BotStatus::GameNotFound(msg) => ("bad", "Shop Titans not found".into(), msg),
            BotStatus::Error(e) => ("bad", "Stopped by a problem".into(), e),
        }
    }

    fn snapshot(&self) -> Value {
        let status = self.status();
        let active = is_active(&status);
        let (tone, title, detail) = self.status_look();
        let s = &self.stats;
        let tiles = [
            ("Customers served", compact(s.customers_served.into())),
            ("Surcharged", compact(s.surcharged.into())),
            ("Discounted", compact(s.discounted.into())),
            ("Turned away", compact(s.refused.into())),
            ("Crafts collected", compact(s.crafts_collected.into())),
            ("Crafts started", compact(s.crafts_started.into())),
            ("Trades collected", compact(s.trades_collected.into())),
            ("Offers listed", compact(s.offers_listed.into())),
            ("Requests filled", compact(s.requests_filled.into())),
            ("Trade slots bought", compact(s.slots_bought.into())),
            ("Gold from market", compact(s.market_gold)),
            ("Expired offers relisted", compact(s.offers_relisted.into())),
            ("Items bought to resell", compact(s.trades_bought.into())),
            ("Gold spent on them", compact(s.trade_gold_spent)),
            ("Gems spent on them", compact(s.trade_gems_spent)),
            ("Their base value", compact(s.trade_value_bought)),
            ("Buildings done", compact(s.buildings_completed.into())),
            ("Quests started", compact(s.quests_started.into())),
            ("Quests collected", compact(s.quests_collected.into())),
            ("Rewards claimed", compact(s.rewards_claimed.into())),
            ("Market trips", compact(s.market_trips.into())),
            ("Furniture upgrades", compact(s.furniture_upgrades.into())),
            ("Shop expansions", compact(s.shop_expansions.into())),
            ("Gold on building", compact(s.build_gold_spent)),
        ];
        let hud = [
            ("Gold", s.gold.map(compact)),
            ("Gems", s.gems.map(compact)),
            ("Shop level", s.shop_level.map(|l| l.to_string())),
        ]
        .map(|(k, v)| (k, v.unwrap_or_else(|| "—".into())));
        let mut foot = format!("{} clicks", compact(s.clicks.into()));
        if s.crafts_started > 0 {
            foot += &format!(" · {} crafts started", s.crafts_started);
        }
        if s.fps > 0.0 {
            foot += &format!(" · {:.1} looks/s · {:.0} ms each", s.fps, s.frame_ms);
        }

        let c = &self.checks;
        let game_found = match &c.game {
            Ok(install) => {
                let where_ = match install {
                    GameInstall::Steam => "Installed through Steam".to_string(),
                    GameInstall::Local(p) => format!("Using your copy at {}", p.display()),
                };
                let running = if c.game_running {
                    "; it's running now"
                } else {
                    ". coinKeeper opens it when you press Start"
                };
                Some(format!("{where_}{running}."))
            }
            Err(_) => None,
        };
        let (location_ok, location) = match (&self.settings.game_path, &c.game) {
            (Some(p), _) if !p.exists() => (false, "Nothing at that path.".to_string()),
            (_, Ok(GameInstall::Local(p))) => (true, format!("Found {}", p.display())),
            (_, Ok(GameInstall::Steam)) => (true, "Found Shop Titans in Steam.".into()),
            (_, Err(_)) => (false, "Shop Titans wasn't found.".into()),
        };

        let update = match self.update_state() {
            UpdateState::Idle => json!({ "kind": "idle" }),
            UpdateState::Checking => json!({ "kind": "checking" }),
            UpdateState::UpToDate => json!({ "kind": "uptodate" }),
            UpdateState::Available(r) => {
                let notes: Vec<Value> = update::release_notes(&r.notes)
                    .into_iter()
                    .map(|n| match n {
                        update::Note::Heading(t) => json!(["heading", t]),
                        update::Note::Bullet(t) => json!(["bullet", t]),
                        update::Note::Text(t) => json!(["text", t]),
                    })
                    .collect();
                json!({
                    "kind": "available",
                    "version": r.version,
                    "download": r.download_url.is_some(),
                    "page": r.page_url,
                    "notes": notes,
                })
            }
            UpdateState::Installing(v) => json!({ "kind": "installing", "version": v }),
            UpdateState::Installed(v, _) => json!({ "kind": "installed", "version": v }),
            UpdateState::Failed(e) => json!({ "kind": "failed", "error": e }),
        };

        json!({
            "settings": self.settings,
            "may_upgrade": self.settings.build_may_upgrade(),
            "status": {
                "tone": tone,
                "title": title,
                "detail": detail,
                "active": active,
                "stopping": self.stopping.is_some(),
                "launching": matches!(status, BotStatus::LaunchingGame),
                "game_not_found": matches!(status, BotStatus::GameNotFound(_)),
            },
            "clock": self.session.is_some().then(|| fmt_clock(self.session_secs())),
            "needs_player": if active { s.needs_player.clone() } else { Vec::new() },
            "hotkey_error": self.hotkey_error,
            "notice": self.notice,
            "tiles": tiles,
            "hud": hud,
            "energy": s.energy_pct,
            "foot": foot,
            "log": self.log,
            "live": { "session": self.live_session, "has": self.preview.is_some() },
            "checks": {
                "game_found": game_found,
                "game_error": c.game.as_ref().err(),
                "screen_recording": c.screen_recording,
                "accessibility": c.accessibility,
                "all_ok": c.all_ok(),
                "location_ok": location_ok,
                "location": location,
            },
            "update": update,
            "save_error": self.save_error,
            "auto_status": self.history.auto_status(&self.settings),
            "background": {
                "reason": self.background.as_ref().err()
                    .map(|r| r.trim_start_matches("Not available yet: ")),
                "style": self.background_style.describe(),
            },
        })
    }

    /// The Stats tab for `range` ("day", "week", "month", "all").
    fn stats_page(&self, range: &str) -> Value {
        let now = unix_now();
        let (label, span, bucket) = range_span(range);
        let h = &self.history;
        let first = h.samples.first().map_or(now, |s| s.t - s.secs);
        let from = span.map_or(first.saturating_sub(1), |d| now.saturating_sub(d));
        let played = h.played_secs(from, now);
        if played == 0 {
            return json!({ "played": 0 });
        }
        let rate = |m| {
            h.rate(m, from, now)
                .map_or("—".into(), |r| compact(r as u64))
        };
        // The same length of time just before, to compare with.
        let before = span.and_then(|d| h.rate(Metric::Gold, from.saturating_sub(d), from));
        let gold_now = h.rate(Metric::Gold, from, now);
        let trend = match (before, gold_now) {
            (Some(b), Some(n)) if b > 0.0 => {
                format!("{:+.0}% vs the {label} before", (n / b - 1.0) * 100.0)
            }
            _ => String::new(),
        };
        let tested: Vec<_> = h
            .changes
            .iter()
            .filter(|c| c.t > from && c.outcome != Outcome::Testing)
            .collect();
        let kept = tested.iter().filter(|c| c.outcome == Outcome::Kept).count();
        let tone = |o: Outcome| match o {
            Outcome::Kept => "good",
            Outcome::Testing => "gold",
            _ => "muted",
        };
        // Auto's changes, marked on the charts: kept in green, put back in grey, testing in gold.
        let marks: Vec<Value> = h
            .changes
            .iter()
            .filter(|c| c.t > from)
            .map(|c| {
                json!([
                    c.t,
                    tone(c.outcome),
                    format!("{}\n{}", c.what(), c.result())
                ])
            })
            .collect();
        let charts: Vec<Value> = [
            (Metric::Gold, "Gold earned per hour"),
            (Metric::Customers, "Customers served per hour"),
            (
                Metric::MarketGold,
                "Market gold per hour (trades collected, requests filled)",
            ),
        ]
        .into_iter()
        .map(|(m, title)| {
            let points: Vec<Value> = h
                .series(m, from, now, bucket)
                .into_iter()
                .map(|(t, v)| {
                    json!([
                        t,
                        v,
                        format!(
                            "{} per hour, {}",
                            compact(v as u64),
                            ago(now.saturating_sub(t))
                        )
                    ])
                })
                .collect();
            json!({ "title": title, "points": points })
        })
        .collect();
        let changes: Vec<Value> = h
            .changes
            .iter()
            .rev()
            .filter(|c| c.t > from)
            .take(50)
            .map(|c| {
                json!([
                    tone(c.outcome),
                    c.what(),
                    format!("{} · {}", c.result(), ago(now.saturating_sub(c.t)))
                ])
            })
            .collect();
        json!({
            "played": played,
            "from": from,
            "now": now,
            "start_label": ago(now.saturating_sub(from)),
            "tiles": [
                ["Gold per hour", rate(Metric::Gold)],
                ["Customers per hour", rate(Metric::Customers)],
                ["Crafts per hour", rate(Metric::Crafts)],
                ["Market gold per hour", rate(Metric::MarketGold)],
                ["Time played", fmt_duration(played)],
                ["Auto changes kept", format!("{kept} of {}", tested.len())],
            ],
            "trend": trend,
            "marks": marks,
            "charts": charts,
            "changes": changes,
        })
    }
}

/// Merge `patch` into `into`: objects field by field, anything else replaced.
fn merge(into: &mut Value, patch: Value) {
    match (into, patch) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                merge(a.entry(k).or_insert(Value::Null), v);
            }
        }
        (a, b) => *a = b,
    }
}

/// What the page needs once: the version, the choices each setting offers, fixed texts.
fn init_data() -> Value {
    let named = |v: Value, name: String| json!({ "value": v, "name": name });
    let risks: Vec<Value> = Risk::ALL
        .into_iter()
        .map(|r| {
            json!({
                "value": r,
                "name": r.name(),
                "text": describe_limits(&trade::Limits::risk(r)),
            })
        })
        .collect();
    json!({
        "version": update::CURRENT_VERSION,
        "os": std::env::consts::OS,
        // Macs have no Pause key.
        "stop_hotkeys": STOP_HOTKEYS
            .iter()
            .filter(|k| !(cfg!(target_os = "macos") && **k == "Pause"))
            .collect::<Vec<_>>(),
        "auto_every": AUTO_EVERY_MINS,
        "upgrade_every": UPGRADE_EVERY_HOURS,
        "markup": [MARKUP_MIN_PCT, MARKUP_MAX_PCT],
        "request_last_x": REQUEST_LAST_PCT / 100,
        "trade_tax_pct": trade::TAX_PCT,
        "build_modes": BuildMode::ALL.map(|m| named(json!(m), m.name().into())),
        "furniture": Furniture::ALL.map(|k| named(json!(k), k.name().into())),
        "build_tasks": BuildTask::all().map(|t| named(json!(t), t.name())).collect::<Vec<_>>(),
        "trade_modes": TradeMode::ALL.map(|m| named(json!(m), m.name().into())),
        "risks": risks,
        "settings_path": Settings::path().display().to_string(),
        "game_hint": game_exe_hint(),
        "releases_page": update::releases_page(),
        "auto_explain": format!(
            "A round plays the old and new value in {} alternating blocks (the start of each \
             isn't counted) and compares their gold per hour. A change wins a round when it \
             earned more and the chance it isn't really better is under {:.0}%; it is kept \
             after {} wins in a row, and tested the other way again after {} days.",
            stats::BLOCKS,
            stats::SIGNIFICANCE * 100.0,
            stats::WINS_NEEDED,
            stats::RETEST_AFTER_SECS / 86_400
        ),
    })
}

/// A risk level's limits in a sentence, for its card on the Basic tab.
fn describe_limits(l: &trade::Limits) -> String {
    format!(
        "Buys at {}%+ under the base value and {}+ gold an item, up to {}% of your gold an item \
         and {}% a day, skipping items you have {}+ of. Gems (if allowed) only for {} gold a \
         gem or more.",
        l.min_profit_pct,
        compact(l.min_gain),
        l.per_item_pct,
        l.daily_pct,
        l.max_stock,
        compact(l.gold_per_gem)
    )
}

/// One live-view picture for the page: a little-endian u32 header length, the header (JSON:
/// session, frame id, size, boxes), then the picture as a JPEG.
fn encode_frame(session: u64, p: &Preview) -> Vec<u8> {
    let header = json!({
        "session": session,
        "id": p.frame_id,
        "w": p.width,
        "h": p.height,
        "boxes": p.boxes,
    })
    .to_string();
    let mut out = Vec::with_capacity(48 * 1024);
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(header.as_bytes());
    let (w, h) = (p.width as usize, p.height as usize);
    if w > 0 && h > 0 && p.rgba.len() == w * h * 4 {
        let rgb: Vec<u8> = p
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[r, g, b, _]| [r, g, b])
            .collect();
        let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, LIVE_QUALITY).encode(
            &rgb,
            p.width,
            p.height,
            image::ExtendedColorType::Rgb8,
        );
    }
    out
}

// ---- the stop hotkey (main thread only) ----

/// The system-wide stop hotkey, only held while the bot plays. Its manager must live on the
/// main thread (the one running the window's event loop, which delivers the key).
mod hotkey {
    use super::*;

    /// Set by the key's handler, taken by [`drive`].
    pub static PRESSED: AtomicBool = AtomicBool::new(false);

    /// The manager (or why there is none), and the key it holds.
    type Keys = (Result<GlobalHotKeyManager, String>, Option<HotKey>);

    thread_local! {
        static KEYS: RefCell<Option<Keys>> = const { RefCell::new(None) };
    }

    pub fn init() {
        GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
            if e.state == HotKeyState::Pressed {
                PRESSED.store(true, Ordering::Relaxed);
            }
        }));
        let manager = GlobalHotKeyManager::new()
            .map_err(|e| format!("The stop hotkey isn't available on this system ({e})."));
        KEYS.with(|k| *k.borrow_mut() = Some((manager, None)));
    }

    /// Hold `want` (or nothing). Returns why it can't be held, if so.
    pub fn sync(want: Option<&str>) -> Option<String> {
        KEYS.with(|k| {
            let mut k = k.borrow_mut();
            let (manager, held) = k.as_mut()?;
            if let (Ok(m), Some(h)) = (&*manager, held.take()) {
                let _ = m.unregister(h);
            }
            // Drop presses that arrived for the previous key.
            PRESSED.store(false, Ordering::Relaxed);
            let want = want?;
            let manager = match manager {
                Ok(m) => m,
                Err(e) => return Some(e.clone()),
            };
            match want.parse::<HotKey>() {
                Ok(h) => match manager.register(h) {
                    Ok(()) => {
                        *held = Some(h);
                        None
                    }
                    Err(_) => Some(format!(
                        "{want} is already used by another app, so it can't stop the bot. \
                         Pick another key under Basic > Stop hotkey."
                    )),
                },
                Err(e) => Some(format!("Stop hotkey \"{want}\" isn't valid ({e}).")),
            }
        })
    }
}

/// Keeps the app going: ten times a second, pull the bot's numbers (and feed Auto), hold the
/// stop hotkey while playing, redo the checks, hand the bot the latest settings, save them,
/// and look after updates.
fn drive(core: Shared, handle: AppHandle) {
    while !core.closing.load(Ordering::Relaxed) {
        std::thread::sleep(DRIVE_EVERY);
        let mut app = core.app();
        if app.stopping.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(t) = app.stopping.take()
        {
            let _ = t.join();
        }
        app.poll_bot();
        let active = app.active();

        // Stop hotkey: held only while playing.
        let want = (active && !app.settings.stop_hotkey.is_empty())
            .then(|| app.settings.stop_hotkey.clone());
        if want != app.hotkey_wanted {
            app.hotkey_wanted = want.clone();
            app.hotkey_error = None;
            let core = core.clone();
            let _ = handle.run_on_main_thread(move || {
                let error = hotkey::sync(want.as_deref());
                core.app().hotkey_error = error;
            });
        }
        if hotkey::PRESSED.swap(false, Ordering::Relaxed) && active {
            app.stop_bot();
            app.notice = Some(format!("Stopped with {}.", app.settings.stop_hotkey));
        }

        if app.checks.at.elapsed() >= RECHECK_EVERY || app.checks.path != app.settings.game_path {
            app.checks = Checks::run(&app.settings);
        }
        // Every setting is live: the running bot plays by the edits from its next step on.
        if let Some(bot) = &app.bot {
            bot.update_settings(&app.settings);
        }
        app.save_if_changed();
        if app.drive_updates() {
            app.relaunch_on_exit = true;
            drop(app);
            handle.exit(0);
            return;
        }
    }
}

// ---- commands the page calls ----

/// What a command answers: its value, or a message for the page.
type Answer<T> = std::result::Result<T, String>;

#[tauri::command]
async fn init() -> Answer<Value> {
    Ok(init_data())
}

#[tauri::command]
async fn state(core: State<'_, Shared>) -> Answer<Value> {
    Ok(core.app().snapshot())
}

#[tauri::command]
async fn stats_page(range: String, core: State<'_, Shared>) -> Answer<Value> {
    Ok(core.app().stats_page(&range))
}

#[tauri::command]
async fn patch_settings(patch: Value, core: State<'_, Shared>) -> Answer<Value> {
    let mut app = core.app();
    app.patch_settings(patch)?;
    Ok(app.snapshot())
}

/// Start, or Stop if the bot is working.
#[tauri::command]
async fn start_stop(core: State<'_, Shared>) -> Answer<()> {
    let shared = core.inner().clone();
    let mut app = core.app();
    if app.stopping.is_some() {
        return Ok(());
    }
    if is_active(&app.status()) {
        app.stop_bot();
    } else {
        app.start_bot(&shared);
    }
    Ok(())
}

#[tauri::command]
async fn reset(which: String, core: State<'_, Shared>) -> Answer<Value> {
    let mut app = core.app();
    match which.as_str() {
        "advanced" => app.settings.reset_advanced(),
        _ => app.settings.reset_to_default(),
    }
    Ok(app.snapshot())
}

#[tauri::command]
async fn recheck(core: State<'_, Shared>) -> Answer<()> {
    let mut app = core.app();
    app.checks = Checks::run(&app.settings);
    Ok(())
}

#[tauri::command]
async fn check_update(core: State<'_, Shared>) -> Answer<()> {
    core.app().check_for_update();
    Ok(())
}

#[tauri::command]
async fn install_update(core: State<'_, Shared>) -> Answer<()> {
    let app = core.app();
    if let UpdateState::Available(release) = app.update_state()
        && release.download_url.is_some()
    {
        app.install_update(release, false);
    }
    Ok(())
}

#[tauri::command]
async fn restart_app(handle: AppHandle, core: State<'_, Shared>) -> Answer<()> {
    core.app().relaunch_on_exit = true;
    handle.exit(0);
    Ok(())
}

/// Open a folder: "record" (the activity log and pictures) or "settings".
#[tauri::command]
async fn open_folder(which: String) -> Answer<()> {
    let dir = match which.as_str() {
        "record" => bot::record_dir(),
        _ => Settings::path()
            .parent()
            .map(PathBuf::from)
            .ok_or("No settings folder")?,
    };
    let _ = std::fs::create_dir_all(&dir);
    open_path(dir.as_os_str());
    Ok(())
}

/// Open a GitHub page (a release) in the browser. Nothing else.
#[tauri::command]
async fn open_url(url: String) -> Answer<()> {
    if !url.starts_with("https://github.com/") {
        return Err("Only GitHub links open from here.".into());
    }
    open_path(url.as_ref());
    Ok(())
}

/// macOS permissions: "screen" asks for Screen Recording, "accessibility" opens its settings.
#[tauri::command]
async fn mac_allow(which: String) -> Answer<()> {
    match which.as_str() {
        "screen" => mac::request_screen_recording(),
        _ => mac::open_accessibility_settings(),
    }
    Ok(())
}

/// The next live-view picture after `session`/`after` (see [`encode_frame`]), waiting up to
/// [`LIVE_WAIT`] for one; empty when none came. The page asks again as soon as it has drawn
/// one, so pictures go up as fast as the bot makes them (30 a second) and never pile up.
#[tauri::command]
async fn live_frame(
    session: u64,
    after: Option<u64>,
    core: State<'_, Shared>,
) -> Answer<tauri::ipc::Response> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let deadline = Instant::now() + LIVE_WAIT;
        loop {
            let seen = *core.frames.lock().unwrap_or_else(|e| e.into_inner());
            {
                // The running bot's newest picture, else the last one kept (after Stop).
                let app = core.app();
                let newest = app.bot.as_ref().and_then(Bot::preview);
                if let Some(p) = newest.or_else(|| app.preview.clone())
                    && (app.live_session != session || Some(p.frame_id) != after)
                {
                    let s = app.live_session;
                    drop(app);
                    return encode_frame(s, &p);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Vec::new();
            }
            let frames = core.frames.lock().unwrap_or_else(|e| e.into_inner());
            if *frames == seen {
                let _ = core.new_frame.wait_timeout(frames, left);
            }
        }
    })
    .await
    .map(tauri::ipc::Response::new)
    .map_err(|e| e.to_string())
}

// ---- small helpers ----

/// 1,284 / 12.9K / 4.2M.
fn compact(n: u64) -> String {
    match n {
        0..10_000 => {
            let s = n.to_string();
            if s.len() > 3 {
                format!("{},{}", &s[..s.len() - 3], &s[s.len() - 3..])
            } else {
                s
            }
        }
        10_000..1_000_000 => format!("{:.1}K", n as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.1}B", n as f64 / 1e9),
    }
}

/// "45 s", "2 min", "1 min 30 s", "1 h 5 min".
fn fmt_duration(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3_600 if secs.is_multiple_of(60) => format!("{} min", secs / 60),
        60..3_600 => format!("{} min {} s", secs / 60, secs % 60),
        _ => format!("{} h {} min", secs / 3_600, secs % 3_600 / 60),
    }
}

/// "0:04:31".
fn fmt_clock(secs: u64) -> String {
    format!("{}:{:02}:{:02}", secs / 3_600, secs % 3_600 / 60, secs % 60)
}

/// "just now", "5 min ago", "3 h ago", "2 days ago".
fn ago(secs: u64) -> String {
    match secs {
        0..60 => "just now".into(),
        60..3_600 => format!("{} min ago", secs / 60),
        3_600..172_800 => format!("{} h ago", secs / 3_600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

fn game_exe_hint() -> &'static str {
    if cfg!(windows) {
        r"e.g. D:\Games\ShopTitans\ShopTitan.exe"
    } else if cfg!(target_os = "macos") {
        "e.g. /Applications/Shop Titans.app"
    } else {
        "Path to the ShopTitan executable"
    }
}

/// Open a folder or a link with the OS.
fn open_path(path: &std::ffi::OsStr) {
    let opener = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener).arg(path).spawn();
}

/// macOS privacy permissions coinKeeper needs: Screen Recording (to see the game) and
/// Accessibility (to click). Elsewhere everything reports allowed.
#[cfg(target_os = "macos")]
mod mac {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> u8;
    }

    pub fn screen_recording_allowed() -> bool {
        // SAFETY: no arguments; only reads this process's permission state.
        unsafe { CGPreflightScreenCaptureAccess() }
    }

    pub fn accessibility_allowed() -> bool {
        // SAFETY: as above.
        unsafe { AXIsProcessTrusted() != 0 }
    }

    /// Show the system prompt (first time) and open the Screen Recording settings page.
    pub fn request_screen_recording() {
        // SAFETY: as above; may show a system dialog.
        unsafe { CGRequestScreenCaptureAccess() };
        open("Privacy_ScreenCapture");
    }

    pub fn open_accessibility_settings() {
        open("Privacy_Accessibility");
    }

    fn open(pane: &str) {
        let _ = std::process::Command::new("open")
            .arg(format!(
                "x-apple.systempreferences:com.apple.preference.security?{pane}"
            ))
            .spawn();
    }
}

#[cfg(not(target_os = "macos"))]
mod mac {
    pub fn screen_recording_allowed() -> bool {
        true
    }
    pub fn accessibility_allowed() -> bool {
        true
    }
    pub fn request_screen_recording() {}
    pub fn open_accessibility_settings() {}
}

fn main() {
    bot::log_panics(bot::record_dir());
    update::cleanup_old();
    let core: Shared = Arc::new(Core {
        app: Mutex::new(App::new(Settings::load())),
        frames: Mutex::new(0),
        new_frame: Condvar::new(),
        closing: AtomicBool::new(false),
    });
    core.app().check_for_update();
    let app = tauri::Builder::default()
        .manage(core.clone())
        .invoke_handler(tauri::generate_handler![
            init,
            state,
            stats_page,
            patch_settings,
            start_stop,
            reset,
            recheck,
            check_update,
            install_update,
            restart_app,
            open_folder,
            open_url,
            mac_allow,
            live_frame,
        ])
        .setup(|app| {
            // On the main thread, where the hotkey's events arrive.
            hotkey::init();
            let core = app.state::<Shared>().inner().clone();
            let handle = app.handle().clone();
            std::thread::spawn(move || drive(core, handle));
            Ok(())
        })
        .build(tauri::generate_context!("app/frontEnd/tauri.conf.json"));
    let app = match app {
        Ok(app) => app,
        Err(e) => {
            bot::append_activity(&bot::record_dir(), &format!("The window didn't open: {e}"));
            eprintln!("coinKeeper: the window didn't open: {e}");
            std::process::exit(1);
        }
    };
    app.run(move |_, event| {
        if let RunEvent::Exit = event {
            core.closing.store(true, Ordering::Relaxed);
            hotkey::sync(None);
            core.app().on_close();
        }
    });
}
