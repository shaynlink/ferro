//! Native `AppKit` host for the Ferro Sandbox integration example.
//!
//! The window follows current macOS conventions: a three-column split view (translucent
//! sidebar, notes list, editor), a unified toolbar with search, native empty states, and the
//! standard File, Edit and View menus. All state lives in `ferro-sandbox-core`; this host only
//! projects it into `AppKit` views and performs effects.

mod audio_capture;
mod charts;
mod controller;
mod metal_canvas;
mod sky;
mod views;
mod visualizer_view;
mod weather_map;
mod weather_view;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ferro_contracts::DocumentRepository;
use ferro_macos_runtime::{
    AlertKind, Confirmation, FileDialogResult, MacosCapabilities, MacosEventSender, MacosHost,
    NetworkRecorder, OpenPanelMode, PrivacyPane,
};
use ferro_sdk::{
    AppEventProxy, KeyModifiers, Lifecycle, MenuItem, MenuSection, MenuShortcut, ShortcutKey,
    StandardEditAction, WindowDescriptor, WindowId,
};
#[cfg(debug_assertions)]
use ferro_sdk::{FerroError, FerroErrorKind};
use ferro_services::{
    CachePolicy, CacheState, CancellationToken, HttpRequest, HttpResponse, HttpTransport,
    ReqwestTransport, RetryPolicy, execute_with_retry,
};
use ferro_storage::LiliaDocumentRepository;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, Message, available, sel};
use objc2_app_kit::{
    NSSplitViewController, NSSplitViewItem, NSSplitViewItemAccessoryViewController, NSToolbar,
    NSToolbarDisplayMode, NSView, NSViewController, NSWindow, NSWindowStyleMask,
    NSWindowToolbarStyle, NSWorkspace,
};
use objc2_foundation::{NSIndexSet, NSSize};
use ferro_sandbox_core::visualizer::CaptureStatus;
use ferro_sandbox_core::weather::{
    RADAR_INDEX_URL, RestoredWeather, WeatherLocation, WeatherRecord, air_quality_url,
    decode_air_quality, decode_forecast, decode_locations, decode_radar, forecast_url,
    geocoding_url,
};
use ferro_sandbox_core::{
    AppState, Effect, Event, NEW_NOTE_TITLE, Note, FerroSandbox, Route,
};
use serde_json::json;

use crate::controller::{ListMode, ListRow, NotebookController, route_symbol, sidebar_row};
use crate::views::{
    Editor, EmptyContent, EmptyState, NoteList, ProjectPanel, Sidebar, fill, ns, symbol,
};

use crate::audio_capture::AudioCapture;
use crate::visualizer_view::VisualizerPage;
use crate::weather_view::WeatherView;

const WINDOW_WIDTH: f64 = 1120.0;
/// Per-request timeout for the weather service.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Pause before a city search so typing does not send one request per keystroke.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);
const WINDOW_HEIGHT: f64 = 720.0;
/// Debug-only project root injected by native UI persistence tests.
const UI_TEST_PROJECT_ROOT_ENV: &str = "FERRO_UI_TEST_PROJECT_ROOT";
/// Debug-only weather response fixture used by native UI automation.
const UI_TEST_WEATHER_FIXTURE_ENV: &str = "FERRO_UI_TEST_WEATHER_FIXTURE";

fn no_folder() -> EmptyContent {
    EmptyContent {
        symbol: "folder.badge.plus",
        title: "No Project Folder",
        message: "Choose a folder to keep this notebook alongside your project. Notes are stored in its .ferro-notebook directory.".to_owned(),
        action: Some(("Open Project Folder…", sel!(openProject:))),
    }
}

fn no_selection() -> EmptyContent {
    EmptyContent {
        symbol: "square.and.pencil",
        title: "No Note Selected",
        message: "Select a note in the list, or create a new one.".to_owned(),
        action: Some(("New Note", sel!(newNote:))),
    }
}

fn choose_location() -> EmptyContent {
    EmptyContent {
        symbol: "location.magnifyingglass",
        title: "Choose a Location",
        message: "Search for a city in the toolbar to follow its weather in this project."
            .to_owned(),
        action: Some(("Search Cities", sel!(focusSearch:))),
    }
}

fn loading_weather(place: &str) -> EmptyContent {
    EmptyContent {
        symbol: "cloud.sun",
        title: "Loading Weather",
        message: format!("Fetching the forecast for {place}…"),
        action: None,
    }
}

fn capture_unavailable(reason: &str) -> EmptyContent {
    EmptyContent {
        symbol: "speaker.slash",
        title: "Sound Capture Unavailable",
        message: format!("{reason} Return to Visualizer afterwards to try again."),
        action: Some(("Open Privacy Settings…", sel!(openCaptureSettings:))),
    }
}

fn weather_unavailable(error: &str) -> EmptyContent {
    EmptyContent {
        symbol: "exclamationmark.icloud",
        title: "Weather Unavailable",
        message: error.to_owned(),
        action: Some(("Try Again", sel!(refreshWeather:))),
    }
}

