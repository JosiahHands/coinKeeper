//! Stats over time, and Auto.
//!
//! While the bot plays, the GUI hands [`History::tick`] the session's counters. Every
//! [`SAMPLE_SECS`] of play becomes a [`Sample`] (gold earned, customers served...), kept on disk
//! for the Stats tab's charts, in Manual and Auto alike.
//!
//! Auto ([`Tuning::Auto`]) tests one setting change at a time. A test plays the current value
//! ("A") and one step away ("B") in equal blocks, in the order A B B A B A A B, so a slow drift
//! in how busy the shop is lands on both alike. Then it compares the gold earned per hour of the
//! two with Welch's t-test: B is kept only when it earned more with p < [`SIGNIFICANCE`]
//! (one-sided), otherwise the setting goes back to A. Nothing Auto may change spends gems.

use crate::types::{AutoScope, BotStats, BuildMode, Settings, Tuning};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Seconds of play per [`Sample`].
pub const SAMPLE_SECS: u64 = 300;
/// Samples kept (about 70 days of play), and Auto changes listed.
const KEEP_SAMPLES: usize = 20_000;
const KEEP_CHANGES: usize = 500;
/// Seconds of a session before a test measures anything (the game opening, first screens).
pub const WARM_UP_SECS: u64 = 120;
/// Shortest block of a test, in seconds (a block is `auto_every_mins` / [`BLOCKS`]).
const MIN_BLOCK_SECS: u64 = 180;
/// Which value each block of a test plays: as many of each, in a balanced order.
const ORDER: [Arm; 8] = [
    Arm::A,
    Arm::B,
    Arm::B,
    Arm::A,
    Arm::B,
    Arm::A,
    Arm::A,
    Arm::B,
];
/// Blocks per test.
pub const BLOCKS: usize = ORDER.len();
/// A change is kept when the chance that it isn't really better is below this.
pub const SIGNIFICANCE: f64 = 0.05;
/// A change that was tested and turned down isn't tried again for this long (the shop changes
/// as it grows).
const RETRY_AFTER_SECS: u64 = 7 * 86_400;
/// A test whose B earns less than this share of A after two blocks each ends early.
const GIVE_UP_BELOW: f64 = 0.5;

/// The two values a test compares: the current one, and the change.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arm {
    A,
    B,
}

/// A setting Auto may change.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Knob {
    /// `surcharge_at_energy_pct`
    Surcharge,
    /// `discount_below_energy_pct`
    Discount,
    /// `click_delay_ms`
    ClickDelay,
    /// `use_market` (0 or 1)
    Market,
    /// `build_max_pct`: the most of its gold the bot spends on one build. Only while building
    /// is left to Auto ([`BuildMode::Auto`], whose score then picks what to build).
    BuildBudget,
}

impl Knob {
    pub const ALL: [Knob; 5] = [
        Knob::Surcharge,
        Knob::Discount,
        Knob::ClickDelay,
        Knob::Market,
        Knob::BuildBudget,
    ];

    /// May Auto change it, under `scope`?
    pub fn allowed(self, scope: &AutoScope) -> bool {
        match self {
            Knob::Surcharge | Knob::Discount => scope.selling,
            Knob::ClickDelay => scope.timing,
            Knob::Market => scope.market,
            Knob::BuildBudget => scope.building,
        }
    }

    pub fn get(self, s: &Settings) -> i64 {
        match self {
            Knob::Surcharge => s.surcharge_at_energy_pct.into(),
            Knob::Discount => s.discount_below_energy_pct.into(),
            Knob::ClickDelay => s.click_delay_ms as i64,
            Knob::Market => s.use_market.into(),
            Knob::BuildBudget => s.build_max_pct.into(),
        }
    }

    pub fn set(self, s: &mut Settings, v: i64) {
        let (_, lo, hi) = self.range();
        let v = v.clamp(lo, hi);
        match self {
            Knob::Surcharge => s.surcharge_at_energy_pct = v as u8,
            Knob::Discount => s.discount_below_energy_pct = v as u8,
            Knob::ClickDelay => s.click_delay_ms = v as u64,
            Knob::Market => s.use_market = v != 0,
            Knob::BuildBudget => s.build_max_pct = v as u8,
        }
    }

    /// One step, and the lowest and highest value Auto uses.
    fn range(self) -> (i64, i64, i64) {
        match self {
            Knob::Surcharge => (10, 0, 100),
            Knob::Discount => (5, 0, 60),
            Knob::ClickDelay => (40, 80, 400),
            Knob::Market => (1, 0, 1),
            Knob::BuildBudget => (5, 5, 30),
        }
    }

