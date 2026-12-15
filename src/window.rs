use crate::{
    Action, ActionGroup, ActivityItem, Entry, EntryGroup, MainWindow,
    app::{self, Command, Controls},
    config::{Language, Storage},
    error::{Error, Result},
    logging::Logs,
    state::{Button, NAVIGATION, Row, View, tr},
    system::{
        instance::{self, Instance, Launch},
        tray::{self, Tray},
    },
};
use slint::{
    CloseRequestResponse, ComponentHandle, ModelRc, VecModel,
    winit_030::{EventResult, WinitWindowAccessor, winit},
};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

thread_local! {
    static UI: RefCell<Option<Desktop>> = const { RefCell::new(None) };
}

pub enum UiEvent {
    View(Box<View>),
    Progress(String, f32),
    Notify(String, bool),
    Show(Option<i32>),
    Quit,
}

pub fn post(event: UiEvent) {
    let _ = slint::invoke_from_event_loop(move || {
        UI.with_borrow_mut(|ui| {
            if let Some(ui) = ui {
                ui.receive(event);
            }
        });
    });
}

struct Desktop {
    window: MainWindow,
    tray: Option<Tray>,
    sender: Controls,
    current: Option<Box<View>>,
    shown: bool,
    close_to_tray: bool,
    restore_window: bool,
    rendered_language: Option<Language>,
    rendered_rows: Vec<Row>,
    rendered_activity: String,
    rendered_buttons: Vec<Button>,
    rendered_page: Option<i32>,
}

impl Desktop {
    fn receive(&mut self, event: UiEvent) {
        match event {
            UiEvent::View(view) => {
                if let Some(tray) = &mut self.tray {
                    let version = if view.installed.is_empty() {
                        "—"
                    } else {
                        &view.installed
                    };
                    tray.update(
                        format!("Zapret Manager · {version} · {}", view.status),
                        view.tone,
                        view.tray.clone(),
                    );
                }
                self.close_to_tray = view.close_to_tray && self.tray.is_some();
                self.restore_window = view.restore_window;
                let focus_confirmation = self
                    .current
                    .as_ref()
                    .is_none_or(|current| current.confirmation.is_empty())
                    && !view.confirmation.is_empty();
                self.current = Some(view);
                if self.shown || focus_confirmation {
                    if focus_confirmation && !self.shown {
                        self.show(None);
                    }
                    self.render();
                }
            }
            UiEvent::Progress(text, progress) => {
                if self.shown {
                    self.window.set_message(text.into());
                    self.window.set_progress(progress);
                }
            }
            UiEvent::Notify(text, error) => {
                if let Some(tray) = &self.tray {
                    tray.notify(&text, error);
                }
            }
            UiEvent::Show(page) => self.show(page),
            UiEvent::Quit => {
                let _ = slint::quit_event_loop();
            }
        }
    }

    fn show(&mut self, page: Option<i32>) {
        if self.window.show().is_ok() {
            self.shown = true;
            self.window.window().with_winit_window(|native| {
                native.set_minimized(false);
                native.focus_window();
                native
                    .request_user_attention(Some(winit::window::UserAttentionType::Informational));
            });
        }
        if let Some(page) = page {
            let _ = self.sender.send(Command::Navigate(page));
        }
        self.render();
    }

