//! The bot loop: see -> read -> decide -> act, on its own thread.
//!
//! - **see**: [`Screen::capture`] grabs the game window.
//! - **read**: [`vision`] turns the frame into a [`Reading`] (customers, buttons, energy...).
//! - **decide**: [`Brain::decide`] picks one [`Action`] from the reading and the settings.
//!   It is pure (no I/O), so it is unit-tested without the game.
//! - **act**: the click is scaled back to window pixels and sent with
//!   [`Screen::click_checked`], which re-checks the target on a fresh frame and gives up on
//!   Stop (or a play-mode switch) right until the press.
//!
//! The loop never sleeps a fixed time after acting: once it clicks, it keeps capturing until
//! the game visibly reacts (the area around the click or the whole picture changes), then
//! reads the new screen as soon as its buttons hold still. Nothing happening on screen means
//! a short poll ([`MAX_POLL`]). Counters in [`BotStats`] only count clicks the game reacted to;
//! a sale or collect only once the screen after it shows it went through (a popup saying no,
//! such as "Item Locked", is a reaction but no sale).
//!
//! The thread checks the stop flag between every step and sleeps in short slices, so
//! [`Bot::stop`] returns within about one frame.
//!
//! Settings are live: [`Bot::update_settings`] hands the thread new ones at any time, and it
//! plays by them from its next step on (thresholds, market, timings, idle wait, frozen-screen
//! check, game path for the next launch). A new play mode re-attaches to the game window
//! without restarting anything; a click still waiting for its press is called off first.

use crate::game;
use crate::game::screen::{self, Frame, Screen};
use crate::types::{
    BotStats, BotStatus, BuildTask, Furniture, MARKUP_MAX_PCT, PlayMode, Preview, Settings,
    TradeMode,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vision::{Bubble, BubbleKind, Button, Canvas, OfferStep, Reading};

pub struct Bot {
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
    started: Instant,
    thread: Option<JoinHandle<()>>,
}

/// What the bot thread reports to the GUI, and the settings the GUI gives it.
#[derive(Default)]
struct Shared {
    status: Mutex<BotStatus>,
    stats: Mutex<BotStats>,
    log: Mutex<VecDeque<String>>,
    /// The last picture the bot acted on; shared with the GUI, not copied.
    preview: Mutex<Option<Arc<Preview>>>,
    /// Called after each new picture (the GUI asks for a repaint).
    preview_wake: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// The settings to play by; [`Bot::update_settings`] replaces them at any time.
    settings: Mutex<Settings>,
    /// Bumped (with `settings` locked) on every change, so the thread notices cheaply.
    settings_rev: AtomicU64,
    /// Where to keep the activity log and pictures of screens the bot got stuck on (see
    /// [`record_dir`]); none for stand-in games.
    record: Option<std::path::PathBuf>,
}

/// The folder with `activity.log` (every log line, with the time) and `screens/` (the last
/// few screens the bot didn't recognize), next to the settings file.
pub fn record_dir() -> std::path::PathBuf {
    Settings::path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| ".".into())
}

/// What the bot remembers from one session to the next, in `memory.json` in the
/// [`record_dir`]: when it last looked for furniture to upgrade (seconds since 1970), so that
/// [`Settings::upgrade_every`] holds across Stop / Start and app restarts. (Each Start used to
/// look straight away, and spend: 12,500 then 25,000 gold one night.)
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Memory {
    pub upgrade_look: Option<u64>,
}

impl Memory {
    fn path(dir: &std::path::Path) -> std::path::PathBuf {
        dir.join("memory.json")
    }

    /// What was remembered in `dir` (nothing if there is no file or it doesn't read).
    pub fn load(dir: &std::path::Path) -> Self {
        std::fs::read_to_string(Self::path(dir))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Remember this in `dir`. Best effort: a full disk never stops the bot.
    pub fn save(&self, dir: &std::path::Path) {
        let _ = std::fs::create_dir_all(dir);
        let (path, tmp) = (Self::path(dir), dir.join("memory.json.tmp"));
        if let Ok(text) = serde_json::to_string_pretty(self)
            && std::fs::write(&tmp, text).is_ok()
        {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// The activity log is started over (the old one kept as `activity.old.log`) past this size.
const RECORD_LOG_MAX: u64 = 2_000_000;

/// Append `line` to `activity.log` in `dir`, with the time. Best effort: a full disk never
/// stops the bot.
pub fn append_activity(dir: &std::path::Path, line: &str) {
    use std::io::Write;
    // One writer at a time (the bot's thread, a panic on another), so lines never interleave
    // and the log is started over only once.
    static WRITING: Mutex<()> = Mutex::new(());
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let path = dir.join("activity.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > RECORD_LOG_MAX) {
        let _ = std::fs::rename(&path, dir.join("activity.old.log"));
    }
    let _ = std::fs::create_dir_all(dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let text = format!("{} {line}\n", utc_stamp(unix_secs()));
        let _ = f.write_all(text.as_bytes());
    }
}

/// From now on a panic on any thread (the window's too, which would otherwise vanish without
/// a word) is written to the activity log in `dir`, then handled as before.
pub fn log_panics(dir: std::path::PathBuf) {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        append_activity(
            &dir,
            &format!(
                "coinKeeper hit a bug on its {} thread: {}",
                thread.name().unwrap_or("unnamed"),
                info.to_string().replace('\n', " ")
            ),
        );
        before(info);
    }));
}

/// How often the activity log notes how much memory the app uses.
const MEMORY_NOTE_EVERY: Duration = Duration::from_secs(60 * 60);
/// Pictures of unrecognized screens kept, and at most one saved per this long.
const RECORD_SCREENS: usize = 30;
const RECORD_SCREEN_EVERY: Duration = Duration::from_secs(60);
/// At most one picture of a finished trade whose gold didn't read per this long.
pub const TRADE_PICTURE_EVERY: Duration = Duration::from_secs(30 * 60);

/// Something done at most once every so often (a picture kept).
#[derive(Clone, Copy, Debug)]
pub struct Throttle {
    every: Duration,
    last: Option<Instant>,
}

impl Throttle {
    pub fn new(every: Duration) -> Self {
        Self { every, last: None }
    }

    /// Whether it may be done at `now`; if so it counts as done then.
    pub fn ready(&mut self, now: Instant) -> bool {
        let ready = self
            .last
            .is_none_or(|t| now.duration_since(t) >= self.every);
        if ready {
            self.last = Some(now);
        }
        ready
    }
}

/// Seconds since 1970 as "YYYY-MM-DD HH:MM:SS" (UTC).
fn utc_stamp(secs: u64) -> String {
    let (days, s) = ((secs / 86_400) as i64, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Lock `m` even if a panic on the bot thread poisoned it (the data is plain values, still
/// fine to read and overwrite), so the GUI never panics on it.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Log lines kept for the GUI.
const LOG_LINES: usize = 300;
/// Width of the GUI's live view (the work-space picture at half size).
const PREVIEW_W: u32 = 480;

impl Bot {
    /// Launch the game if needed and start playing with `settings`.
    pub fn start(settings: Settings) -> Self {
        Self::start_recording(settings, ShopTitans, Some(record_dir()))
    }

    /// [`Bot::start`] on another [`Game`] (tests play a stand-in). Nothing is written to disk.
    pub fn start_with(settings: Settings, game: impl Game) -> Self {
        Self::start_recording(settings, game, None)
    }

    /// [`Bot::start_with`], keeping the activity log and pictures of unrecognized screens in
    /// `record` (see [`record_dir`]).
    pub fn start_recording(
        settings: Settings,
        game: impl Game,
        record: Option<std::path::PathBuf>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared {
            settings: Mutex::new(settings),
            record,
            ..Shared::default()
        });
        *lock(&shared.status) = BotStatus::LaunchingGame;
        let ctl = Ctl {
            stop: stop.clone(),
            shared: shared.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("coinkeeper-bot".into())
            .spawn(move || run(game, ctl))
            .ok();
        if thread.is_none() {
            *lock(&shared.status) = BotStatus::Error("couldn't start the bot thread".into());
        }
        Self {
            stop,
            shared,
            started: Instant::now(),
            thread,
        }
    }

    /// Play by `settings` from now on. The running bot picks them up at its next step (within
    /// about one frame); nothing restarts. Cheap when nothing changed, so the GUI calls it
    /// every frame. A new play mode also calls off a click still waiting for its press.
    pub fn update_settings(&self, settings: &Settings) {
        let mut cur = lock(&self.shared.settings);
        if *cur != *settings {
            *cur = settings.clone();
            self.shared.settings_rev.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn status(&self) -> BotStatus {
        lock(&self.shared.status).clone()
    }

    /// Session counters and HUD readings for the dashboard.
    pub fn stats(&self) -> BotStats {
        let mut s = lock(&self.shared.stats).clone();
        s.session_secs = self.started.elapsed().as_secs();
        s
    }

    /// The most recent log lines (oldest first, at most a few hundred), e.g. "Surcharged a customer".
    pub fn log(&self) -> Vec<String> {
        lock(&self.shared.log).iter().cloned().collect()
    }

    /// The last frame the bot acted on, downscaled, with what it recognized in that same frame.
    /// Shared, not copied: cheap to call every repaint (compare `frame_id` to spot a new one).
    pub fn preview(&self) -> Option<Arc<Preview>> {
        lock(&self.shared.preview).clone()
    }

    /// Call `wake` (on the bot thread) each time a new picture is ready, e.g. to repaint the GUI.
    /// Replaces any earlier one.
    pub fn on_preview(&self, wake: impl Fn() + Send + 'static) {
        *lock(&self.shared.preview_wake) = Some(Box::new(wake));
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        *lock(&self.shared.status) = BotStatus::Stopped;
    }
}

impl Drop for Bot {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The thread's handle on the stop flag and what the GUI shows.
struct Ctl {
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
}

impl Ctl {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Show `s`; entering a state other than plain playing is also logged.
    fn set(&self, s: BotStatus) {
        let mut cur = lock(&self.shared.status);
        if *cur == s {
            return;
        }
        let kind_changed = std::mem::discriminant(&*cur) != std::mem::discriminant(&s);
        *cur = s.clone();
        drop(cur);
        if kind_changed && !matches!(s, BotStatus::Running(_)) {
            self.log(s.describe());
        }
    }

    /// Add a line to the log; a repeat of the last line becomes "line (x2)".
    fn log(&self, line: impl Into<String>) {
        let line = line.into();
        self.write_record(&line);
        let mut log = lock(&self.shared.log);
        if let Some(last) = log.back_mut() {
            let (base, n) = match last.rsplit_once(" (x") {
                Some((b, n)) if n.ends_with(')') => (b, n[..n.len() - 1].parse().unwrap_or(1)),
                _ => (last.as_str(), 1u32),
            };
            if base == line {
                *last = format!("{line} (x{})", n + 1);
                return;
            }
        }
        if log.len() >= LOG_LINES {
            log.pop_front();
        }
        log.push_back(line);
    }

    /// Append `line` to `activity.log`, with the time. Best effort: a full disk never stops the
    /// bot.
    fn write_record(&self, line: &str) {
        if let Some(dir) = &self.shared.record {
            append_activity(dir, line);
        }
    }

    /// Note in the activity log how much memory the app uses (every
    /// [`MEMORY_NOTE_EVERY`], so a slow leak shows long before it hurts).
    fn note_memory(&self) {
        if let Some(mb) = game::memory_mb() {
            let threads = game::thread_count().map_or(String::new(), |n| format!(", {n} threads"));
            self.write_record(&format!("Memory in use: {mb} MB{threads}"));
        }
    }

    /// Keep a picture of `frame` (a screen the bot didn't recognize, the game looking stuck,
    /// a finished trade whose gold didn't read) in `screens/`, the newest [`RECORD_SCREENS`]
    /// only; logged by name.
    fn record_screen(&self, frame: &Frame, why: &str) {
        let Some(dir) = &self.shared.record else {
            return;
        };
        let dir = dir.join("screens");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let name = format!(
            "{}-{why}.png",
            utc_stamp(unix_secs()).replace([' ', ':'], "-")
        );
        let img = vision::Image::from_rgba(frame.width, frame.height, &frame.rgba);
        if img.save_png(&dir.join(&name)).is_err() {
            return;
        }
        self.write_record(&format!("Saved a picture of the screen: screens/{name}"));
        let mut old: Vec<_> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "png"))
            .collect();
        old.sort();
        let extra = old.len().saturating_sub(RECORD_SCREENS);
        for p in &old[..extra] {
            let _ = std::fs::remove_file(p);
        }
    }

    fn stats(&self, f: impl FnOnce(&mut BotStats)) {
        f(&mut lock(&self.shared.stats));
    }

    /// The settings to play by now, and their revision.
    fn settings(&self) -> (u64, Settings) {
        let s = lock(&self.shared.settings);
        (self.settings_rev(), s.clone())
    }

    fn settings_rev(&self) -> u64 {
        self.shared.settings_rev.load(Ordering::Relaxed)
    }

    /// The user wants a play mode other than `mode`, the one the window is attached in.
    fn mode_changed(&self, mode: PlayMode) -> bool {
        lock(&self.shared.settings).mode != mode
    }

    /// Wait out the click delay since `last_click` plus `jitter` (per mille of the random
    /// extra wait): clicks are never closer together than that. A click whose time has long
    /// come (the game took longer than that to get there) goes at once. Re-reads both
    /// settings while waiting, so a new value applies at once.
    /// Gives up when stopping, or when the user wants a play mode other than `mode` (the
    /// click decided on is then dropped, and the window re-attached first). Calls `meanwhile`
    /// between naps (to keep the live view moving).
    ///
    /// Returns up to [`PRESS_LOOK`] early, with when the click is due: [`press`] takes its last
    /// look meanwhile, then waits for the rest.
    fn click_gap(
        &self,
        last_click: Option<Instant>,
        jitter: u64,
        mode: PlayMode,
        mut meanwhile: impl FnMut(),
    ) -> Result<Instant, Press> {
        let start = Instant::now();
        loop {
            if self.stopped() {
                return Err(Press::Stopped);
            }
            if self.mode_changed(mode) {
                return Err(Press::ModeChanged);
            }
            let (delay, extra) = {
                let s = lock(&self.shared.settings);
                (s.click_delay_ms, s.click_jitter_ms * jitter / 1000)
            };
            let due = last_click.map_or(start, |t| {
                (t + Duration::from_millis(delay + extra)).max(start)
            });
            let left = || due.saturating_duration_since(Instant::now());
            if left() <= PRESS_LOOK {
                return Ok(due);
            }
            meanwhile();
            std::thread::sleep(
                left()
                    .saturating_sub(PRESS_LOOK)
                    .min(Duration::from_millis(4)),
            );
        }
    }

    /// Sleep up to `d`, waking early when asked to stop. Returns false if stopping.
    fn sleep(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        while !self.stopped() {
            let now = Instant::now();
            if now >= end {
                return true;
            }
            std::thread::sleep((end - now).min(Duration::from_millis(20)));
        }
        false
    }
}

/// The game as the bot loop uses it: [`ShopTitans`], or a stand-in in tests.
pub trait Game: Send + 'static {
    type Window: GameWindow;
    /// `Ok` if the game is installed (in Steam, or at `settings.game_path`); `Err` tells the
    /// user what to do.
    fn find(&mut self, settings: &Settings) -> Result<(), String>;
    /// Attach to the open game window, to play in `mode`. `Err` if it isn't open.
    fn attach(&mut self, mode: PlayMode) -> Result<Self::Window, String>;
    /// Start the game as `settings` say; then [`Game::attach`] until its window shows.
    fn launch(&mut self, settings: &Settings) -> Result<(), String>;
    /// Close the game, so it can be started afresh.
    fn close(&mut self) -> Result<(), String>;
}

/// An attached game window (see [`Screen`]; coordinates are in its client area).
pub trait GameWindow {
    /// The play mode it was attached for.
    fn mode(&self) -> PlayMode;
    fn capture(&mut self) -> Result<Frame, String>;
    fn is_open(&self) -> bool;
    /// How long since the user last touched mouse or keyboard.
    fn user_idle_for(&self) -> Duration;
    /// [`Screen::click_checked`].
    fn click_checked(
        &mut self,
        x: u32,
        y: u32,
        cancel: &dyn Fn() -> bool,
        still_valid: &mut dyn FnMut(&Frame, &mut dyn FnMut()) -> bool,
        view: &mut dyn screen::View,
    ) -> Result<(), String>;
}

/// The real game.
pub struct ShopTitans;

impl Game for ShopTitans {
    type Window = Screen;

    fn find(&mut self, settings: &Settings) -> Result<(), String> {
        game::find(settings).map(|_| ())
    }

    fn attach(&mut self, mode: PlayMode) -> Result<Screen, String> {
        Screen::attach(mode)
    }

    fn launch(&mut self, settings: &Settings) -> Result<(), String> {
        // Don't start a game the bot couldn't play in this mode anyway.
        if settings.mode == PlayMode::Background {
            screen::background_supported()?;
        }
        game::launch(&game::find(settings)?)
    }

    fn close(&mut self) -> Result<(), String> {
        game::close()
    }
}

impl GameWindow for Screen {
    fn mode(&self) -> PlayMode {
        self.mode
    }

    fn capture(&mut self) -> Result<Frame, String> {
        Screen::capture(self)
    }

    fn is_open(&self) -> bool {
        Screen::is_open(self)
    }

    fn user_idle_for(&self) -> Duration {
        Screen::user_idle_for(self)
    }

    fn click_checked(
        &mut self,
        x: u32,
        y: u32,
        cancel: &dyn Fn() -> bool,
        still_valid: &mut dyn FnMut(&Frame, &mut dyn FnMut()) -> bool,
        view: &mut dyn screen::View,
    ) -> Result<(), String> {
        Screen::click_viewed(self, x, y, cancel, still_valid, view)
    }
}

fn run(mut game: impl Game, ctl: Ctl) {
    // A bug must not leave the GUI showing "Playing" forever: a panic ends the session with
    // an error instead.
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| play(&mut game, &ctl)))
        .unwrap_or_else(|p| {
            let why = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown error".into());
            ctl.log(format!("The bot crashed: {why}"));
            Err(BotStatus::Error(format!("the bot crashed: {why}")))
        });
    if ctl.stopped() {
        ctl.set(BotStatus::Stopped);
    } else if let Err(end) = outcome {
        ctl.set(end);
    }
}

/// Find the game, start it if needed and attach to its window, all by the latest settings
/// (game path, play mode, and how long the game may take to open, even while it loads).
fn connect<G: Game>(game: &mut G, ctl: &Ctl) -> Result<G::Window, BotStatus> {
    ctl.set(BotStatus::LaunchingGame);
    let (_, settings) = ctl.settings();
    game.find(&settings).map_err(BotStatus::GameNotFound)?;
    if let Ok(s) = game.attach(settings.mode) {
        return Ok(s);
    }
    game.launch(&settings).map_err(BotStatus::Error)?;
    ctl.log("Started Shop Titans");
    let launched = Instant::now();
    let mut last = String::new();
    loop {
        let (_, settings) = ctl.settings();
        if launched.elapsed() >= Duration::from_secs(settings.launch_timeout_secs.max(5)) {
            return Err(BotStatus::Error(format!(
                "Shop Titans didn't open within {} s. {last}",
                settings.launch_timeout_secs
            )));
        }
        match game.attach(settings.mode) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
        if !ctl.sleep(Duration::from_secs(1)) {
            return Err(BotStatus::Stopped);
        }
    }
}

/// How [`switch_mode`] went.
enum Switch<W> {
    /// Attached for the new mode.
    Done(W),
    /// The game window is still open but refused to attach for the new mode (why): the old
    /// window, to try again later with.
    Refused(W, String),
}

/// Play on in `mode` (the user switched mid-session): attach to the game window afresh for
/// it, without restarting anything. If the window is gone, find (or start) the game again.
fn switch_mode<G: Game>(
    game: &mut G,
    ctl: &Ctl,
    screen: G::Window,
    mode: PlayMode,
) -> Result<Switch<G::Window>, BotStatus> {
    match game.attach(mode) {
        Ok(s) => {
            ctl.log(format!("Now playing in {} mode", mode.name()));
            Ok(Switch::Done(s))
        }
        Err(e) if screen.is_open() => Ok(Switch::Refused(screen, e)),
        Err(_) => {
            drop(screen);
            connect(game, ctl).map(Switch::Done)
        }
    }
}

/// A play-mode switch the game window refused: which mode, when to try again, and the wait
/// before that try (doubled after each refusal, up to [`SWITCH_RETRY_MAX`]).
struct SwitchRetry {
    mode: PlayMode,
    next: Instant,
    wait: Duration,
}

/// After a refused play-mode switch, try again after this long, then twice as long each time,
/// up to the max.
const SWITCH_RETRY_FIRST: Duration = Duration::from_millis(500);
const SWITCH_RETRY_MAX: Duration = Duration::from_secs(30);

/// How long to wait between looks while nothing happens.
fn poll_every(settings: &Settings) -> Duration {
    Duration::from_millis(settings.tick_ms.max(10)).min(MAX_POLL)
}

/// Longest pause between two looks at the screen while nothing is happening (the
/// `tick_ms` setting can make it shorter, not longer), so customers are served as they arrive.
pub const MAX_POLL: Duration = Duration::from_millis(100);
/// What the bot says while the shop has nothing for it: the screen is then looked at only every
/// `tick_ms`. Any other wait is on the game (a menu opening, a sale going through) and looks
/// again at the next picture ([`WAIT_LOOK`]).
pub const WAITING_FOR_CUSTOMERS: &str = "Waiting for customers";
const WAIT_LOOK: Duration = Duration::from_millis(15);
/// A click whose delay still runs takes its last look (see [`press`]) in the last of it, about
/// as long as the look takes. (Measured live: the delay held back 38% of clicks, and the look
/// came on top of it, 30 ms.) The press itself still waits for the whole delay.
pub const PRESS_LOOK: Duration = Duration::from_millis(30);
/// Give up waiting for the game to react to a click after this long. (Measured live: every
/// click the game took reacted within 230 ms, loading screens included.)
const REACT_TIMEOUT: Duration = Duration::from_millis(700);
/// A tap the game answers at once or not at all ([`Pending::quick`]) is given up on sooner:
/// at twice the second slowest of the last [`QUICK_KEPT`] answers to clicks the game answers at
/// once ([`Pending::prompt`]; one slow one, as the crafting menu opening can be, is no slow
/// game), plus a margin, never sooner than this (a game slowed down gets
/// longer, up to [`REACT_TIMEOUT`]). Measured live: of some 3,600 customer and crafting menu
/// taps answered, all but two within 310 ms; a customer's bubble that never answers (the
/// shopkeeper's gift) and a locked kind of the menu are tapped again and again.
const QUICK_REACT_MIN: Duration = Duration::from_millis(400);
const QUICK_REACT_MARGIN: Duration = Duration::from_millis(100);
const QUICK_KEPT: usize = 16;
/// ...never sooner than this for a kind of the crafting menu known to work ([`Brain::knows_kind`]),
/// where a tap too many does no harm (it is selected already). Measured live, runs 20 to 26: of
/// 1,338 menu taps answered, all but two within 250 ms; an ignored one was waited on for 400 ms,
/// and one ignored twice in a row for 700 ms more.
const KNOWN_REACT_MIN: Duration = Duration::from_millis(200);

/// How long the game has to react to `p`, after the prompt answers `recent`.
fn react_timeout(p: &Pending, recent: &std::collections::VecDeque<Duration>) -> Duration {
    if p.quick() {
        quick_timeout(p.known, recent)
    } else {
        REACT_TIMEOUT
    }
}

/// How long the game has to answer a tap it answers at once or not at all, after the prompt
/// answers `recent` (see [`QUICK_REACT_MIN`]; `known`: see [`KNOWN_REACT_MIN`]).
pub fn quick_timeout(known: bool, recent: &std::collections::VecDeque<Duration>) -> Duration {
    let mut slow: Vec<_> = recent.iter().copied().collect();
    slow.sort_unstable();
    let slowest = slow.iter().rev().nth(1).or(slow.last()).copied();
    let least = if known {
        KNOWN_REACT_MIN
    } else {
        QUICK_REACT_MIN
    };
    (slowest.unwrap_or_default() * 2 + QUICK_REACT_MARGIN).clamp(least, REACT_TIMEOUT)
}
/// After a click Windows refused (not the user being busy), wait this long before the next.
const CLICK_RETRY: Duration = Duration::from_secs(1);
/// Buttons must hold still this long, over at least two looks, before one is clicked: a
/// dialog that just appeared ignores taps until its opening animation ends (a Sell pressed
/// too soon did nothing, and the sale then waited [`OUTCOME_WAIT`] for a second press).
const UI_SETTLE: Duration = Duration::from_millis(80);
/// A customer's dialog takes taps only this long after it opened, however still it looks
/// (measured live: decided on 150 to 370 ms after, one Sell in twelve did nothing; pressed
/// some 450 ms after, none in 33 did). Its buttons changing once it is open (a price button
/// greying out) don't start this over.
const SALE_DIALOG_LOCK: Duration = Duration::from_millis(380);
/// Surcharge or Discount pressed on a customer's dialog that offered both: once both have greyed
/// out the new price is in, and Sell, which never moved, needn't wait [`UI_SETTLE`] for them
/// (measured live: that held back Sell some 90 ms after 400 of 401 such presses). One of them
/// gone alone is no sign of it: the one pressed drops out of a look and comes back before both
/// go. Once both had gone neither came back (740 presses).
#[derive(Default)]
pub struct Repriced {
    pressed: bool,
    /// Since when the rest of the dialog (all but those two) has held still.
    still_since: Option<Instant>,
}

impl Repriced {
    /// `intent` was pressed on the screen read as `r`.
    pub fn pressed(&mut self, intent: Intent, r: &Reading) {
        self.pressed = matches!(intent, Intent::Surcharge | Intent::Discount)
            && r.button(Button::Surcharge).is_some()
            && r.button(Button::Discount).is_some();
    }

    /// The screen, read as `before` on the look before, read as `r` at `now`.
    pub fn look(&mut self, before: Option<&Reading>, r: &Reading, now: Instant) {
        if self.still_since.is_none() || !before.is_some_and(|b| b.same_but_prices(r)) {
            self.still_since = Some(now);
        }
    }

    /// The new price is in, and Sell (on `r`, the last look) may be pressed.
    pub fn settled(&self, r: &Reading, now: Instant) -> bool {
        self.pressed
            && r.button(Button::Sell).is_some()
            && r.button(Button::Surcharge).is_none()
            && r.button(Button::Discount).is_none()
            && self
                .still_since
                .is_some_and(|t| now.duration_since(t) >= UI_SETTLE)
    }
}

/// A button on the shop's bottom bar, which slides back in when a dialog or menu closes, is
/// pressed once it has held still this long. (Measured live, 299 slides: Craft comes in first and
/// last moved 142 ms at most after it first read; City, Goals and Design come in some 210 ms later
/// and last moved up to 263 ms after that, once after looking still for 179 ms.)
const BAR_STILL: Duration = Duration::from_millis(200);

/// Where each button of the shop's bottom bar holds still, and since when. Each on its own:
/// waiting 400 ms from when any of them last began to move held Craft back until some 600 ms
/// after it showed, though it was at rest within 142.
#[derive(Default)]
pub struct BarSlide {
    spots: Vec<(vision::Button, (u32, u32), Instant)>,
}

impl BarSlide {
    /// The screen, seen at `now`, read as `r`. (The very same picture again isn't read again:
    /// nothing on it moved.)
    pub fn see(&mut self, r: &Reading, now: Instant) {
        let was = std::mem::take(&mut self.spots);
        let on_bar = r.buttons.iter().filter(|(b, _)| b.on_bar());
        self.spots = on_bar
            .map(|&(b, p)| {
                // (Held against where it came to rest, not the last look: a slow creep adds up.)
                let held = was
                    .iter()
                    .find(|(c, q, _)| *c == b && p.0.abs_diff(q.0) <= 2 && p.1.abs_diff(q.1) <= 2);
                held.copied().unwrap_or((b, p, now))
            })
            .collect();
    }

    /// Whether `button` had held still for [`BAR_STILL`] by the last look, at `seen`.
    pub fn at_rest(&self, button: vision::Button, seen: Instant) -> bool {
        self.spots
            .iter()
            .any(|&(b, _, since)| b == button && seen.duration_since(since) >= BAR_STILL)
    }
}

/// Since when the picture as a whole has held still, customers walking about aside (see
/// [`VIEW_STILL_FOR`]): it hasn't while the camera glides.
pub struct ViewStill {
    before: Option<Thumb>,
    since: Instant,
}

impl ViewStill {
    pub fn new(now: Instant) -> Self {
        Self {
            before: None,
            since: now,
        }
    }

    /// A look at `now`, which showed `thumb`.
    pub fn see(&mut self, thumb: &Thumb, now: Instant) {
        if self
            .before
            .as_ref()
            .is_none_or(|b| thumb.change(b, (0.5, 0.5)).0 > VIEW_MOVING)
        {
            self.since = now;
        }
        self.before = Some(thumb.clone());
    }

    /// How long it has held still by `now`.
    pub fn held(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.since)
    }
}

/// The pause before the next look at a screen that hasn't settled (see `UI_SETTLE`).
const UNSETTLED_LOOK: Duration = Duration::from_millis(3);
/// Act on a screen whose buttons keep moving after this long anyway.
const MAX_UNSTABLE: Duration = Duration::from_millis(600);
/// An energy reading stands in for a frame whose counter didn't read for this long.
pub const ENERGY_FRESH: Duration = Duration::from_secs(3);

/// The energy to act on: `read` (this frame's own reading, which also becomes `seen`, the last
/// real one), else the last real one while still [`ENERGY_FRESH`]. A stand-in is never taken
/// for a reading, so it runs out.
pub fn recent_energy(
    read: Option<u8>,
    seen: &mut Option<(u8, Instant)>,
    now: Instant,
) -> Option<u8> {
    match read {
        Some(e) => {
            *seen = Some((e, now));
            Some(e)
        }
        None => seen
            .filter(|&(_, t)| now.duration_since(t) < ENERGY_FRESH)
            .map(|(e, _)| e),
    }
}

/// A click sent, waiting for the game to show it noticed.
struct Pending {
    before: Thumb,
    /// (A price click:) the pixels around it before, see [`Patch`].
    patch: Option<Patch>,
    /// Where it was clicked, as a fraction of the window.
    at: (f32, f32),
    work_at: (u32, u32),
    why: String,
    intent: Intent,
    sent: Instant,
    /// A tap on the crafting menu's tabs or kinds: judged by its row of cards (see
    /// [`Thumb::cards_changed`]).
    cards: bool,
    /// ...a second tap on a kind that didn't react to the first: given all of
    /// [`REACT_TIMEOUT`], since no answer to it locks the kind.
    retry: bool,
    /// ...on a kind known to work (see [`KNOWN_REACT_MIN`]).
    known: bool,
    /// ...on a kind not selected yet (the size of the work space it was read in): also judged by
    /// the box that selects it (see [`kind_selected`]).
    kind: Option<(u32, u32)>,
    /// A tap on a dialog's "more" marker: judged by its text (see [`Thumb::line_changed`]).
    line: bool,
}

impl Pending {
    /// A tap the game answers quickly or not at all (see [`QUICK_REACT_MIN`]).
    fn quick(&self) -> bool {
        (self.cards && !self.retry) || self.intent == Intent::Customer
    }

    /// A click the game answers at once when it answers (no animation first, as a sale or a
    /// collect has): how long it took says how fast the game is going.
    fn prompt(&self) -> bool {
        self.cards || self.quick() || matches!(self.intent, Intent::Navigate | Intent::Close)
    }
}

/// The main loop. Returns `Err(status)` to end with that status.
fn play<G: Game>(game: &mut G, ctl: &Ctl) -> Result<(), BotStatus> {
    // Taken before connecting, so whatever changes meanwhile is applied on the first step.
    let (mut rev, mut settings) = ctl.settings();
    let mut screen = connect(game, ctl)?;
    ctl.log("Watching Shop Titans");
    let lib = vision::Library::get();
    let mut brain = Brain::new(settings.clone(), |b| lib.knows(b));
    // What trading saw and bought in earlier sessions.
    if let Some(dir) = &ctl.shared.record {
        brain.trader = trade::Trader::load(dir);
    }
    // The last look for furniture, in an earlier session: the next waits out its interval.
    if let Some(dir) = &ctl.shared.record
        && let Some(at) = Memory::load(dir).upgrade_look
    {
        let ago = Duration::from_secs(unix_secs().saturating_sub(at));
        brain.upgrade_looked_ago(ago, Instant::now());
    }
    let mut rng = Rng::new(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9e37_79b9, |d| d.as_nanos() as u64),
    );
    let mut stuck = Stuck::new(&settings);
    let mut idle = NoProgress::new(Instant::now());
    let mut capture_errors = 0;
    let mut last: Option<(Thumb, Reading)> = None;
    // When the buttons on screen last moved or changed, and since when they have kept doing so
    // (see `UI_SETTLE`).
    let mut ui_since = Instant::now();
    let mut still_looks = 0u32;
    // When a customer's dialog last opened (see `SALE_DIALOG_LOCK`).
    let mut dialog_opened = Instant::now();
    let mut repriced = Repriced::default();
    let mut bar = BarSlide::default();
    let mut view = ViewStill::new(Instant::now());
    let mut moving_since: Option<Instant> = None;
    let mut pending: Option<Pending> = None;
    // How long the last prompt clicks took to be answered (see `react_timeout`).
    let mut quick_answers = std::collections::VecDeque::with_capacity(QUICK_KEPT);
    let mut last_click: Option<Instant> = None;
    let mut rate = Rate::default();
    let mut live = Live::default();
    let mut retry: Option<SwitchRetry> = None;
    // How big the game draws its HUD (see `vision::HUD_SIZES`); found from what reads.
    let mut hud = 1.0;
    // Frames in a row that made sense only at another HUD size.
    let mut hud_votes = 0;
    // The shop has been seen at that size (only the shop at another size switches then).
    let mut hud_sure = false;
    let mut last_record: Option<Instant> = None;
    let mut trade_pictures = Throttle::new(TRADE_PICTURE_EVERY);
    let mut circles = Circles::new();
    let mut restarts = Restarts::default();
    let mut purchase_closes = PurchaseCloses::default();
    // The last energy read, and when (see `ENERGY_FRESH`).
    let mut energy_seen: Option<(u8, Instant)> = None;
    ctl.note_memory();
    let mut memory_noted = Instant::now();

    while !ctl.stopped() {
        // Settings changed in the GUI take effect now, mid-session.
        if ctl.settings_rev() != rev {
            (rev, settings) = ctl.settings();
            brain.set_settings(settings.clone());
            stuck.configure(&settings);
        }

        // The user picked another play mode: attach to the window for it. While the window
        // refuses, try again now and then, and click nothing in the old mode meanwhile.
        if screen.mode() == settings.mode {
            retry = None;
        } else {
            let now = Instant::now();
            let fresh = retry.as_ref().is_none_or(|r| r.mode != settings.mode);
            if fresh || retry.as_ref().is_some_and(|r| now >= r.next) {
                match switch_mode(game, ctl, screen, settings.mode)? {
                    Switch::Done(s) => {
                        screen = s;
                        capture_errors = 0;
                        if retry.take().is_some() {
                            // The picture went unwatched meanwhile: start the frozen-screen
                            // clock and the click tracking over.
                            stuck = Stuck::new(&settings);
                            idle.reset(Instant::now());
                            (pending, last) = (None, None);
                        }
                    }
                    Switch::Refused(s, e) => {
                        let old = s.mode();
                        screen = s;
                        let wait = match &retry {
                            Some(r) if !fresh => (r.wait * 2).min(SWITCH_RETRY_MAX),
                            _ => {
                                ctl.log(format!(
                                    "Couldn't switch to {} mode ({e}); trying again, and not \
                                     clicking in {} mode meanwhile",
                                    settings.mode.name(),
                                    old.name()
                                ));
                                SWITCH_RETRY_FIRST
                            }
                        };
                        retry = Some(SwitchRetry {
                            mode: settings.mode,
                            next: now + wait,
                            wait,
                        });
                    }
                }
            }
            if screen.mode() != settings.mode {
                ctl.set(BotStatus::Running(format!(
                    "Switching to {} mode",
                    settings.mode.name()
                )));
                // (Clicking waits for the window: no idle time.)
                idle.reset(Instant::now());
                ctl.sleep(poll_every(&settings));
                continue;
            }
        }

        if screen.mode() == PlayMode::Idle
            && screen.user_idle_for() < Duration::from_secs(settings.idle_after_secs)
        {
            ctl.set(BotStatus::PausedForUser);
            (pending, last) = (None, None);
            // Time spent paused isn't time the game was stuck or unrecognized: start those
            // clocks over, so resuming never restarts a healthy game.
            stuck = Stuck::new(&settings);
            idle.reset(Instant::now());
            brain.paused();
            circles = Circles::new();
            ctl.sleep(Duration::from_millis(250));
            continue;
        }

        // see
        let frame = match screen.capture() {
            Ok(f) => {
                capture_errors = 0;
                live.capture_failed = false;
                f
            }
            Err(e) => {
                capture_errors += 1;
                if !screen.is_open() || capture_errors >= 5 {
                    // The game closed or the window went away: find it again (or relaunch).
                    ctl.set(BotStatus::Running(format!(
                        "Reconnecting to the game ({e})"
                    )));
                    ctl.log(format!("Lost the game window ({e}); reconnecting"));
                    if !ctl.sleep(Duration::from_secs(2)) {
                        break;
                    }
                    screen = connect(game, ctl)?;
                    (capture_errors, pending, last) = (0, None, None);
                    idle.reset(Instant::now());
                } else {
                    ctl.sleep(poll_every(&settings));
                }
                continue;
            }
        };
        let seen_at = Instant::now();
        if seen_at.duration_since(memory_noted) >= MEMORY_NOTE_EVERY {
            memory_noted = seen_at;
            ctl.note_memory();
        }
        // (Straight to the live view, if a picture is due.)
        live.offer(ctl, &frame);
        let thumb = Thumb::new(&frame);
        view.see(&thumb, seen_at);
        // A Steam purchase window (real money) over the game: never tap anything on it. Close
        // the game at once, whatever the restart limits (Steam's window goes with it). If it
        // keeps coming back, stop closing the game and wait for the player, still touching
        // nothing.
        if vision::steam_window(&frame) {
            if !purchase_closes.allow(seen_at) {
                if !purchase_closes.waiting {
                    purchase_closes.waiting = true;
                    ctl.log(
                        "A Steam window is still over the game after closing it twice; touching \
                         nothing until the player closes it",
                    );
                    ctl.record_screen(&frame, "purchase-again");
                }
                ctl.set(BotStatus::Running(
                    "A Steam window is over the game: please close it (the bot touches nothing)"
                        .into(),
                ));
                if ctl.stopped() {
                    break;
                }
                // (Waiting on the player is no frozen game to restart once the window goes.)
                stuck = Stuck::new(&settings);
                idle.reset(Instant::now());
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            ctl.log(
                "A Steam purchase window opened over the game; closing the game without \
                 touching it (nothing is bought)",
            );
            ctl.record_screen(&frame, "purchase");
            ctl.set(BotStatus::Running(
                "Closing a Steam purchase window (restarting the game)".into(),
            ));
            game.close().map_err(BotStatus::Error)?;
            screen = connect(game, ctl)?;
            stuck = Stuck::new(&settings);
            idle.reset(Instant::now());
            circles = Circles::new();
            brain.restarted(Instant::now());
            (pending, last) = (None, None);
            continue;
        }
        purchase_closes.waiting = false;
        let circling = circles.going(seen_at, &settings, brain.routine_clicks());
        let stuck_now = stuck.frozen(&thumb, seen_at) || brain.wants_restart(seen_at);
        let idling = idle.due(seen_at, &settings, last.as_ref().map(|(_, r)| r));
        // Nothing done for that long: restart whatever the hold after fruitless restarts says
        // (so at least every `IDLE_RESTART_AFTER` while nothing gets done). It still counts as
        // a fruitless restart for the other reasons to restart.
        let restart = if idling {
            restarts.note(&thumb);
            true
        } else {
            (circling || stuck_now)
                && match restarts.allow(&thumb, seen_at) {
                    Ok(()) => true,
                    Err(Some(hold)) => {
                        ctl.log(format!(
                            "Restarting the game got nothing done; restarting again in {} min \
                             (meanwhile looking for a way out)",
                            hold.min(idle.left(seen_at)).as_secs().div_ceil(60)
                        ));
                        ctl.record_screen(&frame, "stuck-again");
                        false
                    }
                    Err(None) => false,
                }
        };
        if restart {
            // Nothing on screen has moved (or made sense) for a long time, or the bot keeps
            // clicking without getting anywhere, or nothing has got done for a long time:
            // close the game and start it again (connect() relaunches it once it's gone).
            ctl.set(BotStatus::Running("Restarting the game".into()));
            if idling {
                ctl.log(format!(
                    "Nothing got done in {} min; restarting the game",
                    IDLE_RESTART_AFTER.as_secs() / 60
                ));
                ctl.record_screen(&frame, "idle");
            } else if circling {
                ctl.log(format!(
                    "{} clicks in {} min without getting anything done; restarting the game",
                    circles.clicks,
                    seen_at.duration_since(circles.since).as_secs() / 60
                ));
                ctl.record_screen(&frame, "circles");
            } else {
                ctl.log("The game looks stuck; restarting it");
                ctl.record_screen(&frame, "stuck");
            }
            game.close().map_err(BotStatus::Error)?;
            screen = connect(game, ctl)?;
            stuck = Stuck::new(&settings);
            idle.reset(Instant::now());
            circles = Circles::new();
            brain.restarted(Instant::now());
            (pending, last) = (None, None);
            continue;
        }
        if ctl.stopped() {
            break;
        }

        // A click is in flight: look again (capture waits for the next frame) until the game
        // reacts to it, then read the new screen straight away.
        if let Some(p) = &pending {
            let greyed = p
                .patch
                .as_ref()
                .is_some_and(|b| Patch::new(&frame, p.at).change(b) >= Patch::REACTED);
            let reacted = if p.cards {
                thumb.cards_changed(&p.before, p.at)
            } else if p.line {
                thumb.line_changed(&p.before, p.at)
            } else {
                thumb.reacted(&p.before, p.at)
                    || (p.intent == Intent::StartCraft && thumb.message_shown(&p.before))
            };
            let selected = !reacted
                && p.kind
                    .is_some_and(|size| kind_selected(&frame, size, p.work_at));
            if selected {
                // (Its cards may come in after the box: the menu settles afresh first.)
                last = None;
            }
            if greyed || reacted || selected {
                if p.prompt() {
                    if quick_answers.len() == QUICK_KEPT {
                        quick_answers.pop_front();
                    }
                    quick_answers.push_back(seen_at.saturating_duration_since(p.sent));
                }
                // (The next customer's dialog can take this one's place without a frame in
                // between: its lock starts now.)
                if matches!(
                    p.intent,
                    Intent::Sell | Intent::Refuse | Intent::ConfirmRefuse | Intent::Gift
                ) {
                    dialog_opened = seen_at;
                }
                brain.reacted(p.work_at);
                // A sale or collect counts only once the brain saw it go through (a popup
                // saying no is a reaction too); see `Brain::take_done`.
                if !p.intent.finishes() {
                    report(ctl, p.intent, &p.why);
                    if counts(p.intent) {
                        circles.progress();
                        restarts = Restarts::default();
                        idle.reset(seen_at);
                    }
                }
                pending = None;
            } else if brain.judges_by_number(p.work_at)
                || seen_at.duration_since(p.sent) >= react_timeout(p, &quick_answers)
            {
                // (An arrow on the offer dialog is judged by its number instead, by the brain
                // reading it every look: not waited on here, which took 700 ms a press, live.)
                if !brain.judges_by_number(p.work_at) {
                    ctl.log(format!("No reaction to: {}", p.why));
                }
                brain.no_reaction(p.work_at, seen_at);
                pending = None;
            } else {
                live.offer(ctl, &frame);
                // (A short breather in case capture hands back the same frame at once.)
                ctl.sleep(Duration::from_millis(5));
                continue;
            }
        }

        // read (only when the picture changed)
        // (Also again when a frame made sense only at another HUD size: a still screen gets its
        // second look.)
        let changed = last.as_ref().is_none_or(|(t, _)| *t != thumb) || hud_votes == 1;
        let mut reading = if changed {
            let (mut reading, other) = live.while_busy(ctl, &mut screen, || {
                let reading = lib.read(&Canvas::from_frame_hud(&frame, hud));
                let other = if reading.shop {
                    None
                } else {
                    other_hud(lib, &frame, hud, &reading, hud_sure)
                };
                (reading, other)
            });
            // The shop at another size settles it at once. Anything else (a dialog) counts only
            // until the shop has been seen at this size (e.g. starting on a dialog), and only on
            // a second frame in a row, so a stray match while the screen animates never does.
            hud_sure |= reading.shop;
            hud_votes = match &other {
                Some((_, r, _)) if !r.shop && !hud_sure => hud_votes + 1,
                _ => 0,
            };
            if let Some((_, r, size)) = other
                && (r.shop || hud_votes >= 2)
            {
                hud_votes = 0;
                hud_sure = r.shop;
                // The game's HUD Size setting changed (or isn't the one assumed): read it at
                // that size from now on.
                ctl.log(format!(
                    "The game's HUD is {}; reading it at that size",
                    if size > 1.0 {
                        "set bigger than usual"
                    } else {
                        "back to the usual size"
                    }
                ));
                (hud, reading) = (size, r);
            }
            live.read(&reading);
            let stable = last.as_ref().is_some_and(|(_, r)| r.same_ui(&reading));
            if reading.selling() && last.as_ref().is_none_or(|(_, r)| !r.selling()) {
                dialog_opened = seen_at;
            }
            bar.see(&reading, seen_at);
            repriced.look(last.as_ref().map(|(_, r)| r), &reading, seen_at);
            if stable {
                still_looks += 1;
            } else {
                ui_since = seen_at;
                still_looks = 0;
                moving_since.get_or_insert(seen_at);
            }
            reading
        } else {
            // Nothing moved at all: the UI is as still as it gets.
            still_looks += 1;
            last.take().map(|(_, r)| r).unwrap_or_default()
        };
        // Kept as read: a still frame reuses it, and only a real reading of the energy counter
        // may count as a fresh one below.
        last = Some((thumb.clone(), reading.clone()));
        // A counter that didn't read on this frame (mid-animation, a misread): the one read a
        // moment ago, so a sale isn't priced as if energy were unknown.
        reading.energy_pct = recent_energy(reading.energy_pct, &mut energy_seen, seen_at);
        brain.observe(&reading);
        brain.watch_unsold(&reading, seen_at);
        brain.offer_shows(&reading, seen_at);
        live.offer(ctl, &frame);
        // (A dialog's lock holds however restless the screen.)
        let locked = reading.selling() && seen_at.duration_since(dialog_opened) < SALE_DIALOG_LOCK;
        let settled = (still_looks >= 1 && seen_at.duration_since(ui_since) >= UI_SETTLE)
            || repriced.settled(&reading, seen_at);
        let restless = moving_since.is_some_and(|t| seen_at.duration_since(t) >= MAX_UNSTABLE);
        if (!settled && !restless) || locked {
            // Buttons just appeared or still moving (a dialog sliding in): look again before
            // acting (the live view moving meanwhile). The read took longer than a game frame,
            // so the next picture is already there: a moment only, not to spin.
            let until = Instant::now() + UNSETTLED_LOOK;
            while Instant::now() < until && !ctl.stopped() {
                live.refresh(ctl, &mut screen);
                std::thread::sleep(Duration::from_millis(2));
            }
            continue;
        }
        moving_since = None;

        // decide
        brain.view_still(view.held(seen_at));
        let action = brain.decide(&reading, seen_at);
        let notes = brain.take_notes();
        if brain.take_picture() && last_record.is_none_or(|t| t.elapsed() >= RECORD_SCREEN_EVERY) {
            // The bot gave up on something (a sale, a button): keep a picture of why. (Not for
            // a routine "nothing to do", such as nothing spare to put up for sale.)
            last_record = Some(Instant::now());
            ctl.record_screen(&frame, "gave-up");
        }
        for note in notes {
            ctl.log(note);
        }
        // Paced rounds of checks that found nothing to do aren't clicks going round in circles.
        circles.clicks = circles.clicks.saturating_sub(brain.take_excused());
        if brain.take_upgrade_look()
            && let Some(dir) = &ctl.shared.record
        {
            Memory {
                upgrade_look: Some(unix_secs()),
            }
            .save(dir);
        }
        for b in brain.take_bought() {
            let unit = if b.gems { "gems" } else { "gold" };
            ctl.log(format!(
                "Bought {} on the market for {} {unit}",
                b.key, b.price
            ));
            ctl.stats(|s| {
                s.trades_bought += 1;
                if b.gems {
                    s.trade_gems_spent += b.price;
                } else {
                    s.trade_gold_spent += b.price;
                }
                s.trade_value_bought += b.key.value;
            });
            circles.progress();
            restarts = Restarts::default();
            idle.reset(seen_at);
        }
        if brain.take_trades_changed()
            && let Some(dir) = &ctl.shared.record
        {
            brain.trader.save(dir);
        }
        while let Some(intent) = brain.take_done() {
            report(ctl, intent, "");
            if let Some(gold) = brain.take_spent() {
                ctl.stats(|s| s.build_gold_spent += gold);
                ctl.log(format!("Spent {gold} gold on it"));
            }
            if let Some(gold) = brain.take_market_gold() {
                ctl.stats(|s| s.market_gold += gold);
                ctl.log(format!("The market paid {gold} gold for it"));
            }
            if counts(intent) {
                circles.progress();
                restarts = Restarts::default();
                idle.reset(seen_at);
            }
        }
        let took = seen_at.elapsed();
        rate.tick(seen_at);
        ctl.stats(|s| {
            s.frame_ms = took.as_secs_f32() * 1000.0;
            s.fps = rate.per_sec();
            s.energy_pct = reading.energy_pct.or(s.energy_pct);
            s.shop_level = reading.shop_level.or(s.shop_level);
            s.see_gold(reading.gold);
            s.gems = reading.gems.or(s.gems);
            s.needs_player = brain.needs_player(seen_at);
        });

        // act
        match action {
            Action::Click { at, why, intent } => {
                if intent == Intent::Recover
                    && last_record.is_none_or(|t| t.elapsed() >= RECORD_SCREEN_EVERY)
                {
                    // A screen nothing is known on: keep a picture, to teach the bot it later.
                    last_record = Some(Instant::now());
                    ctl.record_screen(&frame, "unknown");
                }
                if intent == Intent::Collect
                    && reading.trade_unread
                    && trade_pictures.ready(Instant::now())
                {
                    // A finished offer whose gold didn't read (so "Gold from market" misses
                    // it): keep a picture of its card, to teach the bot to read it (now and
                    // then: one card that never reads would otherwise fill `screens/`).
                    ctl.log("Couldn't read the gold on this finished trade; saving a picture");
                    ctl.record_screen(&frame, "trade-gold");
                }
                ctl.set(BotStatus::Running(why.clone()));
                // A button on the bottom bar still sliding in waits until it is at rest: only then
                // is it where it will be pressed. Looking again meanwhile tells when it is, and
                // serves whoever shows up. (Nothing was pressed: the step decided on is undone.)
                let on_bar = reading.buttons.iter().find(|(b, p)| b.on_bar() && *p == at);
                if on_bar.is_some_and(|&(b, _)| !bar.at_rest(b, seen_at)) {
                    brain.click_failed();
                    let until = Instant::now() + WAIT_LOOK;
                    while Instant::now() < until && !ctl.stopped() {
                        live.refresh(ctl, &mut screen);
                        std::thread::sleep(Duration::from_millis(4));
                    }
                    continue;
                }
                // Click no faster than a person would, with a little randomness.
                let mode = screen.mode();
                let mut meanwhile = || live.refresh(ctl, &mut screen);
                let due = match ctl.click_gap(last_click, rng.below(1001), mode, &mut meanwhile) {
                    Ok(due) => due,
                    Err(Press::Stopped) => break,
                    Err(_) => {
                        // The user picked another play mode while the click waited: drop it;
                        // the next step re-attaches and looks again.
                        brain.click_failed();
                        last = None;
                        continue;
                    }
                };
                let (x, y) = to_window(at, reading.size, &frame, &mut rng);
                // A build is paid for only if the settings, as they are at the press (they may
                // have changed during the wait), still want it, and a fresh frame reads the same.
                let spend = brain.spending();
                let pay = brain.buying();
                let recheck = Recheck::new(&frame, &reading, hud, at)
                    .out_of_stock(intent == Intent::Refuse && !reading.sellable())
                    .spending(spend)
                    .buying(pay);
                let still_wanted = || {
                    let now = ctl.settings().1;
                    match (spend, pay) {
                        (Some(sp), _) if !now.build_wants(sp.task, sp.price, sp.gold) => {
                            Err("the building settings changed".to_string())
                        }
                        (_, Some(_)) => brain.still_buys(&now),
                        // (How many to keep, what to sell for: decided on by the old ones.)
                        _ if recheck.gives_away() && ctl.settings_rev() != rev => {
                            Err("the settings changed".to_string())
                        }
                        _ => Ok(()),
                    }
                };
                match press(
                    &mut screen,
                    ctl,
                    ((x, y), due),
                    &recheck,
                    &still_wanted,
                    &mut live,
                ) {
                    Err(Press::Stopped) => break,
                    Err(Press::ModeChanged) => {
                        // Nothing was pressed; the next step re-attaches in the new mode and
                        // looks again.
                        brain.click_failed();
                        last = None;
                    }
                    // The settings changed meanwhile: decided on afresh, by the new ones.
                    Err(Press::Held(_)) if ctl.settings_rev() != rev => {
                        brain.click_failed();
                        last = None;
                    }
                    Err(Press::Held(e)) => {
                        // Something else is at the spot now: read the screen again, leave the
                        // spot alone for a moment and drop any errand that led here. (Routine
                        // while the screen animates; only gems there are worth a log line.)
                        if e == COSTLY_HELD || spend.is_some() || pay.is_some() {
                            brain.held(at, Instant::now());
                            ctl.log(format!("Held back a click ({why}): {e}"));
                        } else {
                            brain.held_briefly(at, Instant::now());
                        }
                        last = None;
                    }
                    Ok(()) => {
                        let now = Instant::now();
                        brain.clicked(at, now);
                        repriced.pressed(intent, &reading);
                        // (A buy's charge is saved at once: a stop right after keeps it.)
                        if brain.take_trades_changed()
                            && let Some(dir) = &ctl.shared.record
                        {
                            brain.trader.save(dir);
                        }
                        ctl.stats(|s| s.clicks += 1);
                        circles.clicks += 1;
                        last_click = Some(now);
                        let at_frac = (
                            x as f32 / frame.width.max(1) as f32,
                            y as f32 / frame.height.max(1) as f32,
                        );
                        pending = Some(Pending {
                            before: thumb,
                            patch: matches!(intent, Intent::Surcharge | Intent::Discount)
                                .then(|| Patch::new(&frame, at_frac)),
                            at: at_frac,
                            work_at: at,
                            why,
                            cards: brain.judges_by_cards(at),
                            retry: brain.retries_kind(at),
                            known: brain.knows_kind(at),
                            kind: (reading.craft_kinds.contains(&at)
                                && !kind_selected(&frame, reading.size, at))
                            .then_some(reading.size),
                            line: intent == Intent::Read && reading.more == Some(at),
                            intent,
                            sent: now,
                        });
                    }
                    Err(Press::Failed(e)) if e == screen::USER_ACTIVE_ERR => {
                        idle.reset(Instant::now());
                        brain.click_failed();
                        ctl.set(BotStatus::PausedForUser);
                    }
                    // Background mode: the user is moving the mouse; the next frame tries again.
                    Err(Press::Failed(e)) if e == screen::USER_BUSY_ERR => {
                        idle.reset(Instant::now());
                        brain.click_failed();
                        ctl.set(BotStatus::Running(e));
                    }
                    Err(Press::Failed(e)) => {
                        // (A paying click may have gone through before it failed.)
                        brain.pay_maybe_sent(Instant::now());
                        if brain.take_trades_changed()
                            && let Some(dir) = &ctl.shared.record
                        {
                            brain.trader.save(dir);
                        }
                        brain.click_failed();
                        // E.g. Windows is locked or showing a secure prompt (moving the cursor
                        // is then refused): keep watching, try again a little later.
                        ctl.set(BotStatus::Running(format!("Click failed: {e}; retrying")));
                        ctl.sleep(CLICK_RETRY);
                        idle.reset(Instant::now());
                    }
                }
            }
            Action::Wait(why) => {
                let pause = if why == WAITING_FOR_CUSTOMERS {
                    poll_every(&settings)
                } else {
                    WAIT_LOOK.min(poll_every(&settings))
                };
                ctl.set(BotStatus::Running(why));
                // (The live view keeps moving meanwhile.)
                let until = Instant::now() + pause;
                while !ctl.stopped() {
                    live.refresh(ctl, &mut screen);
                    let now = Instant::now();
                    if now >= until {
                        break;
                    }
                    std::thread::sleep((until - now).min(Duration::from_millis(5)));
                }
            }
        }
    }
    Ok(())
}

/// Nothing on the frame makes sense when read with the HUD at size `hud` (`reading`): if
/// something does at another of the game's HUD sizes, that canvas, its reading and the size.
/// (The caller switches at once for the shop, else only when it happens twice in a row.)
/// `sure`: the shop has been seen at `hud`, so only the shop counts at another size; a quick
/// look for its bottom bar then saves reading the whole frame again (every unknown frame, and
/// every frame of a dialog sliding in, comes here).
fn other_hud(
    lib: &vision::Library,
    frame: &Frame,
    hud: f32,
    reading: &Reading,
    sure: bool,
) -> Option<(Canvas, Reading, f32)> {
    // Something else that makes sense at this size (a dialog, the city): keep it.
    if reading.recognized() && !reading.hud_too_big {
        return None;
    }
    vision::HUD_SIZES
        .into_iter()
        .filter(|&s| s != hud)
        .filter_map(|s| {
            let c = Canvas::from_frame_hud(frame, s);
            if sure && !lib.shop_bar(&c) {
                return None;
            }
            let r = lib.read(&c);
            (if sure { r.shop } else { r.recognized() }).then_some((c, r, s))
        })
        .next()
}

/// Why [`press`] didn't click.
enum Press {
    /// Asked to stop: nothing was clicked.
    Stopped,
    /// The user switched play mode: nothing was clicked (the window is re-attached first).
    ModeChanged,
    /// The fresh frame failed the [`Recheck`]: nothing was clicked.
    Held(String),
    /// The click couldn't be sent (see [`Screen::click_checked`]).
    Failed(String),
}

/// Send the click at window pixel `xy`, unless the bot is stopping, the user wants a play
/// mode other than the window's, or a fresh frame shows the target changed or something
/// costly there. Every click goes through here.
///
/// [`Screen::click_checked`] asks whether to call the click off until the press (also while it
/// waits for the user's mouse to be still) and runs `still_wanted`, then `recheck` on a frame
/// captured, right before pressing (that frame also goes to the `live` view). Then it waits until
/// `due`, at most [`PRESS_LOOK`] after it's called (see [`Ctl::click_gap`]).
fn press<W: GameWindow>(
    screen: &mut W,
    ctl: &Ctl,
    (xy, due): ((u32, u32), Instant),
    recheck: &Recheck,
    still_wanted: &dyn Fn() -> Result<(), String>,
    live: &mut Live,
) -> Result<(), Press> {
    let mode = screen.mode();
    // (The settings too: the game can take a while to answer between the last look and the press.)
    let cancel = || ctl.stopped() || ctl.mode_changed(mode) || still_wanted().is_err();
    let mut held = None;
    // (The live view is shown the frame checked, and pictures while the click runs.)
    let mut check = |fresh: &Frame, meanwhile: &mut dyn FnMut()| match still_wanted()
        .and_then(|()| recheck.check_while(fresh, meanwhile))
    {
        Ok(()) => {
            while Instant::now() < due {
                meanwhile();
                let left = due.saturating_duration_since(Instant::now());
                std::thread::sleep(left.min(Duration::from_millis(4)));
            }
            // (Asked again: the settings may have changed meanwhile.)
            held = still_wanted().err();
            held.is_none()
        }
        Err(why) => {
            held = Some(why);
            false
        }
    };
    let mut view = LiveView { live, ctl };
    let res = screen.click_checked(xy.0, xy.1, &cancel, &mut check, &mut view);
    match res {
        Ok(()) => Ok(()),
        // (Stopped with the press perhaps sent, e.g. as the game stalled: failed, so that what it
        // may have paid is still charged.)
        Err(e) if ctl.stopped() && screen::never_sent(&e) => Err(Press::Stopped),
        Err(e) if e == screen::CLICK_CANCELLED_ERR => Err(match still_wanted() {
            Err(why) if !ctl.mode_changed(mode) => Press::Held(why),
            _ => Press::ModeChanged,
        }),
        Err(e) if e == screen::CLICK_STALE_ERR => Err(Press::Held(held.unwrap_or(e))),
        Err(e) => Err(Press::Failed(e)),
    }
}

/// Clicks the bot keeps sending without getting anything done: a popup it closes and that
/// comes straight back, a customer it can neither serve nor turn away. Past
/// [`CIRCLE_CLICKS`] such clicks over [`CIRCLE_TIME`], the game is restarted (like a frozen
/// game, and only when the "restart the game" setting is on).
struct Circles {
    since: Instant,
    clicks: u32,
}

const CIRCLE_CLICKS: u32 = 30;
const CIRCLE_TIME: Duration = Duration::from_secs(5 * 60);

impl Circles {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            clicks: 0,
        }
    }

    /// Something got done (see [`counts`]): start over.
    fn progress(&mut self) {
        *self = Self::new();
    }

    /// Going round in circles, the `routine` clicks of a round of checks still under way (see
    /// [`Brain::routine_clicks`]) aside?
    fn going(&self, now: Instant, settings: &Settings, routine: u32) -> bool {
        settings.stuck_restart_secs > 0
            && self.clicks.saturating_sub(routine) >= CIRCLE_CLICKS
            && now.duration_since(self.since) >= CIRCLE_TIME
    }
}

/// How long since the bot last got anything done (see [`counts`]: a sale, a craft, a
/// collect...). Past [`IDLE_RESTART_AFTER`] without, the game is restarted (only when the
/// "restart the game" setting is on), whatever the bot did meanwhile: waited on a game that
/// animates (so isn't frozen), or kept tapping at a screen it can't get past. It is restarted
/// again each time that long goes by with nothing done, past the hold after fruitless restarts
/// ([`Restarts`]). Time the bot can't play doesn't count: paused while the user has the PC, a
/// click waiting on the user's mouse or refused (Windows locked), a Steam window up (the
/// caller starts over then), a game setting only the player can change, or the bot not
/// looking at all for [`IDLE_LOOK_GAP`] (the PC asleep).
pub struct NoProgress {
    since: Instant,
    /// The last look at the game (see [`NoProgress::due`]).
    looked: Option<Instant>,
}

pub const IDLE_RESTART_AFTER: Duration = Duration::from_secs(10 * 60);
/// Looks at the game this far apart mean the bot wasn't running in between.
pub const IDLE_LOOK_GAP: Duration = Duration::from_secs(60);

impl NoProgress {
    pub fn new(now: Instant) -> Self {
        Self {
            since: now,
            looked: None,
        }
    }

    /// Something got done, or the bot couldn't play: count from `now`.
    pub fn reset(&mut self, now: Instant) {
        self.since = now;
    }

    /// How long until a restart is due, if nothing gets done meanwhile.
    pub fn left(&self, now: Instant) -> Duration {
        IDLE_RESTART_AFTER.saturating_sub(now.saturating_duration_since(self.since))
    }

    /// The bot looks at the game at `now`, last having read `last` (if anything): nothing done
    /// for long enough to restart?
    pub fn due(&mut self, now: Instant, settings: &Settings, last: Option<&Reading>) -> bool {
        let away = self
            .looked
            .is_some_and(|t| now.saturating_duration_since(t) >= IDLE_LOOK_GAP);
        self.looked = Some(now);
        if away || last.is_some_and(Reading::needs_setting) {
            self.since = now;
        }
        settings.stuck_restart_secs > 0
            && now.saturating_duration_since(self.since) >= IDLE_RESTART_AFTER
    }
}

/// Game restarts that got nothing done (the restarted game came back to the same screen, or
/// to another one the bot can't get past either). Restarting again straight away would loop:
/// one night it restarted every two minutes for hours on one screen. After a restart that
/// achieved nothing, the same screen, or a second fruitless restart in a row whatever the
/// screen, waits before the next one: from [`RESTART_HOLD_FIRST`], twice as long each time, up
/// to [`RESTART_HOLD_MAX`]. Meanwhile the bot keeps looking for a way out. A new screen gets
/// one restart of its own even during a hold. Getting something done starts over (the caller
/// replaces it with a fresh one).
#[derive(Default)]
pub struct Restarts {
    /// The screen the last restart was meant to get past.
    last: Option<Thumb>,
    /// Restarts since anything got done.
    fruitless: u32,
    hold: Duration,
    until: Option<Instant>,
}

pub const RESTART_HOLD_FIRST: Duration = Duration::from_secs(10 * 60);
pub const RESTART_HOLD_MAX: Duration = Duration::from_secs(60 * 60);

impl Restarts {
    /// A restart is due on `screen`: `Ok` to restart now. Else not yet: `Err(Some(wait))` as
    /// a hold of `wait` begins, `Err(None)` while it lasts.
    pub fn allow(&mut self, screen: &Thumb, now: Instant) -> Result<(), Option<Duration>> {
        let same = self
            .last
            .as_ref()
            .is_some_and(|last| !screen.reacted(last, (0.5, 0.5)));
        let held_out = match self.until.take() {
            Some(until) if now < until => {
                if same || self.fruitless >= 2 {
                    self.until = Some(until);
                    return Err(None);
                }
                false
            }
            Some(_) => true,
            None => false,
        };
        if !held_out && self.fruitless >= 1 && (same || self.fruitless >= 2) {
            self.hold = if self.hold.is_zero() {
                RESTART_HOLD_FIRST
            } else {
                (self.hold * 2).min(RESTART_HOLD_MAX)
            };
            self.until = Some(now + self.hold);
            return Err(Some(self.hold));
        }
        self.fruitless += 1;
        self.last = Some(screen.clone());
        Ok(())
    }

    /// The game was restarted without asking [`Restarts::allow`] (nothing done for
    /// [`IDLE_RESTART_AFTER`]): counted like a restart it allowed, so a screen the restart
    /// doesn't get past still holds off the other reasons to restart.
    pub fn note(&mut self, screen: &Thumb) {
        self.fruitless += 1;
        self.last = Some(screen.clone());
        // A hold under way was meant to space restarts from the last one: the next reason to
        // restart starts one afresh, from this restart.
        self.until = None;
    }
}

/// Closing the game for a Steam purchase window over it: at most [`PURCHASE_CLOSES`] times in
/// [`PURCHASE_CLOSES_WITHIN`]. Past that (a window that stays, or a screen taken for one) the
/// bot waits for the player rather than restarting the game over and over.
#[derive(Default)]
pub struct PurchaseCloses {
    closed: Vec<Instant>,
    /// Waiting for the player (told once).
    pub waiting: bool,
}

pub const PURCHASE_CLOSES: usize = 2;
pub const PURCHASE_CLOSES_WITHIN: Duration = Duration::from_secs(10 * 60);

impl PurchaseCloses {
    /// A Steam window is over the game: `true` to close the game now (counted).
    pub fn allow(&mut self, now: Instant) -> bool {
        self.closed
            .retain(|&t| now.duration_since(t) < PURCHASE_CLOSES_WITHIN);
        if self.closed.len() >= PURCHASE_CLOSES {
            return false;
        }
        self.closed.push(now);
        true
    }
}

/// A click the game reacted to that got something done (counted on the dashboard).
fn counts(intent: Intent) -> bool {
    matches!(
        intent,
        Intent::Sell
            | Intent::Surcharge
            | Intent::Discount
            | Intent::Refuse
            | Intent::Gift
            | Intent::CollectCraft
            | Intent::StartCraft
            | Intent::Market
            | Intent::Collect
            | Intent::ListOffer
            | Intent::Claim
            | Intent::Building
            | Intent::QuestStart
            | Intent::QuestCollect
            | Intent::Upgrade
            | Intent::Expand
            | Intent::BuySlot
            | Intent::FillRequest
            | Intent::MarketBuy
            | Intent::Relist
    )
}

/// Count and log a click the game reacted to.
fn report(ctl: &Ctl, intent: Intent, why: &str) {
    ctl.stats(|s| match intent {
        Intent::Sell => s.customers_served += 1,
        Intent::Surcharge => s.surcharged += 1,
        Intent::Discount => s.discounted += 1,
        Intent::Refuse => s.refused += 1,
        Intent::CollectCraft => s.crafts_collected += 1,
        Intent::StartCraft => s.crafts_started += 1,
        Intent::Market => s.market_trips += 1,
        Intent::Collect => s.trades_collected += 1,
        Intent::ListOffer => s.offers_listed += 1,
        Intent::Claim => s.rewards_claimed += 1,
        Intent::Building => s.buildings_completed += 1,
        Intent::QuestStart => s.quests_started += 1,
        Intent::QuestCollect => s.quests_collected += 1,
        Intent::Upgrade => s.furniture_upgrades += 1,
        Intent::Expand => s.shop_expansions += 1,
        Intent::BuySlot => s.slots_bought += 1,
        Intent::FillRequest => s.requests_filled += 1,
        Intent::Relist => s.offers_relisted += 1,
        _ => {}
    });
    let line = match intent {
        Intent::Sell => "Sold to a customer".to_string(),
        Intent::Surcharge => "Surcharged a customer".to_string(),
        Intent::Discount => "Gave a customer a discount".to_string(),
        Intent::Refuse => "Turned a customer away".to_string(),
        Intent::Gift => "Accepted a customer's gift".to_string(),
        Intent::CollectCraft => "Collected a finished craft".to_string(),
        Intent::StartCraft => "Started a craft".to_string(),
        Intent::Market => "Opened the market".to_string(),
        Intent::Collect => "Collected a finished market trade".to_string(),
        Intent::ListOffer => format!("Put an item up for sale on the market: {why}"),
        Intent::Claim => "Claimed a free reward".to_string(),
        Intent::Building => "Collected a finished building upgrade".to_string(),
        Intent::QuestStart => "Sent heroes on a quest".to_string(),
        Intent::QuestCollect => "Collected a quest's loot".to_string(),
        Intent::Upgrade => "Started a furniture upgrade".to_string(),
        Intent::Expand => "Started expanding the shop".to_string(),
        Intent::BuySlot => "Bought a market trade slot".to_string(),
        Intent::FillRequest => "Filled a buyer's request on the market".to_string(),
        Intent::Relist => "Put an expired offer up again".to_string(),
        Intent::Customer | Intent::Navigate | Intent::Read | Intent::ConfirmRefuse => return,
        _ => why.to_string(),
    };
    ctl.log(line);
}

/// The live-view picture of a frame the bot read: the work-space image at [`PREVIEW_W`] wide,
/// and what it recognized in that same frame, boxed in the picture's pixels (edges scaled, then
/// kept inside the picture).
pub fn preview_of(frame_id: u64, canvas: &Canvas, r: &Reading) -> Preview {
    let work = canvas.image();
    let k = work.w.max(1) as f32 / PREVIEW_W as f32;
    let (w, h) = (PREVIEW_W, ((work.h as f32 / k).round() as u32).max(1));
    let small = work.resize(w, h);
    let rgba = small
        .px
        .iter()
        .flat_map(|p| [p[0], p[1], p[2], 255])
        .collect();
    Preview {
        frame_id,
        width: w,
        height: h,
        rgba,
        boxes: preview_boxes(&r.seen, (work.w, work.h), (w, h)),
    }
}

/// `seen` (rectangles in a `from`-sized picture) as boxes in a `to`-sized one: edges scaled,
/// then kept inside it.
fn preview_boxes(
    seen: &[(String, vision::Rect)],
    from: (u32, u32),
    (w, h): (u32, u32),
) -> Vec<(String, [u32; 4])> {
    let (kx, ky) = (
        from.0.max(1) as f32 / w as f32,
        from.1.max(1) as f32 / h as f32,
    );
    let s = |v: u32, k: f32, max: u32| ((v as f32 / k).round() as u32).min(max);
    seen.iter()
        .map(|(label, b)| {
            let (x, y) = (s(b.x, kx, w - 1), s(b.y, ky, h - 1));
            let (x1, y1) = (s(b.x + b.w, kx, w), s(b.y + b.h, ky, h));
            (
                label.clone(),
                [
                    x,
                    y,
                    x1.saturating_sub(x).max(1),
                    y1.saturating_sub(y).max(1),
                ],
            )
        })
        .collect()
}

/// A new live-view picture this often (30 a second).
pub const PREVIEW_EVERY: Duration = Duration::from_nanos(1_000_000_000 / 30);

/// The live view, on the bot thread. Every captured frame is offered (while a click waits for
/// the game, while a dialog slides in, between looks), so the picture moves with the game
/// instead of only when the bot settles on a decision; the boxes are what the latest look
/// found.
#[derive(Default)]
struct Live {
    /// What the latest look recognized, in its work-space picture of this size.
    seen: Vec<(String, vision::Rect)>,
    size: (u32, u32),
    id: u64,
    sent: Option<Instant>,
    /// A capture for the live view failed: take none until the bot's own next look worked
    /// (a failing capture may start a new capture session every time).
    capture_failed: bool,
}

impl Live {
    /// Publish a fresh picture from `screen` if one is due (and capture hasn't just failed).
    fn refresh(&mut self, ctl: &Ctl, screen: &mut impl GameWindow) {
        if self.capture_failed || !self.due() {
            return;
        }
        match screen.capture() {
            Ok(f) => self.offer(ctl, &f),
            Err(_) => self.capture_failed = true,
        }
    }

    fn read(&mut self, r: &Reading) {
        self.seen.clone_from(&r.seen);
        self.size = r.size;
    }

    /// Run `work` (a look at the screen: tens of milliseconds) on the reading threads
    /// ([`vision::pool`]), meanwhile publishing fresh frames from `screen`, so the picture
    /// doesn't freeze while the bot reads.
    fn while_busy<T: Send>(
        &mut self,
        ctl: &Ctl,
        screen: &mut impl GameWindow,
        work: impl FnOnce() -> T + Send,
    ) -> T {
        busy_while(work, &mut || self.refresh(ctl, screen))
    }

    /// Time for another picture.
    fn due(&self) -> bool {
        self.sent.is_none_or(|t| t.elapsed() >= PREVIEW_EVERY)
    }

    /// Publish `frame` unless one went out less than [`PREVIEW_EVERY`] ago. The next one is due
    /// a steady [`PREVIEW_EVERY`] after this one was (a little late now and then doesn't slow
    /// the pace); after a longer gap, counting from now.
    fn offer(&mut self, ctl: &Ctl, frame: &Frame) {
        if !self.due() {
            return;
        }
        let now = Instant::now();
        self.sent = Some(match self.sent {
            Some(t) if now.duration_since(t) < PREVIEW_EVERY * 2 => t + PREVIEW_EVERY,
            _ => now,
        });
        self.id += 1;
        publish_preview(ctl, frame_preview(self.id, frame, &self.seen, self.size));
    }
}

/// Run `work` on the reading threads ([`vision::pool`]), calling `meanwhile` every few ms
/// on this one until it's done (which is noticed within about 1 ms).
fn busy_while<T: Send>(work: impl FnOnce() -> T + Send, meanwhile: &mut dyn FnMut()) -> T {
    /// Marks the work finished even if it panics (the scope then passes the panic on).
    struct Done<'a>(&'a AtomicBool);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let done = AtomicBool::new(false);
    let mut out = None;
    vision::pool().in_place_scope(|s| {
        let (done, out) = (&done, &mut out);
        s.spawn(move |_| {
            let _done = Done(done);
            *out = Some(work());
        });
        let mut next = Instant::now();
        while !done.load(Ordering::Acquire) {
            if Instant::now() >= next {
                meanwhile();
                next = Instant::now() + Duration::from_millis(4);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    out.expect("the work ran to the end")
}

/// The live view as a click shows it pictures (see [`screen::View`]).
struct LiveView<'a> {
    live: &'a mut Live,
    ctl: &'a Ctl,
}

/// While a click runs, a picture goes out up to this much early: its chances to take one (the
/// click's own waits) are few and short.
const CLICK_VIEW_EARLY: Duration = Duration::from_millis(23);

impl screen::View for LiveView<'_> {
    fn due(&self) -> bool {
        !self.live.capture_failed
            && self
                .live
                .sent
                .is_none_or(|t| t.elapsed() + CLICK_VIEW_EARLY >= PREVIEW_EVERY)
    }

    fn show(&mut self, frame: &Frame) {
        if self.due() {
            self.live.sent = Some(Instant::now());
            self.live.id += 1;
            let p = frame_preview(self.live.id, frame, &self.live.seen, self.live.size);
            publish_preview(self.ctl, p);
        }
    }
}

/// The live-view picture of a captured `frame` at [`PREVIEW_W`] wide, with `seen` (what a look
/// recognized, in its work-space picture of `size`) boxed in the picture's pixels.
pub fn frame_preview(
    frame_id: u64,
    frame: &Frame,
    seen: &[(String, vision::Rect)],
    size: (u32, u32),
) -> Preview {
    let (w, h, rgba) = preview_image(frame);
    Preview {
        frame_id,
        width: w,
        height: h,
        rgba,
        boxes: preview_boxes(seen, size, (w, h)),
    }
}

/// `frame` at [`PREVIEW_W`] wide (RGBA), each pixel the average of four spread over the area it
/// covers: about 1 ms for a 1600x900 frame.
fn preview_image(frame: &Frame) -> (u32, u32, Vec<u8>) {
    let (fw, fh) = (frame.width.max(1), frame.height.max(1));
    let w = PREVIEW_W.min(fw);
    let h = ((u64::from(fh) * u64::from(w) / u64::from(fw)) as u32).max(1);
    // Sample at 1/4 and 3/4 across each output pixel's area.
    let at = |i: u32, q: u64, n: u32, total: u32| {
        ((u64::from(i) * 4 + q) * u64::from(total) / (u64::from(n) * 4)) as usize
    };
    let xs: Vec<[usize; 2]> = (0..w)
        .map(|x| [at(x, 1, w, fw) * 4, at(x, 3, w, fw) * 4])
        .collect();
    let row = fw as usize * 4;
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    if frame.rgba.len() < row * fh as usize {
        out.resize((w * h * 4) as usize, 0);
        return (w, h, out);
    }
    for y in 0..h {
        let rows = [at(y, 1, h, fh) * row, at(y, 3, h, fh) * row];
        for [x0, x1] in &xs {
            for c in 0..3 {
                let sum: u32 = [rows[0] + x0, rows[0] + x1, rows[1] + x0, rows[1] + x1]
                    .iter()
                    .map(|&i| u32::from(frame.rgba[i + c]))
                    .sum();
                out.push((sum / 4) as u8);
            }
            out.push(255);
        }
    }
    (w, h, out)
}

/// Hand `p` to the GUI and wake it.
fn publish_preview(ctl: &Ctl, p: Preview) {
    *lock(&ctl.shared.preview) = Some(Arc::new(p));
    if let Some(wake) = &*lock(&ctl.shared.preview_wake) {
        wake();
    }
}

/// Frames handled per second, over the last couple of seconds.
#[derive(Default)]
struct Rate {
    times: VecDeque<Instant>,
}

impl Rate {
    fn tick(&mut self, now: Instant) {
        self.times.push_back(now);
        while self
            .times
            .front()
            .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(2))
        {
            self.times.pop_front();
        }
    }

    fn per_sec(&self) -> f32 {
        match (self.times.front(), self.times.back()) {
            (Some(a), Some(b)) if self.times.len() > 1 => {
                (self.times.len() - 1) as f32 / b.duration_since(*a).as_secs_f32().max(1e-3)
            }
            _ => 0.0,
        }
    }
}

/// Work-space point -> window client pixel, with a pixel of jitter so clicks aren't
/// pixel-identical.
pub fn to_window(at: (u32, u32), size: (u32, u32), frame: &Frame, rng: &mut Rng) -> (u32, u32) {
    let j = |r: &mut Rng| r.below(3) as i64 - 1;
    let (sw, sh) = (size.0.max(1) as i64, size.1.max(1) as i64);
    let x = ((at.0 as i64 * 2 + 1) * frame.width as i64 / (2 * sw) + j(rng))
        .clamp(0, frame.width as i64 - 1);
    let y = ((at.1 as i64 * 2 + 1) * frame.height as i64 / (2 * sh) + j(rng))
        .clamp(0, frame.height as i64 - 1);
    (x as u32, y as u32)
}

/// The work-space area `r` of a frame whose work space is `size`, cut from the frame at its
/// own resolution and resized to `r`'s size (cheaper than resizing the whole frame).
fn work_crop(frame: &Frame, size: (u32, u32), r: vision::Rect) -> vision::Image {
    let r = r.clamp(size.0, size.1);
    let (fx, fy) = (
        frame.width as f32 / size.0.max(1) as f32,
        frame.height as f32 / size.1.max(1) as f32,
    );
    let (x0, y0) = ((r.x as f32 * fx) as u32, (r.y as f32 * fy) as u32);
    let w = ((r.w as f32 * fx).ceil() as u32).clamp(1, frame.width.saturating_sub(x0).max(1));
    let h = ((r.h as f32 * fy).ceil() as u32).clamp(1, frame.height.saturating_sub(y0).max(1));
    let px = (y0..y0 + h)
        .flat_map(|y| (x0..x0 + w).map(move |x| (x, y)))
        .map(|(x, y)| {
            let p = frame.pixel(x, y).unwrap_or_default();
            [p[0], p[1], p[2]]
        })
        .collect();
    vision::Image { w, h, px }.resize(r.w.max(1), r.h.max(1))
}

/// Is the kind of the crafting menu at `at` (in the work space, of `size`) the selected one on
/// `frame`? Between two kinds with few cards, or none ("Empty!"), next to nothing else on the
/// screen changes, and that box is barely darker than the bar (measured live: 37 taps in 2 h
/// that did select their kind, most on the enchantments, were taken for no reaction and waited
/// out, 0.4 s each or more).
pub fn kind_selected(frame: &Frame, size: (u32, u32), at: (u32, u32)) -> bool {
    let (x, y) = (at.0.saturating_sub(12), at.1.saturating_sub(22));
    let above = work_crop(frame, size, vision::Rect::new(x, y, 24, 10));
    vision::kind_boxed(&above, (at.0 - x, at.1 - y))
}

/// Half the size of the area around a click that [`Recheck`] compares (work-space pixels).
const RECHECK_HALF: (u32, u32) = (24, 16);
/// Share of that area that may change between deciding on a click and sending it (a pulsing
/// label, a customer stepping by) before the click is held back.
const RECHECK_MAX_CHANGE: f32 = 0.4;

/// How far (work-space pixels) a recognized click target may have moved by the time the click
/// is sent (a bubble bobbing, a button settling) and still be clicked.
const RECHECK_MOVE: u32 = 12;
/// Why a click was held back when something that spends gems is at the spot.
const COSTLY_HELD: &str = "something priced in gems is at the click spot";

/// A click target as it looked when the click was decided on. Right before the click is sent,
/// [`Recheck::check`] looks at a fresh frame: if what was to be clicked is no longer there (a
/// popup slid over it, the customer left) or something that spends gems is there
/// ([`vision::costly_at`]), the click is held back and the bot reads the screen again.
///
/// A recognized target (a button, a customer) is looked for again by name, so animation around
/// it (a pulsing label, a customer walking by, the bubble bobbing) doesn't hold the click back.
/// A spot with nothing recognized there (tapping past a screen) is compared pixel by pixel.
pub struct Recheck {
    at: (u32, u32),
    size: (u32, u32),
    /// The window's own size, which the click was aimed by. (Resized to the same shape, it reads
    /// in the same work space, everything where it was, but the click would land elsewhere.)
    window: (u32, u32),
    hud: f32,
    /// What vision saw at the spot, and where.
    target: Option<(String, vision::Rect)>,
    patch: vision::Image,
    /// A customer turned away for want of Sell: the fresh frame must not show it either.
    unsold: bool,
    /// A build being paid for: the fresh frame must show the same price, and gold that agrees.
    spend: Option<Spend>,
    /// A market buy being paid for: likewise, on "Buy From Market" (see [`Recheck::buying`]).
    buy: Option<MarketPay>,
    /// An arrow, Next or Confirm of a new market offer: the fresh frame must read the same
    /// numbers (see [`offer_numbers`]).
    offer: Option<vision::OfferForm>,
    /// Filling a buyer's request: the fresh frame must read the same one, with as many in stock
    /// (a fill just made may show only now, and another would leave too few).
    request: Option<vision::RequestDeal>,
}

/// What a click on a new offer's dialog is decided by, and must still read when it is pressed:
/// the step, its number, the coin, the hours, and the base value (or, on the summary, what each
/// brings). The row under it only on the duration step, where it is what comes in after tax: how
/// many are on the market may change any moment.
fn offer_numbers(f: vision::OfferForm) -> vision::OfferForm {
    let received = f.info[1].filter(|_| f.step == OfferStep::Duration);
    vision::OfferForm {
        info: [f.info[0], received],
        ..f
    }
}

impl Recheck {
    /// The click pays for `spend` (see [`Brain::spending`]): also held back unless the fresh
    /// frame reads the same price and about the same gold (a second, independent reading of
    /// both, so a misread on the frame decided on is never paid for).
    pub fn spending(self, spend: Option<Spend>) -> Self {
        Self { spend, ..self }
    }

    /// The click turns a customer away because their dialog shows no Sell: held back if the
    /// fresh frame does show it (or Accept).
    pub fn out_of_stock(self, unsold: bool) -> Self {
        Self { unsold, ..self }
    }

    /// The click buys on the market for `pay` (see [`Brain::buying`]): also held back unless
    /// the fresh frame shows "Buy From Market" with the same price on the button paid with,
    /// and about the same gold or gems on hand. A gem buy is the one click allowed with
    /// something priced in gems at its spot, and only with all of that holding.
    pub fn buying(self, buy: Option<MarketPay>) -> Self {
        Self { buy, ..self }
    }

    /// The click is a step of a market offer, or fills a buyer's request.
    pub fn gives_away(&self) -> bool {
        self.offer.is_some() || self.request.is_some()
    }

    /// `at` in the work space of `frame`, the frame the click was decided on, as `reading`
    /// (read with the HUD at size `hud`) saw it.
    pub fn new(frame: &Frame, reading: &Reading, hud: f32, at: (u32, u32)) -> Self {
        let size = reading.size;
        let target = reading
            .seen
            .iter()
            .filter(|(_, r)| r.pad(2).contains(at.0, at.1))
            .min_by_key(|(_, r)| r.w * r.h)
            .cloned();
        let on_offer = [
            Button::OfferLess,
            Button::OfferMore,
            Button::OfferMax,
            Button::Next,
            Button::Confirm,
        ]
        .iter()
        .any(|&b| reading.button(b) == Some(at));
        Self {
            at,
            size,
            window: (frame.width, frame.height),
            hud,
            target,
            patch: work_crop(frame, size, Self::area(at, RECHECK_HALF)),
            unsold: false,
            spend: None,
            buy: None,
            offer: reading.offer.filter(|_| on_offer).map(offer_numbers),
            request: reading
                .request
                .filter(|_| reading.button(Button::FillRequest) == Some(at)),
        }
    }

    fn area(at: (u32, u32), half: (u32, u32)) -> vision::Rect {
        let (x, y) = (at.0.saturating_sub(half.0), at.1.saturating_sub(half.1));
        vision::Rect::new(x, y, at.0 - x + half.0, at.1 - y + half.1)
    }

    /// `Ok` if the target still looks the same in `frame` and nothing costly is there, else
    /// why not.
    pub fn check(&self, frame: &Frame) -> Result<(), String> {
        self.check_while(frame, &mut || {})
    }

    /// [`Recheck::check`], calling `meanwhile` every few ms while the fresh frame is read
    /// (tens of ms, on the reading threads): the live view keeps moving.
    pub fn check_while(&self, frame: &Frame, meanwhile: &mut dyn FnMut()) -> Result<(), String> {
        if (frame.width, frame.height) != self.window {
            return Err("the window changed size".into());
        }
        let around = Self::area(self.at, vision::COSTLY_REACH);
        let piece = work_crop(frame, self.size, around);
        let spot = (self.at.0 - around.x, self.at.1 - around.y);
        // (A red X never costs anything, and is looked for on this frame below: only a gem button
        // under it counts, not what looks like a gem beside it. Live, the blue tip of an offer's
        // ribbon did, and the offer stayed open.)
        let costly = if self
            .target
            .as_ref()
            .is_some_and(|(label, _)| label == "Close")
        {
            vision::gem_button_at(&piece, spot)
        } else {
            vision::costly_at(&piece, spot)
        };
        if costly && !self.buy.is_some_and(|b| b.gems) {
            return Err(COSTLY_HELD.into());
        }
        // Where the target's name is seen now. Paying, turning a customer away for want of Sell,
        // and a market offer's or request's numbers take the whole screen read; else only what
        // decides that name is looked for, which finds it in the same places (measured live: a
        // whole read here was 42 of the 87 ms a press takes).
        let whole = self.unsold
            || self.spend.is_some()
            || self.buy.is_some()
            || self.offer.is_some()
            || self.request.is_some();
        let label = self.target.as_ref().map(|(label, _)| label.as_str());
        let look = || {
            let lib = vision::Library::get();
            let c = Canvas::from_frame_hud(frame, self.hud);
            let part = label.filter(|_| !whole).and_then(|l| lib.seen_as(&c, l));
            if let Some(seen) = part {
                return (c.size(), seen, None);
            }
            let r = lib.read(&c);
            let seen = r.seen.iter().filter(|(l, _)| Some(l.as_str()) == label);
            (r.size, seen.map(|&(_, rect)| rect).collect(), Some(r))
        };
        let (seen, fresh) = if label.is_some() || whole {
            let (size, seen, fresh) = busy_while(look, meanwhile);
            if size != self.size {
                return Err("the window changed size".into());
            }
            (seen, fresh)
        } else {
            (Vec::new(), None)
        };
        if self.unsold && fresh.as_ref().is_none_or(vision::Reading::sellable) {
            return Err("the customer can be sold to after all".into());
        }
        if let Some(pay) = self.buy {
            let r = fresh.as_ref().ok_or("the screen didn't read")?;
            let (shown, have, unit, button) = match r.buy {
                Some(b) if pay.gems => (b.gems, r.gems, "gems", vision::Button::BuyGems),
                Some(b) => (b.gold, r.gold, "gold", vision::Button::BuyGold),
                None => return Err("the item on the market is no longer open".into()),
            };
            let item = r.buy.map(|b| (b.value, b.stock));
            if item != Some((Some(pay.value), Some(pay.stock))) {
                return Err("the item on the market no longer reads the same".into());
            }
            if shown != Some(pay.price) {
                return Err(format!("the price no longer reads {} {unit}", pay.price));
            }
            if !have.is_some_and(|g| gold_agrees(g, pay.on_hand)) {
                return Err(format!("the {unit} on hand no longer reads the same"));
            }
            // The press lands on the button paid with, and nothing else.
            let on = r.button(button).is_some_and(|b| {
                b.0.abs_diff(self.at.0) <= RECHECK_MOVE && b.1.abs_diff(self.at.1) <= RECHECK_MOVE
            });
            if !on {
                return Err(format!(
                    "the {unit} price button is no longer at the click spot"
                ));
            }
        }
        if let (Some(spend), Some(r)) = (self.spend, &fresh) {
            let price = r
                .upgrade
                .and_then(|u| u.1)
                .or(r.expand_price)
                .or(r.slot_price);
            if price != Some(spend.price) {
                return Err(format!("the price no longer reads {} gold", spend.price));
            }
            if !r.gold.is_some_and(|g| gold_agrees(g, spend.gold)) {
                return Err("the gold on hand no longer reads the same".into());
            }
        }
        // (An arrow's last press may show only now, or the number have been caught mid-change: a
        // press decided on a number no longer there would be one too many.)
        if self.offer.is_some()
            && fresh.as_ref().and_then(|r| r.offer).map(offer_numbers) != self.offer
        {
            return Err("the offer's numbers no longer read the same".into());
        }
        if self.request.is_some() && fresh.as_ref().and_then(|r| r.request) != self.request {
            return Err("the request's numbers no longer read the same".into());
        }
        if let Some((label, rect)) = &self.target {
            let (cx, cy) = rect.center();
            let still = seen.iter().any(|q| {
                let (qx, qy) = q.center();
                qx.abs_diff(cx) <= RECHECK_MOVE && qy.abs_diff(cy) <= RECHECK_MOVE
            });
            return if still {
                Ok(())
            } else {
                Err(format!("{label} is no longer at the click spot"))
            };
        }
        let now = work_crop(frame, self.size, Self::area(self.at, RECHECK_HALF));
        if (now.w, now.h) != (self.patch.w, self.patch.h) {
            return Err("the window changed size".into());
        }
        let changed = now
            .px
            .iter()
            .zip(&self.patch.px)
            .filter(|(a, b)| (0..3).any(|c| a[c].abs_diff(b[c]) > 48))
            .count();
        if changed as f32 > RECHECK_MAX_CHANGE * now.px.len() as f32 {
            return Err("the screen changed at the click spot".into());
        }
        Ok(())
    }
}

/// The crafting menu's cards and its tab and kind bars fill the picture from this far down (a
/// fraction of its height); a tap there that shows other cards changes this share of it.
const CARD_ROW_FROM: f32 = 0.5;
const CARDS_CHANGED: f32 = 0.12;
/// A dialog's text box (NPC chatter, its "more" marker in a corner) fills the picture from this
/// far down; its next line changes this share of it (measured live: 8.5% for one line to two).
const DIALOG_BOX_FROM: f32 = 0.75;
const LINE_CHANGED: f32 = 0.04;
/// ...or, in a box this much of which is cream, at least this many cells of it turn from cream to
/// dark text or back (its "more" marker, blinking, is neither). The game types a line out letter
/// by letter: a tap finishes the line, the next one moves on. (Measured live, runs 20 to 26: all
/// 27 such taps taken for no reaction had been taken by the game, a short line changing only 1 to
/// 3% of the box; each cost 0.7 s, and most 1.5 s more before the next tap.)
const LINE_BOX_CREAM: f32 = 1.0 / 3.0;
const LINE_CELLS: usize = 3;

/// A tiny picture of a frame (a grid of sampled pixels), for telling whether and where the
/// screen changed without reading it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thumb {
    cells: Vec<[u8; 3]>,
}

impl Thumb {
    pub const W: u32 = 96;
    pub const H: u32 = 54;

    pub fn new(frame: &Frame) -> Self {
        let cells = (0..Self::H)
            .flat_map(|ty| (0..Self::W).map(move |tx| (tx, ty)))
            .map(|(tx, ty)| {
                let x = (2 * tx + 1) * frame.width / (2 * Self::W);
                let y = (2 * ty + 1) * frame.height / (2 * Self::H);
                let p = frame.pixel(x, y).unwrap_or_default();
                [p[0], p[1], p[2]]
            })
            .collect();
        Self { cells }
    }

    fn differs(a: [u8; 3], b: [u8; 3]) -> bool {
        (0..3).any(|c| a[c].abs_diff(b[c]) > 40)
    }

    /// Share of cells that changed since `before`: over the whole picture, and within a
    /// small window around `at` (fractions of the window size).
    pub fn change(&self, before: &Thumb, at: (f32, f32)) -> (f32, f32) {
        if self.cells.len() != before.cells.len() {
            return (1.0, 1.0);
        }
        let (cx, cy) = (at.0 * Self::W as f32, at.1 * Self::H as f32);
        let (mut all, mut near, mut near_n) = (0u32, 0u32, 0u32);
        for (i, (a, b)) in self.cells.iter().zip(&before.cells).enumerate() {
            let changed = Self::differs(*a, *b);
            all += changed as u32;
            let (x, y) = ((i as u32 % Self::W) as f32, (i as u32 / Self::W) as f32);
            if (x - cx).abs() <= 4.0 && (y - cy).abs() <= 3.0 {
                near += changed as u32;
                near_n += 1;
            }
        }
        (
            all as f32 / self.cells.len() as f32,
            near as f32 / near_n.max(1) as f32,
        )
    }

    /// A line of the game's own text appeared (or changed) across the top middle, where it
    /// says what a tap did ("You have begun crafting ..."): starting a craft from a card shows
    /// little else (measured live: taken for no reaction, the next craft then waited out the
    /// spot's cooldown).
    pub fn message_shown(&self, before: &Thumb) -> bool {
        if self.cells.len() != before.cells.len() {
            return false;
        }
        // Its text is yellow: a cell counts only if it got yellower (a message fading out, after
        // an earlier craft, is no reaction).
        let yellow = |[r, g, b]: [u8; 3]| i32::from(r.min(g)) - i32::from(b);
        let (rows, cols) = (7..=10, 33..=62);
        let (mut changed, mut n) = (0u32, 0u32);
        for y in rows {
            for x in cols.clone() {
                let i = (y * Self::W + x) as usize;
                let (now, was) = (self.cells[i], before.cells[i]);
                changed += (Self::differs(now, was) && yellow(now) > yellow(was) + 12) as u32;
                n += 1;
            }
        }
        changed as f32 / n as f32 >= 0.1
    }

    /// Did the game visibly react to a click at `at`? A dialog opening or closing changes
    /// much of the picture; a button greying out changes the area around it.
    pub fn reacted(&self, before: &Thumb, at: (f32, f32)) -> bool {
        let (all, near) = self.change(before, at);
        all >= 0.12 || near >= 0.2
    }

    /// Share of cells that changed since `before` in the lower part of the picture, from
    /// `from` (a fraction of the height) down.
    pub fn change_below(&self, before: &Thumb, from: f32) -> f32 {
        if self.cells.len() != before.cells.len() {
            return 1.0;
        }
        let row0 = (from.clamp(0.0, 1.0) * Self::H as f32) as usize;
        let start = row0 * Self::W as usize;
        let (a, b) = (&self.cells[start..], &before.cells[start..]);
        let changed = a
            .iter()
            .zip(b)
            .filter(|(a, b)| Self::differs(**a, **b))
            .count();
        changed as f32 / a.len().max(1) as f32
    }

    /// Did a tap on the crafting menu's tabs or kinds (along its bottom edge) show another row
    /// of cards? Picking another kind (heavy armor, then shoes) redraws the cards but not much
    /// of the whole picture, nor much around the small icon tapped: [`Thumb::reacted`] missed
    /// it (live, v0.4.2: "No reaction" to 26 such taps in 20 min, each waited out).
    pub fn cards_changed(&self, before: &Thumb, at: (f32, f32)) -> bool {
        self.reacted(before, at) || self.change_below(before, CARD_ROW_FROM) >= CARDS_CHANGED
    }

    /// Did a tap on a dialog's "more" marker show its next line? The marker is small and the
    /// text away from it: [`Thumb::reacted`] missed it (live: the next line showing, and the
    /// bot waited 6 s to tap again).
    pub fn line_changed(&self, before: &Thumb, at: (f32, f32)) -> bool {
        self.reacted(before, at)
            || self.change_below(before, DIALOG_BOX_FROM) >= LINE_CHANGED
            || self.text_changed(before)
    }

    /// Did letters appear in, or go from, a dialog's cream text box (see [`LINE_CELLS`])?
    fn text_changed(&self, before: &Thumb) -> bool {
        if self.cells.len() != before.cells.len() {
            return false;
        }
        let cream = |c: &[u8; 3]| vision::is_box_cream(*c);
        let ink = |c: &[u8; 3]| c.iter().all(|&v| v < 120);
        let start = (DIALOG_BOX_FROM * Self::H as f32) as usize * Self::W as usize;
        let (now, was) = (&self.cells[start..], &before.cells[start..]);
        let boxed = |cells: &[[u8; 3]]| {
            cells.iter().filter(|c| cream(c)).count() as f32 >= LINE_BOX_CREAM * cells.len() as f32
        };
        let flipped = now
            .iter()
            .zip(was)
            .filter(|(a, b)| cream(a) && ink(b) || ink(a) && cream(b))
            .count();
        boxed(now) && boxed(was) && flipped >= LINE_CELLS
    }
}

/// The pixels right around a click, at full resolution: Surcharge and Discount grey out with
/// too little change for a [`Thumb`] (a faded coin icon, a badge gone: about 17% of these
/// pixels, against 0% beside an untouched button).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    px: Vec<[u8; 3]>,
}

impl Patch {
    /// The patch is this fraction of the window each side of the click.
    const HALF: f32 = 0.04;
    /// Share of its pixels that must change for a reaction.
    pub const REACTED: f32 = 0.08;

    /// Around `at` (fractions of the window), every other pixel.
    pub fn new(frame: &Frame, at: (f32, f32)) -> Self {
        let (w, h) = (frame.width as f32, frame.height as f32);
        let span = |c: f32, n: f32| {
            let lo = ((c - Self::HALF) * n).max(0.0) as u32;
            let hi = ((c + Self::HALF) * n).min(n - 1.0).max(0.0) as u32;
            (lo, hi)
        };
        let ((x0, x1), (y0, y1)) = (span(at.0, w), span(at.1, h));
        let px = (y0..y1)
            .step_by(2)
            .flat_map(|y| (x0..x1).step_by(2).map(move |x| (x, y)))
            .map(|(x, y)| {
                let p = frame.pixel(x, y).unwrap_or_default();
                [p[0], p[1], p[2]]
            })
            .collect();
        Self { px }
    }

    /// Share of the pixels that changed since `before` (all of them if the window resized).
    pub fn change(&self, before: &Patch) -> f32 {
        if self.px.len() != before.px.len() || self.px.is_empty() {
            return 1.0;
        }
        let changed = self
            .px
            .iter()
            .zip(&before.px)
            .filter(|(a, b)| Thumb::differs(**a, **b))
            .count();
        changed as f32 / self.px.len() as f32
    }
}

/// Notices when the picture hasn't changed at all for `stuck_restart_secs`.
struct Stuck {
    after: Option<Duration>,
    tolerance: u8,
    last: Option<Thumb>,
    since: Instant,
}

impl Stuck {
    fn new(settings: &Settings) -> Self {
        let mut s = Self {
            after: None,
            tolerance: 0,
            last: None,
            since: Instant::now(),
        };
        s.configure(settings);
        s
    }

    /// Use the time limit and tolerance in `settings` from now on; how long the picture has
    /// already been still keeps counting.
    fn configure(&mut self, settings: &Settings) {
        self.after = (settings.stuck_restart_secs > 0)
            .then(|| Duration::from_secs(settings.stuck_restart_secs));
        self.tolerance = settings.pixel_tolerance;
    }

    fn frozen(&mut self, thumb: &Thumb, now: Instant) -> bool {
        let Some(after) = self.after else {
            return false;
        };
        let changed = self.last.as_ref().is_none_or(|last| {
            last.cells.len() != thumb.cells.len()
                || last
                    .cells
                    .iter()
                    .zip(&thumb.cells)
                    .any(|(a, b)| (0..3).any(|c| a[c].abs_diff(b[c]) > self.tolerance))
        });
        if changed {
            self.last = Some(thumb.clone());
            self.since = now;
        }
        now.duration_since(self.since) >= after
    }
}

/// Tiny xorshift for click jitter (no need for a crate).
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        if n == 0 { 0 } else { self.0 % n }
    }
}

// ---------------------------------------------------------------------------------------
// Decide.

/// What to do this tick. Points are in vision work space (960x540).
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Click {
        at: (u32, u32),
        why: String,
        intent: Intent,
    },
    Wait(String),
}

/// What a click is for: once the game reacts to it, it is counted and logged as this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    /// Open a waiting customer's dialog.
    Customer,
    Sell,
    Surcharge,
    Discount,
    /// Turn a customer away (now and then the game asks "Are you sure?" first). Counts once
    /// they are gone (see [`Refusal`]).
    Refuse,
    /// Answer that question with Yes.
    ConfirmRefuse,
    /// Take a customer's free gift.
    Gift,
    CollectCraft,
    StartCraft,
    /// Enter the market.
    Market,
    /// Collect finished market trades.
    Collect,
    /// Put an item up for sale on the market (the new offer's Confirm).
    ListOffer,
    /// Claim a free goal, achievement or title reward.
    Claim,
    /// Collect a city building's finished upgrade.
    Building,
    /// Send a hero party on a quest.
    QuestStart,
    /// Collect a finished quest's loot.
    QuestCollect,
    /// Close a menu or popup.
    Close,
    /// Move between screens (shop, city, menus).
    Navigate,
    /// Tap a dialog or tutorial on to its next line.
    Read,
    /// Tap a harmless spot to get off a screen nothing else recognizes.
    Recover,
    /// Start a furniture upgrade, or a shop expansion, for gold (see [`Brain::build`]).
    Upgrade,
    Expand,
    /// Buy a market trade slot with gold (see [`Brain::in_market`]).
    BuySlot,
    /// Fill a buyer's request on the market from stock, for gold (see [`Brain::in_requests`]).
    FillRequest,
    /// Buy one of an item on the market, to sell for more (see [`Brain::in_offers`]).
    MarketBuy,
    /// Put an expired offer up again (see [`Brain::in_market`]).
    Relist,
}

impl Intent {
    /// A click meant to get something done there and then (a sale, a collect, a claim). The
    /// game reacting isn't enough to count it: a popup saying no ("Item Locked", "Missing
    /// requirements") is a reaction too. It counts once [`Brain::decide`] sees the screen
    /// after it ([`Brain::take_done`]).
    pub fn finishes(self) -> bool {
        self.sale()
            || matches!(
                self,
                Intent::CollectCraft
                    | Intent::StartCraft
                    | Intent::Collect
                    | Intent::Claim
                    | Intent::Building
                    | Intent::QuestCollect
                    | Intent::Upgrade
                    | Intent::Expand
                    | Intent::BuySlot
                    | Intent::FillRequest
                    | Intent::Relist
                    | Intent::Refuse
            )
    }

    /// A click on a customer's dialog that should sell (or hand over a gift, or change the
    /// price).
    fn sale(self) -> bool {
        matches!(
            self,
            Intent::Sell | Intent::Surcharge | Intent::Discount | Intent::Gift
        )
    }
}

/// Default for [`Settings::discount_below_energy_pct`]: discount while energy is below this %.
pub const DISCOUNT_BELOW_PCT: u8 = 10;
/// Don't click the same spot again for this long unless the game reacted to the last click
/// there (see [`Brain::reacted`]).
const CLICK_COOLDOWN: Duration = Duration::from_secs(6);
/// ...but a tap to read on ([`Intent::Read`]) that did nothing is tried again at once (it may
/// have finished a line all but typed out, see [`LINE_CELLS`]), and after that this soon (live: a
/// dialog sliding in at the start ignored the first tap, then sat there 6 s).
const READ_RETRY: Duration = Duration::from_millis(1500);
/// A click held back right before it was sent (the target moved away, a popup slid over it):
/// leave that spot alone this long, enough for the screen to settle.
const HELD_COOLDOWN: Duration = Duration::from_secs(1);
/// The city's Shop, pressed, is pressed again only if the city still shows this long after
/// (live, the city moving passed for a reaction within milliseconds with Shop still showing,
/// and 28 of 34 returns pressed it twice; where the second press never went in, Shop was gone
/// 230 to 290 ms after the first, and it was within 500 ms every time).
const SHOP_RETRY: Duration = Duration::from_secs(1);
/// Advance a tutorial text box that has no arrow after it has sat this long.
const TEXT_ADVANCE_AFTER: Duration = Duration::from_secs(2);
/// A customer dialog without Sell (the item is out of stock; it offers Restock instead) is
/// refused once it has shown this long, on every look, so a Sell that misread on one look isn't
/// taken for none: half a dozen looks or more. Counted from its first look, also those before
/// the screen settled (see [`Brain::watch_unsold`]). (Measured live: of 105 such dialogs waited
/// on, none ever showed Sell; one that slid in after Refuse showed within 135 ms, 77 of 79
/// within 41 ms.)
const REFUSE_AFTER: Duration = Duration::from_millis(300);
/// A Sell pressed, then its customer's dialog (or the next one's, in its place) showing Refuse
/// without Sell this long, on every look: that is the next customer's, the sale gone through.
const UNSOLD_FOR: Duration = Duration::from_millis(150);
/// Confirm a refusal's "Are you sure?" warning only this soon after clicking Refuse ourselves.
const CONFIRM_REFUSE_WITHIN: Duration = Duration::from_secs(10);
/// On the refusal warning, "No" sits this far left of "Yes" (work-space pixels).
const WARNING_NO_LEFT_OF_YES: u32 = vision::NO_LEFT_OF_YES;
/// Give up on a multi-screen errand when its next screen doesn't show up in this long.
const ERRAND_STEP_TIMEOUT: Duration = Duration::from_secs(12);
/// ...or once a screen the bot knows has held still this long without it.
const ERRAND_STILL_GIVE_UP: Duration = Duration::from_secs(3);
/// ...or, on a quest area's dialog, once it has shown no Explore this long after the area was
/// tapped (no heroes free). Measured live: of 77 such dialogs, 16 showed Explore, all within
/// 371 ms; the other 61 never did, and each was waited on for 3 s.
const NO_EXPLORE_AFTER: Duration = Duration::from_millis(750);
/// Buttons that take the game to another screen, and go with the one they are on: an errand's
/// press on one still showing [`PRESS_AGAIN_AFTER`] later wasn't taken (live: a Go back pressed
/// while Edit Shop's camera still moved, a Design and a Done after minutes of an idle shop; 3 to
/// 6 s lost each), and is made once more. Until then nothing else is started from that screen:
/// it is on its way out (live, v0.5.1: Design pressed just as the city opened, to look into
/// expanding the shop, in 3 of 5 runs: 3 s lost in the city, and no look for two hours).
const LEAVES: [Button; 5] = [
    Button::City,
    Button::Design,
    Button::EditShop,
    Button::GoBack,
    Button::DesignDone,
];
/// (Measured live: the shop is gone 234 to 677 ms after City was pressed, 84 times.)
const PRESS_AGAIN_AFTER: Duration = Duration::from_secs(1);
/// While the shop shows a free crafting slot, open the crafting menu at most this often; when the
/// menu had nothing that could be crafted, wait this long before looking again.
const CRAFT_RETRY: Duration = Duration::from_secs(8);
const NOTHING_TO_CRAFT_WAIT: Duration = Duration::from_secs(10 * 60);
/// A look through the market's offers is given up this long after it began.
const TRADE_LOOK_MAX: Duration = Duration::from_secs(3 * 60);
/// A market buy shows ("In Inventory" reads one more) within this long, or it wasn't made...
const TRADE_BUY_WAIT: Duration = Duration::from_secs(4);
/// ...and nothing is bought for this long (the game says so in floating text: "Your
/// inventory is full.").
const TRADE_PAUSE: Duration = Duration::from_secs(30 * 60);
/// How often to visit the market.
const MARKET_EVERY: Duration = Duration::from_secs(15 * 60);
/// Buyers' requests opened per look at them (the tab shows six), and the longest a look lasts.
const REQUESTS_PER_LOOK: usize = 6;
const REQUESTS_TRIP_MAX: Duration = Duration::from_secs(3 * 60);
/// A buyer's request whose numbers haven't read for this long is closed as unreadable. Until
/// then it is waited on: its dialog sliding in, or out after a fill (Gold Gain goes first).
const REQUEST_READ_MAX: Duration = Duration::from_secs(3);
/// Unread requests seen further apart than this are different dialogs (or showings).
const REQUEST_UNREAD_GAP: Duration = Duration::from_secs(1);
/// Go to the city (buildings, quests, market) at most this often while the shop is quiet.
const CITY_EVERY: Duration = Duration::from_secs(5 * 60);
/// After an attempt to start a quest that didn't get one going (no heroes free), wait this
/// long before trying again.
const QUEST_RETRY: Duration = Duration::from_secs(10 * 60);
/// Look in Goals for finished tasks this often.
const GOALS_EVERY: Duration = Duration::from_secs(10 * 60);
/// On a screen nothing is recognized on: tap a harmless spot after this long, and restart the
/// game after this long.
const UNKNOWN_TAP_AFTER: Duration = Duration::from_secs(4);
const UNKNOWN_RESTART_AFTER: Duration = Duration::from_secs(2 * 60);
/// Press Retry on the game's Steam error at most this often (Steam may be in use elsewhere
/// for a while; no need to hammer it).
const RETRY_EVERY: Duration = Duration::from_secs(30);
/// A bubble tapped as a customer that opened something the bot only closes (the shopkeeper's
/// achievement medal opens Achievements) is not a customer: skip that spot for this long.
const NOT_A_CUSTOMER_FOR: Duration = Duration::from_secs(5 * 60);
/// ...when that close comes this soon after the tap.
const NOT_A_CUSTOMER_WITHIN: Duration = Duration::from_secs(6);
/// A bubble tapped this many times in a row without the game reacting (the shopkeeper's own
/// bubble, behind the counter) is left alone for [`NOT_A_CUSTOMER_FOR`] too, so the customers
/// queued behind it get served.
const DEAD_BUBBLE_AFTER: u32 = 3;
/// ...each within this long of the one before (older misses were lag, not a dead bubble).
const DEAD_BUBBLE_WITHIN: Duration = Duration::from_secs(60);
/// After a tap on a bubble no other is tapped for this long (from when the tap went in): its
/// customer's dialog opens by then (live: within 250 ms). Still there after, with no dialog:
/// the tap served no
/// one, whatever moved there (the shopkeeper's gift bubble bobs, and that passed for a
/// reaction: live, tapped 13 times in a row, every 7 s).
const BUBBLE_ANSWER: Duration = Duration::from_millis(600);
/// A bubble given up on again at the same spot (the shopkeeper's gift bubble, back every time
/// it was left alone: live, some 50 taps in ten minutes) is left alone twice as long each
/// time, up to this long. (Not reset by a tap "reacting" there: the bubble's own bob passes
/// for one.)
const DEAD_BUBBLE_MAX: Duration = Duration::from_secs(20 * 60);
/// ...counting the times given up on within this long of the last.
const DEAD_BUBBLE_MEMORY: Duration = Duration::from_secs(60 * 60);
/// A click meant to get something done ([`Intent::finishes`]) whose screen after it doesn't
/// settle into anything recognizable this long counts as not done.
const OUTCOME_WAIT: Duration = Duration::from_secs(5);
/// A Sell or Accept the game reacted to whose dialog is still there this long after, the card
/// over the counter holding still for as long, is a press that didn't take: pressed again
/// (measured live: after a sale, Sell was gone within 250 ms every time). Such a press lands
/// while its dialog still opens, whose own motion passes for the reaction: live, 7 of 989
/// Sells, each some 500 ms after the dialog opened, then sat out [`OUTCOME_WAIT`] in front of
/// it, the card having moved once. No sale that went through took over 1.1 s to show.
const SALE_RETRY_AFTER: Duration = Duration::from_millis(1200);
/// A Surcharge or Discount whose button is still lit this long after wasn't taken: pressed once
/// more, then the customer is sold to at the asking price. (Measured live: of 805 such presses,
/// 800 greyed the button out within 449 ms, half of them within 133; the other 5 never did, and
/// each was waited on for 5 s. All 805 passed for a reaction, most within 10 ms: too soon to
/// say anything about the price.) If the first was taken after all, the button is greyed out by
/// the second, which then does nothing: no price is changed twice.
const PRICE_RETRY_AFTER: Duration = Duration::from_millis(900);
/// A click that opened a popup instead of getting its thing done, wanted again at the same
/// spot this soon after (the popup closed, the same button back): it only ever opens that
/// popup. Leave the spot alone this long.
const LOOP_WITHIN: Duration = Duration::from_secs(60);
const BLOCKED_FOR: Duration = Duration::from_secs(5 * 60);
/// Turn a customer away once this many Sell (or Accept) presses haven't closed their dialog
/// (whatever came up instead, or nothing at all).
const SALE_TRIES: u32 = 3;
/// ...the last of them this long after the first: each is given up on within [`REACT_TIMEOUT`],
/// and a game that answers late for two seconds is no reason to lose the sale.
const SALE_TRIES_FOR: Duration = Duration::from_secs(5);
/// Where the tutorial text box sits (work space, from the top middle); clicking it shows
/// the next line.
fn text_box(size: (u32, u32)) -> (u32, u32) {
    ((size.0 / 2).saturating_sub(1), 73)
}

/// A spot that is never a button on any screen the bot has seen: the top middle, below the
/// title bar and between the level badge and the resource counters. Tapping it skips
/// "tap to continue" screens and closes popups that close when tapped outside.
fn harmless_spot(size: (u32, u32)) -> (u32, u32) {
    (size.0 / 2, 12)
}

/// A trip through several screens, e.g. City -> Market -> Collect -> Close -> Shop.
#[derive(Clone, Debug, PartialEq)]
struct Errand {
    name: &'static str,
    steps: &'static [Step],
    next: usize,
    since: Instant,
    /// The step before was pressed a second time (see [`LEAVES`]).
    again: bool,
}

/// One step of an errand: click `button` once it shows up. Optional steps are skipped
/// when the screen after them is already showing.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Step {
    button: Button,
    intent: Intent,
    optional: bool,
    /// Click it as long as it keeps showing (e.g. several "collect" buttons).
    repeat: bool,
    /// Only once this long has passed since the step before it was clicked (the screen still
    /// moving), or a fifth of it with the picture holding still for [`VIEW_STILL_FOR`] by
    /// then (the camera came to rest sooner).
    settle: Duration,
}

const fn step(button: Button, intent: Intent) -> Step {
    Step {
        button,
        intent,
        optional: false,
        repeat: false,
        settle: Duration::ZERO,
    }
}

const fn optional(button: Button, intent: Intent) -> Step {
    Step {
        button,
        intent,
        optional: true,
        repeat: false,
        settle: Duration::ZERO,
    }
}

/// `s`, clicked only once `settle` has passed since the step before it.
const fn settled(s: Step, settle: Duration) -> Step {
    Step { settle, ..s }
}

/// What a trip into the crafting menu needs vision to see (see [`Brain::in_craft_menu`]): the
/// shop's Craft, the menu's cards and its close button.
const CRAFTING: [Button; 3] = [Button::Craft, Button::CraftAgain, Button::Close];
/// The crafting menu's categories looked through for recipes: weapons, armor, other (herbs,
/// potions, accessories) and enchantments. (★ only shows items from them again: recently
/// crafted, bookmarked.)
const CRAFT_SURVEY_TABS: [usize; 4] = [1, 2, 3, 4];
const CRAFT_TAB_NAMES: [&str; vision::CRAFT_TABS] =
    ["recent", "weapons", "armor", "other", "enchantments"];
/// What a look through every category found craftable is trusted this long: until then a
/// trip goes straight to the best of it (checking it is still craftable) instead of looking
/// through every category again.
const CRAFT_SURVEY_FOR: Duration = Duration::from_secs(10 * 60);
/// The longest one trip into the crafting menu lasts.
const CRAFT_TRIP_MAX: Duration = Duration::from_secs(3 * 60);
/// A frame or two of the open crafting menu may not read (mid-animation): the trip waits this
/// long for it to read again before it is over.
const CRAFT_MENU_GRACE: Duration = Duration::from_secs(3);
/// Clicks on one tab or kind of the crafting menu (held back, or no reaction) before the trip
/// gives up on getting there.
const CRAFT_NAV_TRIES: u32 = 3;
/// ...or on a kind known to work, each given up on sooner ([`KNOWN_REACT_MIN`]): as long in all.
/// (Live: the seventh kind ignored two taps in a row in 7 of 13 cases, and took the third 1.35 s
/// after the first.)
const CRAFT_KNOWN_TRIES: u32 = 5;
/// A kind of the crafting menu that didn't react to a tap is locked (greyed out: measured live,
/// the enchantments past the ones unlocked): it isn't tapped again for this long...
const CRAFT_LOCKED_FOR: Duration = Duration::from_secs(60 * 60);
/// ...once this many looks in a row found it so, and never one that has shown this session.
/// (Live, runs 21 to 25: the game ignored 10 taps on the seventh kind, in three categories where
/// it works, and one look's two misses hid its recipes for the hour.)
const CRAFT_LOCKED_LOOKS: u32 = 2;
/// When a look that gave up on a tab or kind found nothing craftable, look again this soon
/// (not [`NOTHING_TO_CRAFT_WAIT`]: the recipes may be there).
const CRAFT_SKIPPED_WAIT: Duration = Duration::from_secs(2 * 60);
/// After the game said no to a craft (that recipe is left out of what the next trip goes by):
/// crafts can take well under a minute, so the slots aren't left idle for long (live: a 10
/// minute wait cost most of the crafting in a run).
const CRAFT_REFUSED_WAIT: Duration = Duration::from_secs(2 * 60);
/// A recipe the game said no to is left alone this long (live: a Spiked Cudgel, whose
/// Cudgel component was a locked Superior one: "You are about to spend a locked item", every
/// look found it again).
const CRAFT_REFUSED_FOR: Duration = Duration::from_secs(60 * 60);

/// A recipe the crafting menu showed craftable (everything for it on hand): its category tab
/// and kind, where its card was, and its tier (the higher, the more it is worth).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Recipe {
    tab: usize,
    kind: usize,
    at: (u32, u32),
    tier: u32,
}

/// What a look through the crafting menu's categories found craftable, and since when. A
/// look cut short (the menu closed or covered, the trip out of time) is kept too, with the
/// views it saw, and the next trip goes on with it.
#[derive(Clone, Debug)]
struct RecipeCache {
    at: Instant,
    found: Vec<Recipe>,
    /// Every category seen (else only the views in `seen` and the categories in `tabs_seen`).
    complete: bool,
    seen: Vec<(usize, usize)>,
    tabs_seen: Vec<usize>,
}

/// A trip into the crafting menu to fill every free crafting slot (see
/// [`Brain::in_craft_menu`]).
#[derive(Clone, Debug)]
struct CraftTrip {
    since: Instant,
    /// Only opening the menu to clear the red "!" on Craft (see [`Reading::craft_notice`]):
    /// no look and no craft (how many slots are free doesn't show).
    peek: bool,
    /// The menu has shown since the trip began.
    in_menu: bool,
    /// Where the menu's own X is (a close button anywhere else is a popup over the menu).
    close: Option<(u32, u32)>,
    /// Since when the open menu hasn't read (see [`CRAFT_MENU_GRACE`]).
    unread: Option<Instant>,
    /// Crafts still to start (the free slots the shop's badge showed) and started so far.
    left: u32,
    started: u32,
    /// Recipes known craftable, from the last look through the categories (`cached`) or this
    /// trip's own.
    found: Vec<Recipe>,
    cached: bool,
    /// Looking through every category: the views (category, kind) and the categories seen so
    /// far.
    surveying: bool,
    seen: Vec<(usize, usize)>,
    tabs_seen: Vec<usize>,
    /// A tab or kind the survey gave up getting to (see [`CRAFT_NAV_TRIES`]).
    skipped: bool,
    /// The view last asked for (when the selected kind doesn't read), and the one before
    /// (back to it when the click for this one did nothing).
    view: Option<(usize, usize)>,
    view_was: Option<(usize, usize)>,
    /// `view` is a guess: a tap on that kind did nothing and which one shows didn't read, so it
    /// was taken as selected already. No kind is locked on the strength of it.
    guessed: bool,
    /// The card the click just decided on taps, and the recipe last tapped.
    tapping: Option<(u32, u32)>,
    /// The card whose tap was held back, until another tab or kind shows.
    card_held: Option<(u32, u32)>,
    tapped: Option<Recipe>,
    /// Clicks decided on to get to each tab (kind `None`) or kind (see [`CRAFT_NAV_TRIES`]).
    tries: Vec<((usize, Option<usize>), u32)>,
    /// The tab or kind the last click toward one was for, and where it tapped.
    nav_at: Option<(NavKey, (u32, u32))>,
    /// Kinds a tap on did nothing once this trip (a second time, they are locked).
    nav_missed: Vec<(usize, usize)>,
}

/// A tab of the crafting menu (kind `None`), or one of its kinds.
type NavKey = (usize, Option<usize>);

/// What [`Brain::nav`] makes of a click to a tab or kind of the crafting menu.
enum Nav {
    /// Click it: the first click to get there, or one more.
    Click { first: bool },
    /// Wait for the spot to cool (clicked a moment ago with no reaction, or held back).
    Wait,
    /// Give up on getting there.
    GiveUp,
}

/// Go to the city now and then: finished building upgrades and quests are collected there,
/// new quests started and the market visited (see [`Brain::in_city`]).
const GO_TO_CITY: &[Step] = &[step(Button::City, Intent::Navigate)];

/// Bring the counter back into view: design mode, Edit Shop (the whole shop from above) and
/// back out ("Go back", then "Done" leave the camera on the counter). A tap on the shop floor
/// (looking for furniture, onto a finished expansion's "COMPLETE") can leave the camera
/// elsewhere, and customers then queue out of sight: once a live session lost 45 minutes of
/// sales so. Design and "Done" alone only put the camera back where it was before design mode
/// (live, v0.4.4: on a big HUD the counter under the crafting bar, no sale for 12 minutes; a
/// game restart came back to the same view). A tap on a "COMPLETE" there is no room for opens
/// design mode by itself: Design is then skipped (live: waited for 3 s there, 9 times in 5 runs,
/// then design mode left and the whole trip made after all).
const RECENTER: &[Step] = &[
    optional(Button::Design, Intent::Navigate),
    step(Button::EditShop, Intent::Navigate),
    step(Button::GoBack, Intent::Close),
    settled(step(Button::DesignDone, Intent::Close), RECENTER_SETTLE),
];

/// After Edit Shop's "Go back" the camera glides back onto the counter: "Done" only once it
/// is there (live, a "Done" a second after "Go back" now and then left no customer in sight).
const RECENTER_SETTLE: Duration = Duration::from_millis(2500);
/// The picture counts as holding still (the camera at rest) once no more than
/// [`VIEW_MOVING`] of it changes from one look to the next for this long.
pub const VIEW_STILL_FOR: Duration = Duration::from_millis(300);
/// Share of the picture changing from one look to the next that means the view is moving
/// (customers walking about change far less).
pub const VIEW_MOVING: f32 = 0.08;
/// A re-centring that gave up half way is tried again at once this many times in a row.
const RECENTER_RETRIES: u32 = 2;

/// The shop has shown no customer this long: the counter is taken to be out of view (they
/// come every few seconds to it), and brought back ([`RECENTER`]). If still none shows, the
/// shop is more likely just quiet: the wait for the next doubles each time, up to
/// [`COUNTER_LOST_MAX`] (a live session re-centred every 3 minutes for 20 minutes of an empty
/// shop), and is back to this only once customers have been showing steadily
/// ([`STEADY_FOR`]): in v0.4.1 any one customer put it back, and a shop where one came every
/// few minutes was re-centred 17 times in under 3 hours. (A tap that may have moved the
/// camera brings the counter back at once, whatever the wait.)
const COUNTER_LOST_AFTER: Duration = Duration::from_secs(3 * 60);
/// The longest wait between two re-centrings while no customer shows (3, 6, then 12 minutes).
const COUNTER_LOST_MAX: Duration = Duration::from_secs(12 * 60);
/// Customers count as showing steadily once they have kept showing this long (time spent
/// looking at the shop) with no gap longer than [`STEADY_GAP`] between two of them.
const STEADY_FOR: Duration = Duration::from_secs(10 * 60);
const STEADY_GAP: Duration = Duration::from_secs(2 * 60);
/// The clicks of one paced round of checks (see [`Round`]) forgiven at most, so a loop inside
/// one is still caught.
const ROUND_EXCUSED_MAX: u32 = 10;
/// A survey of every tab of the crafting menu is some 30 clicks, each of the trip's own
/// forgiven (see [`Round::trip`]): it is bounded by the tabs, and when it finds nothing it
/// comes round only every [`NOTHING_TO_CRAFT_WAIT`]. This many at most per trip.
const CRAFT_SURVEY_EXCUSED_MAX: u32 = 60;

/// A round of checks the bot makes on a timer (the city, Goals, the market, a re-centring, a
/// look for furniture; a trip into the crafting menu, its own clicks), from the shop view
/// back to it. Its clicks get nothing counted done when there is nothing to do, and a quiet
/// shop then ran up 30 such clicks between two sales: 3 needless game restarts one night
/// (see `Circles`). Back in the shop, the clicks of a paced round are forgiven
/// ([`Brain::take_excused`]), up to [`ROUND_EXCUSED_MAX`]; a crafting trip's own clicks even as
/// they are made ([`Round::trip`]).
#[derive(Clone, Copy, Debug)]
struct Round {
    clicks: u32,
    /// Its clicks forgiven at most: [`ROUND_EXCUSED_MAX`] if paced by its timer, none if not
    /// (a crafting menu that won't read is opened again within seconds)...
    excuse: u32,
    /// ...and, on a trip into the crafting menu, the trip's own clicks, counted as they are
    /// decided on (the Craft press once the menu read, the first click to each tab and kind,
    /// the menu's close; up to [`CRAFT_SURVEY_EXCUSED_MAX`]), so a survey never tips the
    /// restart guard while it runs. Clicks it repeats (no reaction), and any on a menu that
    /// doesn't read or a popup over it, still count.
    trip: u32,
}

impl Round {
    /// The round of an errand paced by its timer.
    fn paced() -> Self {
        Self {
            clicks: 0,
            excuse: ROUND_EXCUSED_MAX,
            trip: 0,
        }
    }

    /// Its clicks forgiven so far.
    fn forgiven(&self) -> u32 {
        self.clicks.min(self.excuse + self.trip)
    }
}

/// A gap this long between two looks at the shop view was time spent elsewhere (see
/// [`Brain::shop_view`]); the shop is otherwise read about every second.
const SHOP_AWAY: Duration = Duration::from_secs(15);

/// From the city: into the market, collecting every finished trade. The bot then puts an
/// item up for sale if a trade slot is free ([`LIST_OFFER`]) and closes the market.
const VISIT_MARKET: &[Step] = &[
    step(Button::Market, Intent::Market),
    Step {
        button: Button::CollectMarket,
        intent: Intent::Collect,
        optional: true,
        repeat: true,
        settle: Duration::ZERO,
    },
];

/// The screens of a new market offer, and what is pressed on them (see [`Brain::list_offer`],
/// which goes through them by what each one reads): a free trade slot, Create Offer, the
/// picker's equipment tab and an item card, the arrows and Next on the quantity, price and
/// duration steps, and the summary's Confirm. Nothing here costs anything; the game takes its
/// tax from the sale.
const LIST_OFFER: &[Step] = &[
    step(Button::MarketSlot, Intent::Navigate),
    step(Button::CreateOffer, Intent::Navigate),
    optional(Button::OfferEquipment, Intent::Navigate),
    step(Button::OfferItem, Intent::Navigate),
    step(Button::OfferMax, Intent::Navigate),
    step(Button::OfferLess, Intent::Navigate),
    step(Button::OfferMore, Intent::Navigate),
    step(Button::Next, Intent::Navigate),
    step(Button::Confirm, Intent::ListOffer),
];

/// Put up at most this many offers on one visit to the market (one per free slot; this only
/// stops a loop).
const LISTINGS_PER_VISIT: u32 = 12;
/// How long the most the game takes of an item in one offer is remembered (see
/// `Brain::offer_caps`): it can grow with the shop.
const OFFER_CAP_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// Give up on a new offer that isn't confirmed this long after its slot was tapped.
const LISTING_MAX: Duration = Duration::from_secs(3 * 60);
/// The item picker that last showed nothing worth listing is opened again only once this
/// many items per collected craft may have come into stock since (a craft can turn out two;
/// quest loot, a reward or a gift, any number of items, opens it again at once)...
const STOCK_PER_COLLECT: u64 = 2;
/// A tap on a finished craft is judged by the "Ready" labels after it (see [`CollectTry`]): one
/// fewer is a collect; as many is the game saying no. (Live, v0.4.2: "Your inventory is full."
/// on every tap, ~3 a second for as long as nothing sold, while the customers waited, each
/// logged as "Collected a finished craft".) The labels are counted on the shop views from
/// `COLLECT_SETTLE` after the tap (its slot has gone by then), and the tap judged on the first
/// one from `COLLECT_JUDGE` (maybe only after a sale or a trip into the crafting menu; given up
/// unjudged after `COLLECT_JUDGE_MAX`). Only one tap is judged at a time; the labels before it
/// are the most seen over `COLLECT_SETTLE`.
const COLLECT_SETTLE: Duration = Duration::from_millis(1000);
const COLLECT_JUDGE: Duration = Duration::from_millis(1500);
const COLLECT_JUDGE_MAX: Duration = Duration::from_secs(60);
/// This many taps the game said no to this close together: the inventory is full...
const COLLECT_REFUSED: usize = 3;
const COLLECT_BURST_WITHIN: Duration = Duration::from_secs(60);
/// ...(or, whatever the labels read, this many taps at all: a shop full of finished crafts
/// is a handful, each judged before the next)...
const COLLECT_BURST: usize = 16;
/// ...then leave finished crafts alone this long (or until a sale makes room) and serve.
const COLLECT_PAUSE: Duration = Duration::from_secs(3 * 60);
/// The player is told the inventory is full (see [`Brain::needs_player`]) until this long
/// after the last refused tap or pause.
const INVENTORY_FULL_TOLD_FOR: Duration = Duration::from_secs(6 * 60);
/// A finished furniture upgrade's "COMPLETE" tapped this often this close together hasn't
/// finished: the game says no in floating text (live, v0.4.2: "Not enough space to upgrade.
/// Please move the furniture and try again.", then design mode, left, every 1.5 s). Only the
/// player can make room: leave it alone a while.
const COMPLETE_TRIES: usize = 3;
const COMPLETE_TRIES_WITHIN: Duration = Duration::from_secs(5 * 60);
/// ...or this many taps on any "COMPLETE" at all, wherever it showed (a tap can take the camera
/// to it, so the same one may show somewhere else each time): all are left alone.
const COMPLETE_TRIES_ANYWHERE: usize = 6;
const COMPLETE_HOLD: Duration = Duration::from_secs(30 * 60);
/// A "COMPLETE" left alone is gone (the player made room and finished it) once no shop view
/// has shown one for this long. Meanwhile no new furniture upgrade is started: the game only
/// answers "... is ready to upgrade. Finish it before starting a new one." Each time it was
/// only out of view (tried again with no "UPGRADE FINISHED!" since), the wait doubles, up to
/// [`COMPLETE_HOLD`] (live, v0.5.0 dev: tried again every 2 to 5 min while the camera stayed
/// on the counter, three taps into design mode and out each time).
const COMPLETE_GONE_AFTER: Duration = Duration::from_secs(2 * 60);
/// ...or, whatever the stock, once this long has passed (a card that didn't read, one out of
/// view: something the bot couldn't count).
const NOTHING_SPARE_FOR: Duration = Duration::from_secs(2 * 60 * 60);

/// The item picker's last look found nothing worth a trade slot (see [`Brain::list_offer`]):
/// it isn't opened again (every visit to the market did, only to close it) until more may be
/// in stock than [`NothingSpare::need`] short of it, the market settings changed, or
/// [`NOTHING_SPARE_FOR`] passed.
#[derive(Clone, Copy, Debug)]
struct NothingSpare {
    at: Instant,
    /// Items that must come into stock before any stack could be worth listing.
    need: u64,
    /// [`Brain::stock_in`] at the look.
    stock_in: u64,
    /// The settings it was judged by: kept, minimum listing value, markup.
    judged: (u32, u64, u16),
    /// Its skip has been logged.
    told: bool,
}

/// A tap on a finished craft, sent at `sent` while the shop showed `before` "Ready" labels (the
/// most of its last views): judged by the most its views show from [`COLLECT_SETTLE`] on
/// (`after`), fewer meaning it was collected. Counting every label, not the one tapped: the
/// slots move up as one goes (and the camera and the pulsing label move the one found).
#[derive(Clone, Copy, Debug)]
struct CollectTry {
    sent: Instant,
    before: u32,
    after: Option<u32>,
}

/// After an arrow press, wait this long for the number to change before pressing again; one
/// that hasn't changed by then did nothing (the end of its range).
const ARROW_WAIT: Duration = Duration::from_millis(1500);
/// The number on a new offer's step counts only once every look has read the same for this
/// long: one caught mid-change (the arrows are judged look by look: see
/// [`Brain::judges_by_number`]) would be taken for the price set, or for the press having had
/// its effect and pressed past the limit. (Live, the new number showed within 75 ms of the
/// press, and the next press then waited out the gap between clicks: this fits in it.)
const NUMBER_STILL: Duration = Duration::from_millis(60);
/// After a tap that leads to a new offer's next screen, that screen is waited for this long
/// (measured live: there within 260 ms, 208 times). Between two steps the dialog shows without
/// its Next and arrows for some 130 ms: taken for a dialog to close, 65 offers in a row were
/// closed right after a Next, 3 s each, twelve a visit, and none listed.
const OFFER_SCREEN_WAIT: Duration = Duration::from_secs(1);
/// A summary whose rows haven't all read for this long (not just mid-slide) is closed.
const SUMMARY_READ_MAX: Duration = Duration::from_secs(6);
/// Arrow presses on one offer, at most.
const ARROW_PRESSES_MAX: u32 = 60;
/// The game's tax on an offer up for 12 hours: what comes in is the price less this %.
const OFFER_TAX_PCT: u64 = 10;
const OFFER_HOURS: u64 = 12;
/// Look at the price of another trade slot this often (the dialog shows it; nothing is spent
/// unless it is within the limits).
const SLOT_EVERY: Duration = Duration::from_secs(2 * 60 * 60);
/// A look at a trade slot's price: the dialog counts as the bot's own this long after its "+".
const SLOT_TRIP_MAX: Duration = Duration::from_secs(30);

/// A new market offer under way (see [`Brain::list_offer`]).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Listing {
    since: Instant,
    /// The card picked: how many the shop had, and the item's value.
    pick: Option<(u64, u64)>,
    /// How many the shop has: the smaller of the card's count and the quantity step's "In
    /// Inventory" (set with the quantity).
    have: Option<u64>,
    /// The quantity and gold price settled on (each when its step's Next was pressed).
    qty: Option<u64>,
    price: Option<u64>,
    /// "⏭" was pressed on the quantity step.
    maxed: bool,
    /// When the summary first showed with a row that didn't read.
    unread: Option<Instant>,
    /// The last arrow press, and presses so far.
    press: Option<ArrowPress>,
    presses: u32,
    /// The last tap meant to lead to its next screen, until that shows.
    leaving: Option<Leaving>,
}

/// Which screen of a new offer shows (the step, the picker's cards, its equipment tab, Create
/// Offer); all unset on any other.
type OfferScreen = (Option<OfferStep>, bool, bool, bool);

fn offer_screen(r: &Reading) -> OfferScreen {
    (
        r.offer.map(|f| f.step),
        !r.offer_cards.is_empty(),
        r.button(Button::OfferEquipment).is_some(),
        r.button(Button::CreateOffer).is_some(),
    )
}

/// A tap meant to lead from one of a new offer's screens to the next.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Leaving {
    from: OfferScreen,
    at: (u32, u32),
    /// When it was sent ([`Brain::clicked`]).
    sent: Option<Instant>,
}

impl Leaving {
    fn new(from: OfferScreen, at: (u32, u32)) -> Self {
        Self {
            from,
            at,
            sent: None,
        }
    }
}

/// An arrow pressed on the new offer's dialog.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ArrowPress {
    /// Where, and the number showing when it was decided on.
    at: (u32, u32),
    before: Option<u64>,
    /// When it was decided on, and when it was sent ([`Brain::clicked`]): that can be well
    /// after (the gap between clicks, waiting for a still mouse in Background mode).
    decided: Instant,
    sent: Option<Instant>,
}

impl Listing {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            pick: None,
            have: None,
            qty: None,
            price: None,
            maxed: false,
            unread: None,
            press: None,
            presses: 0,
            leaving: None,
        }
    }

    /// The number showing is `v`: has the last arrow press had its effect (or its time)? And
    /// did it do nothing at all (the end of the number's range)? Its time, [`ARROW_WAIT`],
    /// runs from when the press was sent, not decided on: a press sent late only looked like
    /// one that did nothing.
    fn settled(&self, v: u64, now: Instant) -> (bool, bool) {
        match self.press {
            None => (true, false),
            Some(p) => {
                let from = p.sent.unwrap_or(p.decided);
                let waited = now.saturating_duration_since(from) >= ARROW_WAIT;
                let same = p.before == Some(v);
                (!same || waited, same && waited)
            }
        }
    }
}

/// `a` is `b` give or take 1% (and a gold or two of rounding).
fn about(a: u64, b: u64) -> bool {
    a.abs_diff(b) <= b / 100 + 2
}

/// From the city: open the quest list, pick an ordinary area, send the party the game picks.
/// (The list is then closed like any other menu.)
const START_QUEST: &[Step] = &[
    step(Button::Quest, Intent::Navigate),
    step(Button::QuestArea, Intent::Navigate),
    step(Button::Explore, Intent::QuestStart),
];

/// Open Goals, claim every finished task, close it.
const CHECK_GOALS: &[Step] = &[
    step(Button::Goals, Intent::Navigate),
    Step {
        button: Button::ClaimReward,
        intent: Intent::Claim,
        optional: true,
        repeat: true,
        settle: Duration::ZERO,
    },
    step(Button::Close, Intent::Close),
];

// ---- Building: furniture upgrades and shop expansions (see `Brain::build`) ----

/// Look into expanding the shop this often (an expansion takes most of a day).
const EXPAND_EVERY: Duration = Duration::from_secs(2 * 60 * 60);
/// A look for something to build gives up after this long.
const BUILD_TRIP_MAX: Duration = Duration::from_secs(2 * 60);
/// After the tap on a "+" plot, its "Expand Shop" dialog is waited for this long. (Live, all 4
/// looks that tapped a plot left Edit Shop 90 to 359 ms after the tap, the price never read, and
/// the next look came 2 hours later.)
const EXPAND_DIALOG_WAIT: Duration = Duration::from_secs(1);
/// Taps on the shop floor to find a piece of furniture, and the wait after each for its bar.
const PROBES_MAX: u32 = 6;
const PROBE_WAIT: Duration = Duration::from_millis(1500);
/// After the upgrade dialog's arrow is pressed, the next piece shows within this long.
const UPGRADE_PAGE_WAIT: Duration = Duration::from_millis(1500);
/// Pieces looked at in one upgrade dialog (its arrow goes round the pieces of one kind). A
/// look ends sooner once the arrow shows a piece it already showed (see [`Brain::build`]).
const UPGRADE_LOOKS_MAX: u32 = 30;
/// Where furniture usually stands in the shop view, as fractions of the window (the walls'
/// shelves, tables and trunks, away from the HUD), tried after spots that worked before.
const PROBE_SPOTS: [(f32, f32); 8] = [
    (0.41, 0.33),
    (0.68, 0.59),
    (0.62, 0.57),
    (0.27, 0.39),
    (0.50, 0.25),
    (0.33, 0.22),
    (0.80, 0.45),
    (0.56, 0.42),
];

/// Into Edit Shop and onto an expansion plot (its dialog then shows the price; see
/// [`Brain::build`]).
const EXPAND_SHOP: &[Step] = &[
    step(Button::Design, Intent::Navigate),
    step(Button::EditShop, Intent::Navigate),
    step(Button::ExpandPlot, Intent::Navigate),
];

/// A look for something to build under way.
#[derive(Clone, Copy, Debug)]
struct BuildTrip {
    /// Expanding the shop (else upgrading furniture).
    expand: bool,
    since: Instant,
    /// Upgrade: taps on the shop floor so far, and the last one (where and when).
    probes: u32,
    probe: Option<((u32, u32), Instant)>,
    /// Pieces looked at in the upgrade dialog.
    looked: u32,
    /// The dialog's arrow pressed for the next piece (see [`Paging`]).
    paging: Option<Paging>,
    /// Expand: when the tap on the plot was sent ([`Brain::clicked`]).
    plot: Option<Instant>,
}

/// A paying click decided on (upgrade, expansion or trade slot), until it is sent: what to put
/// back if it never is, so the dialog still open stays the bot's own (see
/// [`Brain::click_failed`]).
#[derive(Clone, Copy, Debug)]
struct Unpaid {
    /// Looks for one of these again...
    timer: Timer,
    /// ...from this moment, should the dialog be gone by then.
    at: Instant,
    build: Option<BuildTrip>,
    slot_trip: Option<Instant>,
}

/// The upgrade dialog's arrow, decided on while it showed the piece `from` (kind and price).
/// That piece counts as looked at once the press is sent ([`Brain::clicked`]); the next
/// piece is judged only once the dialog shows another, or after [`UPGRADE_PAGE_WAIT`]
/// (identical pieces page by without the screen changing).
#[derive(Clone, Copy, Debug)]
struct Paging {
    from: (Furniture, Option<u64>),
    at: (u32, u32),
    sent: Option<Instant>,
}

/// A build the brain decided to pay for: what, its price, and the gold it saw on hand. The
/// main loop checks it again right before the press (see [`Brain::spending`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spend {
    pub task: BuildTask,
    pub price: u64,
    pub gold: u64,
}

/// The gold counter as far as building trusts it: a reading counts once the one before it
/// agrees (within [`GOLD_AGREE_PCT`]), so a misread digit ("2.98M" read as "29.8M") on one
/// frame is never spent from.
#[derive(Clone, Copy, Debug, Default)]
struct GoldWatch {
    last: Option<u64>,
    sure: Option<u64>,
}

const GOLD_AGREE_PCT: u64 = 5;

/// Readings `a` and `b` of the gold counter agree.
pub fn gold_agrees(a: u64, b: u64) -> bool {
    a.abs_diff(b) <= a.max(b) * GOLD_AGREE_PCT / 100
}

impl GoldWatch {
    fn see(&mut self, gold: Option<u64>) {
        let Some(g) = gold else {
            return;
        };
        if self.last.is_some_and(|l| gold_agrees(l, g)) {
            self.sure = Some(g);
        }
        self.last = Some(g);
    }
}

/// The brain's "not before" timers (and when the market was last visited).
#[derive(Clone, Copy, Debug)]
enum Timer {
    Craft,
    /// The next look at what is new in the crafting menu (`craft_peek_next`).
    Peek,
    Goals,
    City,
    Quest,
    Market,
    Upgrade,
    Expand,
    Slot,
    Requests,
}

impl Timer {
    /// Its round begins with a click on the shop's bottom bar (see [`Button::on_bar`]).
    fn on_bar(self) -> bool {
        matches!(
            self,
            Timer::Craft | Timer::Peek | Timer::Goals | Timer::City | Timer::Expand
        )
    }
}

/// A click decided on, and the close button (X) showing when it was: once the game reacts,
/// the screen after it tells whether it got its thing done (see [`Brain::judge`]).
#[derive(Clone, Copy, Debug)]
struct Try {
    at: (u32, u32),
    intent: Intent,
    close: Option<(u32, u32)>,
    /// When the screen after it was first looked at.
    since: Option<Instant>,
    /// (A Sell or Accept:) the customer's dialog has been seen gone since.
    gone: bool,
    /// (A Sell or Accept:) when the card over the counter last changed since (the screen still
    /// moving): no second press until it has held still (see [`SALE_RETRY_AFTER`]).
    moved: Option<Instant>,
    /// (A Sell:) the customer's dialog has shown without Sell since (see [`UNSOLD_FOR`]).
    unsold: Option<Instant>,
    /// Gold showing when it was decided on: more since means a sale went through (the next
    /// customer's dialog can take the place of the last one's with nothing in between).
    gold: Option<u64>,
    /// The price buttons (Surcharge, Discount) were greyed out when it was decided on: lit ones
    /// since belong to the next customer.
    priced: bool,
    /// Gold it brings from the market, as read when it was decided on (a finished trade's
    /// amount, a request's Gold Gain).
    market_gold: Option<u64>,
    /// The build it pays for (an `Upgrade`, `Expand` or `BuySlot` click): its gold counts as
    /// spent once it went through.
    spend: Option<Spend>,
    /// The city's Shop, back to the shop (see [`SHOP_RETRY`]).
    to_shop: bool,
}

impl Try {
    /// A Sell that went through though a customer's dialog still shows: the gold went up, or
    /// the price buttons, greyed out on the customer sold to, are lit again (the next one's).
    fn paid(&self, r: &Reading) -> bool {
        let lit = r.button(Button::Surcharge).is_some() || r.button(Button::Discount).is_some();
        self.intent == Intent::Sell
            && (matches!((self.gold, r.gold), (Some(a), Some(b)) if b > a) || (self.priced && lit))
    }
}

/// Whether the card over the counter changed from `a` to `b` (or came, or went).
fn card_changed(a: Option<&vision::CardCrop>, b: Option<&vision::CardCrop>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => vision::other_card(a, b),
        _ => a.is_some() != b.is_some(),
    }
}

/// A customer being turned away, until they are seen gone: the shop shows, or the next
/// customer's dialog in place of theirs. The game reacting to Refuse doesn't say so (it may be
/// the screen moving), and its warning seldom comes: live, 4 of 162 refusals, while 47 went
/// straight to the next dialog.
struct Refusal {
    /// Their card over the counter (a gift's doesn't read: see [`Reading::sale_card`]).
    card: Option<vision::CardCrop>,
    gift: bool,
    /// The card on the last look, settled or not: another one counts once it holds still.
    last: Option<vision::CardCrop>,
    /// It did: the next customer's dialog shows.
    replaced: bool,
    /// Refuse was pressed (not held back), and Yes on its warning.
    sent: bool,
    confirmed: bool,
}

impl Refusal {
    fn new(r: &Reading) -> Self {
        Self {
            card: r.sale_card.clone(),
            gift: r.button(Button::Accept).is_some(),
            last: r.sale_card.clone(),
            replaced: false,
            sent: false,
            confirmed: false,
        }
    }

    /// The dialog on `r` shows another card than theirs (it may still be moving).
    fn other_card(&self, r: &Reading) -> bool {
        card_changed(self.card.as_ref(), r.sale_card.as_ref())
            && (self.card.is_some() == r.sale_card.is_some()
                || self.gift != r.button(Button::Accept).is_some())
    }

    /// Every screen read. (Telling two cards apart takes a while: done here, while the next
    /// dialog still opens and can't be pressed, it holds up no Sell.)
    fn look(&mut self, r: &Reading) {
        let last = std::mem::replace(&mut self.last, r.sale_card.clone());
        self.replaced = self.replaced
            || (r.selling()
                && !card_changed(last.as_ref(), r.sale_card.as_ref())
                && self.other_card(r));
    }

    /// They are gone.
    fn over(&self, r: &Reading) -> bool {
        r.shop || (r.selling() && (self.confirmed || self.replaced))
    }
}

fn near(a: (u32, u32), b: (u32, u32)) -> bool {
    a.0.abs_diff(b.0) < 25 && a.1.abs_diff(b.1) < 25
}

/// A kind of furniture as the activity log names it.
fn kind_name(k: Furniture) -> &'static str {
    match k {
        Furniture::Rack => "a display",
        Furniture::Storage => "a trunk",
        Furniture::Bin => "a resource bin",
    }
}

/// The decision maker. Holds just enough memory to avoid hammering one spot and to
/// walk multi-screen errands.
pub struct Brain {
    settings: Settings,
    known: Box<dyn Fn(Button) -> bool + Send>,
    recent: Vec<((u32, u32), Instant)>,
    errand: Option<Errand>,
    text_since: Option<Instant>,
    /// Since when a customer dialog without Sell has been showing.
    no_sell_since: Option<Instant>,
    /// When the bot last clicked Refuse (its warning may then be confirmed).
    refuse_asked: Option<Instant>,
    /// The customer being turned away, until they are gone.
    refusal: Option<Refusal>,
    /// Where the errand stood before its last click (to retry that step if the click
    /// couldn't be sent).
    errand_undo: Option<usize>,
    /// How long the whole picture has held still (the camera not moving: see
    /// [`Brain::view_still`]).
    view_still: Duration,
    /// ...and it hasn't yet for [`VIEW_STILL_FOR`].
    view_moving: bool,
    /// The bubble last tapped as a customer, and when; and whether that tap counted as a miss
    /// already (see [`BUBBLE_ANSWER`]).
    tapped_bubble: Option<((u32, u32), Instant)>,
    bubble_missed: bool,
    /// Bubbles that turned out not to be customers, and until when they are left alone.
    not_customers: Vec<((u32, u32), Instant)>,
    /// Spots a bubble was given up on (no reaction), how many times, and when last.
    dead_bubbles: Vec<((u32, u32), u32, Instant)>,
    /// Kinds of the crafting menu (category, kind) taps on did nothing, for how many looks and
    /// when last: locked (the game greys them out) from [`CRAFT_LOCKED_LOOKS`] on. Not tapped
    /// again for [`CRAFT_LOCKED_FOR`].
    craft_locked: Vec<((usize, usize), u32, Instant)>,
    /// Kinds that have read as selected this session: never locked.
    craft_shown: Vec<(usize, usize)>,
    /// The last tap to read on did nothing (see [`READ_RETRY`]).
    read_missed: bool,
    /// When a press on Craft last did nothing: pressed again at once, but not twice within
    /// [`CRAFT_RETRY`]. (Live, runs 20 to 26: 2 of 597 presses did nothing, the others answered
    /// within 306 ms; the menu was then waited for, the next press 15 s after.)
    craft_missed: Option<Instant>,
    /// Bubbles tapped as customers lately, and how many taps in a row the game didn't react to.
    bubble_misses: Vec<((u32, u32), u32, Instant)>,
    /// Since when nothing on screen has been recognized.
    unknown_since: Option<Instant>,
    /// Not before this, press Retry on the game's Steam error again.
    retry_next: Option<Instant>,
    /// Not before this, open the crafting menu again.
    craft_next: Option<Instant>,
    /// When the menu may next be opened just to clear the red "!" on Craft.
    craft_peek_next: Option<Instant>,
    last_market: Option<Instant>,
    /// Not before this: go to the city, start a quest, look in Goals, put up an offer.
    city_next: Option<Instant>,
    quest_next: Option<Instant>,
    goals_next: Option<Instant>,
    offer_next: Option<Instant>,
    /// The timer the last decision moved on, and its value before (see [`Brain::held`]).
    armed: Option<(Timer, Option<Instant>)>,
    /// The last click decided on, until the game reacts to it.
    decided: Option<Try>,
    /// A click meant to get something done that the game reacted to, until the screen after
    /// it shows whether it did.
    attempt: Option<Try>,
    /// Such clicks that did, in order: for the bot loop to count ([`Brain::take_done`]; a sale
    /// and a collect can both show on one shop view).
    done: VecDeque<Intent>,
    /// Lines for the bot loop to log ([`Brain::take_notes`]).
    notes: Vec<String>,
    /// Such a click that opened a popup instead: where, what for, when.
    refused: Option<((u32, u32), Intent, Instant)>,
    /// Spots that only ever open such a popup, left alone for [`BLOCKED_FOR`].
    blocked: Vec<((u32, u32), Instant)>,
    /// The customer whose dialog is open can't be sold to (the game said no to the sale, or
    /// it keeps not happening): turn them away. Cleared once they are gone.
    unsellable: bool,
    /// Sell or Accept presses the game reacted to since the shop last showed.
    sale_tries: u32,
    /// When the first of them had failed (see [`SALE_TRIES_FOR`]).
    sale_missed: Option<Instant>,
    /// The card over the counter when the last Sell was decided on (see
    /// [`Reading::sale_card`]).
    sell_card: Option<vision::CardCrop>,
    /// The card the screen showed last time it was judged (see [`Brain::judge`]): a card
    /// that changed counts once it shows the same twice running (not while it moves).
    card_last: Option<vision::CardCrop>,
    /// Surcharge or Discount didn't change the open dialog's price once: it is pressed again
    /// (see [`PRICE_RETRY_AFTER`]).
    price_missed: bool,
    /// ...nor the second time: just Sell.
    plain_price: bool,
    /// Refuse did nothing at all on the open dialog and is pressed again without waiting for
    /// its spot to cool, once (see [`Brain::no_reaction`]).
    refuse_missed: bool,
    /// Building (see [`Brain::build`]): the look under way, not before these, spots on the
    /// shop floor that opened a piece of furniture (and its kind), the build the last click
    /// is to pay for, the gold it then did spend ([`Brain::take_spent`]), and the gold on hand.
    build: Option<BuildTrip>,
    unpaid: Option<Unpaid>,
    upgrade_next: Option<Instant>,
    expand_next: Option<Instant>,
    furniture_at: Vec<((u32, u32), Furniture)>,
    /// The pieces the upgrade dialog showed on this look (kind and price), to stop once its
    /// arrow comes back round to one of them.
    upgrade_seen: Vec<(Furniture, Option<u64>)>,
    /// When a customer was last seen (waiting in the shop, or at the counter's sell dialog),
    /// or the counter last brought back into view ([`RECENTER`]); moved on by the time spent
    /// away from the shop view since (see [`Brain::shop_view`]), so only time spent looking at
    /// the shop counts.
    customer_seen: Option<Instant>,
    /// How long the shop may show no customer before the counter is brought back into view:
    /// [`COUNTER_LOST_AFTER`], doubled (up to [`COUNTER_LOST_MAX`]) by every re-centring that
    /// no customer has followed yet.
    counter_lost_after: Duration,
    /// When the shop view was last decided on.
    shop_last: Option<Instant>,
    /// A tap may just have moved the camera (onto a "COMPLETE"): bring the counter back the
    /// next time the shop shows no customer.
    recenter_soon: bool,
    /// The shop shows the game's own camera (back from the city, a restarted game): on a big
    /// HUD the counter sat under the crafting bar. Brought back once no customer is left to
    /// serve, whatever bubbles show (live, a bubble that was no customer kept it from
    /// happening for five minutes).
    camera_reset: bool,
    /// Re-centrings in a row that gave up half way (a screen of it never showed): each is
    /// tried again at once, up to [`RECENTER_RETRIES`].
    recenter_fails: u32,
    /// When a customer last showed, and since when they have been showing steadily (see
    /// [`STEADY_FOR`]); moved on by time spent away like `customer_seen`.
    last_customer: Option<Instant>,
    steady_since: Option<Instant>,
    /// The paced round of checks under way, and clicks of finished ones for the bot loop to
    /// forgive (see [`Round`]).
    round: Option<Round>,
    excused: u32,
    /// A look for furniture started: for the bot loop to remember across sessions
    /// ([`Brain::take_upgrade_look`]).
    upgrade_look: bool,
    /// The notes since last asked include one worth a picture (the bot gave up on something;
    /// not a routine "nothing to do"): see [`Brain::take_picture`].
    picture: bool,
    spending: Option<Spend>,
    spent: Option<u64>,
    gold: GoldWatch,
    /// Market: the new offer under way (and as it was before the last click, to put back if
    /// that click is held back or not sent), offers still to put up this visit, and a look at
    /// the price of another trade slot (when it started; not before `slot_next` again).
    listing: Option<Listing>,
    /// Confirm pressed on a new offer: its dialog closes by itself.
    offer_sent: Option<Leaving>,
    /// Items (by value) the game took fewer of in one offer than the shop could spare: the
    /// most the quantity step allowed, and when that was learned. The picker counts no more
    /// than that, so a stack that can't bring the minimum listing value in one offer isn't
    /// picked again (and again) over one that can. Forgotten after [`OFFER_CAP_FOR`].
    offer_caps: Vec<(u64, u64, Instant)>,
    listing_undo: Option<Option<Listing>>,
    /// The number on the new offer's step, and since when every look has read it (see
    /// [`NUMBER_STILL`]).
    offer_number: Option<((OfferStep, u64), Instant)>,
    /// The new offer's screen, and since when every look has shown it.
    offer_on: Option<(OfferScreen, Instant)>,
    listings_left: u32,
    /// The item picker's last look found nothing worth listing (see [`NothingSpare`]), and
    /// items that may have come into stock so far (by [`STOCK_PER_COLLECT`]).
    nothing_spare: Option<NothingSpare>,
    stock_in: u64,
    /// Recent taps on finished crafts, those the game said no to, since when they're left
    /// alone for the inventory being full (see [`COLLECT_REFUSED`]), and the last sign of it
    /// (a pause or a tap said no to, for the player: see [`INVENTORY_FULL_TOLD_FOR`]).
    collect_taps: Vec<Instant>,
    collect_refused: Vec<Instant>,
    collect_paused: Option<Instant>,
    full_since: Option<Instant>,
    /// The tap on a finished craft still to be judged, and the "Ready" labels the last shop
    /// views counted (when; see [`CollectTry`]).
    collect_try: Option<CollectTry>,
    ready_seen: Vec<(Instant, u32)>,
    /// Recent taps on finished furniture upgrades' "COMPLETE" and those left alone (where,
    /// when; see [`COMPLETE_TRIES`]), and when a shop view last showed one.
    complete_taps: Vec<((u32, u32), Instant)>,
    complete_held: Vec<((u32, u32), Instant)>,
    /// Every recent "COMPLETE" tap, wherever (see [`COMPLETE_TRIES_ANYWHERE`]); a spot left
    /// alone keeps its taps here.
    complete_any: Vec<Instant>,
    complete_held_all: Option<Instant>,
    complete_seen: Option<Instant>,
    /// How many times a "COMPLETE" left alone was tried again for not showing, with no
    /// "UPGRADE FINISHED!" since (each doubles the wait: see [`Brain::see_completes`]).
    complete_retried: u32,
    /// Where the "COMPLETE" tap just decided on goes (counted once sent).
    complete_at: Option<(u32, u32)>,
    /// When the game last said a finished furniture upgrade must be completed before another
    /// starts (see [`Button::FinishFirstNo`]).
    finish_first: Option<Instant>,
    slot_trip: Option<Instant>,
    slot_next: Option<Instant>,
    /// The market's requests (see [`Brain::in_requests`]): not before this, the look under
    /// way, and the gold a market click just brought in ([`Brain::take_market_gold`]).
    requests_next: Option<Instant>,
    requests: Option<RequestLook>,
    /// An open request whose numbers don't read: first and last seen so (see [`REQUEST_READ_MAX`]).
    request_unread: Option<(Instant, Instant)>,
    market_earned: Option<u64>,
    /// The trip into the crafting menu under way, and what the last look through its
    /// categories found craftable (and when).
    crafting: Option<CraftTrip>,
    recipes: Option<RecipeCache>,
    /// Recipes the game said no to, and when: left out of what a look finds for
    /// [`CRAFT_REFUSED_FOR`].
    craft_refused: Vec<(Recipe, Instant)>,
    /// The free crafting slots the last shop view read, and the count two shop views in a row
    /// agreed on (see [`Brain::start_crafting`]); a Craft press waited a view for that.
    slots_last: Option<u32>,
    slots_agreed: Option<u32>,
    slots_waited: bool,
    /// Trading (see [`Brain::in_offers`]): the prices seen and what was bought (kept in
    /// `trades.json`; changed since last saved), the next look at the market's offers and the
    /// look under way, a buy decided on or sent, and the end of a pause after the game
    /// didn't sell one.
    pub trader: trade::Trader,
    trader_changed: bool,
    trade_next: Option<Instant>,
    trade_look: Option<TradeLook>,
    trade_buy: Option<PendingBuy>,
    /// The buy the click just decided on pays (see [`Brain::buying`]).
    trade_pay: Option<MarketPay>,
    trade_paused: Option<Instant>,
    /// Buys that went through since last asked ([`Brain::take_bought`]).
    bought: Vec<trade::Bought>,
    /// Expired offers put up again on this visit to the market, at most.
    relists_left: u32,
}

/// A look through the market's Offers tab (see [`Brain::in_offers`]): when it started, the
/// cards opened (each click sent: one held back is tried again), and the item open now (how
/// many of it this look bought and the gold they cost; its price went in the
/// [`trade::PriceBook`] when it opened).
#[derive(Clone, Debug)]
struct TradeLook {
    since: Instant,
    opened: Vec<(u32, u32)>,
    asked: Option<(u32, u32)>,
    item: Option<(trade::ItemKey, u64, u64)>,
    unread: Option<Instant>,
}

/// A buy on "Buy From Market": one of `key` for `price` (gold, or gems), decided on with the
/// shop holding `stock` of it, and when the click was sent. It went through once "In
/// Inventory" reads more ([`TRADE_BUY_WAIT`]). Also what it was judged on (the whole offer,
/// the gold and gems on hand, and when, in Unix seconds), to judge it again right before the
/// press ([`Brain::still_buys`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingBuy {
    key: trade::ItemKey,
    price: u64,
    gems: bool,
    stock: u64,
    sent: Option<Instant>,
    offer: trade::Offer,
    gold: u64,
    gems_on_hand: u64,
    at: u64,
}

/// What a market buy pays, checked again on a fresh frame right before the press (see
/// [`Recheck::buying`]): the item (its base value, and how many the shop has), the price on
/// its button, in gold or gems, and the gold or gems on hand when it was decided on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketPay {
    pub value: u64,
    pub stock: u64,
    pub gems: bool,
    pub price: u64,
    pub on_hand: u64,
}

/// A look through the market's requests: when it started, the cards opened so far.
///
/// Cards are known by where they are, which changes: a filled request goes away and the cards
/// after it move up a place, so the next one sits where it was (opened in order, every card
/// opened before it is in a place that didn't move). A card counts as opened only once its
/// click was sent ([`Brain::clicked`]); one held back is tried again.
#[derive(Clone, Debug)]
struct RequestLook {
    since: Instant,
    /// Places of the cards opened (whose requests are still there).
    opened: Vec<(u32, u32)>,
    /// The card the click just decided on is for, and the one whose request is open.
    asked: Option<(u32, u32)>,
    current: Option<(u32, u32)>,
    /// Cards opened in this look, filled or not (at most [`REQUESTS_PER_LOOK`]).
    tries: usize,
}

impl RequestLook {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            opened: Vec::new(),
            asked: None,
            current: None,
            tries: 0,
        }
    }
}

impl Brain {
    /// `known(b)`: whether vision can recognize button `b`. Errands that need a button
    /// vision can't see are never started, so the bot never strands itself in a menu.
    pub fn new(settings: Settings, known: impl Fn(Button) -> bool + Send + 'static) -> Self {
        Self {
            settings,
            known: Box::new(known),
            recent: Vec::new(),
            errand: None,
            text_since: None,
            no_sell_since: None,
            refuse_asked: None,
            refusal: None,
            tapped_bubble: None,
            bubble_missed: false,
            not_customers: Vec::new(),
            dead_bubbles: Vec::new(),
            craft_locked: Vec::new(),
            craft_shown: Vec::new(),
            read_missed: false,
            craft_missed: None,
            bubble_misses: Vec::new(),
            errand_undo: None,
            view_still: Duration::ZERO,
            view_moving: false,
            unknown_since: None,
            retry_next: None,
            craft_next: None,
            craft_peek_next: None,
            last_market: None,
            city_next: None,
            quest_next: None,
            goals_next: None,
            offer_next: None,
            armed: None,
            decided: None,
            attempt: None,
            done: VecDeque::new(),
            notes: Vec::new(),
            refused: None,
            blocked: Vec::new(),
            unsellable: false,
            sale_tries: 0,
            sale_missed: None,
            sell_card: None,
            card_last: None,
            price_missed: false,
            plain_price: false,
            refuse_missed: false,
            build: None,
            unpaid: None,
            upgrade_next: None,
            expand_next: None,
            furniture_at: Vec::new(),
            upgrade_seen: Vec::new(),
            customer_seen: None,
            counter_lost_after: COUNTER_LOST_AFTER,
            shop_last: None,
            recenter_soon: false,
            camera_reset: false,
            recenter_fails: 0,
            last_customer: None,
            steady_since: None,
            round: None,
            excused: 0,
            upgrade_look: false,
            picture: false,
            spending: None,
            spent: None,
            gold: GoldWatch::default(),
            listing: None,
            offer_sent: None,
            offer_caps: Vec::new(),
            listing_undo: None,
            offer_number: None,
            offer_on: None,
            listings_left: LISTINGS_PER_VISIT,
            nothing_spare: None,
            stock_in: 0,
            collect_taps: Vec::new(),
            collect_refused: Vec::new(),
            collect_paused: None,
            full_since: None,
            collect_try: None,
            ready_seen: Vec::new(),
            complete_taps: Vec::new(),
            complete_held: Vec::new(),
            complete_any: Vec::new(),
            complete_held_all: None,
            complete_seen: None,
            complete_retried: 0,
            complete_at: None,
            finish_first: None,
            slot_trip: None,
            slot_next: None,
            requests_next: None,
            requests: None,
            request_unread: None,
            market_earned: None,
            crafting: None,
            recipes: None,
            craft_refused: Vec::new(),
            slots_last: None,
            slots_agreed: None,
            slots_waited: false,
            trader: trade::Trader::default(),
            trader_changed: false,
            trade_next: None,
            trade_look: None,
            trade_buy: None,
            trade_pay: None,
            trade_paused: None,
            bought: Vec::new(),
            relists_left: LISTINGS_PER_VISIT,
        }
    }

    /// Buys that went through since last asked. Taken once.
    pub fn take_bought(&mut self) -> Vec<trade::Bought> {
        std::mem::take(&mut self.bought)
    }

    /// The trading record changed since last asked (to be saved). Taken once.
    pub fn take_trades_changed(&mut self) -> bool {
        std::mem::take(&mut self.trader_changed)
    }

    /// The market buy the click just decided on is to pay for: right before pressing, the
    /// caller checks the settings still allow it and that a fresh frame shows the same price
    /// and about the same gold or gems ([`Recheck::buying`]).
    pub fn buying(&self) -> Option<MarketPay> {
        self.trade_pay
    }

    /// A paying click failed partway: it may have gone through. A market buy's price is charged
    /// to the day's budget anyway (never counted as bought), and trading pauses for
    /// [`TRADE_PAUSE`]: a click that keeps failing would charge it every second. An upgrade,
    /// expansion or trade slot isn't paid for again.
    pub fn pay_maybe_sent(&mut self, now: Instant) {
        self.unpaid = None;
        if let (Some(pay), Some(b)) = (self.trade_pay, self.trade_buy) {
            self.trader
                .ledger
                .charge(pay.price, pay.gems, unix_secs(), b.gold);
            self.trader_changed = true;
            self.trade_paused = Some(now + TRADE_PAUSE);
        }
    }

    /// Would the market buy decided on ([`Brain::buying`]) still be made under `settings`
    /// (the user's, read again right before the press)? Judged again from scratch: trading
    /// and gems still on, every limit, the day's budget and gem cap.
    pub fn still_buys(&self, settings: &Settings) -> Result<(), String> {
        let pay = self.trade_pay.ok_or("no market buy")?;
        let buy = self.trade_buy.ok_or("no market buy")?;
        if !trade::may_pay(settings, pay.gems) {
            return Err("the trading settings changed".into());
        }
        let here = self
            .trade_look
            .as_ref()
            .and_then(|l| l.item)
            .filter(|i| i.0 == buy.key)
            .map_or(0, |i| i.2);
        // (The same offer and balances it was decided on: gold still comes first.)
        match self.trader.judge(
            settings,
            &buy.offer,
            buy.gold,
            buy.gems_on_hand,
            here,
            unix_secs(),
        ) {
            Ok(b) if b.gems == pay.gems && b.price == pay.price => Ok(()),
            Ok(_) => Err("the trading settings changed".into()),
            Err(why) => Err(format!("the trading settings changed: {why}")),
        }
    }

    /// Gold a market click just brought in (a finished trade collected, a request filled), as
    /// read before the click, with [`Brain::take_done`]'s `Collect` / `FillRequest`. Taken once.
    pub fn take_market_gold(&mut self) -> Option<u64> {
        self.market_earned.take()
    }

    /// Gold a furniture upgrade or shop expansion just spent (with [`Brain::take_done`]'s
    /// `Upgrade` / `Expand`). Taken once.
    pub fn take_spent(&mut self) -> Option<u64> {
        self.spent.take()
    }

    /// The build the click just decided on is to pay for (an `Upgrade` or `Expand` click):
    /// right before pressing, the caller checks it still holds (the settings may have changed
    /// while the click waited, see [`Settings::build_wants`]) and that a fresh frame shows the
    /// same price and gold ([`Recheck::spending`]).
    pub fn spending(&self) -> Option<Spend> {
        self.spending
    }

    /// A click the game reacted to that got its thing done (a sale, a collect...), to count;
    /// see [`Intent::finishes`]. Taken once.
    pub fn take_done(&mut self) -> Option<Intent> {
        self.done.pop_front()
    }

    /// What the brain found worth logging since last asked (e.g. a customer it can't sell to).
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// Whether the notes since last asked say the bot gave up on something (a sale, a button,
    /// an offer that didn't read): worth a picture of the screen. A routine "nothing to do"
    /// (nothing spare to list, a trade slot over the limit) isn't. Taken once.
    pub fn take_picture(&mut self) -> bool {
        std::mem::take(&mut self.picture)
    }

    /// Log `note`, and keep a picture of the screen it was given up on.
    fn give_up(&mut self, note: String) {
        self.notes.push(note);
        self.picture = true;
    }

    /// Clicks of paced rounds of checks that just ended back in the shop (see [`Round`]): the
    /// bot loop doesn't count them towards a restart for getting nothing done. Taken once.
    pub fn take_excused(&mut self) -> u32 {
        std::mem::take(&mut self.excused)
    }

    /// Clicks of the paced round of checks still under way, as [`Brain::take_excused`] will
    /// forgive them once it is back in the shop (so its last click, the one back, never tips
    /// the count over first).
    pub fn routine_clicks(&self) -> u32 {
        self.round.map_or(0, |r| r.forgiven())
    }

    /// A look for furniture to upgrade has started (the bot loop remembers when, so the next
    /// session waits out [`Settings::upgrade_every`] too: see [`Memory`]). Taken once.
    pub fn take_upgrade_look(&mut self) -> bool {
        std::mem::take(&mut self.upgrade_look)
    }

    /// The last look for furniture started `ago` (in an earlier session): the next one is due
    /// [`Settings::upgrade_every`] after it, not straight away.
    pub fn upgrade_looked_ago(&mut self, ago: Duration, now: Instant) {
        let wait = self.settings.upgrade_every().saturating_sub(ago);
        self.upgrade_next = Some(now + wait);
    }

    /// Decide by `settings` from now on (the user changed them mid-session). Everything else
    /// carries on: an errand already under way finishes, timers keep running.
    pub fn set_settings(&mut self, settings: Settings) {
        self.settings = settings;
    }

    /// The click just decided on couldn't be sent (the user was busy with the mouse, the
    /// bottom bar still sliding in): an errand repeats that step instead of moving past it, and
    /// one it was to begin hasn't begun. A paying click is decided on afresh, with every check
    /// (one that may have been sent isn't: [`Brain::pay_maybe_sent`]).
    pub fn click_failed(&mut self) {
        self.unstart();
        if let Some(u) = self.unpaid.take() {
            *self.timer(u.timer) = Some(u.at);
            self.build = u.build;
            self.slot_trip = u.slot_trip;
        }
        if let (Some(i), Some(e)) = (self.errand_undo.take(), self.errand.as_mut()) {
            e.next = i;
        }
        if let Some(l) = self.listing_undo.take() {
            self.listing = l;
        }
        self.offer_sent = None;
        self.unask_request();
        self.unpage();
        self.untap();
        // A Craft press not sent: no trip under way.
        if self.crafting.as_ref().is_some_and(|t| !t.in_menu) {
            self.crafting = None;
        }
        self.tapped_bubble = None;
        self.decided = None;
        self.spending = None;
    }

    /// The click on the bottom bar that was to begin a round (crafting, Goals, the city, a look
    /// into expanding) wasn't sent: it is as due as it was before. (Live, 143 of 439 presses on
    /// Craft were dropped for the bar sliding in, and its timer kept: the next came 8 s later, a
    /// dropped look in Goals 10 minutes later. A re-centring goes on from the same step instead,
    /// see [`RECENTER`].)
    fn unstart(&mut self) {
        if let Some((t, before)) = self.armed.take_if(|(t, _)| t.on_bar()) {
            *self.timer(t) = before;
            if self.errand_undo == Some(0) {
                self.errand = None;
            }
            if matches!(t, Timer::Expand) {
                self.build = None;
            }
        }
        // (Nor the "+" in the market, so a trade slot dialog open next isn't the bot's.)
        if let Some((_, before)) = self.armed.take_if(|(t, _)| matches!(t, Timer::Slot)) {
            self.slot_next = before;
            self.slot_trip = None;
        }
    }

    /// The click decided on for `at` was held back (the spot changed, or something costly is
    /// there): don't click there again for a while, and give up the errand that wanted it
    /// rather than walk on through screens that aren't what it expects. A timer that decision
    /// moved on (city trip, Goals, ...) only waits for the spot to cool.
    pub fn held(&mut self, at: (u32, u32), now: Instant) {
        // A crafting card held back for good (something costly at it): leave it alone, and craft
        // the next best recipe instead.
        if self
            .crafting
            .as_ref()
            .is_some_and(|t| t.tapping == Some(at))
        {
            self.blocked.push((at, now));
        }
        self.hold(at, now);
    }

    /// What [`Brain::held`] and [`Brain::held_briefly`] both do.
    fn hold(&mut self, at: (u32, u32), now: Instant) {
        if let Some(l) = self.listing_undo.take() {
            self.listing = l;
        }
        self.offer_sent = None;
        // A request card held back is tried again (once its spot cooled).
        self.unask_request();
        self.unpage();
        // A crafting trip whose Craft press was held back never began; a card held back is
        // left alone while its spot cools.
        if self.crafting.as_ref().is_some_and(|t| !t.in_menu) {
            self.crafting = None;
        }
        if let Some(trip) = self.crafting.as_mut()
            && trip.tapping == Some(at)
        {
            trip.card_held = Some(at);
        }
        self.untap();
        if let Some((t, before)) = self.armed.take() {
            if matches!(t, Timer::Slot) {
                self.slot_trip = None;
            }
            // Not done after all: try again soon (once the spot cooled), not in minutes.
            *self.timer(t) = match t {
                Timer::Market => before,
                _ => Some(now + CLICK_COOLDOWN),
            };
        }
        // Nor was a build paid for. (A trade slot is looked at again on the next visit.)
        if let Some(u) = self.unpaid.take()
            && !matches!(u.timer, Timer::Slot)
        {
            *self.timer(u.timer) = Some(now + CLICK_COOLDOWN);
        }
        self.end_errand();
        self.errand_undo = None;
        self.tapped_bubble = None;
        self.decided = None;
        self.spending = None;
        self.recent.push((at, now));
    }

    /// Like [`Brain::held`], when the target merely moved or got covered for a moment: the spot
    /// is left alone only for [`HELD_COOLDOWN`].
    pub fn held_briefly(&mut self, at: (u32, u32), now: Instant) {
        self.hold(at, now);
        if let Some(last) = self.recent.last_mut() {
            last.1 = now
                .checked_sub(CLICK_COOLDOWN - HELD_COOLDOWN)
                .unwrap_or(now);
        }
    }

    /// Record a click that was sent.
    pub fn clicked(&mut self, at: (u32, u32), now: Instant) {
        self.recent.push((at, now));
        self.unpaid = None;
        // A customer's bubble: its dialog is waited for from when the tap went in.
        if let Some((p, t)) = self.tapped_bubble.as_mut()
            && *p == at
        {
            *t = now;
        }
        match self.decided.filter(|d| d.at == at).map(|d| d.intent) {
            Some(Intent::Refuse) => {
                if let Some(f) = &mut self.refusal {
                    f.sent = true;
                }
                // (A Sell still waited on didn't take: their dialog closing now is no sale.)
                self.attempt = None;
            }
            // Sold to after all: that Refuse did nothing.
            Some(i) if i.sale() => self.refusal = None,
            _ => {}
        }
        // An errand's next step waits from when this one was sent, not decided on: a click
        // waits out its delay first (up to two seconds), which left the camera half a second
        // to settle on the counter after Go back.
        if let Some(i) = self.errand_undo
            && let Some(e) = self.errand.as_mut()
        {
            e.since = e.since.max(now);
            // (Not moved on: the step before was pressed once more.)
            e.again = i == e.next;
            // The plot tapped: the wait for its dialog starts now.
            if e.steps == EXPAND_SHOP
                && e.next == e.steps.len()
                && let Some(trip) = self.build.as_mut()
            {
                trip.plot = Some(now);
            }
        }
        // Only taps actually sent count towards a burst (one held back or failed doesn't), and
        // only they are judged by the "Ready" labels after them.
        if self
            .decided
            .is_some_and(|d| d.at == at && d.intent == Intent::CollectCraft)
        {
            self.collect_taps.push(now);
            let before = self
                .ready_seen
                .iter()
                .filter(|(t, _)| now.saturating_duration_since(*t) < COLLECT_SETTLE)
                .map(|&(_, n)| n)
                .max()
                // (A slow read or click: the shop view the tap was chosen on.)
                .or(self.ready_seen.last().map(|&(_, n)| n));
            self.collect_try = before.map(|before| CollectTry {
                sent: now,
                before,
                after: None,
            });
        }
        if self.complete_at.take() == Some(at) {
            // (Tapping it can take the camera to it, away from the counter. Only once sent:
            // live, 6 taps held back in 6 minutes each led to a re-centring, 3 s.)
            self.recenter_soon = true;
            self.complete_taps.push((at, now));
            self.complete_any.push(now);
        }
        if let Some(round) = self.round.as_mut() {
            round.clicks += 1;
        }
        // A tap on the shop floor, looking for furniture: it may take the camera off the
        // counter, so bring it back once the look is over (unless a customer shows first).
        if self
            .build
            .is_some_and(|t| t.probe.is_some_and(|(p, _)| p == at))
        {
            self.recenter_soon = true;
        }
        // A crafting card: one more craft started (a free slot taken).
        if let Some(trip) = self.crafting.as_mut()
            && trip.tapping == Some(at)
        {
            trip.tapping = None;
            trip.left = trip.left.saturating_sub(1);
            trip.started += 1;
        }
        // The upgrade dialog's arrow: the piece it showed is now looked at.
        if let Some(trip) = self.build.as_mut()
            && let Some(p) = trip.paging.as_mut()
            && p.at == at
            && p.sent.is_none()
        {
            p.sent = Some(now);
            trip.looked += 1;
            self.upgrade_seen.push(p.from);
        }
        // An arrow on the new offer's dialog: its wait for the number starts now.
        if let Some(p) = self.listing.as_mut().and_then(|l| l.press.as_mut())
            && p.at == at
            && p.sent.is_none()
        {
            p.sent = Some(now);
        }
        // ...and a tap that leads to its next screen: the wait for that.
        if let Some(t) = self.listing.as_mut().and_then(|l| l.leaving.as_mut())
            && t.at == at
            && t.sent.is_none()
        {
            t.sent = Some(now);
        }
        if let Some(t) = self.offer_sent.as_mut()
            && t.at == at
            && t.sent.is_none()
        {
            t.sent = Some(now);
        }
        // A card on the market's Offers tab: opened (only now).
        if let Some(look) = self.trade_look.as_mut()
            && look.asked == Some(at)
        {
            look.asked = None;
            look.opened.push(at);
        }
        // A market buy: sent (whether it went through shows in "In Inventory"). Its price is
        // charged to the day's budget now: one that can't be confirmed still counts.
        if let Some(pay) = self.trade_pay.take()
            && let Some(b) = self.trade_buy.as_mut()
            && b.sent.is_none()
        {
            b.sent = Some(now);
            self.trader
                .ledger
                .charge(pay.price, pay.gems, unix_secs(), b.gold);
            self.trader_changed = true;
        }
        // A buyer's request card: opened (only now; one held back is tried again).
        if let Some(look) = self.requests.as_mut()
            && look.asked == Some(at)
        {
            look.asked = None;
            look.opened.push(at);
            look.current = Some(at);
            look.tries += 1;
        }
    }

    /// The click sent at `at` was an arrow on the new offer's dialog. Whether it did anything
    /// shows in the number it changes ([`Listing::settled`] judges that), a change too small
    /// for a look at the whole screen to notice: no visible reaction is nothing to report.
    pub fn judges_by_number(&self, at: (u32, u32)) -> bool {
        self.listing
            .and_then(|l| l.press)
            .is_some_and(|p| p.at == at && p.sent.is_some())
    }

    /// Sell (or Accept) was pressed for nothing once more: is it time to turn the customer away?
    fn sale_failed(&mut self, now: Instant) -> bool {
        self.sale_tries += 1;
        let first = *self.sale_missed.get_or_insert(now);
        let enough =
            self.sale_tries >= SALE_TRIES && now.saturating_duration_since(first) >= SALE_TRIES_FOR;
        enough && !std::mem::replace(&mut self.unsellable, true)
    }

    /// The game didn't react to the click at `at` (within [`REACT_TIMEOUT`]). A customer's
    /// bubble that never reacts (the shopkeeper's own, over the counter) is left alone after
    /// [`DEAD_BUBBLE_AFTER`] such taps in a row, so the bot moves on to the others.
    pub fn no_reaction(&mut self, at: (u32, u32), now: Instant) {
        // Sell or Accept that did nothing at all counts as a try too (live, v0.5.0 dev: a
        // gift's Accept with the inventory full, "Your inventory is full." over the dialog,
        // pressed every 6 s for minutes).
        if self
            .decided
            .is_some_and(|d| d.at == at && matches!(d.intent, Intent::Sell | Intent::Gift))
            && self.sale_failed(now)
        {
            self.give_up(format!(
                "Pressed Sell or Accept {} times and nothing happened (the \
                     inventory may be full); turning the customer away",
                self.sale_tries
            ));
        }
        // Craft pressed, and the menu didn't open: no trip to wait on.
        if self
            .crafting
            .as_ref()
            .is_some_and(|t| !t.in_menu && !t.peek)
            && self
                .decided
                .is_some_and(|d| d.at == at && d.intent == Intent::Navigate)
            && self
                .craft_missed
                .replace(now)
                .is_none_or(|t| now.saturating_duration_since(t) >= CRAFT_RETRY)
        {
            self.crafting = None;
            self.craft_next = None;
            self.recent.retain(|&(q, _)| q != at);
        }
        // A kind of the crafting menu that didn't react: tapped once more (no cooldown), and if
        // that does nothing either it counts as looked at. It may be locked (see
        // `CRAFT_LOCKED_LOOKS`): then it isn't tapped again for a while. One known to work is
        // tapped up to `CRAFT_KNOWN_TRIES` times instead.
        if let Some(trip) = self.crafting.as_mut().filter(|t| t.in_menu)
            && let Some(((_, None), p)) = trip.nav_at
            && p == at
        {
            // (A tab: the view didn't change.)
            trip.view = trip.view_was;
        }
        if let Some(trip) = self.crafting.as_mut().filter(|t| t.in_menu)
            && let Some(((tab, Some(kind)), p)) = trip.nav_at
            && p == at
        {
            trip.nav_at = None;
            self.recent.retain(|&(q, _)| q != at);
            let unknown = trip.view_was.is_none_or(|v| v.0 != tab);
            let again = trip.nav_missed.contains(&(tab, kind));
            let known = self.craft_shown.contains(&(tab, kind));
            // The view is still the one before (not the one asked for: taking that for what
            // shows would forget a lock, and file what shows under it).
            trip.view = trip.view_was;
            if unknown && trip.surveying {
                // Which kind showed didn't read (as a category opens on its first): this one may
                // have been selected already, and a tap on it does nothing. Taken as showing.
                // (Not on the way to a recipe: its card would show, so the tap was ignored. It
                // is tapped again, up to `CRAFT_NAV_TRIES`.)
                trip.view = Some((tab, kind));
                trip.guessed = true;
            } else if again && trip.guessed {
                // It may be the one showing, the guess wrong: no lock, just not this trip.
                trip.skipped = true;
                if !trip.seen.contains(&(tab, kind)) {
                    trip.seen.push((tab, kind));
                }
            } else if again && !unknown && !known {
                if !trip.seen.contains(&(tab, kind)) {
                    trip.seen.push((tab, kind));
                }
                // (At most one look a trip: on the way to a recipe a kind is tapped up to
                // `CRAFT_NAV_TRIES` times, and the third miss counted as a second look.)
                let i = self.craft_locked.iter().position(|l| l.0 == (tab, kind));
                let (looks, counted) = i.map_or((0, false), |i| {
                    let (_, looks, at) = self.craft_locked.swap_remove(i);
                    (looks, at >= trip.since)
                });
                let looks = looks + u32::from(!counted);
                self.craft_locked.push(((tab, kind), looks, now));
                // (Not locked: one the trip couldn't get to.)
                trip.skipped |= looks < CRAFT_LOCKED_LOOKS;
            } else if !again {
                trip.nav_missed.push((tab, kind));
            }
        }
        // A crafting card that didn't react may be tapped again at once if it still shows
        // craftable (live: 5.2 s each time, waiting for its spot to cool). The tap keeps the
        // slot it was counted for ([`Brain::clicked`]): should the craft have started after all,
        // no more cards are tapped than there are free slots (past that, the game offers to buy
        // one with gems).
        if self.crafting.as_ref().is_some_and(|t| t.in_menu)
            && self
                .decided
                .is_some_and(|d| d.at == at && d.intent == Intent::StartCraft)
        {
            self.recent.retain(|&(q, _)| q != at);
        }
        // A Surcharge or Discount that did nothing at all is a price that didn't change, as much
        // as one that passed for a reaction (see `judge`). (Uncounted, it would be pressed over
        // and over, the customer never sold to. Not seen live yet: none of 1,781 presses without a
        // reaction was one of these.)
        if self
            .decided
            .is_some_and(|d| d.at == at && matches!(d.intent, Intent::Surcharge | Intent::Discount))
        {
            self.price_unchanged();
        }
        // A Refuse that did nothing at all is pressed once more at once (live: 5.3 s waiting for
        // its spot to cool; the other 157 presses were answered within 237 ms). Only where the
        // dialog shows no Sell: that press is held back if a customer who can be sold to has
        // taken this one's place (see `Recheck::out_of_stock`).
        if !self.unsellable
            && !self.refuse_missed
            && self
                .decided
                .is_some_and(|d| d.at == at && d.intent == Intent::Refuse)
        {
            self.refuse_missed = true;
            self.recent.retain(|&(q, _)| q != at);
        }
        if self
            .decided
            .is_some_and(|d| d.at == at && d.intent == Intent::Read)
        {
            if !std::mem::replace(&mut self.read_missed, true) {
                self.recent.retain(|&(q, _)| q != at);
            } else if let Some(soon) = now.checked_sub(CLICK_COOLDOWN.saturating_sub(READ_RETRY)) {
                for (p, t) in &mut self.recent {
                    if *p == at {
                        *t = (*t).min(soon);
                    }
                }
            }
        }
        if !self.tapped_bubble.is_some_and(|(p, _)| p == at) || self.bubble_missed {
            return;
        }
        self.bubble_missed = true;
        self.missed_bubble(at, now);
    }

    /// Surcharge or Discount didn't change the price: once more, then sell at the asking price.
    fn price_unchanged(&mut self) {
        self.plain_price = self.price_missed;
        self.price_missed = true;
    }

    /// A tap on the bubble at `at` served no one: after [`DEAD_BUBBLE_AFTER`] such taps in a
    /// row, it is left alone a while. Returns how many that makes.
    fn missed_bubble(&mut self, at: (u32, u32), now: Instant) -> u32 {
        self.bubble_misses
            .retain(|&(_, _, t)| now.saturating_duration_since(t) < DEAD_BUBBLE_WITHIN);
        let misses = match self
            .bubble_misses
            .iter_mut()
            .find(|(p, _, _)| same_bubble(*p, at))
        {
            Some((p, n, t)) => {
                (*p, *n, *t) = (at, *n + 1, now);
                *n
            }
            None => {
                self.bubble_misses.push((at, 1, now));
                1
            }
        };
        if misses >= DEAD_BUBBLE_AFTER {
            self.bubble_misses.retain(|&(p, _, _)| !same_bubble(p, at));
            self.dead_bubbles
                .retain(|&(_, _, t)| now.saturating_duration_since(t) < DEAD_BUBBLE_MEMORY);
            let times = match self
                .dead_bubbles
                .iter_mut()
                .find(|(p, _, _)| same_bubble(*p, at))
            {
                Some((p, n, t)) => {
                    (*p, *n, *t) = (at, *n + 1, now);
                    *n
                }
                None => {
                    self.dead_bubbles.push((at, 1, now));
                    1
                }
            };
            let alone = NOT_A_CUSTOMER_FOR
                .saturating_mul(1 << (times - 1).min(8))
                .min(DEAD_BUBBLE_MAX);
            self.not_customers.push((at, now + alone));
            self.notes.push(format!(
                "A bubble at {},{} didn't react to {misses} taps; leaving it alone for {} min",
                at.0,
                at.1,
                alone.as_secs() / 60
            ));
        }
        misses
    }

    /// The click at `at` taps the crafting menu's tabs or kinds (with the menu open): whether the
    /// game took it shows in its cards (see [`Thumb::cards_changed`]).
    pub fn judges_by_cards(&self, at: (u32, u32)) -> bool {
        self.crafting.as_ref().is_some_and(|t| t.in_menu)
            && self
                .decided
                .is_some_and(|d| d.at == at && d.intent == Intent::Navigate)
    }

    /// The click at `at` taps a kind of the crafting menu a second time, the first tap having
    /// done nothing: nothing again locks it (see [`Brain::no_reaction`]), unless it is known to
    /// work.
    pub fn retries_kind(&self, at: (u32, u32)) -> bool {
        !self.knows_kind(at)
            && self.crafting.as_ref().is_some_and(|t| {
                t.in_menu
                    && t.nav_at.is_some_and(|((tab, kind), p)| {
                        p == at && kind.is_some_and(|k| t.nav_missed.contains(&(tab, k)))
                    })
            })
    }

    /// The click at `at` taps a kind of the crafting menu that has shown this session: it works,
    /// so a tap on it that does nothing was ignored (live: one in five on the seventh kind, often
    /// a few in a row, against 4 in some 1,000 on the others).
    pub fn knows_kind(&self, at: (u32, u32)) -> bool {
        self.crafting.as_ref().is_some_and(|t| {
            t.in_menu
                && t.nav_at.is_some_and(|((tab, kind), p)| {
                    p == at && kind.is_some_and(|k| self.craft_shown.contains(&(tab, k)))
                })
        })
    }

    /// The game reacted to the click at `at`: the same spot may be clicked again straight
    /// away (e.g. Sell for the next customer, the next line of a dialog). A click meant to get
    /// something done is judged by the next screen ([`Brain::decide`]).
    pub fn reacted(&mut self, at: (u32, u32)) {
        let decided = self.decided.take().filter(|d| d.at == at);
        let sent = self.recent.iter().rev().find(|(p, _)| *p == at);
        let sent = sent.map_or_else(Instant::now, |&(_, t)| t);
        if decided.is_some_and(|d| d.to_shop) {
            // (Its spot cools for [`SHOP_RETRY`] from the press.)
            for (_, t) in self.recent.iter_mut().filter(|(p, _)| *p == at) {
                *t = t.checked_sub(CLICK_COOLDOWN - SHOP_RETRY).unwrap_or(*t);
            }
        } else {
            self.recent.retain(|&(p, _)| p != at);
        }
        let Some(d) = decided else {
            return;
        };
        if d.intent == Intent::Read {
            self.read_missed = false;
        }
        // What may bring items into stock (see `NothingSpare`). A finished trade that isn't
        // known to pay gold may be an offer that didn't sell, its items back: any number.
        // Quest loot, a reward or a gift is any number of items (a quest brings back a
        // handful): the picker may find something to list again.
        // (A collect only once it is known to have gone through: see `judge_collect`.)
        match d.intent {
            Intent::QuestCollect | Intent::Claim | Intent::Gift => self.nothing_spare = None,
            Intent::Collect if d.market_gold.is_none() => self.nothing_spare = None,
            _ => {}
        }
        if matches!(d.intent, Intent::Sell | Intent::Gift) && self.sale_failed(sent) {
            self.give_up(format!(
                "Pressed Sell {} times and the customer is still there; turning them away",
                self.sale_tries
            ));
        }
        if d.intent == Intent::Refuse {
            // The next customer's dialog, straight in this one's place, gets its own time.
            self.no_sell_since = None;
            self.refuse_missed = false;
        }
        if d.intent == Intent::ConfirmRefuse {
            // That customer is leaving; the next one (whose dialog may open straight away,
            // without the shop showing in between) starts afresh.
            self.next_customer();
            if let Some(f) = &mut self.refusal {
                f.confirmed = true;
            }
        }
        // (The tap on it taken, the kind it was for shows: no guess.)
        if d.intent == Intent::Navigate
            && let Some(trip) = self.crafting.as_mut()
        {
            trip.guessed = false;
        }
        // Another tab or kind of the crafting menu shows: the card held back is gone, the one in
        // its place needn't cool. (Live: the best recipe of the next view was often there, and
        // waited 0.65 s for nothing.)
        if d.intent == Intent::Navigate
            && let Some(card) = self.crafting.as_mut().and_then(|t| t.card_held.take())
        {
            self.recent.retain(|&(p, _)| p != card);
        }
        // (A Refuse is judged by the next customer's dialog: see `Refusal`.)
        if d.intent.finishes() && d.intent != Intent::Refuse {
            self.attempt = Some(d);
        }
    }

    /// Every screen read, also the ones passed by while the screen still moves (which
    /// [`Brain::decide`] doesn't see): note a customer's dialog going away after Sell, however
    /// briefly, before the next customer's opens.
    /// How long the picture as a whole has held still (customers walking about aside): an
    /// errand step that waits for the camera to come to rest goes on as soon as it has (see
    /// [`Step::settle`]).
    pub fn view_still(&mut self, still: Duration) {
        self.view_still = still;
        self.view_moving = still < VIEW_STILL_FOR;
    }

    pub fn observe(&mut self, r: &Reading) {
        self.gold.see(r.gold);
        if let Some(a) = &mut self.attempt
            && (!r.selling() || a.paid(r))
        {
            a.gone = true;
        }
        if let Some(f) = &mut self.refusal {
            f.look(r);
        }
        // Sell (or Accept) showing on any look, settled or not: the dialog without it is waited
        // on afresh (see `REFUSE_AFTER`, `UNSOLD_FOR`).
        if r.sellable() {
            self.no_sell_since = None;
            if let Some(a) = &mut self.attempt {
                a.unsold = None;
            }
        }
    }

    /// A customer's dialog without Sell counts towards [`REFUSE_AFTER`] from its first look, while
    /// it opens too: waiting out [`SALE_DIALOG_LOCK`] first and only then counting turned them
    /// away some 740 ms after it opened (measured live), not 400. (`r`: every screen read. A
    /// sale still being judged has its own count: see [`UNSOLD_FOR`].)
    pub fn watch_unsold(&mut self, r: &Reading, now: Instant) {
        if !r.selling() {
            self.no_sell_since = None;
        } else if self.attempt.is_none()
            && r.button(Button::Sell).is_none()
            && r.button(Button::Accept).is_none()
        {
            self.no_sell_since.get_or_insert(now);
        }
    }

    /// Every screen read, also the ones passed by while the screen still moves: since when the
    /// new offer's screen, and the number on its step, have read the same (see
    /// [`NUMBER_STILL`]).
    pub fn offer_shows(&mut self, r: &Reading, now: Instant) {
        let on = offer_screen(r);
        if self.offer_on.is_none_or(|(was, _)| was != on) {
            self.offer_on = Some((on, now));
        }
        let shown = r.offer.and_then(|f| Some((f.step, f.value?)));
        self.offer_number = shown.map(|n| match self.offer_number {
            Some((was, since)) if was == n => (n, since),
            _ => (n, now),
        });
    }

    /// A customer showed: the camera is on the counter. Only customers showing steadily
    /// ([`STEADY_FOR`]) say the shop isn't quiet, and put the wait before a re-centring back
    /// to [`COUNTER_LOST_AFTER`].
    fn counter_in_view(&mut self, now: Instant) {
        // (A customer's dialog is time spent looking at the counter too.)
        self.shop_last = Some(now);
        let steady = self
            .last_customer
            .is_some_and(|t| now.saturating_duration_since(t) <= STEADY_GAP);
        if !steady {
            self.steady_since = Some(now);
        }
        self.last_customer = Some(now);
        self.customer_seen = Some(now);
        self.recenter_soon = false;
        if self
            .steady_since
            .is_some_and(|t| now.saturating_duration_since(t) >= STEADY_FOR)
        {
            self.counter_lost_after = COUNTER_LOST_AFTER;
        }
    }

    /// The counter is being brought back into view ([`RECENTER`]) at `now`. If that was for
    /// no customer showing (not for a tap that may have moved the camera), the next wait is
    /// twice as long (up to [`COUNTER_LOST_MAX`]) until a customer shows.
    fn recentering(&mut self, now: Instant) {
        if !self.recenter_soon && !self.camera_reset {
            self.counter_lost_after = (self.counter_lost_after * 2).min(COUNTER_LOST_MAX);
        }
        self.customer_seen = Some(now);
        self.recenter_soon = false;
        self.camera_reset = false;
    }

    /// The shop view is showing at `now`. A gap since it last showed of over [`SHOP_AWAY`]
    /// was time spent elsewhere (the city, the market, a menu), when no customer could show:
    /// it doesn't count towards the wait for a customer ([`COUNTER_LOST_AFTER`]). Back from a
    /// long trip, the counter is taken to be out of view only if the shop then still shows no
    /// customer for long enough.
    fn shop_view(&mut self, now: Instant) {
        if let Some(last) = self.shop_last {
            let away = now.saturating_duration_since(last);
            if away > SHOP_AWAY {
                for t in [
                    &mut self.customer_seen,
                    &mut self.last_customer,
                    &mut self.steady_since,
                ]
                .into_iter()
                .flatten()
                {
                    *t += away;
                }
            }
        }
        self.shop_last = Some(now);
    }

    /// Whether bubble `b` may be a customer: not one that opened something else when tapped
    /// lately (the shop's pet...).
    fn maybe_customer(&self, b: &Bubble) -> bool {
        !self
            .not_customers
            .iter()
            .any(|&(p, _)| same_bubble(p, b.center))
    }

    /// The customer at the counter left (sold to, or turned away): forget what was learned
    /// about them.
    fn next_customer(&mut self) {
        self.unsellable = false;
        self.price_missed = false;
        self.plain_price = false;
        self.refuse_missed = false;
        self.sale_tries = 0;
        self.sale_missed = None;
        self.no_sell_since = None;
    }

    /// Nothing has made sense on screen for so long that the game should be restarted.
    pub fn wants_restart(&self, now: Instant) -> bool {
        self.unknown_since
            .is_some_and(|t| now.duration_since(t) >= UNKNOWN_RESTART_AFTER)
    }

    /// The bot is paused while the user uses the PC: whatever was on screen before isn't
    /// evidence of a stuck game once it resumes.
    pub fn paused(&mut self) {
        self.unknown_since = None;
        self.text_since = None;
        // (Whoever is at the counter now may be someone else.)
        self.next_customer();
        self.customer_seen = None;
        self.last_customer = None;
        self.steady_since = None;
        self.counter_lost_after = COUNTER_LOST_AFTER;
        self.round = None;
        // (The user may have played meanwhile: the stock may be anything, crafts started by
        // hand may have taken the free slots, the crafting menu may be left anywhere.)
        self.nothing_spare = None;
        self.crafting = None;
        self.recipes = None;
        self.slots_last = None;
        self.slots_agreed = None;
        self.slots_waited = false;
        // (An upgrade, expansion or trade slot dialog open now may be one they opened: closed, not
        // paid for. The look for one starts over.)
        self.build = None;
        self.slot_trip = None;
        // (Nor is an item, a buyer's request or an offer on the market bought, filled or put up.)
        self.trade_look = None;
        self.requests = None;
        self.listing = None;
    }

    /// The game was restarted: forget screen-specific memory.
    pub fn restarted(&mut self, _now: Instant) {
        self.errand = None;
        // (A build trip from before would keep the counter from being brought back.)
        self.build = None;
        self.recenter_fails = 0;
        self.crafting = None;
        // (A new game starts with its own camera, which on a big HUD hid the counter under the
        // crafting bar: brought back once no customer is left to serve.)
        self.customer_seen = None;
        self.last_customer = None;
        self.steady_since = None;
        self.counter_lost_after = COUNTER_LOST_AFTER;
        self.recenter_soon = false;
        self.camera_reset = true;
        self.round = None;
        self.unknown_since = None;
        self.text_since = None;
        self.no_sell_since = None;
        self.refuse_asked = None;
        self.refusal = None;
        self.tapped_bubble = None;
        self.not_customers.clear();
        self.dead_bubbles.clear();
        self.bubble_misses.clear();
        self.recent.clear();
        self.decided = None;
        self.attempt = None;
        self.refused = None;
        self.blocked.clear();
        self.unsellable = false;
        self.sale_tries = 0;
        self.sale_missed = None;
        self.price_missed = false;
        self.plain_price = false;
        self.refuse_missed = false;
        self.requests = None;
        self.collect_try = None;
        self.ready_seen.clear();
    }

    /// The bot is about to close something: if a bubble tap just opened it, that bubble
    /// wasn't a customer.
    fn not_a_customer(&mut self, now: Instant) {
        self.not_a_customer_within(now, NOT_A_CUSTOMER_WITHIN);
    }

    /// [`Brain::not_a_customer`] for something opened up to `within` after the bubble tap.
    fn not_a_customer_within(&mut self, now: Instant, within: Duration) {
        if let Some((at, t)) = self.tapped_bubble.take()
            && now.duration_since(t) < within
        {
            self.not_customers.push((at, now + NOT_A_CUSTOMER_FOR));
        }
    }

    /// Leave the spot `at` alone for now: clicked a moment ago (without the game reacting),
    /// or it only ever opens a popup saying no ([`BLOCKED_FOR`]).
    fn cooling(&self, at: (u32, u32), now: Instant) -> bool {
        self.recent
            .iter()
            .any(|&(p, t)| now.duration_since(t) < CLICK_COOLDOWN && near(p, at))
            || blocked_at(&self.blocked, at, now)
    }

    /// Finished crafts the game won't take: [`COLLECT_REFUSED`] taps said no to (or
    /// [`COLLECT_BURST`] taps at all) within [`COLLECT_BURST_WITHIN`]. The inventory is full:
    /// leave them alone for [`COLLECT_PAUSE`], or until a sale makes room. Also while the last
    /// tap is still being judged (see [`CollectTry`]).
    fn inventory_full(&mut self, now: Instant) -> bool {
        let recent = |t: &Instant| now.duration_since(*t) < COLLECT_BURST_WITHIN;
        self.collect_taps.retain(recent);
        self.collect_refused.retain(recent);
        if self
            .collect_paused
            .is_some_and(|t| now.duration_since(t) < COLLECT_PAUSE)
            || self.collect_try.is_some()
        {
            return true;
        }
        if self.collect_refused.len() < COLLECT_REFUSED && self.collect_taps.len() < COLLECT_BURST {
            return false;
        }
        self.collect_paused = Some(now);
        self.full_since = Some(now);
        self.collect_taps.clear();
        self.collect_refused.clear();
        self.notes.push(format!(
            "The game isn't taking finished crafts (inventory full); serving customers and \
             leaving them for {} min",
            COLLECT_PAUSE.as_secs() / 60
        ));
        true
    }

    /// Judge the tap on a finished craft under way by the "Ready" labels the shop shows after
    /// it (see [`CollectTry`]): fewer, and it is counted and logged (the bot loop's
    /// "Collected a finished craft"); as many, and the game said no (the inventory is full).
    fn judge_collect(&mut self, r: &Reading, now: Instant) {
        if r.shop {
            let n = r.ready_count();
            self.ready_seen.push((now, n));
            self.ready_seen
                .retain(|(t, _)| now.saturating_duration_since(*t) < 2 * COLLECT_SETTLE);
            if let Some(t) = self.collect_try.as_mut()
                && now.saturating_duration_since(t.sent) >= COLLECT_SETTLE
            {
                t.after = Some(t.after.map_or(n, |a| a.max(n)));
            }
        }
        let Some(t) = self.collect_try else {
            return;
        };
        let waited = now.saturating_duration_since(t.sent);
        if waited < COLLECT_JUDGE {
            return;
        }
        let Some(after) = t.after else {
            if waited >= COLLECT_JUDGE_MAX {
                // Never back in the shop to see: neither counted nor held against it.
                self.collect_try = None;
            }
            return;
        };
        self.collect_try = None;
        if after < t.before {
            self.stock_in += STOCK_PER_COLLECT;
            if let Some(round) = self.round.as_mut() {
                round.clicks = 0;
                round.trip = 0;
            }
            self.done.push_back(Intent::CollectCraft);
        } else {
            self.collect_refused.push(now);
            if self
                .full_since
                .is_some_and(|t| now.duration_since(t) < INVENTORY_FULL_TOLD_FOR)
            {
                self.full_since = Some(now);
            }
        }
    }

    /// A finished furniture upgrade's "COMPLETE" at `at` has been tapped [`COMPLETE_TRIES`]
    /// times without finishing (no room for the bigger furniture): leave that one alone for
    /// [`COMPLETE_HOLD`]. (Each spot counts its own taps: two upgrades finishing close together
    /// are no reason to stop.) Once one is left alone, every "COMPLETE" is: the same one shows
    /// somewhere else whenever the camera moves (live, v0.4.5 dev: three more taps, each into
    /// design mode and out, after every re-centring).
    fn complete_wont_fit(&mut self, at: (u32, u32), now: Instant) -> bool {
        self.complete_taps
            .retain(|&(_, t)| now.duration_since(t) < COMPLETE_TRIES_WITHIN);
        self.complete_held
            .retain(|&(_, t)| now.duration_since(t) < COMPLETE_HOLD);
        self.complete_held_all = self
            .complete_held_all
            .filter(|&t| now.duration_since(t) < COMPLETE_HOLD);
        if self.complete_held_all.is_some() || self.complete_held.iter().any(|&(p, _)| near(p, at))
        {
            return true;
        }
        let taps = self
            .complete_taps
            .iter()
            .filter(|&&(p, _)| near(p, at))
            .count();
        self.complete_any
            .retain(|&t| now.duration_since(t) < COMPLETE_TRIES_WITHIN);
        if self.complete_any.len() >= COMPLETE_TRIES_ANYWHERE {
            self.complete_held_all = Some(now);
            self.complete_taps.clear();
            self.complete_any.clear();
        } else if taps < COMPLETE_TRIES {
            return false;
        }
        self.complete_held.push((at, now));
        self.complete_held_all = Some(now);
        self.complete_taps.retain(|&(p, _)| !near(p, at));
        self.notes.push(format!(
            "A finished furniture upgrade won't go in (the game says there isn't space: move \
             furniture in the game to finish it); leaving it for {} min, and starting no other \
             upgrade meanwhile",
            COMPLETE_HOLD.as_secs() / 60
        ));
        true
    }

    /// What the shop shows of finished furniture upgrades: a "COMPLETE" left alone is gone once
    /// none has shown for [`COMPLETE_GONE_AFTER`] (the player made room and finished it); one
    /// that went through ("UPGRADE FINISHED!") takes its taps with it.
    fn see_completes(&mut self, r: &Reading, now: Instant) {
        if r.upgrade_finished {
            self.complete_taps.clear();
            self.complete_any.clear();
            self.finish_first = None;
            self.complete_retried = 0;
        }
        if !r.shop {
            return;
        }
        let gone_after = COMPLETE_GONE_AFTER
            .saturating_mul(1 << self.complete_retried.min(8))
            .min(COMPLETE_HOLD);
        if r.button(Button::FurnitureComplete).is_some() {
            self.complete_seen = Some(now);
        } else if (!self.complete_held.is_empty() || self.finish_first.is_some())
            // (Counted from the popup, if that came after the last "COMPLETE" seen.)
            && self
                .complete_seen
                .max(self.finish_first)
                .is_none_or(|t| now.saturating_duration_since(t) >= gone_after)
        {
            self.complete_retried += 1;
            self.complete_held.clear();
            self.complete_held_all = None;
            self.finish_first = None;
            self.notes.push(
                "The finished furniture upgrade left alone no longer shows (room made, or out of \
                 view); trying it, and other upgrades, again"
                    .into(),
            );
        }
    }

    /// No new furniture upgrade is started while a finished one waits for its "COMPLETE" (the
    /// game would only say "Finish it before starting a new one."): one left alone for want of
    /// room, or one the game just said so about.
    fn upgrades_paused(&self, now: Instant) -> bool {
        let within = |t: Instant| now.saturating_duration_since(t) < COMPLETE_HOLD;
        self.complete_held.iter().any(|&(_, t)| within(t)) || self.finish_first.is_some_and(within)
    }

    /// What only the player can fix, for the GUI to show while it lasts (the inventory full,
    /// a finished furniture upgrade with no room to go in).
    pub fn needs_player(&self, now: Instant) -> Vec<String> {
        let mut todo = Vec::new();
        if self
            .full_since
            .is_some_and(|t| now.saturating_duration_since(t) < INVENTORY_FULL_TOLD_FOR)
        {
            todo.push(
                "Inventory full: the bot is selling to make room before it collects crafts".into(),
            );
        }
        if self
            .complete_held
            .iter()
            .any(|&(_, t)| now.saturating_duration_since(t) < COMPLETE_HOLD)
        {
            todo.push(
                "A furniture upgrade needs floor space: move furniture in the game to finish it"
                    .into(),
            );
        }
        todo
    }

    /// A sale made room in the inventory: finished crafts may be collected again, and the
    /// first tap the game then says no to pauses them again.
    fn sold_one(&mut self, now: Instant) {
        if self.collect_paused.take().is_some() {
            self.collect_refused = vec![now; COLLECT_REFUSED - 1];
            self.collect_taps.clear();
        } else {
            // Room for one more item: one tap said no to is forgiven.
            self.collect_refused.pop();
        }
    }

    /// A Sell (`a`) that went through though a customer's dialog still shows: the dialog,
    /// settled, is another customer's (its card differs). With gold in the tens of millions a
    /// sale often doesn't change it as shown, and a sale at the asking price greys out no
    /// price button: live, three sales to a queue in a row passed for Sell not working, and
    /// the next customer was turned away.
    /// Only once the card shows the same as at the last look (`last`): not while it moves.
    fn other_customer(&self, a: &Try, r: &Reading, last: Option<&vision::CardCrop>) -> bool {
        let (Some(sold), Some(now), Some(last)) = (&self.sell_card, &r.sale_card, last) else {
            return false;
        };
        a.intent == Intent::Sell && vision::other_card(sold, now) && !vision::other_card(last, now)
    }

    /// Look at the screen after a click meant to get something done (see [`Intent::finishes`]):
    /// did it? A popup that wasn't there before (a new close button, the customer's dialog
    /// gone) means the game said no: the sale or collect didn't happen. Otherwise it counts
    /// once the screen shows something known (for a Sell or Accept: once the dialog is gone).
    fn judge(&mut self, r: &Reading, now: Instant) {
        if let Some(f) = self.refusal.take_if(|f| f.over(r)) {
            // (The time the next one's dialog has shown without Sell so far still counts.)
            let no_sell_since = self.no_sell_since;
            self.next_customer();
            self.no_sell_since = no_sell_since;
            if f.sent {
                self.finished(Intent::Refuse);
            }
        }
        if r.shop {
            // Back in the shop: whoever couldn't be sold to has left.
            self.next_customer();
        }
        let card_last = std::mem::replace(&mut self.card_last, r.sale_card.clone());
        let Some(mut a) = self.attempt.take() else {
            return;
        };
        if a.since.is_some() && card_changed(card_last.as_ref(), r.sale_card.as_ref()) {
            a.moved = Some(now);
        }
        let since = *a.since.get_or_insert(now);
        let late = now.duration_since(since) >= OUTCOME_WAIT;
        // (A dialog closing after a sale loses Sell and Refuse together, live every time; one
        // that keeps Refuse is the next customer's, with nothing to sell them: 12 of 12. Not
        // for a Sell misread on a look or two: see `UNSOLD_FOR`.)
        let mut unsold_since = None;
        if a.intent == Intent::Sell && r.selling() && r.button(Button::Sell).is_none() {
            let t = *a.unsold.get_or_insert(now);
            unsold_since = Some(t).filter(|&t| now.saturating_duration_since(t) >= UNSOLD_FOR);
        }
        let unsold_next = unsold_since.is_some();
        if !r.selling()
            || a.paid(r)
            || self.other_customer(&a, r, card_last.as_ref())
            || unsold_next
        {
            // The dialog went away (a sale, or a popup over it), the gold went up, or the
            // dialog is the next customer's. It may open right after, without the shop in
            // between.
            a.gone = true;
        }
        // A trade slot bought: "Trade Slot Purchase" closes onto the market it was opened from,
        // whose own X sits elsewhere than the dialog's. That X is no popup.
        let back_on_market =
            a.intent == Intent::BuySlot && r.market && r.button(Button::SlotGold).is_none();
        // ("Finish it before starting a new one." over an upgrade dialog: no X of its own.)
        let popup = !r.selling()
            && !back_on_market
            && (r
                .button(Button::Close)
                .is_some_and(|x| a.close.is_none_or(|c| !near(c, x)))
                || r.button(Button::FinishFirstNo).is_some());
        if popup || (late && !r.recognized()) {
            self.refused = Some((a.at, a.intent, now));
            if a.intent == Intent::CollectCraft {
                // (Said no to by a popup: that spot is left alone, see `decide`.)
                self.collect_try = None;
            }
            if a.intent.sale() && !self.unsellable {
                self.unsellable = true;
                self.give_up(
                    "The game won't make that sale (the item is locked, or missing \
                     requirements); turning the customer away"
                        .into(),
                );
            }
            return;
        }
        // A sale is done once its dialog went away (whatever shows next: the shop, or the next
        // customer's dialog); a new price once its button greyed out.
        let unsettled = !r.recognized()
            || match a.intent {
                Intent::Sell | Intent::Gift => !a.gone,
                Intent::Surcharge => r.button(Button::Surcharge).is_some(),
                Intent::Discount => r.button(Button::Discount).is_some(),
                // Paid for once its dialog went away (a "busy" popup over it is refused above).
                Intent::Upgrade => r.button(Button::UpgradeGold).is_some(),
                Intent::Expand => r.button(Button::ExpandGold).is_some(),
                Intent::BuySlot => r.button(Button::SlotGold).is_some(),
                Intent::FillRequest => r.button(Button::FillRequest).is_some(),
                _ => false,
            };
        // A finished craft is judged by the "Ready" labels after it instead (`judge_collect`):
        // with the inventory full the game says no in floating text, and the shop shows.
        if a.intent == Intent::CollectCraft {
            if unsettled && !late {
                self.attempt = Some(a);
            }
            return;
        }
        if unsettled {
            let price = matches!(a.intent, Intent::Surcharge | Intent::Discount);
            let missed = price && r.recognized() && now.duration_since(since) >= PRICE_RETRY_AFTER;
            if !late && !missed {
                self.attempt = Some(a);
            } else if price {
                self.price_unchanged();
            }
            return;
        }
        if matches!(a.intent, Intent::Sell | Intent::Gift) {
            self.next_customer();
            // (The next one, with nothing to sell them, is turned away once their dialog has
            // shown without Sell for `REFUSE_AFTER` all told.)
            self.no_sell_since = unsold_since;
        }
        if a.intent == Intent::Sell {
            self.sold_one(now);
        }
        if matches!(a.intent, Intent::Upgrade | Intent::Expand | Intent::BuySlot) {
            self.spent = a.spend.map(|s| s.price);
        }
        if a.intent == Intent::FillRequest
            && let Some(look) = self.requests.as_mut()
            && let Some(card) = look.current.take()
        {
            // That request is gone: the card after it moved up into its place, unopened.
            look.opened.retain(|&o| !near(o, card));
        }
        self.market_earned = a.market_gold;
        self.finished(a.intent);
    }

    /// Something got done: the bot loop counts clicks towards a restart afresh, and so does
    /// the round under way (else its clicks before would be forgiven from those after).
    fn finished(&mut self, intent: Intent) {
        if counts(intent)
            && let Some(round) = self.round.as_mut()
        {
            round.clicks = 0;
            round.trip = 0;
        }
        self.done.push_back(intent);
    }

    /// Clicking `at` for `intent` would repeat a click that just opened a popup instead of
    /// getting its thing done (the popup closed, the same button back in the same place).
    fn repeats_refused(&self, at: (u32, u32), intent: Intent, now: Instant) -> bool {
        self.refused.is_some_and(|(p, i, t)| {
            i == intent && !intent.sale() && near(p, at) && now.duration_since(t) < LOOP_WITHIN
        })
    }

    fn timer(&mut self, t: Timer) -> &mut Option<Instant> {
        match t {
            Timer::Craft => &mut self.craft_next,
            Timer::Peek => &mut self.craft_peek_next,
            Timer::Goals => &mut self.goals_next,
            Timer::City => &mut self.city_next,
            Timer::Quest => &mut self.quest_next,
            Timer::Market => &mut self.last_market,
            Timer::Upgrade => &mut self.upgrade_next,
            Timer::Expand => &mut self.expand_next,
            Timer::Slot => &mut self.slot_next,
            Timer::Requests => &mut self.requests_next,
        }
    }

    /// Set timer `t` to `to`, remembering its old value in case the click is held back.
    fn arm(&mut self, t: Timer, to: Option<Instant>) {
        let before = std::mem::replace(self.timer(t), to);
        self.armed = Some((t, before));
    }

    /// The errand under way gave up (or its click was held back). A look into expanding the
    /// shop that never reached its plot ends with it: left waiting, it kept the counter from
    /// being brought back into view (live, v0.4.5 in testing: Design pressed just as the city
    /// opened, no sale for two minutes after).
    fn end_errand(&mut self) {
        let Some(e) = self.errand.take() else {
            return;
        };
        if e.steps == EXPAND_SHOP {
            self.build = self.build.filter(|t| !t.expand);
        }
        // A re-centring that gave up half way (timed out, or a press held back while the shop
        // faded in) leaves the counter where it was: again at once (live, Edit Shop didn't
        // open once, and no sale for 5 minutes).
        if e.steps == RECENTER && self.recenter_fails < RECENTER_RETRIES {
            self.recenter_fails += 1;
            self.camera_reset = true;
        }
    }

    fn can(&self, steps: &[Step]) -> bool {
        steps.iter().all(|s| s.optional || (self.known)(s.button))
    }

    fn market_allowed(&self, r: &Reading) -> bool {
        self.settings.use_market
            && r.shop_level
                .is_some_and(|lvl| lvl >= self.settings.market_level)
    }

    fn start(&mut self, name: &'static str, steps: &'static [Step], now: Instant) {
        self.errand = Some(Errand {
            name,
            steps,
            next: 0,
            since: now,
            again: false,
        });
        // Every errand is paced by its timer (the city, Goals, the market, a re-centring).
        // Crafting is not an errand: see `start_crafting`.
        self.round.get_or_insert_with(Round::paced).excuse = ROUND_EXCUSED_MAX;
    }

    /// What to do on the screen `r`, seen at `now`.
    pub fn decide(&mut self, r: &Reading, now: Instant) -> Action {
        self.judge(r, now);
        self.judge_collect(r, now);
        self.see_completes(r, now);
        if r.shop {
            self.shop_view(now);
            // The free slots on Craft's badge, trusted once two shop views in a row agree.
            self.slots_agreed = r.craft_slots.filter(|&n| self.slots_last == Some(n));
            self.slots_last = r.craft_slots;
        }
        // Back in the shop with nothing over it, the round of checks done: forgive its clicks
        // if it was a paced one (see `Round`).
        let errand_done = self.errand.as_ref().is_none_or(|e| e.next >= e.steps.len());
        if r.shop
            && r.button(Button::Close).is_none()
            && !r.craft_menu
            && errand_done
            && self.build.is_none()
            && self.listing.is_none()
            && self.crafting.is_none()
            && let Some(round) = self.round.take()
        {
            self.excused += round.forgiven();
        }
        self.blocked
            .retain(|&(_, t)| now.duration_since(t) < BLOCKED_FOR);
        let mut action = self.choose(r, now);
        // The same click that just opened a popup saying no, offered again: it would loop.
        // Leave that spot alone and choose again. (A customer that can't be sold to is turned
        // away instead, see `serve`.)
        if let Action::Click { at, intent, .. } = action
            && self.repeats_refused(at, intent, now)
        {
            self.held(at, now);
            self.blocked.push((at, now));
            self.refused = None;
            self.give_up(format!(
                "That button only opens a popup saying no; leaving it alone for {} min ({intent:?})",
                BLOCKED_FOR.as_secs() / 60
            ));
            action = self.choose(r, now);
        }
        // Never a tap on a spot the reading rules out (the King's crown token: his vaults sell
        // for real money), whatever chose it. Leave it alone and choose again.
        for _ in 0..3 {
            let Action::Click { at, .. } = action else {
                break;
            };
            if !r.no_tap.iter().any(|z| z.pad(4).contains(at.0, at.1)) {
                break;
            }
            self.held(at, now);
            self.blocked.push((at, now));
            action = self.choose(r, now);
        }
        if let Action::Click { at, .. } = action
            && r.no_tap.iter().any(|z| z.pad(4).contains(at.0, at.1))
        {
            action = Action::Wait("nothing to tap but the King's crown token".into());
        }
        self.decided = match action {
            Action::Click { at, intent, .. } => Some(Try {
                at,
                intent,
                close: r.button(Button::Close),
                since: None,
                gone: false,
                moved: None,
                unsold: None,
                gold: r.gold,
                priced: r.button(Button::Sell).is_some()
                    && r.button(Button::Surcharge).is_none()
                    && r.button(Button::Discount).is_none(),
                market_gold: match intent {
                    Intent::Collect => r.trade_gold,
                    Intent::FillRequest => r.request.and_then(|q| q.gain),
                    _ => None,
                },
                spend: self.spending,
                to_shop: r.button(Button::Shop) == Some(at),
            }),
            Action::Wait(_) => None,
        };
        if self.decided.is_some_and(|d| d.intent == Intent::Sell) {
            self.sell_card = r.sale_card.clone();
        }
        if self.decided.is_some_and(|d| d.intent == Intent::Refuse) {
            // (Pressed again: still the same customer, or `judge` would have seen them go.)
            self.refusal.get_or_insert_with(|| Refusal::new(r));
        }
        action
    }

    /// The upgrade dialog's arrow decided on wasn't pressed: forget it.
    fn unpage(&mut self) {
        if let Some(trip) = self.build.as_mut()
            && trip.paging.is_some_and(|p| p.sent.is_none())
        {
            trip.paging = None;
        }
    }

    /// The request card the click decided on was for wasn't opened (that click wasn't sent).
    fn unask_request(&mut self) {
        if let Some(look) = self.requests.as_mut() {
            look.asked = None;
        }
        if let Some(look) = self.trade_look.as_mut() {
            look.asked = None;
        }
        // A buy decided on and not sent wasn't made.
        if self.trade_pay.take().is_some() {
            self.trade_buy = None;
        }
    }

    fn choose(&mut self, r: &Reading, now: Instant) -> Action {
        self.errand_undo = None;
        self.listing_undo = None;
        self.unask_request();
        self.armed = None;
        // A build's price and gold are checked again before its own press only: whatever is
        // decided next (closing the dialog after the purchase...) isn't held to them.
        self.spending = None;
        self.unpaid = None;
        self.recent
            .retain(|&(_, t)| now.duration_since(t) < CLICK_COOLDOWN);
        let click = |at, why: &str, intent| Action::Click {
            at,
            why: why.to_string(),
            intent,
        };

        // 0. The game lays itself out differently in tall (portrait) windows; don't guess there.
        if r.too_tall() {
            return Action::Wait(
                "The game window is too tall and narrow; make it landscape (e.g. 1600x900)".into(),
            );
        }
        // A restart can't fix a setting: say what to change instead of restarting.
        if r.hud_too_big {
            self.unknown_since = None;
            return Action::Wait(
                "The game's HUD is set bigger than usual; set Settings > HUD Size back to the \
                 middle size so coinKeeper can see the shop"
                    .into(),
            );
        }
        if r.recognized() {
            self.unknown_since = None;
        }

        // 1. The game asks "Are you sure?" about turning a customer away. Say Yes only right
        //    after clicking Refuse ourselves; any other such warning gets No (which never
        //    costs anything).
        if let Some(yes) = r.button(Button::ConfirmRefuse) {
            self.errand = None;
            let ours = self
                .refuse_asked
                .is_some_and(|t| now.duration_since(t) < CONFIRM_REFUSE_WITHIN);
            let (at, why, intent) = if ours {
                (
                    yes,
                    "Confirming: turn the customer away",
                    Intent::ConfirmRefuse,
                )
            } else {
                let no = (yes.0.saturating_sub(WARNING_NO_LEFT_OF_YES), yes.1);
                (
                    no,
                    "Answering No to a warning I didn't cause",
                    Intent::Close,
                )
            };
            if self.cooling(at, now) {
                return Action::Wait("Waiting for the warning to close".into());
            }
            return click(at, why, intent);
        }

        // 1'. "Furniture Upgrade: ... is ready to upgrade. Finish it before starting a new one."
        //    (an Upgrade pressed while a finished upgrade waits for its "COMPLETE"): No, never
        //    the Yes, nor the gem "Instant upgrade" of the dialog behind. No new upgrade is
        //    started until that one is finished (see `upgrades_paused`).
        if let Some(no) = r.button(Button::FinishFirstNo) {
            self.errand = None;
            self.build = None;
            if !self.upgrades_paused(now) {
                self.notes.push(
                    "The game wants a finished furniture upgrade completed before it starts \
                     another; not upgrading furniture until then"
                        .into(),
                );
            }
            self.finish_first = Some(now);
            if self.cooling(no, now) {
                return Action::Wait("Waiting for the popup to close".into());
            }
            return click(
                no,
                "Answering No: a finished furniture upgrade must be completed first",
                Intent::Close,
            );
        }

        // 1a. The game couldn't sign in to Steam while loading ("Failed identification"):
        //     Retry, now and then (its X only brings the error back).
        if let Some(at) = r.button(Button::Retry) {
            self.errand = None;
            if self.retry_next.is_some_and(|t| now < t) || self.cooling(at, now) {
                return Action::Wait(
                    "The game can't reach Steam (signed in elsewhere?); retrying soon".into(),
                );
            }
            self.retry_next = Some(now + RETRY_EVERY);
            return click(at, "Retrying the game's Steam sign-in", Intent::Close);
        }

        // 1b. The guild gift's "Choose a guildmate to receive your gift!": it has no close
        //     button, and tapping beside it does nothing, so the gift goes to the guildmate the
        //     game picked (it costs nothing).
        if let Some(at) = r.button(Button::GiftConfirm)
            && !self.cooling(at, now)
        {
            self.errand = None;
            return click(
                at,
                "Sending the guild gift (the game's only way past it, then Finish)",
                Intent::Close,
            );
        }

        // 1c. "MASTERPIECE!": a craft came out better. Collect it (never the upgrade beside it,
        //     which costs gems).
        if let Some(at) = r.button(Button::Masterpiece)
            && !self.cooling(at, now)
        {
            self.errand = None;
            return click(at, "Collecting a masterpiece", Intent::Close);
        }

        // 1d. The pet's screen (the shop's pet, tapped as if it were a customer): back out (that
        //     spot is then skipped like any bubble that opened something else). Before the
        //     tutorial's arrows: the scenery behind the pet has green arrows of its own.
        if r.pet
            && let Some(at) = r.button(Button::Back)
            && !self.cooling(at, now)
        {
            self.errand = None;
            self.not_a_customer_within(now, NOT_A_CUSTOMER_WITHIN + UNKNOWN_TAP_AFTER);
            return click(at, "Leaving the pet's screen", Intent::Close);
        }

        // 2. A customer is at the counter: sell, surcharge or discount (or turn them away
        //    when what they want is out of stock).
        if r.selling() {
            self.errand = None;
            // A customer after all: a spot given up on before starts afresh (the shopkeeper's
            // own bubble never gets this far).
            if let Some((at, _)) = self.tapped_bubble.take() {
                self.dead_bubbles.retain(|&(p, _, _)| !same_bubble(p, at));
                self.bubble_misses.retain(|&(p, _, _)| !same_bubble(p, at));
                // (Given up on just before its dialog came.)
                self.not_customers.retain(|&(p, _)| !same_bubble(p, at));
            }
            self.counter_in_view(now);
            return self.serve(r, now);
        }
        self.no_sell_since = None;

        // 2. Finished crafts: collect (the free slot then gets a new craft, below). Not while
        //    the inventory is full: the game takes none, and tapping them would keep the bot
        //    from the customers whose sales make room.
        if let Some(at) = r.button(Button::CollectCraft)
            && !self.cooling(at, now)
            && !self.inventory_full(now)
        {
            return click(at, "Collecting a finished craft", Intent::CollectCraft);
        }

        // 2b. Free rewards and the screens that hand them out: a "CLAIM REWARD!" row (Goals,
        //     or Achievements opened from the shopkeeper's medal), a quest's battle replay and
        //     loot, "... Received!" / "LEVEL UP!" / "TITLE ACQUIRED!", a finished market trade.
        for (b, why, intent) in [
            (Button::ClaimReward, "Claiming a free reward", Intent::Claim),
            (
                Button::SkipBattle,
                "Skipping a quest's battle",
                Intent::Read,
            ),
            (
                Button::CollectLoot,
                "Collecting a quest's loot",
                Intent::QuestCollect,
            ),
            (Button::Continue, "Collecting a reward", Intent::Close),
            (
                Button::FurnitureComplete,
                "Finishing a completed furniture upgrade or shop expansion",
                Intent::Navigate,
            ),
            (
                Button::CollectMarket,
                "Collecting a finished market trade",
                Intent::Collect,
            ),
        ] {
            if let Some(at) = r.button(b)
                && !self.cooling(at, now)
                // (Not a tag passing by as the camera glides: live, 11 taps of 11 on one missed
                // it or were held back.)
                && (b != Button::FurnitureComplete
                    || (!self.view_moving && !self.complete_wont_fit(at, now)))
            {
                if b == Button::FurnitureComplete {
                    self.complete_at = Some(at);
                }
                return click(at, why, intent);
            }
        }

        // 2c. A new market offer under way: its next screen.
        if let Some(a) = self.list_offer(r, now) {
            return a;
        }

        // 2d. A trip into the crafting menu: look for the best recipe there is everything for,
        //     and craft it into every free slot.
        if let Some(a) = self.in_craft_menu(r, now) {
            return a;
        }

        // 3. Keep any errand in progress going.
        if let Some(a) = self.errand_step(r, now) {
            return a;
        }

        // 4. The tutorial points at what to do next.
        if let Some(arrow) = r.arrow {
            let target = r
                .bubbles
                .iter()
                .find(|b| along(arrow, b))
                .map(|b| b.center)
                .unwrap_or_else(|| arrow.target(r.size));
            return click(target, "Following the tutorial", Intent::Read);
        }

        // 5. A dialog waiting for a tap to show its next line (NPC chatter, events).
        if let Some(at) = r.more
            && !self.cooling(at, now)
        {
            return click(at, "Reading a dialog", Intent::Read);
        }

        // 6. Customers waiting: serve them, front of the shop first. Only when the sell
        //    dialog that opens is one vision can operate, so the bot never strands itself.
        if r.shop {
            let waiting: Vec<&Bubble> = r
                .bubbles
                .iter()
                .filter(|b| !matches!(b.kind, BubbleKind::Talk | BubbleKind::Medal))
                .collect();
            self.not_customers.retain(|&(_, until)| now < until);
            // Only a customer shows the counter is in view, not a bubble known to be
            // something else (the shop's pet), which can show with the counter out of view.
            if waiting.iter().any(|b| self.maybe_customer(b)) {
                self.counter_in_view(now);
            } else {
                self.customer_seen.get_or_insert(now);
            }
            if !waiting.is_empty() && !(self.known)(Button::Sell) {
                return Action::Wait(format!(
                    "{} customer(s) waiting; serving them needs sell-dialog templates",
                    waiting.len()
                ));
            }
            // A bubble just tapped: its customer's dialog may be on its way (that takes
            // `tapped_bubble`), no other is tapped meanwhile. Still there after, no dialog: see
            // `BUBBLE_ANSWER`.
            if let Some((p, t)) = self.tapped_bubble {
                if now.saturating_duration_since(t) < BUBBLE_ANSWER {
                    return Action::Wait("Waiting for the customer's dialog".into());
                }
                if !self.bubble_missed && waiting.iter().any(|b| same_bubble(b.center, p)) {
                    self.bubble_missed = true;
                    // (Tapped again at once, the second time only once its spot has cooled: a
                    // game slow for two seconds isn't a bubble to give up on.)
                    if self.missed_bubble(p, now) > 1 {
                        self.recent.push((p, t));
                    }
                }
            }
            let mut customers: Vec<&Bubble> = waiting
                .into_iter()
                .filter(|b| !self.cooling(b.center, now) && self.maybe_customer(b))
                .collect();
            customers.sort_by_key(|b| std::cmp::Reverse(b.tail.0 + b.tail.1));
            if let Some(b) = customers.first() {
                self.text_since = None;
                self.tapped_bubble = Some((b.center, now));
                self.bubble_missed = false;
                return click(b.center, "Serving a customer", Intent::Customer);
            }

            // 7. Nobody to serve: errands. First, no customer for so long (or a tap that may
            //    have moved the camera): bring the counter back into view.
            let lost = self.recenter_soon
                || self.camera_reset
                || self
                    .customer_seen
                    .is_some_and(|t| now.duration_since(t) >= self.counter_lost_after);
            if lost
                && self.build.is_none()
                && r.button(Button::Design).is_some()
                && self.can(RECENTER)
            {
                self.recentering(now);
                self.start(
                    "Bringing the counter back into view (Design, Edit Shop, then out)",
                    RECENTER,
                    now,
                );
                if let Some(a) = self.errand_step(r, now) {
                    return a;
                }
            }
            //    Crafting only while the shop shows a free slot, and only as many crafts as it
            //    shows free, so a card tap never meets a full queue (which offers to buy a slot
            //    with gems).
            let craft_due = r.craft_slot_free
                && self.craft_next.is_none_or(|t| now >= t)
                && !self.nothing_to_craft(now);
            if craft_due
                && CRAFTING.iter().all(|&b| (self.known)(b))
                && let Some(at) = r.button(Button::Craft)
                && !self.cooling(at, now)
            {
                // More than one free slot only counts once two views agree on it (a misread
                // badge would mean taps into a full queue): give it one more look first.
                let unsure = r.craft_slots.is_some_and(|n| n > 1) && self.slots_agreed.is_none();
                if unsure && !self.slots_waited {
                    self.slots_waited = true;
                    return Action::Wait("Reading how many crafting slots are free".into());
                }
                self.slots_waited = false;
                self.arm(Timer::Craft, Some(now + CRAFT_RETRY));
                self.start_crafting(now, false);
                return click(at, "Opening the crafting menu", Intent::Navigate);
            }
            //    A red "!" on Craft hides how many slots are free (live: after a morning of
            //    crafting, a recipe's milestone put it there, and no craft was started for as
            //    long as it showed). Opening the menu clears it; nothing is crafted on this
            //    trip, the count shows again after it. Not more often than every so often, in
            //    case it stays.
            if r.craft_notice
                && self.craft_peek_next.is_none_or(|t| now >= t)
                && CRAFTING.iter().all(|&b| (self.known)(b))
                && let Some(at) = r.button(Button::Craft)
                && !self.cooling(at, now)
            {
                self.arm(Timer::Peek, Some(now + NOTHING_TO_CRAFT_WAIT));
                self.start_crafting(now, true);
                return click(
                    at,
                    "Opening the crafting menu to see what is new",
                    Intent::Navigate,
                );
            }
            let goals_due = self.goals_next.is_none_or(|t| now >= t);
            if goals_due && r.button(Button::Goals).is_some() && self.can(CHECK_GOALS) {
                self.arm(Timer::Goals, Some(now + GOALS_EVERY));
                self.start("Checking Goals for rewards", CHECK_GOALS, now);
                if let Some(a) = self.errand_step(r, now) {
                    return a;
                }
            }
            // The city: buildings and quests can only be seen there, so look now and then.
            let city_due = self.city_next.is_none_or(|t| now >= t);
            if city_due && self.can(GO_TO_CITY) && (self.known)(Button::Shop) {
                self.arm(Timer::City, Some(now + CITY_EVERY));
                let why = if self.market_due(now) && self.market_allowed(r) {
                    "Going to the city (buildings, quests, market)"
                } else {
                    "Going to the city (buildings, quests)"
                };
                self.start(why, GO_TO_CITY, now);
                if let Some(a) = self.errand_step(r, now) {
                    return a;
                }
            }
        }

        // 7b. The city view: finished upgrades and quests, new quests, the market.
        if let Some(a) = self.in_city(r, now) {
            return a;
        }
        // 7c. The market's listings with a free trade slot: put something up for sale.
        if let Some(a) = self.in_market(r, now) {
            return a;
        }
        // 7c'. Then trading: what the market offers for well under its value...
        if let Some(a) = self.in_offers(r, now) {
            return a;
        }
        // 7c''. ...and buyers' requests the shop can fill, for gold.
        if let Some(a) = self.in_requests(r, now) {
            return a;
        }
        // 7d. Building: upgrade furniture and expand the shop with gold (and leave the screens
        //     that takes).
        if let Some(a) = self.build(r, now) {
            return a;
        }

        // 8. A dialog we don't otherwise handle: close it.
        if let Some(at) = r.button(Button::Close)
            && !self.cooling(at, now)
        {
            self.not_a_customer(now);
            return click(at, "Closing a dialog", Intent::Close);
        }

        // 8b. A piece of furniture got selected (its Back / Edit bar shows): back out.
        if let Some(at) = r.button(Button::Back)
            && !self.cooling(at, now)
        {
            self.not_a_customer(now);
            return click(at, "Leaving the furniture menu", Intent::Close);
        }
        if let Some(at) = r.button(Button::MenuClose)
            && !self.cooling(at, now)
        {
            self.not_a_customer(now);
            return click(at, "Closing the game's menu", Intent::Close);
        }

        // 8c. In the city with nothing to do there: back to the shop, where the work is. The
        //     shop then shows the game's own camera, not one on the counter (live, big HUD:
        //     the counter under the crafting bar after every trip to the city, and no sale
        //     until the re-centring minutes later): bring the counter back once no customer is
        //     left to serve.
        if let Some(at) = r.button(Button::Shop)
            && !self.cooling(at, now)
        {
            self.camera_reset = true;
            return click(at, "Going back to the shop", Intent::Navigate);
        }

        // 9. Tutorial text with nothing to point at: tap it to read on.
        if r.tutorial_text {
            let since = *self.text_since.get_or_insert(now);
            let at = text_box(r.size);
            if now.duration_since(since) >= TEXT_ADVANCE_AFTER && !self.cooling(at, now) {
                self.text_since = None;
                return click(at, "Reading the tutorial", Intent::Read);
            }
            return Action::Wait("Reading the tutorial".into());
        }
        self.text_since = None;

        if r.shop {
            // (Energy and level are on the dashboard; here they would flicker with every misread.)
            return Action::Wait(WAITING_FOR_CUSTOMERS.into());
        }
        if r.recognized() {
            return Action::Wait("Waiting for the game".into());
        }

        // 10. A screen nothing is known on (loading, a reward to tap away, a new popup): after
        //     a while tap a harmless spot; much later, restart the game.
        let since = *self.unknown_since.get_or_insert(now);
        // Its Back first, if it shows one (and that didn't just do nothing).
        if now.duration_since(since) >= UNKNOWN_TAP_AFTER
            && let Some(at) = r.back_out
            && !self.cooling(at, now)
        {
            self.not_a_customer_within(now, NOT_A_CUSTOMER_WITHIN + UNKNOWN_TAP_AFTER);
            return click(
                at,
                "Backing out of a screen I don't recognize (its Back button)",
                Intent::Recover,
            );
        }
        let at = harmless_spot(r.size);
        if now.duration_since(since) >= UNKNOWN_TAP_AFTER && !self.cooling(at, now) {
            // A bubble tap that led here (e.g. the guild gift's "Choose a guildmate", whose
            // only button gives the gift away) wasn't a customer: leave that bubble alone.
            self.not_a_customer_within(now, NOT_A_CUSTOMER_WITHIN + UNKNOWN_TAP_AFTER);
            return click(
                at,
                "Tapping past a screen I don't recognize",
                Intent::Recover,
            );
        }
        Action::Wait("Waiting for a screen I recognize".into())
    }

    fn market_due(&self, now: Instant) -> bool {
        self.last_market
            .is_none_or(|t| now.duration_since(t) >= MARKET_EVERY)
    }

    /// What to do on the city view (its bottom bar showing, nothing over it), if anything.
    fn in_city(&mut self, r: &Reading, now: Instant) -> Option<Action> {
        if r.button(Button::Shop).is_none() || r.button(Button::Market).is_none() {
            return None;
        }
        for (b, why, intent) in [
            (
                Button::Complete,
                "Collecting a finished building upgrade",
                Intent::Building,
            ),
            (
                Button::CollectQuest,
                "Collecting a finished quest",
                Intent::Navigate,
            ),
        ] {
            if let Some(at) = r.button(b)
                && !self.cooling(at, now)
            {
                return Some(Action::Click {
                    at,
                    why: why.into(),
                    intent,
                });
            }
        }
        // Quest is only seen while its badge counts free parties.
        let quest_due = self.quest_next.is_none_or(|t| now >= t);
        if r.button(Button::Quest).is_some() && quest_due && self.can(START_QUEST) {
            self.arm(Timer::Quest, Some(now + QUEST_RETRY));
            self.start("Sending heroes on a quest", START_QUEST, now);
            if let Some(a) = self.errand_step(r, now) {
                return Some(a);
            }
        }
        if self.market_due(now) && self.market_allowed(r) && self.can(VISIT_MARKET) {
            self.arm(Timer::Market, Some(now));
            self.start("Checking the market", VISIT_MARKET, now);
            self.listings_left = LISTINGS_PER_VISIT;
            self.relists_left = LISTINGS_PER_VISIT;
            if let Some(a) = self.errand_step(r, now) {
                return Some(a);
            }
        }
        None
    }

    /// In the market's listings: fill every free trade slot ("Ready") with a new offer (see
    /// [`Brain::list_offer`]), one after the other; with none free, now and then look at what
    /// another slot costs ("+"), and buy it with gold if the limits allow
    /// ([`Settings::build_wants`] for [`BuildTask::TradeSlot`]). "Buy With Gems" is never
    /// pressed: only the gold button is ever reported, and a dialog not wanted is closed.
    fn in_market(&mut self, r: &Reading, now: Instant) -> Option<Action> {
        let click = |at, why: String, intent| Some(Action::Click { at, why, intent });
        // "Trade Slot Purchase" (closed with its X unless the bot opened it and wants it).
        if let Some(at) = r.button(Button::SlotGold) {
            let ours = self
                .slot_trip
                .is_some_and(|t| now.duration_since(t) < SLOT_TRIP_MAX);
            self.slot_trip = None;
            // (One the user opened, or left open, says nothing about when to look next.)
            if ours {
                self.slot_next = Some(now + SLOT_EVERY);
            }
            let (price, gold) = (r.slot_price, self.gold_on_hand(r));
            if ours
                && let (Some(price), Some(gold)) = (price, gold)
                && self.market_allowed(r)
                && self.settings.build_wants(BuildTask::TradeSlot, price, gold)
                && !self.cooling(at, now)
            {
                self.spending = Some(Spend {
                    task: BuildTask::TradeSlot,
                    price,
                    gold,
                });
                // More may be worth it next visit.
                self.slot_next = Some(now + MARKET_EVERY);
                self.unpaid = Some(Unpaid {
                    timer: Timer::Slot,
                    at: now,
                    build: self.build,
                    slot_trip: Some(now),
                });
                return click(
                    at,
                    format!("Buying a market trade slot for {price} gold"),
                    Intent::BuySlot,
                );
            }
            if ours {
                match price {
                    // (Routine: no picture of it.)
                    Some(p) => self.notes.push(format!(
                        "Not buying a trade slot for {p} gold (over the limit, or more of the \
                         gold than building may spend)"
                    )),
                    None => {
                        self.give_up("Couldn't read the trade slot's price; not buying it".into())
                    }
                }
            }
            return None;
        }
        // An expired offer's dialog: put it up again as it was (free; its trade slot was held
        // by it either way). The dialog is then closed like any other.
        if let Some(at) = r.button(Button::Relist)
            && self.market_allowed(r)
            && !self.cooling(at, now)
        {
            return click(
                at,
                "Putting an expired offer up again (same price, 12 hours)".into(),
                Intent::Relist,
            );
        }
        if !r.market {
            return None;
        }
        // An offer that didn't sell in time holds its slot until it is put up again.
        if let Some(at) = r.button(Button::Expired)
            && self.relists_left > 0
            && self.market_allowed(r)
            && !self.cooling(at, now)
        {
            self.relists_left -= 1;
            return click(
                at,
                "Opening an offer that expired unsold".into(),
                Intent::Navigate,
            );
        }
        if let Some(at) = r.button(Button::MarketSlot) {
            let due = self.offer_next.is_none_or(|t| now >= t);
            if !due
                || self.listings_left == 0
                || !self.market_allowed(r)
                || !self.can(LIST_OFFER)
                || self.cooling(at, now)
            {
                return None;
            }
            // The picker showed nothing worth listing last time, and not enough can have come
            // into stock since: no need to open it only to close it again.
            if self.nothing_new_to_list(now) {
                if let Some(n) = self.nothing_spare.as_mut()
                    && !n.told
                {
                    n.told = true;
                    self.notes.push(
                        "Nothing new to put up for sale since the last look (no spare stock); \
                         not opening the item picker until there may be"
                            .into(),
                    );
                }
                return None;
            }
            self.listings_left -= 1;
            self.listing_undo = Some(self.listing);
            self.listing = Some(Listing {
                leaving: Some(Leaving::new(offer_screen(r), at)),
                ..Listing::new(now)
            });
            return click(at, "Putting an item up for sale".into(), Intent::Navigate);
        }
        // Every slot in use: another one?
        let due = self.slot_next.is_none_or(|t| now >= t);
        if let Some(at) = r.button(Button::AddSlot)
            && due
            && self.settings.slot_may()
            && self.market_allowed(r)
            && self.gold_on_hand(r).is_some()
            && !self.cooling(at, now)
        {
            self.arm(Timer::Slot, Some(now + SLOT_EVERY));
            self.slot_trip = Some(now);
            return click(
                at,
                "Looking at the price of another trade slot".into(),
                Intent::Navigate,
            );
        }
        None
    }

    /// Stop the new offer under way (its dialog is then closed with its X), and don't start
    /// another before the next visit.
    fn stop_listing(&mut self, now: Instant, why: &str) -> Option<Action> {
        self.listing = None;
        self.offer_next = Some(now + MARKET_EVERY);
        self.give_up(format!("Not putting that item up for sale: {why}"));
        None
    }

    /// The item picker had nothing worth a trade slot: like [`Brain::stop_listing`], but a
    /// routine outcome (no picture), and remembered so the picker isn't opened again until
    /// `need` more items may have come into stock (see [`NothingSpare`]).
    fn nothing_to_list(&mut self, now: Instant, need: u64, why: &str) -> Option<Action> {
        self.listing = None;
        self.offer_next = Some(now + MARKET_EVERY);
        self.notes
            .push(format!("Not putting anything up for sale: {why}"));
        self.nothing_spare = Some(NothingSpare {
            at: now,
            need: need.max(1),
            stock_in: self.stock_in,
            judged: self.spare_settings(),
            told: false,
        });
        None
    }

    /// The settings what is spare and worth listing is judged by.
    fn spare_settings(&self) -> (u32, u64, u16) {
        (
            self.settings.market_keep,
            self.settings.market_min_listing,
            self.settings.market_markup_pct,
        )
    }

    /// The picker's last look found nothing worth listing, and nothing since says there may be
    /// now (see [`NothingSpare`]).
    fn nothing_new_to_list(&self, now: Instant) -> bool {
        self.nothing_spare.is_some_and(|n| {
            now.saturating_duration_since(n.at) < NOTHING_SPARE_FOR
                && self.stock_in.saturating_sub(n.stock_in) < n.need
                && n.judged == self.spare_settings()
        })
    }

    /// The screens of a new offer the bot started (see [`LIST_OFFER`]), by what they read:
    /// - Create Listing: Create Offer (never a request).
    /// - The item picker: the card whose spare stack is worth most (value x how many, less
    ///   [`Settings::market_keep`] kept for customers, and no more than the game took of that
    ///   item in one offer before: see `Brain::offer_caps`), of those that could bring
    ///   [`Settings::market_min_listing`] after tax at all.
    /// - Quantity: "⏭" for the most the game allows, then "◀" until the stock kept is left;
    ///   that many at the markup must still bring the minimum listing value (checked again on
    ///   the price set and on the summary).
    /// - Price: the price box must show the gold coin; "▶" until the price is the markup on the
    ///   base value ([`Settings::offer_price`]), never under the base value nor over
    ///   [`MARKUP_MAX_PCT`] of it. The base value must be the one the card showed.
    /// - Duration: 12 hours, and what comes in after tax must be the price less 10%.
    /// - Summary: Confirm, only once its quantity, after-tax price, gold coin and hours all
    ///   read and are the ones set, and the quantity still leaves [`Settings::market_keep`]
    ///   (as it is now) of the smaller of the card's count and "In Inventory".
    ///
    /// Anything off stops the offer (its X closes it) until the next visit. Each Next and the
    /// Confirm is decided on a reading of that very screen, and checked again on a fresh frame
    /// right before the press ([`Recheck`]).
    fn list_offer(&mut self, r: &Reading, now: Instant) -> Option<Action> {
        // Confirm sent: its dialog is left to close by itself (its X would be pressed while the
        // offer goes in).
        if let Some(t) = self.offer_sent.and_then(|l| l.sent) {
            if !r.market && now.saturating_duration_since(t) < OFFER_SCREEN_WAIT {
                return Some(Action::Wait("Waiting for the offer to go up".into()));
            }
            self.offer_sent = None;
        }
        let mut l = self.listing?;
        let on = offer_screen(r);
        let screen = on != OfferScreen::default();
        if now.duration_since(l.since) >= LISTING_MAX {
            return if screen {
                self.stop_listing(now, "it took too long")
            } else {
                self.listing = None;
                None
            };
        }
        // The next screen not there yet: wait for it (what shows in between is no dialog to
        // close, and the same Next pressed again would skip a step).
        if let Some(t) = l.leaving {
            // (Once it holds still: one seen in passing, with the step before back on the next
            // look, would let that step's Next be pressed again.)
            self.offer_shows(r, now);
            let there = self
                .offer_on
                .is_some_and(|(_, since)| now.saturating_duration_since(since) >= NUMBER_STILL);
            if screen && on != t.from && there {
                // There: that tap did its job, reaction seen or not, and what sits at its spot
                // now (every step's Next is at the same place) may be pressed.
                self.recent.retain(|&(p, _)| p != t.at);
                l.leaving = None;
                self.listing = Some(l);
            } else if t
                .sent
                .is_some_and(|s| now.saturating_duration_since(s) < OFFER_SCREEN_WAIT)
            {
                return Some(Action::Wait("Waiting for the offer's next screen".into()));
            }
        }
        if !screen {
            return None;
        }
        // (Turned off since: the rest of the offer isn't walked through, nor confirmed.)
        if !self.settings.use_market {
            return self.stop_listing(now, "the market is turned off");
        }
        let keep = self.settings.market_keep as u64;
        // What a sale at `price` brings after tax; an offer of `q` that brings too little in
        // all holds a trade slot for 12 hours for nothing much (see `Settings::listing_pays`).
        let after_tax = |price: u64| price * (100 - OFFER_TAX_PCT) / 100;
        let min = self.settings.market_min_listing;
        let too_cheap = |q: u64, price: u64| {
            format!(
                "{q} at {price} gold would bring {} gold after tax, under the {min} minimum",
                q.saturating_mul(after_tax(price))
            )
        };
        let wait = |why: &str| Some(Action::Wait(why.into()));
        // The offer as it stands, put back if the click decided on isn't sent.
        let undo = Some(Some(l));
        let click = |me: &mut Self, l: Option<Listing>, at, why: String, intent| {
            if me.cooling(at, now) {
                return Some(Action::Wait("Waiting for the market".into()));
            }
            me.listing_undo = undo;
            me.listing = l.map(|l| Listing {
                leaving: Some(Leaving::new(on, at)),
                ..l
            });
            Some(Action::Click { at, why, intent })
        };
        // An arrow: pressed again only once the number showed the last press (see
        // `Listing::settled`), so no cooling down.
        let press = |me: &mut Self, mut l: Listing, b: Button, v: u64, why: &str| {
            let at = r.button(b)?;
            if l.presses >= ARROW_PRESSES_MAX {
                return me.stop_listing(now, "its arrows kept needing presses");
            }
            l.presses += 1;
            l.press = Some(ArrowPress {
                at,
                before: Some(v),
                decided: now,
                sent: None,
            });
            me.listing_undo = undo;
            me.listing = Some(l);
            Some(Action::Click {
                at,
                why: why.into(),
                intent: Intent::Navigate,
            })
        };
        if let Some(at) = r.button(Button::CreateOffer) {
            return click(
                self,
                Some(l),
                at,
                "Creating a market offer".into(),
                Intent::Navigate,
            );
        }
        if !r.offer_cards.is_empty() {
            self.offer_caps
                .retain(|&(_, _, t)| now.duration_since(t) < OFFER_CAP_FOR);
            // How many of the item on card `c` one offer can hold: every spare one, but no
            // more than the game took of it before.
            let most = |c: &vision::OfferCard| {
                let spare = c.count?.checked_sub(keep).filter(|&n| n > 0)?;
                let cap = self
                    .offer_caps
                    .iter()
                    .find(|&&(v, _, _)| Some(v) == c.value)
                    .map_or(u64::MAX, |&(_, n, _)| n);
                Some(spare.min(cap))
            };
            let spare: Vec<_> = r
                .offer_cards
                .iter()
                .filter_map(|c| Some((c.value?.saturating_mul(most(c)?), c)))
                .collect();
            // Worth a trade slot at the most it could bring: as many as one offer holds, at
            // the markup, after tax.
            let pays = |c: &vision::OfferCard| {
                let (Some(n), Some(value)) = (most(c), c.value) else {
                    return false;
                };
                let each = after_tax(self.settings.offer_price(value));
                self.settings.listing_pays(each.saturating_mul(n))
            };
            let best = spare
                .iter()
                .filter(|(_, c)| pays(c))
                .max_by_key(|(w, _)| *w);
            let Some(&(worth, card)) = best else {
                // How many more items must come into stock before some stack could be worth
                // listing: for each card read, those short of as many spare as would bring the
                // minimum (none, past what the game took of it in one offer); for an item not
                // in stock yet, at least one more than is kept. (A card that didn't read can't
                // be picked now either.)
                let need = r
                    .offer_cards
                    .iter()
                    .filter_map(|c| {
                        let (count, value) = (c.count?, c.value?);
                        let each = after_tax(self.settings.offer_price(value));
                        let n = match (min, each) {
                            (0, _) => 1,
                            (_, 0) => return None,
                            _ => min.div_ceil(each),
                        };
                        let cap = self
                            .offer_caps
                            .iter()
                            .find(|&&(v, _, _)| v == value)
                            .map_or(u64::MAX, |&(_, n, _)| n);
                        (n <= cap).then(|| (keep + n).saturating_sub(count))
                    })
                    .chain([keep + 1])
                    .min()
                    .unwrap_or(1);
                let why = if spare.is_empty() {
                    "the shop has nothing to spare beyond what it keeps for customers".into()
                } else {
                    format!("no spare stack would bring {min} gold after tax")
                };
                return self.nothing_to_list(now, need, &why);
            };
            // Something to list: whatever was remembered about an empty look is out of date.
            self.nothing_spare = None;
            let (Some(count), Some(value)) = (card.count, card.value) else {
                return None;
            };
            l.pick = Some((count, value));
            l.maxed = false;
            l.press = None;
            return click(
                self,
                Some(l),
                card.at,
                format!(
                    "Offering an item worth {value} gold (the shop has {count}; {worth} gold spare)"
                ),
                Intent::Navigate,
            );
        }
        if r.offer.is_none()
            && let Some(at) = r.button(Button::OfferEquipment)
        {
            return click(
                self,
                Some(l),
                at,
                "Picking equipment to offer".into(),
                Intent::Navigate,
            );
        }
        let form = r.offer?;
        let next = r.button(Button::Next);
        // (The summary's numbers are only ever checked against the ones set.)
        self.offer_shows(r, now);
        if form.step != OfferStep::Summary
            && self
                .offer_number
                .is_some_and(|(_, since)| now.saturating_duration_since(since) < NUMBER_STILL)
        {
            return wait("Waiting for the number to hold still");
        }
        match form.step {
            OfferStep::Quantity => {
                let Some(q) = form.value else {
                    return wait("Reading the quantity");
                };
                // The smaller of the two counts, should one be misread high.
                let card = l.pick.map(|p| p.0);
                let Some(have) = [form.info[0], card].into_iter().flatten().min() else {
                    return wait("Reading how many the shop has");
                };
                let spare = have.saturating_sub(keep);
                if spare == 0 || q == 0 {
                    return self.stop_listing(now, "it would leave too few for customers");
                }
                if !l.maxed {
                    l.maxed = true;
                    return press(
                        self,
                        l,
                        Button::OfferMax,
                        q,
                        "Offering as many as the game allows",
                    );
                }
                let (settled, stuck) = l.settled(q, now);
                if !settled {
                    return wait("Waiting for the quantity");
                }
                if q > spare {
                    if stuck && l.presses > 1 {
                        return self.stop_listing(now, "the quantity wouldn't go down");
                    }
                    return press(self, l, Button::OfferLess, q, "Keeping some for customers");
                }
                if let Some((_, value)) = l.pick {
                    let price = self.settings.offer_price(value);
                    if !self
                        .settings
                        .listing_pays(q.saturating_mul(after_tax(price)))
                    {
                        // The most one offer of it can hold (the game's limit, or what the
                        // shop spares): the picker passes it over next time.
                        self.offer_caps.retain(|&(v, _, _)| v != value);
                        self.offer_caps.push((value, q, now));
                        return self.stop_listing(now, &too_cheap(q, price));
                    }
                }
                l.qty = Some(q);
                l.have = Some(have);
                l.press = None;
                click(
                    self,
                    Some(l),
                    next?,
                    format!("Offering {q} (the shop has {have}, keeping {keep})"),
                    Intent::Navigate,
                )
            }
            OfferStep::Price => {
                if l.qty.is_none() {
                    return self.stop_listing(now, "its quantity wasn't set");
                }
                if !form.gold {
                    return self.stop_listing(now, "its price isn't in gold");
                }
                let (Some(base), Some(p)) = (form.info[0], form.value) else {
                    return wait("Reading the price");
                };
                if l.pick.is_some_and(|(_, v)| !about(base, v)) {
                    return self
                        .stop_listing(now, "its base value isn't the value the item showed");
                }
                let (target, cap) = (
                    self.settings.offer_price(base),
                    base.saturating_mul(MARKUP_MAX_PCT as u64) / 100,
                );
                let (settled, stuck) = l.settled(p, now);
                if !settled {
                    return wait("Waiting for the price");
                }
                if p > cap {
                    if stuck {
                        return self.stop_listing(now, "its price wouldn't come down");
                    }
                    return press(self, l, Button::OfferLess, p, "Bringing the price down");
                }
                if p < target && !stuck {
                    return press(self, l, Button::OfferMore, p, "Raising the price");
                }
                if p < base {
                    return self.stop_listing(now, "its price is under the item's base value");
                }
                let q = l.qty.unwrap_or(0);
                if !self.settings.listing_pays(q.saturating_mul(after_tax(p))) {
                    return self.stop_listing(now, &too_cheap(q, p));
                }
                l.price = Some(p);
                l.press = None;
                click(
                    self,
                    Some(l),
                    next?,
                    format!(
                        "Pricing it at {p} gold each ({}% of its base value {base})",
                        p * 100 / base.max(1)
                    ),
                    Intent::Navigate,
                )
            }
            OfferStep::Duration => {
                let Some(price) = l.price else {
                    return self.stop_listing(now, "its price wasn't set");
                };
                let Some(h) = form.hours else {
                    return wait("Reading the duration");
                };
                let (settled, stuck) = l.settled(h, now);
                if !settled {
                    return wait("Waiting for the duration");
                }
                if h != OFFER_HOURS {
                    if stuck {
                        return self.stop_listing(now, "its duration wouldn't change");
                    }
                    let b = if h > OFFER_HOURS {
                        Button::OfferLess
                    } else {
                        Button::OfferMore
                    };
                    return press(self, l, b, h, "Offering it for 12 hours");
                }
                let after_tax = after_tax(price);
                if form.info[1].is_some_and(|got| !about(got, after_tax)) {
                    return self
                        .stop_listing(now, "what comes in after tax doesn't match its price");
                }
                l.press = None;
                click(
                    self,
                    Some(l),
                    next?,
                    "Offering it for 12 hours".into(),
                    Intent::Navigate,
                )
            }
            OfferStep::Summary => {
                let (Some(q), Some(have), Some(price)) = (l.qty, l.have, l.price) else {
                    return self
                        .stop_listing(now, "its summary came before its quantity and price");
                };
                // Every row must read, and read as set: nothing is confirmed on a guess.
                let (Some(shown), Some(each), Some(h)) = (form.value, form.info[0], form.hours)
                else {
                    let since = *l.unread.get_or_insert(now);
                    if now.duration_since(since) >= SUMMARY_READ_MAX {
                        return self.stop_listing(now, "its summary couldn't be read");
                    }
                    self.listing = Some(l);
                    return wait("Reading the offer's summary");
                };
                let after_tax = after_tax(price);
                if shown != q || !about(each, after_tax) || !form.gold || h != OFFER_HOURS {
                    return self.stop_listing(now, "its summary isn't what was set");
                }
                if !self.settings.listing_pays(q.saturating_mul(each)) {
                    return self.stop_listing(now, &too_cheap(q, price));
                }
                // The stock kept for customers as it is now (the setting may have changed).
                if q > have.saturating_sub(keep) {
                    return self.stop_listing(now, "it would leave too few for customers");
                }
                let at = r.button(Button::Confirm)?;
                self.offer_sent = Some(Leaving::new(on, at));
                click(
                    self,
                    None,
                    at,
                    format!("{q} at {price} gold each, for 12 hours"),
                    Intent::ListOffer,
                )
            }
        }
    }

    /// Buyers' requests on the market, once per visit ([`MARKET_EVERY`]): the Requests tab
    /// (once nothing else is left to do on the market), then each request for an item the shop
    /// has (its card highlighted, up to [`REQUESTS_PER_LOOK`]), filled for gold when
    /// [`Settings::request_worth`] says it pays enough and leaves enough in stock, else closed.
    ///
    /// Never anything priced in gems: only "Gold Gain" is ever reported, and only on "Fulfill
    /// From Inventory" ("Gems Gain" beside it, and "Buy From Market" with its gem price, never).
    /// A request is only filled in a look the bot started, with every number on it read.
    fn in_requests(&mut self, r: &Reading, now: Instant) -> Option<Action> {
        let click = |at, why: String, intent| Some(Action::Click { at, why, intent });
        if self
            .requests
            .as_ref()
            .is_some_and(|l| now.duration_since(l.since) >= REQUESTS_TRIP_MAX)
        {
            self.requests = None;
        }
        // A request is open: fill it, or close it.
        if let Some(deal) = r.request {
            let close = r.button(Button::Close)?;
            let read = match (deal.gain, deal.value, deal.stock) {
                (Some(gain), Some(value), Some(stock)) => Some((gain, value, stock)),
                _ => None,
            };
            // Numbers that don't read yet: the dialog sliding in, or out after a fill (its
            // Gold Gain gone before its title). Wait for them; only a request that stays
            // unreadable is closed as such.
            if read.is_none() {
                let first = match self.request_unread {
                    Some((first, last)) if now.duration_since(last) < REQUEST_UNREAD_GAP => first,
                    _ => now,
                };
                self.request_unread = Some((first, now));
                if now.duration_since(first) < REQUEST_READ_MAX {
                    return Some(Action::Wait("Waiting for the request to read".into()));
                }
            } else {
                self.request_unread = None;
            }
            let verdict = match read {
                Some((gain, value, stock)) => self
                    .settings
                    .request_worth(gain, value, stock)
                    .map(|()| (gain, value)),
                None => Err("its numbers can't be read".into()),
            };
            if let Ok((gain, value)) = verdict
                && self.requests.is_some()
                && self.market_allowed(r)
                && let Some(at) = r.button(Button::FillRequest)
                && !self.cooling(at, now)
            {
                return click(
                    at,
                    format!("Filling a buyer's request: {gain} gold for an item worth {value}"),
                    Intent::FillRequest,
                );
            }
            if self.cooling(close, now) {
                return Some(Action::Wait("Waiting for the request to close".into()));
            }
            let why = match verdict {
                Err(e) => format!("Not filling that request: {e}"),
                Ok(_) => "Closing a buyer's request".into(),
            };
            return click(close, why, Intent::Close);
        }
        self.request_unread = None;
        let due = self.requests_next.is_none_or(|t| now >= t) && self.market_allowed(r);
        if r.requests_tab {
            // (The market opens on the tab it was left on.)
            if self.requests.is_none() {
                if !due {
                    return self.back_to_listings(r, now);
                }
                self.arm(Timer::Requests, Some(now + MARKET_EVERY));
                self.requests = Some(RequestLook::new(now));
            }
            let tries = self.requests.as_ref().map_or(0, |l| l.tries);
            let next = r.request_cards.iter().copied().find(|&c| {
                !self
                    .requests
                    .as_ref()
                    .is_some_and(|l| l.opened.iter().any(|&o| near(o, c)))
                    && !self.cooling(c, now)
            });
            if tries < REQUESTS_PER_LOOK
                && let (Some(at), Some(look)) = (next, self.requests.as_mut())
            {
                look.asked = Some(at);
                return click(
                    at,
                    "Opening a buyer's request for an item the shop has".into(),
                    Intent::Navigate,
                );
            }
            // Done with them: back to the listings (the market is closed from there).
            self.requests = None;
            return self.back_to_listings(r, now);
        }
        // The market on another tab, with nothing else to do there: its Requests tab.
        if due
            && r.market
            && self.trade_look.is_none()
            && self.errand.is_none()
            && r.button(Button::CollectMarket).is_none()
            && let Some(tab) = r.button(Button::RequestsTab)
            && !self.cooling(tab, now)
        {
            self.arm(Timer::Requests, Some(now + MARKET_EVERY));
            self.requests = Some(RequestLook::new(now));
            return click(
                tab,
                "Looking at buyers' requests on the market".into(),
                Intent::Navigate,
            );
        }
        None
    }

    /// The market buy `b` went through.
    fn bought_one(&mut self, b: PendingBuy) {
        let at = unix_secs();
        self.trader.ledger.record(b.key, b.price, b.gems, at);
        self.trader_changed = true;
        self.bought.push(trade::Bought {
            key: b.key,
            at,
            price: b.price,
            gems: b.gems,
        });
    }

    /// Trading (see [`trade`]), once per [`MARKET_EVERY`] with trading on: the Offers tab
    /// (once nothing else is left to do on the market), then each of its item cards, opened
    /// in turn. On "Buy From Market" the bot reads the item's base value, how many the shop
    /// has and its prices, keeps the prices ([`trade::PriceBook`]), and buys one at a time
    /// while [`trade::Trader::judge`] says it pays, each buy seen through ("In Inventory"
    /// reads one more) before the next. A buy the game didn't make (its inventory full) pauses
    /// trading for [`TRADE_PAUSE`].
    ///
    /// Gold always; "Gems Price" only as the gem settings allow, checked again right before
    /// the press ([`Recheck::buying`]). A dialog the bot didn't open is closed.
    fn in_offers(&mut self, r: &Reading, now: Instant) -> Option<Action> {
        let click = |at, why: String, intent| Some(Action::Click { at, why, intent });
        if self
            .trade_look
            .as_ref()
            .is_some_and(|l| now.duration_since(l.since) >= TRADE_LOOK_MAX)
        {
            self.trade_look = None;
            self.trade_buy = None;
        }
        let trading = self.settings.trade_mode != TradeMode::Off && self.market_allowed(r);
        if let Some(deal) = r.buy {
            let close = r.button(Button::Close)?;
            let wait = |why: &str| Some(Action::Wait(why.into()));
            if self.trade_look.is_none() || !trading {
                // (A buy sent just before the user had the PC, or turned trading off.)
                if let Some(b) = self.trade_buy.take()
                    && b.sent.is_some()
                {
                    if deal.value == Some(b.key.value) && deal.stock.is_some_and(|n| n > b.stock) {
                        self.bought_one(b);
                    } else {
                        self.trade_paused = Some(now + TRADE_PAUSE);
                    }
                }
                if self.cooling(close, now) {
                    return wait("Waiting for the market");
                }
                return click(close, "Closing an item on the market".into(), Intent::Close);
            }
            // A buy sent: it went through once "In Inventory" reads more.
            if let Some(b) = self.trade_buy
                && let Some(sent) = b.sent
            {
                if let Some(stock) = deal.stock
                    && stock > b.stock
                {
                    self.trade_buy = None;
                    self.bought_one(b);
                    if let Some(look) = self.trade_look.as_mut()
                        && let Some((key, n, spent)) = look.item.as_mut()
                        && *key == b.key
                    {
                        *n += 1;
                        if !b.gems {
                            *spent += b.price;
                        }
                    }
                } else if now.duration_since(sent) < TRADE_BUY_WAIT {
                    return wait("Waiting for the purchase to show");
                } else {
                    self.trade_buy = None;
                    self.trade_paused = Some(now + TRADE_PAUSE);
                    self.trade_look = None;
                    self.notes.push(format!(
                        "The market didn't sell {} (the inventory may be full, or someone bought it first); not buying for {} minutes",
                        b.key,
                        TRADE_PAUSE.as_secs() / 60
                    ));
                    return click(close, "Closing an item on the market".into(), Intent::Close);
                }
            }
            let (Some(value), Some(stock)) = (deal.value, deal.stock) else {
                let look = self.trade_look.as_mut()?;
                let since = *look.unread.get_or_insert(now);
                if now.duration_since(since) < REQUEST_READ_MAX {
                    return wait("Reading the item on the market");
                }
                look.unread = None;
                return click(
                    close,
                    "Not buying that item: its numbers can't be read".into(),
                    Intent::Close,
                );
            };
            let key = trade::ItemKey { value };
            let look = self.trade_look.as_mut()?;
            look.unread = None;
            let (bought_here, here) = match look.item {
                Some((k, n, spent)) if k == key => (n, spent),
                _ => {
                    look.item = Some((key, 0, 0));
                    self.trader.book.see(
                        key,
                        trade::Quote {
                            at: unix_secs(),
                            gold: deal.gold,
                            gems: deal.gems,
                        },
                    );
                    self.trader_changed = true;
                    (0, 0)
                }
            };
            let paused = self.trade_paused.is_some_and(|t| now < t);
            let gold = self.gold_on_hand(r);
            let (offer, decided) = (
                trade::Offer {
                    value,
                    stock,
                    gold: deal.gold,
                    gems: deal.gems,
                },
                unix_secs(),
            );
            let verdict = match gold {
                _ if paused => Err("trading is paused for a while".to_string()),
                None => Err("the gold on hand doesn't read".to_string()),
                Some(gold) => {
                    self.trader.ledger.roll(decided, gold);
                    self.trader.judge(
                        &self.settings,
                        &offer,
                        gold,
                        r.gems.unwrap_or(0),
                        here,
                        decided,
                    )
                }
            };
            match verdict {
                Ok(buy) => {
                    let (button, on_hand, unit) = if buy.gems {
                        (Button::BuyGems, r.gems.unwrap_or(0), "gems")
                    } else {
                        (Button::BuyGold, gold.unwrap_or(0), "gold")
                    };
                    let at = r.button(button)?;
                    if self.cooling(at, now) {
                        return wait("Waiting for the market");
                    }
                    self.trade_buy = Some(PendingBuy {
                        key,
                        price: buy.price,
                        gems: buy.gems,
                        stock,
                        sent: None,
                        offer,
                        gold: gold.unwrap_or(0),
                        gems_on_hand: r.gems.unwrap_or(0),
                        at: decided,
                    });
                    self.trade_pay = Some(MarketPay {
                        value,
                        stock,
                        gems: buy.gems,
                        price: buy.price,
                        on_hand,
                    });
                    click(
                        at,
                        format!(
                            "Buying {key} for {} {unit} (customers pay {value}: {} gold more)",
                            buy.price, buy.gain
                        ),
                        Intent::MarketBuy,
                    )
                }
                Err(why) => {
                    if self.cooling(close, now) {
                        return wait("Waiting for the market");
                    }
                    let why = if bought_here > 0 {
                        format!("Done buying {key} ({why})")
                    } else {
                        format!("Not buying {key}: {why}")
                    };
                    click(close, why, Intent::Close)
                }
            }
        } else {
            // A buy sent, and its dialog's prices gone for a moment (live, 223-447 ms): it is
            // still open, and what came of the buy shows once they are back.
            if !r.offers_tab
                && let Some(sent) = self.trade_buy.and_then(|b| b.sent)
                && now.saturating_duration_since(sent) < TRADE_BUY_WAIT
            {
                return Some(Action::Wait("Waiting for the purchase to show".into()));
            }
            if let Some(look) = self.trade_look.as_mut() {
                look.item = None;
                look.unread = None;
            }
            // (A dialog that closed by itself after a buy: whether it went through can't be
            // told, so it isn't counted as bought; its price still counts against the day.)
            if self.trade_buy.take().is_some_and(|b| b.sent.is_some()) {
                self.notes.push(
                    "The item's dialog closed after a buy; not counting it as bought, as it can't \
                     be told whether it went through (its price still counts against the day)"
                        .into(),
                );
            }
            if r.offers_tab {
                let Some(look) = self.trade_look.as_ref().filter(|_| trading) else {
                    return self.back_to_listings(r, now);
                };
                let next = r
                    .offer_items
                    .iter()
                    .copied()
                    .find(|&c| !look.opened.iter().any(|&o| near(o, c)));
                if let Some(at) = next
                    && !self.trade_paused.is_some_and(|t| now < t)
                {
                    if self.cooling(at, now) {
                        return Some(Action::Wait("Waiting for the market".into()));
                    }
                    if let Some(look) = self.trade_look.as_mut() {
                        look.asked = Some(at);
                    }
                    return click(
                        at,
                        "Looking at an item the market offers".into(),
                        Intent::Navigate,
                    );
                }
                self.trade_look = None;
                return self.back_to_listings(r, now);
            }
            let due = self.trade_next.is_none_or(|t| now >= t)
                && !self.trade_paused.is_some_and(|t| now < t);
            if trading
                && due
                && r.market
                && self.requests.is_none()
                && self.errand.is_none()
                && r.button(Button::CollectMarket).is_none()
                && (r.button(Button::Expired).is_none() || self.relists_left == 0)
                && let Some(tab) = r.button(Button::OffersTab)
                && !self.cooling(tab, now)
            {
                self.trade_next = Some(now + MARKET_EVERY);
                self.trade_look = Some(TradeLook {
                    since: now,
                    opened: Vec::new(),
                    asked: None,
                    item: None,
                    unread: None,
                });
                return click(
                    tab,
                    "Looking at what the market offers (trading)".into(),
                    Intent::Navigate,
                );
            }
            None
        }
    }

    /// On the market's Requests tab with nothing (more) to do there: its Your Listings tab.
    /// The game reopens the market on the tab it was closed on, and finished trades, free slots
    /// and the "+" only show on the listings: closed on Requests, later visits would find
    /// nothing to do. (If that tab is cooling down, the market is closed as before.)
    fn back_to_listings(&mut self, r: &Reading, now: Instant) -> Option<Action> {
        if !self.market_allowed(r) {
            return None;
        }
        let tab = r
            .button(Button::ListingsTab)
            .filter(|&at| !self.cooling(at, now))?;
        Some(Action::Click {
            at: tab,
            why: "Back to the market's listings".into(),
            intent: Intent::Navigate,
        })
    }

    /// Building, with gold only and as [`Settings::build_wants`] decides (it also keeps to the
    /// spending limits): upgrade furniture and expand the shop.
    ///
    /// - Upgrades: the game upgrades one piece at a time, from the piece's own menu. Every
    ///   [`Settings::upgrade_every`] (hours: each tap can move the camera off the counter) the
    ///   bot taps the shop floor where furniture stands (spots that worked before first, then
    ///   [`PROBE_SPOTS`]) until a piece's bar shows, opens its Upgrade, and reads the kind and
    ///   gold price there. It upgrades a piece it wants, or steps on with the dialog's arrow
    ///   (round the pieces of that kind); a kind it doesn't want at all is closed at once, and
    ///   its spot skipped from then on. The look ends once the arrow shows a piece already
    ///   looked at: round the kind and back, or a piece just like one before it (same kind and
    ///   price, so decided on the same way; identical trunks page by without the screen even
    ///   changing).
    /// - Expansions: every [`EXPAND_EVERY`], Design, Edit Shop and a "+" plot ([`EXPAND_SHOP`]);
    ///   the "Expand Shop" dialog's gold Expand if the price is right.
    ///
    /// Gem buttons ("Instant upgrade", "Expand instantly", "Finish now") are never pressed:
    /// only the gold ones are ever reported, a dialog that isn't wanted is closed with its X,
    /// and an upgrade already going ("Furniture Upgrade") is closed and tried again later.
    fn build(&mut self, r: &Reading, now: Instant) -> Option<Action> {
        let click = |at, why: String, intent| Some(Action::Click { at, why, intent });
        if self
            .build
            .is_some_and(|t| now.duration_since(t.since) >= BUILD_TRIP_MAX)
        {
            self.build = None;
        }
        let every = self.settings.upgrade_every();
        // An upgrade still going: closed (step 8), tried again later.
        if r.upgrade_busy {
            self.build = None;
            self.upgrade_next = Some(now + every);
            return None;
        }

        // The upgrade dialog (one the bot didn't open is just closed).
        if let Some((kind, price)) = r.upgrade {
            let mut trip = self.build.filter(|t| !t.expand)?;
            let task = BuildTask::Upgrade(kind);
            let piece = (kind, price);
            // The arrow pressed a moment ago: the next piece may not show yet. (One decided on
            // but never pressed is as if it hadn't been.)
            if let Some(p) = trip.paging.take()
                && let Some(sent) = p.sent
                && p.from == piece
                && now.duration_since(sent) < UPGRADE_PAGE_WAIT
            {
                trip.paging = Some(p);
                self.build = Some(trip);
                return Some(Action::Wait(
                    "Looking at the next piece of furniture".into(),
                ));
            }
            if trip.looked > 0 && self.upgrade_seen.contains(&piece) {
                // The arrow came back to a piece already looked at: nothing new on this look.
                self.build = None;
                self.upgrade_next = Some(now + every);
                return None;
            }
            if let Some((spot, _)) = trip.probe.take() {
                self.furniture_at.retain(|&(p, _)| !near(p, spot));
                self.furniture_at.insert(0, (spot, kind));
            }
            if let (Some(price), Some(gold), Some(at)) =
                (price, self.gold_on_hand(r), r.button(Button::UpgradeGold))
                && self.settings.build_wants(task, price, gold)
                && !self.cooling(at, now)
            {
                self.build = None;
                self.upgrade_next = Some(now + every);
                self.unpaid = Some(Unpaid {
                    timer: Timer::Upgrade,
                    at: now,
                    build: Some(BuildTrip { since: now, ..trip }),
                    slot_trip: self.slot_trip,
                });
                self.spending = Some(Spend { task, price, gold });
                return click(
                    at,
                    format!("Upgrading {} for {price} gold", kind_name(kind)),
                    Intent::Upgrade,
                );
            }
            // Not this one: on round the pieces of this kind, if the kind is wanted at all.
            if self.settings.build_may(task)
                && trip.looked < UPGRADE_LOOKS_MAX
                && let Some(at) = r.button(Button::UpgradeNext)
            {
                if self.cooling(at, now) {
                    self.build = Some(trip);
                    return Some(Action::Wait(
                        "Looking at the next piece of furniture".into(),
                    ));
                }
                // (Looked at once the press is sent: see `Brain::clicked`.)
                trip.paging = Some(Paging {
                    from: piece,
                    at,
                    sent: None,
                });
                self.build = Some(trip);
                return click(
                    at,
                    "Looking at the next piece of furniture".into(),
                    Intent::Navigate,
                );
            }
            self.build = None;
            self.upgrade_next = Some(now + every);
            return None;
        }

        // The "Expand Shop" dialog (closed unless the bot came for it and the price is right).
        if let Some(price) = r.expand_price {
            let ours = self.build.take().filter(|t| t.expand);
            self.errand = None;
            if ours.is_some() {
                self.expand_next = Some(now + EXPAND_EVERY);
            }
            if let Some(trip) = ours
                && let (Some(gold), Some(at)) = (self.gold_on_hand(r), r.button(Button::ExpandGold))
                && self.settings.build_wants(BuildTask::Expand, price, gold)
                && !self.cooling(at, now)
            {
                self.spending = Some(Spend {
                    task: BuildTask::Expand,
                    price,
                    gold,
                });
                self.unpaid = Some(Unpaid {
                    timer: Timer::Expand,
                    at: now,
                    build: Some(BuildTrip { since: now, ..trip }),
                    slot_trip: self.slot_trip,
                });
                return click(
                    at,
                    format!("Expanding the shop for {price} gold"),
                    Intent::Expand,
                );
            }
            return None;
        }

        // A plot just tapped: its dialog, or its price, may not show yet.
        if self
            .build
            .and_then(|t| t.plot)
            .is_some_and(|t| now.saturating_duration_since(t) < EXPAND_DIALOG_WAIT)
        {
            return Some(Action::Wait("Waiting for the expansion's price".into()));
        }

        // A piece of furniture's bar: open its upgrades (on a look for one; else Back, step 8b).
        if let Some(at) = r.button(Button::FurnitureUpgrade)
            && self.build.is_some_and(|t| !t.expand)
            && !self.cooling(at, now)
        {
            return click(
                at,
                "Opening the furniture's upgrades".into(),
                Intent::Navigate,
            );
        }

        // Edit Shop and design mode, with nothing more to do there: leave.
        if self.errand.is_none() {
            for (b, why) in [
                (Button::GoBack, "Leaving Edit Shop"),
                (Button::DesignDone, "Leaving design mode"),
            ] {
                if let Some(at) = r.button(b)
                    && !self.cooling(at, now)
                {
                    self.build = None;
                    return click(at, why.into(), Intent::Close);
                }
            }
        }

        if !r.shop || r.gold.is_none() {
            return None;
        }
        // (Back in the shop, a look into expanding is over: it would keep the counter from being
        // brought back into view.)
        if self.errand.is_none() {
            self.build = self.build.filter(|t| !t.expand);
        }
        // In the shop: start a look when one is due.
        if self.build.is_none() && self.errand.is_none() {
            let expand_due = self.expand_next.is_none_or(|t| now >= t);
            let upgrade_due = self.upgrade_next.is_none_or(|t| now >= t);
            if expand_due && self.settings.build_may(BuildTask::Expand) && self.can(EXPAND_SHOP) {
                self.arm(Timer::Expand, Some(now + EXPAND_EVERY));
                self.build = Some(BuildTrip {
                    expand: true,
                    since: now,
                    probes: 0,
                    probe: None,
                    looked: 0,
                    paging: None,
                    plot: None,
                });
                self.start("Looking into expanding the shop", EXPAND_SHOP, now);
                return self.errand_step(r, now);
            }
            // (Not while a finished upgrade waits for its "COMPLETE": the game only says to
            // finish that one first.)
            if upgrade_due && self.settings.build_may_upgrade() && !self.upgrades_paused(now) {
                self.upgrade_next = Some(now + every);
                self.upgrade_look = true;
                self.round.get_or_insert_with(Round::paced).excuse = ROUND_EXCUSED_MAX;
                self.upgrade_seen.clear();
                self.build = Some(BuildTrip {
                    expand: false,
                    since: now,
                    probes: 0,
                    probe: None,
                    looked: 0,
                    paging: None,
                    plot: None,
                });
            }
        }
        // Looking for a piece of furniture: tap the next spot (after the last tap had its
        // moment to open something).
        let mut trip = self.build.filter(|t| !t.expand)?;
        if trip
            .probe
            .is_some_and(|(_, t)| now.duration_since(t) < PROBE_WAIT)
        {
            return Some(Action::Wait("Looking for furniture to upgrade".into()));
        }
        if let Some((spot, _)) = trip.probe {
            // That tap opened nothing: not a spot to try again.
            self.furniture_at.retain(|&(p, _)| !near(p, spot));
        }
        let Some(spot) = self.probe_spot(r, trip.probes) else {
            self.build = None;
            return None;
        };
        trip.probes += 1;
        trip.probe = Some((spot, now));
        self.build = Some(trip);
        click(
            spot,
            "Looking for furniture to upgrade".into(),
            Intent::Navigate,
        )
    }

    /// The gold to build with: this frame's reading, when it agrees with the trusted one
    /// ([`GoldWatch`]), and the lower of the two.
    fn gold_on_hand(&self, r: &Reading) -> Option<u64> {
        let (now, sure) = (r.gold?, self.gold.sure?);
        gold_agrees(now, sure).then_some(now.min(sure))
    }

    /// The `n`th place to tap to find a piece of furniture: spots that opened one of a kind
    /// still wanted, then the usual places, never on a customer's bubble. None after
    /// [`PROBES_MAX`] taps.
    fn probe_spot(&self, r: &Reading, n: u32) -> Option<(u32, u32)> {
        if n >= PROBES_MAX {
            return None;
        }
        let (w, h) = r.size;
        let usual = PROBE_SPOTS
            .iter()
            .map(|&(x, y)| ((x * w as f32) as u32, (y * h as f32) as u32));
        let free = |p: &(u32, u32)| {
            !r.bubbles.iter().any(|b| {
                let reach = (40.0 * b.scale) as u32 + 10;
                b.center.0.abs_diff(p.0) < reach && b.center.1.abs_diff(p.1) < reach
            })
        };
        let skip: Vec<(u32, u32)> = self
            .furniture_at
            .iter()
            .filter(|&&(_, k)| !self.settings.build_may(BuildTask::Upgrade(k)))
            .map(|&(p, _)| p)
            .collect();
        self.furniture_at
            .iter()
            .filter(|&&(_, k)| self.settings.build_may(BuildTask::Upgrade(k)))
            .map(|&(p, _)| p)
            .chain(usual.filter(|p| !skip.iter().any(|&s| near(s, *p))))
            .filter(free)
            .nth(n as usize)
    }

    /// Choose how to sell to the customer in the open sell dialog.
    fn serve(&mut self, r: &Reading, now: Instant) -> Action {
        // Sell (or Accept) was just pressed and the game reacted (coins fly): let the dialog
        // close rather than press again. Only if it's still there, its card holding still, after
        // [`SALE_RETRY_AFTER`] (or after [`OUTCOME_WAIT`] in any case) is that a press that
        // didn't work. (Also after the last Sell allowed: live, that one sold too, and the next
        // customer's dialog may already be in its place.)
        if self.attempt.is_some_and(|a| {
            let within = |t: Option<Instant>, d| t.is_none_or(|t| now.duration_since(t) < d);
            matches!(a.intent, Intent::Sell | Intent::Gift)
                && within(a.since, OUTCOME_WAIT)
                && within(a.moved.or(a.since), SALE_RETRY_AFTER)
        }) {
            self.no_sell_since = None;
            return Action::Wait("Waiting for the sale to go through".into());
        }
        // The game won't make this sale (it said no with a popup, whose Market, Craft or
        // Unlock buttons are never pressed), or Sell keeps not working: turn them away
        // rather than press Sell forever.
        if self.unsellable {
            // Refused, and another card shows, still moving: most likely the next customer's.
            if self.refusal.as_ref().is_some_and(|f| f.other_card(r))
                && self
                    .refuse_asked
                    .is_some_and(|t| now.duration_since(t) < OUTCOME_WAIT)
            {
                return Action::Wait("Waiting for the next customer's dialog".into());
            }
            self.no_sell_since = None;
            return match r.button(Button::Refuse) {
                Some(at) if !self.cooling(at, now) => {
                    self.refuse_asked = Some(now);
                    Action::Click {
                        at,
                        why: "Turning away a customer I can't sell to".into(),
                        intent: Intent::Refuse,
                    }
                }
                _ => Action::Wait("Waiting to turn away a customer I can't sell to".into()),
            };
        }
        // A customer bringing a free gift: take it.
        if let Some(at) = r.button(Button::Accept) {
            self.no_sell_since = None;
            if self.cooling(at, now) {
                return Action::Wait("Waiting for the gift to be handed over".into());
            }
            return Action::Click {
                at,
                why: "Accepting a free gift".into(),
                intent: Intent::Gift,
            };
        }
        if r.button(Button::Sell).is_none() {
            // Out of stock: the dialog offers Restock (which crafts, possibly for gems)
            // instead of Sell. Never restock; turn the customer away.
            let since = *self.no_sell_since.get_or_insert(now);
            return match r.button(Button::Refuse) {
                Some(at) if now.duration_since(since) >= REFUSE_AFTER && !self.cooling(at, now) => {
                    self.refuse_asked = Some(now);
                    Action::Click {
                        at,
                        why: "Turning away a customer whose item is out of stock".into(),
                        intent: Intent::Refuse,
                    }
                }
                _ => Action::Wait("A customer wants something out of stock".into()),
            };
        }
        self.no_sell_since = None;
        // Surcharge or Discount was just pressed: wait for the new price (the button greying
        // out) rather than press it again while it fades.
        if self
            .attempt
            .is_some_and(|a| matches!(a.intent, Intent::Surcharge | Intent::Discount))
        {
            return Action::Wait("Waiting for the new price".into());
        }
        let threshold = self.settings.surcharge_at_energy_pct;
        let energy = r.energy_pct;
        let lit = |b| !self.plain_price && r.button(b).is_some();
        let (button, why, intent) = match energy {
            Some(e) if threshold > 0 && e >= threshold && lit(Button::Surcharge) => (
                Button::Surcharge,
                format!("Surcharging a customer (energy {e}%)"),
                Intent::Surcharge,
            ),
            Some(e) if e < self.settings.discount_below_energy_pct && lit(Button::Discount) => (
                Button::Discount,
                format!("Discounting to regain energy ({e}%)"),
                Intent::Discount,
            ),
            Some(e) => (
                Button::Sell,
                format!("Selling to a customer (energy {e}%)"),
                Intent::Sell,
            ),
            None => (
                Button::Sell,
                "Selling to a customer".to_string(),
                Intent::Sell,
            ),
        };
        let at = r
            .button(button)
            .or(r.button(Button::Sell))
            .unwrap_or_default();
        Action::Click { at, why, intent }
    }

    /// Begin a trip into the crafting menu (its Craft press is being decided on) to start as
    /// many crafts as the shop shows free slots: the badge's count once two shop views in a
    /// row agreed on it, else one (a misread count would tap cards into a full queue, which
    /// offers to buy a slot with gems).
    fn start_crafting(&mut self, now: Instant, peek: bool) {
        self.errand = None;
        // A round of its own, not one an errand left (its allowance would forgive a crafting
        // menu that won't read, opened again within seconds): only the trip's own clicks are
        // forgiven (see `Round::trip`). A round still open (a trip cut short straight onto the
        // shop) is settled first, its forgiven clicks kept.
        if let Some(old) = self.round.take() {
            self.excused += old.forgiven();
        }
        self.round = Some(Round {
            clicks: 0,
            excuse: 0,
            trip: 0,
        });
        let cache = self
            .recipes
            .as_ref()
            .filter(|c| now.duration_since(c.at) < CRAFT_SURVEY_FOR);
        // A whole look: straight to the best of it. One cut short: go on with it.
        let (found, cached, seen, tabs_seen) = match cache {
            Some(c) if c.complete => (c.found.clone(), true, Vec::new(), Vec::new()),
            Some(c) => (c.found.clone(), false, c.seen.clone(), c.tabs_seen.clone()),
            None => Default::default(),
        };
        self.crafting = Some(CraftTrip {
            since: now,
            peek,
            in_menu: false,
            close: None,
            unread: None,
            left: if peek {
                0
            } else {
                self.slots_agreed.filter(|&n| n > 1).unwrap_or(1)
            },
            started: 0,
            surveying: !cached && !peek,
            cached,
            found,
            seen,
            tabs_seen,
            skipped: false,
            view: None,
            view_was: None,
            guessed: false,
            tapping: None,
            card_held: None,
            tapped: None,
            tries: Vec::new(),
            nav_at: None,
            nav_missed: Vec::new(),
        });
    }

    /// The crafting card the click decided on taps wasn't tapped, or the kind (or tab) it was to
    /// show still isn't the one showing.
    fn untap(&mut self) {
        let at = self.decided.map(|d| d.at);
        if let Some(trip) = self.crafting.as_mut() {
            trip.tapping = None;
            if trip.in_menu && trip.nav_at.is_some_and(|(_, p)| Some(p) == at) {
                trip.view = trip.view_was;
            }
        }
    }

    /// The last look through the crafting menu found nothing craftable, a moment ago.
    fn nothing_to_craft(&self, now: Instant) -> bool {
        self.recipes.as_ref().is_some_and(|c| {
            c.complete && c.found.is_empty() && now.duration_since(c.at) < CRAFT_SURVEY_FOR
        })
    }

    /// One more of the crafting trip's own clicks (see [`Round::trip`]).
    fn forgive_trip_click(&mut self) {
        if let Some(round) = self.round.as_mut() {
            round.trip = (round.trip + 1).min(CRAFT_SURVEY_EXCUSED_MAX);
        }
    }

    /// A click at `at` to get to tab or kind `key` of the crafting menu on `trip`: never on a
    /// spot left alone for good, at most [`CRAFT_NAV_TRIES`] in a row ([`CRAFT_KNOWN_TRIES`]), and not while the spot
    /// cools (a click there a moment ago, with no reaction or held back).
    fn nav(
        &self,
        trip: &mut CraftTrip,
        key: (usize, Option<usize>),
        at: (u32, u32),
        now: Instant,
    ) -> Nav {
        if blocked_at(&self.blocked, at, now) {
            return Nav::GiveUp;
        }
        let i = match trip.tries.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                trip.tries.push((key, 0));
                trip.tries.len() - 1
            }
        };
        let known = (key.1).is_some_and(|k| self.craft_shown.contains(&(key.0, k)));
        let tries = if known {
            CRAFT_KNOWN_TRIES
        } else {
            CRAFT_NAV_TRIES
        };
        if trip.tries[i].1 >= tries {
            return Nav::GiveUp;
        }
        if self.cooling(at, now) {
            return Nav::Wait;
        }
        trip.tries[i].1 += 1;
        trip.nav_at = Some((key, at));
        trip.view_was = trip.view;
        Nav::Click {
            first: trip.tries[i].1 == 1,
        }
    }

    /// What the crafting trip saw, kept for the next one (see [`RecipeCache`]).
    fn keep_recipes(&mut self, trip: &CraftTrip, now: Instant) {
        if trip.peek {
            return;
        }
        if !trip.surveying {
            // (A whole look was kept as it ended; what is still craftable of it now.)
            if let Some(c) = self.recipes.as_mut() {
                c.found.clone_from(&trip.found);
            }
        } else if trip.in_menu {
            // A look cut short: the next trip goes on from here (while it is fresh).
            let at = self
                .recipes
                .as_ref()
                .filter(|c| !c.complete && now.duration_since(c.at) < CRAFT_SURVEY_FOR)
                .map_or(trip.since, |c| c.at);
            self.recipes = Some(RecipeCache {
                at,
                found: trip.found.clone(),
                complete: false,
                seen: trip.seen.clone(),
                tabs_seen: trip.tabs_seen.clone(),
            });
        }
    }

    /// In the crafting menu on a trip to fill the free crafting slots ([`CraftTrip`]): look
    /// through its categories, each of their kinds (swords, axes...), for recipes there is
    /// everything for (no requirement shown in red), unless a recent look did; then craft the
    /// highest-tier one into every free slot (again while it stays craftable, then the next
    /// best), and close the menu. Works whichever category the game opens the menu on (it
    /// remembers the last one), and never taps a tab or kind already showing. Nothing here
    /// costs gems: only cards with everything on hand are tapped, no more of them than the
    /// slots the shop showed free, and the trip ends at the first popup over the menu (the
    /// game saying no to a craft) rather than tap on.
    fn in_craft_menu(&mut self, r: &Reading, now: Instant) -> Option<Action> {
        let mut trip = self.crafting.take()?;
        // The game said no to a card tap (a popup instead of the craft: something missing
        // after all, or no free slot), or something else came up over the menu: what the trip
        // took for craftable, or for free slots, may not be so. That popup is closed like any
        // other; the menu after it too.
        let refused = self
            .refused
            .is_some_and(|(_, i, t)| i == Intent::StartCraft && t >= trip.since);
        let popup = trip.close.is_some_and(|c| {
            r.buttons
                .iter()
                .any(|&(b, p)| b == Button::Close && !near(p, c))
        });
        if refused || popup {
            if refused {
                if let Some(t) = trip.tapped {
                    trip.found.retain(|f| *f != t);
                    self.craft_refused
                        .retain(|(_, at)| now.duration_since(*at) < CRAFT_REFUSED_FOR);
                    self.craft_refused.push((t, now));
                }
                self.craft_next = Some(now + CRAFT_REFUSED_WAIT);
                self.notes.push(format!(
                    "The game said no to a craft; leaving the crafting menu and trying again in \
                     {} min",
                    CRAFT_REFUSED_WAIT.as_secs() / 60
                ));
            }
            self.keep_recipes(&trip, now);
            return None;
        }
        if !r.craft_menu {
            if !trip.in_menu {
                // Not open yet: wait for it a while.
                if now.duration_since(trip.since) >= ERRAND_STEP_TIMEOUT {
                    return None;
                }
                self.crafting = Some(trip);
                return Some(Action::Wait("Opening the crafting menu...".into()));
            }
            // A view of the open menu that didn't read (mid-animation): wait a moment for it
            // rather than drop the trip, while nothing else shows (its X still there, or nothing
            // known at all).
            let menu_x = trip
                .close
                .is_some_and(|c| r.button(Button::Close).is_some_and(|x| near(x, c)));
            let elsewhere = r.shop || r.selling() || (r.recognized() && !menu_x);
            let since = *trip.unread.get_or_insert(now);
            if !elsewhere && now.duration_since(since) < CRAFT_MENU_GRACE {
                self.crafting = Some(trip);
                return Some(Action::Wait(
                    "Waiting for the crafting menu to read again".into(),
                ));
            }
            // Closed (or it won't read): the trip is over. What it saw is kept.
            self.keep_recipes(&trip, now);
            return None;
        }
        trip.unread = None;
        if !trip.in_menu {
            trip.in_menu = true;
            // The Craft press opened the menu: the trip's own click.
            self.forgive_trip_click();
        }
        // Still coming in: its tab bar reads before its X and its kinds do, and a tap then lands
        // on a menu still moving (held back, and its spot left alone a second: live, every
        // trip). Wait for its X (not for ever: see `CRAFT_MENU_GRACE`).
        if r.button(Button::Close).is_none() && now.duration_since(trip.since) < CRAFT_MENU_GRACE {
            self.crafting = Some(trip);
            return Some(Action::Wait("Opening the crafting menu...".into()));
        }
        if trip.close.is_none() {
            trip.close = r.button(Button::Close);
        }
        let tab = r.craft_tab;
        // The view showing: its category, and its kind (as read, else as last asked for).
        let view = tab.filter(|t| CRAFT_SURVEY_TABS.contains(t)).and_then(|t| {
            r.craft_kind
                .or_else(|| trip.view.filter(|v| v.0 == t).map(|v| v.1))
                .map(|k| (t, k))
        });
        // A kind that reads as selected is no guess.
        if let Some(v) = view.filter(|_| r.craft_kind.is_some()) {
            (trip.view, trip.guessed) = (view, false);
            if !self.craft_shown.contains(&v) {
                self.craft_shown.push(v);
            }
        }
        // Got to that category and kind: clicks to get there start over.
        if let Some(t) = tab {
            trip.tries.retain(|(k, _)| *k != (t, None));
        }
        // What it shows craftable replaces what was known of it (the recipes still there keep
        // their place in the list, which settles ties).
        if let Some((t, k)) = view {
            self.craft_locked.retain(|l| l.0 != (t, k));
            trip.tries.retain(|(key, _)| *key != (t, Some(k)));
            if !trip.tabs_seen.contains(&t) {
                trip.tabs_seen.push(t);
            }
            if !trip.seen.contains(&(t, k)) {
                trip.seen.push((t, k));
            }
            let now_here: Vec<Recipe> = r
                .craft_cards
                .iter()
                .filter(|c| c.craftable)
                .map(|c| Recipe {
                    tab: t,
                    kind: k,
                    at: c.at,
                    tier: c.tier.unwrap_or(0),
                })
                .filter(|f| {
                    !self
                        .craft_refused
                        .iter()
                        .any(|(x, at)| x == f && now.duration_since(*at) < CRAFT_REFUSED_FOR)
                })
                .collect();
            trip.found
                .retain(|f| (f.tab, f.kind) != (t, k) || now_here.contains(f));
            for f in now_here {
                if !trip.found.contains(&f) {
                    trip.found.push(f);
                }
            }
        }
        let close = r.button(Button::Close);
        let click = |at, why: String, intent| Action::Click { at, why, intent };
        let mut action = None;
        for _ in 0..64 {
            if now.duration_since(trip.since) >= CRAFT_TRIP_MAX {
                break;
            }
            if trip.surveying {
                // Next, a kind of the category showing not seen yet (also if which one is
                // selected doesn't read), else a category not looked in yet. A view counts as
                // seen once it shows (not for a click toward it that was held back). One that
                // ignored a tap comes after the others, from another view.
                let here = tab.filter(|t| CRAFT_SURVEY_TABS.contains(t));
                let kind = here.and_then(|t| {
                    let unseen = |k: &usize| {
                        !trip.seen.contains(&(t, *k))
                            && !self.craft_locked.iter().any(|&(v, looks, at)| {
                                v == (t, *k)
                                    && looks >= CRAFT_LOCKED_LOOKS
                                    && now.saturating_duration_since(at) < CRAFT_LOCKED_FOR
                            })
                    };
                    let k = (0..r.craft_kinds.len())
                        .filter(unseen)
                        .min_by_key(|&k| (trip.nav_missed.contains(&(t, k)), k))?;
                    Some((r.craft_kinds[k], (t, k)))
                });
                if let Some((at, v)) = kind {
                    match self.nav(&mut trip, (v.0, Some(v.1)), at, now) {
                        Nav::GiveUp => {
                            // (It won't take: not a kind after all.)
                            trip.skipped = true;
                            trip.seen.push(v);
                            if view.is_none() && !trip.tabs_seen.contains(&v.0) {
                                trip.tabs_seen.push(v.0);
                            }
                            continue;
                        }
                        Nav::Wait => {
                            action =
                                Some(Action::Wait("Looking through the crafting menu...".into()));
                            break;
                        }
                        Nav::Click { first } => {
                            if first {
                                self.forgive_trip_click();
                            }
                            trip.view = Some(v);
                            let why = format!(
                                "Looking through the crafting menu for recipes ({})",
                                CRAFT_TAB_NAMES[v.0]
                            );
                            action = Some(click(at, why, Intent::Navigate));
                            break;
                        }
                    }
                }
                if let Some(t) = here
                    && !trip.tabs_seen.contains(&t)
                {
                    // A category whose kinds don't read: nothing more to see in it.
                    trip.tabs_seen.push(t);
                }
                let next = CRAFT_SURVEY_TABS
                    .into_iter()
                    .find(|t| !trip.tabs_seen.contains(t));
                if let Some(t) = next {
                    let at = vision::craft_tab_at(r.size, t);
                    match self.nav(&mut trip, (t, None), at, now) {
                        Nav::GiveUp => {
                            trip.skipped = true;
                            trip.tabs_seen.push(t);
                            continue;
                        }
                        Nav::Wait => {
                            action =
                                Some(Action::Wait("Looking through the crafting menu...".into()));
                            break;
                        }
                        Nav::Click { first } => {
                            if first {
                                self.forgive_trip_click();
                            }
                            trip.view = None;
                            let why = format!(
                                "Looking through the crafting menu for recipes ({})",
                                CRAFT_TAB_NAMES[t]
                            );
                            action = Some(click(at, why, Intent::Navigate));
                            break;
                        }
                    }
                }
                // Every category seen (one that wouldn't show left out: looked at again soon,
                // see the trip's end).
                trip.surveying = false;
                trip.cached = false;
                self.recipes = Some(RecipeCache {
                    at: now,
                    found: trip.found.clone(),
                    complete: true,
                    seen: Vec::new(),
                    tabs_seen: Vec::new(),
                });
            }
            if trip.left == 0 {
                break;
            }
            // The best recipe known: the highest tier; of equals, one showing (no clicks to get
            // to it), else the first found.
            let rank = |f: &Recipe| (f.tier, view == Some((f.tab, f.kind)));
            let Some(best) = trip
                .found
                .iter()
                .copied()
                .reduce(|a, b| if rank(&b) > rank(&a) { b } else { a })
            else {
                if trip.cached {
                    // What the last look found is used up: look through everything again.
                    trip.cached = false;
                    trip.surveying = true;
                    trip.seen.clear();
                    trip.tabs_seen.clear();
                    continue;
                }
                break;
            };
            let drop = |trip: &mut CraftTrip| trip.found.retain(|f| *f != best);
            let card = r
                .craft_cards
                .iter()
                .find(|c| c.craftable && c.at.0.abs_diff(best.at.0) <= 12);
            // Showing: its kind is selected, or (the selected kind not reading, as when the game
            // reopens the menu where it was left) its card is there, craftable, of its tier.
            let showing = view == Some((best.tab, best.kind))
                || (tab == Some(best.tab)
                    && r.craft_kind.is_none()
                    && trip.view.is_none_or(|v| v == (best.tab, best.kind))
                    && card.is_some_and(|c| c.tier == Some(best.tier)));
            if showing {
                let Some(card) = card.filter(|c| !blocked_at(&self.blocked, c.at, now)) else {
                    drop(&mut trip);
                    continue;
                };
                if self.cooling(card.at, now) {
                    // Just tapped, and the game not done with it yet.
                    action = Some(Action::Wait("Waiting for the craft to start".into()));
                    break;
                }
                trip.view = Some((best.tab, best.kind));
                trip.tapping = Some(card.at);
                trip.tapped = Some(best);
                let why = format!(
                    "Crafting the best recipe there is everything for (tier {}, {})",
                    best.tier, CRAFT_TAB_NAMES[best.tab]
                );
                action = Some(click(card.at, why, Intent::StartCraft));
                break;
            }
            // Go to it: its category, then its kind (never one already selected).
            let (key, at) = if tab != Some(best.tab) {
                ((best.tab, None), vision::craft_tab_at(r.size, best.tab))
            } else if let Some(&at) = r.craft_kinds.get(best.kind) {
                ((best.tab, Some(best.kind)), at)
            } else {
                drop(&mut trip);
                continue;
            };
            match self.nav(&mut trip, key, at, now) {
                Nav::GiveUp => {
                    trip.skipped = true;
                    drop(&mut trip);
                }
                Nav::Wait => {
                    action = Some(Action::Wait(
                        "Going to the best recipe there is everything for...".into(),
                    ));
                    break;
                }
                Nav::Click { first } => {
                    if first {
                        self.forgive_trip_click();
                    }
                    trip.view = key.1.map(|k| (best.tab, k));
                    let why = format!(
                        "Going to the best recipe there is everything for ({})",
                        CRAFT_TAB_NAMES[best.tab]
                    );
                    action = Some(click(at, why, Intent::Navigate));
                    break;
                }
            }
        }
        if action.is_some() {
            self.crafting = Some(trip);
            return action;
        }
        // Done: every slot filled, or nothing (more) to craft. Remember what is still
        // craftable for the next trip, and close the menu.
        self.keep_recipes(&trip, now);
        if !trip.peek && !trip.surveying && trip.found.is_empty() {
            // Nothing (more) craftable anywhere: no use opening the menu again for a while,
            // slots free or not. Unless a category wouldn't show: then look again soon.
            if trip.skipped {
                self.recipes = None;
                self.craft_next = Some(now + CRAFT_SKIPPED_WAIT);
            } else {
                self.craft_next = Some(now + NOTHING_TO_CRAFT_WAIT);
            }
            if trip.started == 0 {
                self.notes.push(format!(
                    "Nothing in the crafting menu can be crafted with what is on hand; looking \
                     again in {} min",
                    self.craft_next
                        .map_or(0, |t| t.saturating_duration_since(now).as_secs() / 60)
                ));
            }
        }
        let at = close.filter(|&at| !self.cooling(at, now))?;
        self.forgive_trip_click();
        Some(click(at, "Closing the crafting menu".into(), Intent::Close))
    }

    /// The next click of the current errand, if one is running and its screen is up.
    fn errand_step(&mut self, r: &Reading, now: Instant) -> Option<Action> {
        let e = self.errand.as_mut()?;
        loop {
            let waited = now.saturating_duration_since(e.since);
            // The step before, its button still showing (see `LEAVES`), and whether to press it
            // again now.
            let unanswered = e
                .next
                .checked_sub(1)
                .and_then(|i| e.steps.get(i))
                .filter(|s| LEAVES.contains(&s.button))
                .and_then(|s| Some((s.intent, r.button(s.button)?)))
                .filter(|&(_, at)| !blocked_at(&self.blocked, at, now));
            let press_again = unanswered
                .filter(|_| {
                    waited >= PRESS_AGAIN_AFTER && !e.again && self.view_still >= VIEW_STILL_FOR
                })
                .map(|(intent, at)| Action::Click {
                    at,
                    why: e.name.to_string(),
                    intent,
                });
            let Some(s) = e.steps.get(e.next).copied() else {
                if press_again.is_some() {
                    self.errand_undo = Some(e.next);
                    return press_again;
                }
                if unanswered.is_some() && waited < PRESS_AGAIN_AFTER {
                    return Some(Action::Wait(format!("{}...", e.name)));
                }
                if e.steps == RECENTER {
                    self.recenter_fails = 0;
                }
                self.errand = None;
                return None;
            };
            let showing = r
                .button(s.button)
                .filter(|&at| !blocked_at(&self.blocked, at, now));
            let rested = waited >= s.settle / 5 && self.view_still >= VIEW_STILL_FOR;
            if showing.is_some() && waited < s.settle && !rested {
                return Some(Action::Wait(format!("{}...", e.name)));
            }
            if let Some(at) = showing {
                self.errand_undo = Some(e.next);
                if s.intent == Intent::QuestStart {
                    // A party is on its way: more may be free, no need to wait.
                    self.quest_next = None;
                }
                if !s.repeat {
                    e.next += 1;
                }
                e.since = now;
                return Some(Action::Click {
                    at,
                    why: e.name.to_string(),
                    intent: s.intent,
                });
            }
            // An optional (or repeating, now finished) step isn't showing: move on if the
            // step after it is.
            if (s.optional || s.repeat)
                && e.steps
                    .get(e.next + 1)
                    .is_some_and(|n| r.button(n.button).is_some())
            {
                e.next += 1;
                continue;
            }
            if s.optional && e.next + 1 == e.steps.len() {
                self.errand = None;
                return None;
            }
            if press_again.is_some() {
                self.errand_undo = Some(e.next);
                return press_again;
            }
            // (A screen that came to rest without the button won't grow it.)
            let stuck = waited >= ERRAND_STILL_GIVE_UP
                && self.view_still >= ERRAND_STILL_GIVE_UP
                && r.recognized();
            // (The dialog is up, not the list of areas behind it.)
            let no_explore = s.button == Button::Explore
                && waited >= NO_EXPLORE_AFTER
                && self.view_still >= VIEW_STILL_FOR
                && r.button(Button::Close).is_some()
                && r.button(Button::QuestArea).is_none();
            if waited >= ERRAND_STEP_TIMEOUT || stuck || no_explore {
                self.end_errand();
                return None;
            }
            return Some(Action::Wait(format!("{}...", e.name)));
        }
    }
}

/// Two taps (or bubbles) a bubble's bob apart, or less: the same bubble.
fn same_bubble(a: (u32, u32), b: (u32, u32)) -> bool {
    a.0.abs_diff(b.0) < 30 && a.1.abs_diff(b.1) < 30
}

/// Is `at` near a spot in `blocked` (spots left alone, and since when) that is still blocked?
fn blocked_at(blocked: &[((u32, u32), Instant)], at: (u32, u32), now: Instant) -> bool {
    blocked
        .iter()
        .any(|&(p, t)| now.duration_since(t) < BLOCKED_FOR && near(p, at))
}

/// Does the tutorial arrow point at this bubble?
fn along(a: vision::Arrow, b: &Bubble) -> bool {
    let (dx, dy) = a.dir.step();
    let (vx, vy) = (
        b.center.0 as i32 - a.tip.0 as i32,
        b.center.1 as i32 - a.tip.1 as i32,
    );
    let ahead = vx * dx + vy * dy;
    let side = (vx * dy - vy * dx).abs();
    (0..200).contains(&ahead) && (side as f32) < 60.0 * b.scale
}

pub mod vision {
    //! Pure-Rust vision: turn a captured frame into a `Reading` of what is on screen.
    //!
    //! Every frame is first resized into "work" space: the scale at which the game's UI is as big
    //! as it is in a 960x540 window. Shop Titans (Unity) scales its UI by about
    //! `(width / 1920)^0.9 * (height / 1080)^0.1` (measured: a 958x1000 window draws UI at 0.53x),
    //! so a 16:9 window becomes exactly 960x540 and other shapes keep their aspect. UI templates then match at one scale
    //! at any window size; UI is found in zones anchored to the window edges, like the game
    //! anchors it.
    //! Elements are found with zero-mean normalized cross-correlation (ZNCC) over RGB, searched
    //! coarse-to-fine. Templates live in `app/backEnd/templates.png` and were cropped from
    //! work-space captures of the real game.

    use crate::game::screen::Frame;
    use crate::types::Furniture;

    /// Work space for a 16:9 window. Other aspect ratios keep the shorter side scaled to match.
    pub const WORK_W: u32 = 960;
    pub const WORK_H: u32 = 540;

    /// A Steam purchase window (real money) is over the game. Live, v0.4.4 in testing: one
    /// opened over the game ("Tasteful item bundle!", $29.99) and the bot tapped it 47 times as
    /// a story dialog until a restart. Known by the straight edges between its flat window bars,
    /// which no game scene has (a quest's battle in an ice cave is dark slate-blue all over
    /// too), and Steam's dark slate (or grey) filling the stretch they span: whatever the
    /// window's size and place.
    pub fn steam_window(f: &Frame) -> bool {
        let (w, h) = (f.width, f.height);
        if w < 64 || h < 64 || f.rgba.len() < (w * h * 4) as usize {
            return false;
        }
        let at = |x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            [f.rgba[i] as i32, f.rgba[i + 1] as i32, f.rgba[i + 2] as i32]
        };
        let edges = bar_edges(f);
        if edges.len() < 3 {
            return false;
        }
        // The stretch the edges span: the window (its bars, at least).
        let (x0, x1) = (
            edges.iter().map(|e| e.0).min().unwrap_or(0),
            edges.iter().map(|e| e.1).max().unwrap_or(0),
        );
        let (y0, y1) = (
            edges.iter().map(|e| e.2).min().unwrap_or(0),
            edges.iter().map(|e| e.2).max().unwrap_or(0),
        );
        if (x1 - x0) * 5 < w || (y1 - y0) * 10 < h {
            return false;
        }
        let (cols, rows) = (24u32, 16u32);
        let hit = (0..rows)
            .flat_map(|yi| (0..cols).map(move |xi| (xi, yi)))
            .filter(|&(xi, yi)| {
                steam_dark(at(x0 + (x1 - x0) * xi / cols, y0 + (y1 - y0) * yi / rows))
            })
            .count() as u32;
        hit * 100 >= cols * rows * 60
    }

    /// Steam's window colours: dark slate-blue or grey, not the black of a letterbox or of a
    /// screen dimmed behind a window.
    fn steam_dark([r, g, b]: [i32; 3]) -> bool {
        r.max(g).max(b) >= 18 && r < 60 && g < 75 && b < 100 && b + 2 >= r && g + 2 >= r
    }

    /// Straight edges between Steam's flat window bars: a row with a run of one even Steam
    /// colour across at least 20% of the frame's width, right next to another such row of a
    /// different colour along most of it. A game scene's dark, even patches (a dimmed cave)
    /// shade off softly instead. Each edge: where it starts and ends across, and its row.
    fn bar_edges(f: &Frame) -> Vec<(u32, u32, u32)> {
        let (w, h) = (f.width, f.height);
        let at = |x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            [f.rgba[i] as i32, f.rgba[i + 1] as i32, f.rgba[i + 2] as i32]
        };
        let samples = 120u32;
        // Each row's longest even run: (first sample, past the last, colour).
        let runs: Vec<Option<(u32, u32, [i32; 3])>> = (h * 3 / 100..h * 97 / 100)
            .map(|y| {
                let (mut start, mut from, mut run) = ([0; 3], 0u32, 0u32);
                let mut best: Option<(u32, u32, [i32; 3])> = None;
                for k in 0..samples {
                    let p = at(w * (2 + k * 96 / samples) / 100, y);
                    if run > 0 && (0..3).all(|c| (p[c] - start[c]).abs() <= 1) {
                        run += 1;
                    } else if steam_dark(p) {
                        (start, from, run) = (p, k, 1);
                    } else {
                        run = 0;
                    }
                    if run > best.map_or(0, |(a, b, _)| b - a) {
                        best = Some((from, k + 1, start));
                    }
                }
                best.filter(|&(a, b, _)| (b - a) * 100 >= samples * 20)
            })
            .collect();
        // An edge: two even rows of one colour, then (past a row for the edge itself) two of
        // another, along most of the same stretch. A soft shading (each row a shade off the one
        // before) is no edge.
        let same = |a: [i32; 3], b: [i32; 3], d: i32| (0..3).all(|c| (a[c] - b[c]).abs() <= d);
        let mut edges = Vec::new();
        let mut last_edge = None;
        let top = h * 3 / 100;
        let x_of = |k: u32| w * (2 + k * 96 / samples) / 100;
        for (i, rows) in runs.windows(5).enumerate() {
            let [Some(a), Some(a2), _, Some(b), Some(b2)] =
                [rows[0], rows[1], rows[2], rows[3], rows[4]]
            else {
                continue;
            };
            let overlap = a.1.min(b.1).saturating_sub(a.0.max(b.0));
            if same(a.2, a2.2, 1)
                && same(b.2, b2.2, 1)
                && !same(a.2, b.2, 5)
                && overlap * 100 >= samples * 15
            {
                if last_edge.is_none_or(|l| i > l + 3) {
                    let (from, to) = (a.0.max(b.0), a.1.min(b.1));
                    edges.push((x_of(from), x_of(to - 1), top + i as u32 + 2));
                }
                last_edge = Some(i);
            }
        }
        edges
    }

    /// Size of the work-space version of a `w` x `h` window.
    pub fn work_size(w: u32, h: u32) -> (u32, u32) {
        let (w1, h1) = (w.max(1) as f64, h.max(1) as f64);
        let ui = (0.9 * (w1 / 1920.0).ln() + 0.1 * (h1 / 1080.0).ln()).exp();
        let k = 0.5 / ui;
        (
            ((w as f64 * k).round() as u32).max(1),
            ((h as f64 * k).round() as u32).max(1),
        )
    }

    /// An RGB image.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Image {
        pub w: u32,
        pub h: u32,
        pub px: Vec<[u8; 3]>,
    }

    impl Image {
        pub fn from_rgba(w: u32, h: u32, rgba: &[u8]) -> Self {
            let px = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .take((w * h) as usize)
                .map(|p| [p[0], p[1], p[2]])
                .collect();
            Self { w, h, px }
        }

        /// A captured frame resized into work space.
        pub fn from_frame(frame: &Frame) -> Self {
            Self::from_rgba(frame.width, frame.height, &frame.rgba).to_work()
        }

        pub fn decode_png(bytes: &[u8]) -> Result<Self, String> {
            let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
                .map_err(|e| e.to_string())?
                .to_rgba8();
            Ok(Self::from_rgba(img.width(), img.height(), img.as_raw()))
        }

        pub fn load_png(path: &std::path::Path) -> Result<Self, String> {
            Self::decode_png(&std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?)
        }

        pub fn save_png(&self, path: &std::path::Path) -> Result<(), String> {
            let raw: Vec<u8> = self.px.iter().flatten().copied().collect();
            image::RgbImage::from_raw(self.w, self.h, raw)
                .ok_or("bad image size")?
                .save_with_format(path, image::ImageFormat::Png)
                .map_err(|e| e.to_string())
        }

        pub fn get(&self, x: u32, y: u32) -> [u8; 3] {
            self.px[(y * self.w + x) as usize]
        }

        /// Resize to work space (a no-op if already that size).
        pub fn to_work(&self) -> Self {
            let (w, h) = work_size(self.w, self.h);
            if (self.w, self.h) == (w, h) {
                self.clone()
            } else {
                self.resize(w, h)
            }
        }

        /// Area-average resize (good for shrinking; plain sampling when growing). A big image
        /// is shared out to the reading threads ([`pool`]): never resize one inside a lock the
        /// reading threads may wait on (a thread waiting for the pool picks up other reading
        /// work meanwhile, which may want that lock).
        pub fn resize(&self, w: u32, h: u32) -> Self {
            let (sw, sh) = (self.w as usize, self.h as usize);
            let (w, h) = (w as usize, h as usize);
            // Source span [start, end) of output column/row i.
            let span = |i: usize, n: usize, src: usize| {
                let a = i * src / n;
                let b = ((i + 1) * src).div_ceil(n).max(a + 1).min(src);
                (a.min(src - 1), b)
            };
            let cols: Vec<(usize, usize)> = (0..w).map(|x| span(x, w, sw)).collect();
            let mut px = vec![[0u8; 3]; w * h];
            // Dividing by a source area `n` is most of the work: times 2^32 / n, rounded up,
            // instead. (The same for every sum there can be, under 256 n, while n is under 4096.)
            let widest = cols.iter().map(|&(a, b)| b - a).max().unwrap_or(1);
            let tallest = (0..h).map(|y| span(y, h, sh)).map(|(a, b)| b - a).max();
            let most = widest * tallest.unwrap_or(1);
            let shares: Vec<u64> = (0..=most.min(4095) as u64)
                .map(|n| (1u64 << 32).div_ceil(n.max(1)))
                .collect();
            // Output rows `first..` into `out` (whole rows): each one's source rows summed down
            // every column, then across each output pixel's columns.
            let rows = |first: usize, out: &mut [[u8; 3]]| {
                let src = self.px.as_flattened();
                let mut down = vec![0u32; sw * 3];
                for (i, line) in out.chunks_mut(w).enumerate() {
                    let (y0, y1) = span(first + i, h, sh);
                    down.fill(0);
                    for sy in y0..y1 {
                        for (d, &p) in down.iter_mut().zip(&src[sy * sw * 3..][..sw * 3]) {
                            *d += p as u32;
                        }
                    }
                    for (o, &(x0, x1)) in line.iter_mut().zip(&cols) {
                        let mut a = [0u32; 3];
                        for p in down[x0 * 3..x1 * 3].as_chunks::<3>().0 {
                            a[0] += p[0];
                            a[1] += p[1];
                            a[2] += p[2];
                        }
                        let n = ((y1 - y0) * (x1 - x0)) as u32;
                        *o = match shares.get(n as usize) {
                            Some(&share) => a.map(|v| (((v + n / 2) as u64 * share) >> 32) as u8),
                            None => a.map(|v| ((v + n / 2) / n) as u8),
                        };
                    }
                }
            };
            // A whole frame is worth a few threads (templates and crops are not).
            let threads = if sw * sh >= 200_000 && h >= 64 {
                pool().current_num_threads().min(4)
            } else {
                1
            };
            if threads <= 1 || w == 0 {
                rows(0, &mut px);
            } else {
                let per = h.div_ceil(threads);
                pool().in_place_scope(|s| {
                    for (i, chunk) in px.chunks_mut(per * w).enumerate() {
                        let rows = &rows;
                        s.spawn(move |_| rows(i * per, chunk));
                    }
                });
            }
            Self {
                w: w as u32,
                h: h as u32,
                px,
            }
        }

        pub fn crop(&self, r: Rect) -> Self {
            let r = r.clamp(self.w, self.h);
            let mut px = Vec::with_capacity((r.w * r.h) as usize);
            for y in r.y..r.y + r.h {
                px.extend_from_slice(&self.px[(y * self.w + r.x) as usize..][..r.w as usize]);
            }
            Self { w: r.w, h: r.h, px }
        }

        pub fn flip_h(&self) -> Self {
            let mut px = Vec::with_capacity(self.px.len());
            for y in 0..self.h {
                for x in (0..self.w).rev() {
                    px.push(self.get(x, y));
                }
            }
            Self {
                w: self.w,
                h: self.h,
                px,
            }
        }

        /// Rotate 90 degrees clockwise.
        pub fn rotate_cw(&self) -> Self {
            let (w, h) = (self.h, self.w);
            let mut px = Vec::with_capacity(self.px.len());
            for y in 0..h {
                for x in 0..w {
                    px.push(self.get(y, self.h - 1 - x));
                }
            }
            Self { w, h, px }
        }
    }

    /// An axis-aligned rectangle in work-space pixels.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Rect {
        pub x: u32,
        pub y: u32,
        pub w: u32,
        pub h: u32,
    }

    impl Rect {
        pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
            Self { x, y, w, h }
        }

        pub const ALL: Rect = Rect::new(0, 0, u32::MAX / 4, u32::MAX / 4);

        pub fn clamp(self, w: u32, h: u32) -> Self {
            let x = self.x.min(w);
            let y = self.y.min(h);
            Self {
                x,
                y,
                w: self.w.min(w - x),
                h: self.h.min(h - y),
            }
        }

        pub fn center(&self) -> (u32, u32) {
            (self.x + self.w / 2, self.y + self.h / 2)
        }

        pub fn contains(&self, x: u32, y: u32) -> bool {
            x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
        }

        /// Grow by `m` on every side.
        pub fn pad(&self, m: u32) -> Self {
            Self {
                x: self.x.saturating_sub(m),
                y: self.y.saturating_sub(m),
                w: self.w + 2 * m,
                h: self.h + 2 * m,
            }
        }
    }

    impl Image {
        /// Luminance copied into all three channels, so colour differences are ignored.
        pub fn to_gray(&self) -> Self {
            let px = self
                .px
                .iter()
                .map(|&p| {
                    let l = luma(p);
                    [l, l, l]
                })
                .collect();
            Self {
                w: self.w,
                h: self.h,
                px,
            }
        }
    }

    fn luma(p: [u8; 3]) -> u8 {
        ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8
    }

    // ---------------------------------------------------------------------------------------
    // Template matching: zero-mean normalized cross-correlation (ZNCC), coarse to fine.
    //
    // A frame is kept as a small pyramid (work size, 1/2, 1/4) of channel planes. A template is
    // first searched exhaustively at the coarsest level it still has some detail at, then each
    // promising spot is refined one level at a time, so a full-resolution score is only ever
    // computed at a handful of places. The exhaustive pass works a row at a time: every template
    // pixel adds its share to a whole row of positions, a loop the compiler vectorizes.

    /// Coarsest pyramid level used (each level halves the size).
    const LEVELS: usize = 3;
    /// How much lower than the final threshold a coarse score may be and still be refined.
    const COARSE_MARGIN: [f32; LEVELS] = [0.0, 0.2, 0.3];
    /// Most candidates refined per template search.
    const MAX_CANDIDATES: usize = 12;
    /// Most candidates refined for a UI element (one is expected on screen).
    const MAX_UI_CANDIDATES: usize = 4;

    /// One pyramid level of a frame: a plane per channel (1 for gray, 3 for colour) holding
    /// `pixel - 128`, their squares (for masked templates), and integral images of the sum and
    /// squared sum over all channels (O(1) window statistics for unmasked templates).
    struct Plane {
        w: usize,
        h: usize,
        ch: Vec<Vec<f32>>,
        /// Squares of `ch`, built when a masked template first needs them.
        sq: std::sync::OnceLock<Vec<Vec<f32>>>,
        /// The plane as whole numbers, built when a rough pass first needs them.
        whole: std::sync::OnceLock<Whole>,
        /// The integral images of the sum and the squared sum, built when an unmasked template
        /// first needs them.
        integrals: std::sync::OnceLock<(Vec<f64>, Vec<f64>)>,
        /// What it is searched with.
        simd: Simd,
    }

    impl Plane {
        fn from_image(img: &Image, gray: bool, simd: Simd) -> Self {
            let ch: Vec<Vec<f32>> = if gray {
                vec![img.px.iter().map(|&p| luma(p) as f32 - 128.0).collect()]
            } else {
                (0..3)
                    .map(|c| img.px.iter().map(|p| p[c] as f32 - 128.0).collect())
                    .collect()
            };
            Self::from_channels(img.w as usize, img.h as usize, ch, simd)
        }

        /// `img` at half its size (what [`Self::half`] of its own plane would be, without
        /// making that one: most of the time the planes took went into it, and it is only ever
        /// looked at in small pieces, see [`Canvas::scores`]).
        fn from_image_half(img: &Image, gray: bool, simd: Simd) -> Self {
            let (sw, w, h) = (img.w as usize, img.w as usize / 2, img.h as usize / 2);
            let mut ch = vec![vec![0f32; w * h]; if gray { 1 } else { 3 }];
            // Four pixels' values, less 128 each, over four.
            let mean = |sum: u32| (sum as f32 - 512.0) * 0.25;
            for y in 0..h {
                let r0 = img.px[2 * y * sw..][..2 * w].as_chunks::<2>().0;
                let r1 = img.px[(2 * y + 1) * sw..][..2 * w].as_chunks::<2>().0;
                for (c, ch) in ch.iter_mut().enumerate() {
                    let value = |p: [u8; 3]| (if gray { luma(p) } else { p[c] }) as u32;
                    for ((o, a), b) in ch[y * w..][..w].iter_mut().zip(r0).zip(r1) {
                        *o = mean(value(a[0]) + value(a[1]) + value(b[0]) + value(b[1]));
                    }
                }
            }
            Self::from_channels(w, h, ch, simd)
        }

        fn from_channels(w: usize, h: usize, ch: Vec<Vec<f32>>, simd: Simd) -> Self {
            Self {
                w,
                h,
                ch,
                simd,
                sq: std::sync::OnceLock::new(),
                whole: std::sync::OnceLock::new(),
                integrals: std::sync::OnceLock::new(),
            }
        }

        fn integrals(&self) -> &(Vec<f64>, Vec<f64>) {
            self.integrals.get_or_init(|| self.sum_up())
        }

        fn sum_up(&self) -> (Vec<f64>, Vec<f64>) {
            let (w, h, ch) = (self.w, self.h, &self.ch);
            let s = w + 1;
            let mut isum = vec![0f64; s * (h + 1)];
            let mut isq = vec![0f64; s * (h + 1)];
            let (mut rs, mut rq) = (vec![0f32; w], vec![0f32; w]);
            for y in 0..h {
                rs.fill(0.0);
                rq.fill(0.0);
                for c in ch {
                    for ((a, b), &v) in rs.iter_mut().zip(rq.iter_mut()).zip(&c[y * w..][..w]) {
                        *a += v;
                        *b += v * v;
                    }
                }
                let (mut accs, mut accq) = (0f64, 0f64);
                let (prev, row) = isum.split_at_mut((y + 1) * s);
                let (prevq, rowq) = isq.split_at_mut((y + 1) * s);
                for x in 0..w {
                    accs += rs[x] as f64;
                    accq += rq[x] as f64;
                    row[x + 1] = prev[y * s + x + 1] + accs;
                    rowq[x + 1] = prevq[y * s + x + 1] + accq;
                }
            }
            (isum, isq)
        }

        fn sq(&self) -> &[Vec<f32>] {
            self.sq.get_or_init(|| {
                self.ch
                    .iter()
                    .map(|c| c.iter().map(|v| v * v).collect())
                    .collect()
            })
        }

        /// The next level: half the size, each pixel the mean of a 2x2 block.
        fn half(&self) -> Self {
            let (w, h) = (self.w / 2, self.h / 2);
            let ch = self
                .ch
                .iter()
                .map(|c| {
                    let mut out = Vec::with_capacity(w * h);
                    for y in 0..h {
                        let r0 = &c[2 * y * self.w..][..2 * w];
                        let r1 = &c[(2 * y + 1) * self.w..][..2 * w];
                        for x in 0..w {
                            out.push(
                                (r0[2 * x] + r0[2 * x + 1] + r1[2 * x] + r1[2 * x + 1]) * 0.25,
                            );
                        }
                    }
                    out
                })
                .collect();
            Self::from_channels(w, h, ch, self.simd)
        }

        /// ZNCC of `t` with its top-left at every position in `at` (which must keep the
        /// template inside the plane), row-major.
        fn scores(&self, t: &Prep, at: Rect) -> Vec<f32> {
            let (x0, y0, cols, rows) = (at.x as usize, at.y as usize, at.w as usize, at.h as usize);
            debug_assert!(x0 + cols + t.w - 1 <= self.w && y0 + rows + t.h - 1 <= self.h);
            let w = self.w;
            let sq: &[Vec<f32>] = if t.masked { self.sq() } else { &[] };
            // (The kernel's loads rely on these: every point's channel is there, as long as
            // the plane; and no point is past `reach`, which `Prep::new` made sure of.)
            let len = w * self.h;
            assert!(
                self.ch.iter().chain(sq).all(|c| c.len() >= len)
                    && t.pts
                        .iter()
                        .all(|p| p.0 < self.ch.len() && (!t.masked || p.0 < sq.len()))
            );
            let k = Kernel {
                simd: self.simd,
                ch: &self.ch,
                sq,
                pts: &t.pts,
                vals: &t.vals,
                reach: (t.h - 1) * w + t.w - 1,
                w,
                len: w * self.h,
            };
            let grid = |on: bool| {
                if on {
                    vec![0f32; cols * rows]
                } else {
                    Vec::new()
                }
            };
            let mut sums = Sums {
                num: grid(true),
                s: grid(t.masked),
                q: grid(t.masked),
                cols,
            };
            k.sum_all(at, t.masked, &mut sums);
            let Sums {
                num: mut out, s, q, ..
            } = sums;
            match self.simd {
                // SAFETY: this CPU has AVX2 (see [`Simd`]).
                #[cfg(target_arch = "x86_64")]
                Simd::Avx2 => unsafe { self.finish_avx2(t, at, &mut out, &s, &q) },
                _ => self.finish(t, at, &mut out, &s, &q),
            }
            out
        }

        /// [`Self::finish`] built for AVX2 (the same arithmetic, on wider vectors).
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = "avx2")]
        unsafe fn finish_avx2(&self, t: &Prep, at: Rect, out: &mut [f32], s: &[f32], q: &[f32]) {
            self.finish(t, at, out, s, q)
        }

        /// Each position's score from its template sum (in `out`, replaced by the score) and
        /// the sum and squared sum of the pixels under the template: masked, `s` and `q` (see
        /// [`Sums`]); else from the integral images. A row at a time, a loop the compiler
        /// vectorizes.
        #[inline(always)]
        fn finish<'a>(&'a self, t: &Prep, at: Rect, out: &mut [f32], s: &[f32], q: &[f32]) {
            let (x0, y0, cols) = (at.x as usize, at.y as usize, at.w as usize);
            let score = |num: f32, sum: f64, sq: f64| {
                let var = sq - sum * sum / t.n;
                if var < t.n || t.norm < 1.0 {
                    0.0
                } else {
                    (num as f64 / (var.sqrt() * t.norm)) as f32
                }
            };
            let st = self.w + 1;
            let (isum, isq) = if t.masked {
                (&[][..], &[][..])
            } else {
                let (sum, sq) = self.integrals();
                (&sum[..], &sq[..])
            };
            for (y, row) in out.chunks_mut(cols.max(1)).enumerate() {
                if t.masked {
                    let (s, q) = (&s[y * cols..][..cols], &q[y * cols..][..cols]);
                    for ((o, &s), &q) in row.iter_mut().zip(s).zip(q) {
                        *o = score(*o, s as f64, q as f64);
                    }
                    continue;
                }
                // The window's sums: bottom right + top left - top right - bottom left.
                let (top, bottom) = ((y0 + y) * st + x0, (y0 + y + t.h) * st + x0);
                let (tw, n) = (t.w, cols);
                let corners = |i: &'a [f64]| {
                    (
                        &i[bottom + tw..][..n],
                        &i[top..][..n],
                        &i[top + tw..][..n],
                        &i[bottom..][..n],
                    )
                };
                let (a, b, c, d) = corners(isum);
                let (aq, bq, cq, dq) = corners(isq);
                for (x, o) in row.iter_mut().enumerate() {
                    let sum = a[x] + b[x] - c[x] - d[x];
                    let sq = aq[x] + bq[x] - cq[x] - dq[x];
                    *o = score(*o, sum, sq);
                }
            }
        }

        /// [`Self::scores`] (this plane being pyramid level `level`) for a search that drops
        /// every score under `floor`: such a one may read -1 instead; every other is the same to
        /// the last bit. Each position is scored roughly first (see [`RoughPass`]), and exactly
        /// only where that may reach `floor`: a handful of the tens of thousands on a frame.
        fn scores_from(&self, t: &Prep, at: Rect, floor: f32, level: usize) -> Vec<f32> {
            let Some(rough) = t
                .rough
                .as_ref()
                .filter(|r| floor as f64 >= r.slack + ROUGH_FLOOR)
            else {
                return self.scores(t, at);
            };
            let pass = RoughPass {
                p: self,
                t,
                rough,
                whole: self.whole.get_or_init(|| Whole::new(self, level)),
                floor,
            };
            let (cols, rows) = (at.w as usize, at.h as usize);
            let mut out = vec![-1f32; cols * rows];
            let mut sums = vec![0i32; cols * ROUGH_ROWS];
            let mut may = vec![false; cols];
            for y in (0..rows).step_by(ROUGH_ROWS) {
                let strip = ROUGH_ROWS.min(rows - y);
                let from = (at.y as usize + y) * self.w + at.x as usize;
                pass.sum(from, cols, strip, &mut sums);
                for (row, sums) in sums.chunks(cols).take(strip).enumerate() {
                    pass.may_reach(from + row * self.w, sums, &mut may);
                    // Each run of positions left, exactly.
                    let mut x = 0;
                    while let Some(skip) = may[x..].iter().position(|&m| m) {
                        x += skip;
                        let n = may[x..].iter().take_while(|&&m| m).count();
                        let run = Rect::new(at.x + x as u32, at.y + (y + row) as u32, n as u32, 1);
                        out[(y + row) * cols + x..][..n].copy_from_slice(&self.scores(t, run));
                        x += n;
                    }
                }
            }
            out
        }
    }

    /// The vector instructions the template sums are run with. Only ever one this CPU has: they
    /// come from [`simd`] and [`simd_ways`] alone.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Simd {
        #[cfg(target_arch = "x86_64")]
        Avx2,
        #[cfg(target_arch = "x86_64")]
        Sse2,
        /// None in particular: the only one off x86, and there only compared with the others.
        Plain,
    }

    /// Every one of [`Simd`] this CPU has, the one searches use first.
    fn simd_ways() -> Vec<Simd> {
        let mut ways = vec![simd()];
        #[cfg(target_arch = "x86_64")]
        if simd() != Simd::Sse2 {
            ways.push(Simd::Sse2);
        }
        if simd() != Simd::Plain {
            ways.push(Simd::Plain);
        }
        ways
    }

    /// The widest of [`Simd`] this CPU has (found once). Every one computes the same sums.
    #[cfg(target_arch = "x86_64")]
    fn simd() -> Simd {
        static FOUND: std::sync::OnceLock<Simd> = std::sync::OnceLock::new();
        *FOUND.get_or_init(|| {
            if std::is_x86_feature_detected!("avx2") {
                Simd::Avx2
            } else {
                Simd::Sse2
            }
        })
    }

    /// The widest of [`Simd`] this CPU has.
    #[cfg(not(target_arch = "x86_64"))]
    fn simd() -> Simd {
        Simd::Plain
    }

    /// A template's points over a plane's channels: the sums ZNCC needs at each position.
    struct Kernel<'a> {
        simd: Simd,
        ch: &'a [Vec<f32>],
        /// The channels' squares (masked templates only).
        sq: &'a [Vec<f32>],
        /// Each point's channel, and its place (row, column) from a position's top-left.
        pts: &'a [(usize, usize, usize)],
        vals: &'a [f32],
        /// The furthest a point is from a position's top-left, in a channel.
        reach: usize,
        /// The plane's width, and each channel's length.
        w: usize,
        len: usize,
    }

    /// [`Kernel`] sums over a grid of positions, `cols` wide.
    struct Sums {
        /// Of `value * pixel` over the template's points.
        num: Vec<f32>,
        /// Masked templates: of the pixels under the points, and of their squares.
        s: Vec<f32>,
        q: Vec<f32>,
        cols: usize,
    }

    /// Adds up a block of `R` rows by `V` vectors of positions: the template's sum of
    /// `value * pixel` at each and, `M` (masked), the sum and squared sum of the pixels under
    /// its points. Each sum adds the points in their order, exactly as one position at a time
    /// would; the block only lets one pixel load serve a vector of positions. The first `take`
    /// positions of each row are stored, into the grid from `i` on (a block may run past the
    /// last position where the plane goes on, its extra sums dropped). `$v` is the vector type
    /// of `$n` lanes and the rest its intrinsics (multiply and add, never fused).
    #[cfg(target_arch = "x86_64")]
    macro_rules! sum_block {
        ($(#[$attr:meta])* $name:ident, $v:ty, $n:expr,
         $zero:ident, $set1:ident, $loadu:ident, $storeu:ident, $add:ident, $mul:ident) => {
            $(#[$attr])*
            unsafe fn $name<const R: usize, const V: usize, const M: bool>(
                k: &Kernel,
                at: usize,
                i: usize,
                take: usize,
                out: &mut Sums,
            ) {
                use std::arch::x86_64::*;
                assert!(at + (R - 1) * k.w + k.reach + V * $n <= k.len && take <= V * $n);
                let (mut chp, mut sqp) = ([std::ptr::null::<f32>(); 3], [std::ptr::null::<f32>(); 3]);
                for (p, c) in chp.iter_mut().zip(k.ch) {
                    *p = c.as_ptr();
                }
                for (p, c) in sqp.iter_mut().zip(k.sq) {
                    *p = c.as_ptr();
                }
                // SAFETY (every load): the assert above keeps it inside the channel (every
                // point is at most `reach` on, and each channel and its square is `len` long).
                unsafe {
                    let mut num: [[$v; V]; R] = [[$zero(); V]; R];
                    let (mut s, mut q) = (num, num);
                    for (&(c, dy, dx), &tv) in k.pts.iter().zip(k.vals) {
                        let off = dy * k.w + dx;
                        let tv = $set1(tv);
                        let p = chp[c].add(at + off);
                        for r in 0..R {
                            for j in 0..V {
                                let v = $loadu(p.add(r * k.w + j * $n));
                                num[r][j] = $add(num[r][j], $mul(tv, v));
                                if M {
                                    let v2 = $loadu(sqp[c].add(at + off + r * k.w + j * $n));
                                    s[r][j] = $add(s[r][j], v);
                                    q[r][j] = $add(q[r][j], v2);
                                }
                            }
                        }
                    }
                    let mut lanes = [[0f32; $n]; V];
                    let mut store = |grid: &mut Vec<f32>, sums: &[[$v; V]; R]| {
                        for (r, row) in sums.iter().enumerate() {
                            for (l, &v) in lanes.iter_mut().zip(row) {
                                $storeu(l.as_mut_ptr(), v);
                            }
                            let at = i + r * out.cols;
                            grid[at..at + take].copy_from_slice(&lanes.as_flattened()[..take]);
                        }
                    };
                    store(&mut out.num, &num);
                    if M {
                        store(&mut out.s, &s);
                        store(&mut out.q, &q);
                    }
                }
            }
        };
    }

    #[cfg(target_arch = "x86_64")]
    sum_block!(
        #[target_feature(enable = "avx2")]
        sum_avx2,
        __m256,
        8,
        _mm256_setzero_ps,
        _mm256_set1_ps,
        _mm256_loadu_ps,
        _mm256_storeu_ps,
        _mm256_add_ps,
        _mm256_mul_ps
    );
    #[cfg(target_arch = "x86_64")]
    sum_block!(
        sum_sse2,
        __m128,
        4,
        _mm_setzero_ps,
        _mm_set1_ps,
        _mm_loadu_ps,
        _mm_storeu_ps,
        _mm_add_ps,
        _mm_mul_ps
    );

    impl Kernel<'_> {
        /// Every sum at every position in `at` (in the plane's pixels), into `out`.
        fn sum_all(&self, at: Rect, masked: bool, out: &mut Sums) {
            // The block shapes `sum_with` asks for.
            #[cfg(target_arch = "x86_64")]
            macro_rules! blocks {
                ($f:ident, $n:expr) => {
                    self.sum_with(at, masked, out, $n, |r, v, m, at, i, take, out| {
                        // SAFETY: this CPU has the instructions (see [`Simd`]).
                        unsafe {
                            match (r, v, m) {
                                (2, 4, false) => $f::<2, 4, false>(self, at, i, take, out),
                                (1, 4, false) => $f::<1, 4, false>(self, at, i, take, out),
                                (4, 1, false) => $f::<4, 1, false>(self, at, i, take, out),
                                (1, 1, false) => $f::<1, 1, false>(self, at, i, take, out),
                                (1, 2, true) => $f::<1, 2, true>(self, at, i, take, out),
                                (2, 1, true) => $f::<2, 1, true>(self, at, i, take, out),
                                (1, 1, true) => $f::<1, 1, true>(self, at, i, take, out),
                                _ => unreachable!("no block of {r}x{v}"),
                            }
                        }
                    })
                };
            }
            match self.simd {
                #[cfg(target_arch = "x86_64")]
                Simd::Avx2 => blocks!(sum_avx2, 8),
                #[cfg(target_arch = "x86_64")]
                Simd::Sse2 => blocks!(sum_sse2, 4),
                Simd::Plain => self.sum_plain(at, masked, out),
            }
        }

        /// [`Self::sum_all`] in blocks of positions (see `sum_block`) of `n`-lane vectors:
        /// wide rows four vectors at a time, two rows together; what is left (and narrow
        /// areas) a vector at a time, four rows together. `block(R, V, masked, ...)` sums one.
        #[allow(clippy::type_complexity)]
        fn sum_with(
            &self,
            at: Rect,
            masked: bool,
            out: &mut Sums,
            n: usize,
            block: impl Fn(usize, usize, bool, usize, usize, usize, &mut Sums),
        ) {
            let (x0, y0, cols, rows) = (at.x as usize, at.y as usize, at.w as usize, at.h as usize);
            let (wide, tall) = if masked {
                ((1, 2), (2, 1))
            } else {
                ((2, 4), (4, 1))
            };
            let mut x = 0;
            while x < cols {
                let left = cols - x;
                let (rs, v) = if left >= wide.1 * n { wide } else { tall };
                let take = left.min(v * n);
                // A block may run past the last position only where the plane goes on.
                let fits = |y: usize, r: usize| {
                    (y0 + y + r - 1) * self.w + x0 + x + self.reach + v * n <= self.len
                };
                let mut y = 0;
                while y < rows {
                    let r = if rows - y >= rs && fits(y, rs) { rs } else { 1 };
                    let (p, i) = ((y0 + y) * self.w + x0 + x, y * cols + x);
                    if fits(y, r) {
                        block(r, v, masked, p, i, take, out);
                    } else {
                        // Past the plane's end: a position at a time.
                        for d in 0..take {
                            self.sum_one(p + d, i + d, masked, out);
                        }
                    }
                    y += r;
                }
                x += take;
            }
        }

        /// [`Self::sum_all`] a position at a time, in the same blocks as the vector paths.
        fn sum_plain(&self, at: Rect, masked: bool, out: &mut Sums) {
            self.sum_with(at, masked, out, 1, |r, _, m, at, i, take, out| {
                for row in 0..r {
                    for d in 0..take {
                        self.sum_one(at + row * self.w + d, i + row * out.cols + d, m, out);
                    }
                }
            });
        }

        /// The sums at the one position `at` (in the channels), into the grid at `i`.
        fn sum_one(&self, at: usize, i: usize, masked: bool, out: &mut Sums) {
            let (mut num, mut s, mut q) = (0f32, 0f32, 0f32);
            for (&(c, dy, dx), &tv) in self.pts.iter().zip(self.vals) {
                let off = dy * self.w + dx;
                let v = self.ch[c][at + off];
                num += tv * v;
                if masked {
                    s += v;
                    q += self.sq[c][at + off];
                }
            }
            out.num[i] = num;
            if masked {
                (out.s[i], out.q[i]) = (s, q);
            }
        }
    }

    // The rough pass: the template sums of a search over a wide area in whole numbers, several
    // times as fast as exactly (16-bit pixels and weights, two products an instruction), with a
    // proven limit on how far off a score can be. Only positions that may reach the search's
    // floor are then scored exactly, so what it finds is the same to the last bit.

    /// Positions summed at once (a multiple of 16), and rows of them.
    const ROUGH_COLS: usize = 32;
    const ROUGH_ROWS: usize = 2;
    /// Whole pixels kept past a channel's end, for sums that run on past the last position.
    const ROUGH_PAD: usize = 2 * ROUGH_COLS;
    /// The lowest floor (after a template's [`Rough::slack`]) worth a rough pass.
    const ROUGH_FLOOR: f64 = 0.1;
    /// A floor under every score: each is wanted exactly.
    const EVERY_SCORE: f32 = -1.0;
    /// Most a rounded sum of `f32`s can be off, per number added, as a share of the sum of
    /// their sizes.
    const SUM_ERR: f64 = 1.0 / (1u32 << 24) as f64;

    /// A plane's pixels as whole numbers: a pixel at pyramid level l is a multiple of 1/4^l.
    struct Whole {
        /// How many units a pixel value of 1 is.
        scale: f64,
        /// Per channel, with [`ROUGH_PAD`] zeros after it.
        ch: Vec<Vec<i16>>,
        /// Running sums (wrapping) of the pixels, and of their squares, over all channels
        /// together: a stretch's sum is the difference of its ends'. Built when a masked
        /// template first needs them.
        runs: std::sync::OnceLock<(Vec<i32>, Vec<u32>)>,
    }

    impl Whole {
        fn new(p: &Plane, level: usize) -> Self {
            let scale = (1u32 << (2 * level)) as f32;
            let ch = |c: &Vec<f32>| {
                let mut out = Vec::with_capacity(c.len() + ROUGH_PAD);
                out.extend(c.iter().map(|&v| (v * scale) as i16));
                out.resize(c.len() + ROUGH_PAD, 0);
                out
            };
            Self {
                scale: scale as f64,
                ch: p.ch.iter().map(ch).collect(),
                runs: std::sync::OnceLock::new(),
            }
        }

        fn runs(&self) -> &(Vec<i32>, Vec<u32>) {
            self.runs.get_or_init(|| {
                let len = self.ch.first().map_or(0, |c| c.len());
                let (mut sums, mut sqs) = (vec![0i32; len + 1], vec![0u32; len + 1]);
                let (mut s, mut q) = (0i32, 0u32);
                for i in 0..len {
                    for c in &self.ch {
                        let v = c[i] as i32;
                        s = s.wrapping_add(v);
                        q = q.wrapping_add((v * v) as u32);
                    }
                    (sums[i + 1], sqs[i + 1]) = (s, q);
                }
                (sums, sqs)
            })
        }
    }

    /// Two side-by-side template points: their channel, the left one's place (row, column) and
    /// both weights (0 for a pixel that doesn't count).
    type Pair = (usize, usize, usize, [i16; 2]);

    /// A template's weights ([`Prep::vals`]) as whole numbers, for the rough pass.
    struct Rough {
        pairs: Vec<Pair>,
        /// How many units a weight of 1 is.
        scale: f64,
        /// The most a rough score can be under the exact one.
        slack: f64,
        /// Masked templates: the stretches of pixels that count (row, first column, end).
        runs: Vec<(usize, usize, usize)>,
    }

    impl Rough {
        /// `None` where the sums could overflow. `level`: the pyramid level it is for.
        fn new(t: &Prep, level: usize) -> Option<Self> {
            // The biggest whole pixel, and the sums it lets a template have.
            let px = 128.0 * (1u32 << (2 * level)) as f64;
            let size: f64 = t.vals.iter().map(|&v| v.abs() as f64).sum();
            let most = t.vals.iter().fold(0f32, |m, v| m.max(v.abs())) as f64;
            let fits = i32::MAX as f64 / px - t.n;
            if t.norm < 1.0 || fits < t.n || (t.masked && t.n * px * px >= u32::MAX as f64) {
                return None;
            }
            let scale = (fits / size).min(i16::MAX as f64 / most);
            let mut grid =
                vec![[0i16; 2]; t.pts.iter().map(|p| p.0 + 1).max()? * t.h * t.w.div_ceil(2)];
            let mut on = vec![false; t.h * t.w];
            let (mut off, mut off_sq) = (0f64, 0f64);
            for (&(c, y, x), &v) in t.pts.iter().zip(&t.vals) {
                let whole = (v as f64 * scale).round();
                grid[(c * t.h + y) * t.w.div_ceil(2) + x / 2][x % 2] = whole as i16;
                on[y * t.w + x] = true;
                let d = v as f64 - whole / scale;
                off += d;
                off_sq += d * d;
            }
            let pairs = grid.iter().enumerate().filter(|(_, w)| **w != [0, 0]);
            let pairs = pairs.map(|(i, &w)| {
                let (row, half) = (i / t.w.div_ceil(2), i % t.w.div_ceil(2));
                (row / t.h, row % t.h, 2 * half, w)
            });
            let mut runs = Vec::new();
            for (y, row) in on.chunks(t.w).enumerate().filter(|_| t.masked) {
                let mut x = 0;
                while let Some(skip) = row[x..].iter().position(|&o| o) {
                    let x0 = x + skip;
                    x = x0 + row[x0..].iter().take_while(|&&o| o).count();
                    runs.push((y, x0, x));
                }
            }
            // How far off a score can be: the weights' rounding (as much as it lines up with
            // the pixels, and as their mean, at most 128, shifts it), and the exact score's own
            // (its sum's, at most SUM_ERR a point of |weights| * |pixels|; the pixels are at
            // most 129 times as big as their spread, or the score is 0; doubled, as a masked
            // template's spread is rounded too).
            let slack = off_sq.sqrt() / t.norm
                + 128.0 * off.abs() / (t.n.sqrt() * t.norm)
                + 2.0 * 129.0 * t.n * SUM_ERR;
            Some(Self {
                pairs: pairs.collect(),
                scale,
                slack,
                runs,
            })
        }
    }

    /// One template's rough pass over a plane: finds the positions that may score `floor`.
    struct RoughPass<'a> {
        p: &'a Plane,
        t: &'a Prep,
        rough: &'a Rough,
        whole: &'a Whole,
        floor: f32,
    }

    impl RoughPass<'_> {
        /// The rough template sums at `cols` positions from `from` (in a channel) on and, for
        /// `rows` over 1, those right below, into `out` (rows of `cols`).
        fn sum(&self, from: usize, cols: usize, rows: usize, out: &mut [i32]) {
            // (The sums run on past the last position to a whole block.)
            let last = from + (rows - 1 + self.t.h - 1) * self.p.w + cols + self.t.w;
            assert!(self.whole.ch.iter().all(|c| last + ROUGH_COLS <= c.len()));
            assert!(rows <= ROUGH_ROWS && out.len() >= rows * cols);
            for x in (0..cols).step_by(ROUGH_COLS) {
                let mut block = [[0i32; ROUGH_COLS]; ROUGH_ROWS];
                match self.p.simd {
                    // SAFETY: this CPU has AVX2 (see [`Simd`]), and the block is inside every
                    // channel (above).
                    #[cfg(target_arch = "x86_64")]
                    Simd::Avx2 => unsafe {
                        if rows == ROUGH_ROWS {
                            self.block_avx2::<ROUGH_ROWS>(from + x, &mut block);
                        } else {
                            self.block_avx2::<1>(from + x, &mut block);
                        }
                    },
                    _ => self.block_plain(from + x, rows, &mut block),
                }
                let n = ROUGH_COLS.min(cols - x);
                for (row, sums) in block.iter().take(rows).enumerate() {
                    out[row * cols + x..][..n].copy_from_slice(&sums[..n]);
                }
            }
        }

        /// The sums of one block, its first position at `from`: a loop the compiler vectorizes.
        fn block_plain(&self, from: usize, rows: usize, out: &mut [[i32; ROUGH_COLS]; ROUGH_ROWS]) {
            for (row, sums) in out.iter_mut().take(rows).enumerate() {
                for &(c, dy, dx, [a, b]) in &self.rough.pairs {
                    let px = &self.whole.ch[c][from + (row + dy) * self.p.w + dx..];
                    let px: &[i16; ROUGH_COLS + 1] = px.first_chunk().expect("inside the channel");
                    for (x, sum) in sums.iter_mut().enumerate() {
                        *sum += a as i32 * px[x] as i32 + b as i32 * px[x + 1] as i32;
                    }
                }
            }
        }

        /// [`Self::block_plain`] of `R` rows: one instruction multiplies 16 pixels by a pair's
        /// weights in turn and adds each two up, which is the pair's sum at every other
        /// position; the same a pixel on is the sum at those between.
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = "avx2")]
        unsafe fn block_avx2<const R: usize>(
            &self,
            from: usize,
            out: &mut [[i32; ROUGH_COLS]; ROUGH_ROWS],
        ) {
            use std::arch::x86_64::*;
            const V: usize = ROUGH_COLS / 16;
            // SAFETY: the caller keeps every pixel read inside the channels.
            unsafe {
                let mut even = [[_mm256_setzero_si256(); V]; R];
                let mut odd = even;
                for &(c, dy, dx, [a, b]) in &self.rough.pairs {
                    let weights = _mm256_set1_epi32((b as i32) << 16 | (a as u16) as i32);
                    let px = self.whole.ch[c].as_ptr().add(from + dy * self.p.w + dx);
                    for r in 0..R {
                        for v in 0..V {
                            let px = px.add(r * self.p.w + 16 * v);
                            let at = |d: usize| _mm256_loadu_si256(px.add(d).cast());
                            let (e, o) = (
                                _mm256_madd_epi16(at(0), weights),
                                _mm256_madd_epi16(at(1), weights),
                            );
                            even[r][v] = _mm256_add_epi32(even[r][v], e);
                            odd[r][v] = _mm256_add_epi32(odd[r][v], o);
                        }
                    }
                }
                for r in 0..R {
                    for v in 0..V {
                        let lo = _mm256_unpacklo_epi32(even[r][v], odd[r][v]);
                        let hi = _mm256_unpackhi_epi32(even[r][v], odd[r][v]);
                        let to = out[r][16 * v..][..16].as_mut_ptr();
                        _mm256_storeu_si256(to.cast(), _mm256_permute2x128_si256::<0x20>(lo, hi));
                        let to = to.add(8);
                        _mm256_storeu_si256(to.cast(), _mm256_permute2x128_si256::<0x31>(lo, hi));
                    }
                }
            }
        }

        /// Which positions of a row, the first at `from` (in a channel), may score the floor,
        /// from their rough sums.
        fn may_reach(&self, from: usize, sums: &[i32], may: &mut [bool]) {
            match self.p.simd {
                // SAFETY: this CPU has AVX2 (see [`Simd`]).
                #[cfg(target_arch = "x86_64")]
                Simd::Avx2 => unsafe { self.may_reach_avx2(from, sums, may) },
                _ => self.may_reach_plain(from, sums, may),
            }
        }

        /// [`Self::may_reach_plain`] built for AVX2.
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = "avx2")]
        unsafe fn may_reach_avx2(&self, from: usize, sums: &[i32], may: &mut [bool]) {
            self.may_reach_plain(from, sums, may);
        }

        /// [`Self::may_reach`], loops the compiler vectorizes.
        #[inline(always)]
        fn may_reach_plain(&self, from: usize, sums: &[i32], may: &mut [bool]) {
            let (p, t) = (self.p, self.t);
            let n = sums.len();
            let may = &mut may[..n];
            // A score is sum / (norm * sqrt(var)): it may reach the floor where
            // sum^2 >= (floor * norm)^2 * var (no square root or division).
            let least = (self.floor as f64 - self.rough.slack)
                * t.norm
                * self.rough.scale
                * self.whole.scale;
            let (least, share, err) = (least * least, 1.0 / t.n, t.n * SUM_ERR);
            let test = |num: i32, sum: f64, sq: f64| {
                // (A window this flat scores 0.)
                let (num, var) = (num as f64, sq - sum * sum * share);
                (num > 0.0)
                    & (var + err * sq >= t.n * 0.999)
                    & (num * num >= least * (var - err * sq))
            };
            if t.masked {
                let (run_sums, run_sqs) = self.whole.runs();
                let (mut s, mut q) = (vec![0i32; n], vec![0u32; n]);
                for &(dy, x0, x1) in &self.rough.runs {
                    let at = from + dy * p.w;
                    let (a, b) = (&run_sums[at + x0..][..n], &run_sums[at + x1..][..n]);
                    for ((s, &a), &b) in s.iter_mut().zip(a).zip(b) {
                        *s = s.wrapping_add(b.wrapping_sub(a));
                    }
                    let (a, b) = (&run_sqs[at + x0..][..n], &run_sqs[at + x1..][..n]);
                    for ((q, &a), &b) in q.iter_mut().zip(a).zip(b) {
                        *q = q.wrapping_add(b.wrapping_sub(a));
                    }
                }
                let k = 1.0 / self.whole.scale;
                for (((m, &num), &s), &q) in may.iter_mut().zip(sums).zip(&s).zip(&q) {
                    *m = test(num, s as f64 * k, q as f64 * (k * k));
                }
                return;
            }
            // (The window's sums from the integral images, as in [`Plane::finish`].)
            let top = from / p.w * (p.w + 1) + from % p.w;
            let bottom = top + t.h * (p.w + 1);
            let (isum, isq) = p.integrals();
            let (sa, qa) = (&isum[bottom + t.w..][..n], &isq[bottom + t.w..][..n]);
            let (sb, qb) = (&isum[top..][..n], &isq[top..][..n]);
            let (sc, qc) = (&isum[top + t.w..][..n], &isq[top + t.w..][..n]);
            let (sd, qd) = (&isum[bottom..][..n], &isq[bottom..][..n]);
            for x in 0..n {
                let sum = sa[x] + sb[x] - sc[x] - sd[x];
                let sq = qa[x] + qb[x] - qc[x] - qd[x];
                may[x] = test(sums[x], sum, sq);
            }
        }
    }

    /// Highest score in a grid of scores over `area`, with its position.
    fn best_of(scores: &[f32], area: Rect) -> Option<(u32, u32, f32)> {
        let (i, &s) = scores
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))?;
        Some((area.x + i as u32 % area.w, area.y + i as u32 / area.w, s))
    }

    /// A template at one pyramid level, as the list of pixels that count (channel, dy, dx)
    /// with their zero-mean values.
    struct Prep {
        w: usize,
        h: usize,
        pts: Vec<(usize, usize, usize)>,
        vals: Vec<f32>,
        n: f64,
        norm: f64,
        masked: bool,
        rough: Option<Rough>,
    }

    impl Prep {
        /// `level`: the pyramid level it is for.
        ///
        /// Panics unless `img` (and `mask`) hold exactly the pixels their size says: every
        /// point is then inside `w` x `h`, which the vector loads rely on (see
        /// [`Plane::scores`]).
        fn new(img: &Image, mask: Option<&Image>, gray: bool, level: usize) -> Self {
            for i in [Some(img), mask].into_iter().flatten() {
                assert!(
                    (i.w, i.h) == (img.w, img.h) && i.px.len() == i.w as usize * i.h as usize,
                    "a {}x{} template with a {}x{} picture of {} pixels",
                    img.w,
                    img.h,
                    i.w,
                    i.h,
                    i.px.len()
                );
            }
            let on = |i: usize| mask.is_none_or(|m| m.px[i][0] >= 128);
            let w = img.w as usize;
            let mut pts = Vec::new();
            let mut raw = Vec::new();
            let channels = if gray { 1 } else { 3 };
            for c in 0..channels {
                for (i, &p) in img.px.iter().enumerate() {
                    if on(i) {
                        pts.push((c, i / w, i % w));
                        raw.push(if gray { luma(p) } else { p[c] } as f64);
                    }
                }
            }
            let n = raw.len().max(1) as f64;
            let mean = raw.iter().sum::<f64>() / n;
            let vals: Vec<f32> = raw.iter().map(|v| (v - mean) as f32).collect();
            let norm = vals.iter().map(|&v| (v as f64).powi(2)).sum::<f64>().sqrt();
            let mut prep = Self {
                w,
                h: img.h as usize,
                masked: pts.len() < img.px.len() * channels,
                pts,
                vals,
                n,
                norm,
                rough: None,
            };
            prep.rough = Rough::new(&prep, level);
            prep
        }
    }

    /// A template ready to search for, at each pyramid level it is big enough for.
    pub struct Template {
        pub name: &'static str,
        /// Compare luminance only (for UI that is sometimes greyed out or recoloured).
        pub gray: bool,
        w: u32,
        h: u32,
        levels: Vec<Prep>,
    }

    impl Template {
        /// `mask`: white = pixel counts, black = ignore (background showing through).
        pub fn new(name: &'static str, img: &Image, mask: Option<&Image>, gray: bool) -> Self {
            let mut levels = vec![Prep::new(img, mask, gray, 0)];
            for l in 1..LEVELS {
                let (w, h) = (img.w >> l, img.h >> l);
                if w < 6 || h < 6 {
                    break;
                }
                let m = mask.map(|m| m.resize(w, h));
                levels.push(Prep::new(&img.resize(w, h), m.as_ref(), gray, l));
            }
            Self {
                name,
                gray,
                w: img.w,
                h: img.h,
                levels,
            }
        }

        /// From PNG bytes; alpha < 128 marks pixels to ignore.
        pub fn from_png(name: &'static str, png: &[u8], gray: bool) -> Result<Self, String> {
            let rgba = image::load_from_memory_with_format(png, image::ImageFormat::Png)
                .map_err(|e| format!("{name}: {e}"))?
                .to_rgba8();
            let (w, h) = (rgba.width(), rgba.height());
            let img = Image::from_rgba(w, h, rgba.as_raw());
            let masked = rgba.pixels().any(|p| p[3] < 128);
            let mask = masked.then(|| Image {
                w,
                h,
                px: rgba.pixels().map(|p| [p[3]; 3]).collect(),
            });
            Ok(Self::new(name, &img, mask.as_ref(), gray))
        }

        pub fn size(&self) -> (u32, u32) {
            (self.w, self.h)
        }
    }

    /// One place a template matched.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Match {
        pub rect: Rect,
        pub score: f32,
    }

    /// A work-space frame prepared for searching; pyramid levels are built on first use.
    pub struct Canvas {
        /// The frame at its own resolution, for reading small text (shared with the world's
        /// usual-size copy, see [`Library::read`]).
        orig: std::sync::Arc<Image>,
        work: Image,
        /// How much bigger than usual the game draws its HUD (see [`HUD_SIZES`]); the work
        /// space is that much smaller, so the HUD in it is the size of the templates.
        hud: f32,
        /// The pyramid's levels above the full size (see [`Canvas::scores`] for that one).
        color: [std::sync::OnceLock<Plane>; LEVELS - 1],
        gray: [std::sync::OnceLock<Plane>; LEVELS - 1],
        /// What it is searched with.
        simd: Simd,
    }

    impl Canvas {
        /// Prepare a frame (any size) for searching.
        pub fn new(orig: Image) -> Self {
            Self::with_hud(orig, 1.0)
        }

        /// Prepare a frame from a game whose HUD is drawn `hud` times the usual size.
        pub fn with_hud(orig: Image, hud: f32) -> Self {
            Self::with_hud_of(std::sync::Arc::new(orig), hud)
        }

        /// [`Canvas::with_hud`] once for each way this CPU can search it (the vector
        /// instructions used, by name), the bot's own first: all must find the same.
        pub fn each_way(orig: &Image, hud: f32) -> Vec<(String, Self)> {
            let way = |simd| {
                let c = Self::with_hud(orig.clone(), hud);
                (format!("{simd:?}"), Self { simd, ..c })
            };
            simd_ways().into_iter().map(way).collect()
        }

        /// [`Canvas::with_hud`] of a frame shared with another canvas.
        fn with_hud_of(orig: std::sync::Arc<Image>, hud: f32) -> Self {
            let (w, h) = work_size(orig.w, orig.h);
            let (w, h) = (
                ((w as f32 / hud).round() as u32).max(1),
                ((h as f32 / hud).round() as u32).max(1),
            );
            let work = if (orig.w, orig.h) == (w, h) {
                (*orig).clone()
            } else {
                orig.resize(w, h)
            };
            Self {
                orig,
                work,
                hud,
                color: Default::default(),
                gray: Default::default(),
                simd: simd(),
            }
        }

        pub fn from_frame(frame: &Frame) -> Self {
            Self::from_frame_hud(frame, 1.0)
        }

        pub fn from_frame_hud(frame: &Frame, hud: f32) -> Self {
            // (Shared out to the reading threads, as [`Image::resize`].)
            let (w, n) = (frame.width as usize, (frame.width * frame.height) as usize);
            let rows = (frame.height as usize).div_ceil(4).max(1);
            let mut px = vec![[0u8; 3]; n.min(frame.rgba.len() / 4)];
            pool().in_place_scope(|s| {
                let from = frame.rgba.chunks((rows * w * 4).max(4));
                for (to, from) in px.chunks_mut((rows * w).max(1)).zip(from) {
                    s.spawn(move |_| {
                        for (o, p) in to.iter_mut().zip(from.as_chunks::<4>().0) {
                            *o = [p[0], p[1], p[2]];
                        }
                    });
                }
            });
            let (w, h) = (frame.width, frame.height);
            Self::with_hud(Image { w, h, px }, hud)
        }

        /// A piece of a picture that is already in work space, searched as it is.
        pub fn work_piece(img: Image) -> Self {
            Self {
                orig: std::sync::Arc::new(img.clone()),
                work: img,
                hud: 1.0,
                color: Default::default(),
                gray: Default::default(),
                simd: simd(),
            }
        }

        /// How much bigger than usual the HUD is taken to be (1 = the usual size).
        pub fn hud(&self) -> f32 {
            self.hud
        }

        /// The work-space image.
        pub fn image(&self) -> &Image {
            &self.work
        }

        /// Work-space size.
        pub fn size(&self) -> (u32, u32) {
            (self.work.w, self.work.h)
        }

        /// Build every pyramid level now (else each is built when first searched).
        pub fn prepare(&self) {
            for l in 1..LEVELS {
                self.plane(false, l);
                self.plane(true, l);
            }
        }

        /// Pyramid level `level`, from 1 up.
        fn plane(&self, gray: bool, level: usize) -> &Plane {
            let set = if gray { &self.gray } else { &self.color };
            set[level - 1].get_or_init(|| match level {
                1 => Plane::from_image_half(&self.work, gray, self.simd),
                l => self.plane(gray, l - 1).half(),
            })
        }

        /// Size of pyramid level `level`.
        fn level_size(&self, level: usize) -> (u32, u32) {
            (self.work.w >> level, self.work.h >> level)
        }

        /// Top-left positions at which `prep` lies wholly inside `r` at `level`.
        fn positions(&self, r: Rect, prep: &Prep, level: usize) -> Option<Rect> {
            let (w, h) = self.level_size(level);
            let r = r.clamp(w, h);
            let (tw, th) = (prep.w as u32, prep.h as u32);
            (r.w >= tw && r.h >= th).then(|| Rect::new(r.x, r.y, r.w - tw + 1, r.h - th + 1))
        }

        /// ZNCC of `t` at `level` with its top-left at every position in `at` (which must keep
        /// it inside the picture), row-major; one under `floor` may read -1 instead. At full
        /// size, and for a small area of a level nothing has needed whole yet (what is inside a
        /// bubble), only the piece of the picture under those positions is made into a plane:
        /// the same pixels, without the time a whole one takes.
        fn scores(&self, t: &Template, level: usize, at: Rect, floor: f32) -> Vec<f32> {
            let prep = &t.levels[level];
            let under = Rect::new(
                at.x << level,
                at.y << level,
                (at.w + prep.w as u32 - 1) << level,
                (at.h + prep.h as u32 - 1) << level,
            );
            if level > 0 {
                let set = if t.gray { &self.gray } else { &self.color };
                let small = under.w * under.h * 8 < self.work.w * self.work.h;
                if set[level - 1].get().is_some() || !small {
                    return self
                        .plane(t.gray, level)
                        .scores_from(prep, at, floor, level);
                }
            }
            let mut piece = self.work.crop(under);
            // (A row more, so that no vector of the last positions reaches past the end.)
            piece.h += 1 << level;
            piece.px.resize((piece.w * piece.h) as usize, [0; 3]);
            let mut plane = match level {
                0 => Plane::from_image(&piece, t.gray, self.simd),
                _ => Plane::from_image_half(&piece, t.gray, self.simd),
            };
            for _ in 1..level {
                plane = plane.half();
            }
            plane.scores_from(prep, Rect::new(0, 0, at.w, at.h), floor, level)
        }

        /// Best score of `t` at `level` with its top-left within `r` pixels of `at` (clamped
        /// to fit).
        fn best_near(
            &self,
            t: &Template,
            level: usize,
            at: (i64, i64),
            r: i64,
        ) -> Option<(u32, u32, f32)> {
            let ((w, h), prep) = (self.level_size(level), &t.levels[level]);
            let max_x = w as i64 - prep.w as i64;
            let max_y = h as i64 - prep.h as i64;
            if max_x < 0 || max_y < 0 {
                return None;
            }
            let (x0, x1) = ((at.0 - r).clamp(0, max_x), (at.0 + r).clamp(0, max_x));
            let (y0, y1) = ((at.1 - r).clamp(0, max_y), (at.1 + r).clamp(0, max_y));
            let area = Rect::new(
                x0 as u32,
                y0 as u32,
                (x1 - x0 + 1) as u32,
                (y1 - y0 + 1) as u32,
            );
            best_of(&self.scores(t, level, area, EVERY_SCORE), area)
        }

        /// A work-space rect mapped onto the original frame.
        fn to_orig(&self, r: Rect) -> Rect {
            let (fx, fy) = (
                self.orig.w as f32 / self.work.w as f32,
                self.orig.h as f32 / self.work.h as f32,
            );
            Rect::new(
                (r.x as f32 * fx) as u32,
                (r.y as f32 * fy) as u32,
                (r.w as f32 * fx).ceil() as u32,
                (r.h as f32 * fy).ceil() as u32,
            )
            .clamp(self.orig.w, self.orig.h)
        }

        /// Best match of `t` with its top-left inside `area` (full resolution, exhaustive).
        pub fn best_in(&self, t: &Template, area: Rect) -> Option<Match> {
            let (a, scores) = self.scores_in(t, area, EVERY_SCORE)?;
            best_of(&scores, a).map(|(x, y, score)| Match {
                rect: Rect::new(x, y, t.w, t.h),
                score,
            })
        }

        /// The score of `t` with its top-left at every position inside `area` (full resolution)
        /// it fits at, row by row; one under `floor` may read -1 instead.
        pub fn scores_in(&self, t: &Template, area: Rect, floor: f32) -> Option<(Rect, Vec<f32>)> {
            let (w, h) = self.size();
            if t.w > w || t.h > h {
                return None;
            }
            let a = area.clamp(w - t.w + 1, h - t.h + 1);
            (a.w > 0 && a.h > 0).then(|| (a, self.scores(t, 0, a, floor)))
        }

        /// Is `t` at its usual place (top-left `at`, allowing `slack` pixels of drift)?
        pub fn at(
            &self,
            t: &Template,
            at: (u32, u32),
            slack: u32,
            threshold: f32,
        ) -> Option<Match> {
            let area = Rect::new(
                at.0.saturating_sub(slack),
                at.1.saturating_sub(slack),
                at.0.min(slack) + slack + 1,
                at.1.min(slack) + slack + 1,
            );
            self.best_in(t, area).filter(|m| m.score >= threshold)
        }

        /// The coarsest level worth searching `t` at in `region`.
        fn coarse_level(&self, t: &Template, region: Rect) -> usize {
            // Small areas are cheap at full size, and more exact.
            let small = (region.w as u64 * region.h as u64) < 4000;
            if small { 0 } else { t.levels.len() - 1 }
        }

        /// Promising top-left positions of `t` inside `region`, as (level, x, y) in that
        /// level's pixels: local maxima of the coarse score, best first.
        fn candidates(
            &self,
            t: &Template,
            region: Rect,
            threshold: f32,
            max: usize,
        ) -> Vec<(usize, u32, u32)> {
            let level = self.coarse_level(t, region);
            let r = Rect::new(
                region.x >> level,
                region.y >> level,
                region.w >> level,
                region.h >> level,
            );
            let Some(at) = self.positions(r, &t.levels[level], level) else {
                return Vec::new();
            };
            let floor = threshold - COARSE_MARGIN[level];
            let scores = self.scores(t, level, at, floor);
            let (cols, rows) = (at.w as i64, at.h as i64);
            let get = |x: i64, y: i64| scores[(y * cols + x) as usize];
            let mut peaks: Vec<(f32, u32, u32)> = Vec::new();
            for y in 0..rows {
                for x in 0..cols {
                    let s = get(x, y);
                    if s < floor {
                        continue;
                    }
                    let peak = (-1..=1).all(|dy| {
                        (-1..=1).all(|dx| {
                            let (nx, ny) = (x + dx, y + dy);
                            nx < 0 || ny < 0 || nx >= cols || ny >= rows || get(nx, ny) <= s
                        })
                    });
                    if peak {
                        peaks.push((s, at.x + x as u32, at.y + y as u32));
                    }
                }
            }
            peaks.sort_by(|a, b| b.0.total_cmp(&a.0));
            peaks.truncate(max);
            peaks.into_iter().map(|(_, x, y)| (level, x, y)).collect()
        }

        /// Follow a coarse candidate (top-left at `level`) down to full resolution, searching a
        /// little around it at each level. `None` if it drops below `threshold` on the way.
        fn refine(
            &self,
            t: &Template,
            level: usize,
            at: (i64, i64),
            threshold: f32,
        ) -> Option<Match> {
            let mut pos = at;
            let mut score = 0.0;
            for l in (0..=level.min(t.levels.len() - 1)).rev() {
                let radius = if l == level { 1 } else { 2 };
                let (x, y, s) = self.best_near(t, l, pos, radius)?;
                if s < threshold - COARSE_MARGIN[l] {
                    return None;
                }
                score = s;
                pos = if l > 0 {
                    (x as i64 * 2, y as i64 * 2)
                } else {
                    (x as i64, y as i64)
                };
            }
            Some(Match {
                rect: Rect::new(pos.0 as u32, pos.1 as u32, t.w, t.h),
                score,
            })
            .filter(|m| m.score >= threshold)
        }

        /// Every place `t` matches with the whole template inside `region`, best first.
        pub fn find_all(&self, t: &Template, region: Rect, threshold: f32) -> Vec<Match> {
            let found = self
                .candidates(t, region, threshold, MAX_CANDIDATES)
                .into_iter()
                .filter_map(|(l, x, y)| self.refine(t, l, (x as i64, y as i64), threshold))
                .collect();
            suppress(found)
        }

        /// Like [`Self::find_all`] for several sizes of one look: the coarse search runs for
        /// `looks[0]` only, and every size is then refined around its candidates.
        fn find_sized(&self, looks: &[Template], region: Rect, threshold: f32) -> Vec<Match> {
            let Some(first) = looks.first() else {
                return Vec::new();
            };
            let mut found = Vec::new();
            for (l, x, y) in self.candidates(first, region, threshold, MAX_UI_CANDIDATES) {
                // Centre of the candidate in full-size pixels.
                let cx = ((x as i64) << l) + first.w as i64 / 2;
                let cy = ((y as i64) << l) + first.h as i64 / 2;
                for t in looks {
                    let l = l.min(t.levels.len() - 1);
                    let at = ((cx - t.w as i64 / 2) >> l, (cy - t.h as i64 / 2) >> l);
                    if let Some(m) = self.refine(t, l, at, threshold)
                        && region.contains(m.rect.x, m.rect.y)
                    {
                        found.push(m);
                    }
                }
            }
            suppress(found)
        }
    }

    /// Sort best first and drop matches whose centre lies inside a better one.
    fn suppress(mut found: Vec<Match>) -> Vec<Match> {
        found.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut kept: Vec<Match> = Vec::new();
        for m in found {
            let (cx, cy) = m.rect.center();
            if !kept.iter().any(|k| k.rect.contains(cx, cy)) {
                kept.push(m);
            }
        }
        kept
    }

    // ---------------------------------------------------------------------------------------
    // Reading the game screen.

    /// Direction a tutorial arrow points.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Dir {
        Left,
        Right,
        Up,
        Down,
    }

    impl Dir {
        pub fn step(self) -> (i32, i32) {
            match self {
                Dir::Left => (-1, 0),
                Dir::Right => (1, 0),
                Dir::Up => (0, -1),
                Dir::Down => (0, 1),
            }
        }
    }

    /// The green arrow the tutorial uses to point at what to click next.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Arrow {
        pub tip: (u32, u32),
        pub dir: Dir,
        pub score: f32,
    }

    impl Arrow {
        /// Where to click: a little past the tip, on whatever the arrow points at.
        pub fn target(&self, size: (u32, u32)) -> (u32, u32) {
            let (dx, dy) = self.dir.step();
            let x = (self.tip.0 as i32 + dx * 45).clamp(0, size.0 as i32 - 1);
            let y = (self.tip.1 as i32 + dy * 45).clamp(0, size.1 as i32 - 1);
            (x as u32, y as u32)
        }
    }

    /// What a speech bubble over a customer or NPC shows.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum BubbleKind {
        /// An item: a customer wants to trade it.
        Item,
        /// A yellow "!": an NPC or quest wants to talk.
        Talk,
        /// A gold coin.
        Coin,
        /// The shopkeeper's own medal, over the counter (see [`medal`]): no customer.
        Medal,
    }

    /// A speech bubble, i.e. someone the shopkeeper can click on.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Bubble {
        /// Click here (the bubble's middle).
        pub center: (u32, u32),
        /// Tip of the bubble's tail, i.e. where it points.
        pub tail: (u32, u32),
        pub kind: BubbleKind,
        /// Yellow bubble rather than the usual cream one.
        pub yellow: bool,
        /// Bubble size relative to the template (bubbles shrink as the camera zooms out).
        pub scale: f32,
        pub score: f32,
    }

    /// A button on a dialog or menu.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum Button {
        /// Sell at the asking price.
        Sell,
        /// The green Retry on the game's "Error - Failed identification. Make sure your Steam
        /// application is open." (while loading; Steam signed in elsewhere). Its X only brings
        /// it back.
        Retry,
        /// Sell for more; costs energy.
        Surcharge,
        /// Sell for less; gives energy.
        Discount,
        /// Turn the customer away.
        Refuse,
        /// Take a customer's free gift (green "Accept" where Sell would be).
        Accept,
        /// "Yes" on the "Warning! You will not earn any coins... Are you sure?" dialog that
        /// Refuse opens. Only reported while that dialog's title shows.
        ConfirmRefuse,
        /// Green "Confirm" (then "Finish") on the guild gift dialog ("Choose a guildmate to
        /// receive your gift!"), whose only way out it is: the gift goes to the guildmate the
        /// game picked. Only reported while that dialog's title shows.
        GiftConfirm,
        /// "Collect" under "MASTERPIECE!" (a craft that came out better), beside an upgrade for
        /// gems that is never pressed. Only reported while that title shows.
        Masterpiece,
        /// Close a dialog or menu (an X).
        Close,
        /// Back out of a selected piece of furniture (red "Back" bottom right).
        Back,
        /// Dismiss a reward screen: green "Continue" ("Champion Coins Received!") or "OK"
        /// ("ITEM RECEIVED!" after a gift, the Collection Book's "PAGE UNLOCKED").
        Continue,
        /// Collect a finished craft.
        CollectCraft,
        /// In the crafting menu: an item card there is everything for (unlocked, no requirement
        /// shown in red). Tapping it starts crafting that item.
        CraftAgain,
        /// Go to the city (bottom bar, shop view).
        City,
        /// Go back to the shop (bottom bar, city view).
        Shop,
        /// Open the crafting menu (bottom right, shop view).
        Craft,
        /// The market building / menu entry.
        Market,
        /// Collect finished market trades.
        CollectMarket,
        /// Open Goals (shop view's bottom bar).
        Goals,
        /// A free reward that is ready: a green "CLAIM REWARD!" row in Goals or Achievements.
        ClaimReward,
        /// A city building whose upgrade is done (green "COMPLETE" bar over it).
        Complete,
        /// Open the quest list (city view, bottom right). Only reported while its badge shows a
        /// count of free hero parties (a green "+" there buys another party with gems).
        Quest,
        /// In the quest list: an ordinary area to explore (its card says "Explore Area"; not a
        /// boss, event or locked area).
        QuestArea,
        /// Start the quest with the party the game picked (green "Explore Area").
        Explore,
        /// A party back from its quest: tap its round icon by Quest (it says "Ready") to see
        /// how it went.
        CollectQuest,
        /// "Skip" on the replay of a quest's battle (bottom right).
        SkipBattle,
        /// The free purple "Collect" for a quest's loot. (The gold "Collect All" beside it is a
        /// paid perk; never tapped.)
        CollectLoot,
        /// In the market's listings: an empty trade slot ("Ready"); tapping it creates a listing.
        MarketSlot,
        /// The "+" card in the market's listings: opens "Trade Slot Purchase". Only reported
        /// under the market's title (the same "+" marks a plot in Edit Shop).
        AddSlot,
        /// "Trade Slot Purchase"'s gold "Buy With Gold" (its price under it). Only reported
        /// under that title; "Buy With Gems" beside it is never pressed.
        SlotGold,
        /// "Create Offer" in the market's Create Listing menu.
        CreateOffer,
        /// The equipment tab of the item picker for a new offer.
        OfferEquipment,
        /// The first item in that picker (sorted by how many the shop has). Every whole card
        /// is read into [`Reading::offer_cards`].
        OfferItem,
        /// On the new offer's quantity, price and duration steps: the arrows beside the
        /// number ("◀", "▶", and "⏭" for the most the game allows). Placed from Next, and
        /// only reported while one of those steps reads (see [`Reading::offer`]).
        OfferLess,
        OfferMore,
        OfferMax,
        /// Green "Next" on the new offer's quantity, price and duration steps.
        Next,
        /// Green "Confirm" on the new offer's summary (gold price, no fee).
        Confirm,
        /// The market's Requests tab (its cyan arrow), while another of its tabs is showing.
        /// Only reported under the market's title.
        RequestsTab,
        /// The market's "Your Listings" tab (its signpost), while another of its tabs is
        /// showing. Only reported under the market's title. The game reopens the market on the
        /// tab it was left on, so the bot always comes back here before leaving.
        ListingsTab,
        /// "Gold Gain" on "Fulfill From Inventory" (a buyer's request, filled from stock for
        /// gold). Only reported under that title; "Gems Gain" beside it is never pressed, nor
        /// anything on "Buy From Market" (same layout, a gem price beside).
        FillRequest,
        /// The market's Offers tab (its green arrow), while another of its tabs is showing.
        /// Only reported under the market's title.
        OffersTab,
        /// "Buy From Market"'s gold "Gold Price" (buys one at the price under it), and its
        /// "Gems Price" (one for the gems under it: only ever pressed by a trade the gem
        /// settings allow, see [`Brain::in_offers`]). Only reported under that title.
        BuyGold,
        BuyGems,
        /// "Expired" on one of the market's listings: an offer that didn't sell in time. Only
        /// reported under the market's title.
        Expired,
        /// "Relist Item" on an expired offer's dialog: puts it up again as it was (free).
        Relist,

        // ---- Building (see `Brain::build`) ----
        /// A selected piece of furniture's "Upgrade" (green arrow, in the bar along the
        /// bottom with Back, Skins, Content and Edit).
        FurnitureUpgrade,
        /// The furniture upgrade dialog's gold "Upgrade" (its price under it). Only reported
        /// with the dialog's arrow to the next piece beside it; the gem "Instant upgrade" next to
        /// it is never pressed.
        UpgradeGold,
        /// That dialog's arrow on to the next piece of the same kind.
        UpgradeNext,
        /// "COMPLETE" over a piece of furniture whose upgrade is done.
        FurnitureComplete,
        /// "Design" in the shop's bottom bar (furniture and the shop's layout).
        Design,
        /// Design mode's "Edit Shop" (bottom right), where the shop is expanded.
        EditShop,
        /// A green "+" plot in Edit Shop: expand the shop there.
        ExpandPlot,
        /// The "Expand Shop" dialog's gold "Expand" (its price under it). Only reported with
        /// that title; "Expand instantly" for gems beside it is never pressed.
        ExpandGold,
        /// Leave design mode ("Done") and Edit Shop ("Go back").
        DesignDone,
        GoBack,
        /// The game's side "MENU" (Store, Mailbox...): found by its title, clicked on the
        /// "≡" that closes it.
        MenuClose,
        /// "No" on "Furniture Upgrade: (a piece) is ready to upgrade. Finish it before starting a
        /// new one." (an Upgrade pressed while another finished upgrade waits for its
        /// "COMPLETE"). Placed from the green Yes beside it, and only reported under that title;
        /// the Yes, and the "Instant upgrade" for gems behind, are never pressed.
        FinishFirstNo,
    }

    impl Button {
        /// A marker floating over the shop or the city, not part of a dialog or menu: it bobs
        /// (see [`Reading::same_ui`]).
        pub fn floats(self) -> bool {
            matches!(
                self,
                Button::CollectCraft | Button::FurnitureComplete | Button::Complete
            )
        }

        /// On the shop's bottom bar, which slides back in whenever a dialog or menu closes:
        /// only a click on the bar waits for it (see [`super::BarSlide`]).
        pub fn on_bar(self) -> bool {
            matches!(
                self,
                Button::City | Button::Goals | Button::Design | Button::Craft
            )
        }

        /// Only counts with something else on screen (its dialog's title), so a read looks for
        /// that first (see [`Library::read`]).
        fn waits(self) -> bool {
            matches!(
                self,
                Button::ConfirmRefuse
                    | Button::GiftConfirm
                    | Button::Masterpiece
                    | Button::UpgradeGold
                    | Button::ExpandGold
                    | Button::SlotGold
                    | Button::RequestsTab
                    | Button::ListingsTab
                    | Button::OffersTab
                    | Button::Expired
                    | Button::BuyGold
                    | Button::BuyGems
                    | Button::FillRequest
            )
        }
    }

    /// Everything the bot can tell from one frame. Coordinates are work-space pixels.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Reading {
        /// Work-space size of the frame this was read from.
        pub size: (u32, u32),
        /// The main shop view: the bottom bar (City ... Craft) is showing.
        pub shop: bool,
        pub bubbles: Vec<Bubble>,
        /// Spots never to tap, whatever would (a tutorial arrow, a guess): the King's crown token
        /// (see [`kings_token`]).
        pub no_tap: Vec<Rect>,
        pub arrow: Option<Arrow>,
        /// The tutorial's text box is open at the top of the screen.
        pub tutorial_text: bool,
        /// A dialog is waiting for a tap to show its next line (its "more" marker).
        pub more: Option<(u32, u32)>,
        /// Buttons that are visible, with where to click them.
        pub buttons: Vec<(Button, (u32, u32))>,
        /// Energy as a % of max, when the energy counter is visible and readable.
        pub energy_pct: Option<u8>,
        /// Shop level, when the level badge is visible and readable.
        pub shop_level: Option<u32>,
        /// Gold and gems, when their counters are visible and readable.
        pub gold: Option<u64>,
        pub gems: Option<u64>,
        /// The shop shows a free crafting slot (the count badge on Craft).
        pub craft_slot_free: bool,
        /// How many crafting slots are free, when the number on that badge reads.
        pub craft_slots: Option<u32>,
        /// A red "!" on Craft where the count goes: something new in the crafting menu. The
        /// game shows it instead of the count of free slots until the menu has been opened.
        pub craft_notice: bool,
        /// Nothing else is recognized, but the shop is there with its HUD drawn larger than
        /// the size coinKeeper's pictures are of (the game's HUD size setting).
        pub hud_too_big: bool,
        /// The crafting menu is open (its title, and its category tabs or a row of item
        /// cards, are showing).
        pub craft_menu: bool,
        /// In the crafting menu: the category tab that is selected (see [`CRAFT_TABS`]), and
        /// the kinds along the bottom left (swords, axes...; where each is) with the one
        /// selected, when they read.
        pub craft_tab: Option<usize>,
        pub craft_kinds: Vec<(u32, u32)>,
        pub craft_kind: Option<usize>,
        /// In the crafting menu: its item cards, left to right (locked cards left out).
        pub craft_cards: Vec<Card>,
        /// The furniture upgrade dialog (only with a kind label the bot knows): the piece's
        /// kind and the gold price of its next level.
        pub upgrade: Option<(Furniture, Option<u64>)>,
        /// The "Expand Shop" dialog's gold price.
        pub expand_price: Option<u64>,
        /// "Trade Slot Purchase": the gold price of one more trade slot.
        pub slot_price: Option<u64>,
        /// The new offer's item picker: every whole card, left to right.
        pub offer_cards: Vec<OfferCard>,
        /// The new offer's dialog: which step, and what it reads.
        pub offer: Option<OfferForm>,
        /// "Furniture Upgrade": an upgrade is already under way (its timer, or "already being
        /// upgraded. Spend gems to finish instantly?"). Only closed.
        pub upgrade_busy: bool,
        /// "UPGRADE FINISHED!" (its OK collects it).
        pub upgrade_finished: bool,
        /// The pet's screen (Back, Customize, Pedigree, Feed along the bottom): only left.
        pub pet: bool,
        /// A Back along the bottom of a screen nothing else is recognized on (which this
        /// doesn't make recognized): tried before tapping past it.
        pub back_out: Option<(u32, u32)>,
        /// The market is open (its title shows), on its Requests tab.
        pub market: bool,
        pub requests_tab: bool,
        /// On the Requests tab: the requests for items the shop has (their cards highlighted),
        /// where to tap each.
        pub request_cards: Vec<(u32, u32)>,
        /// "Fulfill From Inventory" is open: what it reads.
        pub request: Option<RequestDeal>,
        /// The market on its Offers tab, and where to tap each of the item cards it shows.
        pub offers_tab: bool,
        pub offer_items: Vec<(u32, u32)>,
        /// "Buy From Market" is open: what it reads.
        pub buy: Option<MarketBuy>,
        /// The gold on the finished trade that [`Button::CollectMarket`] collects ("x378",
        /// "x18k"), when it pays gold and reads clearly.
        pub trade_gold: Option<u64>,
        /// That finished trade is an offer's paid in gold (its picture a gold coin; not a request
        /// of the shop's own, which pays items, nor an offer paid in gems), yet its gold didn't
        /// read: kept as a picture when it is collected (now and then), to learn from.
        pub trade_unread: bool,
        /// In the shop: how many finished crafts ("Ready" labels) its crafting slots show.
        pub crafts_ready: u32,
        /// In a customer's dialog: the card over the counter (the item they
        /// want, how many are in stock, its price), to tell one customer's dialog from the next
        /// one's (see [`other_card`]).
        pub sale_card: Option<CardCrop>,
        /// Everything recognized, labelled, for the GUI's live view.
        pub seen: Vec<(String, Rect)>,
    }

    /// An item card in the new offer's picker: where to tap it, how many the shop has ("x22")
    /// and its value in gold ("Value 3,150"), when they read.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct OfferCard {
        pub at: (u32, u32),
        pub count: Option<u64>,
        pub value: Option<u64>,
    }

    impl OfferCard {
        /// What listing this card's stack is worth, keeping `keep` of it in stock: value x
        /// (count - keep). None when either doesn't read or nothing is left to list.
        pub fn worth(&self, keep: u64) -> Option<u64> {
            let spare = self.count?.checked_sub(keep).filter(|&n| n > 0)?;
            Some(self.value?.saturating_mul(spare))
        }
    }

    /// Which step of a new offer its dialog shows (the yellow tab), or its summary (Confirm).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum OfferStep {
        Quantity,
        Price,
        Duration,
        Summary,
    }

    /// The new offer's dialog as read. On the steps: the number in the box between the arrows
    /// (quantity, price in gold, hours), and the two numbers above it (In Inventory and In
    /// Market; Base Value and Trade Min. Value; Tax and You Receive). On the summary: the
    /// quantity, the gold each sale brings after tax, and the hours.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct OfferForm {
        pub step: OfferStep,
        pub value: Option<u64>,
        pub info: [Option<u64>; 2],
        /// The price box (or the summary's after-tax price) shows the gold coin; a price in
        /// anything else is never listed.
        pub gold: bool,
        pub hours: Option<u64>,
    }

    /// A buyer's request as "Fulfill From Inventory" shows it: the gold it pays ("Gold Gain"),
    /// the item's base value, and how many the shop has ("In Inventory"). None where unread.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct RequestDeal {
        pub gain: Option<u64>,
        pub value: Option<u64>,
        pub stock: Option<u64>,
    }

    /// An item as "Buy From Market" shows it: its base value, how many the shop has ("In
    /// Inventory"), and the lowest offer for it in gold and in gems (the prices on "Gold
    /// Price" and "Gems Price"; a "-" there, no offer, reads as none). None where unread.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct MarketBuy {
        pub value: Option<u64>,
        pub stock: Option<u64>,
        pub gold: Option<u64>,
        pub gems: Option<u64>,
    }

    impl Reading {
        pub fn button(&self, b: Button) -> Option<(u32, u32)> {
            self.buttons.iter().find(|(k, _)| *k == b).map(|&(_, p)| p)
        }

        /// How many finished crafts the shop shows: at least the one it would tap.
        pub fn ready_count(&self) -> u32 {
            self.crafts_ready
                .max(u32::from(self.button(Button::CollectCraft).is_some()))
        }

        /// A customer's dialog is open (Sell, or Refuse when the item they want is out of stock
        /// and the dialog offers Restock instead).
        pub fn selling(&self) -> bool {
            self.button(Button::Sell).is_some()
                || self.button(Button::Refuse).is_some()
                || self.button(Button::Accept).is_some()
        }

        /// The open customer's dialog offers to take what they came with (Sell, or a gift's
        /// Accept).
        pub fn sellable(&self) -> bool {
            self.button(Button::Sell).is_some() || self.button(Button::Accept).is_some()
        }

        /// The game window is too tall and narrow to read (the game lays itself out
        /// differently in portrait windows).
        pub fn too_tall(&self) -> bool {
            self.size.1 * 4 > self.size.0 * 5
        }

        /// The bot can't play until the player changes something (the window's shape, the
        /// game's HUD size), and only waits: restarting the game wouldn't help.
        pub fn needs_setting(&self) -> bool {
            self.too_tall() || self.hud_too_big
        }

        /// Something on screen is known (a screen, a button, a dialog, the tutorial).
        pub fn recognized(&self) -> bool {
            self.shop
                || !self.buttons.is_empty()
                || self.more.is_some()
                || self.arrow.is_some()
                || self.tutorial_text
        }

        /// Same buttons in the same places (within 2 px) as `other`: the screen's UI is
        /// holding still, so it is safe to click. Markers floating over the shop or the city
        /// (a finished craft, a finished upgrade) bob up and down and come and go as they do:
        /// they don't count (measured live: one bobbing held every click back until the
        /// longest wait for a still screen ran out). Nor does the bottom bar sliding in: a
        /// click on it waits for it on its own (see [`super::BarSlide`]).
        pub fn same_ui(&self, other: &Reading) -> bool {
            self.same_buttons(other, |b| !b.floats() && !b.on_bar())
        }

        /// The same as in `other`, as [`Reading::same_ui`] has it, but for Surcharge and Discount
        /// (see [`super::Repriced`]).
        pub fn same_but_prices(&self, other: &Reading) -> bool {
            self.same_buttons(other, |b| {
                !b.floats() && !b.on_bar() && !matches!(b, Button::Surcharge | Button::Discount)
            })
        }

        /// The buttons `which` picks the same, in the same places (within 2 px), as `other`'s.
        fn same_buttons(&self, other: &Reading, which: impl Fn(Button) -> bool) -> bool {
            let ui = |r: &Reading| {
                r.buttons
                    .iter()
                    .filter(|(b, _)| which(*b))
                    .copied()
                    .collect::<Vec<_>>()
            };
            let (mine, theirs) = (ui(self), ui(other));
            self.size == other.size
                && mine.len() == theirs.len()
                && mine.iter().all(|&(b, p)| {
                    theirs
                        .iter()
                        .any(|&(c, q)| c == b && p.0.abs_diff(q.0) <= 2 && p.1.abs_diff(q.1) <= 2)
                })
        }
    }

    /// Where on screen to look for something, anchored to the window edges like the game's UI.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Zone {
        /// The bottom bar.
        Bottom,
        BottomRight,
        /// The resource counters.
        TopRight,
        TopLeft,
        /// Just right of the top middle (the tutorial text box's right corner).
        TopMiddleRight,
        /// Around the middle of the window (the sell dialog's buttons).
        Middle,
        /// Everything above the bottom bar (dialog and menu close buttons).
        AboveBar,
        /// The middle two thirds, top to bottom (dialogs and the buttons along their bottoms).
        Center,
        /// The whole window (popups whose title and buttons reach past `Center`).
        Whole,
    }

    impl Zone {
        fn rect(self, (w, h): (u32, u32)) -> Rect {
            match self {
                Zone::Bottom => Rect::new(0, h.saturating_sub(110), w, 110),
                Zone::BottomRight => {
                    Rect::new(w.saturating_sub(180), h.saturating_sub(200), 180, 200)
                }
                Zone::TopRight => Rect::new(w.saturating_sub(360), 0, 360, 45),
                Zone::TopLeft => Rect::new(0, 0, 70, 55),
                Zone::TopMiddleRight => Rect::new((w / 2).saturating_sub(10), 0, 300, 80),
                Zone::Middle => Rect::new(
                    (w / 2).saturating_sub(300),
                    (h / 2).saturating_sub(140),
                    600,
                    280,
                ),
                Zone::AboveBar => Rect::new(0, 0, w, h.saturating_sub(60)),
                Zone::Whole => Rect::new(0, 0, w, h),
                Zone::Center => {
                    Rect::new((w / 2).saturating_sub(340), 40, 680, h.saturating_sub(80))
                }
            }
        }
    }

    /// Every template, cropped from real game captures and packed into one image
    /// (`templates.png`, transparent pixels are ignored when matching).
    const SHEET: &[u8] = include_bytes!("templates.png");

    /// Where each template sits in [`SHEET`]: name, x, y, width, height.
    const SPRITES: &[(&str, u32, u32, u32, u32)] = &[
        ("bubble_coin", 239, 77, 31, 31),
        ("bubble_exclaim", 0, 0, 35, 76),
        ("bubble_tail", 335, 0, 44, 42),
        ("city_market", 103, 0, 43, 46),
        ("city_shop", 147, 0, 46, 46),
        ("craft_title", 0, 205, 100, 36),
        ("edit_back", 0, 275, 46, 44),
        ("craft_ready", 0, 145, 34, 16),
        ("craft_ready2", 325, 114, 39, 19),
        ("craft_ready3", 0, 407, 38, 16),
        ("dialog_close", 271, 77, 31, 31),
        ("dialog_close2", 303, 77, 31, 31),
        ("dialog_close3", 335, 77, 31, 31),
        ("dialog_more", 35, 145, 18, 14),
        ("hud_energy_icon", 105, 114, 28, 27),
        ("hud_gem_icon", 22, 183, 23, 19),
        ("hud_gold_icon", 0, 183, 21, 21),
        ("reward_continue", 0, 351, 116, 28),
        ("reward_ok", 0, 380, 100, 26),
        ("sell_accept", 0, 320, 110, 30),
        ("sell_discount", 0, 114, 104, 30),
        ("sell_refuse", 39, 77, 108, 33),
        ("sell_sell", 148, 77, 90, 32),
        ("sell_surcharge", 367, 77, 106, 31),
        ("shop_city", 194, 0, 46, 46),
        ("shop_city2", 241, 0, 46, 46),
        ("shop_city3", 288, 0, 46, 46),
        ("shop_craft", 380, 0, 52, 42),
        ("shop_craft2", 433, 0, 52, 42),
        ("text_blue", 134, 114, 40, 24),
        ("text_city", 388, 114, 34, 18),
        ("text_energy", 423, 114, 40, 18),
        ("text_energy2", 175, 114, 74, 23),
        ("text_energy3", 250, 114, 74, 23),
        ("text_gems", 464, 114, 24, 18),
        ("text_gold", 489, 114, 13, 18),
        ("text_level", 365, 114, 22, 19),
        ("text_m", 0, 162, 15, 20),
        ("tutorial_arrow", 36, 0, 66, 62),
        ("tutorial_box", 0, 77, 38, 36),
        ("warn_title", 0, 242, 72, 24),
        ("gift_choose", 0, 639, 108, 15),
        ("gift_confirm", 0, 654, 100, 30),
        ("gift_finish", 0, 684, 100, 30),
        ("masterpiece_title", 0, 714, 170, 26),
        ("masterpiece_collect", 0, 740, 94, 24),
        // Building: furniture upgrades and shop expansions (see `Brain::build`).
        ("up_gold", 0, 764, 82, 14),
        ("up_next", 0, 778, 26, 30),
        ("cat_rack", 0, 808, 32, 12),
        ("cat_storage", 0, 820, 45, 12),
        ("cat_bin", 0, 832, 27, 12),
        ("furn_upgrade", 0, 844, 44, 42),
        ("furn_back", 0, 886, 44, 42),
        ("expand_title", 0, 928, 88, 20),
        ("expand_gold", 0, 948, 92, 15),
        ("design_done", 0, 963, 50, 22),
        ("design_editshop", 0, 985, 52, 22),
        ("design_box", 0, 1007, 26, 18),
        ("expand_plus", 0, 1025, 24, 24),
        ("edit_goback", 0, 1049, 52, 18),
        ("furn_busy", 0, 1067, 124, 18),
        ("upgrade_finished", 0, 1085, 200, 22),
        ("furn_complete", 0, 1107, 86, 19),
        ("shop_design", 0, 1126, 48, 32),
        ("furn_busy2", 0, 1158, 135, 19),
        ("menu_title", 0, 1177, 42, 20),
        ("warn_yes", 73, 242, 108, 32),
        ("shop_goals", 0, 424, 40, 38),
        ("city_quest", 41, 424, 46, 36),
        ("goals_claim", 88, 424, 116, 20),
        ("ach_claim", 205, 424, 66, 13),
        ("continue_big", 272, 424, 135, 37),
        ("quest_explore_card", 408, 424, 60, 16),
        ("quest_explore", 0, 463, 86, 20),
        ("continue_big2", 87, 463, 127, 38),
        ("quest_skip", 215, 463, 86, 22),
        ("quest_collect", 302, 463, 124, 32),
        ("market_slot", 427, 463, 58, 62),
        ("market_create_offer", 0, 526, 120, 48),
        ("offer_tab", 121, 526, 42, 36),
        ("offer_tab_on", 164, 526, 42, 36),
        ("offer_next", 207, 526, 119, 34),
        ("offer_confirm", 327, 526, 119, 34),
        ("shop_city_big", 0, 575, 84, 64),
        ("continue_small", 85, 575, 124, 38),
        ("market_collect", 210, 575, 58, 18),
        // The pet's screen (tapping the shop's pet opens it): its Back and Feed buttons.
        ("pet_back", 0, 1197, 50, 53),
        ("pet_feed", 51, 1197, 46, 46),
        // Retry on the loading screen's Steam error, at both HUD sizes' work scales.
        ("retry", 98, 1197, 176, 48),
        ("retry_small", 275, 1197, 110, 30),
        // The market's requests (HUD-size captures, Large HUD): its title, the Requests tab
        // selected and not, "Fulfill From Inventory" and its "Gold Gain"; and the gold on
        // finished trades ("x378", "x18k"), learned as text.
        ("market_title", 0, 1251, 52, 18),
        ("market_requests_on", 53, 1251, 54, 16),
        ("market_requests_tab", 108, 1251, 21, 18),
        ("fulfill_title", 130, 1251, 90, 20),
        ("fulfill_gold", 221, 1251, 50, 16),
        ("text_trade", 272, 1251, 72, 42),
        ("text_trade2", 345, 1251, 70, 42),
        // Another finished trade's "COLLECT!" (on the card below, `market_collect` scores
        // under its threshold).
        ("market_collect2", 416, 1251, 58, 18),
        // A trade slot's purchase (Large HUD): the "Trade Slot Purchase" title and its gold
        // "Buy With Gold" label.
        ("slot_title", 0, 1293, 142, 20),
        ("slot_gold", 143, 1293, 60, 14),
        // The market's "Your Listings" tab while another tab shows (its signpost icon).
        ("market_listings_tab", 204, 1293, 22, 20),
        // The Collection Book's "PAGE UNLOCKED" (large HUD): its title and its green OK.
        ("page_title", 0, 1313, 174, 27),
        ("page_ok", 175, 1313, 106, 26),
        // Trading (large HUD): the market's Offers tab (its green arrow) and that tab
        // selected; "Buy From Market" and its "Gold Price" and "Gems Price" labels; an expired
        // offer's "Expired" and its dialog's "Relist Item".
        ("market_offers_tab", 0, 1340, 21, 18),
        ("market_offers_on", 0, 1358, 49, 16),
        ("buy_title", 0, 1374, 64, 19),
        ("buy_gold", 0, 1393, 54, 17),
        ("buy_gems", 0, 1410, 54, 17),
        ("listing_expired", 0, 1427, 33, 14),
        ("listing_relist", 0, 1441, 57, 17),
    ];

    /// Text templates and what they say: the characters the text reader knows.
    const TEXT_STRIPS: &[(&str, &str)] = &[
        ("text_energy", "93/290"),
        ("text_gold", "86"),
        ("text_gems", "347"),
        ("text_city", "5,697"),
        ("text_level", "30"),
        ("text_energy2", "113/290"),
        ("text_energy3", "118/290"),
        ("text_blue", "345"),
        ("text_m", "M"),
    ];

    /// A UI element: one or more looks (e.g. greyed out in the tutorial, coloured normally),
    /// each at a few sizes, searched for in its zone.
    struct Ui {
        /// Per look, its sizes (the first at scale 1).
        looks: Vec<Vec<Template>>,
        zone: Zone,
        threshold: f32,
        /// Only counts when the coin icon at its left end is in colour; the game greys a
        /// button out (same shape, no colour) when it can't be used.
        lit: bool,
        /// Where to click, relative to the match's centre.
        aim: (i32, i32),
        /// A colour the element is mostly made of: only blobs of it (about the element's
        /// size) are searched, instead of the whole zone.
        hint: Option<fn([u8; 3]) -> bool>,
    }

    /// A UI element on screen: where to click it, and the area it covers.
    type Found = ((u32, u32), Rect);

    /// UI sizes to try: the game's UI scale formula is measured, not exact, off 16:9.
    const UI_SCALES: [f32; 3] = [1.0, 0.93, 1.08];

    impl Ui {
        fn new(files: &[&'static str], gray: bool, zone: Zone, threshold: f32) -> Self {
            let looks = files
                .iter()
                .map(|&name| {
                    scaled(name, gray, &UI_SCALES)
                        .into_iter()
                        .map(|(_, t)| t)
                        .collect()
                })
                .collect();
            Self {
                looks,
                zone,
                threshold,
                lit: false,
                aim: (0, 0),
                hint: None,
            }
        }

        fn lit(self) -> Self {
            Self { lit: true, ..self }
        }

        fn aim(self, dx: i32, dy: i32) -> Self {
            Self {
                aim: (dx, dy),
                ..self
            }
        }

        fn hint(self, hint: fn([u8; 3]) -> bool) -> Self {
            Self {
                hint: Some(hint),
                ..self
            }
        }

        /// Where to click it, if it is showing (and usable).
        fn click(&self, c: &Canvas) -> Option<Found> {
            let m = self.find(c)?;
            if self.lit && !coin_in_colour(c.image(), m.rect) {
                return None;
            }
            let (x, y) = m.rect.center();
            let (w, h) = c.size();
            let at = (
                (x as i32 + self.aim.0).clamp(0, w as i32 - 1) as u32,
                (y as i32 + self.aim.1).clamp(0, h as i32 - 1) as u32,
            );
            Some((at, m.rect))
        }

        fn find(&self, c: &Canvas) -> Option<Match> {
            let area = self.zone.rect(c.size());
            if let Some(hint) = self.hint {
                return self.find_hinted(c, area, hint);
            }
            let mut best: Option<Match> = None;
            for sizes in &self.looks {
                if let Some(m) = c.find_sized(sizes, area, self.threshold).first()
                    && best.is_none_or(|b| m.score > b.score)
                {
                    best = Some(*m);
                }
                if best.is_some_and(|b| b.score > 0.95) {
                    break;
                }
            }
            best
        }

        /// Where it shows in a small `area` (searched in full, every look and size, down to
        /// `threshold`), if it does.
        fn find_in(&self, c: &Canvas, area: Rect, threshold: f32) -> Option<Match> {
            self.looks
                .iter()
                .flatten()
                .filter_map(|t| c.find_all(t, area, threshold).first().copied())
                .max_by(|a, b| a.score.total_cmp(&b.score))
        }

        /// [`Self::find`] around blobs of the hint colour.
        fn find_hinted(&self, c: &Canvas, area: Rect, hint: fn([u8; 3]) -> bool) -> Option<Match> {
            let (tw, th) = self.looks.first()?.first()?.size();
            let mut best: Option<Match> = None;
            let blobs = blobs(c.image(), area, (tw * th / 8).max(4), hint);
            let sized = |b: &&Rect| {
                b.w * 2 >= tw && b.w * 3 <= tw * 4 && b.h * 2 >= th && b.h * 3 <= th * 4
            };
            for b in blobs.iter().filter(sized).take(8) {
                let (cx, cy) = (b.x as i64 + b.w as i64 / 2, b.y as i64 + b.h as i64 / 2);
                for t in self.looks.iter().flatten() {
                    let at = ((cx - t.w as i64 / 2) >> 1, (cy - t.h as i64 / 2) >> 1);
                    let level = 1.min(t.levels.len() - 1);
                    let at = if level == 0 { (at.0 * 2, at.1 * 2) } else { at };
                    if let Some(m) = c.refine(t, level, at, self.threshold)
                        && best.is_none_or(|b| m.score > b.score)
                    {
                        best = Some(m);
                    }
                }
            }
            best
        }
    }

    /// The searches of a read besides the buttons', as far as [`Part`] tells them apart.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Search {
        /// The titles of the refusal's "Warning!", "MASTERPIECE!" and the crafting menu.
        Warning,
        Masterpiece,
        CraftTitle,
        /// "PAGE UNLOCKED" and its OK.
        Page,
        /// The item picker of a new market offer.
        Picker,
        /// The market's title and its selected tab.
        Market,
        /// Customers' bubbles, and the "more" marker of a dialog in front of them.
        Floor,
        /// The world's "COMPLETE" tags.
        Marks,
        /// Everything else.
        Rest,
    }

    /// What of a read decides whether, and where, it lists one label ([`Reading::seen`]).
    struct Part {
        buttons: Vec<Button>,
        searches: &'static [Search],
    }

    impl Part {
        /// `None` for a label not taken apart: it takes a whole read. (A new condition on
        /// a label in [`Library::read_part`] belongs here too; the tests hold every label
        /// here against the whole read of every screenshot.)
        fn of(label: &str) -> Option<Self> {
            use Button as B;
            // Reported wherever they match, whatever else is on screen.
            const ALONE: &[Button] = &[
                B::City,
                B::Shop,
                B::Market,
                B::Craft,
                B::Goals,
                B::Quest,
                B::QuestArea,
                B::Explore,
                B::SkipBattle,
                B::Design,
                B::EditShop,
                B::DesignDone,
                B::GoBack,
                B::FurnitureUpgrade,
                B::MenuClose,
                B::Close,
                B::ClaimReward,
                B::MarketSlot,
                B::CollectMarket,
                B::CreateOffer,
                B::OfferEquipment,
                B::Next,
                B::Confirm,
                B::Relist,
            ];
            // The sale dialog's, which count unless the "Warning!" is over it.
            const SALE: &[Button] = &[B::Sell, B::Surcharge, B::Discount, B::Refuse, B::Accept];
            let named = |l: &[Button]| l.iter().copied().find(|b| format!("{b:?}") == label);
            let (buttons, searches): (Vec<Button>, &'static [Search]) = match label {
                "Customer" | "Talk" => (
                    vec![B::Sell, B::Refuse, B::Accept, B::City, B::Craft],
                    &[Search::Warning, Search::Floor],
                ),
                "Craftable" | "Missing resources" => (
                    vec![B::Close, B::Sell, B::Refuse, B::Accept],
                    &[Search::Warning, Search::CraftTitle],
                ),
                // (In the city a party back from its quest.)
                "CollectCraft" | "CollectQuest" => {
                    (vec![B::CollectCraft, B::Shop, B::Market, B::Quest], &[])
                }
                "Masterpiece" => (vec![B::Masterpiece], &[Search::Masterpiece]),
                "CollectLoot" => (vec![B::CollectLoot], &[Search::Masterpiece]),
                "ConfirmRefuse" => (vec![B::ConfirmRefuse], &[Search::Warning]),
                "Continue" => (vec![B::Continue], &[Search::Page]),
                "Complete" | "FurnitureComplete" => {
                    (vec![B::Shop, B::Market, B::City], &[Search::Marks])
                }
                "OfferItem" => (vec![], &[Search::Picker]),
                "OfferLess" | "OfferMore" | "OfferMax" => (vec![B::Next], &[]),
                "RequestsTab" | "ListingsTab" | "OffersTab" | "Request" | "Offer" => (
                    vec![B::RequestsTab, B::ListingsTab, B::OffersTab],
                    &[Search::Market],
                ),
                _ => match (named(ALONE), named(SALE)) {
                    (Some(b), _) => (vec![b], &[]),
                    (_, Some(b)) => (vec![b], &[Search::Warning]),
                    _ => return None,
                },
            };
            Some(Self { buttons, searches })
        }
    }

    /// All templates, prepared once.)
    pub struct Library {
        /// Per bubble scale: tail, "!", coin and top half of the "!" templates.
        bubbles: Vec<(f32, Template, Template, Template, Template)>,
        /// One arrow per direction, with the tip's offset inside the template.
        arrows: Vec<(Dir, (u32, u32), Template)>,
        buttons: Vec<(Button, Ui)>,
        tutorial_box: Ui,
        more: Ui,
        energy_icon: Ui,
        gold_icon: Ui,
        gem_icon: Ui,
        /// The gem icon at the sizes it is drawn on buttons and prices (see [`costly_at`]).
        gem_icons: Vec<Template>,
        /// The crafting menu's title (anvil and "Craft") in the middle of the screen.
        craft_title: Ui,
        /// The "Warning!" title of the dialog that confirms turning a customer away.
        warn_title: Ui,
        /// "Choose a guildmate to receive your gift!" (the guild gift dialog).
        gift_title: Ui,
        /// "MASTERPIECE!" over a craft that came out better.
        masterpiece_title: Ui,
        /// The Collection Book's "PAGE UNLOCKED", and its green OK (reported as
        /// [`Button::Continue`] only under that title; "Open Collection Book" beside it never).
        page_title: Ui,
        page_ok: Ui,
        /// Building: the kind labels under a piece's name in its upgrade dialog, the "Expand
        /// Shop" and "Furniture Upgrade" titles, "UPGRADE FINISHED!", and "COMPLETE" over a
        /// finished piece (world-sized, so looked for in the world plane).
        furniture_kinds: Vec<(Furniture, Ui)>,
        expand_title: Ui,
        upgrade_busy: Ui,
        upgrade_finished: Ui,
        furniture_complete: Ui,
        /// The item picker of a new market offer, showing equipment (its tab selected).
        offer_tab_on: Ui,
        /// "Trade Slot Purchase".
        slot_title: Ui,
        /// The shop's City button with the game's HUD size set larger than usual.
        big_hud: Ui,
        /// The pet screen's Feed button (its Back then counts, wherever it sits).
        pet_feed: Ui,
        /// The market's title, its Requests tab selected, and "Fulfill From Inventory".
        market_title: Ui,
        requests_on: Ui,
        fulfill_title: Ui,
        /// The market's Offers tab selected, and "Buy From Market".
        offers_on: Ui,
        buy_title: Ui,
        glyphs: Glyphs,
        /// [`Self::glyphs`] plus the "x" and "k" of a finished trade's amount ("x18k").
        trade_glyphs: Glyphs,
    }

    /// Bubbles shrink as the camera zooms out; search these sizes (1.0 = fully zoomed in).
    const BUBBLE_SCALES: [f32; 7] = [1.0, 0.85, 0.7, 0.58, 0.48, 0.4, 0.33];
    /// The game's HUD sizes (Settings > HUD Size) coinKeeper reads: how much bigger than the
    /// templates the HUD is drawn. Customer bubbles hang over the shop floor and keep their
    /// size; buttons, dialogs and counters grow.
    pub const HUD_SIZES: [f32; 2] = [1.0, 1.6];
    /// Tail template: where, relative to its top-left at scale 1, the bubble centre and tail tip are.
    const TAIL_TO_CENTER: (f32, f32) = (22.0, -40.0);
    const TAIL_TO_TIP: (f32, f32) = (22.0, 43.0);
    /// Arrow template (pointing left): the tip's position inside it.
    const ARROW_TIP: (u32, u32) = (4, 31);

    /// How far above the bottom edge the bottom bar starts, at the usual HUD size (it grows
    /// with the HUD): nothing on the shop floor is seen below it.
    const BAR_TOP: f32 = 60.0;
    /// A cream bubble at scale 1 (see [`BUBBLE_SCALES`]): the width of its paper, and how far
    /// below its top edge its middle and its tail's tip are.
    const BUBBLE_W: f32 = 106.0;
    const BUBBLE_TO_CENTER: f32 = 45.0;
    const BUBBLE_TO_TIP: f32 = 128.0;
    /// How far its tail hangs below its body.
    const TAIL_TIP_BELOW_BODY: f32 = 30.0;

    const TAIL_THRESHOLD: f32 = 0.88;
    const CONTENT_THRESHOLD: f32 = 0.85;
    const ARROW_THRESHOLD: f32 = 0.85;

    /// Template `name` cut out of [`SHEET`], plus its mask if it has transparent pixels.
    fn decode(name: &'static str) -> (Image, Option<Image>) {
        static DECODED: std::sync::OnceLock<image::RgbaImage> = std::sync::OnceLock::new();
        let sheet = DECODED.get_or_init(|| {
            image::load_from_memory_with_format(SHEET, image::ImageFormat::Png)
                .expect("templates.png")
                .to_rgba8()
        });
        let &(_, x, y, w, h) = SPRITES
            .iter()
            .find(|s| s.0 == name)
            .unwrap_or_else(|| panic!("no template named {name}"));
        let rgba = image::imageops::crop_imm(sheet, x, y, w, h).to_image();
        let img = Image::from_rgba(w, h, rgba.as_raw());
        let mask = rgba.pixels().any(|p| p[3] < 128).then(|| Image {
            w,
            h,
            px: rgba.pixels().map(|p| [p[3]; 3]).collect(),
        });
        (img, mask)
    }

    fn scaled(name: &'static str, gray: bool, scales: &[f32]) -> Vec<(f32, Template)> {
        scaled_part(name, gray, scales, 1.0)
    }

    /// [`scaled`] for the top `part` of the template only.
    fn scaled_part(
        name: &'static str,
        gray: bool,
        scales: &[f32],
        part: f32,
    ) -> Vec<(f32, Template)> {
        let (img, mask) = decode(name);
        let top = Rect::new(0, 0, img.w, ((img.h as f32 * part).round() as u32).max(1));
        let (img, mask) = (img.crop(top), mask.map(|m| m.crop(top)));
        scales
            .iter()
            .map(|&s| {
                let (w, h) = (
                    ((img.w as f32 * s).round() as u32).max(1),
                    ((img.h as f32 * s).round() as u32).max(1),
                );
                let m = mask.as_ref().map(|m| m.resize(w, h));
                (s, Template::new(name, &img.resize(w, h), m.as_ref(), gray))
            })
            .collect()
    }

    impl Library {
        /// The shared, lazily built template library.
        pub fn get() -> &'static Library {
            static LIB: std::sync::OnceLock<Library> = std::sync::OnceLock::new();
            LIB.get_or_init(Library::build)
        }

        fn build() -> Self {
            let tails = scaled("bubble_tail", true, &BUBBLE_SCALES);
            let talk = scaled("bubble_exclaim", false, &BUBBLE_SCALES);
            let coin = scaled("bubble_coin", false, &BUBBLE_SCALES);
            // (A "!" whose bottom the bar hides.)
            let talk_top = scaled_part("bubble_exclaim", false, &BUBBLE_SCALES, 0.5);
            let bubbles = tails
                .into_iter()
                .zip(talk)
                .zip(coin)
                .zip(talk_top)
                .map(|((((s, t), (_, e)), (_, c)), (_, top))| (s, t, e, c, top))
                .collect();

            let n = "tutorial_arrow";
            let (left, mask) = decode(n);
            let mask = mask.unwrap_or_else(|| left.clone());
            let (w, h) = (left.w, left.h);
            let (tx, ty) = ARROW_TIP;
            let up = (left.rotate_cw(), mask.rotate_cw(), (h - 1 - ty, tx));
            let right = (left.flip_h(), mask.flip_h(), (w - 1 - tx, ty));
            let down = (
                right.0.rotate_cw(),
                right.1.rotate_cw(),
                (h - 1 - ty, w - 1 - tx),
            );
            let arrows = [
                (Dir::Left, (left.clone(), mask.clone(), ARROW_TIP)),
                (Dir::Right, right),
                (Dir::Up, up),
                (Dir::Down, down),
            ]
            .into_iter()
            .map(|(d, (img, m, tip))| (d, tip, Template::new(n, &img, Some(&m), false)))
            .collect();

            Self {
                bubbles,
                arrows,
                // Buttons vision can see. Not yet: CraftAgain (collecting a craft shows no such
                // button; crafting again means tapping the item's card in the Craft menu). To
                // teach it one more: crop the button from a work-space capture into
                // templates.png (transparent pixels are ignored), list it in SPRITES, add an entry here
                // with the zone it appears in. `Library::knows` then reports it, and the bot's
                // Brain starts the flows that need it (serving customers, restarting crafts,
                // visiting the market) on its own.
                buttons: vec![
                    (
                        Button::City,
                        Ui::new(
                            &["shop_city", "shop_city2", "shop_city3"],
                            true,
                            Zone::Bottom,
                            0.85,
                        ),
                    ),
                    // The sell dialog. Discount and Surcharge stay on screen greyed out once
                    // used (or when energy is short), so they only count in colour.
                    (
                        Button::Sell,
                        Ui::new(&["sell_sell"], false, Zone::Middle, 0.85),
                    ),
                    (
                        Button::Discount,
                        Ui::new(&["sell_discount"], true, Zone::Middle, 0.85).lit(),
                    ),
                    (
                        Button::Surcharge,
                        Ui::new(&["sell_surcharge"], true, Zone::Middle, 0.85).lit(),
                    ),
                    (
                        Button::Refuse,
                        Ui::new(&["sell_refuse"], false, Zone::Middle, 0.85),
                    ),
                    (
                        Button::Accept,
                        Ui::new(&["sell_accept"], true, Zone::Middle, 0.85),
                    ),
                    // Green "Yes" on the refusal warning (kept only with its title, see `read`).
                    (
                        Button::ConfirmRefuse,
                        Ui::new(&["warn_yes"], true, Zone::Middle, 0.85),
                    ),
                    // Green "Confirm", then "Finish", on the guild gift dialog (kept only with its
                    // title).
                    (
                        Button::GiftConfirm,
                        Ui::new(&["gift_confirm", "gift_finish"], true, Zone::Center, 0.85),
                    ),
                    // Purple "Collect" under "MASTERPIECE!" (kept only with its title).
                    (
                        Button::Masterpiece,
                        Ui::new(&["masterpiece_collect"], true, Zone::Whole, 0.85),
                    ),
                    // Building (see `Brain::build`). The gold Upgrade / Expand are matched in
                    // colour (the gem buttons beside them are blue) and kept only with their
                    // dialog's arrow / title (see `read`); the click goes to the button's middle,
                    // below its label.
                    (
                        Button::FurnitureUpgrade,
                        Ui::new(&["furn_upgrade"], true, Zone::Bottom, 0.85),
                    ),
                    (
                        Button::UpgradeGold,
                        Ui::new(&["up_gold"], false, Zone::Center, 0.85).aim(0, 9),
                    ),
                    (
                        Button::UpgradeNext,
                        Ui::new(&["up_next"], true, Zone::Center, 0.85),
                    ),
                    (
                        Button::Design,
                        Ui::new(&["shop_design"], true, Zone::Bottom, 0.85),
                    ),
                    (
                        Button::EditShop,
                        Ui::new(&["design_editshop"], true, Zone::BottomRight, 0.85),
                    ),
                    (
                        Button::ExpandPlot,
                        Ui::new(&["expand_plus"], true, Zone::AboveBar, 0.85),
                    ),
                    (
                        Button::ExpandGold,
                        Ui::new(&["expand_gold"], false, Zone::Center, 0.85).aim(0, 9),
                    ),
                    (
                        Button::DesignDone,
                        Ui::new(&["design_done"], true, Zone::Bottom, 0.85),
                    ),
                    (
                        Button::GoBack,
                        Ui::new(&["edit_goback"], true, Zone::Bottom, 0.85),
                    ),
                    (
                        Button::MenuClose,
                        Ui::new(&["menu_title"], true, Zone::TopRight, 0.85).aim(96, 0),
                    ),
                    // The loading screen's Steam error: Retry (drawn the same whatever the HUD
                    // size, so looked for at both sizes it can appear in the work space; the
                    // small one scores lower, its text being only a few pixels tall). In grey:
                    // in colour every green button looks like it. Counted only when nothing
                    // but the error's X is beside it (see `read`).
                    (
                        Button::Retry,
                        Ui::new(&["retry"], true, Zone::Whole, 0.85).hint(is_bar_green),
                    ),
                    (
                        Button::Retry,
                        Ui::new(&["retry_small"], true, Zone::Whole, 0.8).hint(is_bar_green),
                    ),
                    // The red X on dialogs and menus (crafting menu, achievements, market...).
                    (
                        Button::Close,
                        Ui::new(
                            &["dialog_close", "dialog_close2", "dialog_close3"],
                            false,
                            Zone::AboveBar,
                            0.85,
                        )
                        .hint(is_close_red),
                    ),
                    (
                        Button::Continue,
                        Ui::new(&["reward_continue", "reward_ok"], true, Zone::Bottom, 0.9),
                    ),
                    (
                        Button::Back,
                        Ui::new(&["edit_back", "furn_back"], true, Zone::Bottom, 0.85),
                    ),
                    // The pet screen's Back: the same button, drawn bigger.
                    (
                        Button::Back,
                        Ui::new(&["pet_back"], true, Zone::Bottom, 0.85),
                    ),
                    // A finished craft: the "Ready" label under its slot next to Craft. Click
                    // the slot's middle, above the label.
                    (
                        Button::CollectCraft,
                        Ui::new(
                            &["craft_ready", "craft_ready2", "craft_ready3"],
                            false,
                            Zone::BottomRight,
                            0.85,
                        )
                        .aim(0, -16),
                    ),
                    // City view's bottom bar. (Shop sits where City does in the shop view; the
                    // two never match each other. Lower threshold: nothing else resembles it.)
                    (
                        Button::Market,
                        Ui::new(&["city_market"], true, Zone::Bottom, 0.85),
                    ),
                    (
                        Button::Shop,
                        Ui::new(&["city_shop"], true, Zone::Bottom, 0.8),
                    ),
                    (
                        Button::Craft,
                        Ui::new(
                            &["shop_craft", "shop_craft2"],
                            true,
                            Zone::BottomRight,
                            0.85,
                        ),
                    ),
                    // The big green Continue under "TITLE ACQUIRED!", a building's "LEVEL UP!"
                    // and a hero's (whose Continue sits low, below the middle two thirds).
                    (
                        Button::Continue,
                        Ui::new(&["continue_big", "continue_big2"], true, Zone::Whole, 0.85)
                            .hint(is_bar_green),
                    ),
                    // A worker's "LEVEL UP!": the same button with smaller text. (Its picture is
                    // from a half-size frame, so it matches a little looser.)
                    (
                        Button::Continue,
                        Ui::new(&["continue_small"], true, Zone::Center, 0.75).hint(is_bar_green),
                    ),
                    (
                        Button::Goals,
                        Ui::new(&["shop_goals"], true, Zone::Bottom, 0.85),
                    ),
                    // "CLAIM REWARD!" as Goals and Achievements print it. Tap the row's left part
                    // (the tick), away from the reward shown at its right.
                    (
                        Button::ClaimReward,
                        Ui::new(&["goals_claim"], true, Zone::Center, 0.85).aim(-30, -4),
                    ),
                    (
                        Button::ClaimReward,
                        Ui::new(&["ach_claim"], true, Zone::Center, 0.85).aim(10, -14),
                    ),
                    (
                        Button::Quest,
                        Ui::new(&["city_quest"], true, Zone::BottomRight, 0.85),
                    ),
                    // The card's middle, above its "Explore Area" label.
                    (
                        Button::QuestArea,
                        Ui::new(&["quest_explore_card"], true, Zone::Bottom, 0.85).aim(0, -45),
                    ),
                    (
                        Button::Explore,
                        Ui::new(&["quest_explore"], true, Zone::Whole, 0.85),
                    ),
                    (
                        Button::SkipBattle,
                        Ui::new(&["quest_skip"], true, Zone::BottomRight, 0.85),
                    ),
                    // In colour: the gold "Collect All" next to it says "Collect" too. Anywhere:
                    // with the HUD large it sits below the middle two thirds.
                    (
                        Button::CollectLoot,
                        Ui::new(&["quest_collect"], false, Zone::Whole, 0.9),
                    ),
                    // The market's own listings and the steps of a new offer. In colour where a
                    // neighbour differs mostly in colour ("Create Request" has a blue arrow;
                    // the other picker tabs are other icons in the same yellow).
                    (
                        Button::MarketSlot,
                        Ui::new(&["market_slot"], true, Zone::Center, 0.85),
                    ),
                    // A finished trade: its card turns green and says "COLLECT!" (one tap takes
                    // the gold or item; the card becomes a free slot). In grey: "CLAIM REWARD!"
                    // is the same yellow on green. (No green hint: the card is far bigger.)
                    (
                        Button::CollectMarket,
                        Ui::new(
                            &["market_collect", "market_collect2"],
                            true,
                            Zone::Center,
                            0.85,
                        ),
                    ),
                    // "Buy With Gold" on "Trade Slot Purchase", in colour (yellow; "Buy With
                    // Gems" is blue), kept only under that title (see `read`). The click goes to
                    // the button's middle, below its label.
                    (
                        Button::SlotGold,
                        Ui::new(&["slot_gold"], false, Zone::Center, 0.85).aim(0, 9),
                    ),
                    (
                        Button::CreateOffer,
                        Ui::new(&["market_create_offer"], false, Zone::Center, 0.9),
                    ),
                    (
                        Button::OfferEquipment,
                        Ui::new(&["offer_tab"], false, Zone::Bottom, 0.9),
                    ),
                    (
                        Button::Next,
                        Ui::new(&["offer_next"], true, Zone::Center, 0.9).hint(is_bar_green),
                    ),
                    (
                        Button::Confirm,
                        Ui::new(&["offer_confirm"], true, Zone::Center, 0.9).hint(is_bar_green),
                    ),
                    // The market's requests. In colour: the tab is a cyan arrow (Offers' is
                    // green), and Gold Gain is yellow (Gems Gain beside it is grey).
                    (
                        Button::RequestsTab,
                        Ui::new(&["market_requests_tab"], false, Zone::Center, 0.85),
                    ),
                    (
                        Button::ListingsTab,
                        Ui::new(&["market_listings_tab"], false, Zone::Center, 0.85),
                    ),
                    (
                        Button::FillRequest,
                        Ui::new(&["fulfill_gold"], false, Zone::Center, 0.85).aim(0, 9),
                    ),
                    // Trading. In colour: the Offers tab is a green arrow (Requests' is cyan),
                    // "Gold Price" is on yellow and "Gems Price" on blue, "Expired" is red.
                    (
                        Button::OffersTab,
                        Ui::new(&["market_offers_tab"], false, Zone::Center, 0.85),
                    ),
                    (
                        Button::BuyGold,
                        Ui::new(&["buy_gold"], false, Zone::Center, 0.85).aim(0, 9),
                    ),
                    (
                        Button::BuyGems,
                        Ui::new(&["buy_gems"], false, Zone::Center, 0.85).aim(0, 9),
                    ),
                    (
                        Button::Expired,
                        Ui::new(&["listing_expired"], false, Zone::Center, 0.85),
                    ),
                    (
                        Button::Relist,
                        Ui::new(&["listing_relist"], true, Zone::Center, 0.85),
                    ),
                ],
                tutorial_box: Ui::new(&["tutorial_box"], true, Zone::TopMiddleRight, 0.85),
                more: Ui::new(&["dialog_more"], false, Zone::Bottom, 0.9),
                energy_icon: Ui::new(&["hud_energy_icon"], false, Zone::TopRight, 0.85),
                gold_icon: Ui::new(&["hud_gold_icon"], false, Zone::TopRight, 0.85),
                gem_icon: Ui::new(&["hud_gem_icon"], false, Zone::TopRight, 0.85),
                gem_icons: scaled("hud_gem_icon", false, &GEM_ICON_SCALES)
                    .into_iter()
                    .map(|(_, t)| t)
                    .collect(),
                craft_title: Ui::new(&["craft_title"], true, Zone::Middle, 0.8),
                warn_title: Ui::new(&["warn_title"], true, Zone::Middle, 0.85),
                gift_title: Ui::new(&["gift_choose"], false, Zone::Center, 0.85),
                masterpiece_title: Ui::new(&["masterpiece_title"], true, Zone::AboveBar, 0.85),
                page_title: Ui::new(&["page_title"], false, Zone::AboveBar, 0.85),
                page_ok: Ui::new(&["page_ok"], true, Zone::Bottom, 0.85).hint(is_bar_green),
                furniture_kinds: [
                    (Furniture::Rack, "cat_rack"),
                    (Furniture::Storage, "cat_storage"),
                    (Furniture::Bin, "cat_bin"),
                ]
                .into_iter()
                .map(|(k, f)| (k, Ui::new(&[f], true, Zone::AboveBar, 0.85)))
                .collect(),
                expand_title: Ui::new(&["expand_title"], true, Zone::AboveBar, 0.85),
                upgrade_busy: Ui::new(&["furn_busy", "furn_busy2"], true, Zone::AboveBar, 0.85),
                upgrade_finished: Ui::new(&["upgrade_finished"], true, Zone::AboveBar, 0.85),
                furniture_complete: Ui::new(&["furn_complete"], true, Zone::AboveBar, 0.8),
                offer_tab_on: Ui::new(&["offer_tab_on"], false, Zone::Bottom, 0.9),
                slot_title: Ui::new(&["slot_title"], true, Zone::Center, 0.85),
                big_hud: Ui::new(&["shop_city_big"], true, Zone::Bottom, 0.85),
                pet_feed: Ui::new(&["pet_feed"], false, Zone::Bottom, 0.85),
                market_title: Ui::new(&["market_title"], true, Zone::Center, 0.85),
                requests_on: Ui::new(&["market_requests_on"], false, Zone::Center, 0.85),
                fulfill_title: Ui::new(&["fulfill_title"], true, Zone::Center, 0.85),
                offers_on: Ui::new(&["market_offers_on"], false, Zone::Center, 0.85),
                buy_title: Ui::new(&["buy_title"], true, Zone::Center, 0.85),
                glyphs: Glyphs::build(TEXT_STRIPS),
                trade_glyphs: Glyphs::build(
                    &[
                        TEXT_STRIPS,
                        &[("text_trade", "x378"), ("text_trade2", "x18k")],
                    ]
                    .concat(),
                ),
            }
        }

        /// Whether a template exists for button `b` (else it is never reported).
        pub fn knows(&self, b: Button) -> bool {
            // Craftable cards and finished buildings are found by their layout (see
            // `craft_cards`, `complete_bars`), not a template.
            // A finished quest shows the same "Ready" label as a finished craft.
            // The market's "+" is Edit Shop's under the market's title; the offer's arrows are
            // placed from its Next.
            let b = match b {
                Button::CollectQuest => Button::CollectCraft,
                Button::AddSlot => Button::ExpandPlot,
                Button::OfferLess | Button::OfferMore | Button::OfferMax => Button::Next,
                b => b,
            };
            matches!(b, Button::CraftAgain | Button::Complete | Button::OfferItem)
                || self.buttons.iter().any(|(k, _)| *k == b)
        }

        /// Read everything the bot cares about from a canvas.
        /// The shop's bottom bar (City and Craft) is on `c`: a quick look (a few ms) for what
        /// [`Self::read`] calls the shop.
        /// Where to tap a scene with no button read on it (see [`story_box`]). Its one green
        /// button only if it reads "Continue": the Continue pictures, matched more loosely than
        /// as buttons (live, at 1600x900, a worker's level up's didn't match at all), inside it.
        pub fn story_tap(&self, c: &Canvas) -> Option<(u32, u32)> {
            story_box(c.image(), &|b| self.continue_score(c, b) >= CONTINUE_LOOSE)
        }

        /// How well the green button `b` reads "Continue" (the best of the Continue pictures).
        pub fn continue_score(&self, c: &Canvas, b: Rect) -> f32 {
            let (w, h) = c.size();
            let area = Rect::new(
                b.x.saturating_sub(b.w / 4),
                b.y.saturating_sub(b.h / 2),
                b.w * 3 / 2,
                b.h * 2,
            )
            .clamp(w, h);
            // Every look and size of every Continue (as [`Ui::find_in`] would), side by side.
            let looks: Vec<&Template> = self
                .buttons
                .iter()
                .filter(|(k, _)| *k == Button::Continue)
                .flat_map(|(_, ui)| ui.looks.iter().flatten())
                .collect();
            let best: Vec<std::sync::OnceLock<f32>> =
                looks.iter().map(|_| std::sync::OnceLock::new()).collect();
            let jobs: Vec<Box<dyn Fn() + Sync + '_>> = looks
                .iter()
                .zip(&best)
                .map(|(&t, best)| -> Box<dyn Fn() + Sync + '_> {
                    Box::new(move || {
                        if let Some(m) = c.find_all(t, area, 0.3).first() {
                            let _ = best.set(m.score);
                        }
                    })
                })
                .collect();
            run_parallel(&jobs);
            drop(jobs);
            best.into_iter()
                .filter_map(|s| s.into_inner())
                .fold(0.0, f32::max)
        }

        pub fn shop_bar(&self, c: &Canvas) -> bool {
            [Button::City, Button::Craft].into_iter().all(|b| {
                self.buttons
                    .iter()
                    .any(|(k, ui)| *k == b && ui.find(c).is_some())
            })
        }

        pub fn read(&self, c: &Canvas) -> Reading {
            self.read_part(c, None)
        }

        /// The areas of everything [`Self::read`] would list as `label` in [`Reading::seen`]
        /// (exactly those), looking only for what that depends on: a check that one thing is
        /// still there, for a fraction of a read. `None` for a label only a whole read tells.
        pub fn seen_as(&self, c: &Canvas, label: &str) -> Option<Vec<Rect>> {
            let r = self.read_part(c, Some(&Part::of(label)?));
            let seen = r.seen.into_iter().filter(|(l, _)| l == label);
            Some(seen.map(|(_, rect)| rect).collect())
        }

        /// [`Self::read`], or only the `part` of it one label depends on (nothing else in the
        /// reading then counts).
        fn read_part(&self, c: &Canvas, part: Option<&Part>) -> Reading {
            use std::sync::OnceLock;
            let wants = |b: Button| part.is_none_or(|p| p.buttons.contains(&b));
            let wanted = |s: Search| part.is_none_or(|p| p.searches.contains(&s));
            let mut r = Reading {
                size: c.size(),
                ..Reading::default()
            };
            // Bubbles (and the city's upgrade bars) hang over the world, whose size the HUD
            // setting doesn't change: with a bigger HUD, look for them in a usual-size copy and
            // scale what is found into this canvas. (Made next to the first searches, none of
            // which waits on it: see [`Image::resize`].)
            let world_canvas: OnceLock<Canvas> = OnceLock::new();
            // Every search is independent: run them on a few threads. Those that count only with
            // something else on screen (a button only its dialog has) wait for a second round,
            // and are left out where it isn't: about a quarter of the searches.
            let buttons: Vec<OnceLock<Option<Found>>> =
                self.buttons.iter().map(|_| OnceLock::new()).collect();
            let (tbox, more, arrow) = (OnceLock::new(), OnceLock::new(), OnceLock::new());
            let (title, warning, picker) = (OnceLock::new(), OnceLock::new(), OnceLock::new());
            let (gift, masterpiece, pet) = (OnceLock::new(), OnceLock::new(), OnceLock::new());
            let (expand, busy, finished) = (OnceLock::new(), OnceLock::new(), OnceLock::new());
            let (slot_title, page) = (OnceLock::new(), OnceLock::new());
            let (kind, complete) = (OnceLock::new(), OnceLock::new());
            let (energy, level) = (OnceLock::new(), OnceLock::new());
            let (gold, gems) = (OnceLock::new(), OnceLock::new());
            let (market, requests_on, fulfill) =
                (OnceLock::new(), OnceLock::new(), OnceLock::new());
            let (offers_on, buy_title) = (OnceLock::new(), OnceLock::new());
            let mut jobs: Vec<Box<dyn Fn() + Sync + '_>> = Vec::new();
            // First the gray and colour pyramids, side by side (the searches wait for them).
            if part.is_none() {
                jobs.push(Box::new(|| {
                    c.plane(true, LEVELS - 1);
                }));
                jobs.push(Box::new(|| {
                    c.plane(false, LEVELS - 1);
                }));
            }
            if c.hud != 1.0 && (wanted(Search::Floor) || wanted(Search::Marks)) {
                jobs.push(Box::new(|| {
                    let world = Canvas {
                        simd: c.simd,
                        ..Canvas::with_hud_of(c.orig.clone(), 1.0)
                    };
                    world.plane(true, LEVELS - 1);
                    let _ = world_canvas.set(world);
                }));
            }
            let flags = [
                (&self.tutorial_box, &tbox, Search::Rest),
                (&self.craft_title, &title, Search::CraftTitle),
                (&self.warn_title, &warning, Search::Warning),
                (&self.gift_title, &gift, Search::Rest),
                (&self.masterpiece_title, &masterpiece, Search::Masterpiece),
                (&self.offer_tab_on, &picker, Search::Picker),
                (&self.slot_title, &slot_title, Search::Rest),
                (&self.expand_title, &expand, Search::Rest),
                (&self.upgrade_busy, &busy, Search::Rest),
                (&self.upgrade_finished, &finished, Search::Rest),
            ];
            for (ui, slot, _) in flags.into_iter().filter(|f| wanted(f.2)) {
                jobs.push(Box::new(move || {
                    let _ = slot.set(ui.find(c).is_some());
                }));
            }
            if wanted(Search::Floor) {
                jobs.push(Box::new(|| {
                    let _ = more.set(self.more.find(c).map(|m| m.rect.center()));
                }));
            }
            if wanted(Search::Page) {
                jobs.push(Box::new(|| {
                    let ok = self.page_title.find(c).and_then(|_| self.page_ok.click(c));
                    let _ = page.set(ok);
                }));
            }
            let titles = [
                (&self.market_title, &market, Search::Market),
                (&self.fulfill_title, &fulfill, Search::Rest),
                (&self.buy_title, &buy_title, Search::Rest),
            ];
            for (ui, slot, _) in titles.into_iter().filter(|t| wanted(t.2)) {
                jobs.push(Box::new(move || {
                    let _ = slot.set(ui.find(c).map(|m| m.rect));
                }));
            }
            for ((b, ui), slot) in self.buttons.iter().zip(&buttons) {
                if !b.waits() && wants(*b) {
                    jobs.push(Box::new(move || {
                        let _ = slot.set(ui.click(c));
                    }));
                }
            }
            if wanted(Search::Rest) {
                jobs.push(Box::new(|| {
                    let _ = arrow.set(self.arrow(c));
                }));
                jobs.push(Box::new(|| {
                    let _ = energy.set(self.energy(c));
                    let _ = level.set(self.level(c));
                }));
                jobs.push(Box::new(|| {
                    let _ = gold.set(self.counter(c, &self.gold_icon));
                    let _ = gems.set(self.counter(c, &self.gem_icon));
                }));
            }
            run_parallel(&jobs);
            drop(jobs);

            // The second round: what the first one found decides which of the rest can count.
            let on = |flag: &OnceLock<bool>| flag.get().is_some_and(|&f| f);
            let shows = |rect: &OnceLock<Option<Rect>>| rect.get().is_some_and(|r| r.is_some());
            let first = |b: Button| {
                let mut slots = self.buttons.iter().zip(&buttons);
                slots.any(|((k, _), slot)| *k == b && slot.get().is_some_and(|f| f.is_some()))
            };
            let customer = [
                Button::Sell,
                Button::Surcharge,
                Button::Discount,
                Button::Refuse,
                Button::Accept,
            ]
            .into_iter()
            .any(&first);
            let market_shows = shows(&market);
            let upgrade = first(Button::UpgradeNext) && !customer;
            let counts = |b: Button| match b {
                Button::ConfirmRefuse => on(&warning) || on(&busy),
                Button::GiftConfirm => on(&gift),
                Button::Masterpiece => on(&masterpiece),
                Button::ExpandGold => on(&expand),
                Button::SlotGold => on(&slot_title),
                // (Without the market's title it still tells the market's "+" from Edit Shop's.)
                Button::RequestsTab => {
                    market_shows
                        || (first(Button::ExpandPlot)
                            && !first(Button::MarketSlot)
                            && !first(Button::CollectMarket))
                }
                Button::ListingsTab | Button::OffersTab | Button::Expired => market_shows,
                Button::BuyGold | Button::BuyGems => shows(&buy_title),
                Button::FillRequest => shows(&fulfill),
                // (With the piece's kind, below.)
                _ => false,
            };
            // A dialog covers the shop: no bubbles are looked for behind it (see below).
            let selling = !on(&warning)
                && [Button::Sell, Button::Refuse, Button::Accept]
                    .into_iter()
                    .any(&first);
            let floor = wanted(Search::Floor) && !selling && more.get().is_none_or(|m| m.is_none());
            let marks = wanted(Search::Marks);
            let shop = marks && first(Button::City);
            let world: &Canvas = world_canvas.get().unwrap_or(c);
            let k = c.hud;
            let to_hud = |(x, y): (u32, u32)| {
                (
                    ((x as f32 / k).round() as u32).min(r.size.0.saturating_sub(1)),
                    ((y as f32 / k).round() as u32).min(r.size.1.saturating_sub(1)),
                )
            };
            let tails: Vec<OnceLock<Vec<(usize, Match)>>> =
                self.bubbles.iter().map(|_| OnceLock::new()).collect();
            let mut jobs: Vec<Box<dyn Fn() + Sync + '_>> = Vec::new();
            if floor {
                // The slowest searches first, so none of them is left running alone at the end.
                for (i, slot) in tails.iter().enumerate() {
                    jobs.push(Box::new(move || {
                        let _ = slot.set(self.tails(world, k, i));
                    }));
                }
            }
            for ((b, ui), slot) in self.buttons.iter().zip(&buttons) {
                if counts(*b) && wants(*b) {
                    jobs.push(Box::new(move || {
                        let _ = slot.set(ui.click(c));
                    }));
                }
            }
            if market_shows {
                for (ui, slot) in [
                    (&self.requests_on, &requests_on),
                    (&self.offers_on, &offers_on),
                ] {
                    jobs.push(Box::new(move || {
                        let _ = slot.set(ui.find(c).map(|m| m.rect));
                    }));
                }
            }
            if first(Button::Back) && wanted(Search::Rest) {
                jobs.push(Box::new(|| {
                    let _ = pet.set(self.pet_feed.find(c).is_some());
                }));
            }
            // Building: the kind label in the upgrade dialog (with it, the dialog's gold
            // button), a finished upgrade's "COMPLETE".
            if upgrade && wanted(Search::Rest) {
                jobs.push(Box::new(|| {
                    let shown = self
                        .furniture_kinds
                        .iter()
                        .find(|(_, ui)| ui.find(c).is_some());
                    let _ = kind.set(shown.map(|&(k, _)| k));
                }));
                for ((b, ui), slot) in self.buttons.iter().zip(&buttons) {
                    if *b == Button::UpgradeGold {
                        jobs.push(Box::new(move || {
                            let _ = slot.set(ui.click(c));
                        }));
                    }
                }
            }
            if shop {
                jobs.push(Box::new(|| {
                    let _ = complete.set(self.furniture_complete.find(world).map(|m| m.rect));
                }));
            }
            run_parallel(&jobs);
            drop(jobs);

            // A green Yes counts only as the refusal's confirmation under the "Warning!" title
            // (a Yes elsewhere could spend gems). That warning covers the sell dialog, whose
            // buttons then don't count.
            let warning = warning.into_inner().unwrap_or(false);
            let busy = busy.into_inner().unwrap_or(false);
            let gift = gift.into_inner().unwrap_or(false);
            let masterpiece = masterpiece.into_inner().unwrap_or(false);
            let covered = |b: Button| {
                matches!(
                    b,
                    Button::Sell
                        | Button::Surcharge
                        | Button::Discount
                        | Button::Refuse
                        | Button::Accept
                )
            };
            let found: Vec<(Button, Found)> = self
                .buttons
                .iter()
                .zip(buttons)
                .filter_map(|((b, _), slot)| slot.into_inner().flatten().map(|f| (*b, f)))
                .collect();
            let has = |b: Button| found.iter().any(|(k, _)| *k == b);
            // Building: the gold Upgrade only in its dialog (its arrow beside it, the piece's
            // kind under its name), the gold Expand only under its title, and the furniture
            // bar's Back only with that bar's Upgrade (or where the design screens' Back sits,
            // bottom right). The sell dialog's arrows look like the upgrade dialog's: never
            // with its buttons.
            let expand = expand.into_inner().unwrap_or(false);
            // "Buy With Gold" counts only under "Trade Slot Purchase".
            let slot_dialog = slot_title.into_inner().unwrap_or(false);
            let kind = kind.into_inner().flatten();
            let (upgrade_dialog, furniture_bar) = (
                has(Button::UpgradeNext) && kind.is_some() && !customer,
                has(Button::FurnitureUpgrade),
            );
            let bottom_right = Zone::BottomRight.rect(c.size());
            // The market's requests: the tab only under the market's title (and not once
            // selected), Gold Gain only under "Fulfill From Inventory". The selected tab must
            // have its cyan arrow (Offers', in the same place, is green); the market is its
            // title over its row of tabs ("Buy From Market" ends in the same word).
            let requests_on = requests_on
                .into_inner()
                .flatten()
                .filter(|t| cyan_arrow(c.image(), *t));
            let market_title = market.into_inner().flatten();
            let market: Option<Rect> =
                market_title.filter(|_| requests_on.is_some() || has(Button::RequestsTab));
            // The "+" that buys a trade slot looks like Edit Shop's plots: anything of the
            // market's about makes it the market's (only ever pressed to buy a slot for gold).
            let market_plus = market_title.is_some()
                || has(Button::MarketSlot)
                || has(Button::CollectMarket)
                || has(Button::RequestsTab);
            let requests_on = requests_on.filter(|_| market.is_some());
            let fulfill: Option<Rect> = fulfill.into_inner().flatten();
            // Trading: the Offers tab only under the market's title (and not once selected),
            // the buy buttons only under "Buy From Market".
            let offers_on = offers_on
                .into_inner()
                .flatten()
                .filter(|_| market.is_some());
            let buy_title: Option<Rect> = buy_title.into_inner().flatten();
            // The pet's screen: its Back counts wherever it sits, and its arrows aren't the
            // tutorial's (see below).
            r.pet = pet.into_inner().unwrap_or(false) && has(Button::Back);
            // A Back that doesn't count here, kept for a screen nothing else is known on.
            let mut loose_back: Option<Found> = None;
            for (b, (at, rect)) in &found {
                let (b, at, rect) = (b, *at, *rect);
                {
                    if *b == Button::Back
                        && (r.button(Button::Back).is_some()
                            || !(furniture_bar || r.pet || bottom_right.contains(at.0, at.1)))
                    {
                        loose_back = loose_back.or(Some((at, rect)));
                        continue;
                    }
                    if (*b == Button::ConfirmRefuse && !warning)
                        || (*b == Button::GiftConfirm && !gift)
                        || (*b == Button::Masterpiece && !masterpiece)
                        // (Its Collect is the same purple button as a quest's loot's.)
                        || (*b == Button::CollectLoot && masterpiece)
                        || (matches!(b, Button::UpgradeGold | Button::UpgradeNext)
                            && !upgrade_dialog)
                        || (*b == Button::ExpandGold && !expand)
                        || (*b == Button::SlotGold && !slot_dialog)
                        || (*b == Button::RequestsTab
                            && (market.is_none() || requests_on.is_some()))
                        || (*b == Button::ListingsTab && market.is_none())
                        || (*b == Button::OffersTab
                            && (market.is_none() || offers_on.is_some()))
                        || (*b == Button::Expired && market.is_none())
                        || (matches!(b, Button::BuyGold | Button::BuyGems)
                            && buy_title.is_none())
                        || (*b == Button::FillRequest && fulfill.is_none())
                        || (warning && covered(*b))
                    {
                        continue;
                    }
                    // The market.s "+" card buys a trade slot: never Edit Shop.s plot.
                    let b = if *b == Button::ExpandPlot && market_plus {
                        &Button::AddSlot
                    } else {
                        b
                    };
                    // Quest counts only while its badge shows free parties. (Its template is the
                    // button's lower left; the badge sits up and right of it.)
                    let quest_badge = Rect::new(rect.x + 42, rect.y.saturating_sub(32), 30, 30);
                    if *b == Button::Quest && !badge_in(c, quest_badge, 13) {
                        continue;
                    }
                    r.buttons.push((*b, at));
                    r.seen.push((format!("{b:?}"), rect));
                }
            }
            // "Furniture Upgrade: ... Finish it before starting a new one.": the green Yes (the
            // refusal warning's) under that title, the red No left of it. Only the No is reported.
            if busy
                && !warning
                && let Some((_, (yes, _))) = found.iter().find(|(k, _)| *k == Button::ConfirmRefuse)
            {
                let no = (yes.0.saturating_sub(NO_LEFT_OF_YES), yes.1);
                if no_button_at(c.image(), no) {
                    r.buttons.push((Button::FinishFirstNo, no));
                    r.seen.push((
                        "FinishFirstNo".into(),
                        Rect::new(no.0.saturating_sub(50), no.1.saturating_sub(15), 100, 30),
                    ));
                }
            }
            // Retry only over the loading screen, where nothing but the error's X is beside it
            // (a green button elsewhere is never taken for it).
            if r.buttons
                .iter()
                .any(|(b, _)| !matches!(b, Button::Retry | Button::Close))
            {
                r.buttons.retain(|(b, _)| *b != Button::Retry);
                r.seen.retain(|(l, _)| l != "Retry");
            }
            // "PAGE UNLOCKED" (the Collection Book): its green OK dismisses it. (Never "Open
            // Collection Book" beside it, which leaves for the book.)
            if let Some((at, rect)) = page.into_inner().flatten() {
                r.buttons.push((Button::Continue, at));
                r.seen.push(("Continue".into(), rect));
            }
            // The city view itself (its bottom bar, nothing over it): finished upgrades.
            let city = r.button(Button::Shop).is_some() && r.button(Button::Market).is_some();
            if city {
                // In the city a "Ready" label by Quest is a party back from its quest (crafts
                // are only shown in the shop).
                for (b, _) in &mut r.buttons {
                    if *b == Button::CollectCraft {
                        *b = Button::CollectQuest;
                    }
                }
                for (label, _) in &mut r.seen {
                    if label == "CollectCraft" {
                        *label = "CollectQuest".into();
                    }
                }
            }
            // With a bigger HUD the parties' round icons are bigger and reach further left than
            // the bottom-right corner "Ready" is looked for in (live: three parties back, none
            // seen, for an hour). Look along their row left of Quest, as the shop's finished
            // crafts are counted. (Quest itself shows whatever its badge says.)
            if city
                && r.button(Button::CollectQuest).is_none()
                && let Some((_, (quest, _))) = found.iter().find(|(k, _)| *k == Button::Quest)
                && let Some((_, ui)) = self
                    .buttons
                    .iter()
                    .find(|(b, _)| *b == Button::CollectCraft)
            {
                let (w, h) = c.size();
                let y = quest.1 + SLOT_LABEL_DY;
                let row = Rect::new(
                    w / 4,
                    y.saturating_sub(15),
                    quest.0.saturating_sub(QUEST_READY_GAP + w / 4),
                    30,
                )
                .clamp(w, h);
                if let Some(m) = ui.find_in(c, row, READY_COUNT_THRESHOLD) {
                    let (x, y) = m.rect.center();
                    r.buttons
                        .push((Button::CollectQuest, (x, y.saturating_sub(READY_ABOVE))));
                    r.seen.push(("CollectQuest".into(), m.rect));
                }
            }
            if city
                && marks
                && let Some(bar) = complete_bars(world.image()).first()
            {
                let (x, y) = to_hud((bar.x, bar.y));
                let bar = Rect::new(x, y, (bar.w as f32 / k) as u32, (bar.h as f32 / k) as u32);
                r.buttons.push((Button::Complete, bar.center()));
                r.seen.push(("Complete".into(), bar));
            }
            // Building: a finished furniture upgrade's or shop expansion's "COMPLETE" (in the
            // shop: by its letters, or else by the shape of its green bar and arrow, which an
            // expansion's tag, drawn at its own size, shows too), the upgrade and expansion
            // dialogs' prices (the number under the gold button's label).
            if r.button(Button::City).is_some()
                && marks
                && let Some(bar) = complete
                    .into_inner()
                    .flatten()
                    .or_else(|| complete_bars(world.image()).first().copied())
            {
                let (x, y) = to_hud((bar.x, bar.y));
                let bar = Rect::new(x, y, (bar.w as f32 / k) as u32, (bar.h as f32 / k) as u32);
                r.buttons.push((Button::FurnitureComplete, bar.center()));
                r.seen.push(("FurnitureComplete".into(), bar));
            }
            let price = |b: Button| {
                // The row under the label, a third wider on each side (a long price is wider
                // than its label; the gem button's price sits well clear of that).
                let (_, label) = found.iter().find(|(k, _)| *k == b)?.1;
                let row = Rect::new(
                    label.x.saturating_sub(label.w / 3),
                    label.y + label.h,
                    label.w * 5 / 3,
                    label.h + 8,
                );
                parse_price(&self.price_text(c, row.clamp(c.size().0, c.size().1)))
            };
            if let Some(kind) = kind
                && r.button(Button::UpgradeGold).is_some()
            {
                r.upgrade = Some((kind, price(Button::UpgradeGold)));
            }
            if r.button(Button::ExpandGold).is_some() {
                r.expand_price = price(Button::ExpandGold);
            }
            if r.button(Button::SlotGold).is_some()
                && let Some((_, (_, label))) = found.iter().find(|(k, _)| *k == Button::SlotGold)
            {
                // The price under the label (with its coin, whose shine can read as a mark).
                let row = Rect::new(
                    label.x.saturating_sub(label.w / 3),
                    label.y + label.h,
                    label.w * 5 / 3,
                    label.h + 8,
                );
                r.slot_price = parse_price(&self.price_text(c, row.clamp(c.size().0, c.size().1)));
            }
            // The new offer's dialog: its step and numbers, and (on the steps) the arrows by
            // the number, all placed from its Next (or the summary's Confirm).
            let next = found.iter().find(|(k, _)| *k == Button::Next);
            let confirm = found.iter().find(|(k, _)| *k == Button::Confirm);
            if let Some((_, (at, _))) = next.or(confirm) {
                r.offer = self.offer_form(c, *at, next.is_none());
            }
            if let Some(form) = r.offer
                && form.step != OfferStep::Summary
            {
                let (x, y) = r.button(Button::Next).unwrap_or_default();
                let mut arrows = vec![
                    (Button::OfferLess, OFFER_LESS_DX),
                    (Button::OfferMore, OFFER_MORE_DX),
                ];
                if form.step != OfferStep::Duration {
                    arrows.push((Button::OfferMax, OFFER_MAX_DX));
                }
                for (b, dx) in arrows {
                    let at = (
                        x.saturating_add_signed(dx),
                        y.saturating_sub(OFFER_ARROW_UP),
                    );
                    let half = OFFER_ARROW_HALF;
                    r.buttons.push((b, at));
                    r.seen.push((
                        format!("{b:?}"),
                        Rect::new(
                            at.0.saturating_sub(half),
                            at.1.saturating_sub(half),
                            2 * half,
                            2 * half,
                        ),
                    ));
                }
            }
            // The market: its Requests tab's highlighted cards, a request's numbers, and the
            // gold on a finished trade.
            let label = |b: Button| {
                r.button(b)
                    .and(found.iter().find(|(k, _)| *k == b).map(|(_, (_, l))| *l))
            };
            let (fill_label, collect_label) =
                (label(Button::FillRequest), label(Button::CollectMarket));
            let (buy_gold, buy_gems) = (label(Button::BuyGold), label(Button::BuyGems));
            r.market = market.is_some();
            if let Some(tab) = requests_on {
                r.requests_tab = true;
                for card in request_cards(c, tab) {
                    r.request_cards.push(card.center());
                    r.seen.push(("Request".into(), card));
                }
            }
            if let Some(tab) = offers_on {
                r.offers_tab = true;
                for card in offer_items(c, tab) {
                    r.offer_items.push(card.center());
                    r.seen.push(("Offer".into(), card));
                }
            }
            if buy_title.is_some()
                && let Some(l) = buy_gold
            {
                r.buy = Some(self.market_buy(c, l, buy_gems));
            }
            if fulfill.is_some() {
                r.request =
                    Some(fill_label.map_or_else(RequestDeal::default, |l| self.request_deal(c, l)));
            }
            if let Some((gold, unread)) = collect_label.map(|l| self.trade_gold(c, l)) {
                (r.trade_gold, r.trade_unread) = (gold, unread);
            }
            r.upgrade_busy = busy;
            r.upgrade_finished = finished.into_inner().unwrap_or(false);
            r.shop = r.button(Button::City).is_some() && r.button(Button::Craft).is_some();
            if r.shop
                && let Some(craft) = r.button(Button::Craft)
                && let Some((_, ui)) = self
                    .buttons
                    .iter()
                    .find(|(b, _)| *b == Button::CollectCraft)
            {
                r.crafts_ready = ready_slots(c, craft)
                    .filter(|&slot| ui.find_in(c, slot, READY_COUNT_THRESHOLD).is_some())
                    .count() as u32;
            }
            r.tutorial_text = tbox.into_inner().unwrap_or(false);
            r.craft_menu = title.into_inner().unwrap_or(false);
            // The new offer's item picker, on equipment: its first card (the item the shop has
            // most of) sits in the bottom-left corner, the others in a row right of it. Every
            // whole card is read (how many, and the value).
            if picker.into_inner().unwrap_or(false) {
                let (w, h) = c.size();
                let card = |i: u32| {
                    let x = OFFER_CARD_X0 + (i as f32 * OFFER_CARD_PITCH).round() as u32;
                    Rect::new(x, h.saturating_sub(168), OFFER_CARD_W, 118)
                };
                r.buttons.push((Button::OfferItem, card(0).center()));
                for i in (0..).take_while(|&i| card(i).x + card(i).w <= w) {
                    let k = card(i);
                    let at = |(dx, dy, w, h): (u32, u32, u32, u32)| {
                        Rect::new(k.x + dx, k.y + dy, w, h).clamp(c.size().0, c.size().1)
                    };
                    r.offer_cards.push(OfferCard {
                        at: k.center(),
                        count: parse_number(&self.words_after_x(c, at(OFFER_CARD_COUNT))),
                        value: parse_number(&self.words(c, at(OFFER_CARD_VALUE))),
                    });
                    r.seen.push(("OfferItem".into(), k));
                }
            }
            r.more = more.into_inner().flatten();
            // (Part of a read can't tell a screen with no button at all, as follows, from one
            // whose buttons weren't looked for.)
            if let Some(part) = part
                && r.buttons.is_empty()
            {
                return if part.searches.contains(&Search::Floor) {
                    self.read(c)
                } else {
                    r
                };
            }
            if r.more.is_none() && r.buttons.is_empty() {
                r.more = self.story_tap(c);
            }
            // (On the pet's screen a building's upgrade timer, a green up arrow, hangs in the
            // scenery.)
            if let Some((a, rect)) = arrow.into_inner().flatten()
                && !r.pet
            {
                r.arrow = Some(a);
                r.seen.push(("Tutorial arrow".into(), rect));
            }
            // A dialog covers the shop: don't chase the bubbles dimmed behind it.
            if r.more.is_none() && !r.selling() {
                let found = tails
                    .into_iter()
                    .flat_map(|t| t.into_inner().unwrap_or_default());
                r.bubbles = self.bubbles(world, found.collect());
                // (In the shop only: a dialog's own paper is no bubble.)
                if r.shop {
                    let covered = self.covered_bubbles(world, k, &r.bubbles);
                    r.bubbles.extend(covered);
                }
                for b in &mut r.bubbles {
                    b.center = to_hud(b.center);
                    b.tail = to_hud(b.tail);
                    b.scale /= k;
                }
                // The King's crown token opens his vaults: real-money packs only (live, v0.4.4 in
                // testing, a Steam purchase for the $29.99 one, drawn right where the bubble was).
                for b in r.bubbles.iter().filter(|b| kings_token(c.image(), b)) {
                    let half = (44.0 * b.scale) as u32;
                    r.no_tap.push(Rect::new(
                        b.center.0.saturating_sub(half),
                        b.center.1.saturating_sub(half),
                        2 * half,
                        2 * half,
                    ));
                }
                r.bubbles.retain(|b| !kings_token(c.image(), b));
                // (The medal isn't listed: never a click's target, it mustn't pass for a customer's
                // bubble it overlaps either, see `Recheck::new`.)
                for b in r.bubbles.iter().filter(|b| b.kind != BubbleKind::Medal) {
                    let half = (44.0 * b.scale) as u32;
                    let label = match b.kind {
                        BubbleKind::Talk => "Talk",
                        _ => "Customer",
                    };
                    let (x, y) = (
                        b.center.0.saturating_sub(half),
                        b.center.1.saturating_sub(half),
                    );
                    r.seen
                        .push((label.into(), Rect::new(x, y, 2 * half, 2 * half)));
                }
            }
            r.energy_pct = energy.into_inner().flatten();
            r.shop_level = level.into_inner().flatten();
            r.gold = gold.into_inner().flatten();
            r.gems = gems.into_inner().flatten();
            if r.selling() {
                r.sale_card = sale_card(c);
            }
            if let Some(badge) = craft_badge(c, &r).filter(|_| r.shop) {
                r.craft_slot_free = true;
                // (Its yellow is a ring around the white number.)
                r.craft_slots = self
                    .text(c, badge)
                    .parse()
                    .ok()
                    .filter(|n| (1..=9).contains(n));
            } else if r.shop && craft_notice(c, &r) {
                r.craft_notice = true;
                // The "!" hides the count, and may stay however often the menu is opened (live,
                // v0.4.5 in testing: no craft for 50 minutes). With no craft under way at all,
                // no slot shows left of Craft: every slot is free, so one at least.
                if let Some(craft) = r.button(Button::Craft)
                    && !slot_shows(c, craft)
                {
                    r.craft_slot_free = true;
                    r.craft_slots = Some(1);
                }
            }
            // "You have begun crafting …" covers the menu's title for about 2 s after each craft
            // starts (live, v0.5.1); its tab bar still shows (the inventory has one too, but
            // never that yellow line).
            if !r.craft_menu && craft_tab(c.image()).is_some() {
                r.craft_menu = craft_message(c.image());
            }
            if r.craft_menu {
                r.craft_tab = craft_tab(c.image());
                if r.craft_tab.is_some() {
                    (r.craft_kinds, r.craft_kind) = craft_kinds(c.image());
                }
            }
            let mut cards = craft_cards(c, &r);
            r.craft_menu &= r.craft_tab.is_some() || !cards.is_empty();
            for k in &mut cards {
                k.tier = self
                    .text(c, card_tier(c.image(), k))
                    .parse()
                    .ok()
                    .filter(|t| (1..=30).contains(t));
            }
            // The card to craft: the highest tier there is everything for (the leftmost of
            // equals).
            if let Some(card) = best_card(&cards) {
                r.buttons.push((Button::CraftAgain, card.at));
            }
            r.craft_cards = cards.clone();
            for k in cards {
                let label = if k.craftable {
                    "Craftable"
                } else {
                    "Missing resources"
                };
                r.seen.push((label.into(), k.rect));
            }
            // Only when nothing else made sense: the shop with a bigger HUD than ours.
            r.hud_too_big = r.buttons.is_empty() && !r.shop && self.big_hud.find(c).is_some();
            // Else a Back along the bottom of a screen nothing else is known on: a way out to
            // try (always safe to press: it only ever leaves a screen). Not a recognized screen:
            // if it does nothing, the bot still taps past and restarts as on any unknown one.
            if !r.hud_too_big
                && !r.recognized()
                && let Some((at, rect)) = loose_back
            {
                r.back_out = Some(at);
                r.seen.push(("Back".into(), rect));
            }
            r
        }

        /// Bubble tails of size `i` (see [`BUBBLE_SCALES`]).
        /// (`hud`: how much bigger than usual the bottom bar is drawn.)
        fn tails(&self, c: &Canvas, hud: f32, i: usize) -> Vec<(usize, Match)> {
            let (w, h) = c.size();
            // Bubbles float over the shop floor, never over the bottom bar (whose top is about
            // 58 px up at the usual HUD size; a tail may hang right down to it).
            let area = Rect::new(0, 0, w, h.saturating_sub((BAR_TOP * hud) as u32));
            c.find_all(&self.bubbles[i].1, area, TAIL_THRESHOLD)
                .into_iter()
                .map(|m| (i, m))
                .collect()
        }

        /// Speech bubbles from the tails found at every size.
        fn bubbles(&self, c: &Canvas, mut found: Vec<(usize, Match)>) -> Vec<Bubble> {
            let (w, h) = c.size();
            found.sort_by(|a, b| b.1.score.total_cmp(&a.1.score));
            let mut out: Vec<Bubble> = Vec::new();
            for (i, m) in found {
                let (s, _, talk, coin, _) = &self.bubbles[i];
                let s = *s;
                let tip = (
                    m.rect.x + (TAIL_TO_TIP.0 * s) as u32,
                    m.rect.y + (TAIL_TO_TIP.1 * s) as u32,
                );
                // The same tail found at several scales: keep the best. (Judged at the bigger
                // of the two sizes: a yellow bubble's tail matches at two neighbouring ones.)
                if out.iter().any(|b| {
                    let near = (14.0 * s.max(b.scale)).max(5.0) as u32;
                    b.tail.0.abs_diff(tip.0) < near && b.tail.1.abs_diff(tip.1) < near
                }) {
                    continue;
                }
                // A real tail hangs over the world: beside its tip there is no bubble paper.
                // (Rejects "v"-shaped letters on dialog text boxes.)
                let paper = |dx: f32, dy: f32| {
                    let x = (tip.0 as f32 + dx * s).clamp(0.0, (w - 1) as f32) as u32;
                    let y = (tip.1 as f32 + dy * s).clamp(0.0, (h - 1) as f32) as u32;
                    is_paper(c.image().get(x, y))
                };
                let beside = [-24.0, -16.0, 16.0, 24.0]
                    .into_iter()
                    .flat_map(|dx| [(dx, -12.0), (dx, -4.0)]);
                if beside.filter(|&(dx, dy)| paper(dx, dy)).count() >= 4 {
                    continue;
                }
                let center = (
                    m.rect.x + (TAIL_TO_CENTER.0 * s) as u32,
                    (m.rect.y as f32 + TAIL_TO_CENTER.1 * s).max(0.0) as u32,
                );
                // What's inside: search the bubble body above the tail.
                let body = Rect::new(
                    (m.rect.x as f32 - 40.0 * s).max(0.0) as u32,
                    (m.rect.y as f32 - 95.0 * s).max(0.0) as u32,
                    (110.0 * s) as u32,
                    (95.0 * s) as u32,
                );
                let has = |t: &Template| {
                    let (tw, th) = t.size();
                    let area = Rect::new(body.x, body.y, body.w + tw - 1, body.h + th - 1);
                    !c.find_all(t, area, CONTENT_THRESHOLD).is_empty()
                };
                let kind = if has(talk) {
                    BubbleKind::Talk
                } else if medal(c.image(), center, s) {
                    BubbleKind::Medal
                } else if s >= 0.5 && has(coin) {
                    // (Too small to tell a coin from other round gold icons below that.)
                    BubbleKind::Coin
                } else {
                    BubbleKind::Item
                };
                // Cream bubbles are near-white; yellow ones have much less blue.
                let p = c.image().get(
                    (m.rect.x + (22.0 * s) as u32).min(w - 1),
                    (m.rect.y + (4.0 * s) as u32).min(h - 1),
                );
                let yellow = p[2] as i32 + 60 < p[0] as i32;
                out.push(Bubble {
                    center,
                    tail: tip,
                    kind,
                    yellow,
                    scale: s,
                    score: m.score,
                });
            }
            out
        }

        /// Speech bubbles whose lower part (and tail) is hidden behind the bottom bar or the
        /// crafting slots, as the customers at the front of the queue are when the camera
        /// leaves the counter low on screen: found by their paper's top edge and sides
        /// instead. `found`: the bubbles already found by their tails. Each is tapped on its
        /// visible part (never on the bar below it).
        fn covered_bubbles(&self, c: &Canvas, hud: f32, found: &[Bubble]) -> Vec<Bubble> {
            let img = c.image();
            let (w, h) = c.size();
            let bar = h.saturating_sub((BAR_TOP * hud) as u32);
            let paper = |x: u32, y: u32| x < w && y < h && is_paper(img.get(x, y));
            let smallest = BUBBLE_SCALES[BUBBLE_SCALES.len() - 1];
            let (min_w, max_w) = ((BUBBLE_W * smallest * 0.85) as u32, (BUBBLE_W * 1.1) as u32);
            let mut out: Vec<Bubble> = Vec::new();
            // A bubble whose tail reaches the bar has its top at most this far above it.
            let first = bar.saturating_sub((BUBBLE_TO_TIP + 4.0) as u32);
            for y in first.max(1)..bar.saturating_sub(4) {
                let mut x = 0;
                while x < w {
                    if !paper(x, y) || paper(x, y - 1) {
                        x += 1;
                        continue;
                    }
                    // A run of paper along this row, with none right above its middle.
                    let x0 = x;
                    while paper(x, y) {
                        x += 1;
                    }
                    let mid = (x0 + x) / 2;
                    // Its full width a little lower (below the rounded corners).
                    let row = y + 2;
                    if !paper(mid, row) {
                        continue;
                    }
                    let (mut l, mut r) = (mid, mid);
                    while l > 0 && paper(l - 1, row) {
                        l -= 1;
                    }
                    while paper(r + 1, row) {
                        r += 1;
                    }
                    let len = r + 1 - l;
                    if !(min_w..=max_w).contains(&len) {
                        continue;
                    }
                    let s = len as f32 / BUBBLE_W;
                    // Its tail would hang past the bar's top (else the tails were enough).
                    if (y as f32 + BUBBLE_TO_TIP * s) < bar as f32 {
                        continue;
                    }
                    // Already found (by its tail), or this one's top found at another row.
                    let center = (mid, y + (BUBBLE_TO_CENTER * s) as u32);
                    let known = found.iter().chain(&out).any(|b| {
                        let reach = (BUBBLE_W * s.max(b.scale)) as u32;
                        b.center.0.abs_diff(center.0) < reach / 2
                            && b.center.1.abs_diff(center.1) < reach
                    });
                    if known {
                        continue;
                    }
                    // Nothing but sky above the top edge (not the inside of something paper).
                    let above = (l..=r).filter(|&x| paper(x, y - 1)).count() as u32;
                    if above * 4 > len {
                        continue;
                    }
                    // A solid band of paper along the top...
                    let band = ((6.0 * s) as u32).max(2);
                    let solid = (y..y + band).all(|yy| {
                        (l + 2..r - 1).filter(|&x| paper(x, yy)).count() as u32 * 10
                            >= (len - 3) * 9
                    });
                    if !solid {
                        continue;
                    }
                    // ...paper sides from there down until something covers them...
                    let (sl, sr) = (l + 1, r - 1);
                    let mut bottom = y;
                    while bottom + 1 < h && paper(sl, bottom + 1) && paper(sr, bottom + 1) {
                        bottom += 1;
                    }
                    let seen = bottom.min(bar) - y;
                    if (seen as f32) < (30.0 * s).max(10.0) {
                        continue;
                    }
                    // ...that go on past where its tail would have been found (else it is no
                    // bubble whose tail the bar hides)...
                    let body = BUBBLE_TO_TIP * s - TAIL_TIP_BELOW_BODY * s;
                    if (bottom as f32) < y as f32 + body.min((bar - y) as f32) - 2.0 {
                        continue;
                    }
                    // ...and something drawn inside (an item, a gift, a "!").
                    let inside = Rect::new(
                        l + (14.0 * s) as u32,
                        y + band + (4.0 * s) as u32,
                        len.saturating_sub((28.0 * s) as u32),
                        seen.saturating_sub(band + (4.0 * s) as u32),
                    );
                    let cells = inside.w * inside.h;
                    let drawn = (inside.y..inside.y + inside.h)
                        .flat_map(|yy| (inside.x..inside.x + inside.w).map(move |x| (x, yy)))
                        .filter(|&(x, yy)| !paper(x, yy))
                        .count() as u32;
                    if cells == 0 || drawn * 5 < cells {
                        continue;
                    }
                    let p = img.get(mid, y + 2);
                    // Tap the middle of what shows of it.
                    let tap = (mid, center.1.min(y + seen / 2));
                    let talk = self
                        .bubbles
                        .iter()
                        .min_by(|a, b| (a.0 - s).abs().total_cmp(&(b.0 - s).abs()));
                    let kind = match talk {
                        _ if medal(img, center, s) => BubbleKind::Medal,
                        Some((_, _, _, _, top)) => {
                            let (tw, th) = top.size();
                            let area = Rect::new(l, y, len + tw, (seen + th).min(h - y));
                            if c.find_all(top, area, CONTENT_THRESHOLD).is_empty() {
                                BubbleKind::Item
                            } else {
                                BubbleKind::Talk
                            }
                        }
                        None => BubbleKind::Item,
                    };
                    out.push(Bubble {
                        center: tap,
                        tail: (mid, y + (BUBBLE_TO_TIP * s) as u32),
                        kind,
                        yellow: p[2] as i32 + 60 < p[0] as i32,
                        scale: s,
                        score: 0.0,
                    });
                }
            }
            out
        }

        /// The tutorial arrow, if any. It is bright pure green, so look only at green blobs.
        fn arrow(&self, c: &Canvas) -> Option<(Arrow, Rect)> {
            let mut best: Option<(Arrow, Rect)> = None;
            let green = |[r, g, b]: [u8; 3]| {
                let (r, g, b) = (r as i32, g as i32, b as i32);
                g > 200 && g > r + 120 && g > b + 80
            };
            for blob in blobs(c.image(), Rect::ALL, 300, green) {
                // About the arrow's size (the craft menu's long green bars are not arrows).
                if !(35..=80).contains(&blob.w) || !(35..=80).contains(&blob.h) {
                    continue;
                }
                for (dir, tip, t) in &self.arrows {
                    // The green fills the template but for its 1-4 px outline.
                    let (tw, th) = t.size();
                    let area = Rect::new(
                        blob.x.saturating_sub(8),
                        blob.y.saturating_sub(8),
                        tw + 11,
                        th + 11,
                    );
                    if let Some(&m) = c.find_all(t, area, ARROW_THRESHOLD).first()
                        && best.is_none_or(|(b, _)| m.score > b.score)
                    {
                        let arrow = Arrow {
                            tip: (m.rect.x + tip.0, m.rect.y + tip.1),
                            dir: *dir,
                            score: m.score,
                        };
                        best = Some((arrow, m.rect));
                    }
                }
            }
            best
        }

        /// The characters inside work-space rect `r`, read at the frame's own resolution.
        pub fn text(&self, c: &Canvas, r: Rect) -> String {
            self.glyphs.read(&c.orig, c.to_orig(r))
        }

        /// A gold price after its coin, in work-space rect `r`: [`Library::text`] from the
        /// first character that isn't the coin's shine ([`coin_shine`]). Only the shine is
        /// left out, by where it sits: a "," or "." of the price itself is kept, so a price
        /// that lost its first digits (",250,000" of "1,250,000", cut off) reads as no price.
        fn price_text(&self, c: &Canvas, r: Rect) -> String {
            let row = c.to_orig(r);
            let parts = runs(&c.orig, row);
            let Some(first) = parts.get(coin_shine(&parts)) else {
                return String::new();
            };
            let price = Rect::new(first.x, row.y, row.x + row.w - first.x, row.h);
            self.glyphs.read(&c.orig, price)
        }

        /// The gem price in row `r` (work space): its characters from the first one that isn't
        /// part of the gem before it (whose light facets read as text: a run with gem-blue in it).
        fn gem_price_text(&self, c: &Canvas, r: Rect) -> String {
            let row = c.to_orig(r);
            let img = &c.orig;
            let gem = |p: &Rect| {
                let blue = (p.y..p.y + p.h)
                    .flat_map(|y| (p.x..p.x + p.w).map(move |x| (x, y)))
                    .filter(|&(x, y)| is_gem_blue(img.get(x, y)))
                    .count();
                blue * 10 >= (p.w * p.h) as usize
            };
            let parts = runs(img, row);
            let Some(first) = parts.iter().find(|p| !gem(p)) else {
                return String::new();
            };
            let price = Rect::new(first.x, row.y, row.x + row.w - first.x, row.h);
            self.glyphs.read(img, price)
        }

        /// Like [`Library::text`], with a space where a gap between characters is a word's
        /// ("12 Hours"), for [`parse_number`].
        fn words(&self, c: &Canvas, r: Rect) -> String {
            self.glyphs.read_words(&c.orig, c.to_orig(r))
        }

        /// [`Library::words`] in `r` after any shorter marks at its start: an amount written
        /// after a small "x" ("x22"), which doesn't read (and isn't a digit lost).
        fn words_after_x(&self, c: &Canvas, r: Rect) -> String {
            let row = c.to_orig(r);
            let parts = runs(&c.orig, row);
            let Some(tallest) = parts.iter().map(|p| p.h).max() else {
                return String::new();
            };
            let Some(first) = parts.iter().find(|p| p.h * 5 >= tallest * 4) else {
                return String::new();
            };
            let amount = Rect::new(first.x, row.y, row.x + row.w - first.x, row.h);
            self.glyphs.read_words(&c.orig, amount)
        }

        /// Energy from the "93/290" counter next to the lightning icon. Only the inside of the
        /// counter's frame is read: with the rows just above it, bright scenery there (snow, a
        /// pale wall) joined the digits below into '?', and the number read as nothing or
        /// without its first digits ("293/293" as 31% or 1%: live, over 7 runs, 435 of 1856
        /// sale decisions were made at 0-31% energy and none at 32-61%).
        fn energy(&self, c: &Canvas) -> Option<u8> {
            let icon = self.energy_icon.find(c)?;
            let (iw, ih) = (icon.rect.w, icon.rect.h);
            let text = Rect::new(
                icon.rect.x + iw * 3 / 4,
                icon.rect.y + ih * 3 / 10,
                iw * 5 / 3,
                ih * 5 / 8,
            );
            // A character at the area's edge may be cut off there, or have lost a neighbour.
            let area = c.to_orig(text);
            let parts = runs(&c.orig, area);
            let (first, last) = (parts.first()?, parts.last()?);
            if first.x == area.x || last.x + last.w == area.x + area.w {
                return None;
            }
            parse_energy(&self.text(c, text))
        }

        /// The number on the counter right of a HUD icon ("29.86M", "5,697", "347").
        fn counter(&self, c: &Canvas, icon: &Ui) -> Option<u64> {
            let icon = icon.find(c)?;
            let (iw, ih) = (icon.rect.w, icon.rect.h);
            let text = Rect::new(
                icon.rect.x + iw,
                icon.rect.y + ih / 8,
                iw * 9 / 4,
                ih * 3 / 4,
            );
            parse_amount(&self.text(c, text))
        }

        /// "Fulfill From Inventory"'s numbers, placed from its Gold Gain label (`label`, as
        /// matched): the gain under it, base value and stock in the rows up and right of it.
        fn request_deal(&self, c: &Canvas, label: Rect) -> RequestDeal {
            let k = label.w as f32 / 50.0;
            let at = |dx: f32, dy: f32, w: f32, h: f32| {
                Rect::new(
                    (label.x as f32 + dx * k).max(0.0) as u32,
                    (label.y as f32 + dy * k).max(0.0) as u32,
                    (w * k) as u32,
                    (h * k) as u32,
                )
                .clamp(c.size().0, c.size().1)
            };
            let read = |r: Rect| parse_count(&self.text(c, r));
            RequestDeal {
                gain: read(at(-16.0, 16.0, 83.0, 24.0)),
                value: read(at(133.0, -78.0, 50.0, 18.0)),
                stock: read(at(133.0, -57.0, 50.0, 18.0)),
            }
        }

        /// "Buy From Market"'s numbers, placed from its "Gold Price" label (`gold`, as matched)
        /// and "Gems Price" (`gems`): the base value and "In Inventory" up and right of them
        /// (printed flush right, after a coin and a crate), and each price under its label
        /// (after its coin or gem).
        fn market_buy(&self, c: &Canvas, gold: Rect, gems: Option<Rect>) -> MarketBuy {
            let k = gold.w as f32 / 54.0;
            let at = |from: Rect, dx: f32, dy: f32, w: f32, h: f32| {
                Rect::new(
                    (from.x as f32 + dx * k).max(0.0) as u32,
                    (from.y as f32 + dy * k).max(0.0) as u32,
                    (w * k) as u32,
                    (h * k) as u32,
                )
                .clamp(c.size().0, c.size().1)
            };
            // The last word of a row: its number, whatever the icon before it read as.
            let row = |dy: f32| {
                let words = self.words(c, at(gold, 120.0, dy, 66.0, 16.0));
                parse_count(words.rsplit(' ').next().unwrap_or(""))
            };
            let price = |label: Rect| {
                parse_count(&self.price_text(c, at(label, -30.0, 17.0, 115.0, 18.0)))
                    .filter(|&p| p > 0)
            };
            let gem_price = |label: Rect| {
                parse_count(&self.gem_price_text(c, at(label, -30.0, 17.0, 115.0, 18.0)))
                    .filter(|&p| p > 0)
            };
            MarketBuy {
                value: row(-77.0).filter(|&v| v > 0),
                stock: row(-57.0),
                gold: price(gold),
                gems: gems.and_then(gem_price),
            }
        }

        /// A finished trade's card ("x378" over "COLLECT!", `label` as matched): the gold it
        /// pays, if its picture is a gold coin and the amount reads; and whether it is an
        /// offer's card paid in gold whose amount didn't read. A finished request of the
        /// shop's own (a cyan arrow by "Requests" where an offer's card has a green one by
        /// "Offers") pays items, and an offer paid in gems shows no gold coin: neither is gold
        /// missed.
        fn trade_gold(&self, c: &Canvas, label: Rect) -> (Option<u64>, bool) {
            let k = label.w as f32 / 58.0;
            let at = |dx: f32, dy: f32, w: f32, h: f32| {
                Rect::new(
                    (label.x as f32 + dx * k).max(0.0) as u32,
                    (label.y as f32 + dy * k).max(0.0) as u32,
                    (w * k) as u32,
                    (h * k) as u32,
                )
                .clamp(c.size().0, c.size().1)
            };
            let img = c.image();
            let count = |r: Rect, f: fn(i32, i32, i32) -> bool| {
                (r.y..r.y + r.h)
                    .flat_map(|y| (r.x..r.x + r.w).map(move |x| (x, y)))
                    .filter(|&(x, y)| {
                        let [r, g, b] = img.get(x, y).map(i32::from);
                        f(r, g, b)
                    })
                    .count()
            };
            let request = count(at(8.0, -8.0, 14.0, 10.0), |r, _, b| b > 170 && r < 120) >= 4;
            let coin = at(12.0, -44.0, 24.0, 14.0);
            let gold = count(coin, |r, g, b| r > 200 && g > 120 && b < 100 && r - b > 120);
            let paid_in_gold = gold * 3 >= (coin.w * coin.h) as usize;
            let amount = paid_in_gold
                .then(|| self.trade_amount(c, at(4.0, -26.0, 52.0, 17.0)))
                .flatten();
            (amount, paid_in_gold && amount.is_none() && !request)
        }

        /// The amount in a finished trade's row `row` (work space): "x378", "x18k", "x18.8k".
        /// It is printed flush right, so the row reaches well left of where a short one
        /// starts. The amount starts at the first character as tall as the rest, right after
        /// the shorter "x" sitting on the same line (which, drawn small, can come apart in
        /// two); without that "x" (cut off, or something else there) it is nothing.
        fn trade_amount(&self, c: &Canvas, row: Rect) -> Option<u64> {
            let row = c.to_orig(row);
            let parts = runs(&c.orig, row);
            let tallest = parts.iter().map(|p| p.h).max()?;
            let first = parts.iter().position(|p| p.h * 5 >= tallest * 4)?;
            let (x, digit) = (parts.get(first.checked_sub(1)?)?, parts[first]);
            let bottom = |p: &Rect| p.y + p.h;
            if x.y <= digit.y || bottom(x).abs_diff(bottom(&digit)) * 4 > tallest {
                return None;
            }
            let amount = Rect::new(digit.x, row.y, row.x + row.w - digit.x, row.h);
            parse_trade(&format!("x{}", self.trade_glyphs.read(&c.orig, amount)))
        }

        /// Shop level from the blue shield badge in the top-left corner.
        fn level(&self, c: &Canvas) -> Option<u32> {
            let blue = |[r, g, b]: [u8; 3]| b > 200 && r < 90 && (60..200).contains(&g);
            let zone = Zone::TopLeft.rect(c.size());
            let badge = blobs(c.image(), zone, 120, blue)
                .into_iter()
                .max_by_key(|r| r.w * r.h)?;
            if !(15..=45).contains(&badge.w) || !(8..=45).contains(&badge.h) {
                return None;
            }
            let digits = self.glyphs.read(&c.orig, c.to_orig(badge.pad(2)));
            digits.parse().ok().filter(|&l| (1..=200).contains(&l))
        }

        /// The new offer's dialog, from its Next at `at` (or, on the summary, its Confirm).
        /// None unless one of the step tabs is lit (yellow) or, for the summary, its rows read.
        fn offer_form(&self, c: &Canvas, at: (u32, u32), summary: bool) -> Option<OfferForm> {
            let (w, h) = c.size();
            let rect = |(dx, dy, rw, rh): (i32, i32, u32, u32)| {
                Rect::new(
                    at.0.saturating_add_signed(dx),
                    at.1.saturating_add_signed(dy),
                    rw,
                    rh,
                )
                .clamp(w, h)
            };
            let number = |area| parse_number(&self.words(c, rect(area)));
            if summary {
                let form = OfferForm {
                    step: OfferStep::Summary,
                    value: number(SUMMARY_QUANTITY),
                    info: [number(SUMMARY_EACH), None],
                    gold: gold_pixels(c.image(), rect(SUMMARY_EACH)) >= SUMMARY_COIN_PX,
                    hours: number(SUMMARY_HOURS),
                };
                return (form.value.is_some() || form.info[0].is_some()).then_some(form);
            }
            let lit = |area| {
                let r = rect(area);
                let yellow = (r.y..r.y + r.h)
                    .flat_map(|y| (r.x..r.x + r.w).map(move |x| (x, y)))
                    .filter(|&(x, y)| is_tab_yellow(c.image().get(x, y)))
                    .count();
                yellow * 2 >= (r.w * r.h) as usize
            };
            let step = [
                (OfferStep::Quantity, OFFER_TAB_QUANTITY),
                (OfferStep::Price, OFFER_TAB_PRICE),
                (OfferStep::Duration, OFFER_TAB_DURATION),
            ]
            .into_iter()
            .find(|&(_, area)| lit(area))?
            .0;
            let value = number(OFFER_BOX);
            Some(OfferForm {
                step,
                hours: (step == OfferStep::Duration).then_some(value).flatten(),
                value,
                info: [number(OFFER_INFO[0]), number(OFFER_INFO[1])],
                gold: gold_coin(c.image(), rect(OFFER_COIN)),
            })
        }
    }

    // ---------------------------------------------------------------------------------------
    // The market's new offer: its item picker and dialog, laid out at fixed places (work space,
    // the same at either HUD size), from a large-HUD capture at 1600x900.

    /// Picker cards: the first card's left edge, the distance between cards, a card's width,
    /// and inside a card the "x22" count and the value under "Value" (x, y, w, h).
    const OFFER_CARD_X0: u32 = 5;
    const OFFER_CARD_PITCH: f32 = 102.75;
    const OFFER_CARD_W: u32 = 95;
    const OFFER_CARD_COUNT: (u32, u32, u32, u32) = (64, 26, 31, 19);
    const OFFER_CARD_VALUE: (u32, u32, u32, u32) = (18, 72, 77, 26);

    /// The offer dialog's steps, from its Next's centre (dx, dy, w, h): the step tabs (the
    /// lit one is yellow), the number between the arrows, the two rows of numbers above it
    /// and the coin at the price's left.
    const OFFER_TAB_QUANTITY: (i32, i32, u32, u32) = (-200, -136, 82, 12);
    const OFFER_TAB_PRICE: (i32, i32, u32, u32) = (-104, -136, 82, 12);
    const OFFER_TAB_DURATION: (i32, i32, u32, u32) = (-8, -136, 82, 12);
    const OFFER_BOX: (i32, i32, u32, u32) = (-102, -56, 100, 24);
    const OFFER_INFO: [(i32, i32, u32, u32); 2] = [(-25, -95, 62, 15), (-25, -79, 62, 16)];
    const OFFER_COIN: (i32, i32, u32, u32) = (-118, -51, 12, 12);
    /// The arrows: how far above Next, and left (-) or right of it; how big.
    const OFFER_ARROW_UP: u32 = 45;
    const OFFER_LESS_DX: i32 = -146;
    const OFFER_MORE_DX: i32 = 19;
    const OFFER_MAX_DX: i32 = 50;
    const OFFER_ARROW_HALF: u32 = 12;
    /// The summary, from its Confirm's centre: its three rows, the quantity, the gold each
    /// brings after tax (its coin left of it) and the hours ("12 Hours", an hourglass left of
    /// it). Each is printed flush right (by the price's "i"), so it starts further left the
    /// longer it is: a row is read from well left of its longest number up to that edge, and
    /// the coin is any gold in the price's row, of at least this many pixels.
    const SUMMARY_QUANTITY: (i32, i32, u32, u32) = (-78, -112, 92, 14);
    const SUMMARY_EACH: (i32, i32, u32, u32) = (-78, -94, 92, 14);
    const SUMMARY_HOURS: (i32, i32, u32, u32) = (-78, -75, 92, 14);
    const SUMMARY_COIN_PX: usize = 30;

    /// A lit step tab's yellow.
    fn is_tab_yellow([r, g, b]: [u8; 3]) -> bool {
        r > 200 && g > 160 && b < 90
    }

    /// Is `r` of `img` mostly the gold coin (orange-yellow)? A gem's blue, or nothing, isn't.
    fn gold_coin(img: &Image, r: Rect) -> bool {
        r.w * r.h > 0 && gold_pixels(img, r) * 4 >= (r.w * r.h) as usize
    }

    /// How many pixels of `r` in `img` are the gold coin's orange-yellow.
    fn gold_pixels(img: &Image, r: Rect) -> usize {
        (r.y..r.y + r.h)
            .flat_map(|y| (r.x..r.x + r.w).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let [r, g, b] = img.get(x, y).map(|v| v as i32);
                r > 190 && g > 80 && r - b > 120
            })
            .count()
    }

    // ---------------------------------------------------------------------------------------
    // Crafting: the free-slot badge on Craft, and the item cards in the crafting menu.
    //
    // The crafting menu lays its cards out at fixed places in a 16:9 window (the game is started
    // at 1600x900) and always opens scrolled to the start, so cards are looked at where they
    // sit rather than searched for.

    /// Crafting menu cards (work space; the row hangs from the bottom edge, so heights are
    /// measured up from it): first card's centre x, distance between cards, the portrait's
    /// centre, a spot of plain card background, the band holding the "have/need" requirement
    /// numbers, and the card's top and bottom.
    const CARD_X0: f32 = 52.5;
    const CARD_PITCH: f32 = 103.1;
    const CARD_HALF_W: u32 = 46;
    const CARD_PORTRAIT_UP: u32 = 144;
    /// How far round a portrait's centre its circle is sampled (see [`card_locked`]).
    const CARD_RING: f32 = 24.0;
    const CARD_BG_UP: u32 = 133;
    /// ...and another, between its name and its needs: a green badge counting the crafts of the
    /// item under way covers the first.
    const CARD_BG_LOW_UP: u32 = 98;
    const CARD_NEEDS_UP: (u32, u32) = (87, 70);
    const CARD_TOP_UP: u32 = 171;
    const CARD_BOTTOM_UP: u32 = 51;
    /// The tier number in a card's top-left corner: how far left of the card's centre and up
    /// from the bottom edge it starts, and its size.
    const CARD_TIER_LEFT: u32 = 43;
    const CARD_TIER_UP: u32 = 167;
    const CARD_TIER_SIZE: (u32, u32) = (8, 11);

    /// The market's Requests tab: its six cards (three by two), their top-left corners from the
    /// selected tab's match (work space, at the template's size), and their size.
    const REQUEST_CARDS: [(i32, i32); 6] = [
        (-136, 35),
        (-45, 35),
        (45, 35),
        (-136, 107),
        (-45, 107),
        (45, 107),
    ];
    const REQUEST_CARD: (u32, u32) = (83, 64);
    /// A spot of plain card background, left of the price: (left, top, width, height) in a card.
    const REQUEST_CARD_BG: (u32, u32, u32, u32) = (2, 45, 16, 5);

    /// Request cards the game highlights (a lighter background): items the shop has.
    pub fn request_cards(c: &Canvas, tab: Rect) -> Vec<Rect> {
        let k = tab.w as f32 / 54.0;
        let s = |v: u32| (v as f32 * k).round() as u32;
        let img = c.image();
        REQUEST_CARDS
            .iter()
            .filter_map(|&(dx, dy)| {
                let x = tab.x as i32 + (dx as f32 * k).round() as i32;
                let y = tab.y as i32 + (dy as f32 * k).round() as i32;
                let card = Rect::new(
                    u32::try_from(x).ok()?,
                    u32::try_from(y).ok()?,
                    s(REQUEST_CARD.0),
                    s(REQUEST_CARD.1),
                );
                (card.x + card.w <= img.w && card.y + card.h <= img.h).then_some(card)
            })
            .filter(|card| {
                let (bx, by, bw, bh) = REQUEST_CARD_BG;
                let bg = Rect::new(card.x + s(bx), card.y + s(by), s(bw).max(1), s(bh).max(1));
                let lit = (bg.y..bg.y + bg.h)
                    .flat_map(|y| (bg.x..bg.x + bg.w).map(move |x| (x, y)))
                    .filter(|&(x, y)| is_request_lit(img.get(x, y)))
                    .count();
                lit * 5 >= (bg.w * bg.h) as usize * 3
            })
            .collect()
    }

    /// The market's Offers tab: its six item cards (three by two), their top-left corners from
    /// the selected tab's match (work space, at the template's size), and their size.
    const OFFER_ITEMS: [(i32, i32); 6] = [
        (-78, 34),
        (13, 34),
        (103, 34),
        (-78, 105),
        (13, 105),
        (103, 105),
    ];
    const OFFER_ITEM: (u32, u32) = (84, 68);

    /// The Offers tab's item cards (all six: each opens "Buy From Market").
    pub fn offer_items(c: &Canvas, tab: Rect) -> Vec<Rect> {
        let k = tab.w as f32 / 49.0;
        let s = |v: u32| (v as f32 * k).round() as u32;
        let img = c.image();
        OFFER_ITEMS
            .iter()
            .filter_map(|&(dx, dy)| {
                let x = tab.x as i32 + (dx as f32 * k).round() as i32;
                let y = tab.y as i32 + (dy as f32 * k).round() as i32;
                let card = Rect::new(
                    u32::try_from(x).ok()?,
                    u32::try_from(y).ok()?,
                    s(OFFER_ITEM.0),
                    s(OFFER_ITEM.1),
                );
                (card.x + card.w <= img.w && card.y + card.h <= img.h).then_some(card)
            })
            .collect()
    }

    /// The selected Requests tab's arrow, in the left quarter of its match `tab`, is cyan.
    fn cyan_arrow(img: &Image, tab: Rect) -> bool {
        let a = Rect::new(tab.x, tab.y, (tab.w / 4).max(1), tab.h).clamp(img.w, img.h);
        let cyan = (a.y..a.y + a.h)
            .flat_map(|y| (a.x..a.x + a.w).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let [r, g, b] = img.get(x, y).map(i32::from);
                b > 170 && g > 140 && r < 120
            })
            .count();
        cyan * 8 >= (a.w * a.h) as usize
    }

    /// A highlighted request card's mauve (a plain card is a darker purple).
    fn is_request_lit([r, g, b]: [u8; 3]) -> bool {
        let (r, g, b) = (r as i32, g as i32, b as i32);
        r >= 70 && b >= 52 && r >= g + 25 && r < 200
    }

    /// Card background: plain purple, or the yellow of a highlighted item. Locked cards are
    /// grey and never counted.
    /// A card's portrait at `at` is on a locked recipe's blue circle: most of a ring round it,
    /// inside the circle's edge and outside most item art, is blue.
    fn card_locked(img: &Image, at: (u32, u32)) -> bool {
        let blue = |[r, g, b]: [u8; 3]| {
            let (r, g, b) = (r as i32, g as i32, b as i32);
            b > 110 && b > r + 50 && b > g + 20
        };
        let ring = (0..24).map(|i| {
            let a = i as f32 * std::f32::consts::TAU / 24.0;
            let x = at.0 as f32 + CARD_RING * a.cos();
            let y = at.1 as f32 + CARD_RING * a.sin();
            (x.max(0.0) as u32, y.max(0.0) as u32)
        });
        ring.filter(|&(x, y)| x < img.w && y < img.h && blue(img.get(x, y)))
            .count()
            >= 12
    }

    fn is_card_bg([r, g, b]: [u8; 3]) -> bool {
        let (r, g, b) = (r as i32, g as i32, b as i32);
        let purple = (70..115).contains(&r) && (35..62).contains(&g) && (55..85).contains(&b);
        let yellow = r > 230 && (150..225).contains(&g) && b < 120;
        purple || yellow
    }

    /// The badge on a card counting the crafts of it under way: dark green, filling up with a
    /// bright one.
    fn is_badge_green([r, g, b]: [u8; 3]) -> bool {
        let (r, g, b) = (r as i32, g as i32, b as i32);
        g > 90 && g > r + 40 && g > b + 25
    }

    /// Requirement text the game prints in red: not enough of it.
    fn is_missing_red([r, g, b]: [u8; 3]) -> bool {
        let (r, g, b) = (r as i32, g as i32, b as i32);
        r > 190 && r - g > 100 && r - b > 110
    }

    /// An item card in the crafting menu.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Card {
        /// Where to tap it (its portrait) and its area, in work-space pixels.
        pub at: (u32, u32),
        pub rect: Rect,
        /// Unlocked, and no requirement shown in red.
        pub craftable: bool,
        /// The item's tier, from the number in the card's top-left corner, when it reads (a
        /// higher tier is worth more).
        pub tier: Option<u32>,
    }

    /// The card worth crafting most among `cards`: the highest tier there is everything for
    /// (a tier that didn't read counts as the lowest), the leftmost of equals.
    pub fn best_card(cards: &[Card]) -> Option<&Card> {
        cards
            .iter()
            .filter(|k| k.craftable)
            .rev()
            .max_by_key(|k| k.tier.unwrap_or(0))
    }

    /// Where the tier number sits on card `k` (work space): on the dark red disc inside the
    /// copper ring in its top-left corner. The disc is looked for around where it usually is
    /// (cards drift a few pixels along the row in a window that isn't 16:9); the number is
    /// read inside it, clear of the ring's bright edge.
    fn card_tier(img: &Image, k: &Card) -> Rect {
        let usual = Rect::new(
            k.at.0.saturating_sub(CARD_TIER_LEFT),
            img.h.saturating_sub(CARD_TIER_UP),
            CARD_TIER_SIZE.0,
            CARD_TIER_SIZE.1,
        );
        let red = |[r, g, b]: [u8; 3]| {
            let (r, g, b) = (r as i32, g as i32, b as i32);
            r >= 90 && g < 80 && r >= g + 50 && r >= b + 50
        };
        let around = Rect::new(
            usual.x.saturating_sub(6),
            usual.y.saturating_sub(5),
            usual.w + 12,
            usual.h + 10,
        );
        let disc = blobs(img, around, 12, red)
            .into_iter()
            .filter(|d| (6..=16).contains(&d.w) && (6..=16).contains(&d.h))
            .max_by_key(|d| d.w * d.h);
        match disc {
            Some(d) => Rect::new(
                d.x + 1,
                d.y + 1,
                d.w.saturating_sub(2),
                d.h.saturating_sub(2),
            ),
            None => usual,
        }
        .clamp(img.w, img.h)
    }

    /// The crafting menu's category tabs, along the bottom right: ★ (recent items, bookmarks),
    /// weapons, armor, other (herbs, potions... accessories) and enchantments.
    pub const CRAFT_TABS: usize = 5;
    /// Their centres (work space): the first's left of the right edge, the distance between
    /// them, and their height up from the bottom edge.
    const CRAFT_TAB_X0: f32 = 196.0;
    const CRAFT_TAB_PITCH: f32 = 43.25;
    const CRAFT_TAB_UP: u32 = 21;
    /// The kinds of the selected category along the bottom left (swords, axes, daggers...):
    /// the first's centre, the distance between them, their height up from the bottom edge.
    const CRAFT_KIND_X0: f32 = 15.7;
    const CRAFT_KIND_PITCH: f32 = 31.1;
    const CRAFT_KIND_UP: u32 = 23;

    /// Where category tab `i` of the crafting menu is, in a work space of `size`.
    pub fn craft_tab_at(size: (u32, u32), i: usize) -> (u32, u32) {
        let x = size.0 as f32 - CRAFT_TAB_X0 + CRAFT_TAB_PITCH * i as f32;
        (
            x.round().max(0.0) as u32,
            size.1.saturating_sub(CRAFT_TAB_UP),
        )
    }

    /// The crafting menu's selected category tab, if its tab bar is there: one tab lit yellow
    /// along its bottom edge (below the icon), the others dark.
    fn craft_tab(img: &Image) -> Option<usize> {
        let (w, h) = (img.w, img.h);
        if w < 300 || h < 200 {
            return None;
        }
        let y = h - 4;
        let yellow = |[r, g, b]: [u8; 3]| r > 230 && (150..230).contains(&g) && b < 60;
        let dark = |p: [u8; 3]| p.iter().all(|&v| v < 60);
        let mut lit = None;
        for i in 0..CRAFT_TABS {
            let (cx, _) = craft_tab_at((w, h), i);
            let xs = (cx.saturating_sub(14)..=cx + 14).filter(|&x| x < w);
            let (n, lit_px, dark_px) = xs.fold((0, 0, 0), |(n, l, d), x| {
                let p = img.get(x, y);
                (n + 1, l + yellow(p) as u32, d + dark(p) as u32)
            });
            if lit_px * 4 >= n * 3 {
                if lit.replace(i).is_some() {
                    return None;
                }
            } else if dark_px * 4 < n * 3 {
                return None;
            }
        }
        lit
    }

    /// The crafting menu's "You have begun crafting …": a line of yellow text across the
    /// menu's title, in the middle of the screen's upper half (lower down with a bigger HUD).
    /// A line is several rows of yellow strokes spread across much of the middle; bubbles
    /// (some yellow) are far narrower.
    fn craft_message(img: &Image) -> bool {
        let (w, h) = (img.w, img.h);
        if w < 300 || h < 200 {
            return false;
        }
        let (x0, x1) = (w * 7 / 20, w * 13 / 20);
        let yellow = |[r, g, b]: [u8; 3]| r > 200 && g > 170 && b < 110 && r - b > 120;
        let line = |y: u32| {
            let xs = (x0..x1).filter(|&x| yellow(img.get(x, y)));
            let (n, lo, hi) = xs.fold((0, u32::MAX, 0), |(n, lo, hi), x| {
                (n + 1, lo.min(x), hi.max(x))
            });
            n >= 8 && hi.saturating_sub(lo) * 5 >= w * 3 / 5
        };
        // (Measured live: about 12 work-space rows tall at the big HUD.)
        (h * 2 / 25..h * 11 / 20).filter(|&y| line(y)).count() >= 4
    }

    /// Is the crafting menu's kind at `at` the selected one? Its box shows above its icon (a
    /// wide icon fills it lower down).
    pub fn kind_boxed(img: &Image, (cx, y): (u32, u32)) -> bool {
        let boxed = |[r, g, b]: [u8; 3]| r < 66 && g < 40 && b < 54;
        let edges = (0..7)
            .flat_map(|j| [(cx + 3 * j, y), (cx + 3 * j, y + 3)])
            .filter_map(|(px, py)| Some((px.checked_sub(9)?, py.checked_sub(19)?)))
            .filter(|&(px, py)| px < img.w && py < img.h && boxed(img.get(px, py)))
            .count();
        edges >= 11
    }

    /// The kinds of the crafting menu's selected category along the bottom left: where each
    /// one's icon is (they sit side by side from the left edge, up to the category tabs), and
    /// which is selected (a darker box around a white icon).
    fn craft_kinds(img: &Image) -> (Vec<(u32, u32)>, Option<usize>) {
        let (w, h) = (img.w, img.h);
        let right = (w as f32 - CRAFT_TAB_X0 - CRAFT_TAB_PITCH / 2.0).max(0.0) as u32;
        let y = h.saturating_sub(CRAFT_KIND_UP);
        // A faded purple icon, or the selected one's white (and its yellow edge).
        let icon = |[r, g, b]: [u8; 3]| {
            let (r, g, b) = (r as i32, g as i32, b as i32);
            (r >= 120 && r >= g + 25 && b >= g + 10) || r.min(g).min(b) >= 180
        };
        let (mut kinds, mut lit) = (Vec::new(), None);
        for i in 0.. {
            let cx = (CRAFT_KIND_X0 + CRAFT_KIND_PITCH * i as f32).round() as u32;
            if cx + 12 > right || y < 20 {
                break;
            }
            let ink = (y - 10..y + 10)
                .flat_map(|py| (cx - 10..cx + 10).map(move |px| (px, py)))
                .filter(|&(px, py)| icon(img.get(px, py)))
                .count();
            // (An amulet is a thin outline.)
            if ink < 5 {
                break;
            }
            if kind_boxed(img, (cx, y)) {
                lit.get_or_insert(i);
            }
            kinds.push((cx, y));
        }
        (kinds, lit)
    }

    /// The item cards showing in the crafting menu, left to right (locked cards are left out).
    /// Empty on any other screen.
    pub fn craft_cards(c: &Canvas, r: &Reading) -> Vec<Card> {
        let (w, h) = c.size();
        // The menu's title is showing (the inventory lays its cards out the same way), the
        // window is about 16:9, and the menu's close button sits in the top-right corner.
        if !r.craft_menu {
            return Vec::new();
        }
        let Some(close) = r.button(Button::Close) else {
            return Vec::new();
        };
        let wide = (w * 9).abs_diff(h * 16) * 10 <= h * 16;
        if !wide || h < 300 || close.0 + 80 < w || close.1 > 100 || r.selling() {
            return Vec::new();
        }
        let up = |d: u32| h - d;
        let img = c.image();
        let mut cards = Vec::new();
        for i in 0..9 {
            let cx = (CARD_X0 + CARD_PITCH * i as f32) as u32;
            let x0 = cx - CARD_HALF_W + 3;
            // A card here at all: its background shows left of the portrait. Or the badge of an
            // item being crafted does, on a card like any other. (Live, runs 21 to 25: the
            // recipe just started went missing, so no second craft of the best one was ever
            // started once its badge showed, 58 taps were held back for it, and a tier 4 gave
            // way to a tier 2.)
            let bg = |u: u32| {
                (0..6)
                    .filter(|d| is_card_bg(img.get(x0 + d, up(u))))
                    .count()
                    >= 4
            };
            let badge = || {
                (0..12)
                    .filter(|d| is_badge_green(img.get(x0 + d, up(CARD_BG_UP))))
                    .count()
                    >= 4
            };
            if !bg(CARD_BG_UP) && !(badge() && bg(CARD_BG_LOW_UP)) {
                continue;
            }
            let red = (up(CARD_NEEDS_UP.0)..up(CARD_NEEDS_UP.1))
                .flat_map(|y| (x0..cx + CARD_HALF_W - 3).map(move |x| (x, y)))
                .filter(|&(x, y)| is_missing_red(img.get(x, y)))
                .count();
            // Locked (a blueprint to research with scrolls, or one a milestone unlocks): its
            // portrait's circle is blue, not the tan of one that can be crafted. Live: no red
            // count on it, so it was tapped, and the game opened its Blueprint Research.
            let locked = card_locked(img, (cx, up(CARD_PORTRAIT_UP)));
            cards.push(Card {
                at: (cx, up(CARD_PORTRAIT_UP)),
                rect: Rect::new(
                    cx - CARD_HALF_W,
                    up(CARD_TOP_UP),
                    2 * CARD_HALF_W,
                    CARD_TOP_UP - CARD_BOTTOM_UP,
                ),
                craftable: red < 4 && !locked,
                tier: None,
            });
        }
        // A row of cards, not a stray patch of purple (a category with only a card or two
        // shows the menu's tab bar).
        if cards.len() < 3 && r.craft_tab.is_none() {
            cards.clear();
        }
        cards
    }

    /// The bubble `b` (on `img`, the work space) shows the King's crown token: a teal coin with
    /// a gold crown, filling the middle of the bubble. Tapping it opens "THE KING'S VAULTS",
    /// whose packs cost real money; there is nothing to sell there.
    pub fn kings_token(img: &Image, b: &Bubble) -> bool {
        let half = ((30.0 * b.scale) as u32).max(4);
        let area = Rect::new(
            b.center.0.saturating_sub(half),
            (b.center.1 + (12.0 * b.scale) as u32).saturating_sub(half),
            2 * half,
            2 * half,
        )
        .clamp(img.w, img.h);
        let cells = (area.w * area.h) as usize;
        if cells == 0 {
            return false;
        }
        let (mut teal, mut gold) = (0, 0);
        for y in area.y..area.y + area.h {
            for x in area.x..area.x + area.w {
                let [r, g, b] = img.get(x, y).map(i32::from);
                // (The coin's teal leans green, the crown's gold yellow: a pair of black boots
                // shaded blue with orange cuffs is no token. Live, v0.4.5 in testing.)
                if r < 95 && g > 60 && g > r + 20 && b > r + 8 && b <= g + 8 && g - b < 50 {
                    teal += 1;
                } else if r > 190 && g > 150 && b < 90 {
                    gold += 1;
                }
            }
        }
        // (A bubble half under the crafting bar, found by its paper, may hide the crown: a clear
        // share of the coin's teal is enough there. A customer left out waits till they move up.)
        let covered = b.score == 0.0;
        teal * 100 >= cells * 9 && (gold * 100 >= cells * 4 || covered && teal * 100 >= cells * 12)
    }

    /// The bubble with its middle at `center` (on `img`, the world) shows the shopkeeper's
    /// medal: a gold disc on two blue ribbons, with nothing beside it. It hangs over the counter
    /// and is no customer: a tap opens Achievements at most (Goals claims those). Measured live,
    /// runs 22 to 26: 96 taps on customers' bubbles did nothing, each some 410 ms to tell, and
    /// all 17 pictures kept of them show the medal. In those and the test screenshots, every
    /// medal has clear paper on both sides of it, and no other gold patch with blue under it
    /// (of some 7,300 gold ones) more than a tenth.
    fn medal(img: &Image, center: (u32, u32), scale: f32) -> bool {
        let (cx, cy) = (center.0 as f32, center.1 as f32);
        let gold = |[r, g, b]: [u8; 3]| r > 170 && g > b.saturating_add(50) && b < 120;
        let blue =
            |[r, g, b]: [u8; 3]| b > 120 && b > r.saturating_add(60) && b > g.saturating_add(30);
        // How much of `w` x `h` pixels from (x, y) on passes `keep`.
        let share = |x: f32, y: f32, w: f32, h: f32, keep: &dyn Fn([u8; 3]) -> bool| {
            let area = Rect::new(x.max(0.0) as u32, y.max(0.0) as u32, w as u32, h as u32)
                .clamp(img.w, img.h);
            let on = (area.y..area.y + area.h)
                .flat_map(|y| (area.x..area.x + area.w).map(move |x| (x, y)))
                .filter(|&(x, y)| keep(img.get(x, y)))
                .count();
            on as f32 / (area.w * area.h).max(1) as f32
        };
        let half = 45.0 * scale;
        let body = Rect::new(
            (cx - half).max(0.0) as u32,
            (cy - half).max(0.0) as u32,
            (2.0 * half) as u32,
            (2.0 * half) as u32,
        );
        blobs(img, body, 25, gold).into_iter().any(|disc| {
            let (x, y) = (disc.x as f32, disc.y as f32);
            let (w, h) = (disc.w as f32, disc.h as f32);
            // A disc of the medal's size, in the medal's place (not another bubble's, near this
            // one)...
            (25.0 * scale..50.0 * scale).contains(&w)
                && (0.75..1.34).contains(&(w / h))
                && (x + w / 2.0 - cx).abs() <= 10.0 * scale
                && (y + h / 2.0 - cy + 10.0 * scale).abs() <= 20.0 * scale
                && share(x, y, w, h, &gold) >= 0.6
                // ...the ribbons under it, nothing blue on it...
                && share(x, y + h, w, h * 0.5, &blue) >= 0.35
                && share(x, y, w, h, &blue) <= 0.03
                // ...and only paper to the left and right of both.
                && [x - 2.0 - w * 0.3, x + w + 2.0]
                    .into_iter()
                    .all(|x| share(x, y, w * 0.3, h * 1.5, &is_paper) >= 0.9)
        })
    }

    /// A green button reads "Continue" from this score of the Continue pictures on it (see
    /// [`Library::story_tap`]).
    pub const CONTINUE_LOOSE: f32 = 0.6;

    /// The cream of a dialog's text box.
    pub(super) fn is_box_cream([r, g, b]: [u8; 3]) -> bool {
        r > 220 && g > 210 && b > 185 && r.saturating_sub(b) >= 15
    }

    /// A story dialog: the game letterboxes the screen (black bars along the top and bottom)
    /// and shows its cream text box along the bottom. Its "more" marker blinks, so the dialog
    /// is recognized by this layout instead. Returns a spot in the box (a tap there shows the
    /// next line). Letterboxed without the box is a scene waiting for a tap on what it shows
    /// ("Click to open the gift!" over a guildmate's gift): its middle; or, with a big green
    /// button low down, that button (a worker's "LEVEL UP!" with its Continue: tapped in the
    /// middle 48 times one morning, until the game was restarted).
    pub fn story_box(img: &Image, says_continue: &dyn Fn(Rect) -> bool) -> Option<(u32, u32)> {
        let (w, h) = (img.w, img.h);
        if w < 64 || h < 64 {
            return None;
        }
        let across = |y: u32, keep: &dyn Fn([u8; 3]) -> bool| {
            (1..16).filter(|&i| keep(img.get(w * i / 16, y))).count()
        };
        let black = |[r, g, b]: [u8; 3]| r.max(g).max(b) < 12;
        // (A screen fading to black is black all over: the scene shows between the bars.)
        let letterboxed = across(1, &black) == 15
            && across(h - 2, &black) == 15
            && across(h / 2, &|p| !black(p)) >= 8;
        if !letterboxed {
            return None;
        }
        // Below the text lines, above the box's bottom edge.
        let y = h * 94 / 100;
        if across(y, &is_box_cream) >= 13 {
            return Some((w / 2, y));
        }
        let green = |[r, g, b]: [u8; 3]| {
            let (r, g, b) = (r as i32, g as i32, b as i32);
            g > 200 && g > r + 80 && g > b + 60
        };
        let buttons: Vec<Rect> = blobs(img, Rect::new(0, h / 2, w, h / 2), 200, green)
            .into_iter()
            .filter(|b| b.w >= w / 8 && b.h >= h / 20 && b.w >= b.h * 2)
            .collect();
        if buttons.is_empty() {
            return Some((w / 2, h / 2));
        }
        // A big green button is tapped only as a "LEVEL UP!" screen's Continue: the only green
        // button there, reading "Continue" (`says_continue`, see [`Library::story_tap`]), under
        // the big white "LEVEL UP!" (a worker's, a hero's, a dungeon's). Any other may carry a
        // price in real money (the store's offers are big green buttons: "Subscribe Now!
        // $9.99/1 month"): nothing on such a screen is tapped, not even its middle.
        match buttons[..] {
            [b] if says_continue(b) && level_up_title(img, b) => Some(b.center()),
            _ => None,
        }
    }

    /// The big white (or gold) "LEVEL UP!" across the top of a level up screen, over its
    /// button `b`.
    fn level_up_title(img: &Image, b: Rect) -> bool {
        let area = Rect::new(
            b.x.saturating_sub(b.w / 4),
            img.h * 10 / 100,
            b.w * 3 / 2,
            img.h * 17 / 100,
        )
        .clamp(img.w, img.h);
        // (The shop's own "LEVEL UP!" is gold, its Continue off to the right: live, v0.4.5 in
        // testing, the bot tapped past it for minutes.)
        let title = |[r, g, b]: [u8; 3]| {
            let white = r > 235 && g > 235 && b > 235;
            let gold = r > 220 && g > 170 && b < 110 && r >= g;
            white || gold
        };
        let lit = (area.y..area.y + area.h)
            .flat_map(|y| (area.x..area.x + area.w).map(move |x| (x, y)))
            .filter(|&(x, y)| title(img.get(x, y)))
            .count();
        lit * 100 >= (area.w * area.h) as usize * 8
    }

    /// The card over the counter in a customer's dialog, as its pixels at the frame's own
    /// resolution (its digits are a few pixels wide in work space).
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct CardCrop {
        pub w: u32,
        pub h: u32,
        pub px: Vec<[u8; 3]>,
        /// How far (pixels, either way) to look for the best overlay of two crops: a few
        /// work-space pixels at the frame's resolution.
        pub shift: i32,
    }

    impl CardCrop {
        fn get(&self, x: i32, y: i32) -> Option<[u8; 3]> {
            (x >= 0 && y >= 0 && (x as u32) < self.w && (y as u32) < self.h)
                .then(|| self.px[(y as u32 * self.w + x as u32) as usize])
        }
    }

    /// The cream face of the card over the counter in a customer's dialog.
    fn card_cream([r, g, b]: [u8; 3]) -> bool {
        r >= 225 && g >= 212 && b >= 175 && r >= g && g >= b && (8..=70).contains(&(r - b))
    }

    /// Where the card over the counter is in a customer's dialog: the tallest band of rows in
    /// the upper middle of the screen that are cream enough, and its columns cream over a
    /// third of that band at least. It sits over the counter, wherever the camera puts it;
    /// none at all (`None`) if nothing card-sized is cream there (a customer's bubble is
    /// smaller; a gift's card is yellow).
    pub fn card_box(c: &Canvas) -> Option<Rect> {
        let (w, h) = c.size();
        let img = c.image();
        let (x0, x1, y1) = (w / 5, 4 * w / 5, h / 2);
        let need = (w / 25).max(1);
        let mut best = (0, 0);
        let (mut start, mut last, mut gap) = (None::<u32>, 0, 0);
        for y in 0..y1 {
            let n = (x0..x1).filter(|&x| card_cream(img.get(x, y))).count() as u32;
            if n >= need {
                start.get_or_insert(y);
                last = y;
                gap = 0;
            } else if let Some(s) = start {
                gap += 1;
                // (A row of text or the icon may leave a line or two short.)
                if gap > 2 {
                    if last + 1 - s > best.1 - best.0 {
                        best = (s, last + 1);
                    }
                    start = None;
                }
            }
        }
        if let Some(s) = start
            && last + 1 - s > best.1 - best.0
        {
            best = (s, last + 1);
        }
        let (top, bottom) = best;
        let tall = bottom - top;
        // (By the width: the card is drawn as big in a 4:3 window as in a 16:9 one.)
        if tall < w / 22 {
            return None;
        }
        let cols: Vec<u32> = (x0..x1)
            .filter(|&x| {
                (top..bottom).filter(|&y| card_cream(img.get(x, y))).count() as u32 * 3 >= tall
            })
            .collect();
        let (&left, &right) = (cols.first()?, cols.last()?);
        let wide = right + 1 - left;
        (wide >= w / 7 && wide <= 3 * w / 5).then(|| Rect::new(left, top, wide, tall))
    }

    /// [`Reading::sale_card`] of the screen: the card over the counter, if one shows, softened
    /// (each pixel the average of the 3x3 round it) so that the same card drawn half a pixel
    /// off reads the same.
    pub fn sale_card(c: &Canvas) -> Option<CardCrop> {
        let r = c.to_orig(card_box(c)?).clamp(c.orig.w, c.orig.h);
        let (w, h) = (r.w as i32, r.h as i32);
        let px = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .map(|(x, y)| {
                let (mut sum, mut n) = ([0u32; 3], 0);
                for ny in (y - 1).max(0)..=(y + 1).min(h - 1) {
                    for nx in (x - 1).max(0)..=(x + 1).min(w - 1) {
                        let p = c.orig.get(r.x + nx as u32, r.y + ny as u32);
                        (0..3).for_each(|k| sum[k] += u32::from(p[k]));
                        n += 1;
                    }
                }
                sum.map(|s| (s / n) as u8)
            })
            .collect();
        let scale = c.orig.w as f32 / c.work.w.max(1) as f32;
        Some(CardCrop {
            w: r.w,
            h: r.h,
            px,
            shift: (CARD_SHIFT as f32 * scale).ceil() as i32,
        })
    }

    /// Pixels of card `a` (inside a margin) that find nothing like them in card `b` overlaid
    /// at (`dx`, `dy`), every `step`th pixel each way: a pixel finds its like within a pixel
    /// of where it lands, close in every channel. Stops counting at `cap`.
    fn card_misses_at(
        a: &CardCrop,
        b: &CardCrop,
        (dx, dy): (i32, i32),
        step: usize,
        cap: u32,
    ) -> u32 {
        let like = |p: [u8; 3], q: [u8; 3]| (0..3).all(|k| p[k].abs_diff(q[k]) <= 40);
        let margin = a.shift.max(b.shift) + 1;
        let mut misses = 0;
        for y in (margin..a.h as i32 - margin).step_by(step) {
            for x in (margin..a.w as i32 - margin).step_by(step) {
                let p = a.px[(y as u32 * a.w + x as u32) as usize];
                let found = (-1..=1).any(|ny| {
                    (-1..=1).any(|nx| b.get(x + dx + nx, y + dy + ny).is_some_and(|q| like(p, q)))
                });
                if !found {
                    misses += 1;
                    if misses >= cap {
                        return misses;
                    }
                }
            }
        }
        misses
    }

    /// How many pixels of card `a` find nothing like them in card `b`, laid over each other
    /// as well as they go (shifted up to a few work-space pixels either way, see
    /// [`CardCrop::shift`]): found on every third pixel first, then counted in full round the
    /// best. So the same card a little off (the dialog read a pixel or two elsewhere) misses
    /// next to nothing, while another item, price or stock count misses where they differ.
    pub fn card_misses(a: &CardCrop, b: &CardCrop) -> u32 {
        let s = a.shift.max(b.shift);
        let mut best = ((0, 0), u32::MAX);
        for dy in -s..=s {
            for dx in -s..=s {
                let m = card_misses_at(a, b, (dx, dy), 3, best.1);
                if m < best.1 {
                    best = ((dx, dy), m);
                }
            }
        }
        let ((bx, by), _) = best;
        let mut least = u32::MAX;
        for dy in by - 1..=by + 1 {
            for dx in bx - 1..=bx + 1 {
                least = least.min(card_misses_at(a, b, (dx, dy), 1, least));
            }
        }
        least
    }

    /// [`card_misses`]'s shift either way, in work-space pixels.
    const CARD_SHIFT: i32 = 4;

    /// Whether two [`Reading::sale_card`]s are different customers' cards: another item, stock
    /// count or price. A card far from the other's size is another (a card is the same size
    /// for as long as the window is).
    pub fn other_card(a: &CardCrop, b: &CardCrop) -> bool {
        let s = 2 * a.shift.max(b.shift) as u32;
        a.w.abs_diff(b.w) > s
            || a.h.abs_diff(b.h) > s
            || card_misses(a, b) >= card_miss_limit(a)
            || card_misses(b, a) >= card_miss_limit(a)
    }

    /// [`other_card`]'s threshold, by the card's size (pixels of one card found nowhere near in
    /// the other). The same card, read again (moved, half a pixel off, in another light),
    /// misses none; one more or fewer in stock, or another digit in the price, a hundred or so
    /// on a card 180x72 (a frame 960 wide), and a few dozen on one 90x36.
    fn card_miss_limit(a: &CardCrop) -> u32 {
        (a.w * a.h / 400).max(6)
    }

    /// A red "!" badge where Craft's count goes (see [`Reading::craft_notice`]): a blob of
    /// badge red, badge-sized, round about (the red of the button's own art is not there).
    fn craft_notice(c: &Canvas, r: &Reading) -> bool {
        let Some((_, craft)) = r.seen.iter().find(|(l, _)| l == "Craft") else {
            return false;
        };
        let area = Rect::new(
            craft.x + craft.w * 3 / 5,
            craft.y.saturating_sub(craft.h / 2),
            craft.w * 3 / 5,
            craft.h * 3 / 4,
        )
        .clamp(c.size().0, c.size().1);
        let red = |[r, g, b]: [u8; 3]| r > 200 && g < 80 && b < 80;
        blobs(c.image(), area, 25, red)
            .into_iter()
            .any(|b| (12..=26).contains(&b.w) && (12..=26).contains(&b.h) && b.w.abs_diff(b.h) <= 4)
    }

    /// The yellow count badge at the top right of the shop's Craft button (a crafting slot is
    /// free), where it is.
    fn craft_badge(c: &Canvas, r: &Reading) -> Option<Rect> {
        let (_, craft) = r.seen.iter().find(|(l, _)| l == "Craft")?;
        count_badge(c, *craft)
    }

    /// The shop's crafting slots, one per craft under way or done, side by side leftwards from
    /// Craft: the distance from Craft's middle to the first one's, between them, and how far
    /// their "Ready" labels sit below Craft's middle (work-space pixels).
    const SLOT_FIRST_DX: u32 = 62;
    const SLOT_PITCH: u32 = 55;
    const SLOT_LABEL_DY: u32 = 18;
    /// The city's parties back from quests: their "Ready" labels end this far left of Quest's
    /// middle, and the round icon to tap is this far above a label's middle (as the
    /// [`Button::CollectCraft`] template aims).
    const QUEST_READY_GAP: u32 = 25;
    const READY_ABOVE: u32 = 16;
    const SLOTS_MAX: u32 = 14;
    /// A slot's label counts as "Ready" from this score (looser than finding one to tap: the
    /// labels pulse, and the place is known).
    const READY_COUNT_THRESHOLD: f32 = 0.72;

    /// Where each crafting slot's "Ready" label would be, from Craft (at `craft`) leftwards.
    fn ready_slots(c: &Canvas, craft: (u32, u32)) -> impl Iterator<Item = Rect> {
        let (w, h) = c.size();
        (0..SLOTS_MAX)
            .map_while(move |i| craft.0.checked_sub(SLOT_FIRST_DX + SLOT_PITCH * i))
            .take_while(move |&x| x >= w / 4)
            .map(move |x| {
                let y = craft.1 + SLOT_LABEL_DY;
                Rect::new(x.saturating_sub(28), y.saturating_sub(15), 56, 30).clamp(w, h)
            })
    }

    /// Whether the first crafting slot left of Craft (at `craft`) shows: a craft under way or
    /// done. Every slot's round face is green (its ring, its background), whatever the item;
    /// the shop floor where an empty bar leaves it is not (on the captures: 32% green and more
    /// on a slot, 15% at most without, a lawn behind the bar with the camera off the counter).
    fn slot_shows(c: &Canvas, craft: (u32, u32)) -> bool {
        let Some(x) = craft.0.checked_sub(SLOT_FIRST_DX) else {
            return true;
        };
        let (w, h) = c.size();
        let area = Rect::new(x.saturating_sub(22), craft.1.saturating_sub(26), 44, 44).clamp(w, h);
        let cells = (area.w * area.h) as usize;
        let img = c.image();
        let green = (area.y..area.y + area.h)
            .flat_map(|y| (area.x..area.x + area.w).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let [r, g, b] = img.get(x, y).map(i32::from);
                g > r + 30 && g > b + 15
            })
            .count();
        cells == 0 || green * 100 >= cells * 25
    }

    /// The red-orange of a dialog's "No" (and Cancel) button.
    fn is_no_red([r, g, b]: [u8; 3]) -> bool {
        r >= 220 && (40..=110).contains(&g) && b <= 70
    }

    /// A dialog's No: the red-orange button's face shows around `at`, left and right of its
    /// white label (work-space pixels).
    fn no_button_at(img: &Image, at: (u32, u32)) -> bool {
        let spots = [-40i32, -30, -20, 20, 30, 40]
            .into_iter()
            .flat_map(|dx| [-8i32, 0, 8].map(|dy| (dx, dy)))
            .filter_map(|(dx, dy)| {
                let (x, y) = (at.0.checked_add_signed(dx)?, at.1.checked_add_signed(dy)?);
                (x < img.w && y < img.h).then(|| img.get(x, y))
            });
        spots.filter(|&p| is_no_red(p)).count() >= 15
    }

    /// How far a dialog's No sits left of its green Yes (the refusal's warning, "Finish it
    /// before starting a new one."), in work-space pixels.
    pub const NO_LEFT_OF_YES: u32 = 128;

    /// Bright green: the "COMPLETE" bar and its arrow over a finished building.
    fn is_bar_green([r, g, b]: [u8; 3]) -> bool {
        let (r, g, b) = (r as i32, g as i32, b as i32);
        g > 170 && g > r + 80 && g > b + 80
    }

    /// The green "COMPLETE" bars over city buildings whose upgrade is done, top to bottom. Each
    /// is a long bright-green bar with the up arrow just left of it, sticking out above (the
    /// white "COMPLETE" over it lets different scenery show through, so a template matches
    /// some bars badly; this shape doesn't vary). Only meaningful on the city view, and in the
    /// shop, where a finished expansion's tag is the same shape drawn at the camera's zoom (its
    /// arrow up to about twice the bar's height: 24x25 over a 71x14 bar at 960x540). Only a
    /// bar that is a finished one's tag ([`complete_tag`]): an upgrade or expansion still
    /// going may show a green bar and arrow too.
    pub fn complete_bars(img: &Image) -> Vec<Rect> {
        let area = Rect::new(0, 0, img.w, img.h.saturating_sub(70));
        let found = blobs(img, area, 30, is_bar_green);
        let mut bars: Vec<Rect> = found
            .iter()
            .filter(|b| {
                // (Bigger than the city's own, only as long as a bar.)
                (45..=140).contains(&b.w)
                    && (9..=28).contains(&b.h)
                    && (b.h <= 19 || b.w >= b.h * 3)
            })
            .filter(|bar| {
                let side = 11..=bar.h * 2 + 6;
                found.iter().any(|a| {
                    side.contains(&a.w)
                        && side.contains(&a.h)
                        && (a.x + a.w).abs_diff(bar.x) <= 6
                        && a.y < bar.y
                        && bar.y - a.y <= bar.h.max(12)
                })
            })
            .filter(|bar| complete_tag(img, **bar))
            .copied()
            .collect();
        bars.sort_by_key(|b| (b.y, b.x));
        bars
    }

    /// Whether the green bar `bar` (as [`complete_bars`] found it) is a "COMPLETE" tag, by
    /// what only that tag has. No picture of an upgrade or expansion still going was to hand,
    /// so this asks for every trait of the finished tag rather than ruling out a known other:
    /// - "COMPLETE" itself: white letters straddling the bar's top edge, along much of it
    ///   (over 3/10 of its width just above the bar and over 1/3 in its top half; 37% and
    ///   41% at the least on the 10 real tags, at full size and as the bot reads them
    ///   scaled), and none in its bottom third (where a timer or count centred on a bar would
    ///   reach).
    /// - A full bar: the green runs right up to the tag's cream frame (within 3 px of it on
    ///   every real one; the cream blends to about (190, 170, 120) when scaled down). A bar
    ///   still filling ends in its empty track instead.
    pub fn complete_tag(img: &Image, bar: Rect) -> bool {
        let letters = |y0: u32, y1: u32| {
            (bar.x..(bar.x + bar.w).min(img.w))
                .filter(|&x| (y0..y1.min(img.h)).any(|y| is_text(img.get(x, y))))
                .count() as u32
        };
        let above = letters(bar.y.saturating_sub(bar.h / 3), bar.y);
        let top = letters(bar.y, bar.y + bar.h / 2);
        let bottom = letters(bar.y + bar.h * 2 / 3, bar.y + bar.h);
        let cream = |[r, g, b]: [u8; 3]| {
            let (r, g, b) = (r as i32, g as i32, b as i32);
            r >= 185 && g >= 160 && (100..=210).contains(&b) && r >= g && r - b >= 40
        };
        let mid = bar.y + bar.h / 2;
        let end = bar.x + bar.w;
        let full = (mid.saturating_sub(1)..=mid + 1).any(|y| {
            (end..end + 4.max(bar.h / 3)).any(|x| x < img.w && y < img.h && cream(img.get(x, y)))
        });
        above * 10 > bar.w * 3 && top * 3 > bar.w && bottom * 10 <= bar.w && full
    }

    /// A yellow count badge at the top right of a bottom-bar button matched at `button` (a
    /// green "+" there instead offers to buy more with gems).
    fn count_badge(c: &Canvas, button: Rect) -> Option<Rect> {
        let area = Rect::new(
            button.x + button.w * 3 / 5,
            button.y.saturating_sub(button.h / 2),
            button.w * 3 / 5,
            button.h * 3 / 4,
        );
        badge_at(c, area, 6)
    }

    /// A yellow count badge (a blob of badge yellow, badge-sized: thin yellow edges of the
    /// button's own art, like the quest scroll's, are not) inside `area`.
    fn badge_in(c: &Canvas, area: Rect, min_side: u32) -> bool {
        badge_at(c, area, min_side).is_some()
    }

    /// [`badge_in`], where the badge is.
    fn badge_at(c: &Canvas, area: Rect, min_side: u32) -> Option<Rect> {
        let area = area.clamp(c.size().0, c.size().1);
        let yellow = |[r, g, b]: [u8; 3]| r > 220 && (150..215).contains(&g) && b < 90;
        blobs(c.image(), area, 25, yellow)
            .into_iter()
            .find(|b| (min_side..=26).contains(&b.w) && (min_side..=26).contains(&b.h))
    }

    /// Bounding boxes of 4-connected regions of pixels passing `keep` inside `area`, at least
    /// `min` pixels big.
    pub fn blobs(img: &Image, area: Rect, min: u32, keep: impl Fn([u8; 3]) -> bool) -> Vec<Rect> {
        let a = area.clamp(img.w, img.h);
        let (w, h) = (a.w as usize, a.h as usize);
        let mut on: Vec<bool> = (0..w * h)
            .map(|i| keep(img.get(a.x + (i % w) as u32, a.y + (i / w) as u32)))
            .collect();
        let mut out = Vec::new();
        let mut stack = Vec::new();
        for start in 0..on.len() {
            if !on[start] {
                continue;
            }
            on[start] = false;
            stack.push(start);
            let (mut x0, mut y0, mut x1, mut y1, mut n) = (w, h, 0, 0, 0u32);
            while let Some(i) = stack.pop() {
                let (x, y) = (i % w, i / w);
                (x0, y0, x1, y1, n) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y), n + 1);
                let mut visit = |j: usize| {
                    if on[j] {
                        on[j] = false;
                        stack.push(j);
                    }
                };
                if x > 0 {
                    visit(i - 1);
                }
                if x + 1 < w {
                    visit(i + 1);
                }
                if y > 0 {
                    visit(i - w);
                }
                if y + 1 < h {
                    visit(i + w);
                }
            }
            if n >= min {
                out.push(Rect::new(
                    a.x + x0 as u32,
                    a.y + y0 as u32,
                    (x1 - x0 + 1) as u32,
                    (y1 - y0 + 1) as u32,
                ));
            }
        }
        out
    }

    // ---------------------------------------------------------------------------------------
    // Reading numbers: a tiny OCR for the game's light-on-dark counters.

    /// Glyph size every character is normalized to before comparing.
    const GLYPH_W: u32 = 8;
    const GLYPH_H: u32 = 12;

    /// Light text pixels: bright and grey-ish (the counters are white/grey on colour).
    fn is_text(p: [u8; 3]) -> bool {
        let (lo, hi) = (p.iter().min().copied(), p.iter().max().copied());
        let (lo, hi) = (lo.unwrap_or(0), hi.unwrap_or(0));
        lo >= 165 && hi - lo <= 90
    }

    /// Split a run of touching characters at its faintest columns until each piece is at most
    /// about one digit wide.
    fn split_wide(img: &Image, r: Rect, out: &mut Vec<Rect>) {
        let ink = |x: u32| (r.y..r.y + r.h).filter(|&y| is_text(img.get(x, y))).count();
        if r.w * 4 <= r.h * 3 || r.w < 7 {
            out.push(r);
            return;
        }
        // Cut at the faintest column, away from the edges.
        let cut = (r.x + 3..r.x + r.w - 3)
            .min_by_key(|&x| (ink(x), (x as i64 - (r.x + r.w / 2) as i64).unsigned_abs()))
            .unwrap_or(r.x + r.w / 2);
        split_wide(img, Rect::new(r.x, r.y, cut - r.x, r.h), out);
        let right = Rect::new(cut + 1, r.y, r.x + r.w - cut - 1, r.h);
        if (right.x..right.x + right.w).any(|x| ink(x) > 0) {
            split_wide(img, right, out);
        }
    }

    /// Runs of touching characters in `area` of `img`, left to right (not split up).
    fn runs(img: &Image, area: Rect) -> Vec<Rect> {
        let a = area.clamp(img.w, img.h);
        let col_has = |x: u32| (a.y..a.y + a.h).any(|y| is_text(img.get(x, y)));
        let mut out = Vec::new();
        let mut x = a.x;
        while x < a.x + a.w {
            if !col_has(x) {
                x += 1;
                continue;
            }
            let x0 = x;
            while x < a.x + a.w && col_has(x) {
                x += 1;
            }
            let rows: Vec<u32> = (a.y..a.y + a.h)
                .filter(|&y| (x0..x).any(|cx| is_text(img.get(cx, y))))
                .collect();
            let (y0, y1) = (rows[0], rows[rows.len() - 1]);
            let n = (x0..x)
                .flat_map(|cx| (y0..=y1).map(move |cy| (cx, cy)))
                .filter(|&(cx, cy)| is_text(img.get(cx, cy)))
                .count();
            if n >= 2 {
                out.push(Rect::new(x0, y0, x - x0, y1 - y0 + 1));
            }
        }
        out
    }

    /// How many of `parts` (a price's [`runs`], left to right) are the shine on the gold coin
    /// before it, not characters of the price. The shine is a small mark (under half the
    /// digits' height) left of the first digit that sits up high (its bottom above the
    /// digits' middle) or well clear of it (over a word's gap: 19 px before "12,500" at
    /// 960x540, where a digit's neighbours are 3 px away). A "," or "." of the price sits on
    /// its baseline right by its digits, so it is never taken for shine: read, it makes a
    /// price that lost its first digits (",250,000") nothing rather than 250,000.
    pub fn coin_shine(parts: &[Rect]) -> usize {
        let tallest = parts.iter().map(|p| p.h).max().unwrap_or(0);
        let Some(digit) = parts.iter().find(|p| p.h * 2 >= tallest) else {
            return 0;
        };
        parts
            .iter()
            .take_while(|m| {
                let high = m.y + m.h <= digit.y + tallest / 2;
                let clear = digit.x.saturating_sub(m.x + m.w) as f32 > tallest as f32 * WORD_GAP;
                m.h * 2 < tallest && m.x < digit.x && (high || clear)
            })
            .count()
    }

    /// Split the text in `area` of `img` into one rect per character (left to right).
    pub fn segment(img: &Image, area: Rect) -> Vec<Rect> {
        let mut out = Vec::new();
        for r in runs(img, area) {
            split_wide(img, r, &mut out);
        }
        out
    }

    /// A character's shape: its pixels' text-ness, size-normalized and zero-mean.
    fn shape(img: &Image, r: Rect) -> Vec<f32> {
        let g = img.crop(r).resize(GLYPH_W, GLYPH_H);
        let v: Vec<f32> =
            g.px.iter()
                .map(|p| p.iter().map(|&c| c as f32).fold(f32::MAX, f32::min))
                .collect();
        let mean = v.iter().sum::<f32>() / v.len() as f32;
        let v: Vec<f32> = v.iter().map(|x| x - mean).collect();
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1.0);
        v.iter().map(|x| x / norm).collect()
    }

    /// A known character: its shape and width / height.
    type Glyph = (char, Vec<f32>, f32);

    /// Known characters, learned from labelled crops of real counters.
    struct Glyphs {
        refs: Vec<Glyph>,
        /// Characters wide enough to be taken for two touching digits ("M"): tried on a whole
        /// run before it is split.
        wide: Vec<Glyph>,
    }

    impl Glyphs {
        /// `strips`: template name and the text it shows. A one-letter strip is a wide letter,
        /// learned whole.
        fn build(strips: &[(&'static str, &str)]) -> Self {
            let (mut refs, mut wide) = (Vec::new(), Vec::new());
            for &(name, label) in strips {
                let (img, _) = decode(name);
                let all = Rect::new(0, 0, img.w, img.h);
                let mut chars = label.chars();
                if let (Some(ch), None) = (chars.next(), chars.next()) {
                    let r = runs(&img, all);
                    assert_eq!(r.len(), 1, "text template {name} should hold one letter");
                    wide.push((ch, shape(&img, r[0]), r[0].w as f32 / r[0].h as f32));
                    continue;
                }
                let parts = segment(&img, all);
                assert_eq!(
                    parts.len(),
                    label.chars().count(),
                    "text template {name} should split into {label:?}"
                );
                for (r, ch) in parts.into_iter().zip(label.chars()) {
                    refs.push((ch, shape(&img, r), r.w as f32 / r.h as f32));
                }
            }
            Self { refs, wide }
        }

        /// The best of `refs` for the character in `r`, if it is a good enough match.
        fn classify(refs: &[Glyph], img: &Image, r: Rect, min: f32) -> Option<char> {
            let s = shape(img, r);
            let aspect = r.w as f32 / r.h as f32;
            refs.iter()
                .filter(|(_, _, a)| (a - aspect).abs() < 0.35)
                .map(|(ch, v, _)| (ch, v.iter().zip(&s).map(|(a, b)| a * b).sum::<f32>()))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .filter(|&(_, score)| score >= min)
                .map(|(ch, _)| *ch)
        }

        /// Read the characters in `area` of `img`; unknown ones become '?'.
        fn read(&self, img: &Image, area: Rect) -> String {
            self.read_spaced(img, area, false)
        }

        /// [`Glyphs::read`], with a ' ' between words: where the gap before a character is
        /// over [`WORD_GAP`] of the text's height (digits sit closer, "12 Hours" farther).
        fn read_words(&self, img: &Image, area: Rect) -> String {
            self.read_spaced(img, area, true)
        }

        fn read_spaced(&self, img: &Image, area: Rect, spaced: bool) -> String {
            let runs = runs(img, area);
            let tallest = runs.iter().map(|r| r.h).max().unwrap_or(0);
            let mut out = String::new();
            let mut end: Option<u32> = None;
            let mut gap = |out: &mut String, r: Rect| {
                if spaced
                    && end.is_some_and(|e| r.x.saturating_sub(e) as f32 > tallest as f32 * WORD_GAP)
                {
                    out.push(' ');
                }
                end = Some(r.x + r.w);
            };
            for run in runs {
                if let Some(ch) = Self::classify(&self.wide, img, run, 0.8) {
                    gap(&mut out, run);
                    out.push(ch);
                    continue;
                }
                let mut parts = Vec::new();
                split_wide(img, run, &mut parts);
                for r in parts {
                    gap(&mut out, r);
                    // Small marks ("." and ",") sit low and are much shorter than digits.
                    out.push(if r.h * 2 < tallest {
                        if r.h > r.w { ',' } else { '.' }
                    } else {
                        Self::classify(&self.refs, img, r, 0.6).unwrap_or('?')
                    });
                }
            }
            out
        }
    }

    /// Energy as a % of max from the counter's text ("118/290"). Anything else in it, like a
    /// character that didn't read ('?') or a stray mark, may be a digit of the number: then it
    /// is no reading, as a wrong one costs gold ("?93/293", taken for 93, gave discounts at
    /// full energy).
    pub fn parse_energy(s: &str) -> Option<u8> {
        let (cur, max) = s.split_once('/')?;
        let number = |n: &str| -> Option<u32> {
            n.chars()
                .all(|ch| ch.is_ascii_digit())
                .then(|| n.parse().ok())?
        };
        let (cur, max) = (number(cur)?, number(max)?);
        // More than the max is a misread (a stray digit, "1422/290"), not full energy: taking
        // it for 100% would surcharge on a guess.
        (max > 0 && cur <= max).then(|| (cur * 100 / max) as u8)
    }

    /// A HUD amount as the game prints it: "347", "5,697", "29.86M" (also K and B).
    pub fn parse_amount(s: &str) -> Option<u64> {
        let s = s.trim_end_matches(['.', ',']);
        // Small marks are hard to tell apart: in "29.86M" it is the decimal point, in "5,697"
        // a thousands separator.
        let abbreviated = s.ends_with(['K', 'M', 'B']);
        let s = s.replace(',', if abbreviated { "." } else { "" });
        let (num, mult) = match s.chars().last()? {
            'K' => (&s[..s.len() - 1], 1e3),
            'M' => (&s[..s.len() - 1], 1e6),
            'B' => (&s[..s.len() - 1], 1e9),
            _ => return s.parse().ok(),
        };
        let v: f64 = num.parse().ok()?;
        (v >= 0.0).then(|| (v * mult).round() as u64)
    }

    /// A gold price as the game writes it under a buy button: "500", "2,500", "1,250,000". Only
    /// well-formed and plausible ones: a price cut short or with a digit lost ("1,250,0",
    /// "1,25,000") reads as nothing rather than as a smaller price.
    pub fn parse_price(s: &str) -> Option<u64> {
        parse_grouped(s).filter(|v| (PRICE_MIN..=PRICE_MAX).contains(v))
    }

    /// A number in a dialog ("0", "23", "5,000"), after any small marks before it (a coin
    /// icon's glint reads as "."). Only well-formed ones, as [`parse_price`]: a character that
    /// didn't read ("?") anywhere makes it nothing, since it may be a digit ("?70" is no 70).
    pub fn parse_count(s: &str) -> Option<u64> {
        parse_grouped(s.trim_start_matches(['.', ',']))
    }

    /// The amount on a finished trade's card: "x378", "x18k" (also "x1.5M"). Its "x" must be
    /// there, read as "x" or (drawn small, in two pieces) as unknown marks.
    pub fn parse_trade(s: &str) -> Option<u64> {
        let n = s.trim_start_matches(|ch: char| !ch.is_ascii_digit());
        let x = &s[..s.len() - n.len()];
        if x.is_empty() || !x.chars().all(|ch| matches!(ch, 'x' | '?' | '.' | ',')) {
            return None;
        }
        parse_amount(&n.replace('k', "K")).filter(|&v| v > 0)
    }

    /// A whole number with its thousands grouped by commas (or up to 4 digits without).
    fn parse_grouped(s: &str) -> Option<u64> {
        let mut groups = s.split(',');
        let first = groups.next()?;
        let ok = |g: &str, len: std::ops::RangeInclusive<usize>| {
            len.contains(&g.len()) && g.bytes().all(|b| b.is_ascii_digit())
        };
        // Up to 4 digits ungrouped ("2500" with its comma missed); else groups of 3.
        let rest: Vec<&str> = groups.collect();
        let well_formed = if rest.is_empty() {
            ok(first, 1..=4)
        } else {
            ok(first, 1..=3) && !first.starts_with('0') && rest.iter().all(|g| ok(g, 3..=3))
        };
        s.replace(',', "").parse().ok().filter(|_| well_formed)
    }

    /// The number in a read of the market's words ([`Glyphs::read_words`]): the first word
    /// with a digit in it, "3,150", or "12" in "12 Hours" (an icon before it and the word
    /// after it are words of their own). Only a well-formed one (as [`parse_price`]: groups of
    /// three after a comma, at most 4 digits without one), from 1 up. Every character of that
    /// word must have read: one that didn't ("?") may be a digit, so the number is then
    /// nothing ("?70" is no 70, "2?5" no 2), as is one with a sign stuck to it ("10%").
    pub fn parse_number(s: &str) -> Option<u64> {
        let word = s
            .split(' ')
            .find(|w| w.contains(|c: char| c.is_ascii_digit()))?;
        let run = word.trim_matches(['.', ',']).replace('.', ",");
        if !run.bytes().all(|b| b.is_ascii_digit() || b == b',') {
            return None;
        }
        let mut groups = run.split(',');
        let first = groups.next()?;
        let rest: Vec<&str> = groups.collect();
        let well_formed = if rest.is_empty() {
            (1..=4).contains(&first.len())
        } else {
            (1..=3).contains(&first.len())
                && !first.starts_with('0')
                && rest.iter().all(|g| g.len() == 3)
        };
        let v: u64 = run.replace(',', "").parse().ok().filter(|_| well_formed)?;
        (1..=PRICE_MAX).contains(&v).then_some(v)
    }

    /// A gap between two characters over this much of the text's height is one between words
    /// (digits in a number sit up to about a quarter of it apart; "12 Hours" over 0.4).
    const WORD_GAP: f32 = 0.35;

    /// No furniture upgrade or expansion costs less, or more, than this much gold.
    const PRICE_MIN: u64 = 100;
    const PRICE_MAX: u64 = 1_000_000_000;

    /// Threads used to read one frame (the game itself needs CPU too).
    const WORKERS: usize = 8;

    /// The threads that read frames (up to [`WORKERS`]), started once and kept. Not a thread
    /// per read: some graphics drivers (NVIDIA's OpenGL, which the app window uses) keep
    /// memory for every thread the app ever starts, and reading unknown screens for a night
    /// that way used up all the memory there was.
    pub fn pool() -> &'static rayon::ThreadPool {
        static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
        POOL.get_or_init(|| {
            let n = std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(WORKERS);
            rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .thread_name(|i| format!("coinkeeper-read-{i}"))
                .build()
                .expect("starting the reading threads")
        })
    }

    /// Run every job, on the [`pool`] (this thread helping).
    fn run_parallel(jobs: &[Box<dyn Fn() + Sync + '_>]) {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let work = || {
            while let Some(job) = jobs.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
            {
                job();
            }
        };
        let pool = pool();
        pool.in_place_scope(|s| {
            for _ in 1..pool.current_num_threads() {
                s.spawn(|_| work());
            }
            work();
        });
    }

    /// Read a captured frame.
    pub fn read(frame: &Frame) -> Reading {
        Library::get().read(&Canvas::from_frame(frame))
    }

    /// Is the coin icon at the left end of button match `r` in colour (gold-orange), rather
    /// than the beige the game uses for a greyed-out button?
    fn coin_in_colour(img: &Image, r: Rect) -> bool {
        let icon = Rect::new(r.x, r.y, r.h.min(r.w), r.h).clamp(img.w, img.h);
        let gold = (icon.y..icon.y + icon.h)
            .flat_map(|y| (icon.x..icon.x + icon.w).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let [r, g, b] = img.get(x, y).map(|v| v as i32);
                r > 190 && g > 80 && r - b > 120
            })
            .count();
        gold * 8 >= (icon.w * icon.h) as usize
    }

    /// Area around a click that [`costly_at`] needs: this far each side of it (work-space
    /// pixels).
    pub const COSTLY_REACH: (u32, u32) = (90, 40);
    /// Gem icons are drawn at about these sizes of the HUD's (on buttons and prices).
    const GEM_ICON_SCALES: [f32; 4] = [1.0, 0.75, 0.55, 0.45];
    /// A gem icon close to a click: this far each side (work-space pixels).
    const GEM_ICON_NEAR: (u32, u32) = (60, 24);

    /// Does tapping `at` (a point of `img`, a work-space picture) look like spending gems? A
    /// gem-blue button under it ("Buy With Gems", "Invest 40", "Unlock 1,500": every button
    /// that spends gems seen so far), or a gem icon right by it (a gem price on any other
    /// button). Thin gem-blue trim (the quest button's ring, progress fills) doesn't count.
    pub fn costly_at(img: &Image, at: (u32, u32)) -> bool {
        if gem_button_at(img, at) {
            return true;
        }
        let (nx, ny) = GEM_ICON_NEAR;
        let area = Rect::new(
            at.0.saturating_sub(nx),
            at.1.saturating_sub(ny),
            2 * nx,
            2 * ny,
        )
        .clamp(img.w, img.h);
        let piece = Canvas::work_piece(img.crop(area));
        Library::get()
            .gem_icons
            .iter()
            .any(|t| piece.best_in(t, Rect::ALL).is_some_and(|m| m.score >= 0.8))
    }

    /// The first half of [`costly_at`]: a gem-blue button under `at`.
    pub fn gem_button_at(img: &Image, at: (u32, u32)) -> bool {
        let (rx, ry) = COSTLY_REACH;
        let near = Rect::new(
            at.0.saturating_sub(rx),
            at.1.saturating_sub(ry),
            2 * rx,
            2 * ry,
        );
        blobs(img, near, 200, is_gem_blue)
            .iter()
            .any(|b| b.w >= 50 && b.h >= 18 && b.pad(8).contains(at.0, at.1))
    }

    /// The light blue of gems: the gem icon, and buttons that spend gems ("Buy With Gems",
    /// "Invest 40").
    pub fn is_gem_blue([r, g, b]: [u8; 3]) -> bool {
        let (r, g, b) = (r as i32, g as i32, b as i32);
        b > 190 && g > 150 && b > r + 70 && r < 150
    }

    /// The red disc of a close button.
    fn is_close_red([r, g, b]: [u8; 3]) -> bool {
        let (r, g, b) = (r as i32, g as i32, b as i32);
        r > 170 && r > g + 90 && r > b + 90
    }

    /// Speech-bubble / dialog "paper": warm cream or bubble yellow.
    fn is_paper([r, g, b]: [u8; 3]) -> bool {
        let (r, g, b) = (r as i32, g as i32, b as i32);
        let cream = r > 200 && g > 190 && b > 150 && r - b >= 12 && r - b < 70;
        let yellow = r > 200 && g > 180 && b < 170 && r - b >= 70;
        cream || yellow
    }
}

pub mod trade {
    //! Trading on the market for profit: buying what the market offers for well under what the
    //! shop sells it for, by the user's rules ([`TradeMode::Manual`]) or a risk level
    //! ([`TradeMode::Auto`]). Pure bookkeeping and judgement: what "Buy From Market" shows
    //! comes in as numbers, and what the bot bought goes in the [`Ledger`].
    //!
    //! How it makes gold (from how players do it, and what the screens show):
    //! - "Buy From Market" shows an item's base value: what a customer pays for it in the shop,
    //!   with no tax (more with a surcharge). Players sell for less than that on the market all
    //!   the time (live, 2026-12-19: a Squire Sword worth 90 offered for 25). An item bought
    //!   well under its base value sells to the next customer who wants it, or through the
    //!   bot's own offers (priced over the base value), at a profit.
    //! - Each buy must pay enough to be worth a place in the inventory (a least profit in %
    //!   and in gold), the shop mustn't hold many already (they sell one at a time), and the
    //!   gold spent is capped per item and per day. Higher risk: thinner margins, more of the
    //!   gold, more stock that may sit unsold.
    //! - Every price seen is kept ([`PriceBook`]): the market's history, per item.
    //!
    //! Gems are spent only with [`Settings::trade_gems`] on, from gems already owned, within
    //! [`Settings::trade_gem_cap`] a day, and only on an item whose base value brings at least
    //! [`Limits::gold_per_gem`] for each gem. Nothing here ever buys anything with real money.

    use crate::types::{Risk, Settings, TradeMode};
    use serde::{Deserialize, Serialize};
    use std::collections::BTreeMap;

    /// The market's tax on a 12-hour offer, in % of the price (what the game's offer summary
    /// shows coming in).
    pub const TAX_PCT: u64 = 10;
    /// Prices older than this are forgotten.
    pub const HISTORY_SECS: u64 = 7 * 24 * 60 * 60;
    /// At most this many prices kept per item.
    pub const QUOTES_KEPT: usize = 200;
    /// A price seen again this soon after the last one, unchanged, isn't stored again.
    pub const SAME_QUOTE_SECS: u64 = 10 * 60;
    /// At most this many items' prices kept (the ones seen longest ago go first).
    pub const ITEMS_KEPT: usize = 2_000;

    /// An item as the bot tells items apart on the market: by its base value (an item's
    /// quality changes it too). The market's names aren't read.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
    pub struct ItemKey {
        pub value: u64,
    }

    impl std::fmt::Display for ItemKey {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "an item worth {}", self.value)
        }
    }

    /// What the market showed for an item at one look (Unix seconds `at`): the lowest offer
    /// for it in gold and in gems (`None`: no offer).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Quote {
        pub at: u64,
        pub gold: Option<u64>,
        pub gems: Option<u64>,
    }

    /// The prices the bot has seen on the market, per item. Kept between sessions (see
    /// [`Trader::save`]).
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    pub struct PriceBook {
        quotes: BTreeMap<u64, Vec<Quote>>,
    }

    impl PriceBook {
        /// Remember `q` for `key`. Prices older than [`HISTORY_SECS`] are dropped, and one
        /// seen again unchanged within [`SAME_QUOTE_SECS`] isn't stored twice.
        pub fn see(&mut self, key: ItemKey, q: Quote) {
            let list = self.quotes.entry(key.value).or_default();
            if let Some(last) = list.last()
                && last.gold == q.gold
                && last.gems == q.gems
                && q.at.saturating_sub(last.at) < SAME_QUOTE_SECS
            {
                return;
            }
            list.push(q);
            list.retain(|x| q.at.saturating_sub(x.at) < HISTORY_SECS);
            if list.len() > QUOTES_KEPT {
                list.drain(..list.len() - QUOTES_KEPT);
            }
            if self.quotes.len() > ITEMS_KEPT {
                let oldest = self
                    .quotes
                    .iter()
                    .min_by_key(|(_, l)| l.last().map_or(0, |q| q.at))
                    .map(|(&k, _)| k);
                if let Some(k) = oldest {
                    self.quotes.remove(&k);
                }
            }
        }

        pub fn quotes(&self, key: ItemKey) -> &[Quote] {
            self.quotes.get(&key.value).map_or(&[], Vec::as_slice)
        }

        /// The item's usual lowest gold price over the last two days before `now` (the
        /// median), and how many prices it was taken from.
        pub fn usual_gold(&self, key: ItemKey, now: u64) -> Option<(u64, usize)> {
            let mut asks: Vec<u64> = self
                .quotes(key)
                .iter()
                .filter(|q| q.at <= now && now - q.at < 2 * 24 * 60 * 60)
                .filter_map(|q| q.gold)
                .collect();
            if asks.is_empty() {
                return None;
            }
            asks.sort_unstable();
            Some((asks[asks.len() / 2], asks.len()))
        }

        /// How many items have prices kept.
        pub fn len(&self) -> usize {
            self.quotes.len()
        }

        pub fn is_empty(&self) -> bool {
            self.quotes.is_empty()
        }
    }

    /// The limits a buy is judged by: the user's rules, or those of a risk level.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Limits {
        /// Least profit, in % of the price, selling at the base value.
        pub min_profit_pct: u64,
        /// Least profit on each item, in gold (a place in the inventory is worth something).
        pub min_gain: u64,
        /// Most of the gold on hand spent on one item (each look at it), and spent on trades
        /// in a day (of the day's first gold), in %.
        pub per_item_pct: u64,
        pub daily_pct: u64,
        /// Buy none of an item the shop already has this many of.
        pub max_stock: u64,
        /// Least base value per gem spent, in gold (gem buys).
        pub gold_per_gem: u64,
        /// Most to pay for one, in gold (0 = no limit).
        pub max_price: u64,
    }

    impl Limits {
        /// The limits `settings` trade by, or `None` with trading off.
        pub fn of(settings: &Settings) -> Option<Self> {
            match settings.trade_mode {
                TradeMode::Off => None,
                TradeMode::Manual => {
                    let r = &settings.trade_rules;
                    Some(Self {
                        min_profit_pct: r.min_profit_pct.into(),
                        min_gain: r.min_gain,
                        per_item_pct: r.per_item_pct.min(100).into(),
                        daily_pct: r.daily_pct.min(100).into(),
                        max_stock: r.max_stock.into(),
                        gold_per_gem: r.gold_per_gem,
                        max_price: r.max_price,
                    })
                }
                TradeMode::Auto => Some(Self::risk(settings.trade_risk)),
            }
        }

        /// The limits of a risk level. Higher risk: thinner margins, more of the gold spent,
        /// more stock held (which may sit unsold), gems spent for less.
        pub fn risk(risk: Risk) -> Self {
            let (profit, gain, per, daily, stock, gem) = match risk {
                Risk::Low => (60, 2_000, 1, 3, 2, 50_000),
                Risk::Medium => (35, 500, 2, 8, 5, 20_000),
                Risk::High => (15, 100, 5, 20, 10, 8_000),
            };
            Self {
                min_profit_pct: profit,
                min_gain: gain,
                per_item_pct: per,
                daily_pct: daily,
                max_stock: stock,
                gold_per_gem: gem,
                max_price: 0,
            }
        }
    }

    /// One buy the bot made.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Bought {
        pub key: ItemKey,
        pub at: u64,
        /// What it cost, in gold or (`gems`) in gems.
        pub price: u64,
        pub gems: bool,
    }

    /// How many buys are kept in the [`Ledger`]'s list (the totals count every one).
    pub const BUYS_KEPT: usize = 500;

    /// What the bot's trades have bought: kept between sessions.
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    pub struct Ledger {
        /// The latest buys, oldest first.
        pub buys: Vec<Bought>,
        /// The day (Unix days) the counts below are for, the gold it began with, and the gold
        /// and gems spent on trades that day.
        pub day: u64,
        pub day_gold: u64,
        pub day_spent: u64,
        pub day_gems: u64,
        /// In all: items bought, gold and gems spent, and the base value of what was bought
        /// (what customers pay for it).
        pub items: u64,
        pub spent: u64,
        pub gems_spent: u64,
        pub value: u64,
    }

    impl Ledger {
        /// Start a new day's counts if `now` is on a later day than the last (`gold`: on hand
        /// now, the day's budget is taken from it: the first gold seen that day, 0 unknown).
        pub fn roll(&mut self, now: u64, gold: u64) {
            let day = now / 86_400;
            if day > self.day {
                self.day = day;
                self.day_gold = 0;
                self.day_spent = 0;
                self.day_gems = 0;
            }
            if self.day_gold == 0 {
                self.day_gold = gold;
            }
        }

        /// A buy for `price` (gold, or gems) sent at `now` (`gold` on hand): charged to that
        /// day's budget at once, so one that can't be confirmed still counts against it.
        /// (A charge for a day already over goes on the current one.)
        pub fn charge(&mut self, price: u64, gems: bool, now: u64, gold: u64) {
            self.roll(now, gold);
            if gems {
                self.day_gems = self.day_gems.saturating_add(price);
            } else {
                self.day_spent = self.day_spent.saturating_add(price);
            }
        }

        /// One of `key` bought for `price` (gold, or gems) at `now`: charged, and counted.
        pub fn bought(&mut self, key: ItemKey, price: u64, gems: bool, now: u64) {
            self.charge(price, gems, now, 0);
            self.record(key, price, gems, now);
        }

        /// One of `key` that showed up in the inventory after a buy for `price` (already
        /// [`Ledger::charge`]d when it was sent): counted in the totals.
        pub fn record(&mut self, key: ItemKey, price: u64, gems: bool, now: u64) {
            if gems {
                self.gems_spent = self.gems_spent.saturating_add(price);
            } else {
                self.spent = self.spent.saturating_add(price);
            }
            self.items += 1;
            self.value = self.value.saturating_add(key.value);
            self.buys.push(Bought {
                key,
                at: now,
                price,
                gems,
            });
            if self.buys.len() > BUYS_KEPT {
                self.buys.drain(..self.buys.len() - BUYS_KEPT);
            }
        }
    }

    /// A buy worth making: one of `key` for `price` gold, or gems with `gems`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Buy {
        pub key: ItemKey,
        pub price: u64,
        pub gems: bool,
        /// The gold it should bring over its price, sold at its base value (for gems: the
        /// whole base value).
        pub gain: u64,
    }

    /// May a market buy (in gems with `gems`) still be paid for under `settings`?
    pub fn may_pay(settings: &Settings, gems: bool) -> bool {
        settings.trade_mode != TradeMode::Off
            && settings.use_market
            && (!gems || (settings.trade_gems && settings.trade_gem_cap > 0))
    }

    /// What one sale on the market at `price` brings after its tax.
    pub fn after_tax(price: u64) -> u64 {
        price.saturating_mul(100 - TAX_PCT) / 100
    }

    /// What "Buy From Market" shows for an item: its base value, how many the shop has, and
    /// the lowest offers for it in gold and in gems.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Offer {
        pub value: u64,
        pub stock: u64,
        pub gold: Option<u64>,
        pub gems: Option<u64>,
    }

    /// The bot's trading: the prices it has seen and what it bought.
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    pub struct Trader {
        pub book: PriceBook,
        pub ledger: Ledger,
    }

    impl Trader {
        fn path(dir: &std::path::Path) -> std::path::PathBuf {
            dir.join("trades.json")
        }

        /// What was kept in `dir` (nothing if there is no file or it doesn't read).
        pub fn load(dir: &std::path::Path) -> Self {
            std::fs::read_to_string(Self::path(dir))
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        }

        pub fn save(&self, dir: &std::path::Path) {
            if let Ok(text) = serde_json::to_string(self) {
                let _ = std::fs::create_dir_all(dir);
                let tmp = dir.join("trades.json.tmp");
                if std::fs::write(&tmp, text).is_ok() {
                    let _ = std::fs::rename(&tmp, Self::path(dir));
                }
            }
        }

        /// Should the bot buy one of what `offer` shows, with `gold` and `gems` on hand, having
        /// spent `here` gold on it on this look already, at `now`? Gold first; gems only when
        /// the settings allow them and gold won't do. `Err` says why not (gold's reason).
        pub fn judge(
            &self,
            settings: &Settings,
            offer: &Offer,
            gold: u64,
            gems: u64,
            here: u64,
            now: u64,
        ) -> Result<Buy, String> {
            let limits = Limits::of(settings).ok_or("trading is off")?;
            if offer.value == 0 {
                return Err("its base value didn't read".into());
            }
            if offer.stock >= limits.max_stock {
                return Err(format!(
                    "the shop has {} of it already ({} at most)",
                    offer.stock, limits.max_stock
                ));
            }
            self.judge_gold(&limits, offer, gold, here, now)
                .or_else(|why| {
                    self.judge_gems(settings, &limits, offer, gems, now)
                        .map_err(|_| why)
                })
        }

        fn judge_gold(
            &self,
            limits: &Limits,
            offer: &Offer,
            gold: u64,
            here: u64,
            now: u64,
        ) -> Result<Buy, String> {
            let key = ItemKey { value: offer.value };
            let price = offer.gold.ok_or("nobody offers it for gold")?;
            if limits.max_price > 0 && price > limits.max_price {
                return Err(format!(
                    "{price} gold is over the {} limit",
                    limits.max_price
                ));
            }
            if price >= offer.value {
                return Err(format!(
                    "{price} gold is no less than its base value ({})",
                    offer.value
                ));
            }
            let gain = offer.value.saturating_sub(price);
            let pct = gain * 100 / price.max(1);
            if gain == 0 || pct < limits.min_profit_pct {
                return Err(format!(
                    "{price} gold for it would bring {pct}% at its base value, under the {}% wanted",
                    limits.min_profit_pct
                ));
            }
            if gain < limits.min_gain {
                return Err(format!(
                    "it would make {gain} gold, under the {} wanted on one item",
                    limits.min_gain
                ));
            }
            if price > gold {
                return Err(format!("{price} gold is more than the gold on hand"));
            }
            let per_item = gold.saturating_mul(limits.per_item_pct) / 100;
            if here.saturating_add(price) > per_item {
                return Err(format!(
                    "another at {price} gold is over the {}% of the gold allowed on one item",
                    limits.per_item_pct
                ));
            }
            let mut ledger = self.ledger.clone();
            ledger.roll(now, gold);
            let daily = ledger.day_gold.saturating_mul(limits.daily_pct) / 100;
            if ledger.day_spent.saturating_add(price) > daily {
                return Err(format!(
                    "today's trades spent their {}% of the gold already",
                    limits.daily_pct
                ));
            }
            Ok(Buy {
                key,
                price,
                gems: false,
                gain,
            })
        }

        fn judge_gems(
            &self,
            settings: &Settings,
            limits: &Limits,
            offer: &Offer,
            gems: u64,
            now: u64,
        ) -> Result<Buy, String> {
            if !settings.trade_gems || settings.trade_gem_cap == 0 {
                return Err("trading with gems is off".into());
            }
            let price = offer
                .gems
                .filter(|&p| p > 0)
                .ok_or("nobody offers it for gems")?;
            if offer.value / price < limits.gold_per_gem {
                return Err(format!(
                    "{price} gems for {} gold of base value is under {} gold a gem",
                    offer.value, limits.gold_per_gem
                ));
            }
            let mut ledger = self.ledger.clone();
            ledger.roll(now, 0);
            let left = u64::from(settings.trade_gem_cap).saturating_sub(ledger.day_gems);
            if price > left.min(gems) {
                return Err("today's gems for trading are spent".into());
            }
            Ok(Buy {
                key: ItemKey { value: offer.value },
                price,
                gems: true,
                gain: offer.value,
            })
        }
    }
}
