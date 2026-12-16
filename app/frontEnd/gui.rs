#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! The window: a dashboard (Start/Stop, status, session stats, live view, activity log), a
//! first-run checklist, a Stats tab (charts over time, Auto's changes), Basic and Advanced
//! settings tabs, the update bar and a global stop hotkey.
//! This is the app's entry point; the bot and its types live in the `coinkeeper` library.

use coinkeeper::bot::{self, Bot};
use coinkeeper::game::{self, GameInstall, screen};
use coinkeeper::stats::{self, History, Metric, Outcome};
use coinkeeper::types::{
    AUTO_EVERY_MINS, AutoScope, BotStats, BotStatus, BuildMode, BuildTask, Furniture,
    MARKUP_MAX_PCT, MARKUP_MIN_PCT, PlayMode, Preview, REQUEST_LAST_PCT, STOP_HOTKEYS, Settings,
    Tuning, UPGRADE_EVERY_HOURS,
};
use coinkeeper::update::{self, Release};
use eframe::egui::{
    self, Align, Align2, Color32, FontFamily, FontId, Layout, RichText, Sense, Stroke, StrokeKind,
    vec2,
};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Settings are written this long after the last change (so dragging a slider is one write).
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// How often to look for a new release while the app stays open.
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// How often the first-run checks (game installed/running, macOS permissions) are redone.
const RECHECK_EVERY: Duration = Duration::from_secs(4);
/// Font family name for the semibold UI face (see [`load_fonts`]).
const BOLD: &str = "bold";

/// Colours. Status colours are reserved for state and always come with a label.
mod theme {
    use eframe::egui::Color32;
    const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
        Color32::from_rgb(r, g, b)
    }
    pub const BG: Color32 = rgb(0x14, 0x16, 0x1b);
    pub const BAR: Color32 = rgb(0x0f, 0x11, 0x15);
    pub const CARD: Color32 = rgb(0x1c, 0x1f, 0x26);
    pub const TILE: Color32 = rgb(0x23, 0x27, 0x2f);
    pub const RAISED: Color32 = rgb(0x2a, 0x2e, 0x38);
    pub const HOVER: Color32 = rgb(0x33, 0x38, 0x44);
    pub const LINE: Color32 = rgb(0x2b, 0x30, 0x3a);
    pub const TEXT: Color32 = rgb(0xec, 0xee, 0xf2);
    pub const MUTED: Color32 = rgb(0x9a, 0xa1, 0xad);
    pub const GOLD: Color32 = rgb(0xf2, 0xb3, 0x3d);
    pub const GOLD_DIM: Color32 = rgb(0x6e, 0x53, 0x1d);
    pub const ON_GOLD: Color32 = rgb(0x1f, 0x17, 0x05);
    pub const STOP: Color32 = rgb(0xc8, 0x3a, 0x3b);
    pub const GOOD: Color32 = rgb(0x0a, 0xac, 0x23);
    pub const INFO: Color32 = rgb(0x33, 0x8c, 0xed);
    pub const WARN: Color32 = rgb(0xfb, 0xb3, 0x15);
    pub const BAD: Color32 = rgb(0xdc, 0x3c, 0x3d);
    /// Live-view box colours, picked per label so each kind of thing keeps its colour.
    pub const BOXES: [Color32; 8] = [
        rgb(0x33, 0x8c, 0xed),
        rgb(0xe7, 0x66, 0x24),
        rgb(0x00, 0xa8, 0x88),
        rgb(0xd2, 0x8e, 0x05),
        rgb(0xe2, 0x4d, 0x8b),
        rgb(0x0a, 0xac, 0x23),
        rgb(0x98, 0x87, 0xef),
        rgb(0xeb, 0x62, 0x63),
    ];
}

fn run(settings: Settings) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("coinKeeper")
            .with_icon(app_icon())
            .with_inner_size([1060.0, 760.0])
            .with_min_inner_size([560.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        "coinKeeper",
        options,
        Box::new(move |cc| {
            apply_theme(&cc.egui_ctx);
            ignore_raw_mouse();
            Ok(Box::new(App::new(&cc.egui_ctx, settings)))
        }),
    )
}

/// Turn off raw mouse input for this app. winit asks Windows for it while the window has focus,
/// and eframe repaints for every raw mouse move wherever the cursor is, so moving the mouse
/// anywhere (as Background mode invites) repainted the whole dashboard at full rate, and the
/// live view raced and stalled with it. Nothing here uses raw motion; the window's own mouse
/// messages (hover, clicks, scrolling) are unaffected. winit registers raw input only when its
/// event loop starts, so this sticks.
#[cfg(windows)]
fn ignore_raw_mouse() {
    use windows::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_REMOVE, RegisterRawInputDevices};
    let mouse = RAWINPUTDEVICE {
        usUsagePage: 0x01, // generic desktop
        usUsage: 0x02,     // mouse
        dwFlags: RIDEV_REMOVE,
        hwndTarget: Default::default(),
    };
    // SAFETY: one valid entry of the stated size; removing needs no window.
    let _ = unsafe { RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32) };
}

#[cfg(not(windows))]
fn ignore_raw_mouse() {}

/// Whether the bot is (still) working, i.e. the main button should read "Stop".
fn is_active(status: &BotStatus) -> bool {
    matches!(
        status,
        BotStatus::LaunchingGame | BotStatus::Running(_) | BotStatus::PausedForUser
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Dashboard,
    Stats,
    Basic,
    Advanced,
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

/// The last frame the bot showed us, uploaded to the GPU.
struct LiveView {
    frame_id: u64,
    /// When this picture went up, to pace the next one (see [`LIVE_FRAME_GAP`]).
    shown: Instant,
    texture: egui::TextureHandle,
    size: [u32; 2],
    boxes: Vec<(String, [u32; 4])>,
}

/// The live view puts up a new picture at most this often (25 a second; the bot sends 20, see
/// `bot::PREVIEW_EVERY`, so each one shows as it comes), in a repaint the bot asks for when it
/// has one: a pace that doesn't depend on mouse movement or the status tick, and no repaint
/// while nothing comes.
const LIVE_FRAME_GAP: Duration = Duration::from_millis(40);

/// For [`Bot::on_preview`]: repaint for a new picture, at once. Called on the bot thread for
/// each one (see `poll_bot` for the pacing).
fn live_view_waker(ctx: &egui::Context) -> impl Fn() + Send + 'static {
    let ctx = ctx.clone();
    move || ctx.request_repaint()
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

/// The system-wide stop hotkey. It is only registered while the bot plays.
struct StopKey {
    manager: Result<GlobalHotKeyManager, String>,
    held: Option<HotKey>,
    /// The combination last asked for (registered or failed), so a failure isn't retried every frame.
    wanted: Option<String>,
    error: Option<String>,
    pressed: Arc<AtomicBool>,
}

impl StopKey {
    fn new(ctx: &egui::Context) -> Self {
        let pressed = Arc::new(AtomicBool::new(false));
        let (flag, ctx) = (pressed.clone(), ctx.clone());
        GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
            if e.state == HotKeyState::Pressed {
                flag.store(true, Ordering::Relaxed);
                ctx.request_repaint();
            }
        }));
        Self {
            manager: GlobalHotKeyManager::new()
                .map_err(|e| format!("The stop hotkey isn't available on this system ({e}).")),
            held: None,
            wanted: None,
            error: None,
            pressed,
        }
    }

    /// Hold `want` (or nothing). Cheap when nothing changed.
    fn sync(&mut self, want: Option<&str>) {
        if self.wanted.as_deref() == want {
            return;
        }
        self.wanted = want.map(str::to_owned);
        self.error = None;
        if let (Ok(m), Some(h)) = (&self.manager, self.held.take()) {
            let _ = m.unregister(h);
        }
        let Some(want) = want else { return };
        let manager = match &self.manager {
            Ok(m) => m,
            Err(e) => {
                self.error = Some(e.clone());
                return;
            }
        };
        match want.parse::<HotKey>() {
            Ok(h) => match manager.register(h) {
                Ok(()) => self.held = Some(h),
                Err(_) => {
                    self.error = Some(format!(
                        "{want} is already used by another app, so it can't stop the bot. \
                         Pick another key under Basic > Stop hotkey."
                    ))
                }
            },
            Err(e) => self.error = Some(format!("Stop hotkey \"{want}\" isn't valid ({e}).")),
        }
        // Drop presses that arrived for the previous key.
        self.pressed.store(false, Ordering::Relaxed);
    }

    fn take_press(&self) -> bool {
        self.pressed.swap(false, Ordering::Relaxed)
    }
}

struct App {
    settings: Settings,
    /// What is on disk; differs from `settings` while a save is pending.
    saved: Settings,
    dirty_since: Option<Instant>,
    save_error: Option<String>,
    tab: Tab,
    /// `screen::background_supported()`, asked once at startup.
    background: Result<(), String>,
    /// How Background mode clicks here (seamless or a brief focus hop), asked at startup.
    background_style: screen::BackgroundStyle,
    /// The running bot; it plays by `settings` as they are edited (see `update`).
    bot: Option<Bot>,
    /// A bot being stopped on a helper thread (stopping joins its thread, which may take a moment).
    stopping: Option<JoinHandle<()>>,
    /// The latest session's numbers, log and picture; kept after Stop so the summary stays up.
    stats: BotStats,
    log: Vec<String>,
    live: Option<LiveView>,
    show_boxes: bool,
    /// When this session started, and how long it ran once it ended.
    session: Option<(Instant, Option<Duration>)>,
    /// One-line note under the status, e.g. "Stopped with Ctrl+Shift+X."
    notice: Option<String>,
    checks: Checks,
    stop_key: StopKey,
    use_local_game: bool,
    game_path_text: String,
    update: Arc<Mutex<UpdateState>>,
    last_update_check: Instant,
    relaunch_on_exit: bool,
    /// Stats over time and Auto (see `coinkeeper::stats`), fed while the bot runs.
    history: History,
    /// The Stats tab's time range.
    range: Range,
    /// The "What's new" window (the available update's notes) is open.
    show_notes: bool,
}

/// Time ranges on the Stats tab: label, length (0 = all), and chart bucket size, in seconds.
#[derive(Clone, Copy, PartialEq)]
enum Range {
    Day,
    Week,
    Month,
    All,
}

