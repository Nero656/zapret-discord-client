use crate::{
    config::{self, Language, Settings, Storage, Theme},
    core::{
        diagnostics::{self, Finding},
        distribution::{Distribution, GameFilter, checked, ordinary, parse_version},
        lists, process, service,
    },
    error::{Error, Result},
    logging::Logs,
    state::{Button, Row, View, date, duration, tr},
    system::{native, tray::Item},
    updater::{
        archive::Prepared,
        github::{self, Catalog, GitHub, now},
    },
    window::{self, UiEvent},
};
use std::{
    cell::Cell,
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};
use windows_service::service::{ServiceStartType, ServiceState};

const LOG_LEVELS: &[&str] = &["", "TRACE", "DEBUG", "INFO", "WARN", "ERROR"];

pub enum Command {
    Navigate(i32),
    Select(String),
    Action(String),
    EntryAction(String, String),
    SetOption(String, i32),
    Filter(String),
    Edit(String),
    Zip(PathBuf),
    Resolve(bool),
    Placement((i32, i32, u32, u32)),
}

#[derive(Clone)]
pub struct Controls {
    sender: Sender<(Command, Option<Pending>)>,
    pending: Arc<AtomicBool>,
}

struct Pending(Arc<AtomicBool>);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Controls {
    pub fn send(&self, command: Command) -> bool {
        let pending = if matches!(
            command,
            Command::Action(_)
                | Command::EntryAction(_, _)
                | Command::Zip(_)
                | Command::Resolve(_)
                | Command::SetOption(_, _)
                | Command::Select(_)
        ) {
            if self.pending.swap(true, Ordering::AcqRel) {
                return true;
            }
            Some(Pending(self.pending.clone()))
        } else {
            None
        };
        self.sender.send((command, pending)).is_ok()
    }
}

enum Approval {
    Install(Prepared),
    Adopt(PathBuf),
    Settings(Settings),
    ActivateStrategy(String),
    Service(service::Command),
    RestoreList,
    IPSet,
    Official(bool),
    Exit,
}

#[derive(Clone, Copy, Default)]
enum Sort {
    #[default]
    Name,
    Favorite,
    Recent,
}

struct App {
    storage: Storage,
    settings: Settings,
    logs: Logs,
    monitor: process::Monitor,
    distribution: Option<Distribution>,
    installation_error: String,
    scm: service::Snapshot,
    external: Vec<process::Running>,
    external_error: bool,
    catalog: Catalog,
    release: Option<String>,
    github: Option<GitHub>,
    page: i32,
    strategy: Option<String>,
    sort: Sort,
    only_favorites: bool,
    list: Option<String>,
    filters: bool,
    edit_key: Option<String>,
    editor: String,
    editor_dirty: bool,
    search: String,
    severity: Option<String>,
    log_entry: Option<String>,
    findings: Vec<Finding>,
    selected_diagnostic: Option<usize>,
    approval: Option<(String, Approval)>,
    message: String,
    error: Option<String>,
    recent: VecDeque<String>,
    operation: Option<&'static str>,
    cancel: Arc<AtomicBool>,
    test: Option<native::Handle>,
    first_tray: bool,
    last_check_attempt: Option<Instant>,
    previous_notification: Option<(String, Instant)>,
    window_pending: Option<Instant>,
    quit: bool,
}

pub fn start(
    storage: Storage,
    settings: Settings,
    logs: Logs,
    warning: Option<String>,
    cancel: Arc<AtomicBool>,
) -> Controls {
    let (sender, commands) = mpsc::channel();
    std::thread::spawn(move || {
        let mut app = App::new(storage, settings, logs, cancel);
        if let Some(warning) = warning {
            app.message = app.t("config-warning").into();
            app.error = Some(warning);
        }
        app.run(commands);
    });
    Controls {
        sender,
        pending: Arc::new(AtomicBool::new(false)),
    }
}

impl App {
    fn new(storage: Storage, mut settings: Settings, logs: Logs, cancel: Arc<AtomicBool>) -> Self {
        settings.autostart = native::autostart_enabled();
        if !settings.restore_strategy {
            settings.selected = None;
        }
        let github = GitHub::new()
            .map_err(|error| tracing::warn!(%error, "GitHub client unavailable"))
            .ok();
        let catalog = Catalog::load(&github::default_cache(&storage.root)).unwrap_or_default();
        let monitor = process::Monitor::new(storage.root.join("config/managed.json"));
        let mut app = Self {
            catalog,
            github,
            monitor,
            settings,
            storage,
            logs,
            cancel,
            distribution: None,
            installation_error: String::new(),
            scm: service::zapret(),
            external: Vec::new(),
            external_error: false,
            page: 0,
            strategy: None,
            release: None,
            sort: Sort::Name,
            only_favorites: false,
            list: None,
            filters: false,
            edit_key: None,
            editor: String::new(),
            editor_dirty: false,
            search: String::new(),
            severity: None,
            log_entry: None,
            findings: Vec::new(),
            selected_diagnostic: None,
            approval: None,
            message: String::new(),
            error: None,
            recent: VecDeque::new(),
            operation: None,
            test: None,
            first_tray: true,
            last_check_attempt: None,
            previous_notification: None,
            window_pending: None,
            quit: false,
        };
        app.discover();
        app.poll();
        app
    }

