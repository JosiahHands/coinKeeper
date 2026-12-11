//! The bot loop: see -> read -> decide -> act, on its own thread.
//!
//! - **see**: [`Screen::capture`] grabs the game window.
//! - **read**: [`vision`] turns the frame into a [`Reading`] (customers, buttons, energy...).
//! - **decide**: [`Brain::decide`] picks one [`Action`] from the reading and the settings.
//!   It is pure (no I/O), so it is unit-tested without the game.
//! - **act**: the click is scaled back to window pixels and sent with [`Screen::click`].
//!
//! The thread checks the stop flag between every step and sleeps in short slices, so
//! [`Bot::stop`] returns within about one frame.

use crate::game;
use crate::game::screen::{self, Frame, Screen};
use crate::types::{BotStatus, PlayMode, Settings};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vision::{Bubble, BubbleKind, Button, Reading};

pub struct Bot {
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<BotStatus>>,
    thread: Option<JoinHandle<()>>,
}

impl Bot {
    /// Launch the game if needed and start playing with `settings`.
    pub fn start(settings: Settings) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(BotStatus::LaunchingGame));
        let ctl = Ctl {
            stop: stop.clone(),
            status: status.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("coinkeeper-bot".into())
            .spawn(move || run(settings, ctl))
            .ok();
        if thread.is_none() {
            *status.lock().unwrap() = BotStatus::Error("couldn't start the bot thread".into());
        }
        Self {
            stop,
            status,
            thread,
        }
    }

    pub fn status(&self) -> BotStatus {
        self.status.lock().unwrap().clone()
    }

    /// Session counters and HUD readings for the dashboard.
    pub fn stats(&self) -> crate::types::BotStats {
        crate::types::BotStats::default()
    }

    /// The most recent log lines (oldest first, at most a few hundred), e.g. "Surcharged a customer".
    pub fn log(&self) -> Vec<String> {
        Vec::new()
    }

    /// The last frame the bot looked at, downscaled, with what it recognized.
    pub fn preview(&self) -> Option<crate::types::Preview> {
        None
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        *self.status.lock().unwrap() = BotStatus::Stopped;
    }
}

impl Drop for Bot {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The thread's handle on the stop flag and the status the GUI shows.
struct Ctl {
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<BotStatus>>,
}

impl Ctl {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn set(&self, s: BotStatus) {
        let mut cur = self.status.lock().unwrap();
        if *cur != s {
            *cur = s;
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
            std::thread::sleep((end - now).min(Duration::from_millis(50)));
        }
        false
    }
}

fn run(settings: Settings, ctl: Ctl) {
    let outcome = play(&settings, &ctl);
    if ctl.stopped() {
        ctl.set(BotStatus::Stopped);
    } else if let Err(end) = outcome {
        ctl.set(end);
    }
}

/// Find the game, start it if needed and attach to its window.
fn connect(settings: &Settings, ctl: &Ctl) -> Result<Screen, BotStatus> {
    ctl.set(BotStatus::LaunchingGame);
    let install = game::find(settings).map_err(BotStatus::GameNotFound)?;
    if let Ok(s) = Screen::attach(settings.mode) {
        return Ok(s);
    }
    if settings.mode == PlayMode::Background {
        screen::background_supported().map_err(BotStatus::Error)?;
    }
    game::launch(&install).map_err(BotStatus::Error)?;
    let deadline = Instant::now() + Duration::from_secs(settings.launch_timeout_secs.max(5));
    let mut last = String::new();
    while Instant::now() < deadline {
        match Screen::attach(settings.mode) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
        if !ctl.sleep(Duration::from_secs(1)) {
            return Err(BotStatus::Stopped);
        }
    }
    Err(BotStatus::Error(format!(
        "Shop Titans didn't open within {} s. {last}",
        settings.launch_timeout_secs
    )))
}

/// The main loop. Returns `Err(status)` to end with that status.
fn play(settings: &Settings, ctl: &Ctl) -> Result<(), BotStatus> {
    let mut screen = connect(settings, ctl)?;
    let lib = vision::Library::get();
    let mut brain = Brain::new(settings.clone(), |b| lib.knows(b));
    let mut rng = Rng::new(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9e37_79b9, |d| d.as_nanos() as u64),
    );
    let mut stuck = Stuck::new(settings);
    let mut capture_errors = 0;
    let tick = Duration::from_millis(settings.tick_ms.max(50));
    let idle_after = Duration::from_secs(settings.idle_after_secs);

