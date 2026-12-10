//! Portable state and effects for the Project Notebook integration example.

use std::path::PathBuf;

use ferro_contracts::Document;
use serde::{Deserialize, Serialize};

pub mod visualizer;
pub mod weather;

use visualizer::{VisualizerState, VisualizerStyle};
use weather::{Forecast, RestoredWeather, WeatherLocation, WeatherRecord, WeatherState};

/// Shared application entry point.
pub struct ProjectNotebook;

/// Title given to notes created from the native "New Note" command.
pub const NEW_NOTE_TITLE: &str = "New Note";

/// A locally persisted note.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Note {
    /// Stable document identifier.
    pub id: String,
    /// User-facing title.
    pub title: String,
    /// Note body.
    pub body: String,
}

impl Note {
    /// Returns whether the note matches a case-insensitive search query.
    ///
    /// An empty or whitespace-only query matches every note.
    #[must_use]
    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        query.is_empty()
            || self.title.to_lowercase().contains(&query)
            || self.body.to_lowercase().contains(&query)
    }

    fn sequence(&self) -> Option<u64> {
        self.id.strip_prefix("note-")?.parse().ok()
    }
}

impl Document for Note {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Navigation destination rendered by the native host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    /// Browse and edit local notes.
    Notes,
    /// Inspect or attach the local project folder.
    Project,
    /// Inspect the project's weather service.
    Weather,
    /// Watch the Mac's sound output, visualised live.
    Visualizer,
}

impl Route {
    /// Every route, in sidebar order.
    pub const ALL: [Self; 4] = [Self::Notes, Self::Project, Self::Weather, Self::Visualizer];

    /// User-facing section name.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Notes => "Notes",
            Self::Project => "Project",
            Self::Weather => "Weather",
            Self::Visualizer => "Visualizer",
        }
    }
}

/// UI state owned by the portable reducer.
#[derive(Clone, Debug, PartialEq)]
pub struct AppState {
    /// Selected section.
    pub route: Route,
    /// Attached project folder.
    pub project_root: Option<PathBuf>,
    /// Loaded notes, in repository order.
    pub notes: Vec<Note>,
    /// Note currently edited by the native form.
    pub draft: Option<Note>,
    /// Monotonic local identifier used for newly created notes.
    pub next_note_id: u64,
    /// Current notes search query.
    pub search: String,
    /// Status suitable for a native label.
    pub status: String,
    /// The project's weather service.
    pub weather: WeatherState,
    /// The live audio visualizer.
    pub visualizer: VisualizerState,
}

impl AppState {
    /// Returns whether the draft differs from its persisted version, or was never persisted.
    #[must_use]
    pub fn is_draft_dirty(&self) -> bool {
        self.draft.as_ref().is_some_and(|draft| {
            self.notes
                .iter()
                .find(|note| note.id == draft.id)
                .is_none_or(|stored| stored != draft)
        })
    }

    /// Returns whether the draft has already been written to the project repository.
    #[must_use]
    pub fn is_draft_persisted(&self) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|draft| self.notes.iter().any(|note| note.id == draft.id))
    }

    /// Notes shown in the list: an unsaved draft first, then the newest notes, with live draft
    /// edits applied and the search query honoured.
    #[must_use]
    pub fn visible_notes(&self) -> Vec<&Note> {
        let draft = self.draft.as_ref();
        let unsaved = draft.filter(|_| !self.is_draft_persisted());
        unsaved
            .into_iter()
            .chain(self.notes.iter().rev().map(|note| match draft {
                Some(draft) if draft.id == note.id => draft,
                _ => note,
            }))
            .filter(|note| note.matches(&self.search))
            .collect()
    }

    /// Persists a dirty draft before the editor switches to another note.
    fn autosave_effect(&self) -> Option<Effect> {
        match (&self.project_root, &self.draft) {
            (Some(_), Some(draft)) if self.is_draft_dirty() => {
                Some(Effect::SaveNote(draft.clone()))
            }
            _ => None,
        }
    }
}