    /// What it's called in the GUI.
    pub fn name(self) -> &'static str {
        match self {
            Knob::Surcharge => "Surcharge from energy",
            Knob::Discount => "Discount below energy",
            Knob::ClickDelay => "Wait after each click",
            Knob::Market => "Visit the market",
            Knob::BuildBudget => "Most gold on one build",
        }
    }

    /// `v` as the GUI shows it.
    pub fn show(self, v: i64) -> String {
        match self {
            Knob::Surcharge | Knob::Discount if v == 0 => "never".into(),
            Knob::Surcharge | Knob::Discount => format!("{v}%"),
            Knob::ClickDelay => format!("{v} ms"),
            Knob::Market if v == 0 => "off".into(),
            Knob::Market => "on".into(),
            Knob::BuildBudget => format!("{v}% of gold"),
        }
    }
}

/// [`SAMPLE_SECS`] of play (or the end of a session): what got done in it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Sample {
    /// When it ended (seconds since 1970), and the seconds of play it covers.
    pub t: u64,
    pub secs: u64,
    pub gold: u64,
    pub customers: u32,
    pub surcharged: u32,
    pub discounted: u32,
    pub refused: u32,
    pub crafts: u32,
    pub trades: u32,
    pub quests: u32,
    pub buildings: u32,
    pub rewards: u32,
    pub clicks: u32,
    /// Auto was on.
    pub auto: bool,
}

impl Sample {
    /// What got done between two readings of one session's counters.
    fn between(a: &BotStats, b: &BotStats) -> Self {
        let d = |x: u32, y: u32| y.saturating_sub(x);
        Self {
            t: 0,
            secs: b.session_secs.saturating_sub(a.session_secs),
            gold: b.gold_earned.saturating_sub(a.gold_earned),
            customers: d(a.customers_served, b.customers_served),
            surcharged: d(a.surcharged, b.surcharged),
            discounted: d(a.discounted, b.discounted),
            refused: d(a.refused, b.refused),
            crafts: d(a.crafts_collected, b.crafts_collected),
            trades: d(a.trades_collected, b.trades_collected),
            quests: d(a.quests_collected, b.quests_collected),
            buildings: d(a.buildings_completed, b.buildings_completed),
            rewards: d(a.rewards_claimed, b.rewards_claimed),
            clicks: d(a.clicks, b.clicks),
            auto: false,
        }
    }
}

/// A number charted per hour of play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    Gold,
    Customers,
    Crafts,
}

impl Metric {
    fn of(self, s: &Sample) -> f64 {
        match self {
            Metric::Gold => s.gold as f64,
            Metric::Customers => s.customers.into(),
            Metric::Crafts => s.crafts.into(),
        }
    }
}

/// How a test of a change ended.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Still running.
    Testing,
    /// It earned more: kept.
    Kept,
    /// Not clearly better: put back.
    Reverted,
    /// Ended before the numbers were in (Auto turned off, the setting changed by hand...).
    Stopped,
}

/// One change Auto tested.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Change {
    /// When the test started (seconds since 1970).
    pub t: u64,
    pub knob: Knob,
    pub from: i64,
    pub to: i64,
    pub outcome: Outcome,
    /// Gold per hour with the change, against without (0.06 = 6% more).
    pub gain: Option<f64>,
    /// Welch's t-test: the chance the change isn't really better.
    pub p: Option<f64>,
    /// Why it ended, in a few words.
    pub note: String,
}

impl Change {
    /// "Surcharge from energy 40% → 30%".
    pub fn what(&self) -> String {
        format!(
            "{} {} → {}",
            self.knob.name(),
            self.knob.show(self.from),
            self.knob.show(self.to)
        )
    }

    /// "kept: +6% gold per hour (p 0.02)".
    pub fn result(&self) -> String {
        let word = match self.outcome {
            Outcome::Testing => "testing",
            Outcome::Kept => "kept",
            Outcome::Reverted => "put back",
            Outcome::Stopped => "stopped",
        };
        let mut s = word.to_string();
        if let Some(g) = self.gain {
            s += &format!(": {:+.0}% gold per hour", g * 100.0);
            if let Some(p) = self.p {
                s += &format!(" (p {p:.2})");
            }
        }
        if !self.note.is_empty() {
            s += &format!(", {}", self.note);
        }
        s
    }
}

