//! The EasyBackup desktop window.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use easybackup_core::agent::{self, ClientFiles};
use easybackup_core::backup::BackupOptions;
use easybackup_core::chunker::ChunkConfig;
use easybackup_core::client::Trust;
use easybackup_core::config::{BackupJob, ClientConfig};
use easybackup_core::manifest::{EntryKind, Snapshot, SnapshotSummary};
use easybackup_core::pattern::PatternSet;
use easybackup_core::protocol::{Identity, RegisterRequest, ServerInfo, ServerStats};
use easybackup_core::restore::RestoreOptions;
use easybackup_core::schedule::Schedule;
use easybackup_core::service::Scope;
use easybackup_core::tls::Fingerprint;
use easybackup_core::util::{format_bytes, format_local_time, machine_name};
use easybackup_core::{Client, VERSION};

use crate::helper::{Access, Settings};
use crate::worker::{self, Event, Job};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Backup,
    Schedule,
    Snapshots,
    Restore,
    Server,
}

/// Something with consequences, waiting for the user to say yes.
struct Confirmation {
    question: String,
    action: Action,
}

enum Action {
    Run(Job),
    Trust(Fingerprint),
    RemoveJob(String),
}

/// The window for adding this machine to a server.
struct Registration {
    username: String,
    password: String,
    name: String,
    /// Sent, and to be sent again once the server's certificate is confirmed.
    submitted: bool,
}

/// One row of the schedule, as last read from disk.
struct ScheduledJob {
    job: BackupJob,
    last: String,
    next: String,
    error: Option<String>,
}

/// What the Schedule tab shows. The agent and the commands change this too,
/// so it is re-read every couple of seconds rather than kept.
struct ScheduleView {
    read_at: Instant,
    jobs: Vec<ScheduledJob>,
    agent_running: bool,
    /// Unknown until it has been asked for.
    agent_installed: Option<bool>,
    error: Option<String>,
}

const SCHEDULE_REFRESH: Duration = Duration::from_secs(2);

const FOLDER_HINT: &str =
    if cfg!(windows) { r"C:\Users\me\Documents" } else { "/Users/me/Documents" };

const SCHEDULE_PRESETS: [&str; 7] = [
    "manual",
    "hourly",
    "every 6h",
    "daily 02:00",
    "daily 13:00",
    "weekdays 18:00",
    "weekly sun 03:00",
];

pub struct App {
    // Connection
    server: String,
    token: String,
    repo: String,
    fingerprint: Option<String>,
    allow_http: bool,
    client: Option<Client>,
    info: Option<ServerInfo>,
    identity: Option<Identity>,
    stats: Option<ServerStats>,

    // Backup form
    source: String,
    tags: String,
    excludes: String,
    follow_symlinks: bool,
    dry_run: bool,

    // Schedule
    files: ClientFiles,
    /// `None` until an administrator has unlocked the machine's settings.
    access: Option<Access>,
    schedule: Option<ScheduleView>,
    job_name: String,
    job_path: String,
    job_schedule: String,
    job_excludes: String,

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
    registration: Option<Registration>,
    events: (Sender<Event>, Receiver<Event>),
}

impl App {
    pub fn new(files: ClientFiles, ctx: &egui::Context) -> Self {
        let mut app = Self {
            server: String::new(),
            token: String::new(),
            repo: String::new(),
            fingerprint: None,
            allow_http: false,
            client: None,
            info: None,
            identity: None,
            stats: None,
            source: String::new(),
            tags: String::new(),
            excludes: String::new(),
            follow_symlinks: false,
            dry_run: false,
            access: None,
            files,
            schedule: None,
            job_name: String::new(),
            job_path: String::new(),
            job_schedule: "daily 02:00".into(),
            job_excludes: String::new(),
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
            registration: None,
            events: channel(),
        };
        if let Some(access) = Access::direct(&app.files) {
            let settings = access.read(true);
            app.access = Some(access);
            match settings {
                Ok(settings) => app.adopt(settings, ctx),
                // The window is still needed, to see what is wrong.
                Err(error) => app.fail(error.to_string()),
            }
        }
        app
    }