/// Native views created once in [`MacosHost::build`] and updated on every render.
struct Ui {
    window: Retained<NSWindow>,
    controller: Retained<NotebookController>,
    list_item: Retained<NSSplitViewItem>,
    sidebar: Sidebar,
    list: NoteList,
    editor: Editor,
    empty: EmptyState,
    project: ProjectPanel,
    weather: WeatherView,
    visualizer: VisualizerPage,
    _split: Retained<NSSplitViewController>,
    _toolbar: Retained<NSToolbar>,
}

#[derive(Default)]
struct NotebookHost {
    ui: Option<Ui>,
    sender: Option<MacosEventSender<Event>>,
    repository: Option<LiliaDocumentRepository<Note>>,
    weather_repository: Option<LiliaDocumentRepository<WeatherRecord>>,
    /// Delivers worker-thread results back to the main thread.
    proxy: Option<AppEventProxy<Event>>,
    transport: Option<Arc<dyn HttpTransport>>,
    /// Cloneable `DevTools` recorder handed to weather worker threads.
    network: Option<NetworkRecorder>,
    forecast_request: Option<CancellationToken>,
    search_request: Option<CancellationToken>,
    /// System sound capture feeding the visualizer.
    capture: AudioCapture,
    /// Identifier of the note currently loaded into the editor views.
    shown_note: Option<String>,
    /// Section shown by the last render, used to move focus when navigating away from notes.
    shown_route: Option<Route>,
}

impl MacosHost<FerroSandbox> for NotebookHost {
    fn main_window_descriptor(&self) -> WindowDescriptor {
        WindowDescriptor::new(WindowId::main(), "Ferro Sandbox")
            .size(WINDOW_WIDTH, WINDOW_HEIGHT)
            .min_size(760.0, 460.0)
    }

    fn build_window(
        &mut self,
        id: &WindowId,
        window: &NSWindow,
        main_thread: MainThreadMarker,
        sender: MacosEventSender<Event>,
        proxy: AppEventProxy<Event>,
    ) {
        if id.is_main() {
            self.proxy = Some(proxy);
            self.build(window, main_thread, sender);
        }
    }

    fn build(
        &mut self,
        window: &NSWindow,
        main_thread: MainThreadMarker,
        sender: MacosEventSender<Event>,
    ) {
        let controller = NotebookController::new(main_thread, sender.clone());
        let target: &AnyObject = (*controller).as_ref();

        let sidebar = Sidebar::new(&*controller, sel!(openProject:), main_thread);
        let list = NoteList::new(&*controller, main_thread);
        controller.attach_tables(&sidebar.table, &list.table);

        let detail_content = NSView::new(main_thread);
        let editor = Editor::new(&*controller, main_thread);
        fill(&detail_content, &editor.view);
        let weather = WeatherView::new(main_thread);
        fill(&detail_content, &weather.view);
        let area = detail_content.safeAreaLayoutGuide();
        let visualizer = VisualizerPage::new(
            &detail_content,
            &area,
            self.capture.tap(),
            target,
            main_thread,
        );
        let empty = EmptyState::new(&detail_content, &area, target, main_thread);
        let project = ProjectPanel::new(
            &detail_content,
            &area,
            target,
            sel!(revealProject:),
            sel!(openProject:),
            main_thread,
        );

        let split = NSSplitViewController::new(main_thread);
        let sidebar_item = NSSplitViewItem::sidebarWithViewController(&view_controller(
            &sidebar.view,
            main_thread,
        ));
        sidebar_item.setMinimumThickness(180.0);
        sidebar_item.setMaximumThickness(280.0);
        let folder_accessory = NSSplitViewItemAccessoryViewController::initWithNibName_bundle(
            NSSplitViewItemAccessoryViewController::alloc(main_thread),
            None,
            None,
        );
        folder_accessory.setView(&sidebar.accessory);
        sidebar_item.addBottomAlignedAccessoryViewController(&folder_accessory);
        let list_controller = view_controller(&list.view, main_thread);
        let list_item = if available!(macos = 14.0) {
            NSSplitViewItem::contentListWithViewController(&list_controller)
        } else {
            NSSplitViewItem::splitViewItemWithViewController(&list_controller)
        };
        list_item.setMinimumThickness(220.0);
        list_item.setMaximumThickness(380.0);
        list_item.setCanCollapse(true);
        let detail_item = NSSplitViewItem::splitViewItemWithViewController(&view_controller(
            &detail_content,
            main_thread,
        ));
        detail_item.setMinimumThickness(340.0);
        split.addSplitViewItem(&sidebar_item);
        split.addSplitViewItem(&list_item);
        split.addSplitViewItem(&detail_item);
        split
            .splitView()
            .setAutosaveName(Some(&ns("FerroSandboxColumns")));

        let toolbar = configure_window(window, &split, &controller, main_thread);

        self.sender = Some(sender);
        self.ui = Some(Ui {
            window: window.retain(),
            controller,
            list_item,
            sidebar,
            list,
            editor,
            empty,
            project,
            weather,
            visualizer,
            _split: split,
            _toolbar: toolbar,
        });
    }