    fn run(&mut self, commands: Receiver<(Command, Option<Pending>)>) {
        tracing::info!(
            version = env!("CARGO_PKG_VERSION"),
            "Zapret Manager started"
        );
        self.publish();
        let mut last_poll = Instant::now();
        while !self.quit {
            match commands.recv_timeout(Duration::from_millis(650)) {
                Ok((command, pending)) => {
                    if let Err(error) = self.handle(command) {
                        self.report(error);
                    }
                    self.publish();
                    if let Some(pending) = pending {
                        let _ = slint::invoke_from_event_loop(move || drop(pending));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if self.quit {
                break;
            }
            if last_poll.elapsed() >= Duration::from_secs(self.settings.monitor_seconds) {
                self.poll();
                self.publish();
                last_poll = Instant::now();
            }
            if self.approval.is_none()
                && self.settings.auto_check
                && self.github.is_some()
                && now().saturating_sub(self.catalog.checked_at)
                    >= u64::from(self.settings.check_hours) * 3600
                && self
                    .last_check_attempt
                    .is_none_or(|attempt| attempt.elapsed() >= Duration::from_secs(3600))
                && last_poll.elapsed() >= Duration::from_secs(1)
            {
                if let Err(error) = self.check_releases(false) {
                    tracing::warn!(%error, "Automatic release check failed");
                }
                self.publish();
            }
            if self
                .window_pending
                .is_some_and(|pending| pending.elapsed() >= Duration::from_secs(2))
            {
                self.window_pending = None;
                if let Err(error) = self.storage.save(&self.settings) {
                    tracing::warn!(%error, "Could not save window placement");
                }
            }
        }
        window::post(UiEvent::Quit);
    }

    fn t<'a>(&self, key: &'a str) -> &'a str {
        tr(&self.settings.language, key)
    }
    fn root(&self) -> PathBuf {
        self.storage.engine(&self.settings)
    }
    fn dist(&self) -> Result<&Distribution> {
        self.distribution
            .as_ref()
            .ok_or_else(|| Error::invalid(self.t("not-installed")))
    }
    fn catalog_client(&self) -> Result<&GitHub> {
        self.github
            .as_ref()
            .ok_or_else(|| Error::invalid("GitHub HTTPS client is unavailable"))
    }

    fn discover(&mut self) {
        let root = self.root();
        self.installation_error.clear();
        self.distribution = match root.try_exists() {
            Ok(false) => None,
            _ => match Distribution::inspect(&root) {
                Ok(distribution) => Some(distribution),
                Err(error) => {
                    self.installation_error = error.to_string();
                    None
                }
            },
        };
        self.strategy.clone_from(&self.settings.selected);
    }

    fn poll(&mut self) {
        let before = self.scm.state;
        self.scm = service::zapret();
        if before == Some(ServiceState::Running)
            && self.scm.state != before
            && let Some(code) = self.scm.exit_code.clone()
        {
            self.notice(&format!("{} · {code}", self.t("diag-service-off")), true);
        }
        if let Ok(true) = self.monitor.departed(self.distribution.as_ref()) {
            tracing::warn!("Managed Zapret process is no longer active");
            self.message = self.t("engine-exited").into();
            self.notice(self.t("engine-exited"), true);
        }
        match process::engine_processes() {
            Ok(results) => {
                self.external_error = false;
                self.external = results
                    .into_iter()
                    .filter(|process| {
                        self.monitor
                            .managed
                            .as_ref()
                            .is_none_or(|managed| managed.pid != process.pid)
                            && self.scm.pid != Some(process.pid)
                    })
                    .collect();
            }
            Err(error) => {
                self.external_error = true;
                tracing::debug!(%error, "Process query failed");
            }
        }
        if let Some(test) = &self.test
            && test.wait_ms(0).unwrap_or(true)
        {
            self.test = None;
            self.message = self.t("test-finished").into();
            self.notice(self.t("test-finished"), false);
        }
    }

    fn report(&mut self, error: Error) {
        let detail = error.to_string();
        self.message = format!(
            "{} · {}",
            self.t("error"),
            detail.lines().next().unwrap_or_default()
        );
        self.error = Some(format!("{detail}\n\n{}", self.t("check-recovery")));
        tracing::error!(%detail, "Operation failed");
        self.notice(&self.message.clone(), true);
    }

    fn done(&mut self, key: &str, notify: bool) {
        self.error = None;
        self.message = self.t(key).into();
        self.recent
            .push_front(format!("{}  ·  {}", date(now()), self.message));
        self.recent.truncate(6);
        tracing::info!(event = key, "Operation completed");
        if notify {
            self.notice(self.t(key), false);
        }
    }

    fn notice(&mut self, text: &str, error: bool) {
        if !error && !self.settings.notifications {
            return;
        }
        if self
            .previous_notification
            .as_ref()
            .is_some_and(|(previous, time)| {
                previous == text && time.elapsed() < Duration::from_secs(60)
            })
        {
            return;
        }
        window::post(UiEvent::Notify(text.to_owned(), error));
        self.previous_notification = Some((text.into(), Instant::now()));
    }

    fn operation<T>(
        &mut self,
        label: &'static str,
        action: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.error = None;
        self.message = self.t(label).into();
        self.operation = Some(label);
        self.publish();
        let result = action(self);
        self.operation = None;
        result
    }

    fn progress(&self) -> impl FnMut(&'static str, f32) + use<> {
        let language = self.settings.language.clone();
        move |key, progress| window::post(UiEvent::Progress(tr(&language, key).into(), progress))
    }

    fn status(&self) -> (&'static str, i32) {
        if let Some(key) = self.operation {
            return (key, 4);
        }
        match self.scm.state {
            Some(ServiceState::Running) => return ("service-running", 1),
            Some(ServiceState::StartPending) => return ("start-pending", 4),
            Some(ServiceState::StopPending) => return ("stop-pending", 4),
            _ => {}
        }
        if self.monitor.managed.is_some() {
            ("running", 1)
        } else if !self.external.is_empty() {
            ("external", 2)
        } else if self.error.is_some() || self.external_error || !self.installation_error.is_empty()
        {
            ("error", 3)
        } else if self.distribution.is_none() {
            ("not-installed", 0)
        } else {
            ("stopped", 0)
        }
    }

    fn service_status(&self) -> &str {
        if self.scm.problem.is_some() && self.scm.state.is_none() {
            return self.t("not-available");
        }
        self.t(match self.scm.state {
            None => "service-missing",
            Some(ServiceState::Running) => "running",
            Some(ServiceState::StartPending) => "start-pending",
            Some(ServiceState::StopPending) => "stop-pending",
            Some(ServiceState::Stopped) => "stopped",
            Some(_) => "paused",
        })
    }

    fn update_available(&self) -> bool {
        self.distribution
            .as_ref()
            .zip(self.catalog.latest(self.settings.prereleases))
            .and_then(|(distribution, release)| {
                parse_version(&release.tag_name)
                    .ok()
                    .map(|version| version > distribution.version)
            })
            .unwrap_or(false)
    }

    fn can_start(&self) -> bool {
        self.monitor.managed.is_none()
            && self.standalone_available()
            && self.selected_strategy().is_some()
    }

    fn can_restart(&self) -> bool {
        self.monitor.managed.is_some()
            && self.standalone_available()
            && self.selected_strategy().is_some()
    }

    fn standalone_available(&self) -> bool {
        self.scm.allows_standalone()
            && self.external.is_empty()
            && !self.external_error
            && self.test.is_none()
    }

    fn selected_strategy(&self) -> Option<&str> {
        let selection = self.settings.selected.as_deref()?;
        self.distribution
            .as_ref()?
            .strategies
            .iter()
            .any(|entry| entry.compatible && entry.filename == selection)
            .then_some(selection)
    }

    fn set_choice(&mut self, name: String) -> Result<()> {
        if !self
            .dist()?
            .strategies
            .iter()
            .any(|strategy| strategy.filename == name && strategy.compatible)
        {
            return Err(Error::invalid(self.t("unsupported")));
        }
        let mut settings = self.settings.clone();
        settings.selected = Some(name.clone());
        self.storage.save(&settings)?;
        self.settings = settings;
        self.strategy = Some(name);
        Ok(())
    }

    fn handle(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Navigate(page) => self.navigate(page),
            Command::Filter(value) => {
                self.search = value;
                if self.page == 6
                    && self.log_entry.as_ref().is_some_and(|line| {
                        !matches_log(line, self.severity.as_deref(), &self.search.to_lowercase())
                    })
                {
                    self.log_entry = None;
                }
            }
            Command::Edit(value) => {
                self.editor = value;
                self.editor_dirty = true;
            }
            Command::Placement(value) if self.settings.restore_window => {
                if self.settings.window != Some(value) && value.2 >= 450 && value.3 >= 300 {
                    self.settings.window = Some(value);
                    self.window_pending = Some(Instant::now());
                }
            }
            Command::Placement(_) => {}
            Command::Select(key) => self.select(&key)?,
            Command::Action(key) => self.action(&key)?,
            Command::EntryAction(action, key) => self.entry_action(&action, &key)?,
            Command::SetOption(key, index) if self.approval.is_none() => {
                self.set_option(&key, index)?;
            }
            Command::SetOption(_, _) => {}
            Command::Zip(path) if self.approval.is_none() => self.stage(path, None)?,
            Command::Zip(_) => return Err(Error::invalid(self.t("pending-confirmation"))),
            Command::Resolve(confirmed) => {
                if let Some((_, approval)) = self.approval.take() {
                    if confirmed {
                        self.apply(approval)?;
                    } else {
                        self.done("no-change", false);
                    }
                }
            }
        }
        Ok(())
    }

    fn navigate(&mut self, page: i32) {
        if (0..8).contains(&page) && self.approval.is_none() {
            self.page = page;
            self.search.clear();
            self.edit_key = None;
            self.editor_dirty = false;
            if page == 4
                && !self.filters
                && let Some(list) = self.list.as_ref()
                && let Ok(text) = self.dist().and_then(|dist| lists::read(dist, list))
            {
                self.editor = text;
            }
        }
    }

    fn select(&mut self, key: &str) -> Result<()> {
        if self.approval.is_some() {
            return Ok(());
        }
        match self.page {
            1 => self.strategy = Some(key.into()),
            2 => self.release = Some(key.into()),
            4 if self.filters => {
                if let Some(mode) = key.strip_prefix("mode:") {
                    if self.edit_key.as_deref() == Some("game") {
                        let ranges = self
                            .editor
                            .split_once('\n')
                            .map_or("", |(_, ranges)| ranges);
                        self.editor = format!("{mode}\n{ranges}");
                    } else {
                        self.editor = mode.into();
                    }
                    self.editor_dirty = true;
                } else {
                    self.edit_filter(key)?;
                }
            }
            4 => {
                self.editor = lists::read(self.dist()?, key)?;
                self.editor_dirty = false;
                self.list = Some(key.into());
            }
            5 => {
                let selected = key.parse().ok();
                self.selected_diagnostic =
                    selected.filter(|index| Some(*index) != self.selected_diagnostic);
            }
            6 => self.log_entry = self.filtered_logs().into_iter().find(|line| line == key),
            7 => self.edit_setting(key)?,
            _ => {}
        }
        Ok(())
    }

    fn entry_action(&mut self, action: &str, key: &str) -> Result<()> {
        if self.approval.is_some() {
            return Ok(());
        }
        let action = if action == "favorite-on" {
            "favorite"
        } else {
            action
        };
        let valid = match (self.page, action) {
            (1, "select" | "favorite") => self.distribution.as_ref().is_some_and(|distribution| {
                distribution.strategies.iter().any(|entry| {
                    entry.filename == key && (action == "favorite" || entry.compatible)
                })
            }),
            (2, "download") => {
                self.test.is_none()
                    && self
                        .catalog
                        .select(self.settings.prereleases)
                        .any(|release| {
                            release.tag_name == key
                                && release.assets.iter().any(|asset| asset.is_zip())
                        })
            }
            (6, "copy-log") => true,
            _ => false,
        };
        if valid {
            self.select(key)?;
            self.action(action)?;
        }
        Ok(())
    }

