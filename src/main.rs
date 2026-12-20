// Don't open a console window alongside the app on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod app;
mod axis;
mod db;
mod extract;
mod fit;
mod model;
mod ride;
mod ride_loader;
mod ride_view;
mod stats;
mod sync;
mod units;

use std::path::PathBuf;

use eframe::egui;

/// Where the database lives: `GARMIN_DASH_DB` if set, else `garmin.db` in
/// the platform data folder (on macOS,
/// ~/Library/Application Support/garmin-dash/garmin.db).
fn database_path() -> PathBuf {
    if let Some(path) = std::env::var_os("GARMIN_DASH_DB").filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    dirs::data_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("garmin-dash")
        .join("garmin.db")
}

/// The app icon, embedded in the binary. It shows in the Dock while the app
/// runs; without it eframe would show its own default icon there.
fn app_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png"))
        .expect("assets/icon-256.png is a valid PNG")
}

fn main() -> eframe::Result {
    let db_path = database_path();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Garmin Dash")
            .with_icon(app_icon())
            .with_inner_size([1280.0, 880.0])
            .with_min_inner_size([980.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Garmin Dash",
        options,
        Box::new(move |cc| Ok(Box::new(app::DashApp::new(cc, db_path)))),
    )
}