    fn render(&mut self, state: &AppState) {
        let Some(ui) = &self.ui else {
            return;
        };
        let shown_note = &mut self.shown_note;
        let route_changed = self.shown_route.replace(state.route) != Some(state.route);
        ui.controller.while_rendering(|| {
            render_window(ui, state);
            render_sidebar(ui, state);
            render_list(ui, state);
            render_detail(ui, state, shown_note);
            render_toolbar(ui, state);
            if route_changed && state.route != Route::Notes {
                // Keep keyboard focus in the sidebar instead of letting `AppKit` fall back to
                // the search field once the editor is hidden.
                ui.window.makeFirstResponder(Some(&ui.sidebar.table));
            }
        });
    }

    fn menu_sections(&self, state: &AppState) -> Vec<MenuSection<Event>> {
        let shift_cmd =
            |key| MenuShortcut::new(ShortcutKey::Char(key), KeyModifiers::COMMAND.with_shift());
        let edit = |title, action, key| {
            MenuItem::standard_edit(title, action, Some(MenuShortcut::cmd(key)))
        };
        let view = |route: Route, key| {
            MenuItem::command(
                format!("view.{}", route.title().to_lowercase()),
                route.title(),
                Event::Navigate(route),
            )
            .shortcut(MenuShortcut::cmd(key))
            .symbol(route_symbol(route))
        };
        vec![
            MenuSection::new(
                "File",
                vec![
                    MenuItem::command("note.new", "New Note", Event::NewNote)
                        .shortcut(MenuShortcut::cmd('n'))
                        .symbol("square.and.pencil"),
                    MenuItem::command(
                        "project.open",
                        "Open Project Folder…",
                        Event::ChooseProjectFolder,
                    )
                    .shortcut(MenuShortcut::cmd('o'))
                    .symbol("folder.badge.plus"),
                    MenuItem::separator(),
                    MenuItem::command("note.save", "Save", Event::SaveDraft)
                        .shortcut(MenuShortcut::cmd('s'))
                        .symbol("checkmark")
                        .enabled(state.project_root.is_some() && state.is_draft_dirty()),
                    MenuItem::command("note.delete", "Delete Note…", Event::DeleteDraft)
                        .symbol("trash")
                        .enabled(state.draft.is_some()),
                    MenuItem::separator(),
                    MenuItem::command(
                        "project.reveal",
                        "Show Project in Finder",
                        Event::RevealProjectFolder,
                    )
                    .shortcut(MenuShortcut::new(
                        ShortcutKey::Char('r'),
                        KeyModifiers::COMMAND.with_option(),
                    ))
                    .symbol("folder")
                    .enabled(state.project_root.is_some()),
                ],
            ),
            MenuSection::new(
                "Edit",
                vec![
                    edit("Undo", StandardEditAction::Undo, 'z'),
                    MenuItem::standard_edit("Redo", StandardEditAction::Redo, Some(shift_cmd('z'))),
                    MenuItem::separator(),
                    edit("Cut", StandardEditAction::Cut, 'x'),
                    edit("Copy", StandardEditAction::Copy, 'c'),
                    edit("Paste", StandardEditAction::Paste, 'v'),
                    edit("Select All", StandardEditAction::SelectAll, 'a'),
                ],
            ),
            MenuSection::new(
                "View",
                vec![
                    view(Route::Notes, '1'),
                    view(Route::Project, '2'),
                    view(Route::Weather, '3'),
                    view(Route::Visualizer, '4'),
                    MenuItem::separator(),
                    MenuItem::command("weather.refresh", "Refresh Weather", Event::RefreshWeather)
                        .shortcut(MenuShortcut::cmd('r'))
                        .symbol("arrow.clockwise")
                        .enabled(state.project_root.is_some() && state.weather.location.is_some()),
                    MenuItem::command(
                        "visualizer.restart",
                        "Restart Sound Capture",
                        Event::RetryCapture,
                    )
                    .symbol("waveform")
                    .enabled(
                        state.route == Route::Visualizer
                            && matches!(state.visualizer.status, CaptureStatus::Failed(_)),
                    ),
                ],
            ),
        ]
    }

    fn lifecycle_event(&mut self, lifecycle: Lifecycle) -> Option<Event> {
        if cfg!(debug_assertions)
            && lifecycle == Lifecycle::Launched
            && let Some(root) = std::env::var_os(UI_TEST_PROJECT_ROOT_ENV)
        {
            return Some(Event::ProjectFolderChosen(Some(PathBuf::from(root))));
        }
        matches!(lifecycle, Lifecycle::Deactivated | Lifecycle::Terminating)
            .then_some(Event::Autosave)
    }

    fn describe_event(&self, event: &Event) -> Option<String> {
        Some(format!("sandbox::{event:?}"))
    }

    fn describe_effect(&self, effect: &Effect) -> Option<String> {
        Some(format!("sandbox::{effect:?}"))
    }

    fn describe_state(&self, state: &AppState) -> Option<String> {
        Some(format!(
            "sandbox route={} project={} notes={} draft={} dirty={} weather_loading={} capture={:?}",
            state.route.title(),
            state.project_root.is_some(),
            state.notes.len(),
            state.draft.as_ref().map_or("none", |note| note.id.as_str()),
            state.is_draft_dirty(),
            state.weather.loading,
            state.visualizer.status,
        ))
    }