impl Range {
    const ALL: [Range; 4] = [Range::Day, Range::Week, Range::Month, Range::All];

    fn label(self) -> &'static str {
        match self {
            Range::Day => "24 hours",
            Range::Week => "7 days",
            Range::Month => "30 days",
            Range::All => "All",
        }
    }

    /// Seconds covered (`None` = everything) and seconds per chart point.
    fn span(self) -> (Option<u64>, u64) {
        match self {
            Range::Day => (Some(86_400), 1_800),
            Range::Week => (Some(7 * 86_400), 4 * 3_600),
            Range::Month => (Some(30 * 86_400), 86_400),
            Range::All => (None, 86_400),
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl App {
    fn new(ctx: &egui::Context, mut settings: Settings) -> Self {
        let saved = settings.clone();
        let background = screen::background_supported();
        let background_style = screen::background_style();
        if background.is_err() && settings.mode == PlayMode::Background {
            settings.mode = PlayMode::Idle;
        }
        // "" is "Off", a choice of its own; anything else must be a key we offer.
        if !settings.stop_hotkey.is_empty()
            && !STOP_HOTKEYS.contains(&settings.stop_hotkey.as_str())
        {
            settings.stop_hotkey = Settings::default().stop_hotkey;
        }
        if !AUTO_EVERY_MINS.contains(&settings.auto_every_mins) {
            settings.auto_every_mins = Settings::default().auto_every_mins;
        }
        if !UPGRADE_EVERY_HOURS.contains(&settings.upgrade_every_hours) {
            settings.upgrade_every_hours = Settings::default().upgrade_every_hours;
        }
        // A test Auto was in the middle of when the app closed: back to the setting before it.
        let mut history = History::load();
        history.recover(&mut settings);
        let app = Self {
            history,
            range: Range::Day,
            show_notes: false,
            use_local_game: settings.game_path.is_some(),
            game_path_text: settings
                .game_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            checks: Checks::run(&settings),
            stop_key: StopKey::new(ctx),
            settings,
            saved,
            dirty_since: None,
            save_error: None,
            tab: Tab::Dashboard,
            background,
            background_style,
            bot: None,
            stopping: None,
            stats: BotStats::default(),
            log: Vec::new(),
            live: None,
            show_boxes: true,
            session: None,
            notice: None,
            update: Arc::new(Mutex::new(UpdateState::Idle)),
            last_update_check: Instant::now(),
            relaunch_on_exit: false,
        };
        app.check_for_update(ctx);
        app
    }

    // ---- bot ----

    fn status(&self) -> BotStatus {
        self.bot.as_ref().map(Bot::status).unwrap_or_default()
    }

    fn start_bot(&mut self, ctx: &egui::Context) {
        self.stop_bot(ctx);
        self.save();
        self.stats = BotStats::default();
        self.log.clear();
        self.live = None;
        self.notice = None;
        self.session = Some((Instant::now(), None));
        let bot = Bot::start(self.settings.clone());
        bot.on_preview(live_view_waker(ctx));
        self.bot = Some(bot);
    }

    fn stop_bot(&mut self, ctx: &egui::Context) {
        if let Some(bot) = self.bot.take() {
            // Keep the session's last numbers on screen.
            self.stats = bot.stats();
            self.log = bot.log();
            self.end_session();
            self.history
                .end_session(unix_now(), &self.stats, &mut self.settings);
            let ctx = ctx.clone();
            self.stopping = Some(std::thread::spawn(move || {
                bot.stop();
                ctx.request_repaint();
            }));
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
    fn poll_bot(&mut self, ctx: &egui::Context) {
        let Some(bot) = &self.bot else { return };
        self.stats = bot.stats();
        self.log = bot.log();
        let preview = bot.preview();
        let status = bot.status();
        let now = unix_now();
        if is_active(&status) {
            // Stats over time, and Auto's next step (which may change a setting; the bot gets
            // it below, like any edit).
            let playing = matches!(status, BotStatus::Running(_));
            self.history
                .tick(now, &self.stats, playing, &mut self.settings);
        } else {
            self.end_session();
            self.history
                .end_session(now, &self.stats, &mut self.settings);
        }
        let Some(p) = preview else { return };
        if ctx.input(|i| i.viewport().minimized == Some(true)) {
            // Nobody sees it: no upload (the newest picture goes up once the window is back).
            return;
        }
        let since = match &self.live {
            Some(live) if live.frame_id == p.frame_id => return,
            Some(live) => live.shown.elapsed(),
            None => LIVE_FRAME_GAP,
        };
        if since < LIVE_FRAME_GAP {
            // Something else repainted early (input, the status tick): keep the steady pace and
            // put this picture up when its turn comes.
            ctx.request_repaint_after(LIVE_FRAME_GAP - since);
        } else {
            self.show_preview(ctx, &p);
        }
    }

    /// Upload `p` (one picture and the boxes found in it) as the live view.
    fn show_preview(&mut self, ctx: &egui::Context, p: &Preview) {
        let (w, h) = (p.width as usize, p.height as usize);
        if w == 0 || h == 0 || p.rgba.len() != w * h * 4 {
            return;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &p.rgba);
        let options = egui::TextureOptions::LINEAR;
        match &mut self.live {
            Some(live) => {
                live.texture.set(image, options);
                live.frame_id = p.frame_id;
                live.shown = Instant::now();
                live.size = [p.width, p.height];
                live.boxes.clone_from(&p.boxes);
            }
            None => {
                self.live = Some(LiveView {
                    frame_id: p.frame_id,
                    shown: Instant::now(),
                    texture: ctx.load_texture("live-view", image, options),
                    size: [p.width, p.height],
                    boxes: p.boxes.clone(),
                })
            }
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

    fn save_if_changed(&mut self, ctx: &egui::Context) {
        if self.settings == self.saved {
            self.dirty_since = None;
            return;
        }
        let since = *self.dirty_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= SAVE_DELAY {
            self.save();
        } else {
            ctx.request_repaint_after(SAVE_DELAY);
        }
    }

    // ---- updates ----

    fn update_state(&self) -> UpdateState {
        self.update.lock().unwrap().clone()
    }

    fn check_for_update(&self, ctx: &egui::Context) {
        *self.update.lock().unwrap() = UpdateState::Checking;
        let (state, ctx) = (self.update.clone(), ctx.clone());
        std::thread::spawn(move || {
            let next = match update::check() {
                Ok(Some(release)) => UpdateState::Available(release),
                Ok(None) => UpdateState::UpToDate,
                Err(e) => UpdateState::Failed(e),
            };
            *state.lock().unwrap() = next;
            ctx.request_repaint();
        });
    }

    fn install_update(&self, ctx: &egui::Context, release: Release, auto: bool) {
        *self.update.lock().unwrap() = UpdateState::Installing(release.version.clone());
        let (state, ctx) = (self.update.clone(), ctx.clone());
        std::thread::spawn(move || {
            let next = match update::install(&release) {
                Ok(()) => UpdateState::Installed(release.version, auto),
                Err(e) => UpdateState::Failed(e),
            };
            *state.lock().unwrap() = next;
            ctx.request_repaint();
        });
    }

    fn restart(&mut self, ctx: &egui::Context) {
        self.relaunch_on_exit = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Background work each frame: periodic checks and auto-update.
    fn drive_updates(&mut self, ctx: &egui::Context) {
        let state = self.update_state();
        if matches!(state, UpdateState::UpToDate | UpdateState::Failed(_))
            && self.last_update_check.elapsed() >= UPDATE_CHECK_EVERY
        {
            self.last_update_check = Instant::now();
            self.check_for_update(ctx);
        }
        if !self.settings.auto_update {
            return;
        }
        match state {
            UpdateState::Available(release) if release.download_url.is_some() => {
                self.install_update(ctx, release, true)
            }
            // Restart into the new version, but never in the middle of a game session.
            UpdateState::Installed(_, true)
                if !is_active(&self.status()) && self.stopping.is_none() =>
            {
                self.restart(ctx)
            }
            _ => {}
        }
    }

    fn on_close(&mut self) {
        self.stop_key.sync(None);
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

    // ---- top and bottom bars ----

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
            paint_coin(ui.painter(), rect.center(), 14.0);
            ui.add_space(2.0);
            ui.label(bold("coinKeeper", 20.0).color(theme::TEXT));
            ui.add_space(18.0);
            egui::Frame::new()
                .fill(theme::BAR)
                .corner_radius(10)
                .inner_margin(3)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (tab, label) in [
                        (Tab::Dashboard, "Dashboard"),
                        (Tab::Stats, "Stats"),
                        (Tab::Basic, "Basic"),
                        (Tab::Advanced, "Advanced"),
                    ] {
                        tab_button(ui, &mut self.tab, tab, label);
                    }
                });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.tab != Tab::Dashboard {
                    let (color, title, _) = self.status_look();
                    if ui
                        .add(
                            egui::Label::new(RichText::new(title).color(theme::TEXT))
                                .sense(Sense::click()),
                        )
                        .on_hover_text("Open the dashboard")
                        .clicked()
                    {
                        self.tab = Tab::Dashboard;
                    }
                    status_dot(ui, color, 5.0);
                }
            });
        });
    }

    /// "What's new": the available update's release notes, with Install and the release page.
    fn notes_window(&mut self, ctx: &egui::Context) {
        let UpdateState::Available(release) = self.update_state() else {
            return;
        };
        if !self.show_notes {
            return;
        }
        let mut open = true;
        let mut install = false;
        egui::Window::new(format!("What's new in v{}", release.version))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        let notes = update::release_notes(&release.notes);
                        if notes.is_empty() {
                            ui.label(muted("This release came without notes."));
                        }
                        for note in notes {
                            match note {
                                update::Note::Heading(t) => {
                                    ui.add_space(4.0);
                                    ui.label(bold(t, 15.0).color(theme::TEXT));
                                }
                                update::Note::Bullet(t) => {
                                    ui.horizontal_top(|ui| {
                                        ui.label(RichText::new("•").color(theme::GOLD));
                                        ui.add(
                                            egui::Label::new(RichText::new(t).color(theme::TEXT))
                                                .wrap(),
                                        );
                                    });
                                }
                                update::Note::Text(t) => {
                                    ui.add(egui::Label::new(muted(t)).wrap());
                                }
                            }
                        }
                    });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if release.download_url.is_some()
                        && gold_button(ui, "Install update", 28.0).clicked()
                    {
                        install = true;
                    }
                    ui.hyperlink_to("Open the release page", &release.page_url);
                });
            });
        if install {
            open = false;
            self.install_update(ctx, release, false);
        }
        self.show_notes = open;
    }

    fn update_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.label(muted(format!("v{}", update::CURRENT_VERSION)));
            ui.label(muted("·"));
            match self.update_state() {
                UpdateState::Idle => {
                    if ui.small_button("Check for updates").clicked() {
                        self.check_for_update(&ctx);
                    }
                }
                UpdateState::Checking => {
                    ui.spinner();
                    ui.label(muted("Checking for updates..."));
                }
                UpdateState::UpToDate => {
                    ui.label(RichText::new("✔").color(theme::GOOD));
                    ui.label(muted("Up to date"));
                    if ui.small_button("Check again").clicked() {
                        self.check_for_update(&ctx);
                    }
                }
                UpdateState::Available(release) => {
                    ui.label(bold(format!("v{} is out", release.version), 14.0).color(theme::GOLD));
                    if ui.link("What's new").clicked() {
                        self.show_notes = true;
                    }
                    if release.download_url.is_some() {
                        if gold_button(ui, "Install update", 26.0).clicked() {
                            self.install_update(&ctx, release, false);
                        }
                    } else {
                        ui.hyperlink_to("Download", &release.page_url);
                    }
                }
                UpdateState::Installing(v) => {
                    ui.spinner();
                    ui.label(format!("Installing v{v}..."));
                }
                UpdateState::Installed(v, _) => {
                    ui.label(format!("v{v} is installed."));
                    if gold_button(ui, "Restart now", 26.0).clicked() {
                        self.restart(&ctx);
                    }
                }
                UpdateState::Failed(e) => {
                    ui.label(RichText::new("Couldn't check for updates").color(theme::MUTED))
                        .on_hover_text(e);
                    ui.hyperlink_to("Releases", update::releases_page());
                    if ui.small_button("Retry").clicked() {
                        self.check_for_update(&ctx);
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.checkbox(
                    &mut self.settings.auto_update,
                    "Install updates automatically",
                )
                .on_hover_text(
                    "Off: you're told when an update is out and click to install it.\n\
                         On: updates install by themselves and the app restarts when the bot \
                         isn't playing.",
                );
            });
        });
        if let Some(e) = &self.save_error {
            ui.label(RichText::new(e).small().color(theme::BAD));
        }
    }

    // ---- dashboard ----

    /// Colour, title and detail line for the current state.
    fn status_look(&self) -> (Color32, String, String) {
        if self.stopping.is_some() {
            return (theme::MUTED, "Stopping...".into(), String::new());
        }
        let away = fmt_duration(self.settings.idle_after_secs);
        match self.status() {
            BotStatus::Stopped => (
                theme::MUTED,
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
                theme::INFO,
                "Starting Shop Titans".into(),
                "Opening the game and waiting for its window...".into(),
            ),
            BotStatus::Running(what) => (
                theme::GOOD,
                "Playing".into(),
                if what.is_empty() {
                    "Watching the shop.".into()
                } else {
                    what
                },
            ),
            BotStatus::PausedForUser => (
                theme::INFO,
                "Waiting for you to step away".into(),
                format!(
                    "You're using the PC, so the bot is holding off. It plays after {away} \
                     without mouse or keyboard input."
                ),
            ),
            BotStatus::GameNotFound(msg) => (theme::BAD, "Shop Titans not found".into(), msg),
            BotStatus::Error(e) => (theme::BAD, "Stopped by a problem".into(), e),
        }
    }

    fn dashboard(&mut self, ui: &mut egui::Ui) {
        if !self.settings.setup_done || !self.checks.all_ok() {
            self.setup_card(ui);
            ui.add_space(GAP);
        }
        let width = ui.available_width();
        if width >= 820.0 {
            let left = ((width - GAP) * 0.42).floor();
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                column(ui, left, |ui| {
                    self.control_card(ui);
                    ui.add_space(GAP);
                    self.stats_card(ui);
                });
                column(ui, ui.available_width(), |ui| {
                    self.live_card(ui);
                    ui.add_space(GAP);
                    self.log_card(ui);
                });
            });
        } else {
            self.control_card(ui);
            ui.add_space(GAP);
            self.stats_card(ui);
            ui.add_space(GAP);
            self.live_card(ui);
            ui.add_space(GAP);
            self.log_card(ui);
        }
    }

    fn control_card(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let status = self.status();
        let active = is_active(&status);
        let stopping = self.stopping.is_some();
        let (color, title, detail) = self.status_look();
        card(ui, |ui| {
            ui.horizontal(|ui| {
                if matches!(status, BotStatus::LaunchingGame) || stopping {
                    ui.add(egui::Spinner::new().size(14.0).color(color));
                } else {
                    status_dot(ui, color, 6.0);
                }
                ui.label(bold(&title, 22.0).color(theme::TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.session.is_some() {
                        ui.label(
                            RichText::new(fmt_clock(self.session_secs()))
                                .font(FontId::monospace(15.0))
                                .color(theme::MUTED),
                        )
                        .on_hover_text("How long this session has run");
                    }
                });
            });
            ui.add_space(2.0);
            ui.add(egui::Label::new(RichText::new(&detail).color(theme::MUTED)).wrap());
            // What only the player can fix in the game (the inventory full, a furniture upgrade
            // with no room), for as long as the bot sees it.
            if active {
                for todo in &self.stats.needs_player {
                    ui.add(egui::Label::new(RichText::new(todo).color(theme::WARN)).wrap());
                }
            }
            if let BotStatus::GameNotFound(_) = status
                && ui.link("Set where Shop Titans is installed").clicked()
            {
                self.tab = Tab::Advanced;
            }
            ui.add_space(10.0);

            let (label, fill, text) = if stopping {
                ("Stopping...", theme::RAISED, theme::MUTED)
            } else if active {
                ("■  Stop", theme::STOP, Color32::WHITE)
            } else {
                ("▶  Start", theme::GOLD, theme::ON_GOLD)
            };
            let button = egui::Button::new(bold(label, 20.0).color(text))
                .fill(fill)
                .stroke(Stroke::NONE)
                .corner_radius(12)
                .min_size(vec2(ui.available_width(), 54.0));
            if ui.add_enabled(!stopping, button).clicked() {
                if active {
                    self.stop_bot(&ctx);
                } else {
                    self.start_bot(&ctx);
                }
            }
            ui.add_space(8.0);

            if let Some(e) = &self.stop_key.error {
                ui.add(egui::Label::new(RichText::new(e).small().color(theme::WARN)).wrap());
            } else if !self.settings.stop_hotkey.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.label(muted("Stop from anywhere with").small());
                    key_cap(ui, &self.settings.stop_hotkey);
                });
            }
            if let Some(n) = &self.notice {
                hint(ui, n);
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                chip(
                    ui,
                    match self.settings.mode {
                        PlayMode::Idle => "Idle mode",
                        PlayMode::Background => "Background mode",
                    },
                );
                if self.settings.tuning == Tuning::Auto {
                    chip(ui, "Auto tuning");
                }
                if self.settings.surcharge_at_energy_pct > 0 {
                    chip(
                        ui,
                        &format!(
                            "Surcharge at {}% energy",
                            self.settings.surcharge_at_energy_pct
                        ),
                    );
                }
                if self.settings.use_market {
                    chip(
                        ui,
                        &format!("Market from level {}", self.settings.market_level),
                    );
                }
                if ui
                    .add(
                        egui::Label::new(RichText::new("Change").color(theme::GOLD).small())
                            .sense(Sense::click()),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.tab = Tab::Basic;
                }
            });
        });
    }

    fn stats_card(&mut self, ui: &mut egui::Ui) {
        let s = &self.stats;
        card(ui, |ui| {
            card_title(ui, "This session", None);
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
                ("Buildings done", compact(s.buildings_completed.into())),
                ("Quests started", compact(s.quests_started.into())),
                ("Quests collected", compact(s.quests_collected.into())),
                ("Rewards claimed", compact(s.rewards_claimed.into())),
                ("Market trips", compact(s.market_trips.into())),
                ("Furniture upgrades", compact(s.furniture_upgrades.into())),
                ("Shop expansions", compact(s.shop_expansions.into())),
                ("Gold on building", compact(s.build_gold_spent)),
            ];
            tile_grid(ui, &tiles);
            ui.add_space(10.0);
            card_title(ui, "In the game", Some("Read off the screen"));
            let hud = [
                ("Gold", s.gold.map(compact)),
                ("Gems", s.gems.map(compact)),
                ("Shop level", s.shop_level.map(|l| l.to_string())),
            ]
            .map(|(k, v)| (k, v.unwrap_or_else(|| "—".into())));
            tile_grid(ui, &hud);
            ui.add_space(10.0);
            energy_meter(ui, s.energy_pct);
            ui.add_space(8.0);
            let mut foot = format!("{} clicks", compact(s.clicks.into()));
            if s.crafts_started > 0 {
                foot += &format!(" · {} crafts started", s.crafts_started);
            }
            if s.fps > 0.0 {
                foot += &format!(" · {:.1} looks/s · {:.0} ms each", s.fps, s.frame_ms);
            }
            ui.label(muted(foot).small());
        });
    }

    fn live_card(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                card_title(ui, "Live view", Some("What the bot sees and recognizes"));
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if self.live.is_some() {
                        ui.checkbox(&mut self.show_boxes, "Boxes");
                    }
                });
            });
            let w = ui.available_width();
            match &self.live {
                Some(live) => {
                    let [pw, ph] = live.size.map(|v| v as f32);
                    let (rect, _) = ui.allocate_exact_size(vec2(w, w * ph / pw), Sense::hover());
                    let painter = ui.painter_at(rect);
                    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                    painter.image(live.texture.id(), rect, uv, Color32::WHITE);
                    if self.show_boxes {
                        let k = rect.width() / pw;
                        for (label, [x, y, bw, bh]) in &live.boxes {
                            let r = egui::Rect::from_min_size(
                                rect.min + vec2(*x as f32, *y as f32) * k,
                                vec2(*bw as f32, *bh as f32) * k,
                            );
                            let c = box_color(label);
                            painter.rect_stroke(r, 3, stroke(2.0, c), StrokeKind::Outside);
                            let font = FontId::proportional(11.0);
                            let galley =
                                painter.layout_no_wrap(label.clone(), font, Color32::WHITE);
                            let tag = egui::Rect::from_min_size(
                                egui::pos2(
                                    r.min.x - 2.0,
                                    (r.min.y - galley.size().y - 4.0).max(rect.min.y),
                                ),
                                galley.size() + vec2(8.0, 2.0),
                            );
                            painter.rect_filled(tag, 3, c);
                            painter.galley(tag.min + vec2(4.0, 1.0), galley, Color32::WHITE);
                        }
                    }
                    painter.rect_stroke(rect, 8, stroke(1.0, theme::LINE), StrokeKind::Inside);
                    ui.add_space(4.0);
                    ui.label(
                        muted(format!(
                            "{} thing{} recognized in the last look",
                            live.boxes.len(),
                            if live.boxes.len() == 1 { "" } else { "s" }
                        ))
                        .small(),
                    );
                }
                None => {
                    let (rect, _) = ui.allocate_exact_size(vec2(w, w * 9.0 / 16.0), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(rect, 8, theme::TILE);
                    paint_coin(p, rect.center() - vec2(0.0, 22.0), 18.0);
                    p.text(
                        rect.center() + vec2(0.0, 14.0),
                        Align2::CENTER_CENTER,
                        "The game shows up here while the bot plays.",
                        FontId::proportional(14.0),
                        theme::MUTED,
                    );
                }
            }
        });
    }

    fn log_card(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                card_title(
                    ui,
                    "Activity",
                    Some("What the bot did, newest at the bottom"),
                );
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if !self.log.is_empty() && ui.small_button("Copy").clicked() {
                        ui.ctx().copy_text(self.log.join("\n"));
                    }
                    if ui
                        .small_button("Open folder")
                        .on_hover_text(
                            "The full activity log (activity.log), with times, and pictures of \
                             screens the bot didn't recognize (screens)",
                        )
                        .clicked()
                    {
                        let dir = coinkeeper::bot::record_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        open_path(&dir);
                    }
                });
            });
            egui::Frame::new()
                .fill(theme::BAR)
                .corner_radius(8)
                .inner_margin(10)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("log")
                        .min_scrolled_height(200.0)
                        .max_height(200.0)
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if self.log.is_empty() {
                                ui.label(muted(
                                    "Nothing yet. Each thing the bot does is listed here.",
                                ));
                            }
                            for line in &self.log {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(line)
                                            .font(FontId::monospace(12.5))
                                            .color(theme::TEXT),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                });
        });
    }

    /// First-run checklist. Shown until dismissed, and again whenever a check fails.
    fn setup_card(&mut self, ui: &mut egui::Ui) {
        let first_run = !self.settings.setup_done;
        let mut recheck = false;
        card(ui, |ui| {
            card_title(
                ui,
                if first_run {
                    "Getting started"
                } else {
                    "Needs attention"
                },
                Some(if first_run {
                    "A quick check before your first run"
                } else {
                    "Fix this before pressing Start"
                }),
            );
            let c = &self.checks;
            match &c.game {
                Ok(install) if first_run => {
                    let where_ = match install {
                        GameInstall::Steam => "Installed through Steam".to_string(),
                        GameInstall::Local(p) => format!("Using your copy at {}", p.display()),
                    };
                    let running = if c.game_running {
                        "; it's running now"
                    } else {
                        ". coinKeeper opens it when you press Start"
                    };
                    check_row(
                        ui,
                        Check::Ok,
                        "Shop Titans found",
                        &format!("{where_}{running}."),
                    );
                }
                Ok(_) => {}
                Err(msg) => {
                    check_row(ui, Check::Bad, "Shop Titans not found", msg);
                    ui.horizontal(|ui| {
                        ui.add_space(ROW_INDENT);
                        if ui.button("Set game location").clicked() {
                            self.tab = Tab::Advanced;
                        }
                        if ui.button("Check again").clicked() {
                            recheck = true;
                        }
                    });
                }
            }
            if cfg!(target_os = "macos") {
                if !c.screen_recording || first_run {
                    let ok = c.screen_recording;
                    check_row(
                        ui,
                        if ok { Check::Ok } else { Check::Bad },
                        "Screen Recording",
                        if ok {
                            "Allowed, so coinKeeper can see the game."
                        } else {
                            "coinKeeper needs this to see the game. Allow it, then quit and \
                             reopen coinKeeper."
                        },
                    );
                    if !ok {
                        ui.horizontal(|ui| {
                            ui.add_space(ROW_INDENT);
                            if ui.button("Allow Screen Recording").clicked() {
                                mac::request_screen_recording();
                            }
                        });
                    }
                }
                if !c.accessibility || first_run {
                    let ok = c.accessibility;
                    check_row(
                        ui,
                        if ok { Check::Ok } else { Check::Bad },
                        "Accessibility",
                        if ok {
                            "Allowed, so coinKeeper can click in the game."
                        } else {
                            "coinKeeper needs this to click in the game. Turn coinKeeper on in \
                             the list."
                        },
                    );
                    if !ok {
                        ui.horizontal(|ui| {
                            ui.add_space(ROW_INDENT);
                            if ui.button("Open Accessibility settings").clicked() {
                                mac::open_accessibility_settings();
                            }
                        });
                    }
                }
            }
            if first_run {
                let away = fmt_duration(self.settings.idle_after_secs);
                check_row(
                    ui,
                    Check::Info,
                    "Plays while you're away",
                    &format!(
                        "Idle mode uses your mouse, so it waits until you've left the PC alone \
                         for {away}, and stops clicking the moment you come back. Playing while \
                         you use the PC isn't possible yet."
                    ),
                );
                if !self.settings.stop_hotkey.is_empty() {
                    check_row(
                        ui,
                        Check::Info,
                        &format!(
                            "Press {} to stop it from anywhere",
                            self.settings.stop_hotkey
                        ),
                        "Even while Shop Titans is in front. Change the key under Basic.",
                    );
                }
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Using a bot is against Shop Titans' terms of service and can get your \
                             account banned. Use it at your own risk.",
                        )
                        .small()
                        .color(theme::MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if gold_button(ui, "Got it", 32.0).clicked() {
                        self.settings.setup_done = true;
                    }
                    if ui.button("Basic settings").clicked() {
                        self.tab = Tab::Basic;
                    }
                });
            }
        });
        if recheck {
            self.checks = Checks::run(&self.settings);
        }
    }

    // ---- Basic tab ----

    fn basic_tab(&mut self, ui: &mut egui::Ui) {
        let background = self.background.clone();
        let style = self.background_style.describe();
        let auto_status = self.history.auto_status(&self.settings);
        let mut open_stats = false;
        let s = &mut self.settings;
        settings_column(ui, |ui| {
            page_title(
                ui,
                "Basic settings",
                "The few things most players want to set.",
            );

            card(ui, |ui| {
                card_title(ui, "Who sets these", None);
                ui.horizontal(|ui| {
                    let w = ((ui.available_width() - 10.0) / 2.0).max(150.0);
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if mode_option(
                        ui,
                        w,
                        s.tuning == Tuning::Manual,
                        true,
                        "Manual",
                        "The settings stay as you set them. The defaults already play well.",
                    ) {
                        s.tuning = Tuning::Manual;
                    }
                    if mode_option(
                        ui,
                        w,
                        s.tuning == Tuning::Auto,
                        true,
                        "Auto",
                        "Tries one small change at a time and keeps it only when the gold per \
                         hour proves it better twice in a row (Welch's t-test).",
                    ) {
                        s.tuning = Tuning::Auto;
                    }
                });
                ui.add_space(12.0);
                ui.add_enabled_ui(s.tuning == Tuning::Auto, |ui| {
                    setting_row(
                        ui,
                        "Correct at most every",
                        "How long each test of a change runs. Longer tests are surer.",
                        |ui| {
                            egui::ComboBox::from_id_salt("auto_every")
                                .selected_text(fmt_every(s.auto_every_mins))
                                .show_ui(ui, |ui| {
                                    for m in AUTO_EVERY_MINS {
                                        ui.selectable_value(
                                            &mut s.auto_every_mins,
                                            *m,
                                            fmt_every(*m),
                                        );
                                    }
                                });
                        },
                    );
                    setting_row(
                        ui,
                        "Auto may change",
                        "Full access lets it change everything below. It never spends gems.",
                        |ui| {
                            let mut full = s.auto_scope.is_full();
                            if ui.checkbox(&mut full, "Full access").changed() {
                                // Off clears every box, to tick just the ones wanted.
                                s.auto_scope = if full {
                                    AutoScope::FULL
                                } else {
                                    AutoScope {
                                        selling: false,
                                        market: false,
                                        timing: false,
                                        building: false,
                                    }
                                };
                            }
                        },
                    );
                    let scope = &mut s.auto_scope;
                    ui.indent("auto_scope", |ui| {
                        ui.checkbox(
                            &mut scope.selling,
                            "Selling: when to surcharge and discount",
                        );
                        ui.checkbox(
                            &mut scope.market,
                            "Market: whether to visit it, which requests to fill",
                        );
                        ui.checkbox(&mut scope.timing, "Timing: the wait after each click");
                        ui.checkbox(
                            &mut scope.building,
                            "Building: furniture and shop additions",
                        );
                    });
                });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(muted(&auto_status).small());
                    if ui.link(RichText::new("See the stats").small()).clicked() {
                        open_stats = true;
                    }
                });
            });
            ui.add_space(GAP);

            card(ui, |ui| {
                card_title(ui, "How it plays", None);
                ui.horizontal(|ui| {
                    let w = ((ui.available_width() - 10.0) / 2.0).max(150.0);
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if mode_option(
                        ui,
                        w,
                        s.mode == PlayMode::Idle,
                        true,
                        "Idle",
                        "Plays while you're away from the PC and pauses the moment you touch the \
                         mouse or keyboard.",
                    ) {
                        s.mode = PlayMode::Idle;
                    }
                    let reason = background
                        .as_ref()
                        .err()
                        .map(|r| r.trim_start_matches("Not available yet: "));
                    let resp = mode_option(
                        ui,
                        w,
                        s.mode == PlayMode::Background,
                        reason.is_none(),
                        "Background",
                        reason.unwrap_or(style),
                    );
                    if resp && reason.is_none() {
                        s.mode = PlayMode::Background;
                    }
                });
                ui.add_space(12.0);
                ui.add_enabled_ui(s.mode == PlayMode::Idle, |ui| {
                    setting_row(
                        ui,
                        "Start playing after you've been away for",
                        "How long the mouse and keyboard must be untouched before the bot takes over.",
                        |ui| {
                            ui.add(
                                egui::Slider::new(&mut s.idle_after_secs, 10..=1_800)
                                    .logarithmic(true)
                                    .custom_formatter(|v, _| fmt_duration(v as u64)),
                            );
                        },
                    );
                });
            });
            ui.add_space(GAP);

            card(ui, |ui| {
                card_title(ui, "Customers", None);
                setting_row(
                    ui,
                    "Surcharge when energy is at least",
                    &if s.surcharge_at_energy_pct == 0 {
                        "Never surcharge: always sell at the normal price.".to_string()
                    } else {
                        format!(
                            "Charge extra when energy is at least {}% of max.",
                            s.surcharge_at_energy_pct
                        )
                    },
                    |ui| {
                        ui.add(
                            egui::Slider::new(&mut s.surcharge_at_energy_pct, 0..=100)
                                .custom_formatter(|v, _| {
                                    if v == 0.0 {
                                        "Never".into()
                                    } else {
                                        format!("{v:.0}%")
                                    }
                                }),
                        );
                    },
                );
                setting_row(
                    ui,
                    "Discount when energy is below",
                    &if s.discount_below_energy_pct == 0 {
                        "Never discount.".to_string()
                    } else {
                        format!(
                            "Sell at a discount to refill energy when it's below {}% of max.",
                            s.discount_below_energy_pct
                        )
                    },
                    |ui| {
                        ui.add(
                            egui::Slider::new(&mut s.discount_below_energy_pct, 0..=100)
                                .custom_formatter(|v, _| {
                                    if v == 0.0 {
                                        "Never".into()
                                    } else {
                                        format!("{v:.0}%")
                                    }
                                }),
                        );
                    },
                );
            });
            ui.add_space(GAP);

            card(ui, |ui| {
                card_title(ui, "Market", None);
                setting_row(
                    ui,
                    "Visit the market",
                    "Once the shop is big enough, the bot also makes trips to the market.",
                    |ui| {
                        ui.checkbox(&mut s.use_market, "");
                    },
                );
                ui.add_enabled_ui(s.use_market, |ui| {
                    setting_row(
                        ui,
                        "Starting at shop level",
                        "The market isn't worth it (or unlocked) before this level.",
                        |ui| {
                            ui.add(
                                egui::DragValue::new(&mut s.market_level)
                                    .update_while_editing(false)
                                    .range(1..=100),
                            );
                        },
                    );
                    setting_row(
                        ui,
                        "Fill buyers' requests paying at least",
                        "Requests for items you have are filled for gold (never gems) only when \
                         they pay this much of the item's value. Auto may change it.",
                        |ui| {
                            ui.add(
                                egui::DragValue::new(&mut s.request_min_pct)
                                    .update_while_editing(false)
                                    .range(100..=1000)
                                    .suffix("% of value"),
                            );
                        },
                    );
                    setting_row(
                        ui,
                        "Keep at least",
                        "For customers: a request is filled, and an offer put up, only with this \
                         many of the item left after.",
                        |ui| {
                            ui.add(
                                egui::DragValue::new(&mut s.market_keep)
                                    .update_while_editing(false)
                                    .range(0..=1000)
                                    .suffix(" of each item"),
                            );
                        },
                    );
                    setting_row(
                        ui,
                        "Sell the last one to a generous buyer",
                        &format!(
                            "A request paying at least {}x the item's value may take what you keep \
                             for customers (they rarely pay that much).",
                            REQUEST_LAST_PCT / 100
                        ),
                        |ui| {
                            ui.checkbox(&mut s.request_sell_last, "");
                        },
                    );
                    setting_row(
                        ui,
                        "Price offers at",
                        "Every free trade slot gets the stack worth most, as many as one offer \
                         takes, for 12 hours, priced at this much of its base value (gold only; \
                         at most 3x). Auto may change it.",
                        |ui| {
                            ui.add(
                                egui::Slider::new(
                                    &mut s.market_markup_pct,
                                    MARKUP_MIN_PCT..=MARKUP_MAX_PCT,
                                )
                                .suffix("% of base value"),
                            );
                        },
                    );
                    setting_row(
                        ui,
                        "Only list offers worth at least",
                        "The whole offer, after the market's tax: a cheap stack would hold a trade \
                         slot for 12 hours for little. 0 = any.",
                        |ui| {
                            ui.add(
                                egui::DragValue::new(&mut s.market_min_listing)
                                    .update_while_editing(false)
                                    .speed(500)
                                    .range(0..=100_000_000)
                                    .suffix(" gold"),
                            );
                        },
                    );
                    setting_row(
                        ui,
                        "Buy trade slots costing up to",
                        "With gold only (never gems), within Building's spending limits below, \
                         and only while every slot is in use. 0 = never.",
                        |ui| {
                            ui.add(
                                egui::DragValue::new(&mut s.market_slot_max_price)
                                    .update_while_editing(false)
                                    .speed(10_000)
                                    .range(0..=1_000_000_000)
                                    .suffix(" gold"),
                            );
                        },
                    );
                });
            });
            ui.add_space(GAP);

            build_card(ui, s);
            ui.add_space(GAP);

            card(ui, |ui| {
                card_title(ui, "Stop hotkey", None);
                setting_row(
                    ui,
                    "Stop the bot from anywhere with",
                    "Works even while Shop Titans is in front. The key is only taken while the \
                     bot plays.",
                    |ui| {
                        let shown = if s.stop_hotkey.is_empty() {
                            "Off"
                        } else {
                            s.stop_hotkey.as_str()
                        };
                        egui::ComboBox::from_id_salt("stop_hotkey")
                            .selected_text(shown.to_string())
                            .show_ui(ui, |ui| {
                                for key in STOP_HOTKEYS {
                                    // Macs have no Pause key.
                                    if cfg!(target_os = "macos") && *key == "Pause" {
                                        continue;
                                    }
                                    ui.selectable_value(&mut s.stop_hotkey, key.to_string(), *key);
                                }
                                ui.selectable_value(&mut s.stop_hotkey, String::new(), "Off");
                            });
                    },
                );
            });
            ui.add_space(GAP);

            card(ui, |ui| {
                card_title(ui, "Defaults", None);
                ui.add(
                    egui::Label::new(muted(
                        "Put every play setting here and on the Advanced tab back to the tuned \
                         defaults. Kept: where the game is, Idle or Background, and Manual or \
                         Auto.",
                    ))
                    .wrap(),
                );
                ui.add_space(6.0);
                if ui.button("Reset to default").clicked() {
                    s.reset_to_default();
                }
            });
        });
        if open_stats {
            self.tab = Tab::Stats;
        }
    }

    // ---- Stats tab ----

    fn stats_tab(&mut self, ui: &mut egui::Ui) {
        let now = unix_now();
        let (span, bucket) = self.range.span();
        let first = self.history.samples.first().map_or(now, |s| s.t - s.secs);
        let from = span.map_or(first.saturating_sub(1), |d| now.saturating_sub(d));
        let h = &self.history;
        page_title(
            ui,
            "Stats",
            "How the shop does over time, in Manual and Auto alike: recorded every 5 minutes of \
             play.",
        );
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for r in Range::ALL {
                if ui.selectable_label(self.range == r, r.label()).clicked() {
                    self.range = r;
                }
            }
        });
        ui.add_space(GAP);

        let played = h.played_secs(from, now);
        if played == 0 {
            card(ui, |ui| {
                ui.add(
                    egui::Label::new(muted(
                        "No stats for this time yet. Press Start on the dashboard: the first \
                         point shows after 5 minutes of play.",
                    ))
                    .wrap(),
                );
            });
            return;
        }
        let rate = |m| {
            h.rate(m, from, now)
                .map_or("—".into(), |r| compact(r as u64))
        };
        // The same length of time just before, to compare with.
        let before = span.and_then(|d| h.rate(Metric::Gold, from.saturating_sub(d), from));
        let gold_now = h.rate(Metric::Gold, from, now);
        let trend = match (before, gold_now) {
            (Some(b), Some(n)) if b > 0.0 => format!(
                "{:+.0}% vs the {} before",
                (n / b - 1.0) * 100.0,
                self.range.label()
            ),
            _ => String::new(),
        };
        let tested: Vec<_> = h
            .changes
            .iter()
            .filter(|c| c.t > from && c.outcome != Outcome::Testing)
            .collect();
        let kept = tested.iter().filter(|c| c.outcome == Outcome::Kept).count();
        card(ui, |ui| {
            tile_grid(
                ui,
                &[
                    ("Gold per hour", rate(Metric::Gold)),
                    ("Customers per hour", rate(Metric::Customers)),
                    ("Crafts per hour", rate(Metric::Crafts)),
                    ("Market gold per hour", rate(Metric::MarketGold)),
                    ("Time played", fmt_duration(played)),
                    ("Auto changes kept", format!("{kept} of {}", tested.len())),
                ],
            );
            if !trend.is_empty() {
                ui.label(muted(trend).small());
            }
        });
        ui.add_space(GAP);

        // Auto's changes, marked on the charts: kept in green, put back in grey, testing in gold.
        let marks: Vec<(u64, Color32, String)> = h
            .changes
            .iter()
            .filter(|c| c.t > from)
            .map(|c| {
                let color = match c.outcome {
                    Outcome::Kept => theme::GOOD,
                    Outcome::Testing => theme::GOLD,
                    _ => theme::MUTED,
                };
                (c.t, color, format!("{}\n{}", c.what(), c.result()))
            })
            .collect();
        for (metric, title) in [
            (Metric::Gold, "Gold earned per hour"),
            (Metric::Customers, "Customers served per hour"),
            (
                Metric::MarketGold,
                "Market gold per hour (trades collected, requests filled)",
            ),
        ] {
            card(ui, |ui| {
                card_title(
                    ui,
                    title,
                    Some("Each point is the average over its time; lines mark Auto's changes"),
                );
                line_chart(
                    ui,
                    &h.series(metric, from, now, bucket),
                    (from, now),
                    &marks,
                );
            });
            ui.add_space(GAP);
        }

        card(ui, |ui| {
            card_title(
                ui,
                "Auto's changes",
                Some("Newest first. Kept only when the gold per hour was clearly better."),
            );
            let list: Vec<_> = h
                .changes
                .iter()
                .rev()
                .filter(|c| c.t > from)
                .take(50)
                .collect();
            if list.is_empty() {
                ui.label(muted(if self.settings.tuning == Tuning::Auto {
                    "None yet: Auto starts testing a few minutes after the bot starts playing."
                } else {
                    "None: Auto is off (turn it on in Basic settings)."
                }));
            }
            for c in list {
                ui.horizontal_wrapped(|ui| {
                    let color = match c.outcome {
                        Outcome::Kept => theme::GOOD,
                        Outcome::Testing => theme::GOLD,
                        _ => theme::MUTED,
                    };
                    status_dot(ui, color, 4.0);
                    ui.label(RichText::new(c.what()).color(theme::TEXT));
                    ui.label(
                        muted(format!("{} · {}", c.result(), ago(now.saturating_sub(c.t)))).small(),
                    );
                });
            }
            ui.add_space(4.0);
            ui.label(
                muted(format!(
                    "A round plays the old and new value in {} alternating blocks (the start of \
                     each isn't counted) and compares their gold per hour. A change wins a round \
                     when it earned more and the chance it isn't really better is under {:.0}%; \
                     it is kept after {} wins in a row, and tested the other way again after {} \
                     days.",
                    stats::BLOCKS,
                    stats::SIGNIFICANCE * 100.0,
                    stats::WINS_NEEDED,
                    stats::RETEST_AFTER_SECS / 86_400
                ))
                .small(),
            );
        });
    }

    // ---- Advanced tab ----

    fn advanced_tab(&mut self, ui: &mut egui::Ui) {
        settings_column(ui, |ui| {
            page_title(
                ui,
                "Advanced settings",
                "Fine-tuning. The defaults work for most players.",
            );

            card(ui, |ui| {
                card_title(ui, "Game location", None);
                ui.radio_value(
                    &mut self.use_local_game,
                    false,
                    "Steam (found automatically)",
                );
                ui.radio_value(&mut self.use_local_game, true, "A copy on this PC:");
                ui.add_enabled_ui(self.use_local_game, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.game_path_text)
                            .hint_text(game_exe_hint())
                            .desired_width(f32::INFINITY),
                    );
                });
                let path = self.game_path_text.trim();
                self.settings.game_path =
                    (self.use_local_game && !path.is_empty()).then(|| PathBuf::from(path));
                ui.add_space(4.0);
                let (icon, color, text) = match (&self.settings.game_path, &self.checks.game) {
                    (Some(p), _) if !p.exists() => {
                        ("✖", theme::BAD, "Nothing at that path.".to_string())
                    }
                    (_, Ok(GameInstall::Local(p))) => {
                        ("✔", theme::GOOD, format!("Found {}", p.display()))
                    }
                    (_, Ok(GameInstall::Steam)) => {
                        ("✔", theme::GOOD, "Found Shop Titans in Steam.".into())
                    }
                    (_, Err(_)) => ("✖", theme::BAD, "Shop Titans wasn't found.".into()),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(icon).color(color));
                    ui.label(muted(text).small());
                });
            });
            ui.add_space(GAP);

            let s = &mut self.settings;
            card(ui, |ui| {
                card_title(ui, "Timing", None);
                setting_row(
                    ui,
                    "Look at the screen every",
                    "How often the bot checks the game while waiting for something to happen. Lower reacts faster but uses more CPU.",
                    |ui| {
                        ui.add(
                            egui::DragValue::new(&mut s.tick_ms)
                                .update_while_editing(false)
                                .range(10..=100)
                                .speed(10)
                                .suffix(" ms"),
                        );
                    },
                );
                setting_row(
                    ui,
                    "Wait after each click",
                    "Gives the game time to react before the next look.",
                    |ui| {
                        ui.add(
                            egui::DragValue::new(&mut s.click_delay_ms)
                                .update_while_editing(false)
                                .range(0..=5_000)
                                .speed(5)
                                .suffix(" ms"),
                        );
                    },
                );
                setting_row(
                    ui,
                    "Random extra wait, up to",
                    "Added to each click so the timing isn't robotic.",
                    |ui| {
                        ui.add(
                            egui::DragValue::new(&mut s.click_jitter_ms)
                                .update_while_editing(false)
                                .range(0..=2_000)
                                .speed(5)
                                .suffix(" ms"),
                        );
                    },
                );
                setting_row(
                    ui,
                    "Give the game this long to open",
                    "After launching Shop Titans, wait this long for its window before giving up.",
                    |ui| {
                        ui.add(
                            egui::DragValue::new(&mut s.launch_timeout_secs)
                                .update_while_editing(false)
                                .range(15..=900)
                                .suffix(" s"),
                        );
                    },
                );
                setting_row(
                    ui,
                    "Restart the game if stuck for",
                    "If the screen doesn't change for this long, restart Shop Titans. It's also \
                     restarted when nothing gets done (no sale, craft, collect...) for 10 minutes, \
                     however much the bot clicks. 0 = never.",
                    |ui| {
                        ui.add(
                            egui::DragValue::new(&mut s.stuck_restart_secs)
                                .update_while_editing(false)
                                .range(0..=3_600)
                                .suffix(" s"),
                        );
                    },
                );
            });
            ui.add_space(GAP);

            card(ui, |ui| {
                card_title(ui, "Screen reading", None);
                setting_row(
                    ui,
                    "Frozen-screen tolerance",
                    "How much (0-255 per colour channel) a pixel may flicker while the game still \
                     counts as frozen, for \"Restart the game if stuck\". Raise it if animations \
                     stop the game from ever counting as stuck.",
                    |ui| {
                        ui.add(
                            egui::DragValue::new(&mut s.pixel_tolerance)
                                .update_while_editing(false)
                                .range(0..=128),
                        );
                    },
                );
            });
            ui.add_space(GAP);

            card(ui, |ui| {
                card_title(ui, "Settings file", None);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(Settings::path().display().to_string())
                            .font(FontId::monospace(12.0))
                            .color(theme::MUTED),
                    );
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Reset timing and screen reading").clicked() {
                        s.reset_advanced();
                    }
                    if ui.button("Open settings folder").clicked()
                        && let Some(dir) = Settings::path().parent()
                    {
                        let _ = std::fs::create_dir_all(dir);
                        open_path(dir);
                    }
                    if ui.button("Show getting started again").clicked() {
                        s.setup_done = false;
                        self.tab = Tab::Dashboard;
                    }
                });
            });
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.stopping.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(t) = self.stopping.take()
        {
            let _ = t.join();
        }
        self.poll_bot(ctx);
        let active = is_active(&self.status()) && self.stopping.is_none();

        // Stop hotkey: held only while playing.
        let want = (active && !self.settings.stop_hotkey.is_empty())
            .then(|| self.settings.stop_hotkey.clone());
        self.stop_key.sync(want.as_deref());
        if self.stop_key.take_press() && active {
            self.stop_bot(ctx);
            self.notice = Some(format!("Stopped with {}.", self.settings.stop_hotkey));
        }

        if self.checks.at.elapsed() >= RECHECK_EVERY || self.checks.path != self.settings.game_path
        {
            self.checks = Checks::run(&self.settings);
        }

        // Keep the clock and counters ticking while the bot runs (the live view repaints on its
        // own when a picture arrives); otherwise a slow tick for the checks.
        ctx.request_repaint_after(if self.bot.is_some() || self.stopping.is_some() {
            Duration::from_millis(500)
        } else {
            RECHECK_EVERY
        });

        egui::TopBottomPanel::top("top")
            .frame(
                egui::Frame::new()
                    .fill(theme::BAR)
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show_separator_line(false)
            .show(ctx, |ui| self.top_bar(ui));
        egui::TopBottomPanel::bottom("updates")
            .frame(
                egui::Frame::new()
                    .fill(theme::BAR)
                    .inner_margin(egui::Margin::symmetric(16, 8)),
            )
            .show_separator_line(false)
            .show(ctx, |ui| self.update_bar(ui));
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Keep content clear of the floating scroll bar.
                        ui.set_width(ui.available_width() - 12.0);
                        match self.tab {
                            Tab::Dashboard => self.dashboard(ui),
                            Tab::Stats => self.stats_tab(ui),
                            Tab::Basic => self.basic_tab(ui),
                            Tab::Advanced => self.advanced_tab(ui),
                        }
                    });
            });

        self.notes_window(ctx);

        // Every setting is live: the running bot plays by the edits from its next step on (the
        // stop hotkey is synced above, the update choice is the GUI's own).
        if let Some(bot) = &self.bot {
            bot.update_settings(&self.settings);
        }
        self.save_if_changed(ctx);
        self.drive_updates(ctx);
        if ctx.input(|i| i.viewport().close_requested()) {
            self.on_close();
        }
    }
}