/// Events from native controls, capabilities, and services.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// `AppKit` finished launching.
    Launched,
    /// The user selected a navigation section.
    Navigate(Route),
    /// The user asked to attach a project folder.
    ChooseProjectFolder,
    /// Folder panel completion; cancellation is intentionally a no-op.
    ProjectFolderChosen(Option<PathBuf>),
    /// The user asked to show the attached project folder in Finder.
    RevealProjectFolder,
    /// Repository load finished.
    NotesLoaded(Result<Vec<Note>, String>),
    /// Start a new editable note.
    NewNote,
    /// Open an existing note in the editor.
    SelectNote(String),
    /// Replace the search query of the current section: notes, or cities in Weather.
    Search(String),
    /// Replace the draft title from a native text field.
    UpdateDraftTitle(String),
    /// Replace the draft body from a native text view.
    UpdateDraftBody(String),
    /// Persist the current draft.
    SaveDraft,
    /// Persist the current draft only when it has unsaved changes in an attached project.
    Autosave,
    /// Persistence completion from the native host.
    NoteSaved(Result<Note, String>),
    /// Remove the note currently open in the editor.
    DeleteDraft,
    /// Deletion completion from the native host, carrying the removed identifier.
    NoteDeleted(Result<String, String>),
    /// The project's persisted weather service was read.
    WeatherRestored(Result<RestoredWeather, String>),
    /// A city search finished for `query`.
    LocationsFound {
        /// Query the results answer; stale answers are ignored.
        query: String,
        /// Matching places, or a readable failure.
        result: Result<Vec<WeatherLocation>, String>,
    },
    /// Follow the place at this index of [`WeatherState::visible_locations`].
    ChooseLocation(usize),
    /// Request a new forecast for the followed location.
    RefreshWeather,
    /// A forecast request finished for `location`.
    ForecastLoaded {
        /// Location the forecast was requested for; answers for another place are ignored.
        location: WeatherLocation,
        /// Decoded forecast, or a readable failure.
        result: Result<Forecast, String>,
    },
    /// The system started delivering the Mac's sound output.
    CaptureStarted,
    /// Capture could not start, or the system stopped it; carries a readable reason.
    CaptureFailed(String),
    /// Try starting the capture again after a failure.
    RetryCapture,
    /// Open the privacy settings that grant audio capture.
    OpenCaptureSettings,
    /// Choose the visualizer's look.
    SetVisualizerStyle(VisualizerStyle),
    /// Change the visualizer's sensitivity multiplier.
    SetSensitivity(f64),
}

/// Work delegated to the macOS host.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Present the native folder panel.
    ChooseProjectFolder,
    /// Show a folder in Finder.
    RevealInFinder(PathBuf),
    /// Open the `LiliaDB` repository below this folder.
    LoadNotes(PathBuf),
    /// Persist a note through the selected project's document repository.
    SaveNote(Note),
    /// Remove a note from the selected project's document repository.
    DeleteNote(Note),
    /// Read the project's weather service, classifying the cached forecast's freshness.
    LoadWeather(PathBuf),
    /// Search places matching a city name.
    SearchLocations(String),
    /// Request a forecast for a location.
    FetchForecast(WeatherLocation),
    /// Dispatch [`Event::RefreshWeather`] when a forecast fetched at this instant is no longer
    /// fresh. The host owns the clock and the cache policy.
    RefreshIfStale {
        /// UNIX-millisecond instant at which the shown forecast was fetched.
        fetched_at_ms: u64,
    },
    /// Persist the project's weather service.
    PersistWeather(Box<WeatherRecord>),
    /// Start capturing the Mac's sound output for the visualizer.
    StartAudioCapture,
    /// Stop capturing the Mac's sound output.
    StopAudioCapture,
    /// Show the privacy settings that grant audio capture.
    OpenCaptureSettings,
}

impl ferro_sdk::Application for ProjectNotebook {
    type State = AppState;
    type Event = Event;
    type Effect = Effect;

    fn descriptor() -> ferro_sdk::ApplicationDescriptor {
        ferro_sdk::ApplicationDescriptor::new("Project Notebook", "dev.ferro.project-notebook")
    }