    /// Fills the window with the settings of this machine.
    fn adopt(&mut self, settings: Settings, ctx: &egui::Context) {
        let config = &settings.config;
        self.server = config.server.clone().unwrap_or_default();
        self.token = config.token.clone().unwrap_or_default();
        self.repo = config.repo.clone().unwrap_or_default();
        self.fingerprint = config.fingerprint.clone();
        self.allow_http = config.allow_http;
        self.excludes = config.excludes.join("\n");
        self.client = None;
        self.schedule = Some(ScheduleView::new(settings));
        // A configured client can go straight to showing what is on the server.
        if !self.server.is_empty() {
            self.start(Job::Connect, Some(ctx));
        }
    }

    fn unlock(&mut self, ctx: &egui::Context) {
        self.busy = Some("waiting for an administrator…".into());
        self.message = None;
        let ctx = ctx.clone();
        worker::unlock(self.events.0.clone(), move || ctx.request_repaint());
    }

    /// Builds a client from the current connection fields.
    fn client(&mut self) -> Option<Client> {
        if let Some(client) = &self.client
            && client.base_url().trim_end_matches('/') == self.server.trim().trim_end_matches('/')
        {
            return Some(client.clone());
        }
        let token = (!self.token.trim().is_empty()).then(|| self.token.trim().to_string());
        let trust = match self.fingerprint.as_deref().map(str::parse).transpose() {
            Ok(fingerprint) => Trust { fingerprint, allow_http: self.allow_http },
            Err(error) => {
                self.fail(error.to_string());
                return None;
            }
        };
        match Client::with_trust(&self.server, token, trust) {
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

    /// Machines may back up and restore; deleting is for administrators.
    fn may_delete(&self) -> bool {
        self.identity.as_ref().is_none_or(|identity| identity.admin)
    }

    fn repo_name(&self) -> Option<String> {
        let repo = self.repo.trim();
        (!repo.is_empty()).then(|| repo.to_string())
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.events.1.try_recv() {
            match event {
                Event::Connected(info, identity, stats) => {
                    let mut summary = format!("connected to {} {}", info.name, info.version);
                    if let Some(stats) = &stats {
                        summary.push_str(&format!(
                            " — {} snapshots, {} stored",
                            stats.snapshots,
                            format_bytes(stats.object_bytes)
                        ));
                    }
                    // A client's token says which repository it is for.
                    if let Some(repo) = &identity.repo {
                        self.repo = repo.clone();
                    }
                    self.info = Some(*info);
                    self.identity = Some(*identity);
                    self.stats = stats;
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
                    self.schedule = None;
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
                Event::Registered(registered) => {
                    self.registration = None;
                    // Next is choosing what to back up.
                    self.tab = Tab::Schedule;
                    self.token = registered.token.clone();
                    self.repo = registered.client.repo.clone();
                    self.client = None;
                    if self.save_settings() {
                        self.start(Job::Connect, Some(ctx));
                    }
                }
                Event::Unlocked(access, settings) => {
                    self.busy = None;
                    self.access = Some(access);
                    self.adopt(*settings, ctx);
                }
                Event::AgentChanged(message) => {
                    self.schedule = None;
                    self.note(message);
                }
                Event::Untrusted { fingerprint, changed } => {
                    self.client = None;
                    self.fail("the server's certificate is not trusted".into());
                    let warning = if changed {
                        "WARNING: this server's certificate has changed since you trusted it. \
                         Someone may be impersonating it.\n\n"
                    } else {
                        ""
                    };
                    self.confirmation = Some(Confirmation {
                        question: format!(
                            "{warning}{} presents a certificate with this fingerprint:\n\n\
                             {fingerprint}\n\n\
                             The server prints its fingerprint when it starts. Confirm only if \
                             they are the same.",
                            self.server.trim()
                        ),
                        action: Action::Trust(fingerprint),
                    });
                }
                Event::Failed(message) => {
                    self.schedule = None;
                    if let Some(registration) = &mut self.registration {
                        registration.submitted = false;
                    }
                    self.fail(message);
                }
            }
        }
    }

    /// Applies `change` to the config file, leaving the rest of it alone: the
    /// commands edit it too, and it holds things this window does not show.
    fn edit_config(
        &mut self,
        change: impl FnOnce(&mut ClientConfig) -> easybackup_core::Result<()>,
    ) -> bool {
        let Some(access) = &self.access else { return false };
        let result = access.read(false).and_then(|settings| {
            let mut config = settings.config;
            change(&mut config)?;
            access.write(config)
        });
        self.schedule = None;
        match result {
            Ok(()) => true,
            Err(error) => {
                self.fail(error.to_string());
                false
            }
        }
    }

    fn save_settings(&mut self) -> bool {
        let server = self.server.trim().to_string();
        let token = (!self.token.trim().is_empty()).then(|| self.token.trim().to_string());
        let repo = self.repo_name();
        let excludes = split_lines(&self.excludes);
        let fingerprint = self.fingerprint.clone();
        let saved = self.edit_config(|config| {
            config.server = (!server.is_empty()).then_some(server);
            config.token = token;
            config.repo = repo;
            config.excludes = excludes;
            config.fingerprint = fingerprint;
            Ok(())
        });
        if saved {
            self.note("settings saved".into());
        }
        saved
    }

    /// Sends the registration form. The answer is an [`Event::Registered`].
    fn register(&mut self, ctx: &egui::Context) {
        let Some(form) = &mut self.registration else { return };
        form.submitted = true;
        let request = RegisterRequest {
            username: form.username.trim().into(),
            password: form.password.clone(),
            name: form.name.trim().into(),
            repo: None,
        };
        // The address may have been edited since the last connection.
        self.client = None;
        self.start(Job::Register(Box::new(request)), Some(ctx));
    }

    /// Pins a certificate the user has compared, and tries again.
    fn trust(&mut self, fingerprint: Fingerprint, ctx: &egui::Context) {
        self.fingerprint = Some(fingerprint.to_string());
        self.client = None;
        if !self.save_settings() {
            return;
        }
        if self.registration.as_ref().is_some_and(|form| form.submitted) {
            self.register(ctx);
        } else {
            self.start(Job::Connect, Some(ctx));
        }
    }

    fn schedule_view(&mut self) -> Option<&ScheduleView> {
        let access = self.access.as_ref()?;
        if self.schedule.as_ref().is_none_or(|view| view.read_at.elapsed() > SCHEDULE_REFRESH) {
            // Asking the system about services is slow, and only we change that.
            let installed = self.schedule.as_ref().and_then(|view| view.agent_installed);
            self.schedule = Some(match access.read(installed.is_none()) {
                Ok(mut settings) => {
                    settings.agent_installed = settings.agent_installed.or(installed);
                    ScheduleView::new(settings)
                }
                Err(error) => ScheduleView {
                    read_at: Instant::now(),
                    jobs: Vec::new(),
                    agent_running: false,
                    agent_installed: installed,
                    error: Some(error.to_string()),
                },
            });
        }
        self.schedule.as_ref()
    }
}

impl ScheduleView {
    fn new(settings: Settings) -> Self {
        let Settings { config, state, agent_running, agent_installed } = settings;
        let now = jiff::Zoned::now();
        let jobs = config.jobs.into_iter().map(|job| {
            let status = state.status(&job);
            ScheduledJob {
                last: match &status.last_started {
                    Some(at) => format_local_time(&at.to_string()),
                    None => "never".into(),
                },
                next: agent::describe_next_run(&job, &status, &now)
                    .unwrap_or_else(|error| error.to_string()),
                error: status.last_error,
                job,
            }
        });
        Self {
            read_at: Instant::now(),
            jobs: jobs.collect(),
            agent_running,
            agent_installed,
            error: None,
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events(&ctx);

        if self.access.as_ref().is_some_and(Access::is_lost) {
            self.access = None;
            self.schedule = None;
            self.registration = None;
            self.confirmation = None;
            self.fail("the settings were locked again".into());
        }
        if self.access.is_none() {
            egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
            egui::CentralPanel::default().show(ui, |ui| self.locked(ui, &ctx));
            return;
        }

        egui::Panel::top("connection").show(ui, |ui| self.connection_bar(ui, &ctx));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Backup, "Back up");
                ui.selectable_value(&mut self.tab, Tab::Schedule, "Schedule");
                ui.selectable_value(&mut self.tab, Tab::Snapshots, "Snapshots");
                ui.selectable_value(&mut self.tab, Tab::Restore, "Restore");
                ui.selectable_value(&mut self.tab, Tab::Server, "Server");
            });
            ui.separator();
            match self.tab {
                Tab::Backup => self.backup_tab(ui, &ctx),
                Tab::Schedule => self.schedule_tab(ui, &ctx),
                Tab::Snapshots => self.snapshots_tab(ui, &ctx),
                Tab::Restore => self.restore_tab(ui, &ctx),
                Tab::Server => self.server_tab(ui, &ctx),
            }
        });