// ---- look and feel ----

/// Space between cards.
const GAP: f32 = 12.0;
/// Left indent of a checklist row's text and buttons (past its icon).
const ROW_INDENT: f32 = 30.0;

fn apply_theme(ctx: &egui::Context) {
    load_fonts(ctx);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.all_styles_mut(|style| {
        use egui::{FontFamily::Proportional, TextStyle};
        style.text_styles = [
            (
                TextStyle::Heading,
                FontId::new(22.0, FontFamily::Name(BOLD.into())),
            ),
            (TextStyle::Body, FontId::new(14.5, Proportional)),
            (TextStyle::Button, FontId::new(14.5, Proportional)),
            (TextStyle::Small, FontId::new(12.5, Proportional)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        let sp = &mut style.spacing;
        sp.item_spacing = vec2(8.0, 7.0);
        sp.button_padding = vec2(12.0, 5.0);
        sp.interact_size = vec2(40.0, 28.0);
        sp.slider_width = 200.0;
        sp.combo_width = 160.0;

        let v = &mut style.visuals;
        *v = egui::Visuals::dark();
        v.panel_fill = theme::BG;
        v.window_fill = theme::CARD;
        v.window_stroke = stroke(1.0, theme::LINE);
        v.window_corner_radius = 12.into();
        v.menu_corner_radius = 10.into();
        v.extreme_bg_color = theme::BAR;
        v.faint_bg_color = theme::TILE;
        v.hyperlink_color = theme::GOLD;
        v.warn_fg_color = theme::WARN;
        v.error_fg_color = theme::BAD;
        v.selection.bg_fill = theme::GOLD_DIM;
        v.selection.stroke = stroke(1.5, theme::GOLD);
        v.slider_trailing_fill = true;
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = theme::CARD;
        w.noninteractive.bg_stroke = stroke(1.0, theme::LINE);
        w.noninteractive.fg_stroke = stroke(1.0, theme::TEXT);
        for (state, fill, border) in [
            (&mut w.inactive, theme::RAISED, stroke(1.0, theme::LINE)),
            (&mut w.hovered, theme::HOVER, stroke(1.0, theme::MUTED)),
            (&mut w.active, theme::HOVER, stroke(1.0, theme::GOLD)),
            (&mut w.open, theme::HOVER, stroke(1.0, theme::LINE)),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = border;
            state.fg_stroke = stroke(1.5, theme::TEXT);
            state.corner_radius = 4.into();
            state.expansion = 0.0;
        }
        w.noninteractive.corner_radius = 4.into();
    });
}

/// Use the OS's UI font (Segoe UI, Arial on macOS, Noto/DejaVu on Linux) with a semibold face
/// for headings; egui's built-in fonts stay as fallbacks for symbols.
fn load_fonts(ctx: &egui::Context) {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let candidates: Vec<(String, String)> = if cfg!(windows) {
        vec![(
            format!(r"{windir}\Fonts\segoeui.ttf"),
            format!(r"{windir}\Fonts\seguisb.ttf"),
        )]
    } else if cfg!(target_os = "macos") {
        vec![(
            "/System/Library/Fonts/Supplemental/Arial.ttf".into(),
            "/System/Library/Fonts/Supplemental/Arial Bold.ttf".into(),
        )]
    } else {
        [
            ("noto/NotoSans-Regular.ttf", "noto/NotoSans-SemiBold.ttf"),
            ("noto/NotoSans-Regular.ttf", "noto/NotoSans-Bold.ttf"),
            ("dejavu/DejaVuSans.ttf", "dejavu/DejaVuSans-Bold.ttf"),
            ("ubuntu/Ubuntu-R.ttf", "ubuntu/Ubuntu-M.ttf"),
        ]
        .iter()
        .map(|(r, b)| {
            (
                format!("/usr/share/fonts/truetype/{r}"),
                format!("/usr/share/fonts/truetype/{b}"),
            )
        })
        .collect()
    };
    let mut fonts = egui::FontDefinitions::default();
    let mut fallbacks = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut bold_family = fallbacks.clone();
    if let Some((regular, semibold)) = candidates
        .iter()
        .find_map(|(r, b)| Some((std::fs::read(r).ok()?, std::fs::read(b).ok()?)))
    {
        fonts
            .font_data
            .insert("ui".into(), Arc::new(egui::FontData::from_owned(regular)));
        fonts.font_data.insert(
            "ui-bold".into(),
            Arc::new(egui::FontData::from_owned(semibold)),
        );
        fallbacks.insert(0, "ui".into());
        bold_family.insert(0, "ui-bold".into());
        fonts.families.insert(FontFamily::Proportional, fallbacks);
    }
    fonts
        .families
        .insert(FontFamily::Name(BOLD.into()), bold_family);
    ctx.set_fonts(fonts);
}

fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text.into())
        .family(FontFamily::Name(BOLD.into()))
        .size(size)
}