    fn devtools_snapshot(&self, state: &AppState) -> Option<serde_json::Value> {
        Some(json!({
            "kind": "ferro-sandbox",
            "route": state.route.title(),
            "storage": {
                "project_attached": state.project_root.is_some(),
                "note_store_open": self.repository.is_some(),
                "weather_store_open": self.weather_repository.is_some(),
                "notes": state.notes.len(),
                "draft_id": state.draft.as_ref().map(|note| note.id.as_str()),
                "draft_dirty": state.is_draft_dirty(),
            },
            "weather": {
                "location": state.weather.location.as_ref().map(WeatherLocation::display_name),
                "loading": state.weather.loading,
                "forecast_cached": state.weather.forecast.is_some(),
                "search_query": state.weather.query,
                "search_pending": state.weather.search_pending,
                "search_results": state.weather.results.len(),
                "error": state.weather.error,
                "search_error": state.weather.search_error,
            },
            "visualizer": {
                "capture_status": format!("{:?}", state.visualizer.status),
                "style": state.visualizer.style.title(),
                "sensitivity": state.visualizer.sensitivity,
            },
        }))
    }

    fn handle_effect(&mut self, effect: Effect, capabilities: MacosCapabilities<Event>) {
        self.network = Some(capabilities.network_recorder());
        match effect {
            Effect::ChooseProjectFolder => {
                capabilities.open(OpenPanelMode::Folder, |result| match result {
                    FileDialogResult::Selected(paths) => {
                        Event::ProjectFolderChosen(paths.into_iter().next())
                    }
                    FileDialogResult::Cancelled => Event::ProjectFolderChosen(None),
                });
            }
            Effect::RevealInFinder(path) => {
                if let Err(error) = capabilities.reveal_in_finder(&path) {
                    capabilities.alert(
                        AlertKind::Warning,
                        "The project folder can’t be shown.",
                        &error.to_string(),
                    );
                }
            }
            Effect::LoadNotes(root) => {
                let path = root.join(".ferro-notebook").join("data.lilia");
                let result = LiliaDocumentRepository::<Note>::open(path, "notes")
                    .and_then(|repository| {
                        let notes = repository.list()?;
                        self.repository = Some(repository);
                        Ok(notes)
                    })
                    .map_err(|error| error.to_string());
                self.dispatch(Event::NotesLoaded(result));
            }
            Effect::SaveNote(note) => {
                let result = self
                    .repository
                    .as_mut()
                    .ok_or_else(|| "Choose a project folder before saving".to_owned())
                    .and_then(|repository| {
                        repository
                            .upsert(&note)
                            .map(|()| note)
                            .map_err(|error| error.to_string())
                    });
                self.dispatch(Event::NoteSaved(result));
            }
            Effect::DeleteNote(note) => {
                let title = display_title(&note);
                let confirmation = capabilities.confirm(
                    &format!("Delete “{title}”?"),
                    "The note will be permanently removed from the project folder.",
                    "Delete",
                    "Cancel",
                );
                if confirmation == Confirmation::Cancelled {
                    return;
                }
                let result = self
                    .repository
                    .as_mut()
                    .ok_or_else(|| "Choose a project folder before deleting".to_owned())
                    .and_then(|repository| {
                        repository
                            .delete(&note.id)
                            .map(|()| note.id)
                            .map_err(|error| error.to_string())
                    });
                self.dispatch(Event::NoteDeleted(result));
            }
            Effect::LoadWeather(root) => self.load_weather(&root),
            Effect::SearchLocations(query) => self.search_locations(query),
            Effect::FetchForecast(location) => self.fetch_forecast(location),
            Effect::RefreshIfStale { fetched_at_ms } => {
                if cache_state(fetched_at_ms) != CacheState::Fresh {
                    self.dispatch(Event::RefreshWeather);
                }
            }
            Effect::PersistWeather(record) => self.persist_weather(&record, &capabilities),
            Effect::StartAudioCapture => {
                let proxy = self
                    .proxy
                    .clone()
                    .expect("the main window is built before effects");
                self.capture.start(proxy);
            }
            Effect::StopAudioCapture => self.capture.stop(),
            Effect::OpenCaptureSettings => {
                if let Err(error) = capabilities.open_privacy_settings(PrivacyPane::ScreenRecording)
                {
                    capabilities.alert(
                        AlertKind::Warning,
                        "System Settings couldn’t be opened.",
                        &error.to_string(),
                    );
                }
            }
        }
    }
}

/// Performs HTTPS GETs for one worker job, sharing its transport and cancellation token.
struct Fetcher {
    transport: Option<Arc<dyn HttpTransport>>,
    network: Option<NetworkRecorder>,
    token: CancellationToken,
    /// Why no transport is available, reported by every request.
    error: String,
}

#[cfg(debug_assertions)]
struct WeatherFixtureTransport {
    forecast_failure: bool,
    retry_forecast: AtomicBool,
}