/// A block of a test: which value it played, for how long, and the gold that came in.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Block {
    pub arm: Arm,
    pub secs: u64,
    pub gold: u64,
}

impl Block {
    fn per_hour(&self) -> f64 {
        self.gold as f64 * 3600.0 / self.secs.max(1) as f64
    }
}

/// The test running now.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Test {
    pub knob: Knob,
    /// The value before the test (A), and the change (B).
    pub base: i64,
    pub trial: i64,
    /// The value Auto last set. Anything else means the user changed it.
    pub set_to: i64,
    /// Finished blocks.
    pub blocks: Vec<Block>,
    /// The block being played: its value and the counters when it started.
    #[serde(skip)]
    running: Option<(Arm, BotStats)>,
}

impl Test {
    fn value(&self, arm: Arm) -> i64 {
        match arm {
            Arm::A => self.base,
            Arm::B => self.trial,
        }
    }

    fn rates(&self, arm: Arm) -> Vec<f64> {
        self.blocks
            .iter()
            .filter(|b| b.arm == arm)
            .map(Block::per_hour)
            .collect()
    }

    /// Once enough blocks are in: keep the change (true) or not, with the gain, the p-value
    /// and a note.
    fn verdict(&self) -> Option<(bool, Option<f64>, Option<f64>, &'static str)> {
        let (a, b) = (self.rates(Arm::A), self.rates(Arm::B));
        let (ma, mb) = (mean(&a), mean(&b));
        let gain = (ma > 0.0).then(|| (mb - ma) / ma);
        if a.len() >= 2 && b.len() >= 2 && mb < GIVE_UP_BELOW * ma {
            return Some((false, gain, None, "earned much less, stopped early"));
        }
        if a.len() < BLOCKS / 2 || b.len() < BLOCKS / 2 {
            return None;
        }
        if ma <= 0.0 && mb <= 0.0 {
            return Some((false, None, None, "no gold could be read"));
        }
        let p = welch(&a, &b).map(|(_, _, p)| p);
        let keep = mb > ma && p.is_some_and(|p| p < SIGNIFICANCE);
        Some((keep, gain, p, if keep { "" } else { "not clearly better" }))
    }
}