fn stroke(width: f32, color: Color32) -> Stroke {
    Stroke::new(width, color)
}

fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).color(theme::MUTED)
}

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(muted(text).small()).wrap());
}

fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(stroke(1.0, theme::LINE))
        .corner_radius(14)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

fn card_title(ui: &mut egui::Ui, title: &str, subtitle: Option<&str>) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.label(bold(title, 16.0).color(theme::TEXT));
        if let Some(s) = subtitle {
            ui.label(muted(s).small());
        }
    });
    ui.add_space(8.0);
}

/// Basic tab: what the bot may build (furniture upgrades and shop expansions) and how it
/// decides. Gold only, whatever the mode.
fn build_card(ui: &mut egui::Ui, s: &mut Settings) {
    card(ui, |ui| {
        card_title(
            ui,
            "Building",
            Some("Furniture upgrades and shop expansions, paid in gold. Never gems."),
        );
        setting_row(
            ui,
            "Decide by",
            match s.build_mode {
                BuildMode::Off => "Build nothing.",
                BuildMode::Settings => "Upgrade and expand as set below.",
                BuildMode::List => "Only what's on your list below.",
                BuildMode::Auto => "Whatever scores best for its price (Auto tunes the budget).",
            },
            |ui| {
                egui::ComboBox::from_id_salt("build_mode")
                    .selected_text(s.build_mode.name())
                    .show_ui(ui, |ui| {
                        for m in BuildMode::ALL {
                            ui.selectable_value(&mut s.build_mode, m, m.name());
                        }
                    });
            },
        );
        if s.build_mode == BuildMode::Off {
            return;
        }
        setting_row(
            ui,
            "Spend at most",
            "Of the gold on hand, on any one upgrade or expansion.",
            |ui| {
                ui.add(egui::Slider::new(&mut s.build_max_pct, 1..=50).suffix("%"));
            },
        );
        setting_row(
            ui,
            "Always keep",
            "Never build below this much gold.",
            |ui| {
                ui.add(
                    egui::DragValue::new(&mut s.build_keep_gold)
                        .update_while_editing(false)
                        .speed(10_000)
                        .range(0..=1_000_000_000)
                        .suffix(" gold"),
                );
            },
        );
        match s.build_mode {
            BuildMode::Settings => {
                setting_row(ui, "Upgrade furniture", "One piece at a time.", |ui| {
                    ui.checkbox(&mut s.build_upgrades, "");
                });
                setting_row(
                    ui,
                    "Expand the shop",
                    "More room for furniture (takes most of a day).",
                    |ui| {
                        ui.checkbox(&mut s.build_expand, "");
                    },
                );
                ui.add_enabled_ui(s.build_upgrades, |ui| {
                    hint(ui, "Upgrade only these kinds (none ticked = every kind):");
                    ui.horizontal_wrapped(|ui| {
                        for k in Furniture::ALL {
                            let mut on = s.build_prefer.contains(&k);
                            if ui.checkbox(&mut on, k.name()).changed() {
                                s.build_prefer.retain(|&p| p != k);
                                if on {
                                    s.build_prefer.push(k);
                                }
                            }
                        }
                    });
                });
            }
            BuildMode::List => {
                hint(ui, "The bot builds only what's ticked here.");
                for t in BuildTask::all() {
                    let mut on = s.build_list.contains(&t);
                    if ui.checkbox(&mut on, t.name()).changed() {
                        s.build_list.retain(|&p| p != t);
                        if on {
                            s.build_list.push(t);
                        }
                    }
                }
            }
            BuildMode::Auto => {
                hint(
                    ui,
                    "Builds whatever scores best: displays first, then trunks and bins, the \
                     cheaper the better. With Auto on (and Building in its scope) it also tests \
                     how much gold one build may take, and keeps what earns more.",
                );
            }
            BuildMode::Off => {}
        }
        let upgrades = match s.build_mode {
            BuildMode::Settings => s.build_upgrades,
            _ => s.build_may_upgrade(),
        };
        ui.add_enabled_ui(upgrades, |ui| {
            setting_row(
                ui,
                "Look for upgrades every",
                "Finding furniture means tapping the shop floor, which can move the camera off \
                 the counter, so the bot looks only now and then.",
                |ui| {
                    egui::ComboBox::from_id_salt("upgrade_every")
                        .selected_text(fmt_every(s.upgrade_every_hours * 60))
                        .show_ui(ui, |ui| {
                            for h in UPGRADE_EVERY_HOURS {
                                ui.selectable_value(
                                    &mut s.upgrade_every_hours,
                                    *h,
                                    fmt_every(h * 60),
                                );
                            }
                        });
                },
            );
        });
    });
}