    fn initial_state() -> Self::State {
        AppState {
            route: Route::Notes,
            project_root: None,
            notes: Vec::new(),
            draft: None,
            next_note_id: 1,
            search: String::new(),
            status: "No project folder".to_owned(),
            weather: WeatherState::default(),
            visualizer: VisualizerState::default(),
        }
    }

    fn reduce(state: &mut Self::State, event: Self::Event) -> Vec<Self::Effect> {
        match event {
            Event::Launched | Event::ProjectFolderChosen(None) => Vec::new(),
            Event::Navigate(route) => state.navigate(route),
            Event::ChooseProjectFolder => state
                .autosave_effect()
                .into_iter()
                .chain([Effect::ChooseProjectFolder])
                .collect(),
            Event::RevealProjectFolder => state
                .project_root
                .clone()
                .map(Effect::RevealInFinder)
                .into_iter()
                .collect(),
            Event::ProjectFolderChosen(Some(path)) => state.open_project(path),
            Event::NotesLoaded(Ok(notes)) => state.load_notes(notes),
            Event::NewNote => state.new_note(),
            Event::SelectNote(id) => state.select_note(&id),
            Event::Search(query) => state.search(query),
            Event::UpdateDraftTitle(title) => {
                if let Some(note) = &mut state.draft {
                    note.title = title;
                }
                Vec::new()
            }
            Event::UpdateDraftBody(body) => {
                if let Some(note) = &mut state.draft {
                    note.body = body;
                }
                Vec::new()
            }
            Event::SaveDraft => state.save_draft(),
            Event::Autosave => state.autosave_effect().into_iter().collect(),
            Event::NoteSaved(Ok(note)) => state.store_saved(note),
            Event::DeleteDraft => state.delete_draft(),
            Event::NoteDeleted(Ok(id)) => state.remove_note(&id),
            Event::NotesLoaded(Err(error)) => state.fail("load", &error),
            Event::NoteSaved(Err(error)) => state.fail("save", &error),
            Event::NoteDeleted(Err(error)) => state.fail("delete", &error),
            Event::WeatherRestored(result) => state.restore_weather(result),
            Event::LocationsFound { query, result } => state.locations_found(&query, result),
            Event::ChooseLocation(index) => state.choose_location(index),
            Event::RefreshWeather => state.fetch_forecast(),
            Event::ForecastLoaded { location, result } => state.forecast_loaded(&location, result),
            Event::CaptureStarted => state.capture_started(),
            Event::CaptureFailed(reason) => state.capture_failed(reason),
            Event::RetryCapture => state.start_capture(),
            Event::OpenCaptureSettings => vec![Effect::OpenCaptureSettings],
            Event::SetVisualizerStyle(style) => {
                state.visualizer.style = style;
                Vec::new()
            }
            Event::SetSensitivity(sensitivity) => state.set_sensitivity(sensitivity),
        }
    }
}

impl AppState {
    fn open_project(&mut self, path: PathBuf) -> Vec<Effect> {
        self.status = format!("Opening {}…", path.display());
        self.project_root = Some(path.clone());
        self.notes.clear();
        self.draft = None;
        self.weather = WeatherState::default();
        vec![Effect::LoadNotes(path.clone()), Effect::LoadWeather(path)]
    }

    fn navigate(&mut self, route: Route) -> Vec<Effect> {
        let previous = std::mem::replace(&mut self.route, route);
        let mut effects = self.visualizer_route_changed(previous);
        if route == Route::Weather && !self.weather.loading {
            match &self.weather.forecast {
                Some(forecast) => effects.push(Effect::RefreshIfStale {
                    fetched_at_ms: forecast.fetched_at_ms,
                }),
                None => effects.extend(self.fetch_forecast()),
            }
        }
        effects
    }

    fn search(&mut self, query: String) -> Vec<Effect> {
        if self.route != Route::Weather {
            self.search = query;
            return Vec::new();
        }
        self.weather.search_error = None;
        let trimmed = query.trim().to_owned();
        self.weather.query = query;
        if self.project_root.is_none() || trimmed.chars().count() < 2 {
            self.weather.results.clear();
            self.weather.search_pending = false;
            return Vec::new();
        }
        self.weather.search_pending = true;
        vec![Effect::SearchLocations(trimmed)]
    }