/// Everything recorded over time, and Auto's state. Saved as JSON next to the settings.
#[derive(Serialize, Deserialize, Default, Debug)]
#[serde(default)]
pub struct History {
    pub samples: Vec<Sample>,
    pub changes: Vec<Change>,
    pub test: Option<Test>,
    /// Where the next search for a change starts, and which way each setting goes next.
    next: usize,
    dirs: Vec<(Knob, i64)>,
    /// The counters when the current sample started (this session).
    #[serde(skip)]
    mark: Option<BotStats>,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl History {
    /// `history.json`, next to the settings file.
    pub fn path() -> PathBuf {
        Settings::path().with_file_name("history.json")
    }

    /// The saved history (empty if there is none yet or it can't be read).
    pub fn load() -> Self {
        Self::load_from(Self::path())
    }

    /// The history saved at `path`, saved back there as it grows.
    pub fn load_from(path: PathBuf) -> Self {
        let mut h: Self = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        h.path = Some(path);
        h
    }

    /// Write it out (best effort: stats never stop the bot). Written whole and then moved into
    /// place, so a crash never leaves half a file.
    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let Ok(text) = serde_json::to_string(self) else {
            return;
        };
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// At startup: a test the app closed in the middle of is put back to A (and resumes when
    /// the bot plays). True if `settings` changed.
    pub fn recover(&mut self, settings: &mut Settings) -> bool {
        let Some(t) = &mut self.test else {
            return false;
        };
        t.running = None;
        if t.knob.get(settings) == t.set_to && t.set_to != t.base {
            t.knob.set(settings, t.base);
            t.set_to = t.base;
            return true;
        }
        false
    }

    /// Call often while the bot runs (`now` in seconds since 1970, `stats` this session's
    /// counters, `playing` while it is actually playing, not launching or paused for the user).
    /// Records samples and runs Auto, which may change `settings`. True if it did.
    pub fn tick(&mut self, now: u64, stats: &BotStats, playing: bool, s: &mut Settings) -> bool {
        let before = s.clone();
        let mut save = self.sample(now, stats, s.tuning == Tuning::Auto, false);
        save |= self.tune(now, stats, playing, s);
        if save {
            self.save();
        }
        *s != before
    }

    /// The bot stopped: the last part of the session becomes a sample, and a test's setting
    /// goes back to A until the bot plays again. True if `settings` changed.
    pub fn end_session(&mut self, now: u64, stats: &BotStats, s: &mut Settings) -> bool {
        let mut changed = false;
        let mut save = self.sample(now, stats, s.tuning == Tuning::Auto, true);
        self.mark = None;
        if let Some(t) = &mut self.test {
            t.running = None;
            if t.knob.get(s) == t.set_to && t.set_to != t.base {
                t.knob.set(s, t.base);
                t.set_to = t.base;
                changed = true;
                save = true;
            }
        }
        if save {
            self.save();
        }
        changed
    }

    /// Close the current sample once it covers [`SAMPLE_SECS`] (or, with `flush`, 30 s).
    fn sample(&mut self, now: u64, stats: &BotStats, auto: bool, flush: bool) -> bool {
        let Some(mark) = &self.mark else {
            self.mark = Some(stats.clone());
            return false;
        };
        if stats.session_secs < mark.session_secs {
            // A new session: its counters start over.
            self.mark = Some(stats.clone());
            return false;
        }
        let mut s = Sample::between(mark, stats);
        if s.secs < SAMPLE_SECS && !(flush && s.secs >= 30) {
            return false;
        }
        s.t = now;
        s.auto = auto;
        self.samples.push(s);
        let extra = self.samples.len().saturating_sub(KEEP_SAMPLES);
        self.samples.drain(..extra);
        self.mark = Some(stats.clone());
        true
    }

    /// Auto's step. True if anything worth saving happened.
    fn tune(&mut self, now: u64, stats: &BotStats, playing: bool, s: &mut Settings) -> bool {
        if s.tuning != Tuning::Auto {
            return self.stop_test(s, "Auto was turned off");
        }
        if let Some(t) = &self.test {
            if t.knob.get(s) != t.set_to {
                // Changed by hand: the user's value stands.
                return self.stop_test(s, "changed by hand");
            }
            if !t.knob.allowed(&s.auto_scope) {
                return self.stop_test(s, "Auto may no longer change it");
            }
        }
        let warm = playing && stats.session_secs >= WARM_UP_SECS;
        let mut save = false;
        if self.test.is_none() {
            if !warm {
                return false;
            }
            let Some((knob, to)) = self.candidate(now, stats, s) else {
                return false;
            };
            let from = knob.get(s);
            self.changes.push(Change {
                t: now,
                knob,
                from,
                to,
                outcome: Outcome::Testing,
                gain: None,
                p: None,
                note: String::new(),
            });
            let extra = self.changes.len().saturating_sub(KEEP_CHANGES);
            self.changes.drain(..extra);
            self.test = Some(Test {
                knob,
                base: from,
                trial: to,
                set_to: from,
                blocks: Vec::new(),
                running: None,
            });
            save = true;
        }
        let block_secs = (u64::from(s.auto_every_mins) * 60 / BLOCKS as u64).max(MIN_BLOCK_SECS);
        let Some(t) = &mut self.test else {
            return save;
        };
        let running = t
            .running
            .as_ref()
            .map(|(arm, from)| (*arm, from.session_secs, from.gold_earned));
        if let Some((arm, from_secs, from_gold)) = running {
            if !playing || stats.session_secs < from_secs {
                // Paused, or a new session: this block doesn't count.
                t.running = None;
            } else {
                let secs = stats.session_secs - from_secs;
                if secs >= block_secs {
                    t.blocks.push(Block {
                        arm,
                        secs,
                        gold: stats.gold_earned.saturating_sub(from_gold),
                    });
                    t.running = None;
                    save = true;
                    if let Some(v) = t.verdict() {
                        self.finish(s, v);
                        return true;
                    }
                }
            }
        }
        if t.running.is_none() && warm {
            let arm = ORDER[t.blocks.len() % BLOCKS];
            let v = t.value(arm);
            t.knob.set(s, v);
            t.set_to = v;
            t.running = Some((arm, stats.clone()));
        }
        save
    }

    /// The test is over: keep the change or put it back.
    fn finish(
        &mut self,
        s: &mut Settings,
        (keep, gain, p, note): (bool, Option<f64>, Option<f64>, &str),
    ) {
        let Some(t) = self.test.take() else {
            return;
        };
        t.knob.set(s, if keep { t.trial } else { t.base });
        if !keep {
            // Next time, try the other way.
            let d = -self.dir(t.knob);
            self.set_dir(t.knob, d);
        }
        if let Some(c) = self.testing_change() {
            c.outcome = if keep {
                Outcome::Kept
            } else {
                Outcome::Reverted
            };
            c.gain = gain;
            c.p = p;
            c.note = note.into();
        }
    }

    /// End the running test early, its setting back to A unless the user changed it. True if
    /// there was one.
    fn stop_test(&mut self, s: &mut Settings, why: &str) -> bool {
        let Some(t) = self.test.take() else {
            return false;
        };
        if t.knob.get(s) == t.set_to {
            t.knob.set(s, t.base);
        }
        if let Some(c) = self.testing_change() {
            c.outcome = Outcome::Stopped;
            c.note = why.into();
        }
        self.save();
        true
    }

    fn testing_change(&mut self) -> Option<&mut Change> {
        self.changes
            .iter_mut()
            .rev()
            .find(|c| c.outcome == Outcome::Testing)
    }

    fn dir(&self, k: Knob) -> i64 {
        self.dirs
            .iter()
            .find(|(d, _)| *d == k)
            .map_or(-1, |&(_, v)| v)
    }

    fn set_dir(&mut self, k: Knob, v: i64) {
        match self.dirs.iter_mut().find(|(d, _)| *d == k) {
            Some(d) => d.1 = v,
            None => self.dirs.push((k, v)),
        }
    }

    /// The next change to test: settings in turn, each one step its way (the other way at
    /// the end of its range, or when that was turned down lately).
    fn candidate(&mut self, now: u64, stats: &BotStats, s: &Settings) -> Option<(Knob, i64)> {
        let knobs: Vec<Knob> = Knob::ALL
            .into_iter()
            .filter(|k| k.allowed(&s.auto_scope))
            // Visiting the market or not makes no difference before the shop is big enough.
            .filter(|k| *k != Knob::Market || stats.shop_level.is_some_and(|l| l >= s.market_level))
            // The building budget is Auto's only while building is left to it.
            .filter(|k| *k != Knob::BuildBudget || s.build_mode == BuildMode::Auto)
            .collect();
        for i in 0..knobs.len() {
            let k = knobs[(self.next + i) % knobs.len()];
            let (step, lo, hi) = k.range();
            let cur = k.get(s);
            for d in [self.dir(k), -self.dir(k)] {
                let to = (cur + d * step).clamp(lo, hi);
                if to == cur || self.turned_down(k, cur, to, now) {
                    continue;
                }
                self.set_dir(k, d);
                self.next = (self.next + i + 1) % knobs.len();
                return Some((k, to));
            }
        }
        None
    }

    fn turned_down(&self, k: Knob, from: i64, to: i64, now: u64) -> bool {
        self.changes.iter().any(|c| {
            c.knob == k
                && c.from == from
                && c.to == to
                && c.outcome == Outcome::Reverted
                && now.saturating_sub(c.t) < RETRY_AFTER_SECS
        })
    }

    /// One line on what Auto is doing, for the GUI.
    pub fn auto_status(&self, s: &Settings) -> String {
        if s.tuning != Tuning::Auto {
            return "Auto is off: the settings stay as you set them.".into();
        }
        match &self.test {
            Some(t) => format!(
                "Testing {} {} → {} ({} of {BLOCKS} blocks done)",
                t.knob.name().to_lowercase(),
                t.knob.show(t.base),
                t.knob.show(t.trial),
                t.blocks.len()
            ),
            None => "Auto starts testing a few minutes after the bot starts playing.".into(),
        }
    }

    /// Samples that ended in `from..=to`.
    fn within(&self, from: u64, to: u64) -> impl Iterator<Item = &Sample> {
        self.samples.iter().filter(move |s| s.t > from && s.t <= to)
    }

    /// Seconds played in `from..=to`.
    pub fn played_secs(&self, from: u64, to: u64) -> u64 {
        self.within(from, to).map(|s| s.secs).sum()
    }

    /// `m` per hour of play in `from..=to`, if there was any play.
    pub fn rate(&self, m: Metric, from: u64, to: u64) -> Option<f64> {
        let (sum, secs) = self
            .within(from, to)
            .fold((0.0, 0u64), |(v, t), s| (v + m.of(s), t + s.secs));
        (secs > 0).then(|| sum * 3600.0 / secs as f64)
    }

    /// `m` per hour of play in each `bucket` seconds of `from..to` that had play: (bucket
    /// start, rate).
    pub fn series(&self, m: Metric, from: u64, to: u64, bucket: u64) -> Vec<(u64, f64)> {
        let bucket = bucket.max(1);
        let mut out: Vec<(u64, f64, u64)> = Vec::new();
        for s in self.within(from, to) {
            let mid = s.t.saturating_sub(s.secs / 2).max(from);
            let start = from + (mid - from) / bucket * bucket;
            match out.last_mut() {
                Some(last) if last.0 == start => {
                    last.1 += m.of(s);
                    last.2 += s.secs;
                }
                _ => out.push((start, m.of(s), s.secs)),
            }
        }
        out.into_iter()
            .filter(|b| b.2 > 0)
            .map(|(t, v, secs)| (t, v * 3600.0 / secs as f64))
            .collect()
    }
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

/// Welch's t-test of "b is bigger than a": the t statistic, its degrees of freedom, and the
/// one-sided p-value (the chance of a difference this big if b weren't really bigger). Needs at
/// least two values each.
pub fn welch(a: &[f64], b: &[f64]) -> Option<(f64, f64, f64)> {
    if a.len() < 2 || b.len() < 2 {
        return None;
    }
    let var = |v: &[f64]| {
        let m = mean(v);
        v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (v.len() - 1) as f64
    };
    let (ma, mb) = (mean(a), mean(b));
    let (sa, sb) = (var(a) / a.len() as f64, var(b) / b.len() as f64);
    let se2 = sa + sb;
    if se2 <= 0.0 {
        // No spread at all: the difference is certain, or there is none.
        return Some(if mb > ma {
            (f64::INFINITY, f64::INFINITY, 0.0)
        } else {
            (0.0, f64::INFINITY, 1.0)
        });
    }
    let t = (mb - ma) / se2.sqrt();
    let df = se2 * se2 / (sa * sa / (a.len() - 1) as f64 + sb * sb / (b.len() - 1) as f64);
    Some((t, df, t_above(t, df)))
}

/// P(T > t) for Student's t distribution with `df` degrees of freedom.
pub fn t_above(t: f64, df: f64) -> f64 {
    let tail = 0.5 * inc_beta(df / 2.0, 0.5, df / (df + t * t));
    if t >= 0.0 { tail } else { 1.0 - tail }
}

/// The regularized incomplete beta function I_x(a, b) (continued fraction, as in Numerical
/// Recipes).
fn inc_beta(a: f64, b: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let front =
        (ln_gamma(a + b) - ln_gamma(a) - ln_gamma(b) + a * x.ln() + b * (1.0 - x).ln()).exp();
    if x < (a + 1.0) / (a + b + 2.0) {
        front * beta_fraction(a, b, x) / a
    } else {
        1.0 - front * beta_fraction(b, a, 1.0 - x) / b
    }
}

fn beta_fraction(a: f64, b: f64, x: f64) -> f64 {
    const TINY: f64 = 1e-300;
    let nonzero = |v: f64| if v.abs() < TINY { TINY } else { v };
    let (qab, qap, qam) = (a + b, a + 1.0, a - 1.0);
    let mut c = 1.0;
    let mut d = 1.0 / nonzero(1.0 - qab * x / qap);
    let mut h = d;
    for m in 1..300 {
        let m = f64::from(m);
        let m2 = 2.0 * m;
        let aa = m * (b - m) * x / ((qam + m2) * (a + m2));
        d = 1.0 / nonzero(1.0 + aa * d);
        c = nonzero(1.0 + aa / c);
        h *= d * c;
        let aa = -(a + m) * (qab + m) * x / ((a + m2) * (qap + m2));
        d = 1.0 / nonzero(1.0 + aa * d);
        c = nonzero(1.0 + aa / c);
        let step = d * c;
        h *= step;
        if (step - 1.0).abs() < 1e-14 {
            break;
        }
    }
    h
}

/// ln Γ(x) for x > 0 (Lanczos).
fn ln_gamma(x: f64) -> f64 {
    const G: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    if x < 0.5 {
        // Reflection: Γ(x)Γ(1-x) = π / sin(πx).
        return (std::f64::consts::PI / (std::f64::consts::PI * x).sin()).ln() - ln_gamma(1.0 - x);
    }
    let x = x - 1.0;
    let sum = G[1..]
        .iter()
        .enumerate()
        .fold(G[0], |acc, (i, g)| acc + g / (x + i as f64 + 1.0));
    let t = x + 7.5;
    0.5 * (2.0 * std::f64::consts::PI).ln() + (x + 0.5) * t.ln() - t + sum.ln()
}