fn page_title(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.add_space(2.0);
    ui.label(bold(title, 24.0).color(theme::TEXT));
    ui.label(muted(subtitle));
    ui.add_space(GAP);
}

/// A fixed-width vertical column inside a horizontal layout.
fn column(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
        ui.set_width(width);
        add(ui);
    });
}

/// Settings pages: one centred column, so long lines stay readable on wide windows.
fn settings_column(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let width = ui.available_width().min(700.0);
    let pad = ((ui.available_width() - width) / 2.0).max(0.0);
    ui.horizontal_top(|ui| {
        ui.add_space(pad);
        column(ui, width, add);
    });
}

/// A label with a muted explanation on the left and its control on the right.
fn setting_row(ui: &mut egui::Ui, label: &str, help: &str, control: impl FnOnce(&mut egui::Ui)) {
    let width = ui.available_width();
    ui.horizontal(|ui| {
        let text_w = (width * 0.58).max(160.0);
        ui.allocate_ui_with_layout(vec2(text_w, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(text_w);
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add(egui::Label::new(RichText::new(label).color(theme::TEXT)).wrap());
            hint(ui, help);
        });
        ui.with_layout(Layout::right_to_left(Align::Center), control);
    });
    ui.add_space(6.0);
}

fn tab_button(ui: &mut egui::Ui, current: &mut Tab, tab: Tab, label: &str) {
    let selected = *current == tab;
    let text = if selected {
        bold(label, 14.5).color(theme::ON_GOLD)
    } else {
        RichText::new(label).size(14.5).color(theme::MUTED)
    };
    let button = egui::Button::new(text)
        .fill(if selected {
            theme::GOLD
        } else {
            Color32::TRANSPARENT
        })
        .stroke(Stroke::NONE)
        .corner_radius(8)
        .min_size(vec2(96.0, 30.0));
    if ui.add(button).clicked() {
        *current = tab;
    }
}

