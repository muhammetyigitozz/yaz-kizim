#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Yaz Kızım — Marlin tabanlı 3D yazıcılar için USB kontrol, baskı ve kalibrasyon programı.

mod app;
mod config;
mod gcode;
mod level;
mod mesh;
mod notify;
mod printer;
mod timelapse;
mod workflows;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Yaz Kızım")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([980.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Yaz Kızım",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
