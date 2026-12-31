//! The window of the `easybackup` client, on the systems that have one.
//!
//! Everywhere else this crate is empty, and the client is a command line
//! program only.
#![cfg(any(windows, target_os = "macos"))]

mod app;
mod elevate;
mod helper;
mod notice;
mod worker;

use std::path::PathBuf;

use easybackup_core::Error;
use easybackup_core::agent::ClientFiles;
use easybackup_core::config::{CONFIG_PATH_ENV, ClientConfig};

pub use helper::serve as serve_window;

/// Opens the window and returns when it is closed.
pub fn run(config: Option<PathBuf>) -> Result<(), Error> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "easybackup_gui=info".into()),
        )
        .try_init();

    let files = ClientFiles::new(match config {
        Some(path) => path,
        None => default_config()?,
    });
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("icon.png"))
        .map_err(|e| Error::other(format!("the window icon is broken: {e}")))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("EasyBackup {}", easybackup_core::VERSION))
            .with_icon(icon)
            .with_inner_size([980.0, 720.0])
            .with_min_inner_size([720.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "EasyBackup",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(files, &cc.egui_ctx)))),
    )
    .map_err(|e| Error::other(format!("could not open the window: {e}")))
}

/// The settings of the machine, which the commands use too. Somebody who has
/// registered under their own account only keeps using that.
fn default_config() -> Result<PathBuf, Error> {
    let path = ClientConfig::path()?;
    if std::env::var_os(CONFIG_PATH_ENV).is_some() || path == ClientConfig::system_path() {
        return Ok(path);
    }
    let registered = ClientConfig::stored_at(&path).is_ok_and(|config| config.token.is_some());
    Ok(if registered { path } else { ClientConfig::system_path() })
}
