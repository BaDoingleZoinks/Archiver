#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod modals;
mod tab_metadata;
mod tab_wayback;
mod tab_youtube;

use app::ArchiverApp;
use archiver_core::APP_VERSION;
use eframe::egui;

fn main() -> eframe::Result {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to start async runtime");
    let handle = runtime.handle().clone();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("The Archiver - v{APP_VERSION}"))
            .with_inner_size([1020.0, 740.0])
            .with_min_inner_size([720.0, 520.0]),
        ..Default::default()
    };

    eframe::run_native(
        "The Archiver",
        options,
        Box::new(move |cc| Ok(Box::new(ArchiverApp::new(cc, handle)))),
    )
}
