//! The window, and the helper it starts to work with administrator rights.

use std::path::Path;

use anyhow::Result;
use easybackup_core::agent::ClientFiles;
use easybackup_core::config::ClientConfig;

use crate::{Cli, config_path};

pub fn open(cli: &Cli) -> Result<()> {
    release_console();
    let config = match &cli.global.config {
        // The agent, which may be installed from the window, runs elsewhere.
        Some(path) => Some(std::path::absolute(path)?),
        None => cli.global.system.then(ClientConfig::system_path),
    };
    Ok(easybackup_gui::run(config)?)
}

pub fn help(cli: &Cli, port: u16, secret: &Path) -> Result<()> {
    Ok(easybackup_gui::serve_window(&ClientFiles::new(config_path(cli)?), port, secret)?)
}

/// Windows opens a console for this program when it is started from the desktop.
/// Nobody needs that next to the window. A terminal it was typed in stays.
#[cfg(windows)]
fn release_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(processes: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
    }
    let mut processes = [0u32; 2];
    // SAFETY: the pointer and the count describe the same array, which the call
    // does not write past. Freeing fails harmlessly if there is no console.
    unsafe {
        if GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) == 1 {
            FreeConsole();
        }
    }
}

#[cfg(not(windows))]
fn release_console() {}