    fn render(&mut self) {
        let Some(view) = &self.current else {
            return;
        };
        let window = &self.window;
        let t = |key| slint::SharedString::from(tr(&view.language, key));
        let language_changed = self.rendered_language.as_ref() != Some(&view.language);
        if language_changed {
            window.set_navigation(model(NAVIGATION.iter().map(|key| t(key))));
            window
                .set_management_group(tr(&view.language, "group-management").to_uppercase().into());
            window.set_system_group(tr(&view.language, "group-system").to_uppercase().into());
            window.set_manager_version(
                format!("{} {}", t("manager-version"), env!("CARGO_PKG_VERSION")).into(),
            );
            window.set_engine_label(t("engine-label"));
            window.set_managed_engine_label(t("managed-engine-label"));
            window.set_updates_link(t("updates-link"));
            window.set_logs_link(t("logs-link"));
            window.set_empty_activity(t("empty-activity"));
            window.set_archive_title(t("archive-title"));
            window.set_drop_help(t("drop-help"));
            window.set_release_history(t("release-history"));
            window.set_diagnostics_title(t("diagnostics-title"));
            window.set_list_open_label(t("list-open"));
            window.set_sort_label(t("sort"));
            window.set_strategy_sorts(model(["natural", "favorites", "recent"].into_iter().map(t)));
            window.set_log_levels(model(
                ["all-levels", "TRACE", "DEBUG", "INFO", "WARN", "ERROR"]
                    .into_iter()
                    .map(t),
            ));
            self.rendered_language = Some(view.language.clone());
        }
        window.set_page(view.page);
        window.set_light(view.light);
        window.set_subtitle(view.subtitle.as_str().into());
        window.set_version_label(t("installed"));
        window.set_latest_label(t("latest"));
        window.set_strategy_label(t("overview-strategy"));
        window.set_uptime_label(t("uptime"));
        window.set_activity_label(t("activity"));
        window.set_search_label(t(match view.page {
            1 => "search-strategies",
            4 => "search-files",
            6 => "search-logs",
            _ => "search",
        }));
        window.set_favorites_label(t(if view.only_favorites {
            "show-all"
        } else {
            "only-favorites"
        }));
        window.set_only_favorites(view.only_favorites);
        window.set_strategy_sort(view.strategy_sort);
        window.set_drop_label(t("drop-title"));
        window.set_cancel_label(t("cancel"));
        window.set_confirm_label(t("confirm"));
        window.set_copy_label(t("copy"));
        window.set_status(view.status.as_str().into());
        window.set_service_status(view.service_status.as_str().into());
        window.set_service_label(t("service"));
        window.set_release_feature(view.primary_release.as_str().into());
        window.set_release_caption(
            format!(
                "{}  {}",
                t("installed"),
                if view.installed.is_empty() {
                    "—"
                } else {
                    &view.installed
                }
            )
            .into(),
        );
        window.set_browse_label(t("choose-zip"));
        window.set_browse_enabled(
            view.actions
                .iter()
                .any(|button| button.key == "import-zip" && button.enabled),
        );
        window.set_browse_primary(
            view.page == 0
                && view
                    .actions
                    .iter()
                    .any(|button| button.key == "import-zip" && button.enabled)
                && !view.actions.iter().any(|button| {
                    matches!(button.key.as_str(), "start" | "stop" | "svc-stop") && button.enabled
                }),
        );
        window.set_list_split(view.list_split);
        window.set_list_prompt(t("select-list"));
        window.set_technical(view.technical.as_str().into());
        window.set_technical_label(t("technical-details"));
        window.set_column_labels(model(
            view.headings.iter().map(|label| label.as_str().into()),
        ));
        window.set_log_level_index(
            ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"]
                .iter()
                .position(|level| view.severity.as_deref() == Some(*level))
                .map_or(0, |index| index as i32 + 1),
        );
        window.set_tone(view.tone);
        window.set_installed(view.installed.as_str().into());
        window.set_latest(view.latest.as_str().into());
        window.set_strategy(view.strategy.as_str().into());
        window.set_uptime(view.uptime.as_str().into());
        window.set_summary(view.summary.as_str().into());
        if self.rendered_activity != view.activity {
            window.set_activity(model(view.activity.lines().take(4).map(activity_item)));
            self.rendered_activity.clone_from(&view.activity);
        }
        window.set_details(view.details.as_str().into());
        window.set_details_warning(view.details_warning);
        window.set_message(view.message.as_str().into());
        window.set_message_error(view.error);
        window.set_confirmation(view.confirmation.as_str().into());
        window.set_busy(view.busy);
        window.set_progress(view.progress.unwrap_or(-1.0));
        window.set_show_search(view.search.is_some());
        if let Some(search) = &view.search
            && window.get_search().as_str() != search
        {
            window.set_search(search.as_str().into());
        }
        window.set_show_editor(view.editor.is_some());
        window.set_editor_title(if view.list_split {
            view.rows
                .iter()
                .find(|row| row.selected)
                .map_or_else(|| t("list-editor"), |row| row.label.as_str().into())
        } else {
            "".into()
        });
        if let Some((text, readonly)) = &view.editor {
            window.set_editor_readonly(*readonly);
            if window.get_editor().as_str() != text {
                window.set_editor(text.as_str().into());
            }
        }
        let page_changed = self.rendered_page != Some(view.page);
        if self.rendered_rows != view.rows || page_changed || language_changed {
            if matches!(view.page, 1 | 2 | 6) || view.list_split {
                window.set_entries(model(view.rows.iter().map(render_entry)));
            } else {
                let mut groups = Vec::new();
                let mut title = match view.page {
                    3 => t("service-settings"),
                    5 => t("results"),
                    _ => "".into(),
                };
                let mut rows = Vec::new();
                for row in &view.rows {
                    if row.kind == "section" {
                        if !rows.is_empty() {
                            groups.push(EntryGroup {
                                title,
                                rows: model(std::mem::take(&mut rows)),
                            });
                        }
                        title = row.label.as_str().into();
                    } else {
                        rows.push(render_entry(row));
                    }
                }
                if !rows.is_empty() {
                    groups.push(EntryGroup {
                        title,
                        rows: model(rows),
                    });
                }
                window.set_entry_groups(model(groups));
            }
            self.rendered_rows.clone_from(&view.rows);
        }
        if self.rendered_buttons != view.actions || page_changed {
            let (leading, secondary) = action_groups(view);
            window.set_leading_actions(leading);
            window.set_action_groups(secondary);
            self.rendered_buttons.clone_from(&view.actions);
        }
        self.rendered_page = Some(view.page);
    }
}