fn gold_button(ui: &mut egui::Ui, label: &str, height: f32) -> egui::Response {
    ui.add(
        egui::Button::new(bold(label, 14.5).color(theme::ON_GOLD))
            .fill(theme::GOLD)
            .stroke(Stroke::NONE)
            .corner_radius(8)
            .min_size(vec2(0.0, height)),
    )
}

/// A selectable card for a play mode. Returns true when clicked (and enabled).
fn mode_option(
    ui: &mut egui::Ui,
    width: f32,
    selected: bool,
    enabled: bool,
    title: &str,
    text: &str,
) -> bool {
    let border = if selected {
        stroke(1.5, theme::GOLD)
    } else {
        stroke(1.0, theme::LINE)
    };
    let resp = egui::Frame::new()
        .fill(if selected { theme::TILE } else { theme::CARD })
        .stroke(border)
        .corner_radius(10)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.vertical(|ui| {
                // Inner margin (2 x 12) plus the selected border.
                ui.set_width(width - 27.0);
                ui.set_min_height(86.0);
                if !enabled {
                    ui.disable();
                }
                ui.horizontal(|ui| {
                    let _ = ui.radio(selected, "");
                    ui.label(bold(title, 15.0).color(theme::TEXT));
                    if !enabled {
                        ui.label(muted("Not available yet").small());
                    }
                });
                ui.add(egui::Label::new(muted(text).small()).wrap());
            });
        })
        .response;
    let resp = ui.interact(resp.rect, resp.id.with("pick"), Sense::click());
    enabled
        && resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
}

