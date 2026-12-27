//! `easybackup-gui` — the desktop interface.

// Opening the GUI should not also open a console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod worker;

use easybackup_core::config::ClientConfig;

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "easybackup_gui=info".into()),
        )
        .init();

    // A broken config file should not stop the window from opening; the user
    // needs the window to fix it.
    let config = ClientConfig::usable_path().and_then(|path| ClientConfig::load_at(&path));
    let config = config.unwrap_or_else(|error| {
        tracing::warn!(%error, "could not read the config file, starting with empty settings");
        ClientConfig::default()
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("EasyBackup {}", easybackup_core::VERSION))
            .with_inner_size([980.0, 720.0])
            .with_min_inner_size([720.0, 520.0]),
        ..Default::default()
    };

    eframe::run_native(
        "EasyBackup",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(config, &cc.egui_ctx)))),
    )
}