fn render_entry(row: &Row) -> Entry {
    Entry {
        name: row.label.as_str().into(),
        detail: row.detail.as_str().into(),
        key: row.key.as_str().into(),
        selected: row.selected,
        second: row.second.as_str().into(),
        third: row.third.as_str().into(),
        badge: row.badge.as_str().into(),
        tone: row.tone,
        kind: row.kind.into(),
        choices: model(row.choices.iter().map(|choice| choice.as_str().into())),
        choice: row.choice,
        checked: row.checked,
        actions: model(row.actions.iter().map(|action| Action {
            name: action.label.as_str().into(),
            key: action.key.as_str().into(),
            enabled: action.enabled,
            primary: action.primary,
        })),
    }
}

fn activity_item(line: &str) -> ActivityItem {
    let (date, message) = line.split_once("  ·  ").unwrap_or(("", line));
    let time = date.rsplit_once(' ').map_or(date, |(_, time)| time);
    ActivityItem {
        time: time.into(),
        message: message.into(),
    }
}

fn action_groups(view: &View) -> (ModelRc<ActionGroup>, ModelRc<ActionGroup>) {
    let primary = match view.page {
        0 => &["start", "stop", "svc-stop", "import-zip"][..],
        2 => &["check", "download", "import-zip"][..],
        3 => &["svc-start", "svc-stop", "svc-install", "refresh"][..],
        7 => &["save-setting", "choose-location"][..],
        _ => &[][..],
    }
    .iter()
    .find(|key| {
        view.actions
            .iter()
            .any(|action| action.enabled && action.key == **key)
    })
    .copied()
    .or_else(|| {
        view.actions
            .iter()
            .find(|action| action.enabled && action.primary)
            .map(|action| action.key.as_str())
    })
    .or_else(|| {
        view.actions
            .iter()
            .find(|action| action.enabled)
            .map(|action| action.key.as_str())
    });
    let mut leading = Vec::new();
    let mut secondary = Vec::new();
    for action in &view.actions {
        let inline = match view.page {
            0 => matches!(
                action.key.as_str(),
                "start" | "stop" | "restart" | "svc-stop" | "svc-restart" | "choose-strategy"
            ),
            2 => matches!(action.key.as_str(), "check" | "release-page"),
            4 => action.key == "filters",
            5 => true,
            6 => action.key == "export-logs",
            _ => false,
        };
        if matches!(view.page, 0 | 2) && action.key == "import-zip" {
            continue;
        }
        if view.page == 0
            && inline
            && !action.enabled
            && !matches!(action.key.as_str(), "start" | "choose-strategy")
        {
            continue;
        }
        if view.page == 0
            && action.key == "start"
            && !action.enabled
            && view
                .actions
                .iter()
                .any(|button| button.enabled && matches!(button.key.as_str(), "stop" | "svc-stop"))
        {
            continue;
        }
        let button = Action {
            name: action.label.as_str().into(),
            key: action.key.as_str().into(),
            enabled: action.enabled,
            primary: primary == Some(action.key.as_str()),
        };
        if inline {
            leading.push(button);
        } else {
            secondary.push(button);
        }
    }
    let groups = |actions: Vec<Action>| {
        model(actions.chunks(3).map(|chunk| ActionGroup {
            buttons: model(chunk.iter().cloned()),
        }))
    };
    (groups(leading), groups(secondary))
}