    fn action(&mut self, key: &str) -> Result<()> {
        if self.approval.is_some() {
            return Ok(());
        }
        match key {
            "start" => self.start_engine(false)?,
            "restart" => self.start_engine(true)?,
            "stop" => {
                self.operation("stopping", |app| app.monitor.stop())?;
                self.poll();
                self.done("engine-stopped", false);
            }
            "check" => self.check_releases(true)?,
            "choose-strategy" => self.navigate(1),
            "diagnostics" => self.navigate(5),
            "open-folder" => self.open_path(&self.root())?,
            "data-folder" => self.open_path(&self.storage.root)?,
            "open-logs" => self.open_path(&self.storage.root.join("logs"))?,
            "release-page" => {
                let url = self
                    .selected_release()
                    .and_then(|release| {
                        parse_version(&release.tag_name)
                            .ok()
                            .map(|_| format!("{}/tag/{}", github::RELEASES, release.tag_name))
                    })
                    .unwrap_or_else(|| github::RELEASES.into());
                native::shell(url.as_ref(), &[], None, false, false, false)?;
            }
            "import-zip" => {
                if let Some(file) = rfd::FileDialog::new()
                    .set_title(self.t("import-zip"))
                    .add_filter(self.t("zip-format"), &["zip"])
                    .pick_file()
                {
                    self.stage(file, None)?;
                }
            }
            "download" => self.download()?,
            "refresh" => {
                self.discover();
                self.poll();
            }
            "select" | "activate" => {
                let name = self
                    .strategy
                    .clone()
                    .ok_or_else(|| Error::invalid(self.t("choose-strategy")))?;
                if key == "activate" {
                    self.poll();
                }
                if key == "activate" && self.monitor.managed.is_some() {
                    self.approval = Some((
                        format!("{}\n\n{name}", self.t("confirm-strategy-restart")),
                        Approval::ActivateStrategy(name),
                    ));
                } else {
                    self.set_choice(name)?;
                    if key == "activate" {
                        self.start_engine(self.monitor.managed.is_some())?;
                    } else {
                        self.done("saved", false);
                    }
                }
            }
            "service-location" => {
                self.navigate(7);
                self.choose_location(false)?;
            }
            "favorite" => {
                if let Some(name) = self.strategy.clone() {
                    if !self.settings.favorites.remove(&name) {
                        self.settings.favorites.insert(name);
                    }
                    self.storage.save(&self.settings)?;
                }
            }
            "only-favorites" if self.page == 1 => self.only_favorites = !self.only_favorites,
            "filters" | "view-lists" => {
                self.filters = key == "filters";
                self.edit_key = None;
                self.search.clear();
                if !self.filters
                    && let Some(name) = self.list.as_ref()
                {
                    self.editor = lists::read(self.dist()?, name)?;
                }
            }
            "save-list" => {
                let list = self
                    .list
                    .as_deref()
                    .ok_or_else(|| Error::invalid(self.t("select-list")))?;
                lists::save(self.dist()?, list, &self.editor, true)?;
                self.editor_dirty = false;
                self.done("list-saved", false);
            }
            "restore-list" => self.ask("restore-list-confirm", Approval::RestoreList),
            "import-text" => {
                if let Some(file) = rfd::FileDialog::new()
                    .set_title(self.t("import-text"))
                    .add_filter("TXT", &["txt"])
                    .pick_file()
                {
                    self.editor = lists::read_text(&file)?;
                    self.editor_dirty = true;
                }
            }
            "export-list" => {
                let name = self.list.as_deref().unwrap_or("list.txt").to_owned();
                self.export(&self.editor.clone(), &name, "txt")?;
            }
            "save-filter" => self.save_filter()?,
            "update-ipset" => self.ask("update-ipset-confirm", Approval::IPSet),
            "official-tool" => self.ask("official-tool-confirm", Approval::Official(false)),
            "official-tests" => self.ask("test-confirm", Approval::Official(true)),
            "run-diagnostics" => {
                self.findings =
                    self.operation("run-diagnostics", |app| Ok(diagnostics::run(&app.root())))?;
                self.selected_diagnostic = None;
                self.message.clear();
            }
            "export-report" => {
                let report = self
                    .findings
                    .iter()
                    .map(|finding| {
                        format!(
                            "[{}] {} · {}",
                            self.t(finding.level.key()),
                            self.t(finding.title),
                            self.t(finding.description)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\r\n");
                self.export(&report, "zapret-diagnostics.txt", "txt")?;
            }
            "copy-log" => {
                if let Some(text) = self.log_entry.clone() {
                    self.copy(text)?;
                }
            }
            "copy-error" => {
                if let Some(text) = self.error.clone() {
                    self.copy(text)?;
                }
            }
            "export-logs" => self.export(
                &self.filtered_logs().join("\r\n"),
                "zapret-manager.jsonl",
                "jsonl",
            )?,
            "clear-display" => {
                self.logs.clear();
                self.log_entry = None;
            }
            "choose-location" | "new-location" => self.choose_location(key == "new-location")?,
            "download-dir" => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title(self.t("download-dir"))
                    .pick_folder()
                {
                    ordinary(&path, true)?;
                    let mut settings = self.settings.clone();
                    settings.download_directory = Some(path);
                    self.replace_settings(settings)?;
                }
            }
            "save-setting" => self.set_numeric()?,
            "export-settings" => self.export(
                &serde_json::to_string_pretty(&self.settings)?,
                "zapret-settings.json",
                "json",
            )?,
            "import-settings" => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title(self.t("import-settings"))
                    .add_filter("JSON", &["json"])
                    .pick_file()
                {
                    let settings = Settings::parse(&config::read_bounded(&path, 512 * 1024)?)?;
                    self.ask("import-settings-confirm", Approval::Settings(settings));
                }
            }
            "reset" => {
                let settings = Settings {
                    installation: self.settings.installation.clone(),
                    ..Default::default()
                };
                self.ask("reset-confirm", Approval::Settings(settings));
            }
            "exit" => {
                if self.settings.stop_on_exit && self.monitor.managed.is_some() {
                    self.ask("exit-confirm", Approval::Exit);
                } else {
                    self.finish_exit()?;
                }
            }
            "tray-first" if self.first_tray => {
                self.first_tray = false;
                self.notice(self.t("tray-first"), false);
            }
            "tray-first" => {}
            _ if key.starts_with("svc-") => {
                let action = service::Command::parse(&key[4..])
                    .ok_or_else(|| Error::invalid("Unknown service action"))?;
                self.ask("service-confirm", Approval::Service(action));
            }
            _ if key.starts_with("select:") => self.set_choice(key[7..].to_owned())?,
            _ => {}
        }
        Ok(())
    }

    fn ask(&mut self, key: &str, approval: Approval) {
        self.approval = Some((self.t(key).into(), approval));
    }

    fn apply(&mut self, approval: Approval) -> Result<()> {
        match approval {
            Approval::Install(prepared) => self.install(prepared)?,
            Approval::Adopt(path) => {
                self.ensure_switchable()?;
                Distribution::inspect(&path)?;
                let mut settings = self.settings.clone();
                settings.installation = Some(path);
                self.replace_settings(settings)?;
                self.done("folder-changed", false);
            }
            Approval::Settings(settings) => self.replace_settings(settings)?,
            Approval::ActivateStrategy(name) => {
                self.poll();
                if !self.standalone_available() {
                    return Err(Error::invalid(self.t("engine-conflict")));
                }
                self.set_choice(name)?;
                self.start_engine(self.monitor.managed.is_some())?;
            }
            Approval::Service(action) => {
                self.operation("busy", |app| {
                    let dist = app.dist()?;
                    service::manage(action, dist, app.selected_strategy())
                })?;
                self.poll();
                self.done("service-done", true);
            }
            Approval::RestoreList => {
                let list = self
                    .list
                    .as_deref()
                    .ok_or_else(|| Error::invalid(self.t("select-list")))?;
                self.editor = lists::restore(self.dist()?, list)?;
                self.editor_dirty = false;
                self.done("list-saved", false);
            }
            Approval::IPSet => {
                let data = self.operation("busy", |app| app.catalog_client()?.ipset())?;
                lists::set_ipset(self.dist()?, "loaded", Some(&data))?;
                self.done("filters-saved", true);
            }
            Approval::Official(test) => self.official(test)?,
            Approval::Exit => {
                self.operation("stopping", |app| app.monitor.stop())?;
                self.finish_exit()?;
            }
        }
        Ok(())
    }

    fn finish_exit(&mut self) -> Result<()> {
        self.storage.save(&self.settings)?;
        self.quit = true;
        Ok(())
    }

    fn start_engine(&mut self, restart: bool) -> Result<()> {
        self.poll();
        if !self.standalone_available() {
            return Err(Error::invalid(self.t("engine-conflict")));
        }
        let distribution = self.dist()?.clone();
        let strategy = self
            .selected_strategy()
            .ok_or_else(|| Error::invalid(self.t("choose-strategy")))?
            .to_owned();
        if restart {
            self.operation("stopping", |app| app.monitor.stop())?;
        }
        self.operation("starting", |app| {
            app.monitor.start(&distribution, &strategy)
        })?;
        self.settings.activations.insert(strategy, now());
        self.storage.save(&self.settings)?;
        self.poll();
        self.done("engine-started", false);
        Ok(())
    }

    fn stage(&mut self, path: PathBuf, digest: Option<String>) -> Result<()> {
        if !crate::system::instance::zip_path(&path) {
            return Err(Error::invalid(self.t("zip-format")).at_step(self.t("validating")));
        }
        let digest = digest.or_else(|| {
            self.catalog
                .matching_asset(&path)
                .and_then(|asset| asset.digest.clone())
        });
        let destination = self.root();
        let stage = Cell::new("validating");
        let mut advance = self.progress();
        let archive = self
            .operation("updating", |_| {
                Prepared::from_zip(&path, &destination, digest.as_deref(), |key, progress| {
                    stage.set(key);
                    advance(key, progress);
                })
            })
            .map_err(|error| error.at_step(self.t(stage.get())))?;
        let current = self
            .distribution
            .as_ref()
            .map(|dist| dist.version.to_string())
            .unwrap_or_else(|| "—".into());
        let downgrade = self
            .distribution
            .as_ref()
            .is_some_and(|dist| dist.version > archive.distribution.version);
        let trust = self.t(if archive.verified {
            "archive-verified"
        } else {
            "archive-unverified"
        });
        let mut review = format!(
            "{}\n\n{}\n{} · {} KiB\n{} · {}\n{} · {}\n{} · {}\nSHA-256 · {}\n{}\n\n{}",
            self.t("review-archive"),
            archive.filename,
            self.t("archive-size"),
            archive.size.div_ceil(1024),
            self.t("archive-version"),
            archive.distribution.version,
            self.t("installed"),
            current,
            self.t("location"),
            archive.destination.display(),
            archive.sha256,
            trust,
            self.t("archive-confirm"),
        );
        if downgrade {
            review.push_str(&format!("\n{}", self.t("downgrade-confirm")));
        }
        self.message.clear();
        self.approval = Some((review, Approval::Install(archive)));
        Ok(())
    }

    fn install(&mut self, prepared: Prepared) -> Result<()> {
        self.poll();
        if self.scm.uses_directory(&prepared.destination)
            || (self.scm.problem.is_some() && self.distribution.is_some())
        {
            return Err(Error::invalid(self.t("service-update-blocked")));
        }
        if !self.external.is_empty() || self.external_error || self.test.is_some() {
            return Err(Error::invalid(self.t("engine-conflict")));
        }
        let previous = self.distribution.clone();
        let active = self
            .monitor
            .managed
            .as_ref()
            .map(|identity| identity.strategy.clone());
        let mut progress = self.progress();
        let stage = Cell::new("stop-modes");
        self.operation("updating", |app| {
            progress("stop-modes", 0.43);
            app.monitor.stop()?;
            let result = prepared.activate(
                app.settings.backup_retention,
                |key, value| {
                    stage.set(key);
                    progress(key, value);
                },
                |distribution| {
                    if let Some(strategy) = active.as_ref().filter(|strategy| {
                        distribution
                            .strategies
                            .iter()
                            .any(|item| item.filename == **strategy && item.compatible)
                    }) {
                        app.monitor.start(distribution, strategy)?;
                    }
                    Ok(())
                },
            );
            if let Err(operation) = result {
                if matches!(operation, Error::Rollback { .. }) {
                    return Err(operation);
                }
                if let (Some(distribution), Some(strategy)) = (&previous, &active)
                    && let Err(rollback) = app.monitor.start(distribution, strategy)
                {
                    return Err(Error::Rollback {
                        operation: operation.to_string(),
                        rollback: rollback.to_string(),
                    });
                }
                if previous.is_some() {
                    app.notice(app.t("rollback-done"), false);
                }
                return Err(operation);
            }
            Ok(())
        })
        .map_err(|error| error.at_step(self.t(stage.get())))?;
        self.discover();
        self.poll();
        self.list = None;
        self.edit_key = None;
        self.done(
            if previous.is_some() {
                "update-done"
            } else {
                "install-done"
            },
            true,
        );
        if self.settings.selected.is_some() && self.selected_strategy().is_none() {
            self.message = self.t("choose-replacement").into();
            self.notice(self.t("choose-replacement"), false);
        }
        Ok(())
    }

    fn check_releases(&mut self, manual: bool) -> Result<()> {
        self.last_check_attempt = Some(Instant::now());
        let found = |app: &mut Self| {
            app.catalog_client()?
                .fetch(&github::default_cache(&app.storage.root))
        };
        self.catalog = if manual {
            self.operation("check", found)?
        } else {
            found(self)?
        };
        if manual {
            self.done("check-done", false);
        }
        if self.update_available() {
            self.notice(self.t("update-available"), false);
        }
        Ok(())
    }

    fn selected_release(&self) -> Option<&github::Release> {
        self.release
            .as_ref()
            .and_then(|tag| {
                self.catalog
                    .select(self.settings.prereleases)
                    .find(|release| &release.tag_name == tag)
            })
            .or_else(|| self.catalog.latest(self.settings.prereleases))
    }

    fn download(&mut self) -> Result<()> {
        let release = self
            .selected_release()
            .cloned()
            .ok_or_else(|| Error::invalid(self.t("no-releases")))?;
        let asset = release
            .assets
            .iter()
            .find(|asset| asset.is_zip())
            .cloned()
            .ok_or_else(|| Error::invalid(self.t("no-asset")))?;
        let directory = self
            .settings
            .download_directory
            .clone()
            .unwrap_or_else(|| self.storage.root.join("cache"));
        ordinary(&directory, true)?;
        self.cancel.store(false, Ordering::Relaxed);
        let mut last = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let language = self.settings.language.clone();
        let result = self.operation("downloading", |app| {
            app.catalog_client()?
                .download(&release, &asset, &directory, &app.cancel, |progress| {
                    if last.elapsed() >= Duration::from_millis(90) || progress >= 1.0 {
                        window::post(UiEvent::Progress(
                            tr(&language, "downloading").into(),
                            progress,
                        ));
                        last = Instant::now();
                    }
                })
        });
        if self.cancel.swap(false, Ordering::Relaxed) {
            self.done("cancelled", false);
            return Ok(());
        }
        let file = result?;
        let saved = directory.join(&asset.name);
        let stage_path = match file.persist_noclobber(&saved) {
            Ok(_) => saved,
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                error.file.keep().map_err(|error| error.error)?.1
            }
            Err(error) => return Err(error.error.into()),
        };
        self.done("downloaded", false);
        self.stage(stage_path, asset.digest)
    }