    while !ctl.stopped() {
        if settings.mode == PlayMode::Idle && screen.user_idle_for() < idle_after {
            ctl.set(BotStatus::PausedForUser);
            ctl.sleep(Duration::from_millis(500));
            continue;
        }

        // see
        let frame = match screen.capture() {
            Ok(f) => {
                capture_errors = 0;
                f
            }
            Err(e) => {
                capture_errors += 1;
                if !screen.is_open() || capture_errors >= 5 {
                    // The game closed or the window went away: find it again (or relaunch).
                    ctl.set(BotStatus::Running(format!(
                        "Reconnecting to the game ({e})"
                    )));
                    if !ctl.sleep(Duration::from_secs(2)) {
                        break;
                    }
                    screen = connect(settings, ctl)?;
                    capture_errors = 0;
                } else {
                    ctl.sleep(tick);
                }
                continue;
            }
        };
        let now = Instant::now();
        if stuck.frozen(&frame, now) {
            // Nothing on screen has moved for a long time: close the game and start it again
            // (connect() relaunches it once it's gone).
            ctl.set(BotStatus::Running(
                "The game looks frozen; restarting it".into(),
            ));
            game::close().map_err(BotStatus::Error)?;
            screen = connect(settings, ctl)?;
            stuck = Stuck::new(settings);
            continue;
        }
        if ctl.stopped() {
            break;
        }

        // read + decide
        let reading = vision::read(&frame);
        let action = brain.decide(&reading, now);

        // act
        match action {
            Action::Click { at, why } => {
                ctl.set(BotStatus::Running(why));
                let (x, y) = to_window(at, reading.size, &frame, &mut rng);
                match screen.click(x, y) {
                    Ok(()) => brain.clicked(at, Instant::now()),
                    Err(e) if e == screen::USER_ACTIVE_ERR => ctl.set(BotStatus::PausedForUser),
                    Err(e) => ctl.set(BotStatus::Running(format!("Click failed: {e}"))),
                }
                let jitter = rng.below(settings.click_jitter_ms + 1);
                if !ctl.sleep(Duration::from_millis(settings.click_delay_ms + jitter)) {
                    break;
                }
            }
            Action::Wait(why) => ctl.set(BotStatus::Running(why)),
        }
        ctl.sleep(tick);
    }
    Ok(())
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

/// Notices when the picture hasn't changed at all for `stuck_restart_secs`.
struct Stuck {
    after: Option<Duration>,
    tolerance: u8,
    last: Vec<[u8; 3]>,
    since: Instant,
}

impl Stuck {
    fn new(settings: &Settings) -> Self {
        Self {
            after: (settings.stuck_restart_secs > 0)
                .then(|| Duration::from_secs(settings.stuck_restart_secs)),
            tolerance: settings.pixel_tolerance,
            last: Vec::new(),
            since: Instant::now(),
        }
    }