fn status_dot(ui: &mut egui::Ui, color: Color32, radius: f32) {
    let (rect, _) =
        ui.allocate_exact_size(vec2(radius * 2.0 + 6.0, radius * 2.0 + 6.0), Sense::hover());
    let p = ui.painter();
    p.circle_filled(rect.center(), radius + 3.0, color.gamma_multiply(0.25));
    p.circle_filled(rect.center(), radius, color);
}

fn chip(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new()
        .fill(theme::TILE)
        .corner_radius(20)
        .inner_margin(egui::Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.add(egui::Label::new(muted(text).small()).extend())
        });
}

fn key_cap(ui: &mut egui::Ui, keys: &str) {
    egui::Frame::new()
        .fill(theme::RAISED)
        .stroke(stroke(1.0, theme::LINE))
        .corner_radius(5)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(
                RichText::new(keys)
                    .font(FontId::monospace(11.5))
                    .color(theme::TEXT),
            )
        });
}

/// Rows of equal-width stat tiles.
fn tile_grid(ui: &mut egui::Ui, tiles: &[(&str, String)]) {
    let gap = 8.0;
    let cols = if ui.available_width() < 300.0 { 2 } else { 3 };
    let w = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
    for row in tiles.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (label, value) in row {
                egui::Frame::new()
                    .fill(theme::TILE)
                    .corner_radius(10)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.set_width(w - 24.0);
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(egui::Label::new(muted(*label).small()).truncate());
                            ui.label(bold(value, 22.0).color(theme::TEXT));
                        });
                    });
            }
        });
        ui.add_space(gap - ui.spacing().item_spacing.y);
    }
}