    fn edit_filter(&mut self, key: &str) -> Result<()> {
        let distribution = self.dist()?;
        self.editor = match key {
            "game" => {
                let game = distribution.game()?;
                format!("{}\n{}\n{}", game.mode, game.tcp, game.udp)
            }
            "ipset" => lists::ipset_mode(distribution)?.into(),
            "youtube" => distribution.youtube_mode()?,
            "upstream-check" => {
                distribution.set_upstream_updates(!distribution.upstream_updates()?)?;
                self.done("filters-saved", false);
                return Ok(());
            }
            _ => return Ok(()),
        };
        self.edit_key = Some(key.into());
        self.editor_dirty = false;
        Ok(())
    }

    fn save_filter(&mut self) -> Result<()> {
        let distribution = self.dist()?;
        match self.edit_key.as_deref() {
            Some("game") => {
                let mut lines = self.editor.lines().map(str::trim);
                let mut filter = GameFilter {
                    mode: lines.next().unwrap_or_default().into(),
                    ..GameFilter::default()
                };
                if let Some(value) = lines.next() {
                    filter.tcp = value.into();
                }
                if let Some(value) = lines.next() {
                    filter.udp = value.into();
                }
                distribution.set_game(&filter)?;
            }
            Some("ipset") => lists::set_ipset(distribution, self.editor.trim(), None)?,
            Some("youtube") => distribution.set_youtube_mode(self.editor.trim())?,
            _ => return Ok(()),
        }
        self.editor_dirty = false;
        self.done("filters-saved", false);
        Ok(())
    }

    fn ensure_switchable(&mut self) -> Result<()> {
        self.poll();
        if self.monitor.managed.is_some() || self.test.is_some() {
            return Err(Error::invalid(self.t("engine-conflict")));
        }
        Ok(())
    }

    fn choose_location(&mut self, destination: bool) -> Result<()> {
        let Some(path) = rfd::FileDialog::new()
            .set_title(self.t(if destination {
                "new-location"
            } else {
                "choose-location"
            }))
            .pick_folder()
        else {
            return Ok(());
        };
        self.ensure_switchable()?;
        if destination {
            let path = path.join("zapret-engine");
            let mut settings = self.settings.clone();
            settings.installation = Some(path);
            self.replace_settings(settings)?;
            self.done("folder-changed", false);
        } else {
            Distribution::inspect(&path)?;
            self.approval = Some((
                format!("{}\n\n{}", self.t("folder-confirm"), path.display()),
                Approval::Adopt(path),
            ));
        }
        Ok(())
    }