#[cfg(debug_assertions)]
impl HttpTransport for WeatherFixtureTransport {
    fn execute(&self, request: &HttpRequest) -> Result<HttpResponse, FerroError> {
        if request.url.contains("geocoding-api.open-meteo.com") {
            return Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::default(),
                body: br#"{
                    "results": [{
                        "name": "Ferro City",
                        "admin1": "Testland",
                        "country": "Fixture",
                        "latitude": 48.8566,
                        "longitude": 2.3522
                    }]
                }"#
                .to_vec(),
            });
        }
        if request.url.contains("api.open-meteo.com") {
            if self.forecast_failure {
                return Err(FerroError::new(
                    FerroErrorKind::Service,
                    "fixture forecast unavailable",
                ));
            }
            if self.retry_forecast.swap(false, Ordering::SeqCst) {
                return Ok(HttpResponse {
                    status: 400,
                    headers: BTreeMap::default(),
                    body: br#"{"error":true,"reason":"fixture forecast unavailable"}"#.to_vec(),
                });
            }
            return Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::default(),
                body: br#"{"timezone":"Europe/Paris","current":{"time":"2026-12-27T14:00","temperature_2m":8.7,"apparent_temperature":6.8,"relative_humidity_2m":81,"weather_code":3,"wind_speed_10m":5.2,"is_day":1},"hourly":{"time":["2026-12-27T14:00"],"temperature_2m":[8.7],"weather_code":[3],"is_day":[1]},"daily":{"time":["2026-12-27"],"weather_code":[3],"temperature_2m_max":[9.2],"temperature_2m_min":[6.0]}}"#.to_vec(),
            });
        }
        if request.url.contains("air-quality-api.open-meteo.com") {
            return Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::default(),
                body: br#"{"current":{"european_aqi":50}}"#.to_vec(),
            });
        }
        if request.url.contains("api.rainviewer.com") {
            return Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::default(),
                body: br#"{"host":"https://tilecache.rainviewer.com","radar":{"past":[]}}"#.to_vec(),
            });
        }
        Err(FerroError::new(
            FerroErrorKind::Service,
            format!("unexpected weather fixture request: {}", request.url),
        ))
    }
}

#[cfg(debug_assertions)]
impl WeatherFixtureTransport {
    fn from_environment() -> Self {
        Self {
            forecast_failure: std::env::var(UI_TEST_WEATHER_FIXTURE_ENV)
                .ok()
                .as_deref()
                == Some("forecast-failure"),
            retry_forecast: AtomicBool::new(
                std::env::var(UI_TEST_WEATHER_FIXTURE_ENV)
                    .ok()
                    .as_deref()
                    == Some("forecast-retry"),
            ),
        }
    }
}

#[cfg(debug_assertions)]
fn weather_fixture_enabled() -> bool {
    std::env::var_os(UI_TEST_WEATHER_FIXTURE_ENV).is_some()
}

#[cfg(not(debug_assertions))]
const fn weather_fixture_enabled() -> bool {
    false
}

impl Fetcher {
    fn get(&self, label: &str, url: &str) -> Result<Vec<u8>, String> {
        let started = Instant::now();
        let result = self
            .transport
            .as_ref()
            .ok_or_else(|| self.error.clone())
            .and_then(|transport| {
                execute_with_retry(
                    &**transport,
                    &HttpRequest::get(url),
                    RetryPolicy::weather_default(),
                    &self.token,
                )
                .map_err(|error| error.to_string())
            });

        match result {
            Ok(response) => {
                let response_bytes = u64::try_from(response.body.len()).unwrap_or(u64::MAX);
                if let Some(network) = &self.network {
                    network.record_get(
                        url,
                        Some(response.status),
                        response_bytes,
                        started.elapsed(),
                        None,
                    );
                    network.record_binary_transfer(
                        label,
                        Some("application/json"),
                        response_bytes,
                        1,
                        started.elapsed(),
                        None,
                    );
                }
                Ok(response.body)
            }
            Err(error) => {
                if let Some(network) = &self.network {
                    network.record_get(url, None, 0, started.elapsed(), Some(error.clone()));
                    network.record_binary_transfer(
                        label,
                        Some("application/json"),
                        0,
                        0,
                        started.elapsed(),
                        Some(error.clone()),
                    );
                }
                Err(error)
            }
        }
    }
}

/// Independent request slots: a new request cancels the previous one in the same slot.
#[derive(Clone, Copy)]
enum Request {
    Forecast,
    Search,
}

impl NotebookHost {
    fn load_weather(&mut self, root: &Path) {
        let path = root.join(".ferro-notebook").join("weather.lilia");
        let result = LiliaDocumentRepository::<WeatherRecord>::open(path, "weather")
            .and_then(|repository| {
                let record = repository
                    .list()?
                    .into_iter()
                    .find(|record| record.id == WeatherRecord::ID);
                self.weather_repository = Some(repository);
                Ok(restore(record))
            })
            .map_err(|error| error.to_string());
        self.dispatch(Event::WeatherRestored(result));
    }

    fn search_locations(&mut self, query: String) {
        self.request(Request::Search, SEARCH_DEBOUNCE, move |fetcher| {
            Event::LocationsFound {
                result: fetcher
                    .get("weather.geocoding", &geocoding_url(&query))
                    .and_then(|body| decode_locations(&body)),
                query,
            }
        });
    }

    fn fetch_forecast(&mut self, location: WeatherLocation) {
        self.request(Request::Forecast, Duration::ZERO, move |fetcher| {
            let result = fetcher
                .get("weather.forecast", &forecast_url(&location))
                .and_then(|body| decode_forecast(&body, now_ms()))
                .map(|mut forecast| {
                    // Air quality and radar enrich the page; their failure never hides
                    // the forecast itself.
                    forecast.air_quality = fetcher
                        .get("weather.air-quality", &air_quality_url(&location))
                        .and_then(|body| decode_air_quality(&body))
                        .ok();
                    forecast.radar = fetcher
                        .get("weather.radar-index", RADAR_INDEX_URL)
                        .and_then(|body| decode_radar(&body))
                        .ok();
                    forecast
                });
            Event::ForecastLoaded { location, result }
        });
    }

