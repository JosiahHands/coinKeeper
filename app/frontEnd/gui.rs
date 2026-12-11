//! The window: Basic and Advanced tabs, play-mode picker, start/stop, updates.

use crate::types::Settings;

pub fn run(settings: Settings) -> eframe::Result {
    eframe::run_simple_native(
        "coinKeeper",
        eframe::NativeOptions::default(),
        move |ctx, _| {
            eframe::egui::CentralPanel::default().show(ctx, |ui| {
                ui.heading("coinKeeper");
                ui.label(format!("{:?}", settings.mode));
            });
        },
    )
}
