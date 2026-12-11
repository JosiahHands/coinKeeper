//! The window: Basic and Advanced tabs, play-mode picker, start/stop, updates.

use crate::bot::Bot;
use crate::screen;
use crate::types::{BotStatus, PlayMode, Settings};
use crate::update::{self, Release};
use eframe::egui::{self, Color32, RichText};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Settings are written this long after the last change (so dragging a slider is one write).
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// How often to look for a new release while the app stays open.
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

pub fn run(settings: Settings) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("coinKeeper")
            .with_inner_size([460.0, 580.0])
            .with_min_inner_size([380.0, 440.0]),
        ..Default::default()
    };
    eframe::run_native(
        "coinKeeper",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(&cc.egui_ctx, settings)))),
    )
}

/// One line describing the bot's state, as shown next to the Start/Stop button.
pub fn describe_status(status: &BotStatus) -> String {
    match status {
        BotStatus::Stopped => "Stopped".into(),
        BotStatus::LaunchingGame => "Starting Shop Titans...".into(),
        BotStatus::GameNotFound(msg) => msg.clone(),
        BotStatus::Running(what) if what.is_empty() => "Playing".into(),
        BotStatus::Running(what) => format!("Playing: {what}"),
        BotStatus::PausedForUser => "Paused while you use the PC".into(),
        BotStatus::Error(e) => format!("Error: {e}"),
    }
}