    fn replace_settings(&mut self, settings: Settings) -> Result<()> {
        if self.settings.installation != settings.installation {
            self.ensure_switchable()?;
            if let Some(path) = &settings.installation {
                crate::updater::archive::validate_destination(path)?;
            }
        }
        let previous = self.settings.clone();
        self.settings = settings;
        if let Err(error) = self.save_settings() {
            self.settings = previous;
            return Err(error);
        }
        self.discover();
        Ok(())
    }

    fn save_settings(&mut self) -> Result<()> {
        let before = native::autostart_enabled();
        if before != self.settings.autostart {
            native::autostart(self.settings.autostart)?;
        }
        if let Err(error) = self.storage.save(&self.settings) {
            if before != self.settings.autostart {
                let _ = native::autostart(before);
            }
            return Err(error);
        }
        self.logs
            .configure(self.settings.log_retention, &self.settings.log_level);
        self.done("saved", false);
        Ok(())
    }

    fn set_option(&mut self, key: &str, index: i32) -> Result<()> {
        if self.page == 1 && key == "strategy-sort" {
            self.sort = match index {
                1 => Sort::Favorite,
                2 => Sort::Recent,
                _ => Sort::Name,
            };
            return Ok(());
        }
        if self.page == 6 && key == "severity" {
            if let Some(level) = usize::try_from(index)
                .ok()
                .and_then(|index| LOG_LEVELS.get(index))
            {
                self.severity = (!level.is_empty()).then(|| (*level).into());
                self.log_entry = None;
            }
            return Ok(());
        }
        if self.page != 7 {
            return Ok(());
        }
        let mut settings = self.settings.clone();
        let checked = index == 1;
        match (key, index) {
            ("language", 0) => settings.language = Language::Russian,
            ("language", 1) => settings.language = Language::English,
            ("theme", 0) => settings.theme = Theme::Dark,
            ("theme", 1) => settings.theme = Theme::Light,
            ("theme", 2) => settings.theme = Theme::System,
            ("autostart", 0..=1) => settings.autostart = checked,
            ("start-minimized", 0..=1) => settings.start_minimized = checked,
            ("close-to-tray", 0..=1) => settings.close_to_tray = checked,
            ("stop-on-exit", 0..=1) => settings.stop_on_exit = checked,
            ("restore-window", 0..=1) => settings.restore_window = checked,
            ("restore-strategy", 0..=1) => settings.restore_strategy = checked,
            ("automatic", 0..=1) => settings.auto_check = checked,
            ("notify", 0..=1) => settings.notifications = checked,
            ("include-pre", 0..=1) => settings.prereleases = checked,
            _ => return Ok(()),
        }
        self.replace_settings(settings)
    }

    fn edit_setting(&mut self, key: &str) -> Result<()> {
        let previous = self.settings.clone();
        let value = match key {
            "log-level" => {
                let levels = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"];
                let index = levels
                    .iter()
                    .position(|level| *level == self.settings.log_level)
                    .unwrap_or(1);
                self.settings.log_level = levels[(index + 1) % levels.len()].into();
                None
            }
            "download-dir" => return self.action("download-dir"),
            "operating-mode" => {
                self.navigate(3);
                return Ok(());
            }
            "location" => return self.choose_location(false),
            "check-hours" => Some(self.settings.check_hours.to_string()),
            "backup-count" => Some(self.settings.backup_retention.to_string()),
            "log-retention" => Some(self.settings.log_retention.to_string()),
            "monitor-seconds" => Some(self.settings.monitor_seconds.to_string()),
            _ => return Ok(()),
        };
        if let Some(value) = value {
            self.edit_key = Some(key.into());
            self.editor = value;
            self.editor_dirty = false;
        } else {
            let result = self.save_settings();
            if result.is_err() {
                self.settings = previous;
            }
            result?;
        }
        Ok(())
    }

    fn set_numeric(&mut self) -> Result<()> {
        let mut settings = self.settings.clone();
        let value = self
            .editor
            .trim()
            .parse::<u32>()
            .map_err(|_| Error::invalid("Enter a whole number"))?;
        match self.edit_key.as_deref() {
            Some("check-hours") => settings.check_hours = value,
            Some("backup-count") => settings.backup_retention = value as usize,
            Some("log-retention") => settings.log_retention = value as usize,
            Some("monitor-seconds") => settings.monitor_seconds = u64::from(value),
            _ => return Ok(()),
        }
        Settings::parse(&serde_json::to_vec(&settings)?)?;
        self.replace_settings(settings)?;
        self.edit_key = None;
        self.editor_dirty = false;
        Ok(())
    }

    fn official(&mut self, test: bool) -> Result<()> {
        if self.test.is_some() {
            return Err(Error::invalid(self.t("test-running")));
        }
        let dist = self.dist()?;
        let root = dist.root.clone();
        let system = native::system_directory()?;
        if test {
            if !process::engine_processes()?.is_empty()
                || self
                    .scm
                    .state
                    .is_some_and(|state| state != ServiceState::Stopped)
            {
                return Err(Error::invalid(self.t("engine-conflict")));
            }
            let script = checked(&root, Path::new("utils/test zapret.ps1"), false)?;
            let exe = system.join("WindowsPowerShell/v1.0/powershell.exe");
            self.test = native::shell(
                exe.as_os_str(),
                &["-NoProfile".into(), "-File".into(), script.into_os_string()],
                Some(&root),
                false,
                false,
                true,
            )?;
            self.message = self.t("test-running").into();
        } else {
            checked(&root, Path::new("service.bat"), false)?;
            let exe = system.join("cmd.exe");
            native::shell(
                exe.as_os_str(),
                &[
                    "/D".into(),
                    "/V:OFF".into(),
                    "/C".into(),
                    ".\\service.bat".into(),
                ],
                Some(&root),
                false,
                false,
                false,
            )?;
        }
        Ok(())
    }

    fn open_path(&self, path: &Path) -> Result<()> {
        ordinary(path, true)?;
        native::shell(path.as_os_str(), &[], None, false, false, false)?;
        Ok(())
    }

    fn export(&mut self, text: &str, name: &str, extension: &str) -> Result<()> {
        if let Some(path) = rfd::FileDialog::new()
            .set_title(self.t("export"))
            .set_file_name(name)
            .add_filter(extension, &[extension])
            .save_file()
        {
            config::atomic_write(&path, text.as_bytes())?;
            self.done("exported", false);
        }
        Ok(())
    }

    fn copy(&mut self, text: String) -> Result<()> {
        arboard::Clipboard::new()
            .and_then(|mut clipboard| clipboard.set_text(text))
            .map_err(|error| Error::invalid(error.to_string()))?;
        self.message = self.t("copied").into();
        Ok(())
    }

    fn filtered_logs(&self) -> Vec<String> {
        let needle = self.search.to_lowercase();
        self.logs
            .recent()
            .into_iter()
            .rev()
            .filter(|line| matches_log(line, self.severity.as_deref(), &needle))
            .collect()
    }

    fn publish(&self) {
        let (status, mut tone) = self.status();
        if tone == 0 && self.update_available() {
            tone = 2;
        }
        let pid = self
            .monitor
            .managed
            .as_ref()
            .map(|identity| identity.pid)
            .or(self.scm.pid)
            .or_else(|| self.external.first().map(|process| process.pid));
        let strategy = self
            .monitor
            .managed
            .as_ref()
            .map(|identity| identity.strategy.clone())
            .or_else(|| self.scm.strategy.clone())
            .or_else(|| self.settings.selected.clone())
            .unwrap_or_default();
        let installed = self
            .distribution
            .as_ref()
            .map(|dist| dist.version.to_string())
            .unwrap_or_default();
        let mut view = View {
            language: self.settings.language.clone(),
            page: self.page,
            light: self.settings.theme == Theme::Light
                || (self.settings.theme == Theme::System && !native::dark_mode()),
            close_to_tray: self.settings.close_to_tray,
            restore_window: self.settings.restore_window,
            tone,
            busy: self.operation.is_some(),
            status: self.t(status).into(),
            service_status: self.service_status().into(),
            installed,
            strategy,
            latest: self
                .catalog
                .latest(self.settings.prereleases)
                .map(|release| release.tag_name.clone())
                .unwrap_or_default(),
            uptime: self
                .monitor
                .managed
                .as_ref()
                .map(process::Identity::uptime)
                .or_else(|| pid.and_then(process::uptime))
                .map(duration)
                .unwrap_or_default(),
            summary: pid.map_or_else(String::new, |pid| format!("{} · {pid}", self.t("pid"))),
            activity: self.recent.iter().cloned().collect::<Vec<_>>().join("\n"),
            message: self.message.clone(),
            error: self.error.is_some(),
            technical: self.error.clone().unwrap_or_default(),
            confirmation: self
                .approval
                .as_ref()
                .map(|(message, _)| message.clone())
                .unwrap_or_default(),
            tray: self.tray_menu(),
            ..Default::default()
        };
        match self.page {
            0 => self.dashboard(&mut view),
            1 => self.strategies_view(&mut view),
            2 => self.updates_view(&mut view),
            3 => self.service_view(&mut view),
            4 => self.lists_view(&mut view),
            5 => self.diagnostics_view(&mut view),
            6 => self.logs_view(&mut view),
            7 => self.settings_view(&mut view),
            _ => {}
        }
        if self.operation.is_some() {
            for button in &mut view.actions {
                button.enabled = false;
                button.primary = false;
            }
            if self.operation == Some("downloading") {
                view.actions.insert(
                    0,
                    self.button("cancel-download", "cancel-download", true, true),
                );
                view.progress = Some(0.0);
            }
            if self.operation == Some("updating") {
                view.progress = Some(0.0);
            }
        }
        window::post(UiEvent::View(Box::new(view)));
    }