    fn frozen(&mut self, frame: &Frame, now: Instant) -> bool {
        let Some(after) = self.after else {
            return false;
        };
        let thumb: Vec<[u8; 3]> = (0..36u32)
            .flat_map(|ty| (0..64u32).map(move |tx| (tx, ty)))
            .map(|(tx, ty)| {
                let p = frame
                    .pixel(tx * frame.width / 64, ty * frame.height / 36)
                    .unwrap_or_default();
                [p[0], p[1], p[2]]
            })
            .collect();
        let changed = self.last.len() != thumb.len()
            || self
                .last
                .iter()
                .zip(&thumb)
                .any(|(a, b)| (0..3).any(|c| a[c].abs_diff(b[c]) > self.tolerance));
        self.last = thumb;
        if changed {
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
    Click { at: (u32, u32), why: String },
    Wait(String),
}

/// Sell with a discount (to win energy back) while energy is below this %.
pub const DISCOUNT_BELOW_PCT: u8 = 25;
/// Don't click the same spot again for this long (the game needs time to react).
const CLICK_COOLDOWN: Duration = Duration::from_secs(6);
/// Advance a tutorial text box that has no arrow after it has sat this long.
const TEXT_ADVANCE_AFTER: Duration = Duration::from_secs(6);
/// A customer dialog without Sell (the item is out of stock; it offers Restock instead) is
/// refused once it has shown this long, so a dialog still sliding in isn't refused.
const REFUSE_AFTER: Duration = Duration::from_secs(2);
/// Give up on a multi-screen errand when its next screen doesn't show up in this long.
const ERRAND_STEP_TIMEOUT: Duration = Duration::from_secs(12);
/// How often to check the crafting menu and the market.
const CRAFT_EVERY: Duration = Duration::from_secs(5 * 60);
const MARKET_EVERY: Duration = Duration::from_secs(15 * 60);
/// Where the tutorial text box sits (work space, from the top middle); clicking it shows
/// the next line.
fn text_box(size: (u32, u32)) -> (u32, u32) {
    ((size.0 / 2).saturating_sub(1), 73)
}

/// A trip through several screens, e.g. City -> Market -> Collect -> Close -> Shop.
#[derive(Clone, Debug, PartialEq)]
struct Errand {
    name: &'static str,
    steps: &'static [Step],
    next: usize,
    since: Instant,
}

/// One step of an errand: click `button` once it shows up. Optional steps are skipped
/// when the screen after them is already showing.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Step {
    button: Button,
    optional: bool,
    /// Click it as long as it keeps showing (e.g. several "collect" buttons).
    repeat: bool,
}

const fn step(button: Button) -> Step {
    Step {
        button,
        optional: false,
        repeat: false,
    }
}

const RESTART_CRAFT: &[Step] = &[
    step(Button::Craft),
    step(Button::CraftAgain),
    Step {
        button: Button::Close,
        optional: true,
        repeat: false,
    },
];

const VISIT_MARKET: &[Step] = &[
    step(Button::City),
    step(Button::Market),
    Step {
        button: Button::CollectMarket,
        optional: true,
        repeat: true,
    },
    step(Button::Close),
    step(Button::Shop),
];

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
    last_craft: Option<Instant>,
    last_market: Option<Instant>,
    craft_wanted: bool,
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
            last_craft: None,
            last_market: None,
            craft_wanted: false,
        }
    }

    /// Record a click that was sent.
    pub fn clicked(&mut self, at: (u32, u32), now: Instant) {
        self.recent.push((at, now));
    }

    fn cooling(&self, at: (u32, u32), now: Instant) -> bool {
        self.recent.iter().any(|&(p, t)| {
            now.duration_since(t) < CLICK_COOLDOWN
                && p.0.abs_diff(at.0) < 25
                && p.1.abs_diff(at.1) < 25
        })
    }

    fn can(&self, steps: &[Step]) -> bool {
        steps.iter().all(|s| s.optional || (self.known)(s.button))
    }

    fn market_allowed(&self, r: &Reading) -> bool {
        self.settings.use_market
            && r.shop_level
                .is_some_and(|lvl| lvl >= self.settings.market_level)
    }

    pub fn decide(&mut self, r: &Reading, now: Instant) -> Action {
        self.recent
            .retain(|&(_, t)| now.duration_since(t) < CLICK_COOLDOWN);
        let click = |at, why: &str| Action::Click {
            at,
            why: why.to_string(),
        };

        // 0. The game lays itself out differently in tall (portrait) windows; don't guess there.
        if r.size.1 * 4 > r.size.0 * 5 {
            return Action::Wait(
                "The game window is too tall and narrow; make it landscape (e.g. 1600x900)".into(),
            );
        }

        // 1. A customer is at the counter: sell, surcharge or discount (or turn them away
        //    when what they want is out of stock).
        if r.selling() {
            self.errand = None;
            return self.serve(r, now);
        }
        self.no_sell_since = None;

        // 2. Finished crafts: collect, then craft again.
        if let Some(at) = r.button(Button::CollectCraft) {
            self.craft_wanted = true;
            return click(at, "Collecting a finished craft");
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
            return click(target, "Following the tutorial");
        }

        // 5. A dialog waiting for a tap to show its next line (NPC chatter, events).
        if let Some(at) = r.more
            && !self.cooling(at, now)
        {
            return click(at, "Reading a dialog");
        }

        // 6. Customers waiting: serve them, front of the shop first. Only when the sell
        //    dialog that opens is one vision can operate, so the bot never strands itself.
        if r.shop {
            let waiting: Vec<&Bubble> = r
                .bubbles
                .iter()
                .filter(|b| b.kind != BubbleKind::Talk)
                .collect();
            if !waiting.is_empty() && !(self.known)(Button::Sell) {
                return Action::Wait(format!(
                    "{} customer(s) waiting; serving them needs sell-dialog templates",
                    waiting.len()
                ));
            }
            let mut customers: Vec<&Bubble> = waiting
                .into_iter()
                .filter(|b| !self.cooling(b.center, now))
                .collect();
            customers.sort_by_key(|b| std::cmp::Reverse(b.tail.0 + b.tail.1));
            if let Some(b) = customers.first() {
                self.text_since = None;
                return click(b.center, "Serving a customer");
            }

            // 7. Nobody to serve: errands.
            let craft_due = self.craft_wanted
                || self
                    .last_craft
                    .is_none_or(|t| now.duration_since(t) >= CRAFT_EVERY);
            if craft_due && self.can(RESTART_CRAFT) {
                self.craft_wanted = false;
                self.last_craft = Some(now);
                self.errand = Some(Errand {
                    name: "Restarting crafting",
                    steps: RESTART_CRAFT,
                    next: 0,
                    since: now,
                });
                if let Some(a) = self.errand_step(r, now) {
                    return a;
                }
            }
            let market_due = self
                .last_market
                .is_none_or(|t| now.duration_since(t) >= MARKET_EVERY);
            if market_due && self.market_allowed(r) && self.can(VISIT_MARKET) {
                self.last_market = Some(now);
                self.errand = Some(Errand {
                    name: "Checking the market",
                    steps: VISIT_MARKET,
                    next: 0,
                    since: now,
                });
                if let Some(a) = self.errand_step(r, now) {
                    return a;
                }
            }
        }

        // 8. A dialog we don't otherwise handle: close it.
        if let Some(at) = r.button(Button::Close)
            && !self.cooling(at, now)
        {
            return click(at, "Closing a dialog");
        }

        // 8b. In the city with nothing to do there: back to the shop, where the work is.
        if let Some(at) = r.button(Button::Shop)
            && !self.cooling(at, now)
        {
            return click(at, "Going back to the shop");
        }

        // 9. Tutorial text with nothing to point at: tap it to read on.
        if r.tutorial_text {
            let since = *self.text_since.get_or_insert(now);
            let at = text_box(r.size);
            if now.duration_since(since) >= TEXT_ADVANCE_AFTER && !self.cooling(at, now) {
                self.text_since = None;
                return click(at, "Reading the tutorial");
            }
            return Action::Wait("Reading the tutorial".into());
        }
        self.text_since = None;

        if r.shop {
            Action::Wait(format!("Waiting for customers{}", hud(r)))
        } else {
            Action::Wait("Waiting for a screen I recognize".into())
        }
    }

    /// Choose how to sell to the customer in the open sell dialog.
    fn serve(&mut self, r: &Reading, now: Instant) -> Action {
        if r.button(Button::Sell).is_none() {
            // Out of stock: the dialog offers Restock (which crafts, possibly for gems)
            // instead of Sell. Never restock; turn the customer away.
            let since = *self.no_sell_since.get_or_insert(now);
            return match r.button(Button::Refuse) {
                Some(at) if now.duration_since(since) >= REFUSE_AFTER && !self.cooling(at, now) => {
                    Action::Click {
                        at,
                        why: "Turning away a customer whose item is out of stock".into(),
                    }
                }
                _ => Action::Wait("A customer wants something out of stock".into()),
            };
        }
        self.no_sell_since = None;
        let threshold = self.settings.surcharge_at_energy_pct;
        let energy = r.energy_pct;
        let (button, why) = match energy {
            Some(e) if threshold > 0 && e >= threshold && r.button(Button::Surcharge).is_some() => {
                (
                    Button::Surcharge,
                    format!("Surcharging a customer (energy {e}%)"),
                )
            }
            Some(e) if e < DISCOUNT_BELOW_PCT && r.button(Button::Discount).is_some() => (
                Button::Discount,
                format!("Discounting to regain energy ({e}%)"),
            ),
            Some(e) => (Button::Sell, format!("Selling to a customer (energy {e}%)")),
            None => (Button::Sell, "Selling to a customer".to_string()),
        };
        let at = r
            .button(button)
            .or(r.button(Button::Sell))
            .unwrap_or_default();
        Action::Click { at, why }
    }

    /// The next click of the current errand, if one is running and its screen is up.
    fn errand_step(&mut self, r: &Reading, now: Instant) -> Option<Action> {
        let e = self.errand.as_mut()?;
        loop {
            let Some(s) = e.steps.get(e.next).copied() else {
                self.errand = None;
                return None;
            };
            if let Some(at) = r.button(s.button) {
                if !s.repeat {
                    e.next += 1;
                }
                e.since = now;
                return Some(Action::Click {
                    at,
                    why: e.name.to_string(),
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
            if now.duration_since(e.since) >= ERRAND_STEP_TIMEOUT {
                self.errand = None;
                return None;
            }
            return Some(Action::Wait(format!("{}...", e.name)));
        }
    }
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

/// " (energy 32%, level 30)" from whatever the HUD showed.
fn hud(r: &Reading) -> String {
    let parts: Vec<String> = [
        r.energy_pct.map(|e| format!("energy {e}%")),
        r.shop_level.map(|l| format!("level {l}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join(", "))
    }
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

    /// Work space for a 16:9 window. Other aspect ratios keep the shorter side scaled to match.
    pub const WORK_W: u32 = 960;
    pub const WORK_H: u32 = 540;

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

        /// Area-average resize (good for shrinking; plain sampling when growing).
        pub fn resize(&self, w: u32, h: u32) -> Self {
            let mut px = Vec::with_capacity((w * h) as usize);
            for y in 0..h {
                let y0 = (y as u64 * self.h as u64 / h as u64) as u32;
                let y1 = (((y + 1) as u64 * self.h as u64).div_ceil(h as u64) as u32).max(y0 + 1);
                for x in 0..w {
                    let x0 = (x as u64 * self.w as u64 / w as u64) as u32;
                    let x1 =
                        (((x + 1) as u64 * self.w as u64).div_ceil(w as u64) as u32).max(x0 + 1);
                    let mut acc = [0u32; 3];
                    for sy in y0..y1.min(self.h) {
                        for sx in x0..x1.min(self.w) {
                            let p = self.get(sx, sy);
                            for c in 0..3 {
                                acc[c] += p[c] as u32;
                            }
                        }
                    }
                    let n = (y1.min(self.h) - y0) * (x1.min(self.w) - x0);
                    px.push(acc.map(|a| ((a + n / 2) / n) as u8));
                }
            }
            Self { w, h, px }
        }

        pub fn crop(&self, r: Rect) -> Self {
            let r = r.clamp(self.w, self.h);
            let mut px = Vec::with_capacity((r.w * r.h) as usize);
            for y in r.y..r.y + r.h {
                for x in r.x..r.x + r.w {
                    px.push(self.get(x, y));
                }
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
                .map(|p| {
                    let l = ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8;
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

    /// An image plus integral images of its values and squared values (all channels summed),
    /// so the mean and variance of any unmasked window cost O(1).
    struct Plane {
        img: Image,
        sum: Vec<u64>,
        sq: Vec<u64>,
    }

    impl Plane {
        fn new(img: Image) -> Self {
            let (w, h) = (img.w as usize + 1, img.h as usize + 1);
            let mut sum = vec![0u64; w * h];
            let mut sq = vec![0u64; w * h];
            for y in 1..h {
                let (mut rs, mut rq) = (0u64, 0u64);
                for x in 1..w {
                    let p = img.px[(y - 1) * img.w as usize + x - 1];
                    for c in p {
                        rs += c as u64;
                        rq += c as u64 * c as u64;
                    }
                    sum[y * w + x] = sum[(y - 1) * w + x] + rs;
                    sq[y * w + x] = sq[(y - 1) * w + x] + rq;
                }
            }
            Self { img, sum, sq }
        }

        fn window(&self, t: &[u64], x: u32, y: u32, w: u32, h: u32) -> u64 {
            let s = self.img.w as usize + 1;
            let (x0, y0, x1, y1) = (x as usize, y as usize, (x + w) as usize, (y + h) as usize);
            t[y1 * s + x1] + t[y0 * s + x0] - t[y0 * s + x1] - t[y1 * s + x0]
        }

        /// ZNCC of template `t` with its top-left at (x, y), over the template's mask. -1..=1.
        fn score(&self, t: &Prepared, x: u32, y: u32) -> f32 {
            let iw = self.img.w as usize;
            let base = y as usize * iw + x as usize;
            let (mut num, mut s, mut q) = (0f32, 0f32, 0f32);
            for (&(dx, dy), tv) in t.pts.iter().zip(&t.vals) {
                let p = self.img.px[base + dy as usize * iw + dx as usize];
                let p = [p[0] as f32, p[1] as f32, p[2] as f32];
                num += p[0] * tv[0] + p[1] * tv[1] + p[2] * tv[2];
                if t.masked {
                    s += p[0] + p[1] + p[2];
                    q += p[0] * p[0] + p[1] * p[1] + p[2] * p[2];
                }
            }
            let n = (t.pts.len() * 3) as f64;
            let (s, q) = if t.masked {
                (s as f64, q as f64)
            } else {
                (
                    self.window(&self.sum, x, y, t.w, t.h) as f64,
                    self.window(&self.sq, x, y, t.w, t.h) as f64,
                )
            };
            let var = q - s * s / n;
            if var < 1.0 || t.norm < 1.0 {
                return 0.0;
            }
            (num as f64 / (var.sqrt() * t.norm)) as f32
        }
    }

    /// A template with its zero-mean values precomputed, as a list of the pixels that count.
    struct Prepared {
        w: u32,
        h: u32,
        pts: Vec<(u16, u16)>,
        vals: Vec<[f32; 3]>,
        norm: f64,
        masked: bool,
    }

    impl Prepared {
        fn new(img: &Image, mask: Option<&Image>) -> Self {
            let on = |i: usize| mask.is_none_or(|m| m.px[i][0] >= 128);
            let idx: Vec<usize> = (0..img.px.len()).filter(|&i| on(i)).collect();
            let n = (idx.len() * 3).max(1) as f64;
            let mean = idx
                .iter()
                .flat_map(|&i| img.px[i])
                .map(|v| v as f64)
                .sum::<f64>()
                / n;
            let vals: Vec<[f32; 3]> = idx
                .iter()
                .map(|&i| img.px[i].map(|v| (v as f64 - mean) as f32))
                .collect();
            let norm = vals
                .iter()
                .flatten()
                .map(|&v| (v as f64).powi(2))
                .sum::<f64>()
                .sqrt();
            let pts = idx
                .iter()
                .map(|&i| ((i as u32 % img.w) as u16, (i as u32 / img.w) as u16))
                .collect();
            Self {
                w: img.w,
                h: img.h,
                pts,
                vals,
                norm,
                masked: idx.len() < img.px.len(),
            }
        }
    }

    /// A template ready to search for, at full and half size.
    pub struct Template {
        pub name: &'static str,
        /// Compare luminance only (for UI that is sometimes greyed out or recoloured).
        pub gray: bool,
        full: Prepared,
        half: Prepared,
    }

    impl Template {
        /// `mask`: white = pixel counts, black = ignore (background showing through).
        pub fn new(name: &'static str, img: &Image, mask: Option<&Image>, gray: bool) -> Self {
            let img = if gray { img.to_gray() } else { img.clone() };
            let (hw, hh) = ((img.w / 2).max(1), (img.h / 2).max(1));
            let half_mask = mask.map(|m| m.resize(hw, hh));
            Self {
                name,
                gray,
                full: Prepared::new(&img, mask),
                half: Prepared::new(&img.resize(hw, hh), half_mask.as_ref()),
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
            (self.full.w, self.full.h)
        }
    }

    /// One place a template matched.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Match {
        pub rect: Rect,
        pub score: f32,
    }

    /// A work-space frame prepared for searching: colour and gray, at full and half size.
    pub struct Canvas {
        /// The frame at its own resolution, for reading small text.
        orig: Image,
        full: Plane,
        half: Plane,
        full_gray: Plane,
        half_gray: Plane,
    }

    impl Canvas {
        /// Prepare a frame (any size) for searching.
        pub fn new(orig: Image) -> Self {
            let work = orig.to_work();
            let half = work.resize(work.w / 2, work.h / 2);
            Self {
                orig,
                full_gray: Plane::new(work.to_gray()),
                half_gray: Plane::new(half.to_gray()),
                full: Plane::new(work),
                half: Plane::new(half),
            }
        }

        pub fn from_frame(frame: &Frame) -> Self {
            Self::new(Image::from_rgba(frame.width, frame.height, &frame.rgba))
        }

        /// The work-space image.
        pub fn image(&self) -> &Image {
            &self.full.img
        }

        /// Work-space size.
        pub fn size(&self) -> (u32, u32) {
            (self.full.img.w, self.full.img.h)
        }

        /// A work-space rect mapped onto the original frame.
        fn to_orig(&self, r: Rect) -> Rect {
            let (fx, fy) = (
                self.orig.w as f32 / self.full.img.w as f32,
                self.orig.h as f32 / self.full.img.h as f32,
            );
            Rect::new(
                (r.x as f32 * fx) as u32,
                (r.y as f32 * fy) as u32,
                (r.w as f32 * fx).ceil() as u32,
                (r.h as f32 * fy).ceil() as u32,
            )
            .clamp(self.orig.w, self.orig.h)
        }

        fn planes(&self, t: &Template) -> (&Plane, &Plane) {
            if t.gray {
                (&self.full_gray, &self.half_gray)
            } else {
                (&self.full, &self.half)
            }
        }

        /// Best match of `t` with its top-left inside `area` (full resolution, exhaustive).
        pub fn best_in(&self, t: &Template, area: Rect) -> Option<Match> {
            let full = self.planes(t).0;
            let (iw, ih) = (full.img.w, full.img.h);
            let (tw, th) = t.size();
            if tw > iw || th > ih {
                return None;
            }
            let a = area.clamp(iw - tw + 1, ih - th + 1);
            let mut best: Option<Match> = None;
            for y in a.y..a.y + a.h {
                for x in a.x..a.x + a.w {
                    let s = full.score(&t.full, x, y);
                    if best.is_none_or(|b| s > b.score) {
                        best = Some(Match {
                            rect: Rect::new(x, y, tw, th),
                            score: s,
                        });
                    }
                }
            }
            best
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

        /// Every place `t` matches with the whole template inside `region`, best first.
        /// Searches at half resolution and refines each candidate at full resolution; templates
        /// too small to halve are searched at full resolution directly.
        pub fn find_all(&self, t: &Template, region: Rect, threshold: f32) -> Vec<Match> {
            let (full, half) = self.planes(t);
            let coarse = t.half.w >= 8 && t.half.h >= 8;
            let (plane, prep, f) = if coarse {
                (half, &t.half, 2)
            } else {
                (full, &t.full, 1)
            };
            let (iw, ih) = (plane.img.w, plane.img.h);
            let r = Rect::new(region.x / f, region.y / f, region.w / f, region.h / f).clamp(iw, ih);
            if r.w < prep.w || r.h < prep.h {
                return Vec::new();
            }
            let (cols, rows) = (r.w - prep.w + 1, r.h - prep.h + 1);
            let mut scores = vec![0f32; (cols * rows) as usize];
            for y in 0..rows {
                for x in 0..cols {
                    scores[(y * cols + x) as usize] = plane.score(prep, r.x + x, r.y + y);
                }
            }
            let floor = if coarse { threshold - 0.2 } else { threshold };
            let mut out: Vec<Match> = Vec::new();
            for y in 0..rows {
                for x in 0..cols {
                    let s = scores[(y * cols + x) as usize];
                    if s < floor {
                        continue;
                    }
                    // Local maximum in a 3x3 neighbourhood.
                    let peak = (-1i32..=1).all(|dy| {
                        (-1i32..=1).all(|dx| {
                            let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                            nx < 0
                                || ny < 0
                                || nx as u32 >= cols
                                || ny as u32 >= rows
                                || scores[(ny as u32 * cols + nx as u32) as usize] <= s
                        })
                    });
                    if !peak {
                        continue;
                    }
                    let (px, py) = (r.x + x, r.y + y);
                    if !coarse {
                        out.push(Match {
                            rect: Rect::new(px, py, prep.w, prep.h),
                            score: s,
                        });
                    } else if let Some(m) = self.at(t, (px * 2, py * 2), 2, threshold) {
                        out.push(m);
                    }
                }
            }
            out.sort_by(|a, b| b.score.total_cmp(&a.score));
            // Non-maximum suppression: drop matches whose centre lies inside a better one.
            let mut kept: Vec<Match> = Vec::new();
            for m in out {
                let (cx, cy) = m.rect.center();
                if !kept.iter().any(|k| k.rect.contains(cx, cy)) {
                    kept.push(m);
                }
            }
            kept
        }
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
        /// Sell for more; costs energy.
        Surcharge,
        /// Sell for less; gives energy.
        Discount,
        /// Turn the customer away.
        Refuse,
        /// Close a dialog or menu (an X).
        Close,
        /// Collect a finished craft.
        CollectCraft,
        /// Start crafting the selected / last item again.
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
    }

    /// Everything the bot can tell from one frame. Coordinates are work-space pixels.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Reading {
        /// Work-space size of the frame this was read from.
        pub size: (u32, u32),
        /// The main shop view: the bottom bar (City ... Craft) is showing.
        pub shop: bool,
        pub bubbles: Vec<Bubble>,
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
    }

    impl Reading {
        pub fn button(&self, b: Button) -> Option<(u32, u32)> {
            self.buttons.iter().find(|(k, _)| *k == b).map(|&(_, p)| p)
        }

        /// A customer's dialog is open (Sell, or Refuse when the item they want is out of stock
        /// and the dialog offers Restock instead).
        pub fn selling(&self) -> bool {
            self.button(Button::Sell).is_some() || self.button(Button::Refuse).is_some()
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
        ("craft_ready", 0, 145, 34, 16),
        ("craft_ready2", 325, 114, 39, 19),
        ("dialog_close", 271, 77, 31, 31),
        ("dialog_close2", 303, 77, 31, 31),
        ("dialog_close3", 335, 77, 31, 31),
        ("dialog_more", 35, 145, 18, 14),
        ("hud_energy_icon", 105, 114, 28, 27),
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
        ("tutorial_arrow", 36, 0, 66, 62),
        ("tutorial_box", 0, 77, 38, 36),
    ];

    /// A UI element: one or more looks (e.g. greyed out in the tutorial, coloured normally),
    /// each at a few sizes, searched for in its zone.
    struct Ui {
        looks: Vec<Template>,
        zone: Zone,
        threshold: f32,
        /// Only counts when the coin icon at its left end is in colour; the game greys a
        /// button out (same shape, no colour) when it can't be used.
        lit: bool,
        /// Where to click, relative to the match's centre.
        aim: (i32, i32),
    }

    /// UI sizes to try: the game's UI scale formula is measured, not exact, off 16:9.
    const UI_SCALES: [f32; 3] = [1.0, 0.93, 1.08];

    impl Ui {
        fn new(files: &[&'static str], gray: bool, zone: Zone, threshold: f32) -> Self {
            let looks = files
                .iter()
                .flat_map(|&name| scaled(name, gray, &UI_SCALES))
                .map(|(_, t)| t)
                .collect();
            Self {
                looks,
                zone,
                threshold,
                lit: false,
                aim: (0, 0),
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

        /// Where to click it, if it is showing (and usable).
        fn click(&self, c: &Canvas) -> Option<(u32, u32)> {
            let m = self.find(c)?;
            if self.lit && !coin_in_colour(c.image(), m.rect) {
                return None;
            }
            let (x, y) = m.rect.center();
            let (w, h) = c.size();
            Some((
                (x as i32 + self.aim.0).clamp(0, w as i32 - 1) as u32,
                (y as i32 + self.aim.1).clamp(0, h as i32 - 1) as u32,
            ))
        }

        fn find(&self, c: &Canvas) -> Option<Match> {
            let area = self.zone.rect(c.size());
            let mut best: Option<Match> = None;
            for t in &self.looks {
                if let Some(m) = c.find_all(t, area, self.threshold).first()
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
    }

    /// All templates, prepared once.
    pub struct Library {
        /// Per bubble scale: tail, "!" and coin templates.
        bubbles: Vec<(f32, Template, Template, Template)>,
        /// One arrow per direction, with the tip's offset inside the template.
        arrows: Vec<(Dir, (u32, u32), Template)>,
        buttons: Vec<(Button, Ui)>,
        tutorial_box: Ui,
        more: Ui,
        energy_icon: Ui,
        glyphs: Glyphs,
    }

    /// Bubbles shrink as the camera zooms out; search these sizes (1.0 = fully zoomed in).
    const BUBBLE_SCALES: [f32; 7] = [1.0, 0.85, 0.7, 0.58, 0.48, 0.4, 0.33];
    /// Tail template: where, relative to its top-left at scale 1, the bubble centre and tail tip are.
    const TAIL_TO_CENTER: (f32, f32) = (22.0, -40.0);
    const TAIL_TO_TIP: (f32, f32) = (22.0, 43.0);
    /// Arrow template (pointing left): the tip's position inside it.
    const ARROW_TIP: (u32, u32) = (4, 31);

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
        let (img, mask) = decode(name);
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
            let bubbles = tails
                .into_iter()
                .zip(talk)
                .zip(coin)
                .map(|(((s, t), (_, e)), (_, c))| (s, t, e, c))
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
                // button; crafting again means tapping the item's card in the Craft menu) and
                // the market's CollectMarket (needs a sold listing to capture). To teach it one
                // more: crop the button from a work-space capture into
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
                    // The red X on dialogs and menus (crafting menu, achievements, market...).
                    (
                        Button::Close,
                        Ui::new(
                            &["dialog_close", "dialog_close2", "dialog_close3"],
                            false,
                            Zone::AboveBar,
                            0.85,
                        ),
                    ),
                    // A finished craft: the "Ready" label under its slot next to Craft. Click
                    // the slot's middle, above the label.
                    (
                        Button::CollectCraft,
                        Ui::new(
                            &["craft_ready", "craft_ready2"],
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
                ],
                tutorial_box: Ui::new(&["tutorial_box"], true, Zone::TopMiddleRight, 0.85),
                more: Ui::new(&["dialog_more"], false, Zone::Bottom, 0.9),
                energy_icon: Ui::new(&["hud_energy_icon"], false, Zone::TopRight, 0.85),
                glyphs: Glyphs::build(&[
                    ("text_energy", "93/290"),
                    ("text_gold", "86"),
                    ("text_gems", "347"),
                    ("text_city", "5,697"),
                    ("text_level", "30"),
                    ("text_energy2", "113/290"),
                    ("text_energy3", "118/290"),
                    ("text_blue", "345"),
                ]),
            }
        }

        /// Whether a template exists for button `b` (else it is never reported).
        pub fn knows(&self, b: Button) -> bool {
            self.buttons.iter().any(|(k, _)| *k == b)
        }

        /// Read everything the bot cares about from a canvas.
        pub fn read(&self, c: &Canvas) -> Reading {
            let mut r = Reading {
                size: c.size(),
                ..Reading::default()
            };
            for (b, ui) in &self.buttons {
                if let Some(at) = ui.click(c) {
                    r.buttons.push((*b, at));
                }
            }
            r.shop = r.button(Button::City).is_some() && r.button(Button::Craft).is_some();
            r.tutorial_text = self.tutorial_box.find(c).is_some();
            r.more = self.more.find(c).map(|m| m.rect.center());
            r.arrow = self.arrow(c);
            // A dialog covers the shop: don't chase the bubbles dimmed behind it.
            if r.more.is_none() {
                r.bubbles = self.bubbles(c);
            }
            r.energy_pct = self.energy(c);
            r.shop_level = self.level(c);
            r
        }

        /// Speech bubbles, found by their tails (the part every bubble has).
        fn bubbles(&self, c: &Canvas) -> Vec<Bubble> {
            let (w, h) = c.size();
            // Bubbles float over the shop floor, never over the bottom bar.
            let area = Rect::new(0, 0, w, h.saturating_sub(70));
            let mut found: Vec<(usize, Match)> = Vec::new();
            for (i, (_, tail, _, _)) in self.bubbles.iter().enumerate() {
                for m in c.find_all(tail, area, TAIL_THRESHOLD) {
                    found.push((i, m));
                }
            }
            found.sort_by(|a, b| b.1.score.total_cmp(&a.1.score));
            let mut out: Vec<Bubble> = Vec::new();
            for (i, m) in found {
                let (s, _, talk, coin) = &self.bubbles[i];
                let s = *s;
                let tip = (
                    m.rect.x + (TAIL_TO_TIP.0 * s) as u32,
                    m.rect.y + (TAIL_TO_TIP.1 * s) as u32,
                );
                // The same tail found at several scales: keep the best.
                let near = (14.0 * s).max(5.0) as u32;
                if out
                    .iter()
                    .any(|b| b.tail.0.abs_diff(tip.0) < near && b.tail.1.abs_diff(tip.1) < near)
                {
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
                    c.best_in(t, body)
                        .is_some_and(|m| m.score >= CONTENT_THRESHOLD)
                };
                let kind = if has(talk) {
                    BubbleKind::Talk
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

        /// The tutorial arrow, if any. It is bright pure green, so look only at green blobs.
        fn arrow(&self, c: &Canvas) -> Option<Arrow> {
            let mut best: Option<Arrow> = None;
            let green = |[r, g, b]: [u8; 3]| {
                let (r, g, b) = (r as i32, g as i32, b as i32);
                g > 200 && g > r + 120 && g > b + 80
            };
            for blob in blobs(c.image(), Rect::ALL, 300, green) {
                for (dir, tip, t) in &self.arrows {
                    // The green fills the template but for its 1-4 px outline.
                    let area =
                        Rect::new(blob.x.saturating_sub(8), blob.y.saturating_sub(8), 11, 11);
                    if let Some(m) = c.best_in(t, area)
                        && m.score >= ARROW_THRESHOLD
                        && best.is_none_or(|b| m.score > b.score)
                    {
                        best = Some(Arrow {
                            tip: (m.rect.x + tip.0, m.rect.y + tip.1),
                            dir: *dir,
                            score: m.score,
                        });
                    }
                }
            }
            best
        }

        /// The characters inside work-space rect `r`, read at the frame's own resolution.
        pub fn text(&self, c: &Canvas, r: Rect) -> String {
            self.glyphs.read(&c.orig, c.to_orig(r))
        }

        /// Energy from the "93/290" counter next to the lightning icon.
        fn energy(&self, c: &Canvas) -> Option<u8> {
            let icon = self.energy_icon.find(c)?;
            let (iw, ih) = (icon.rect.w, icon.rect.h);
            let text = Rect::new(
                icon.rect.x + iw * 9 / 10,
                icon.rect.y + ih / 6,
                iw * 2,
                ih * 3 / 4,
            );
            let s = self.text(c, text);
            // Stray specks at the counter's end read as "." or ","; anything unknown stays "?".
            let s: String = s.chars().filter(|ch| !matches!(ch, '.' | ',')).collect();
            let (cur, max) = s.split_once('/')?;
            let (cur, max): (u32, u32) = (cur.parse().ok()?, max.parse().ok()?);
            (max > 0).then(|| (cur.min(max) * 100 / max) as u8)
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

    /// Split the text in `area` of `img` into one rect per character (left to right).
    pub fn segment(img: &Image, area: Rect) -> Vec<Rect> {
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
                split_wide(img, Rect::new(x0, y0, x - x0, y1 - y0 + 1), &mut out);
            }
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

    /// Known characters, learned from labelled crops of real counters.
    struct Glyphs {
        refs: Vec<(char, Vec<f32>, f32)>,
    }

    impl Glyphs {
        fn build(strips: &[(&'static str, &str)]) -> Self {
            let mut refs = Vec::new();
            for &(name, label) in strips {
                let (img, _) = decode(name);
                let parts = segment(&img, Rect::new(0, 0, img.w, img.h));
                assert_eq!(
                    parts.len(),
                    label.chars().count(),
                    "text template {name} should split into {label:?}"
                );
                for (r, ch) in parts.into_iter().zip(label.chars()) {
                    refs.push((ch, shape(&img, r), r.w as f32 / r.h as f32));
                }
            }
            Self { refs }
        }

        /// Read the characters in `area` of `img`; unknown ones become '?'.
        fn read(&self, img: &Image, area: Rect) -> String {
            let parts = segment(img, area);
            let tallest = parts.iter().map(|r| r.h).max().unwrap_or(0);
            parts
                .into_iter()
                .map(|r| {
                    // Small marks ("." and ",") sit low and are much shorter than digits.
                    if r.h * 2 < tallest {
                        return if r.h > r.w { ',' } else { '.' };
                    }
                    let s = shape(img, r);
                    let aspect = r.w as f32 / r.h as f32;
                    self.refs
                        .iter()
                        .filter(|(_, _, a)| (a - aspect).abs() < 0.35)
                        .map(|(ch, v, _)| (ch, v.iter().zip(&s).map(|(a, b)| a * b).sum::<f32>()))
                        .max_by(|a, b| a.1.total_cmp(&b.1))
                        .filter(|&(_, score)| score >= 0.6)
                        .map(|(ch, _)| *ch)
                        .unwrap_or('?')
                })
                .collect()
        }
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

    /// Speech-bubble / dialog "paper": warm cream or bubble yellow.
    fn is_paper([r, g, b]: [u8; 3]) -> bool {
        let (r, g, b) = (r as i32, g as i32, b as i32);
        let cream = r > 200 && g > 190 && b > 150 && r - b >= 12 && r - b < 70;
        let yellow = r > 200 && g > 180 && b < 170 && r - b >= 70;
        cream || yellow
    }
}