/// Whether the bot is (still) working, i.e. the main button should read "Stop".
fn is_active(status: &BotStatus) -> bool {
    matches!(
        status,
        BotStatus::LaunchingGame | BotStatus::Running(_) | BotStatus::PausedForUser
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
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

struct App {
    settings: Settings,
    /// What is on disk; differs from `settings` while a save is pending.
    saved: Settings,
    dirty_since: Option<Instant>,
    save_error: Option<String>,
    tab: Tab,
    /// `screen::background_supported()`, asked once at startup.
    background: Result<(), String>,
    bot: Option<Bot>,
    /// A bot being stopped on a helper thread (stopping joins its thread, which may take a moment).
    stopping: Option<JoinHandle<()>>,
    use_local_game: bool,
    game_path_text: String,
    update: Arc<Mutex<UpdateState>>,
    last_update_check: Instant,
    relaunch_on_exit: bool,
}

impl App {
    fn new(ctx: &egui::Context, mut settings: Settings) -> Self {
        let saved = settings.clone();
        let background = screen::background_supported();
        if background.is_err() && settings.mode == PlayMode::Background {
            settings.mode = PlayMode::Idle;
        }
        let app = Self {
            use_local_game: settings.game_path.is_some(),
            game_path_text: settings
                .game_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            settings,
            saved,
            dirty_since: None,
            save_error: None,
            tab: Tab::Basic,
            background,
            bot: None,
            stopping: None,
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
        self.bot = Some(Bot::start(self.settings.clone()));
    }

    fn stop_bot(&mut self, ctx: &egui::Context) {
        if let Some(bot) = self.bot.take() {
            let ctx = ctx.clone();
            self.stopping = Some(std::thread::spawn(move || {
                bot.stop();
                ctx.request_repaint();
            }));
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
        if let Some(bot) = self.bot.take() {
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

    // ---- UI ----

    fn basic_tab(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let status = self.status();
        let stopping = self.stopping.is_some();
        let active = is_active(&status);

        ui.horizontal(|ui| {
            let label = if active { "Stop" } else { "Start" };
            let button = egui::Button::new(RichText::new(label).size(18.0).strong())
                .min_size(egui::vec2(100.0, 40.0));
            if ui.add_enabled(!stopping, button).clicked() {
                if active {
                    self.stop_bot(&ctx);
                } else {
                    self.start_bot(&ctx);
                }
            }
            let (text, color) = if stopping {
                ("Stopping...".to_string(), ui.visuals().weak_text_color())
            } else {
                (describe_status(&status), status_color(ui, &status))
            };
            ui.add(egui::Label::new(RichText::new(text).color(color).size(15.0)).wrap());
        });
        if let BotStatus::GameNotFound(_) = status {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    "Install Shop Titans through Steam, or point coinKeeper at your copy under",
                );
                if ui.link("Advanced > Game location").clicked() {
                    self.tab = Tab::Advanced;
                }
                ui.label(".");
            });
        }
        if self.bot.is_some() && active {
            ui.label(
                RichText::new("Setting changes apply the next time you press Start.")
                    .small()
                    .weak(),
            );
        }

        section(ui, "Play mode");
        let s = &mut self.settings;
        let mut bg = ui.add_enabled(
            self.background.is_ok(),
            egui::RadioButton::new(s.mode == PlayMode::Background, "Background"),
        );
        if let Err(reason) = &self.background {
            bg = bg.on_disabled_hover_text(reason);
        }
        if bg.clicked() {
            s.mode = PlayMode::Background;
        }
        hint(
            ui,
            "Plays inside the game window while you keep using your PC.",
        );
        if let Err(reason) = &self.background {
            ui.label(
                RichText::new(format!("Not available: {reason}"))
                    .small()
                    .color(ui.visuals().warn_fg_color),
            );
        }
        if ui.radio(s.mode == PlayMode::Idle, "Idle").clicked() {
            s.mode = PlayMode::Idle;
        }
        hint(
            ui,
            "Uses your mouse and keyboard, only while you're away. Pauses as soon as you touch them.",
        );

        section(ui, "Market");
        ui.checkbox(&mut s.use_market, "Use the market");
        ui.add_enabled_ui(s.use_market, |ui| {
            ui.horizontal(|ui| {
                ui.label("once the shop reaches level");
                ui.add(egui::DragValue::new(&mut s.market_level).range(1..=100));
            });
        });

        section(ui, "Surcharge");
        ui.add(
            egui::Slider::new(&mut s.surcharge_at_energy_pct, 0..=100)
                .suffix("%")
                .text("energy"),
        );
        hint(
            ui,
            &if s.surcharge_at_energy_pct == 0 {
                "Never surcharge customers.".to_string()
            } else {
                format!(
                    "Surcharge customers when energy is at least {}% of max.",
                    s.surcharge_at_energy_pct
                )
            },
        );
    }

    fn advanced_tab(&mut self, ui: &mut egui::Ui) {
        section(ui, "Game location");
        ui.radio_value(
            &mut self.use_local_game,
            false,
            "Steam (found automatically)",
        );
        ui.radio_value(&mut self.use_local_game, true, "A copy on this PC:");
        ui.add_enabled_ui(self.use_local_game, |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.game_path_text)
                    .hint_text("Path to ShopTitan.exe")
                    .desired_width(f32::INFINITY),
            );
        });
        let path = self.game_path_text.trim();
        self.settings.game_path =
            (self.use_local_game && !path.is_empty()).then(|| PathBuf::from(path));
        if let Some(p) = &self.settings.game_path
            && !p.is_file()
        {
            ui.label(
                RichText::new("No file at that path.")
                    .small()
                    .color(ui.visuals().warn_fg_color),
            );
        }

        let s = &mut self.settings;
        section(ui, "Timing");
        egui::Grid::new("timing")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                row(
                    ui,
                    "Look at the screen every",
                    "Pause between bot steps. Lower is faster but uses more CPU.",
                    egui::DragValue::new(&mut s.tick_ms)
                        .range(50..=10_000)
                        .speed(10)
                        .suffix(" ms"),
                );
                row(
                    ui,
                    "Wait after each click",
                    "Gives the game time to react before the next look.",
                    egui::DragValue::new(&mut s.click_delay_ms)
                        .range(0..=5_000)
                        .speed(5)
                        .suffix(" ms"),
                );
                row(
                    ui,
                    "Random extra wait, up to",
                    "Added to each click so the timing isn't robotic.",
                    egui::DragValue::new(&mut s.click_jitter_ms)
                        .range(0..=2_000)
                        .speed(5)
                        .suffix(" ms"),
                );
                row(
                    ui,
                    "Idle mode: start after you're away for",
                    "How long the mouse and keyboard must be untouched before Idle mode plays.",
                    egui::DragValue::new(&mut s.idle_after_secs)
                        .range(5..=3_600)
                        .suffix(" s"),
                );
                row(
                    ui,
                    "Give the game this long to open",
                    "After launching Shop Titans, wait this long for its window before giving up.",
                    egui::DragValue::new(&mut s.launch_timeout_secs)
                        .range(15..=900)
                        .suffix(" s"),
                );
                row(
                    ui,
                    "Restart the game if stuck for",
                    "If the screen doesn't change for this long, restart Shop Titans. 0 = never.",
                    egui::DragValue::new(&mut s.stuck_restart_secs)
                        .range(0..=3_600)
                        .suffix(" s"),
                );
            });

        section(ui, "Screen reading");
        egui::Grid::new("thresholds")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                row(
                    ui,
                    "Frozen-screen tolerance",
                    "How much (0-255 per colour channel) a pixel may flicker while the game still \
                     counts as frozen, for \"Restart the game if stuck\". Raise it if animations \
                     stop the game from ever counting as stuck.",
                    egui::DragValue::new(&mut s.pixel_tolerance).range(0..=128),
                );
            });

        ui.add_space(12.0);
        if ui
            .button("Reset timing and screen reading to defaults")
            .clicked()
        {
            s.reset_advanced();
        }
        ui.add_space(8.0);
        hint(
            ui,
            &format!("Settings file: {}", Settings::path().display()),
        );
    }

    fn update_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("v{}", update::CURRENT_VERSION)).weak());
            match self.update_state() {
                UpdateState::Idle => {
                    if ui.small_button("Check for updates").clicked() {
                        self.check_for_update(&ctx);
                    }
                }
                UpdateState::Checking => {
                    ui.spinner();
                    ui.label("Checking for updates...");
                }
                UpdateState::UpToDate => {
                    ui.label("Up to date");
                    if ui.small_button("Check again").clicked() {
                        self.check_for_update(&ctx);
                    }
                }
                UpdateState::Available(release) => {
                    ui.label(
                        RichText::new(format!("v{} is out", release.version))
                            .color(ui.visuals().hyperlink_color),
                    );
                    ui.hyperlink_to("What's new", &release.page_url);
                    if release.download_url.is_some() {
                        if ui.button("Install").clicked() {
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
                    ui.label(format!("v{v} installed."));
                    if ui.button("Restart now").clicked() {
                        self.restart(&ctx);
                    }
                }
                UpdateState::Failed(e) => {
                    ui.label(RichText::new(e).color(ui.visuals().error_fg_color).small());
                    ui.hyperlink_to("Releases", update::releases_page());
                    if ui.small_button("Retry").clicked() {
                        self.check_for_update(&ctx);
                    }
                }
            }
        });
        ui.checkbox(&mut self.settings.auto_update, "Install updates automatically")
            .on_hover_text(
                "Off: you're told when an update is out and click to install it.\n\
                 On: updates install by themselves and the app restarts when the bot isn't playing.",
            );
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.stopping.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(t) = self.stopping.take()
        {
            let _ = t.join();
        }
        // Keep the status line live while the bot runs; otherwise a slow tick for update checks.
        ctx.request_repaint_after(if self.bot.is_some() || self.stopping.is_some() {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(60)
        });

        egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading("coinKeeper");
                ui.add_space(12.0);
                ui.selectable_value(&mut self.tab, Tab::Basic, "Basic");
                ui.selectable_value(&mut self.tab, Tab::Advanced, "Advanced");
            });
            ui.add_space(2.0);
        });
        egui::TopBottomPanel::bottom("updates").show(ctx, |ui| {
            ui.add_space(4.0);
            self.update_bar(ui);
            if let Some(e) = &self.save_error {
                ui.label(RichText::new(e).small().color(ui.visuals().error_fg_color));
            }
            ui.add_space(2.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                Tab::Basic => self.basic_tab(ui),
                Tab::Advanced => self.advanced_tab(ui),
            });
        });

        self.save_if_changed(ctx);
        self.drive_updates(ctx);
        if ctx.input(|i| i.viewport().close_requested()) {
            self.on_close();
        }
    }
}

fn status_color(ui: &egui::Ui, status: &BotStatus) -> Color32 {
    match status {
        BotStatus::Running(_) => Color32::from_rgb(0x3c, 0xb3, 0x71),
        BotStatus::GameNotFound(_) | BotStatus::Error(_) => ui.visuals().error_fg_color,
        BotStatus::PausedForUser => ui.visuals().warn_fg_color,
        BotStatus::Stopped | BotStatus::LaunchingGame => ui.visuals().text_color(),
    }
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(title).strong().size(15.0));
    ui.separator();
}

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).small().weak()).wrap());
}

fn row(ui: &mut egui::Ui, label: &str, help: &str, widget: impl egui::Widget) {
    ui.label(label).on_hover_text(help);
    ui.add(widget).on_hover_text(help);
    ui.end_row();
}