/// A line chart of `points` (time, value) over `span` (from, to; seconds since 1970), with
/// vertical `marks` (time, colour, hover text). Values and marks show on hover.
fn line_chart(
    ui: &mut egui::Ui,
    points: &[(u64, f64)],
    span: (u64, u64),
    marks: &[(u64, Color32, String)],
) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 160.0), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 8, theme::TILE);
    let plot = egui::Rect::from_min_max(rect.min + vec2(48.0, 10.0), rect.max - vec2(12.0, 22.0));
    let (from, to) = (span.0 as f64, span.1.max(span.0 + 1) as f64);
    let top = points.iter().map(|&(_, v)| v).fold(0.0, f64::max).max(1.0) * 1.15;
    let x = |t: u64| plot.left() + ((t as f64 - from) / (to - from)) as f32 * plot.width();
    let y = |v: f64| plot.bottom() - (v / top) as f32 * plot.height();
    let font = FontId::proportional(11.0);
    for i in 0..=2 {
        let v = top * f64::from(i) / 2.0;
        let yy = y(v);
        p.line_segment(
            [egui::pos2(plot.left(), yy), egui::pos2(plot.right(), yy)],
            stroke(1.0, theme::LINE),
        );
        p.text(
            egui::pos2(plot.left() - 6.0, yy),
            Align2::RIGHT_CENTER,
            compact(v as u64),
            font.clone(),
            theme::MUTED,
        );
    }
    let now = unix_now();
    p.text(
        egui::pos2(plot.left(), rect.bottom() - 4.0),
        Align2::LEFT_BOTTOM,
        ago(now.saturating_sub(span.0)),
        font.clone(),
        theme::MUTED,
    );
    p.text(
        egui::pos2(plot.right(), rect.bottom() - 4.0),
        Align2::RIGHT_BOTTOM,
        "now",
        font,
        theme::MUTED,
    );
    let hover = resp.hover_pos();
    let mut tip: Option<String> = None;
    for (t, color, text) in marks {
        let xx = x(*t);
        p.line_segment(
            [egui::pos2(xx, plot.top()), egui::pos2(xx, plot.bottom())],
            stroke(1.5, color.gamma_multiply(0.7)),
        );
        p.circle_filled(egui::pos2(xx, plot.top()), 3.5, *color);
        if hover.is_some_and(|h| (h.x - xx).abs() < 5.0) {
            tip = Some(text.clone());
        }
    }
    // Lines between points, broken where play stopped for a while.
    let gap = points
        .windows(2)
        .map(|w| w[1].0 - w[0].0)
        .min()
        .unwrap_or(1)
        * 3;
    let mut run: Vec<egui::Pos2> = Vec::new();
    let mut last_t = None;
    for &(t, v) in points {
        if last_t.is_some_and(|l: u64| t - l > gap) && run.len() > 1 {
            p.add(egui::Shape::line(
                std::mem::take(&mut run),
                stroke(2.0, theme::GOLD),
            ));
        }
        if last_t.is_some_and(|l: u64| t - l > gap) {
            run.clear();
        }
        let pt = egui::pos2(x(t), y(v));
        run.push(pt);
        p.circle_filled(pt, 2.5, theme::GOLD);
        if tip.is_none() && hover.is_some_and(|h| h.distance(pt) < 10.0) {
            tip = Some(format!(
                "{} per hour, {}",
                compact(v as u64),
                ago(now.saturating_sub(t))
            ));
        }
        last_t = Some(t);
    }
    if run.len() > 1 {
        p.add(egui::Shape::line(run, stroke(2.0, theme::GOLD)));
    }
    if let Some(text) = tip {
        resp.on_hover_text_at_pointer(text);
    }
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

/// Energy as a thin meter: gold fill on a darker track, or a dash when it can't be read.
fn energy_meter(ui: &mut egui::Ui, pct: Option<u8>) {
    ui.horizontal(|ui| {
        ui.label(muted("Energy").small());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(bold(pct.map_or("—".into(), |p| format!("{p}%")), 14.0).color(theme::TEXT));
        });
    });
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 4, theme::TILE);
    if let Some(pct) = pct {
        let mut fill = rect;
        fill.set_width(rect.width() * f32::from(pct.min(100)) / 100.0);
        p.rect_filled(fill, 4, theme::GOLD);
    }
}

#[derive(Clone, Copy)]
enum Check {
    Ok,
    Bad,
    Info,
}

fn check_row(ui: &mut egui::Ui, check: Check, title: &str, detail: &str) {
    let (icon, color) = match check {
        Check::Ok => ("✔", theme::GOOD),
        Check::Bad => ("✖", theme::BAD),
        Check::Info => ("ℹ", theme::INFO),
    };
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
        ui.painter()
            .circle_filled(rect.center(), 11.0, color.gamma_multiply(0.18));
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            icon,
            FontId::proportional(13.0),
            color,
        );
        ui.add_space(0.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(bold(title, 14.5).color(theme::TEXT));
            ui.add(egui::Label::new(muted(detail)).wrap());
        });
    });
    ui.add_space(8.0);
}

fn box_color(label: &str) -> Color32 {
    let h = label
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    theme::BOXES[h as usize % theme::BOXES.len()]
}

/// The logo: a gold coin with a rim and a raised centre.
fn paint_coin(p: &egui::Painter, c: egui::Pos2, r: f32) {
    p.circle_filled(c, r, theme::GOLD);
    p.circle_stroke(
        c,
        r * 0.72,
        stroke(r * 0.12, Color32::from_rgb(0xc9, 0x8a, 0x1c)),
    );
    p.circle_filled(c, r * 0.3, Color32::from_rgb(0xff, 0xd8, 0x80));
}

/// The same coin as a 64x64 window icon.
fn app_icon() -> egui::IconData {
    const N: u32 = 64;
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    let c = (N as f32 - 1.0) / 2.0;
    for y in 0..N {
        for x in 0..N {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt() / c;
            let ring = (d - 0.72).abs() < 0.07;
            let [r, g, b] = if d < 0.3 {
                [0xff, 0xd8, 0x80]
            } else if ring {
                [0xc9, 0x8a, 0x1c]
            } else {
                [0xf2, 0xb3, 0x3d]
            };
            // Soft edge.
            let a = ((1.0 - d) * c).clamp(0.0, 1.0);
            rgba.extend_from_slice(&[r, g, b, (a * 255.0) as u8]);
        }
    }
    egui::IconData {
        rgba,
        width: N,
        height: N,
    }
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

/// An Auto test length: "30 min", "1 h", "24 h".
fn fmt_every(mins: u32) -> String {
    if mins < 60 {
        format!("{mins} min")
    } else {
        format!("{} h", mins / 60)
    }
}

/// "0:04:31".
fn fmt_clock(secs: u64) -> String {
    format!("{}:{:02}:{:02}", secs / 3_600, secs % 3_600 / 60, secs % 60)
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

/// Open a folder in the OS file browser.
fn open_path(path: &std::path::Path) {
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

fn main() -> eframe::Result {
    bot::log_panics(bot::record_dir());
    update::cleanup_old();
    run(Settings::load())
}