    fn load_notes(&mut self, notes: Vec<Note>) -> Vec<Effect> {
        let highest = notes.iter().filter_map(Note::sequence).max().unwrap_or(0);
        self.next_note_id = self.next_note_id.max(highest + 1);
        self.notes = notes;
        self.status = note_count(self.notes.len());
        Vec::new()
    }

    fn new_note(&mut self) -> Vec<Effect> {
        let effects = self.autosave_effect().into_iter().collect();
        self.draft = Some(Note {
            id: format!("note-{}", self.next_note_id),
            title: NEW_NOTE_TITLE.to_owned(),
            body: String::new(),
        });
        self.next_note_id += 1;
        self.route = Route::Notes;
        self.search.clear();
        effects
    }

    fn select_note(&mut self, id: &str) -> Vec<Effect> {
        if self.draft.as_ref().is_some_and(|draft| draft.id == id) {
            return Vec::new();
        }
        let Some(note) = self.notes.iter().find(|note| note.id == id).cloned() else {
            return Vec::new();
        };
        let effects = self.autosave_effect().into_iter().collect();
        self.draft = Some(note);
        effects
    }

    fn save_draft(&mut self) -> Vec<Effect> {
        match (&self.project_root, &self.draft) {
            (Some(_), Some(note)) => vec![Effect::SaveNote(note.clone())],
            (None, _) => {
                "Choose a project folder before saving".clone_into(&mut self.status);
                Vec::new()
            }
            (_, None) => {
                "Create a note before saving".clone_into(&mut self.status);
                Vec::new()
            }
        }
    }

    fn store_saved(&mut self, note: Note) -> Vec<Effect> {
        if let Some(existing) = self.notes.iter_mut().find(|item| item.id == note.id) {
            *existing = note;
        } else {
            self.notes.push(note);
        }
        self.status = note_count(self.notes.len());
        Vec::new()
    }

    fn delete_draft(&mut self) -> Vec<Effect> {
        if self.is_draft_persisted() {
            self.draft
                .clone()
                .map(Effect::DeleteNote)
                .into_iter()
                .collect()
        } else {
            self.draft = None;
            Vec::new()
        }
    }

    fn remove_note(&mut self, id: &str) -> Vec<Effect> {
        self.notes.retain(|note| note.id != id);
        if self.draft.as_ref().is_some_and(|draft| draft.id == id) {
            self.draft = self.notes.last().cloned();
        }
        self.status = note_count(self.notes.len());
        Vec::new()
    }

    fn fail(&mut self, action: &str, error: &str) -> Vec<Effect> {
        self.status = format!("Could not {action} notes: {error}");
        Vec::new()
    }
}

impl AppState {
    fn weather_record(&self) -> WeatherRecord {
        WeatherRecord::new(self.weather.location.clone(), self.weather.forecast.clone())
    }

    fn fetch_forecast(&mut self) -> Vec<Effect> {
        let Some(location) = self
            .weather
            .location
            .clone()
            .filter(|_| self.project_root.is_some())
        else {
            return Vec::new();
        };
        self.weather.loading = true;
        self.weather.error = None;
        vec![Effect::FetchForecast(location)]
    }

    fn restore_weather(&mut self, result: Result<RestoredWeather, String>) -> Vec<Effect> {
        match result {
            Ok(restored) => {
                self.weather.location = restored.location;
                self.weather.forecast = restored.forecast;
                if restored.fresh {
                    Vec::new()
                } else {
                    self.fetch_forecast()
                }
            }
            Err(error) => {
                self.weather.error = Some(format!("Could not read the weather service: {error}"));
                Vec::new()
            }
        }
    }

