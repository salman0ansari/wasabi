//! Native Studio with its own local profile, no transport or linked account.
#![forbid(unsafe_code)]

mod composer;
mod inbox;
mod local_store;
mod model;
mod shell;
mod timeline;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("wasabi · Local preview")
            .with_inner_size([1160.0, 760.0])
            .with_min_inner_size([360.0, 440.0])
            .with_icon(shell::icon()),
        ..Default::default()
    };
    eframe::run_native(
        "wasabi-studio",
        options,
        Box::new(|_| Ok(Box::new(shell::Studio::open_local()))),
    )
}
