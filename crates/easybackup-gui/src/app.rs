//! The EasyBackup desktop window.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use easybackup_core::backup::BackupOptions;
use easybackup_core::chunker::ChunkConfig;
use easybackup_core::config::ClientConfig;
use easybackup_core::manifest::{EntryKind, Snapshot, SnapshotSummary};
use easybackup_core::pattern::PatternSet;
use easybackup_core::protocol::{ServerInfo, ServerStats};
use easybackup_core::restore::RestoreOptions;
use easybackup_core::util::{format_bytes, format_local_time};
use easybackup_core::{Client, VERSION};

use crate::worker::{self, Event, Job};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Backup,
    Snapshots,
    Restore,
    Server,
}

/// Something irreversible, waiting for the user to say yes.
struct Confirmation {
    question: String,
    job: Job,
}

pub struct App {
    // Connection
    server: String,
    token: String,
    repo: String,
    client: Option<Client>,
    info: Option<ServerInfo>,
    stats: Option<ServerStats>,

    // Backup form
    source: String,
    tags: String,
    excludes: String,
    follow_symlinks: bool,
    dry_run: bool,

    // Restore form
    target: String,
    include: String,
    overwrite: bool,

    // Snapshot browsing
    snapshots: Vec<SnapshotSummary>,
    selected: Option<String>,
    manifest: Option<Snapshot>,
    entry_filter: String,

    // Chrome
    tab: Tab,
    busy: Option<String>,
    progress: Option<(String, Option<f32>)>,
    message: Option<(String, bool)>,
    confirmation: Option<Confirmation>,
    events: (Sender<Event>, Receiver<Event>),
}

impl App {
    pub fn new(config: ClientConfig) -> Self {
        let mut app = Self {
            server: config.server.clone().unwrap_or_default(),
            token: config.token.clone().unwrap_or_default(),
            repo: config.repo.clone().unwrap_or_default(),
            client: None,
            info: None,
            stats: None,
            source: String::new(),
            tags: String::new(),
            excludes: config.excludes.join("\n"),
            follow_symlinks: false,
            dry_run: false,
            target: String::new(),
            include: String::new(),
            overwrite: false,
            snapshots: Vec::new(),
            selected: None,
            manifest: None,
            entry_filter: String::new(),
            tab: Tab::Backup,
            busy: None,
            progress: None,
            message: None,
            confirmation: None,
            events: channel(),
        };
        // A configured client can go straight to showing what is on the server.
        if !app.server.is_empty() {
            app.start(Job::Connect, None);
        }
        app
    }

    /// Builds a client from the current connection fields.
    fn client(&mut self) -> Option<Client> {
        if let Some(client) = &self.client
            && client.base_url().trim_end_matches('/') == self.server.trim().trim_end_matches('/')
        {
            return Some(client.clone());
        }
        let token = (!self.token.trim().is_empty()).then(|| self.token.trim().to_string());
        match Client::new(&self.server, token) {
            Ok(client) => {
                self.client = Some(client.clone());
                Some(client)
            }
            Err(error) => {
                self.fail(error.to_string());
                None
            }
        }
    }

    fn start(&mut self, job: Job, ctx: Option<&egui::Context>) {
        if self.busy.is_some() {
            return;
        }
        let Some(client) = self.client() else { return };

        self.busy = Some(job.label());
        self.progress = None;
        self.message = None;

        let sender = self.events.0.clone();
        let ctx = ctx.cloned();
        worker::spawn(job, client, sender, move || {
            if let Some(ctx) = &ctx {
                ctx.request_repaint();
            }
        });
    }

    fn fail(&mut self, message: String) {
        self.busy = None;
        self.message = Some((message, true));
    }

    fn note(&mut self, message: String) {
        self.busy = None;
        self.message = Some((message, false));
    }