    fn locations_found(
        &mut self,
        query: &str,
        result: Result<Vec<WeatherLocation>, String>,
    ) -> Vec<Effect> {
        if query != self.weather.query.trim() {
            return Vec::new();
        }
        self.weather.search_pending = false;
        match result {
            Ok(results) => self.weather.results = results,
            Err(error) => {
                self.weather.results.clear();
                self.weather.search_error = Some(error);
            }
        }
        Vec::new()
    }

    fn choose_location(&mut self, index: usize) -> Vec<Effect> {
        let Some(location) = self
            .weather
            .visible_locations()
            .get(index)
            .map(|location| (*location).clone())
        else {
            return Vec::new();
        };
        let searching = self.weather.is_searching();
        self.weather.query.clear();
        self.weather.results.clear();
        self.weather.search_error = None;
        self.weather.search_pending = false;
        if !searching || self.weather.location.as_ref() == Some(&location) {
            return Vec::new();
        }
        self.weather.location = Some(location);
        self.weather.forecast = None;
        let persist = Effect::PersistWeather(Box::new(self.weather_record()));
        [persist].into_iter().chain(self.fetch_forecast()).collect()
    }

    fn forecast_loaded(
        &mut self,
        location: &WeatherLocation,
        result: Result<Forecast, String>,
    ) -> Vec<Effect> {
        if self.weather.location.as_ref() != Some(location) {
            return Vec::new();
        }
        self.weather.loading = false;
        match result {
            Ok(forecast) => {
                self.weather.forecast = Some(forecast);
                self.weather.error = None;
                vec![Effect::PersistWeather(Box::new(self.weather_record()))]
            }
            Err(error) => {
                self.weather.error = Some(error);
                Vec::new()
            }
        }
    }
}

fn note_count(count: usize) -> String {
    match count {
        0 => "No notes".to_owned(),
        1 => "1 note".to_owned(),
        count => format!("{count} notes"),
    }
}

#[cfg(test)]
mod tests {
    use ferro_sdk::Application;

    use super::weather::{
        Condition, CurrentConditions, Forecast, RestoredWeather, WeatherLocation, WeatherRecord,
    };
    use super::{AppState, Effect, Event, Note, ProjectNotebook, Route};

    fn note(id: &str, title: &str, body: &str) -> Note {
        Note {
            id: id.to_owned(),
            title: title.to_owned(),
            body: body.to_owned(),
        }
    }