    fn button(&self, label: &str, key: &str, enabled: bool, primary: bool) -> Button {
        Button {
            label: self.t(label).into(),
            key: key.into(),
            enabled,
            primary,
        }
    }

    fn dashboard(&self, view: &mut View) {
        view.strategy = self.settings.selected.clone().unwrap_or_default();
        let last = if self.catalog.checked_at == 0 {
            "—".into()
        } else {
            date(self.catalog.checked_at)
        };
        view.details = format!(
            "{}\n{} · {}",
            self.root().display(),
            self.t("last-check"),
            last
        );
        if self.update_available() {
            view.subtitle = self.t("update-available").into();
        }
        if !self.installation_error.is_empty() {
            view.details
                .push_str(&format!("\n{}", self.installation_error));
        }
        for process in &self.external {
            let image = process.exe.as_ref().map_or_else(
                || self.t("not-available").into(),
                |exe| exe.display().to_string(),
            );
            view.details
                .push_str(&format!("\n{} {} · {image}", self.t("pid"), process.pid));
        }
        if self.settings.selected.is_some() && self.selected_strategy().is_none() {
            view.details
                .push_str(&format!("\n{}", self.t("choose-replacement")));
        }
        let managed = self.monitor.managed.is_some();
        let service_running = self.scm.state == Some(ServiceState::Running);
        let controls_service = service_running
            && self
                .distribution
                .as_ref()
                .is_some_and(|dist| self.scm.belongs_to(dist));
        if self.operation.is_none() && service_running && self.scm.pid.is_some() {
            view.status = self.t("running").into();
        }
        view.actions.extend([
            self.button("start", "start", self.can_start(), true),
            self.button(
                "stop",
                if controls_service { "svc-stop" } else { "stop" },
                managed || controls_service,
                false,
            ),
            self.button(
                "restart",
                if controls_service {
                    "svc-restart"
                } else {
                    "restart"
                },
                self.can_restart()
                    || controls_service
                        && self.external.is_empty()
                        && !self.external_error
                        && self.test.is_none(),
                false,
            ),
            self.button(
                "choose-strategy",
                "choose-strategy",
                self.distribution.is_some(),
                false,
            ),
            self.button(
                "import-zip",
                "import-zip",
                self.test.is_none(),
                self.distribution.is_none(),
            ),
            self.button("check", "check", true, false),
            self.button(
                "open-folder",
                "open-folder",
                self.distribution.is_some(),
                false,
            ),
            self.button("diagnostics", "diagnostics", true, false),
        ]);
    }

    fn strategies_view(&self, view: &mut View) {
        view.search = Some(self.search.clone());
        view.strategy_sort = match self.sort {
            Sort::Name => 0,
            Sort::Favorite => 1,
            Sort::Recent => 2,
        };
        view.only_favorites = self.only_favorites;
        view.headings = self.headings([
            "strategy",
            "compatibility-label",
            "status-label",
            "actions-label",
        ]);
        let mut compatible = false;
        let query = self.search.to_lowercase();
        if let Some(distribution) = &self.distribution {
            let service_strategy = self.scm.strategy.as_deref().filter(|_| {
                self.scm.state == Some(ServiceState::Running) && self.scm.belongs_to(distribution)
            });
            let mut rows: Vec<_> = distribution.strategies.iter().collect();
            match self.sort {
                Sort::Favorite => {
                    rows.sort_by_key(|row| !self.settings.favorites.contains(&row.filename))
                }
                Sort::Recent => rows.sort_by_key(|row| {
                    std::cmp::Reverse(
                        self.settings
                            .activations
                            .get(&row.filename)
                            .copied()
                            .unwrap_or(0),
                    )
                }),
                Sort::Name => {}
            }
            for entry in rows {
                let selected = self.strategy.as_ref() == Some(&entry.filename);
                compatible |= selected && entry.compatible;
                let active = self
                    .monitor
                    .managed
                    .as_ref()
                    .is_some_and(|identity| identity.strategy == entry.filename)
                    || service_strategy == Some(entry.title.as_str());
                let favorite = self.settings.favorites.contains(&entry.filename);
                if (!self.only_favorites || favorite)
                    && entry.filename.to_lowercase().contains(&query)
                {
                    let chosen = self.settings.selected.as_ref() == Some(&entry.filename);
                    let mut status = match (active, chosen) {
                        (true, true) => format!("{} · {}", self.t("active"), self.t("selected")),
                        (true, false) => self.t("active").into(),
                        (false, true) => self.t("selected").into(),
                        _ => self.t("not-active").into(),
                    };
                    if let Some(activation) = self.settings.activations.get(&entry.filename) {
                        status.push_str(&format!(" · {}", date(*activation)));
                    }
                    view.rows.push(
                        Row::new(&entry.title, "", &entry.filename, selected)
                            .columns(
                                &entry.filename,
                                self.t(if entry.compatible {
                                    "compatible"
                                } else {
                                    "unsupported"
                                }),
                            )
                            .badge(
                                status,
                                if active {
                                    1
                                } else if chosen {
                                    4
                                } else {
                                    0
                                },
                            )
                            .actions([
                                self.button(
                                    if chosen { "selected" } else { "select" },
                                    "select",
                                    entry.compatible && !chosen,
                                    false,
                                ),
                                self.button(
                                    if favorite {
                                        "remove-favorite"
                                    } else {
                                        "add-favorite"
                                    },
                                    if favorite { "favorite-on" } else { "favorite" },
                                    true,
                                    false,
                                ),
                            ]),
                    );
                }
            }
        }
        if view.rows.is_empty() {
            view.details = self
                .t(if self.distribution.is_some() {
                    "empty"
                } else {
                    "not-installed"
                })
                .into();
        } else if let Some(selected) = view.rows.iter().find(|row| row.selected) {
            view.details = format!("{} · {}", self.t("filename"), selected.second);
        }
        view.actions.extend([
            self.button("select", "select", compatible, true),
            self.button(
                "activate",
                "activate",
                compatible && self.standalone_available(),
                false,
            ),
            self.button("refresh", "refresh", true, false),
        ]);
    }

    fn updates_view(&self, view: &mut View) {
        view.headings = self.headings([
            "version-label",
            "published",
            "status-label",
            "actions-label",
        ]);
        if let Some(latest) = self.catalog.latest(self.settings.prereleases) {
            let size = latest
                .assets
                .iter()
                .find(|asset| asset.is_zip())
                .map_or_else(String::new, |asset| {
                    format!(" · ZIP · {} KiB", asset.size.div_ceil(1024))
                });
            view.primary_release = format!(
                "{} · {}{}",
                latest.tag_name,
                latest
                    .published_at
                    .as_deref()
                    .and_then(|date| date.get(..10))
                    .unwrap_or("—"),
                size,
            );
        }
        let selected = self.selected_release();
        let mut can_download = false;
        if let Some(release) = selected {
            let asset = release.assets.iter().find(|asset| asset.is_zip());
            can_download = asset.is_some();
            view.editor = Some((release.body.clone().unwrap_or_default(), true));
            view.details = format!(
                "{} · {} · {}\n{}",
                release.tag_name,
                self.t("published"),
                release.published_at.as_deref().unwrap_or("—"),
                asset.map_or_else(
                    || self.t("no-asset").into(),
                    |asset| format!("{} · {} KiB", asset.name, asset.size.div_ceil(1024))
                )
            );
            for item in self.catalog.select(self.settings.prereleases) {
                let installed = self.distribution.as_ref().is_some_and(|dist| {
                    parse_version(&item.tag_name).is_ok_and(|version| version == dist.version)
                });
                let date = item
                    .published_at
                    .as_deref()
                    .and_then(|date| date.get(..10))
                    .unwrap_or("—");
                view.rows.push(
                    Row::new(
                        &item.tag_name,
                        "",
                        &item.tag_name,
                        item.tag_name == release.tag_name,
                    )
                    .columns(date, "")
                    .badge(
                        if installed {
                            self.t("installed-mark")
                        } else if item.prerelease {
                            self.t("prerelease")
                        } else {
                            ""
                        },
                        if installed { 1 } else { 0 },
                    )
                    .actions([self.button(
                        "download",
                        "download",
                        self.test.is_none() && item.assets.iter().any(|asset| asset.is_zip()),
                        false,
                    )]),
                );
            }
        } else {
            view.details = self.t("no-releases").into();
        }
        let mut download = self.button(
            "download",
            "download",
            can_download && self.test.is_none(),
            false,
        );
        if let Some(release) = selected {
            download.label.push_str(&format!(" · {}", release.tag_name));
        }
        view.actions.extend([
            self.button("check", "check", true, true),
            download,
            self.button("release-page", "release-page", true, false),
            self.button("import-zip", "import-zip", self.test.is_none(), false),
        ]);
    }

