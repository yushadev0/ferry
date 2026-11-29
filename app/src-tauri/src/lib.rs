//! Ferry Download Center desktop app: wires `ferry-core` to a Tauri web UI.

mod browser;
mod commands;
mod file_icons;
mod i18n;
mod logging;
mod media_tools;
mod settings;
mod update;

use std::{path::PathBuf, sync::Mutex, time::Duration};

use chrono::Timelike;

use ferry_core::{Engine, EngineConfig, Event, Status};
use serde::Serialize;
use settings::Settings;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::Notify;

/// Name of the event that carries engine events to the UI.
const ENGINE_EVENT: &str = "ferry://event";
/// Name of the event that carries [`QueueState`] changes to the UI.
const QUEUE_EVENT: &str = "ferry://queue";

/// Whether the queue runs, as shown in the status bar.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueState {
    pub running: bool,
    /// When the schedule lets the queue run again ("HH:MM"), if it is held.
    pub resumes_at: Option<String>,
}

pub struct AppState {
    pub engine: Engine,
    settings: Mutex<Settings>,
    settings_path: PathBuf,
    /// Wakes the scheduler when the settings change.
    schedule_changed: Notify,
    pub file_icons: file_icons::FileIcons,
    /// Downloads from the browser the UI hasn't picked up yet.
    captures: Mutex<Vec<ferry_host::Capture>>,
    /// Downloads to start again once an update has been installed.
    pub resume_file: PathBuf,
    pub log_dir: PathBuf,
    /// yt-dlp and ffmpeg for video downloads.
    pub tools: media_tools::Tools,
}

impl AppState {
    pub fn settings(&self) -> Settings {
        self.settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn update_settings(&self, new: Settings) -> std::io::Result<Settings> {
        let new = new.normalized();
        new.save(&self.settings_path)?;
        self.engine.set_config(engine_config(&new));
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = new.clone();
        self.schedule_changed.notify_one();
        Ok(new)
    }

    pub fn push_capture(&self, capture: ferry_host::Capture) {
        self.captures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(capture);
    }

    pub fn take_captures(&self) -> Vec<ferry_host::Capture> {
        std::mem::take(&mut *self.captures.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Whether a video download is running (yt-dlp can't be replaced then).
    pub fn media_running(&self) -> bool {
        self.engine
            .active_ids()
            .into_iter()
            .any(|id| self.engine.get(id).is_ok_and(|d| d.media.is_some()))
    }

    /// Re-checks schedules now instead of at the next tick.
    pub fn wake_scheduler(&self) {
        self.schedule_changed.notify_one();
    }

    pub fn queue_state(&self) -> QueueState {
        let settings = self.settings();
        let running = self.engine.queue_running();
        QueueState {
            running,
            resumes_at: (!running && settings.schedule_enabled).then_some(settings.schedule_start),
        }
    }
}

fn engine_config(settings: &Settings) -> EngineConfig {
    EngineConfig {
        segments: settings.segments,
        max_active: settings.max_active,
        speed_limit: settings.speed_limit_kib * 1024,
        ..EngineConfig::default()
    }
}

/// Label of the small window that shows downloads sent by the browser.
const ADD_WINDOW: &str = "add";
/// Command-line flag `ferry-host` passes when it starts the app for a browser
/// download: only the Add window opens, not the main window.
const CAPTURE_FLAG: &str = "--capture";

/// Applies the theme setting to the window chrome, native menus and web content.
fn apply_theme(app: &AppHandle, settings: &Settings) {
    for window in app.webview_windows().values() {
        let _ = window.set_theme(settings.theme.window_theme());
    }
}

/// Rebuilds the tray menu in the language of `settings`.
fn apply_language(app: &AppHandle, settings: &Settings) {
    let Some(tray) = app.tray_by_id("main") else {
        return;
    };
    match tray_menu(app, settings.language.resolved()) {
        Ok(menu) => {
            let _ = tray.set_menu(Some(menu));
        }
        Err(e) => tracing::warn!(error = %e, "could not rebuild the tray menu"),
    }
}

fn tray_menu<M: Manager<tauri::Wry>>(app: &M, lang: i18n::Lang) -> tauri::Result<Menu<tauri::Wry>> {
    use i18n::{text, Text};
    let show = MenuItem::with_id(app, "show", text(lang, Text::TrayShow), true, None::<&str>)?;
    let pause_all = MenuItem::with_id(
        app,
        "pause_all",
        text(lang, Text::TrayPauseAll),
        true,
        None::<&str>,
    )?;
    let quit_item = MenuItem::with_id(app, "quit", text(lang, Text::TrayQuit), true, None::<&str>)?;
    Menu::with_items(app, &[&show, &pause_all, &quit_item])
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Shows the small Add window for browser downloads, opening it if needed.
/// A new window starts hidden; the page shows it once it has its size.
fn show_add_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(ADD_WINDOW) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }
    let theme = app.state::<AppState>().settings().theme.window_theme();
    let built = WebviewWindowBuilder::new(app, ADD_WINDOW, WebviewUrl::App("add".into()))
        .title("Ferry Download Center")
        .inner_size(520.0, 360.0)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .always_on_top(true)
        .center()
        .theme(theme)
        .visible(false)
        .build();
    if let Err(e) = built {
        tracing::warn!(error = %e, "could not open the Add window; using the main window");
        show_main_window(app);
    }
}

/// Saves progress of running downloads, then exits.
fn quit(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        app.state::<AppState>().engine.shutdown().await;
        app.exit(0);
    });
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let lang = app.state::<AppState>().settings().language.resolved();
    let menu = tray_menu(app, lang)?;

    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("Ferry Download Center")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main_window(app),
            "pause_all" => {
                let engine = app.state::<AppState>().engine.clone();
                tauri::async_runtime::spawn(async move { engine.pause_all().await });
            }
            "quit" => quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// Runs the queue only inside the schedule window, checking every 5 seconds
/// and whenever the settings change.
fn run_scheduler(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let state = app.state::<AppState>();
            let now = chrono::Local::now();
            let wanted = state.settings().in_schedule(now.hour() * 60 + now.minute());
            if wanted != state.engine.queue_running() {
                tracing::info!(running = wanted, "schedule changed the queue");
            }
            // Also starts queued downloads after launch.
            state.engine.set_queue_running(wanted).await;
            if let Err(e) = state.engine.start_due(now.timestamp()) {
                tracing::error!(error = %e, "could not start scheduled downloads");
            }
            let _ = app.emit(QUEUE_EVENT, state.queue_state());
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                _ = state.schedule_changed.notified() => {}
            }
        }
    });
}