    fn repo_name(&self) -> Option<String> {
        let repo = self.repo.trim();
        (!repo.is_empty()).then(|| repo.to_string())
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.events.1.try_recv() {
            match event {
                Event::Connected(info, stats) => {
                    let summary = format!(
                        "connected to {} {} — {} snapshots, {} stored",
                        info.name,
                        info.version,
                        stats.snapshots,
                        format_bytes(stats.object_bytes)
                    );
                    self.info = Some(*info);
                    self.stats = Some(*stats);
                    self.note(summary);
                    if self.repo_name().is_some() {
                        self.start(Job::ListSnapshots { repo: self.repo_name() }, Some(ctx));
                    }
                }
                Event::Snapshots(snapshots) => {
                    self.note(format!("{} snapshot(s)", snapshots.len()));
                    self.snapshots = snapshots;
                }
                Event::Snapshot(snapshot) => {
                    self.note(format!("{} loaded", snapshot.id));
                    self.manifest = Some(*snapshot);
                }
                Event::Progress { text, fraction } => {
                    self.progress = Some((text, fraction));
                }
                Event::BackupFinished(outcome) => {
                    let stats = &outcome.summary.stats;
                    self.note(format!(
                        "snapshot {} stored — {} files, {} of data, {} uploaded{}",
                        outcome.summary.id,
                        stats.files,
                        format_bytes(stats.total_bytes),
                        format_bytes(stats.uploaded_bytes),
                        if outcome.warnings.is_empty() {
                            String::new()
                        } else {
                            format!(", {} path(s) skipped", outcome.warnings.len())
                        }
                    ));
                    self.start(Job::ListSnapshots { repo: self.repo_name() }, Some(ctx));
                }
                Event::RestoreFinished(outcome) => {
                    self.note(format!(
                        "restored {} files, {} directories, {} symlinks ({}){}",
                        outcome.files,
                        outcome.dirs,
                        outcome.symlinks,
                        format_bytes(outcome.bytes),
                        if outcome.skipped == 0 {
                            String::new()
                        } else {
                            format!("; {} already existed", outcome.skipped)
                        }
                    ));
                }
                Event::Forgotten(id) => {
                    self.snapshots.retain(|s| s.id != id);
                    if self.selected.as_deref() == Some(id.as_str()) {
                        self.selected = None;
                        self.manifest = None;
                    }
                    self.note(format!("forgot {id}"));
                }
                Event::GarbageCollected(report) => {
                    self.note(format!(
                        "removed {} chunks, freed {}",
                        report.removed_objects,
                        format_bytes(report.freed_bytes)
                    ));
                    self.start(Job::Connect, Some(ctx));
                }
                Event::Failed(message) => self.fail(message),
            }
        }
    }

    fn save_settings(&mut self) {
        let config = ClientConfig {
            server: (!self.server.trim().is_empty()).then(|| self.server.trim().to_string()),
            token: (!self.token.trim().is_empty()).then(|| self.token.trim().to_string()),
            repo: self.repo_name(),
            excludes: split_lines(&self.excludes),
        };
        match config.save() {
            Ok(()) => match ClientConfig::path() {
                Ok(path) => self.note(format!("settings saved to {}", path.display())),
                Err(_) => self.note("settings saved".into()),
            },
            Err(error) => self.fail(error.to_string()),
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events(&ctx);

        egui::Panel::top("connection").show(ui, |ui| self.connection_bar(ui, &ctx));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Backup, "Back up");
                ui.selectable_value(&mut self.tab, Tab::Snapshots, "Snapshots");
                ui.selectable_value(&mut self.tab, Tab::Restore, "Restore");
                ui.selectable_value(&mut self.tab, Tab::Server, "Server");
            });
            ui.separator();
            match self.tab {
                Tab::Backup => self.backup_tab(ui, &ctx),
                Tab::Snapshots => self.snapshots_tab(ui, &ctx),
                Tab::Restore => self.restore_tab(ui, &ctx),
                Tab::Server => self.server_tab(ui, &ctx),
            }
        });

        self.confirmation_window(&ctx);
    }
}

impl App {
    fn connection_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Server");
            ui.add(
                egui::TextEdit::singleline(&mut self.server)
                    .hint_text("https://backup.lan:8787")
                    .desired_width(220.0),
            );
            ui.label("Token");
            ui.add(
                egui::TextEdit::singleline(&mut self.token)
                    .password(true)
                    .hint_text("optional")
                    .desired_width(140.0),
            );
            ui.label("Repository");
            ui.add(
                egui::TextEdit::singleline(&mut self.repo).hint_text("laptop").desired_width(120.0),
            );

