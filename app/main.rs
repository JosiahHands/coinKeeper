#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> eframe::Result {
    coinkeeper::gui::run(coinkeeper::types::Settings::load())
}