    fn persist_weather(&mut self, record: &WeatherRecord, capabilities: &MacosCapabilities<Event>) {
        let result = self
            .weather_repository
            .as_mut()
            .ok_or_else(|| "No project folder is open".to_owned())
            .and_then(|repository| repository.upsert(record).map_err(|error| error.to_string()));
        if let Err(error) = result {
            capabilities.alert(
                AlertKind::Warning,
                "The weather service couldn’t be saved.",
                &error,
            );
        }
    }

    /// Runs an HTTPS GET on a worker thread with bounded retries, then delivers `finish`'s event
    /// on the main thread. A newer request in the same slot cancels this one.
    fn request<F>(&mut self, slot: Request, delay: Duration, job: F)
    where
        F: FnOnce(&Fetcher) -> Event + Send + 'static,
    {
        let network = self.network.clone();
        let token = CancellationToken::default();
        let previous = match slot {
            Request::Forecast => self.forecast_request.replace(token.clone()),
            Request::Search => self.search_request.replace(token.clone()),
        };
        if let Some(previous) = previous {
            previous.cancel();
        }
        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => {
                let fetcher = Fetcher {
                    transport: None,
                    network,
                    token,
                    error,
                };
                return self.dispatch(job(&fetcher));
            }
        };
        if weather_fixture_enabled() {
            let fetcher = Fetcher {
                transport: Some(transport),
                network,
                token,
                error: String::new(),
            };
            return self.dispatch(job(&fetcher));
        }
        let proxy = self
            .proxy
            .clone()
            .expect("the main window is built before effects");
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            if token.is_cancelled() {
                return;
            }
            let fetcher = Fetcher {
                transport: Some(transport),
                network,
                token,
                error: String::new(),
            };
            let event = job(&fetcher);
            if !fetcher.token.is_cancelled() {
                // A send error means the application is terminating; nothing is left to update.
                proxy.send(event).ok();
            }
        });
    }

    fn transport(&mut self) -> Result<Arc<dyn HttpTransport>, String> {
        if let Some(transport) = &self.transport {
            return Ok(Arc::clone(transport));
        }
        let transport: Arc<dyn HttpTransport> = {
            #[cfg(debug_assertions)]
            {
                if weather_fixture_enabled() {
                    Arc::new(WeatherFixtureTransport::from_environment())
                } else {
                    Arc::new(
                        ReqwestTransport::new(REQUEST_TIMEOUT).map_err(|error| error.to_string())?,
                    )
                }
            }
            #[cfg(not(debug_assertions))]
            {
                Arc::new(ReqwestTransport::new(REQUEST_TIMEOUT).map_err(|error| error.to_string())?)
            }
        };
        self.transport = Some(Arc::clone(&transport));
        Ok(transport)
    }

    fn dispatch(&self, event: Event) {
        self.sender
            .as_ref()
            .expect("host is built before effects")
            .dispatch(event);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

fn cache_state(fetched_at_ms: u64) -> CacheState {
    CachePolicy::weather_default().classify(Duration::from_millis(
        now_ms().saturating_sub(fetched_at_ms),
    ))
}

/// Applies the cache policy to a persisted record: expired forecasts are never shown.
fn restore(record: Option<WeatherRecord>) -> RestoredWeather {
    let Some(record) = record else {
        return RestoredWeather {
            location: None,
            forecast: None,
            fresh: false,
        };
    };
    let state = record
        .forecast
        .as_ref()
        .map_or(CacheState::Missing, |forecast| {
            cache_state(forecast.fetched_at_ms)
        });
    RestoredWeather {
        location: record.location,
        forecast: record.forecast.filter(|_| state != CacheState::Missing),
        fresh: state == CacheState::Fresh,
    }
}

/// Installs the split view and unified toolbar, sizes the window and restores its frame.
fn configure_window(
    window: &NSWindow,
    split: &NSSplitViewController,
    controller: &NotebookController,
    main_thread: MainThreadMarker,
) -> Retained<NSToolbar> {
    window.setStyleMask(window.styleMask() | NSWindowStyleMask::FullSizeContentView);
    window.setContentViewController(Some(split));
    let toolbar =
        NSToolbar::initWithIdentifier(NSToolbar::alloc(main_thread), &ns("FerroSandboxToolbar"));
    controller.install_toolbar_items(&split.splitView(), main_thread);
    toolbar.setDelegate(Some(ProtocolObject::from_ref(controller)));
    toolbar.setDisplayMode(NSToolbarDisplayMode::IconOnly);
    window.setToolbar(Some(&toolbar));
    window.setToolbarStyle(NSWindowToolbarStyle::Unified);
    window.setContentSize(NSSize::new(WINDOW_WIDTH, WINDOW_HEIGHT));
    window.center();
    window.setFrameAutosaveName(&ns("FerroSandboxMainWindow"));
    toolbar
}

fn view_controller(view: &NSView, main_thread: MainThreadMarker) -> Retained<NSViewController> {
    let controller =
        NSViewController::initWithNibName_bundle(NSViewController::alloc(main_thread), None, None);
    controller.setView(view);
    controller
}

fn display_title(note: &Note) -> &str {
    let title = note.title.trim();
    if title.is_empty() {
        NEW_NOTE_TITLE
    } else {
        title
    }
}

fn preview(note: &Note) -> String {
    note.body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(|| "No additional text".to_owned(), str::to_owned)
}

fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn select_row(table: &objc2_app_kit::NSTableView, row: Option<usize>) {
    match row {
        Some(row) => {
            if usize::try_from(table.selectedRow()).ok() != Some(row) {
                table.selectRowIndexes_byExtendingSelection(
                    &NSIndexSet::indexSetWithIndex(row),
                    false,
                );
            }
        }
        // SAFETY: `deselectAll:` ignores its sender argument.
        None => unsafe { table.deselectAll(None) },
    }
}

fn render_window(ui: &Ui, state: &AppState) {
    ui.window
        .setTitle(&ns(&format!("Ferro Sandbox — {}", state.route.title())));
    let subtitle = match state.route {
        Route::Weather if state.project_root.is_some() => {
            state.weather.location.as_ref().map_or_else(
                || "No location".to_owned(),
                ferro_sandbox_core::weather::WeatherLocation::display_name,
            )
        }
        Route::Visualizer => match &state.visualizer.status {
            CaptureStatus::Running => "Listening to your Mac’s sound".to_owned(),
            CaptureStatus::Starting => "Starting sound capture…".to_owned(),
            CaptureStatus::Idle => String::new(),
            CaptureStatus::Failed(_) => "Sound capture unavailable".to_owned(),
        },
        _ if state.is_draft_dirty() && state.project_root.is_some() => {
            format!("{} — Edited", state.status)
        }
        _ => state.status.clone(),
    };
    ui.window.setSubtitle(&ns(&subtitle));
}

fn render_sidebar(ui: &Ui, state: &AppState) {
    select_row(&ui.sidebar.table, Some(sidebar_row(state.route)));
    let temperature = state
        .weather
        .forecast
        .as_ref()
        .map_or_else(String::new, |forecast| {
            ui.weather.temperature_text(forecast.current.temperature)
        });
    ui.controller
        .set_sidebar_badges(state.notes.len(), temperature);
    let button = &ui.sidebar.folder_button;
    if let Some(root) = &state.project_root {
        button.setTitle(&ns(&folder_name(root)));
        button.setImage(symbol("folder.fill").as_deref());
        button.setToolTip(Some(&ns(&root.display().to_string())));
    } else {
        button.setTitle(&ns("Open Project Folder…"));
        button.setImage(symbol("folder.badge.plus").as_deref());
    }
}

fn note_rows(state: &AppState) -> Vec<ListRow> {
    state
        .visible_notes()
        .into_iter()
        .map(|note| ListRow {
            id: note.id.clone(),
            title: display_title(note).to_owned(),
            subtitle: preview(note),
        })
        .collect()
}

fn place_rows(ui: &Ui, state: &AppState) -> Vec<ListRow> {
    let weather = &state.weather;
    weather
        .visible_locations()
        .into_iter()
        .enumerate()
        .map(|(index, location)| {
            let current = weather
                .forecast
                .as_ref()
                .filter(|_| !weather.is_searching());
            let subtitle = current.map_or_else(
                || location.region.clone(),
                |forecast| {
                    format!(
                        "{} · {}",
                        ui.weather.temperature_text(forecast.current.temperature),
                        forecast.current.condition.description()
                    )
                },
            );
            ListRow {
                id: format!("place-{index}"),
                title: location.name.clone(),
                subtitle,
            }
        })
        .collect()
}

fn list_placeholder(state: &AppState) -> String {
    let weather = &state.weather;
    match state.route {
        Route::Weather if state.project_root.is_none() => {
            "Open a project folder to follow its weather.".to_owned()
        }
        Route::Weather if weather.is_searching() => {
            if weather.search_pending {
                "Searching…".to_owned()
            } else {
                weather
                    .search_error
                    .clone()
                    .unwrap_or_else(|| "No Places Found".to_owned())
            }
        }
        Route::Weather => "Search for a city to follow its weather.".to_owned(),
        _ if state.search.trim().is_empty() => "No Notes".to_owned(),
        _ => "No Results".to_owned(),
    }
}

fn render_list(ui: &Ui, state: &AppState) {
    let (mode, rows) = if state.route == Route::Weather {
        (ListMode::Places, place_rows(ui, state))
    } else {
        (ListMode::Notes, note_rows(state))
    };
    let empty = rows.is_empty();
    if ui.controller.set_rows(mode, rows) {
        ui.list.table.reloadData();
    }
    let selected = match mode {
        ListMode::Notes => state
            .draft
            .as_ref()
            .and_then(|draft| ui.controller.row_index(&draft.id)),
        ListMode::Places => (!empty && !state.weather.is_searching()).then_some(0),
    };
    select_row(&ui.list.table, selected);
    if let Some(row) = selected.and_then(|row| isize::try_from(row).ok()) {
        ui.list.table.scrollRowToVisible(row);
    }
    ui.list
        .placeholder
        .setStringValue(&ns(&list_placeholder(state)));
    ui.list.placeholder.setHidden(!empty);

    let collapse = matches!(state.route, Route::Project | Route::Visualizer);
    if ui.list_item.isCollapsed() != collapse {
        ui.list_item.setCollapsed(collapse);
    }
}

fn weather_empty_state(state: &AppState) -> Option<EmptyContent> {
    let weather = &state.weather;
    if state.project_root.is_none() {
        return Some(no_folder());
    }
    if weather.forecast.is_some() {
        return None;
    }
    Some(match (&weather.location, &weather.error) {
        (None, _) => choose_location(),
        (Some(_), Some(error)) if !weather.loading => weather_unavailable(error),
        (Some(location), _) => loading_weather(&location.name),
    })
}

fn render_detail(ui: &Ui, state: &AppState, shown_note: &mut Option<String>) {
    let editing = state.route == Route::Notes && state.draft.is_some();
    let project = state.route == Route::Project && state.project_root.is_some();
    ui.editor.view.setHidden(!editing);
    ui.project.view.setHidden(!project);

    let empty = match (state.route, &state.project_root) {
        (Route::Notes, _) if editing => None,
        (Route::Notes | Route::Project, None) => Some(no_folder()),
        (Route::Notes, Some(_)) => Some(no_selection()),
        (Route::Project, Some(_)) => None,
        (Route::Weather, _) => weather_empty_state(state),
        (Route::Visualizer, _) => match &state.visualizer.status {
            CaptureStatus::Failed(reason) => Some(capture_unavailable(reason)),
            CaptureStatus::Idle | CaptureStatus::Starting | CaptureStatus::Running => None,
        },
    };
    let forecast = state
        .weather
        .forecast
        .as_ref()
        .filter(|_| state.route == Route::Weather && empty.is_none());
    ui.visualizer
        .set_visible(state.route == Route::Visualizer && empty.is_none());
    ui.visualizer.render(&state.visualizer);
    ui.weather.set_visible(forecast.is_some());
    if let Some(forecast) = forecast {
        ui.weather.render(&state.weather, forecast);
    }
    match empty {
        Some(content) => ui.empty.show(&content),
        None => ui.empty.view.setHidden(true),
    }

    if let Some(root) = &state.project_root {
        let path = root.display().to_string();
        ui.project.icon.setImage(Some(
            &NSWorkspace::sharedWorkspace().iconForFile(&ns(&path)),
        ));
        ui.project.name.setStringValue(&ns(&folder_name(root)));
        ui.project.path.setStringValue(&ns(&path));
        let count = match state.notes.len() {
            1 => "1 note".to_owned(),
            count => format!("{count} notes"),
        };
        ui.project.details.setStringValue(&ns(&format!(
            "{count} stored in .ferro-notebook/data.lilia"
        )));
    }

    match &state.draft {
        Some(note) if shown_note.as_deref() != Some(note.id.as_str()) => {
            ui.editor.title.setStringValue(&ns(&note.title));
            ui.editor.body.setString(&ns(&note.body));
            if let Some(undo) = ui.window.undoManager() {
                undo.removeAllActions();
            }
            *shown_note = Some(note.id.clone());
            if editing && note.title == NEW_NOTE_TITLE && note.body.is_empty() {
                ui.window.makeFirstResponder(Some(&ui.editor.title));
            }
        }
        Some(note) => {
            if ui.editor.title.stringValue().to_string() != note.title {
                ui.editor.title.setStringValue(&ns(&note.title));
            }
            if ui.editor.body.string().to_string() != note.body {
                ui.editor.body.setString(&ns(&note.body));
            }
        }
        None => *shown_note = None,
    }
}

fn render_toolbar(ui: &Ui, state: &AppState) {
    let Some(items) = ui.controller.toolbar_items() else {
        return;
    };
    let notes = state.route == Route::Notes;
    let weather = state.route == Route::Weather;
    items.delete.setHidden(!notes);
    items.share.setHidden(!notes);
    items.delete.setEnabled(notes && state.draft.is_some());
    let can_save = state.project_root.is_some() && state.is_draft_dirty();
    items.save.setEnabled(can_save);
    items.save.setHidden(!can_save);
    let can_refresh = weather && state.project_root.is_some() && state.weather.location.is_some();
    items.refresh.setHidden(!can_refresh);
    items
        .refresh
        .setEnabled(can_refresh && !state.weather.loading);
    let shared = state
        .draft
        .as_ref()
        .filter(|_| notes)
        .map(|note| format!("{}\n\n{}", display_title(note), note.body.trim_end()));
    ui.controller.set_share_text(shared);

    items
        .search
        .setHidden(matches!(state.route, Route::Project | Route::Visualizer));
    let field = items.search.searchField();
    let (placeholder, query) = if weather {
        ("Search Cities", &state.weather.query)
    } else {
        ("Search", &state.search)
    };
    field.setPlaceholderString(Some(&ns(placeholder)));
    if field.stringValue().to_string() != *query {
        field.setStringValue(&ns(query));
    }
}

fn main() {
    ferro_macos_runtime::run::<FerroSandbox, _>(NotebookHost::default());
}