            if ui.add_enabled(self.busy.is_none(), egui::Button::new("Connect")).clicked() {
                // Force a fresh client so a changed token takes effect.
                self.client = None;
                self.start(Job::Connect, Some(ctx));
            }
            if ui.button("Save settings").on_hover_text("Writes the config file").clicked() {
                self.save_settings();
            }
        });
        ui.add_space(4.0);
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            if let Some(busy) = &self.busy {
                ui.spinner();
                ui.label(busy.clone());
            } else {
                match &self.message {
                    Some((text, true)) => {
                        ui.colored_label(ui.visuals().error_fg_color, format!("⚠ {text}"));
                    }
                    Some((text, false)) => {
                        ui.label(text.clone());
                    }
                    None => {
                        ui.label(format!("EasyBackup {VERSION}"));
                    }
                }
            }
        });
        if let Some((text, fraction)) = self.progress.clone() {
            let bar = match fraction {
                Some(value) => egui::ProgressBar::new(value).text(elide(&text, 70)),
                None => egui::ProgressBar::new(0.0).text(elide(&text, 70)).animate(true),
            };
            ui.add(bar);
        }
        ui.add_space(2.0);
    }

    fn backup_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("Folder or file");
            ui.add(
                egui::TextEdit::singleline(&mut self.source)
                    .hint_text("/home/me/documents")
                    .desired_width(340.0),
            );
            if ui.button("Browse…").clicked()
                && let Some(picked) = rfd::FileDialog::new().pick_folder()
            {
                self.source = picked.display().to_string();
            }
        });

        ui.horizontal(|ui| {
            ui.label("Tags");
            ui.add(
                egui::TextEdit::singleline(&mut self.tags)
                    .hint_text("comma separated, e.g. daily, laptop")
                    .desired_width(340.0),
            );
        });

        ui.add_space(4.0);
        ui.label("Exclude patterns, one per line");
        ui.add(
            egui::TextEdit::multiline(&mut self.excludes)
                .hint_text("*.tmp\nnode_modules\ntarget/**")
                .desired_rows(4)
                .desired_width(f32::INFINITY),
        );

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.follow_symlinks, "Follow symlinks");
            ui.checkbox(&mut self.dry_run, "Dry run")
                .on_hover_text("Scan and hash everything, but upload nothing");
        });

        ui.add_space(8.0);
        let ready = self.busy.is_none()
            && !self.source.trim().is_empty()
            && self.repo_name().is_some()
            && !self.server.trim().is_empty();
        if ui.add_enabled(ready, egui::Button::new("Start backup")).clicked() {
            let options = BackupOptions {
                repo: self.repo_name().unwrap_or_default(),
                source: PathBuf::from(self.source.trim()),
                tags: split_commas(&self.tags),
                excludes: PatternSet::new(split_lines(&self.excludes)),
                follow_symlinks: self.follow_symlinks,
                chunking: ChunkConfig::default(),
                dry_run: self.dry_run,
            };
            self.start(Job::Backup(Box::new(options)), Some(ctx));
        }
        if !ready && self.busy.is_none() {
            ui.label(
                egui::RichText::new("Set a server, a repository and a folder to enable this.")
                    .weak(),
            );
        }
    }

    fn snapshots_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.add_enabled(self.busy.is_none(), egui::Button::new("Refresh")).clicked() {
                self.start(Job::ListSnapshots { repo: self.repo_name() }, Some(ctx));
            }
            if ui.add_enabled(self.busy.is_none(), egui::Button::new("All repositories")).clicked()
            {
                self.start(Job::ListSnapshots { repo: None }, Some(ctx));
            }
        });
        ui.add_space(4.0);

        if self.snapshots.is_empty() {
            ui.label(egui::RichText::new("No snapshots loaded yet.").weak());
            return;
        }

        let mut load: Option<(String, String)> = None;
        let mut forget: Option<(String, String, String)> = None;

        egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
            egui::Grid::new("snapshots").striped(true).num_columns(7).show(ui, |ui| {
                for heading in ["", "Created", "Repository", "Host", "Files", "Size", "Source"] {
                    ui.label(egui::RichText::new(heading).strong());
                }
                ui.end_row();

                for snapshot in &self.snapshots {
                    let selected = self.selected.as_deref() == Some(snapshot.id.as_str());
                    if ui.selectable_label(selected, "Open").clicked() {
                        load = Some((snapshot.repo.clone(), snapshot.id.clone()));
                    }
                    ui.label(format_local_time(&snapshot.created_at));
                    ui.label(&snapshot.repo);
                    ui.label(&snapshot.hostname);
                    ui.label(snapshot.stats.files.to_string());
                    ui.label(format_bytes(snapshot.stats.total_bytes));
                    ui.horizontal(|ui| {
                        ui.label(elide(&snapshot.root, 48)).on_hover_text(&snapshot.root);
                        if ui.small_button("Forget").clicked() {
                            forget = Some((
                                snapshot.repo.clone(),
                                snapshot.id.clone(),
                                format_local_time(&snapshot.created_at),
                            ));
                        }
                    });
                    ui.end_row();
                }
            });
        });

        if let Some((repo, id)) = load {
            self.selected = Some(id.clone());
            self.manifest = None;
            self.start(Job::LoadSnapshot { repo, id }, Some(ctx));
        }
        if let Some((repo, id, created)) = forget {
            self.confirmation = Some(Confirmation {
                question: format!(
                    "Forget the snapshot from {created} in {repo}?\nIts data is freed by the next garbage collection."
                ),
                job: Job::Forget { repo, id },
            });
        }

        ui.separator();
        self.manifest_view(ui);
    }

    fn manifest_view(&mut self, ui: &mut egui::Ui) {
        let Some(manifest) = &self.manifest else {
            ui.label(egui::RichText::new("Open a snapshot to see what is inside it.").weak());
            return;
        };

        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(&manifest.id).strong());
            ui.label(format!("from {}", manifest.root));
            if !manifest.tags.is_empty() {
                ui.label(format!("[{}]", manifest.tags.join(", ")));
            }
        });
        ui.horizontal(|ui| {
            ui.label("Filter");
            ui.add(
                egui::TextEdit::singleline(&mut self.entry_filter)
                    .hint_text("glob, e.g. *.pdf")
                    .desired_width(200.0),
            );
        });

        let filter = PatternSet::new(split_commas(&self.entry_filter));
        let entries: Vec<_> = manifest
            .entries
            .iter()
            .filter(|entry| filter.is_empty() || filter.matches(&entry.path))
            .collect();

        ui.label(
            egui::RichText::new(format!(
                "{} of {} entries, {}",
                entries.len(),
                manifest.entries.len(),
                format_bytes(entries.iter().map(|e| e.size).sum())
            ))
            .weak(),
        );

        egui::ScrollArea::vertical().id_salt("entries").show(ui, |ui| {
            egui::Grid::new("entry-list").striped(true).num_columns(3).show(ui, |ui| {
                for entry in entries.iter().take(5000) {
                    ui.label(match entry.kind {
                        EntryKind::Dir => "dir",
                        EntryKind::File => "file",
                        EntryKind::Symlink => "link",
                    });
                    ui.label(match entry.kind {
                        EntryKind::File => format_bytes(entry.size),
                        _ => "-".into(),
                    });
                    ui.label(&entry.path);
                    ui.end_row();
                }
            });
            if entries.len() > 5000 {
                ui.label(
                    egui::RichText::new(format!(
                        "…and {} more; narrow the filter to see them",
                        entries.len() - 5000
                    ))
                    .weak(),
                );
            }
        });
    }

    fn restore_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(6.0);
        let Some(manifest) = self.manifest.clone() else {
            ui.label("Open a snapshot on the Snapshots tab first.");
            return;
        };

        ui.label(format!(
            "Restoring {} ({}, {} files, {})",
            manifest.id,
            format_local_time(&manifest.created_at),
            manifest.stats.files,
            format_bytes(manifest.stats.total_bytes)
        ));
        ui.label(egui::RichText::new(format!("originally from {}", manifest.root)).weak());
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.label("Restore into");
            ui.add(
                egui::TextEdit::singleline(&mut self.target)
                    .hint_text("an empty folder")
                    .desired_width(340.0),
            );
            if ui.button("Browse…").clicked()
                && let Some(picked) = rfd::FileDialog::new().pick_folder()
            {
                self.target = picked.display().to_string();
            }
        });

        ui.horizontal(|ui| {
            ui.label("Only paths matching");
            ui.add(
                egui::TextEdit::singleline(&mut self.include)
                    .hint_text("comma separated globs, blank for everything")
                    .desired_width(340.0),
            );
        });

        ui.checkbox(&mut self.overwrite, "Replace files that already exist");

        ui.add_space(8.0);
        let ready = self.busy.is_none() && !self.target.trim().is_empty();
        if ui.add_enabled(ready, egui::Button::new("Start restore")).clicked() {
            let options = RestoreOptions {
                repo: manifest.repo.clone(),
                snapshot: manifest.id.clone(),
                target: PathBuf::from(self.target.trim()),
                include: PatternSet::new(split_commas(&self.include)),
                overwrite: self.overwrite,
                restore_metadata: true,
            };
            let job =
                Job::Restore { snapshot: Box::new(manifest.clone()), options: Box::new(options) };
            if self.overwrite {
                self.confirmation = Some(Confirmation {
                    question: format!(
                        "Replace existing files in {}?\nFiles with the same paths will be overwritten.",
                        self.target.trim()
                    ),
                    job,
                });
            } else {
                self.start(job, Some(ctx));
            }
        }
    }

    fn server_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(6.0);
        match (&self.info, &self.stats) {
            (Some(info), stats) => {
                egui::Grid::new("server-info").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                    ui.label("Address");
                    ui.label(self.server.clone());
                    ui.end_row();
                    ui.label("Version");
                    ui.label(format!("{} (protocol {})", info.version, info.protocol));
                    ui.end_row();
                    ui.label("Authentication");
                    ui.label(if info.auth_required { "token required" } else { "open" });
                    ui.end_row();
                    if let Some(stats) = stats {
                        ui.label("Repositories");
                        ui.label(stats.repos.to_string());
                        ui.end_row();
                        ui.label("Snapshots");
                        ui.label(stats.snapshots.to_string());
                        ui.end_row();
                        ui.label("Stored");
                        ui.label(format!(
                            "{} in {} chunks",
                            format_bytes(stats.object_bytes),
                            stats.objects
                        ));
                        ui.end_row();
                    }
                });
            }
            _ => {
                ui.label("Not connected yet.");
            }
        }

        ui.add_space(10.0);
        if ui
            .add_enabled(self.busy.is_none(), egui::Button::new("Collect garbage"))
            .on_hover_text("Delete chunks that no snapshot references any more")
            .clicked()
        {
            self.confirmation = Some(Confirmation {
                question: "Delete every chunk that no snapshot references?\nThis cannot be undone."
                    .into(),
                job: Job::CollectGarbage,
            });
        }
        let _ = ctx;
    }

    fn confirmation_window(&mut self, ctx: &egui::Context) {
        let Some(confirmation) = self.confirmation.take() else { return };
        let mut decision: Option<bool> = None;

        egui::Window::new("Please confirm")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(&confirmation.question);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        decision = Some(false);
                    }
                    if ui.button("Confirm").clicked() {
                        decision = Some(true);
                    }
                });
            });

        match decision {
            Some(true) => self.start(confirmation.job, Some(ctx)),
            Some(false) => {}
            // Still open: put it back for the next frame.
            None => self.confirmation = Some(confirmation),
        }
    }
}

fn split_lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_string).collect()
}

fn split_commas(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|part| !part.is_empty()).map(str::to_string).collect()
}

fn elide(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let tail: String = text.chars().skip(count - max.saturating_sub(1)).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_split_and_trimmed() {
        assert_eq!(split_lines(" a \n\n b \n"), vec!["a", "b"]);
        assert_eq!(split_commas("a, b ,,c"), vec!["a", "b", "c"]);
        assert!(split_commas("  ").is_empty());
    }

    #[test]
    fn long_text_is_elided_from_the_left() {
        assert_eq!(elide("short", 10), "short");
        assert_eq!(elide("abcdefghij", 5), "…ghij");
    }
}
