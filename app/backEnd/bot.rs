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
use crate::screen::{self, Frame, Screen};
use crate::types::{BotStatus, PlayMode, Settings};
use crate::vision::{self, Bubble, BubbleKind, Button, Reading};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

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
            drop(screen);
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