        self.registration_window(&ctx);
        self.confirmation_window(&ctx);
    }
}

impl App {
    /// Shown instead of everything else until an administrator agrees.
    fn locked(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.3);
            ui.heading("Backups are managed for this whole computer");
            ui.add_space(8.0);
            ui.label("Seeing or changing them needs an administrator of this computer.");
            ui.label(egui::RichText::new(self.files.config.display().to_string()).weak());
            ui.add_space(12.0);
            if ui.add_enabled(self.busy.is_none(), egui::Button::new("Unlock…")).clicked() {
                self.unlock(ctx);
            }
        });
    }

    fn connection_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Server");
            let server = ui.add(
                egui::TextEdit::singleline(&mut self.server)
                    .hint_text("https://backup.lan:8787")
                    .desired_width(220.0),
            );
            if server.changed() {
                // A pinned certificate belongs to one server only.
                self.fingerprint = None;
                self.client = None;
            }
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
            let can_register = self.busy.is_none() && !self.server.trim().is_empty();
            if ui
                .add_enabled(can_register, egui::Button::new("Register…"))
                .on_hover_text("Add this machine to the server with your name and password")
                .on_disabled_hover_text("Fill in the server's address first")
                .clicked()
            {
                self.message = None;
                self.registration = Some(Registration {
                    username: String::new(),
                    password: String::new(),
                    name: machine_name(),
                    submitted: false,
                });
            }
            let file = self.files.config.display().to_string();
            if ui.button("Save settings").on_hover_text(file).clicked() {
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
                    .hint_text(FOLDER_HINT)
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

    fn schedule_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // Keep "next run" and the agent's status current while they are on screen.
        ctx.request_repaint_after(SCHEDULE_REFRESH);
        let idle = self.busy.is_none();
        let mut run = None;
        let mut pause = None;
        let mut remove = None;
        let mut agent_job = None;

        ui.add_space(6.0);
        let when = match Scope::for_config(&self.files.config) {
            Scope::System => "Runs scheduled backups whenever this computer is on",
            Scope::User => "Runs scheduled backups whenever you are logged in",
        };
        let access = self.access.clone();
        let Some((view, access)) = self.schedule_view().zip(access) else { return };

        ui.horizontal(|ui| {
            ui.label("Scheduled backups:");
            if view.agent_running {
                ui.label(egui::RichText::new("on").strong());
            } else {
                ui.colored_label(ui.visuals().warn_fg_color, "off — nothing runs by itself");
            }
            if !view.agent_running
                && ui.add_enabled(idle, egui::Button::new("Turn on")).on_hover_text(when).clicked()
            {
                agent_job = Some(Job::InstallAgent(access.clone()));
            }
            if view.agent_installed == Some(true)
                && ui.add_enabled(idle, egui::Button::new("Turn off")).clicked()
            {
                agent_job = Some(Job::RemoveAgent(access.clone()));
            }
        });
        if let Some(error) = &view.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.separator();

        if view.jobs.is_empty() {
            ui.label(egui::RichText::new("Nothing is set up yet. Add a folder below.").weak());
        } else {
            egui::ScrollArea::both().max_height(260.0).show(ui, |ui| {
                egui::Grid::new("jobs").striped(true).num_columns(6).show(ui, |ui| {
                    for heading in ["Name", "Schedule", "Last run", "Next run", "", "Folder"] {
                        ui.label(egui::RichText::new(heading).strong());
                    }
                    ui.end_row();
                    for row in &view.jobs {
                        let job = &row.job;
                        ui.label(&job.name);
                        ui.label(job.schedule.to_string());
                        match &row.error {
                            Some(error) => ui
                                .colored_label(
                                    ui.visuals().error_fg_color,
                                    format!("{} failed", row.last),
                                )
                                .on_hover_text(error),
                            None => ui.label(&row.last),
                        };
                        ui.label(&row.next);
                        ui.horizontal(|ui| {
                            if ui.add_enabled(idle, egui::Button::new("Run now").small()).clicked()
                            {
                                run = Some(job.name.clone());
                            }
                            let toggle = if job.paused { "Resume" } else { "Pause" };
                            if ui.small_button(toggle).clicked() {
                                pause = Some((job.name.clone(), !job.paused));
                            }
                            if ui.small_button("Remove").clicked() {
                                remove = Some(job.name.clone());
                            }
                        });
                        let path = job.path.display().to_string();
                        ui.label(elide(&path, 48)).on_hover_text(&path);
                        ui.end_row();
                    }
                });
            });
        }

        ui.separator();
        self.new_job_form(ui);

        if let Some(name) = run {
            self.start(Job::RunScheduled { access, name }, Some(ctx));
        }
        if let Some((name, paused)) = pause {
            self.edit_config(|config| {
                config.job_mut(&name)?.paused = paused;
                Ok(())
            });
        }
        if let Some(name) = remove {
            self.confirmation = Some(Confirmation {
                question: format!(
                    "Stop backing up `{name}`?\nThe snapshots it already made are kept."
                ),
                action: Action::RemoveJob(name),
            });
        }
        if let Some(job) = agent_job {
            // The agent works from the config file, not from this window.
            if self.save_settings() {
                self.start(job, Some(ctx));
            }
        }
    }

    fn new_job_form(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("Back up another folder").strong());
        egui::Grid::new("new-job").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Folder");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.job_path)
                        .hint_text(FOLDER_HINT)
                        .desired_width(340.0),
                );
                if ui.button("Browse…").clicked()
                    && let Some(picked) = rfd::FileDialog::new().pick_folder()
                {
                    if self.job_name.trim().is_empty() {
                        self.job_name = job_name_for(&picked);
                    }
                    self.job_path = picked.display().to_string();
                }
            });
            ui.end_row();

            ui.label("Name");
            ui.add(
                egui::TextEdit::singleline(&mut self.job_name)
                    .hint_text("documents")
                    .desired_width(160.0),
            );
            ui.end_row();

            ui.label("Schedule");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.job_schedule).desired_width(160.0));
                egui::ComboBox::from_id_salt("presets").selected_text("Examples").show_ui(
                    ui,
                    |ui| {
                        for preset in SCHEDULE_PRESETS {
                            ui.selectable_value(&mut self.job_schedule, preset.into(), preset);
                        }
                    },
                );
            });
            ui.end_row();

            ui.label("Exclude");
            ui.add(
                egui::TextEdit::singleline(&mut self.job_excludes)
                    .hint_text("comma separated, e.g. *.tmp, node_modules")
                    .desired_width(340.0),
            );
            ui.end_row();
        });

        let schedule = self.job_schedule.parse::<Schedule>();
        if let Err(error) = &schedule {
            ui.colored_label(ui.visuals().warn_fg_color, error.to_string());
        }
        let ready = schedule.is_ok()
            && !self.job_name.trim().is_empty()
            && !self.job_path.trim().is_empty()
            && self.repo_name().is_some();
        if ui.add_enabled(ready, egui::Button::new("Add")).clicked()
            && let Ok(schedule) = schedule
        {
            let mut job = BackupJob::new(self.job_name.trim(), self.job_path.trim(), schedule);
            job.excludes = split_commas(&self.job_excludes);
            // Not being allowed to look is no reason to refuse.
            if matches!(job.path.try_exists(), Ok(false)) {
                self.fail(format!("{} does not exist", job.path.display()));
                return;
            }
            let name = job.name.clone();
            if self.save_settings() && self.edit_config(|config| config.add_job(job)) {
                self.note(format!("{name} added"));
                self.job_name.clear();
                self.job_path.clear();
                self.job_excludes.clear();
            }
        }
        if self.repo_name().is_none() {
            ui.label(egui::RichText::new("Set a repository above first.").weak());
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

        let may_delete = self.may_delete();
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
                        if may_delete && ui.small_button("Forget").clicked() {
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
                action: Action::Run(Job::Forget { repo, id }),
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
                    action: Action::Run(job),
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
                    ui.label("Access");
                    ui.label(match &self.identity {
                        Some(Identity { name: Some(name), admin: false, .. }) => {
                            format!("as {name}: back up and restore")
                        }
                        Some(_) if info.auth_required => "full".into(),
                        _ => "open to everyone".into(),
                    });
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
        if !self.may_delete() {
            ui.label(
                egui::RichText::new(
                    "Deleting snapshots and freeing space is done from the server's web page.",
                )
                .weak(),
            );
            return;
        }
        if ui
            .add_enabled(self.busy.is_none(), egui::Button::new("Collect garbage"))
            .on_hover_text("Delete chunks that no snapshot references any more")
            .clicked()
        {
            self.confirmation = Some(Confirmation {
                question: "Delete every chunk that no snapshot references?\nThis cannot be undone."
                    .into(),
                action: Action::Run(Job::CollectGarbage),
            });
        }
        let _ = ctx;
    }

    fn registration_window(&mut self, ctx: &egui::Context) {
        // A question about the certificate comes first.
        if self.confirmation.is_some() {
            return;
        }
        let idle = self.busy.is_none();
        let server = self.server.trim().to_string();
        let Some(form) = &mut self.registration else { return };
        let (mut submit, mut cancel) = (false, false);

        egui::Window::new("Register this machine")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!("Sign in to {server} with your name and password there."));
                ui.add_space(6.0);
                egui::Grid::new("registration").num_columns(2).spacing([12.0, 6.0]).show(
                    ui,
                    |ui| {
                        ui.label("User name");
                        ui.add(egui::TextEdit::singleline(&mut form.username));
                        ui.end_row();
                        ui.label("Password");
                        ui.add(egui::TextEdit::singleline(&mut form.password).password(true));
                        ui.end_row();
                        ui.label("This machine's name");
                        ui.add(egui::TextEdit::singleline(&mut form.name));
                        ui.end_row();
                    },
                );
                ui.label(
                    egui::RichText::new(
                        "The password is not kept; the machine gets its own token.",
                    )
                    .weak(),
                );
                if let Some((text, true)) = &self.message {
                    ui.colored_label(ui.visuals().error_fg_color, text);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    cancel = ui.add_enabled(idle, egui::Button::new("Cancel")).clicked();
                    let ready = idle
                        && !form.username.trim().is_empty()
                        && !form.password.is_empty()
                        && !form.name.trim().is_empty();
                    submit = ui.add_enabled(ready, egui::Button::new("Register")).clicked();
                });
            });

        if cancel {
            self.registration = None;
        } else if submit {
            self.register(ctx);
        }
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
            Some(true) => match confirmation.action {
                Action::Run(job) => self.start(job, Some(ctx)),
                Action::Trust(fingerprint) => self.trust(fingerprint, ctx),
                Action::RemoveJob(name) => {
                    if self.edit_config(|config| config.remove_job(&name).map(|_| ())) {
                        self.note(format!("removed {name}"));
                    }
                }
            },
            Some(false) => {
                if let Some(registration) = &mut self.registration {
                    registration.submitted = false;
                }
            }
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

/// Suggests a job name for a folder: its own name, minus what is not allowed.
fn job_name_for(folder: &std::path::Path) -> String {
    let name = folder.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    name.split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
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
    fn folders_suggest_valid_job_names() {
        assert_eq!(
            job_name_for(std::path::Path::new("/home/me/My Documents (old)")),
            "my-documents-old"
        );
        assert_eq!(job_name_for(std::path::Path::new("/")), "");
    }

    #[test]
    fn long_text_is_elided_from_the_left() {
        assert_eq!(elide("short", 10), "short");
        assert_eq!(elide("abcdefghij", 5), "…ghij");
    }
}