    fn service_view(&self, view: &mut View) {
        let owned = self
            .distribution
            .as_ref()
            .is_some_and(|dist| self.scm.belongs_to(dist));
        let available = self.distribution.is_some()
            && self.test.is_none()
            && self.external.is_empty()
            && !self.external_error
            && self.monitor.managed.is_none();
        let stopped = self.scm.state == Some(ServiceState::Stopped);
        let running = self.scm.state == Some(ServiceState::Running);
        let strategy = self.selected_strategy().is_some();
        let startup = match self.scm.startup {
            Some(ServiceStartType::AutoStart) => self.t("auto-startup"),
            Some(ServiceStartType::OnDemand) => self.t("demand-startup"),
            Some(ServiceStartType::Disabled) => self.t("disabled-startup"),
            _ => "—",
        };
        view.details_warning = self.distribution.is_some()
            && (!available || !owned && self.scm.command.is_some() || self.scm.problem.is_some());
        view.details = if self.distribution.is_none() {
            self.t("not-installed")
        } else if !available {
            self.t("engine-conflict")
        } else if (self.scm.missing() || owned) && !strategy {
            self.t("choose-strategy")
        } else if !owned && self.scm.command.is_some() {
            self.t("service-external")
        } else if self.scm.problem.is_some() {
            self.t("service-query-help")
        } else if !self.scm.missing() && !stopped && !running {
            self.service_status()
        } else {
            self.t("service-warning")
        }
        .into();
        if let Some(problem) = &self.scm.problem {
            view.technical.push_str(&format!("\n{problem}"));
        }
        if let Some(command) = &self.scm.command {
            view.technical
                .push_str(&format!("\n{} · {}", self.t("binary"), command.display()));
        }
        view.rows.extend([
            Row::new(self.t("status-label"), "", "", false).badge(
                self.service_status(),
                if running {
                    1
                } else if self.scm.problem.is_some() {
                    2
                } else {
                    0
                },
            ),
            Row::new(self.t("startup"), startup, "", false),
            Row::new(
                self.t("strategy"),
                self.scm.strategy.as_deref().unwrap_or("—"),
                "",
                false,
            ),
            Row::new(
                self.t("pid"),
                self.scm
                    .pid
                    .map_or_else(|| "—".into(), |pid| pid.to_string()),
                "",
                false,
            ),
        ]);
        view.actions.extend([
            self.button(
                "service-install",
                "svc-install",
                available && self.scm.missing() && strategy,
                true,
            ),
            self.button(
                "service-reinstall",
                "svc-reinstall",
                available && owned && (stopped || running) && strategy,
                false,
            ),
            self.button(
                "service-remove",
                "svc-remove",
                owned && (running || stopped),
                false,
            ),
            self.button("refresh", "refresh", true, false),
            self.button("start", "svc-start", available && owned && stopped, stopped),
            self.button("stop", "svc-stop", owned && running, false),
            self.button(
                "restart",
                "svc-restart",
                available && owned && running,
                false,
            ),
            self.button(
                "official-tool",
                "official-tool",
                self.distribution.is_some(),
                false,
            ),
        ]);
        if !owned && self.scm.command.is_some() {
            view.actions
                .push(self.button("choose-location", "service-location", true, false));
        }
    }

    fn lists_view(&self, view: &mut View) {
        let Some(dist) = &self.distribution else {
            view.details = self.t("not-installed").into();
            view.actions
                .push(self.button("import-zip", "import-zip", self.test.is_none(), true));
            return;
        };
        if self.filters {
            self.filters_view(view, dist);
            return;
        }
        view.search = Some(self.search.clone());
        view.list_split = true;
        view.headings = self.headings(["filename", "list-access", "", "actions-label"]);
        view.details = self.t("restart-list").into();
        let mut selected_user = false;
        if let Ok(available) = lists::discover(dist) {
            for list in available {
                let selected = self.list.as_ref() == Some(&list.name);
                let mut details = self
                    .t(if list.user {
                        "user-list"
                    } else {
                        "upstream-list"
                    })
                    .to_owned();
                if selected {
                    selected_user = list.user;
                    if let Ok(count) = lists::validate(&self.editor, list.ipset) {
                        details.push_str(&format!(" · {count}"));
                    }
                    let mut display = self.editor.clone();
                    if !self.search.is_empty() {
                        let term = self.search.to_lowercase();
                        display = display
                            .lines()
                            .filter(|line| line.to_lowercase().contains(&term))
                            .collect::<Vec<_>>()
                            .join("\n");
                    }
                    view.editor = Some((display, !list.user || !self.search.is_empty()));
                }
                if self.search.is_empty()
                    || selected
                    || list
                        .name
                        .to_lowercase()
                        .contains(&self.search.to_lowercase())
                {
                    view.rows
                        .push(Row::new(&list.name, "", &list.name, selected).columns(details, ""));
                }
            }
        }
        view.actions.extend([
            self.button(
                "save",
                "save-list",
                selected_user && self.editor_dirty,
                true,
            ),
            self.button("import-text", "import-text", selected_user, false),
            self.button("export", "export-list", self.list.is_some(), false),
            self.button("filters", "filters", true, false),
            self.button("restore-list", "restore-list", selected_user, false),
        ]);
    }

    fn filters_view(&self, view: &mut View, dist: &Distribution) {
        let optional =
            |value: Result<String>| value.unwrap_or_else(|_| self.t("not-available").into());
        let youtube = dist.youtube_modes().unwrap_or_default();
        view.rows.extend([
            Row::new(
                self.t("game"),
                optional(dist.game().map(|game| game.mode)),
                "game",
                self.edit_key.as_deref() == Some("game"),
            ),
            Row::new(
                self.t("ipset"),
                optional(lists::ipset_mode(dist).map(str::to_owned)),
                "ipset",
                self.edit_key.as_deref() == Some("ipset"),
            ),
            Row::new(
                self.t("upstream-check"),
                optional(
                    dist.upstream_updates()
                        .map(|value| self.t(if value { "on" } else { "off" }).into()),
                ),
                "upstream-check",
                false,
            ),
        ]);
        if !youtube.is_empty() {
            view.rows.push(Row::new(
                self.t("youtube"),
                optional(dist.youtube_mode()),
                "youtube",
                self.edit_key.as_deref() == Some("youtube"),
            ));
        }
        view.details = match self.edit_key.as_deref() {
            Some("game") => self.t("game-format").into(),
            Some("ipset") => self.t("ipset-format").into(),
            Some("youtube") => youtube.join("  ·  "),
            _ => self.t("restart-list").into(),
        };
        let modes = match self.edit_key.as_deref() {
            Some("game") => vec!["disabled".into(), "all".into(), "tcp".into(), "udp".into()],
            Some("ipset") => vec!["loaded".into(), "none".into(), "any".into()],
            Some("youtube") => youtube,
            _ => Vec::new(),
        };
        let selected = self.editor.lines().next().unwrap_or_default();
        for mode in modes {
            view.rows.push(Row::new(
                &mode,
                "",
                format!("mode:{mode}"),
                selected == mode,
            ));
        }
        if self.edit_key.as_deref() == Some("game") {
            view.editor = Some((self.editor.clone(), false));
        }
        view.actions.extend([
            self.button("save", "save-filter", self.editor_dirty, true),
            self.button("view-lists", "view-lists", true, false),
            self.button("update-ipset", "update-ipset", true, false),
            self.button("official-tool", "official-tool", true, false),
        ]);
    }

    fn diagnostics_view(&self, view: &mut View) {
        if self.findings.is_empty() {
            view.details = self.t("diag-prompt").into();
        }
        for (index, finding) in self.findings.iter().enumerate() {
            let selected = self.selected_diagnostic == Some(index);
            let mut description = self.t(finding.description).to_owned();
            if selected && let Some(details) = &finding.technical {
                description.push_str(&format!("\n{}\n{details}", self.t("technical-details")));
            }
            view.rows.push(Row::new(
                format!(
                    "{} · {}",
                    self.t(finding.level.key()),
                    self.t(finding.title)
                ),
                description,
                if finding.technical.is_some() {
                    index.to_string()
                } else {
                    String::new()
                },
                selected,
            ));
        }
        view.actions.extend([
            self.button("run-diagnostics", "run-diagnostics", true, true),
            self.button(
                "export-report",
                "export-report",
                !self.findings.is_empty(),
                false,
            ),
            self.button(
                "official-tests",
                "official-tests",
                self.distribution.is_some() && self.test.is_none(),
                false,
            ),
            self.button(
                "official-tool",
                "official-tool",
                self.distribution.is_some(),
                false,
            ),
        ]);
    }