    #[test]
    fn cancellation_leaves_project_state_unchanged() {
        let mut state = ProjectNotebook::initial_state();
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::ProjectFolderChosen(None)),
            Vec::<Effect>::new()
        );
        assert!(state.project_root.is_none());
    }

    #[test]
    fn selected_folder_loads_notes_and_navigation_is_portable() {
        let mut state = ProjectNotebook::initial_state();
        let path = std::path::PathBuf::from("/tmp/notebook");
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::ProjectFolderChosen(Some(path.clone()))),
            vec![Effect::LoadNotes(path.clone()), Effect::LoadWeather(path)]
        );
        ProjectNotebook::reduce(&mut state, Event::Navigate(Route::Weather));
        assert_eq!(state.route, Route::Weather);
    }

    #[test]
    fn draft_changes_remain_pure_until_save_is_requested() {
        let mut state = ProjectNotebook::initial_state();
        ProjectNotebook::reduce(&mut state, Event::NewNote);
        ProjectNotebook::reduce(&mut state, Event::UpdateDraftTitle("Plan".to_owned()));
        assert_eq!(
            state.draft.as_ref().map(|note| note.title.as_str()),
            Some("Plan")
        );
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::SaveDraft),
            Vec::<Effect>::new()
        );
        assert!(state.status.contains("Choose a project folder"));
    }

    #[test]
    fn loaded_notes_advance_identifiers_past_existing_documents() {
        let mut state = ProjectNotebook::initial_state();
        ProjectNotebook::reduce(
            &mut state,
            Event::NotesLoaded(Ok(vec![note("note-4", "A", ""), note("note-9", "B", "")])),
        );
        ProjectNotebook::reduce(&mut state, Event::NewNote);
        assert_eq!(
            state.draft.as_ref().map(|note| note.id.as_str()),
            Some("note-10")
        );
    }

    #[test]
    fn switching_notes_autosaves_a_dirty_draft() {
        let mut state = ProjectNotebook::initial_state();
        state.project_root = Some("/tmp/notebook".into());
        ProjectNotebook::reduce(
            &mut state,
            Event::NotesLoaded(Ok(vec![
                note("note-1", "First", ""),
                note("note-2", "Second", ""),
            ])),
        );
        ProjectNotebook::reduce(&mut state, Event::SelectNote("note-1".to_owned()));
        assert!(!state.is_draft_dirty());
        ProjectNotebook::reduce(&mut state, Event::UpdateDraftBody("Edited".to_owned()));
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::SelectNote("note-2".to_owned())),
            vec![Effect::SaveNote(note("note-1", "First", "Edited"))]
        );
        ProjectNotebook::reduce(
            &mut state,
            Event::NoteSaved(Ok(note("note-1", "First", "Edited"))),
        );
        assert_eq!(
            state.draft.as_ref().map(|note| note.id.as_str()),
            Some("note-2")
        );
        assert_eq!(state.notes[0].body, "Edited");
    }

    #[test]
    fn autosave_only_persists_dirty_drafts_in_a_project() {
        let mut state = ProjectNotebook::initial_state();
        ProjectNotebook::reduce(&mut state, Event::NewNote);
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::Autosave),
            Vec::<Effect>::new()
        );
        state.project_root = Some("/tmp/notebook".into());
        let draft = state.draft.clone().expect("new note creates a draft");
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::Autosave),
            vec![Effect::SaveNote(draft.clone())]
        );
        ProjectNotebook::reduce(&mut state, Event::NoteSaved(Ok(draft)));
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::Autosave),
            Vec::<Effect>::new()
        );
    }

    #[test]
    fn visible_notes_lists_unsaved_draft_first_and_honours_search() {
        let mut state = ProjectNotebook::initial_state();
        ProjectNotebook::reduce(
            &mut state,
            Event::NotesLoaded(Ok(vec![
                note("note-1", "Groceries", "milk"),
                note("note-2", "Roadmap", "ship"),
            ])),
        );
        ProjectNotebook::reduce(&mut state, Event::NewNote);
        let ids = |state: &super::AppState| {
            state
                .visible_notes()
                .iter()
                .map(|note| note.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&state), ["note-3", "note-2", "note-1"]);
        ProjectNotebook::reduce(&mut state, Event::Search("MILK".to_owned()));
        assert_eq!(ids(&state), ["note-1"]);
    }

    #[test]
    fn deleting_persisted_note_requests_removal_and_selects_neighbour() {
        let mut state = ProjectNotebook::initial_state();
        ProjectNotebook::reduce(
            &mut state,
            Event::NotesLoaded(Ok(vec![note("note-1", "A", ""), note("note-2", "B", "")])),
        );
        ProjectNotebook::reduce(&mut state, Event::SelectNote("note-2".to_owned()));
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::DeleteDraft),
            vec![Effect::DeleteNote(note("note-2", "B", ""))]
        );
        ProjectNotebook::reduce(&mut state, Event::NoteDeleted(Ok("note-2".to_owned())));
        assert_eq!(
            state.draft.as_ref().map(|note| note.id.as_str()),
            Some("note-1")
        );
    }

    fn lyon() -> WeatherLocation {
        WeatherLocation {
            name: "Lyon".to_owned(),
            region: "France".to_owned(),
            latitude: 45.75,
            longitude: 4.85,
        }
    }

    fn forecast(fetched_at_ms: u64) -> Forecast {
        Forecast {
            timezone: "Europe/Paris".to_owned(),
            current: CurrentConditions {
                time: "2026-11-26T14:00".to_owned(),
                temperature: 8.7,
                apparent_temperature: 6.8,
                humidity: 81.0,
                wind_speed: 5.2,
                condition: Condition::Cloudy,
                is_day: true,
                dew_point: None,
                cloud_cover: None,
                pressure: None,
                wind_direction: None,
                wind_gusts: None,
                precipitation: None,
                uv_index: None,
                visibility: None,
            },
            hourly: Vec::new(),
            daily: Vec::new(),
            air_quality: None,
            radar: None,
            fetched_at_ms,
        }
    }

    fn project_in_weather() -> AppState {
        let mut state = ProjectNotebook::initial_state();
        ProjectNotebook::reduce(
            &mut state,
            Event::ProjectFolderChosen(Some("/tmp/notebook".into())),
        );
        ProjectNotebook::reduce(&mut state, Event::Navigate(Route::Weather));
        state
    }

    #[test]
    fn city_search_then_choice_follows_location_and_fetches() {
        let mut state = project_in_weather();
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::Search("L".to_owned())),
            Vec::<Effect>::new()
        );
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::Search(" Lyon ".to_owned())),
            vec![Effect::SearchLocations("Lyon".to_owned())]
        );
        ProjectNotebook::reduce(
            &mut state,
            Event::LocationsFound {
                query: "Ly".to_owned(),
                result: Ok(Vec::new()),
            },
        );
        ProjectNotebook::reduce(
            &mut state,
            Event::LocationsFound {
                query: "Lyon".to_owned(),
                result: Ok(vec![lyon()]),
            },
        );
        assert_eq!(state.weather.visible_locations(), vec![&lyon()]);
        let effects = ProjectNotebook::reduce(&mut state, Event::ChooseLocation(0));
        assert_eq!(
            effects,
            vec![
                Effect::PersistWeather(Box::new(WeatherRecord::new(Some(lyon()), None))),
                Effect::FetchForecast(lyon())
            ]
        );
        assert!(state.weather.loading);
        assert!(!state.weather.is_searching());
        assert_eq!(state.search, "", "city searches never filter notes");
    }

    #[test]
    fn forecasts_for_other_places_are_ignored_and_results_persist() {
        let mut state = project_in_weather();
        state.weather.location = Some(lyon());
        state.weather.loading = true;
        let paris = WeatherLocation {
            name: "Paris".to_owned(),
            ..lyon()
        };
        ProjectNotebook::reduce(
            &mut state,
            Event::ForecastLoaded {
                location: paris,
                result: Ok(forecast(1)),
            },
        );
        assert!(state.weather.forecast.is_none());
        assert_eq!(
            ProjectNotebook::reduce(
                &mut state,
                Event::ForecastLoaded {
                    location: lyon(),
                    result: Ok(forecast(2))
                }
            ),
            vec![Effect::PersistWeather(Box::new(WeatherRecord::new(
                Some(lyon()),
                Some(forecast(2))
            )))]
        );
        assert!(!state.weather.loading);
        ProjectNotebook::reduce(&mut state, Event::RefreshWeather);
        ProjectNotebook::reduce(
            &mut state,
            Event::ForecastLoaded {
                location: lyon(),
                result: Err("offline".to_owned()),
            },
        );
        assert_eq!(
            state.weather.forecast,
            Some(forecast(2)),
            "a failed refresh keeps the last forecast"
        );
        assert_eq!(state.weather.error.as_deref(), Some("offline"));
    }

    #[test]
    fn restored_weather_refreshes_only_when_stale_and_navigation_checks_age() {
        let mut state = ProjectNotebook::initial_state();
        ProjectNotebook::reduce(
            &mut state,
            Event::ProjectFolderChosen(Some("/tmp/notebook".into())),
        );
        let restored = RestoredWeather {
            location: Some(lyon()),
            forecast: Some(forecast(7)),
            fresh: true,
        };
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::WeatherRestored(Ok(restored.clone()))),
            Vec::<Effect>::new()
        );
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::Navigate(Route::Weather)),
            vec![Effect::RefreshIfStale { fetched_at_ms: 7 }]
        );
        let outdated = RestoredWeather {
            fresh: false,
            ..restored
        };
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::WeatherRestored(Ok(outdated))),
            vec![Effect::FetchForecast(lyon())]
        );
        assert_eq!(
            state.weather.forecast,
            Some(forecast(7)),
            "stale data stays visible while refreshing"
        );
    }
}