/// Looks for a new yt-dlp a minute after start and then every few hours (it
/// asks GitHub at most once a day), while no video is downloading.
fn keep_yt_dlp_current(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            let state = app.state::<AppState>();
            if !state.media_running() {
                match state.tools.update_yt_dlp(&app, false).await {
                    Ok(true) => state.engine.set_media_tools(state.tools.locate()),
                    Ok(false) => {}
                    Err(e) => tracing::warn!(error = %e, "could not update yt-dlp"),
                }
            }
            tokio::time::sleep(Duration::from_secs(3 * 60 * 60)).await;
        }
    });
}

/// Forwards engine events to the UI and shows notifications.
fn forward_events(app: AppHandle, engine: Engine) {
    let mut rx = engine.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            let event = match rx.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            let _ = app.emit(ENGINE_EVENT, &event);

            if let Event::Status { id, status, error } = &event {
                let state = app.state::<AppState>();
                if !state.settings().notify_on_complete {
                    continue;
                }
                let Ok(info) = engine.get(*id) else { continue };
                let lang = state.settings().language.resolved();
                let text = |t| i18n::text(lang, t);
                let (title, body) = match status {
                    Status::Completed => (text(i18n::Text::DownloadComplete), info.file_name),
                    Status::Failed => (
                        text(i18n::Text::DownloadFailed),
                        format!(
                            "{}: {}",
                            info.file_name,
                            error.as_deref().unwrap_or(text(i18n::Text::UnknownError))
                        ),
                    ),
                    _ => continue,
                };
                let _ = app.notification().builder().title(title).body(body).show();
            }
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            // A browser download arrives over the socket and opens its own window.
            if !args.iter().any(|a| a == CAPTURE_FLAG) {
                show_main_window(app);
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .setup(|app| {
            let paths = app.path();
            // FERRY_DATA_DIR keeps the database and settings elsewhere, so a
            // development run can't touch your real downloads.
            let override_dir = std::env::var_os("FERRY_DATA_DIR").map(PathBuf::from);
            let data_dir = match &override_dir {
                Some(dir) => dir.clone(),
                None => paths.app_data_dir()?,
            };
            std::fs::create_dir_all(&data_dir)?;
            logging::init(&logging::dir(&data_dir));
            let settings_path = match &override_dir {
                Some(dir) => dir.join("settings.json"),
                None => paths.app_config_dir()?.join("settings.json"),
            };
            let default_dir = paths
                .download_dir()
                .unwrap_or_else(|_| data_dir.join("downloads"));
            let settings = Settings::load(&settings_path, default_dir);
            apply_theme(app.handle(), &settings);

            let engine = Engine::open(data_dir.join("ferry.db"), engine_config(&settings))
                .map_err(|e| format!("could not open the download database: {e}"))?;
            forward_events(app.handle().clone(), engine.clone());
            app.manage(AppState {
                engine,
                settings: Mutex::new(settings),
                settings_path,
                schedule_changed: Notify::new(),
                file_icons: file_icons::FileIcons::new(paths.app_cache_dir()?),
                captures: Mutex::new(Vec::new()),
                resume_file: update::resume_file(&data_dir),
                log_dir: logging::dir(&data_dir),
                tools: media_tools::Tools::new(&data_dir),
            });
            {
                let state = app.state::<AppState>();
                state.engine.set_media_tools(state.tools.locate());
            }
            keep_yt_dlp_current(app.handle().clone());
            // Downloads that were running when an update was installed.
            {
                let state = app.state::<AppState>();
                update::resume(&state.engine, &state.resume_file);
            }
            browser::register_native_host(&data_dir);
            browser::offer_store_extension();
            browser::listen(app.handle().clone());
            run_scheduler(app.handle().clone());
            build_tray(app)?;
            // The main window starts hidden, so a start by the browser shows
            // only the download it sent.
            if !std::env::args().any(|a| a == CAPTURE_FLAG) {
                show_main_window(app.handle());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() != "main" {
                    return;
                }
                let app = window.app_handle();
                if app.state::<AppState>().settings().close_to_tray {
                    let _ = window.hide();
                    api.prevent_close();
                } else {
                    api.prevent_close();
                    quit(app);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_downloads,
            commands::get_download,
            commands::inspect_url,
            commands::add_download,
            commands::start_downloads,
            commands::start_now,
            commands::schedule_downloads,
            commands::file_icon,
            commands::queue_state,
            commands::pause_downloads,
            commands::remove_downloads,
            commands::open_file,
            commands::show_in_folder,
            commands::get_settings,
            commands::save_settings,
            commands::take_captures,
            commands::prepare_update,
            commands::update_failed,
            commands::notify,
            commands::open_logs,
            commands::media_tools_status,
            commands::install_media_tools,
            commands::update_media_tools,
            commands::inspect_media,
            commands::add_media,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Ferry");
}