    fn logs_view(&self, view: &mut View) {
        view.search = Some(self.search.clone());
        view.severity = Some(self.severity.clone().unwrap_or_default());
        view.headings = self.headings(["time-label", "level-label", "event-label", ""]);
        for line in self.filtered_logs() {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) {
                let timestamp = value["timestamp"].as_str().unwrap_or("—");
                let severity = value["level"].as_str().unwrap_or("—");
                let message = value["fields"]["message"].as_str().unwrap_or("—");
                let detail = value["fields"]["event"].as_str().unwrap_or(message);
                let timestamp = chrono::DateTime::parse_from_rfc3339(timestamp).map_or_else(
                    |_| timestamp.into(),
                    |time| {
                        time.with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M:%S")
                            .to_string()
                    },
                );
                view.rows.push(
                    Row::new(timestamp, "", &line, self.log_entry.as_ref() == Some(&line))
                        .columns(severity, self.t(detail))
                        .badge(
                            "",
                            match severity {
                                "ERROR" => 3,
                                "WARN" => 2,
                                "INFO" => 4,
                                _ => 0,
                            },
                        )
                        .actions([self.button("copy", "copy-log", true, false)]),
                );
            }
        }
        if view.rows.is_empty() {
            view.details = self.t("empty").into();
        }
        if let Some(line) = &self.log_entry {
            view.editor = Some((line.clone(), true));
        }
        view.actions.extend([
            self.button("copy", "copy-log", self.log_entry.is_some(), true),
            self.button("export", "export-logs", !view.rows.is_empty(), false),
            self.button("clear-display", "clear-display", true, false),
            self.button("open-logs", "open-logs", true, false),
        ]);
    }

    fn headings<const N: usize>(&self, keys: [&str; N]) -> Vec<String> {
        keys.into_iter().map(|key| self.t(key).into()).collect()
    }

    fn settings_view(&self, view: &mut View) {
        if let Some(key) = &self.edit_key {
            view.details = self.t(key).into();
            view.editor = Some((self.editor.clone(), false));
        } else {
            view.details = self.t("setting-guide").into();
            let root = self.root().display().to_string();
            let download = self.settings.download_directory.as_ref().map_or_else(
                || self.t("default").into(),
                |path| path.display().to_string(),
            );
            let settings = &self.settings;
            let mut rows = vec![Row::new(self.t("group-interface"), "", "", false)];
            rows[0].kind = "section";
            let mut language = Row::new(self.t("language"), "", "language", false);
            language.choices = vec!["Русский".into(), "English".into()];
            language.choice = i32::from(settings.language == Language::English);
            language.kind = "select";
            let mut theme = Row::new(self.t("theme"), "", "theme", false);
            theme.choices = self.headings(["dark", "light", "system"]);
            theme.choice = match settings.theme {
                Theme::Dark => 0,
                Theme::Light => 1,
                Theme::System => 2,
            };
            theme.kind = "select";
            rows.extend([
                language,
                theme,
                self.setting_switch("restore-window", settings.restore_window),
            ]);
            let mut startup = Row::new(self.t("group-startup"), "", "", false);
            startup.kind = "section";
            rows.push(startup);
            for (key, checked) in [
                ("autostart", settings.autostart),
                ("start-minimized", settings.start_minimized),
                ("close-to-tray", settings.close_to_tray),
                ("stop-on-exit", settings.stop_on_exit),
                ("restore-strategy", settings.restore_strategy),
                ("notify", settings.notifications),
            ] {
                rows.push(self.setting_switch(key, checked));
            }
            let mut data = Row::new(self.t("group-data"), "", "", false);
            data.kind = "section";
            rows.push(data);
            for (key, value) in [
                ("location", root),
                (
                    "operating-mode",
                    self.t(if self.scm.missing() {
                        "standalone"
                    } else {
                        "through-service"
                    })
                    .into(),
                ),
                ("monitor-seconds", settings.monitor_seconds.to_string()),
                ("check-hours", settings.check_hours.to_string()),
                ("backup-count", settings.backup_retention.to_string()),
                ("download-dir", download),
                ("log-level", settings.log_level.clone()),
                ("log-retention", settings.log_retention.to_string()),
            ] {
                rows.push(Row::new(self.t(key), value, key, false));
            }
            rows.push(self.setting_switch("automatic", settings.auto_check));
            rows.push(self.setting_switch("include-pre", settings.prereleases));
            view.rows = rows;
        }
        view.actions.extend([
            self.button("choose-location", "choose-location", true, false),
            self.button("new-location", "new-location", true, false),
            self.button("data-folder", "data-folder", true, false),
            self.button(
                "open-folder",
                "open-folder",
                self.distribution.is_some(),
                false,
            ),
            self.button("export-settings", "export-settings", true, false),
            self.button("import-settings", "import-settings", true, false),
            self.button("reset", "reset", true, false),
        ]);
        if self.edit_key.is_some() {
            view.actions.insert(
                0,
                self.button("save", "save-setting", self.editor_dirty, true),
            );
        }
    }

    fn setting_switch(&self, key: &str, checked: bool) -> Row {
        let mut row = Row::new(
            self.t(key),
            self.t(if checked { "on" } else { "off" }),
            key,
            false,
        );
        row.kind = "switch";
        row.checked = checked;
        row
    }

    fn tray_menu(&self) -> Vec<Item> {
        let action = |label, key: &str, enabled| Item::Action {
            text: self.t(label).into(),
            key: key.into(),
            enabled,
        };
        let free = self.operation.is_none() && self.approval.is_none();
        let managed = self.monitor.managed.is_some();
        let active = self
            .monitor
            .managed
            .as_ref()
            .map(|identity| identity.strategy.as_str())
            .or(self.scm.strategy.as_deref())
            .or(self.settings.selected.as_deref())
            .unwrap_or("—");
        let strategies = self.distribution.as_ref().map_or_else(Vec::new, |dist| {
            dist.strategies
                .iter()
                .filter(|entry| entry.compatible)
                .map(|entry| Item::Action {
                    text: format!(
                        "{}{}",
                        if self.settings.selected.as_ref() == Some(&entry.filename) {
                            "• "
                        } else {
                            ""
                        },
                        entry.title
                    ),
                    key: format!("select:{}", entry.filename),
                    enabled: free,
                })
                .collect()
        });
        let mut menu = vec![
            action("open", "open", true),
            Item::Separator,
            action("start", "start", free && self.can_start()),
            action("stop", "stop", free && managed),
            action("restart", "restart", free && self.can_restart()),
            Item::Action {
                text: format!("{} · {active}", self.t("strategy")),
                key: String::new(),
                enabled: false,
            },
        ];
        if !strategies.is_empty() {
            menu.push(Item::Submenu {
                text: self.t("choose-strategy").into(),
                items: strategies,
            });
        }
        menu.extend([
            Item::Separator,
            action("check", "check", free),
            action("settings", "open-settings", true),
            action("exit", "open-exit", free),
        ]);
        menu
    }
}

fn matches_log(line: &str, severity: Option<&str>, needle: &str) -> bool {
    line.to_lowercase().contains(needle)
        && severity.is_none_or(|level| {
            serde_json::from_str::<serde_json::Value>(line)
                .is_ok_and(|entry| entry["level"].as_str() == Some(level))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_filters_combine_exact_level_and_case_insensitive_search() {
        let line = r#"{"level": "WARN", "fields":{"event":"Контрольный запуск"}}"#;
        assert!(matches_log(line, Some("WARN"), "запуск"));
        assert!(matches_log(line, None, "контрольный"));
        assert!(!matches_log(line, Some("INFO"), "запуск"));
        assert!(!matches_log(line, Some("WARN"), "остановка"));
    }

    #[test]
    fn window_and_tray_cannot_queue_duplicate_operations() {
        let (sender, commands) = mpsc::channel();
        let window = Controls {
            sender,
            pending: Arc::new(AtomicBool::new(false)),
        };
        let tray = window.clone();
        assert!(window.send(Command::Action("restart".into())));
        let (command, pending) = commands.try_recv().unwrap();
        assert!(matches!(command, Command::Action(key) if key == "restart"));
        assert!(tray.send(Command::Action("restart".into())));
        assert!(commands.try_recv().is_err());
        drop(pending);
        assert!(tray.send(Command::Action("restart".into())));
        assert!(commands.try_recv().is_ok());
    }
}