fn model<T: Clone + 'static>(items: impl IntoIterator<Item = T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(
        items.into_iter().collect::<Vec<_>>(),
    )))
}

pub fn run(zip: Option<PathBuf>) -> Result<()> {
    let local = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| Error::invalid("Windows LOCALAPPDATA is unavailable"))?;
    let storage = Storage::prepare(PathBuf::from(local).join("ZapretManager"))?;
    let guard = match instance::acquire(&storage.root, zip.as_deref())? {
        Instance::Forwarded => return Ok(()),
        Instance::Primary(instance) => instance,
    };
    let (settings, warning) = storage.load()?;
    let logs = Logs::new(
        &storage.root.join("logs"),
        settings.log_retention,
        &settings.log_level,
    )?;
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .json()
        .with_writer(logs.clone())
        .try_init()
        .map_err(|error| Error::invalid(error.to_string()))?;

    let window = MainWindow::new().map_err(|error| Error::invalid(error.to_string()))?;
    let pixels: Vec<_> = tray::pixels(48, 1).into_iter().flatten().collect();
    window.set_app_icon(slint::Image::from_rgba8(
        slint::SharedPixelBuffer::clone_from_slice(&pixels, 48, 48),
    ));
    let cancel = Arc::new(AtomicBool::new(false));
    let sender = app::start(storage, settings.clone(), logs, warning, cancel.clone());
    let tray_sender = sender.clone();
    let tray = match Tray::new(move |key| match key {
        "open" => post(UiEvent::Show(None)),
        "open-settings" => post(UiEvent::Show(Some(7))),
        "open-exit" => {
            let _ = tray_sender.send(Command::Action("exit".into()));
        }
        _ => {
            let _ = tray_sender.send(Command::Action(key.into()));
        }
    }) {
        Ok(tray) => Some(tray),
        Err(error) => {
            tracing::warn!(%error, "Notification area unavailable");
            None
        }
    };
    let visible = tray.is_none() || zip.is_some() || !settings.start_minimized;
    let close_to_tray = settings.close_to_tray && tray.is_some();
    let placement = settings.restore_window.then_some(settings.window).flatten();
    listen(&window, &sender, cancel);
    UI.with_borrow_mut(|ui| {
        *ui = Some(Desktop {
            window: window.clone_strong(),
            tray,
            sender: sender.clone(),
            current: None,
            shown: visible,
            close_to_tray,
            restore_window: settings.restore_window,
            rendered_language: None,
            rendered_rows: Vec::new(),
            rendered_activity: String::new(),
            rendered_buttons: Vec::new(),
            rendered_page: None,
        })
    });
    if visible {
        window
            .show()
            .map_err(|error| Error::invalid(error.to_string()))?;
        install_window_settings(&window, placement);
    }
    if let Some(file) = zip {
        let _ = sender.send(Command::Zip(file));
    }
    std::thread::spawn(move || {
        loop {
            match guard.pending(1000) {
                Ok(launches) => {
                    for launch in launches {
                        post(UiEvent::Show(None));
                        if let Launch::Zip(path) = launch
                            && !sender.send(Command::Zip(path))
                        {
                            return;
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "Launch forwarding failed");
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        }
    });
    let result =
        slint::run_event_loop_until_quit().map_err(|error| Error::invalid(error.to_string()));
    UI.with_borrow_mut(|ui| {
        ui.take();
    });
    result
}

fn listen(window: &MainWindow, sender: &Controls, cancel: Arc<AtomicBool>) {
    let sink = sender.clone();
    window.on_navigate(move |page| {
        let _ = sink.send(Command::Navigate(page));
    });
    let sink = sender.clone();
    window.on_select_entry(move |key| {
        let _ = sink.send(Command::Select(key.into()));
    });
    let sink = sender.clone();
    window.on_entry_action(move |action, key| {
        let _ = sink.send(Command::EntryAction(action.into(), key.into()));
    });
    let sink = sender.clone();
    window.on_set_option(move |key, index| {
        let _ = sink.send(Command::SetOption(key.into(), index));
    });
    let sink = sender.clone();
    window.on_filter(move |query| {
        let _ = sink.send(Command::Filter(query.into()));
    });
    let sink = sender.clone();
    window.on_edit(move |text| {
        let _ = sink.send(Command::Edit(text.into()));
    });
    let sink = sender.clone();
    window.on_resolve(move |accept| {
        let _ = sink.send(Command::Resolve(accept));
    });
    let sink = sender.clone();
    window.on_action(move |key| {
        if key == "cancel-download" {
            cancel.store(true, Ordering::Relaxed);
        } else {
            let _ = sink.send(Command::Action(key.into()));
        }
    });
    let sink = sender.clone();
    window.window().on_close_requested(move || {
        let hidden = UI.with_borrow_mut(|ui| {
            if let Some(ui) = ui
                && ui.close_to_tray
                && ui.window.hide().is_ok()
            {
                ui.shown = false;
                return true;
            }
            false
        });
        let _ = sink.send(Command::Action(if hidden {
            "tray-first".into()
        } else {
            "exit".into()
        }));
        CloseRequestResponse::KeepWindowShown
    });
    let sink = sender.clone();
    let weak = window.as_weak();
    window.window().on_winit_window_event(move |window, event| {
        use winit::event::WindowEvent;
        match event {
            WindowEvent::HoveredFile(path) => {
                if let Some(window) = weak.upgrade() {
                    window.set_drop_hover(instance::zip_path(path));
                }
            }
            WindowEvent::HoveredFileCancelled => {
                if let Some(window) = weak.upgrade() {
                    window.set_drop_hover(false);
                }
            }
            WindowEvent::DroppedFile(path) => {
                if let Some(window) = weak.upgrade() {
                    window.set_drop_hover(false);
                }
                if instance::zip_path(path) {
                    let _ = sink.send(Command::Zip(path.clone()));
                }
            }
            WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                let restoring = UI
                    .try_with(|ui| {
                        ui.try_borrow().is_ok_and(|ui| {
                            ui.as_ref().is_some_and(|ui| ui.restore_window && ui.shown)
                        })
                    })
                    .unwrap_or(false);
                if restoring {
                    let position = window.position();
                    let size = window.size();
                    let _ = sink.send(Command::Placement((
                        position.x,
                        position.y,
                        size.width,
                        size.height,
                    )));
                }
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

fn install_window_settings(window: &MainWindow, placement: Option<(i32, i32, u32, u32)>) {
    window.window().with_winit_window(|native| {
        if let Some((x, y, width, height)) = placement {
            let visible = native.available_monitors().any(|monitor| {
                let position = monitor.position();
                let size = monitor.size();
                x >= position.x
                    && x < position
                        .x
                        .saturating_add(size.width as i32)
                        .saturating_sub(100)
                    && y >= position.y
                    && y < position
                        .y
                        .saturating_add(size.height as i32)
                        .saturating_sub(60)
            });
            if visible {
                native.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
                let _ = native.request_inner_size(winit::dpi::PhysicalSize::new(width, height));
            }
        }
    });
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use i_slint_backend_testing::ElementHandle;
    use slint::{
        LogicalPosition, LogicalSize,
        platform::{PointerEventButton, WindowEvent},
    };
    use std::cell::Cell;

    fn element(window: &MainWindow, label: &str) -> ElementHandle {
        ElementHandle::find_by_accessible_label(window, label)
            .next()
            .unwrap_or_else(|| panic!("missing accessible control: {label}"))
    }

    fn click(window: &MainWindow, element: &ElementHandle, fraction: f32) {
        let origin = element.absolute_position();
        let size = element.size();
        let position = LogicalPosition::new(
            origin.x + size.width * fraction,
            origin.y + size.height / 2.0,
        );
        window.window().dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        window
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
    }

    #[test]
    fn sidebar_navigates_on_the_first_click() {
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        window.set_navigation(model(NAVIGATION.iter().map(|name| (*name).into())));
        window.window().set_size(LogicalSize::new(760.0, 500.0));
        window.show().unwrap();

        let destination = Rc::new(Cell::new(-1));
        let received = Rc::clone(&destination);
        window.on_navigate(move |page| received.set(page));

        for (page, name) in NAVIGATION.iter().enumerate() {
            destination.set(-1);
            let button = element(&window, name);
            assert!(button.absolute_position().y + button.size().height <= 500.0);
            click(&window, &button, if page % 2 == 0 { 0.3 } else { 0.85 });
            assert_eq!(destination.get(), page as i32);
            window.set_page(page as i32);
        }
        destination.set(-1);
        window.window().dispatch_event(WindowEvent::KeyPressed {
            text: slint::platform::Key::Return.into(),
        });
        assert_eq!(destination.get(), 7);
    }

    #[test]
    fn overview_panels_stack_in_the_compact_window() {
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        window.set_navigation(model(NAVIGATION.iter().map(|name| (*name).into())));
        window.set_logs_link("Open log".into());
        window.set_browse_label("Choose ZIP".into());
        window.set_browse_enabled(true);
        window.window().set_size(LogicalSize::new(1000.0, 680.0));
        window.show().unwrap();

        let log = element(&window, "Open log");
        let archive = element(&window, "Choose ZIP");
        assert!(archive.absolute_position().x > log.absolute_position().x);
        let destination = Rc::new(Cell::new(-1));
        let received = Rc::clone(&destination);
        window.on_navigate(move |page| received.set(page));
        click(&window, &log, 0.5);
        assert_eq!(destination.get(), 6);

        window.window().set_size(LogicalSize::new(760.0, 680.0));
        let log = element(&window, "Open log");
        let archive = element(&window, "Choose ZIP");
        assert!(archive.absolute_position().y > log.absolute_position().y);
        assert!(archive.absolute_position().x < log.absolute_position().x);
    }

    #[test]
    fn archive_panel_contains_the_wrapped_hint_and_button() {
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        window.set_navigation(model(NAVIGATION.iter().map(|name| (*name).into())));
        window.set_archive_title("Установка из архива".into());
        window.set_drop_label("Перетащите ZIP сюда".into());
        window.set_drop_help(
            "Или выберите архив на компьютере для установки новой версии движка".into(),
        );
        window.set_browse_label("Выбрать ZIP".into());
        window.set_browse_enabled(true);
        window.set_details("Сведения об установке".into());
        window.window().set_size(LogicalSize::new(860.0, 680.0));
        window.show().unwrap();

        for width in [860.0, 760.0, 1000.0] {
            window.window().set_size(LogicalSize::new(width, 680.0));
            for page in [0, 2] {
                window.set_page(page);
                let panel = ElementHandle::find_by_element_type_name(&window, "ZipPanel")
                    .next()
                    .expect("visible archive card");
                let zone = ElementHandle::find_by_element_id(&window, "ZipPanel::drop-zone")
                    .next()
                    .expect("visible drop target");
                let button = element(&window, "Выбрать ZIP");
                let bottom = |item: &ElementHandle| item.absolute_position().y + item.size().height;
                assert!(
                    bottom(&button) + 10.0 <= bottom(&zone),
                    "button leaves drop zone at {width}, page {page}"
                );
                assert!(
                    bottom(&zone) + 12.0 <= bottom(&panel),
                    "drop zone leaves card at {width}, page {page}"
                );
            }
        }
    }

    #[test]
    fn settings_buttons_stay_equal_when_a_path_wraps() {
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        window.set_navigation(model(NAVIGATION.iter().map(|name| (*name).into())));
        window.set_entry_groups(model([EntryGroup {
            title: "Установка и данные".into(),
            rows: model([
                Entry {
                    name: "Папка установки".into(),
                    detail: format!(
                        "C:\\Users\\{}\\ZapretManager\\engine",
                        "Directory".repeat(12)
                    )
                    .into(),
                    key: "location".into(),
                    ..Default::default()
                },
                Entry {
                    name: "Интервал проверки процессов (секунды)".into(),
                    detail: "4".into(),
                    key: "monitor-seconds".into(),
                    ..Default::default()
                },
            ]),
        }]));
        window.set_page(7);
        window.show().unwrap();

        for width in [760.0, 1180.0] {
            window.window().set_size(LogicalSize::new(width, 500.0));
            let folder = element(&window, "Папка установки");
            let interval = element(&window, "Интервал проверки процессов (секунды)");
            let values: Vec<_> =
                ElementHandle::find_by_element_id(&window, "DetailRow::detail-value").collect();
            assert_eq!(folder.size(), interval.size());
            assert_eq!(folder.absolute_position().x, interval.absolute_position().x);
            assert!(
                values[0].absolute_position().x
                    > folder.absolute_position().x + folder.size().width
            );
            assert!(
                values[0].absolute_position().y + values[0].size().height
                    < values[1].absolute_position().y
            );
            if width == 760.0 {
                assert!(values[0].size().height > values[1].size().height);
            }
        }
    }

    #[test]
    fn table_action_receives_first_click_with_its_own_row_key() {
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        window.set_navigation(model(NAVIGATION.iter().map(|name| (*name).into())));
        window.set_page(1);
        window.set_entries(model([Entry {
            name: "general".into(),
            key: "general.bat".into(),
            second: "general.bat".into(),
            third: "Compatible".into(),
            actions: model([Action {
                name: "Choose".into(),
                key: "select".into(),
                enabled: true,
                primary: false,
            }]),
            ..Default::default()
        }]));
        window.window().set_size(LogicalSize::new(760.0, 500.0));
        window.show().unwrap();

        let action = element(&window, "Choose · general");
        let received = Rc::new(Cell::new(false));
        let result = Rc::clone(&received);
        window
            .on_entry_action(move |verb, key| result.set(verb == "select" && key == "general.bat"));
        click(&window, &action, 0.5);
        assert!(received.get());
    }

    #[test]
    fn compact_table_scrolls_with_primary_action_in_reach() {
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        window.set_navigation(model(NAVIGATION.iter().map(|name| (*name).into())));
        window.window().set_size(LogicalSize::new(760.0, 500.0));
        window.show().unwrap();
        window.set_page(6);
        window.set_column_labels(model(
            ["Время", "Уровень", "Событие", ""]
                .into_iter()
                .map(Into::into),
        ));
        window.set_show_search(true);
        window.set_log_levels(model(["Все уровни", "ERROR"].into_iter().map(Into::into)));
        window.set_entries(model((0..40).map(|index| Entry {
            name: format!("Event {index}").into(),
            second: "INFO".into(),
            third: "Started".into(),
            key: index.to_string().into(),
            ..Default::default()
        })));
        window.set_action_groups(model([ActionGroup {
            buttons: model([Action {
                name: "Копировать".into(),
                key: "copy-log".into(),
                enabled: true,
                primary: true,
            }]),
        }]));

        let primary = element(&window, "Копировать");
        let first = element(&window, "Event 0 INFO Started");
        let before = first.absolute_position().y;
        window
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(400.0, 260.0),
                delta_x: 0.0,
                delta_y: -2200.0,
            });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
        assert!(first.absolute_position().y < before);
        let bottom = primary.absolute_position().y + primary.size().height;
        assert!(primary.size().width > 20.0);
        assert!(bottom <= 500.0, "primary action ends at {bottom}");
        let copied = Rc::new(Cell::new(false));
        let received = Rc::clone(&copied);
        window.on_action(move |key| received.set(key == "copy-log"));
        click(&window, &primary, 0.5);
        assert!(copied.get());
    }
}
