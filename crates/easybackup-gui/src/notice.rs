//! Helping somebody to give EasyBackup Full Disk Access on macOS. Nothing but a
//! person at the Mac can, so all there is to do is to take them there.

use std::path::{Path, PathBuf};
use std::process::Command;

use easybackup_core::Error;

/// What was clicked.
pub enum Choice {
    OpenSettings,
    ShowProgram,
    CheckAgain,
    Hide,
}

const SETTINGS: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";

pub fn show(ui: &mut egui::Ui, idle: bool) -> Option<Choice> {
    let mut choice = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let title = egui::RichText::new("⚠ macOS is blocking EasyBackup from some folders");
            ui.label(title.strong().color(ui.visuals().warn_fg_color));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("Hide")
                    .on_hover_text("Until you open EasyBackup again")
                    .clicked()
                {
                    choice = Some(Choice::Hide);
                }
            });
        });
        ui.label(
            "Downloads, Documents, Desktop and similar folders cannot be backed up until you \
             give EasyBackup Full Disk Access.",
        );
        ui.horizontal(|ui| {
            ui.label("1.");
            if ui.button("Open System Settings").clicked() {
                choice = Some(Choice::OpenSettings);
            }
            ui.label("and turn EasyBackup on in the list.");
        });
        ui.horizontal(|ui| {
            ui.label("2. Not in the list?");
            if ui.button("Show EasyBackup in Finder").clicked() {
                choice = Some(Choice::ShowProgram);
            }
            ui.label("and drag it there.");
        });
        ui.horizontal(|ui| {
            ui.label("3. Come back here and click");
            if ui.add_enabled(idle, egui::Button::new("Check again")).clicked() {
                choice = Some(Choice::CheckAgain);
            }
        });
        let update = "Already on? macOS forgets it after an update: remove EasyBackup from the \
                      list with the − button, then add it again.";
        ui.label(egui::RichText::new(update).weak());
    });
    ui.add_space(4.0);
    choice
}

/// Opens the list of programs with Full Disk Access.
pub fn open_settings() -> Result<(), Error> {
    open(&[SETTINGS.as_ref()])
}

/// Shows what has to be in that list, ready to be dragged there.
pub fn show_program() -> Result<(), Error> {
    let program = std::env::current_exe()
        .and_then(|program| program.canonicalize())
        .map_err(|e| Error::io("could not find this program's own location", e))?;
    open(&["-R".as_ref(), &bundle(&program)])
}

fn open(arguments: &[&Path]) -> Result<(), Error> {
    let failed = |e| Error::io("could not open it; open System Settings yourself", e);
    let status = Command::new("/usr/bin/open").args(arguments).status().map_err(failed)?;
    if status.success() { Ok(()) } else { Err(failed(std::io::Error::other(status.to_string()))) }
}

/// The app that `program` is part of, or else the program itself.
fn bundle(program: &Path) -> PathBuf {
    let app = program.ancestors().find(|path| path.extension().is_some_and(|name| name == "app"));
    app.unwrap_or(program).to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_is_shown_and_not_what_is_in_it() {
        let app = Path::new("/Applications/EasyBackup.app");
        assert_eq!(bundle(&app.join("Contents/MacOS/easybackup")), app);
        assert_eq!(bundle(Path::new("/opt/easybackup")), Path::new("/opt/easybackup"));
    }
}
