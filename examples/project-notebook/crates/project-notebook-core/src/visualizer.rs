//! Portable state for the live audio visualizer.
//!
//! The reducer only tracks the capture lifecycle and the user's choices. Audio samples and their
//! analysis never pass through it: they flow from the capture backend straight to the renderer at
//! audio rate, which would be wasteful to route through application state.

use crate::{AppState, Effect, Route};

/// Lowest and highest sensitivity multipliers offered to the user.
pub const SENSITIVITY_RANGE: (f64, f64) = (0.25, 4.0);

/// Lifecycle of the system audio capture.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum CaptureStatus {
    /// Not capturing.
    #[default]
    Idle,
    /// Waiting for the system to grant access and start the stream.
    Starting,
    /// Receiving the Mac's sound output.
    Running,
    /// Capture could not start or was stopped by the system.
    Failed(String),
}

/// Look of the visualizer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VisualizerStyle {
    /// Circular spectrum orbiting a pulsing core.
    #[default]
    Orbit,
    /// Classic mirrored spectrum bars.
    Spectrum,
    /// A tunnel of rings racing towards the viewer on every beat.
    Tunnel,
}

impl VisualizerStyle {
    /// Every style, in the order shown to the user.
    pub const ALL: [Self; 3] = [Self::Orbit, Self::Spectrum, Self::Tunnel];

    /// User-facing name.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Orbit => "Orbit",
            Self::Spectrum => "Spectrum",
            Self::Tunnel => "Tunnel",
        }
    }
}

/// Visualizer portion of the application state.
#[derive(Clone, Debug, PartialEq)]
pub struct VisualizerState {
    /// Capture lifecycle.
    pub status: CaptureStatus,
    /// Selected look.
    pub style: VisualizerStyle,
    /// Gain applied to the analysis before rendering.
    pub sensitivity: f64,
}

impl Default for VisualizerState {
    fn default() -> Self {
        Self {
            status: CaptureStatus::Idle,
            style: VisualizerStyle::default(),
            sensitivity: 1.0,
        }
    }
}

impl AppState {
    /// Starts capturing when the visualizer opens and stops when it closes, so the Mac's sound
    /// is only listened to while it is being shown.
    pub(crate) fn visualizer_route_changed(&mut self, previous: Route) -> Vec<Effect> {
        match (
            previous == Route::Visualizer,
            self.route == Route::Visualizer,
        ) {
            (false, true) => self.start_capture(),
            (true, false) => self.stop_capture(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn start_capture(&mut self) -> Vec<Effect> {
        match self.visualizer.status {
            CaptureStatus::Idle | CaptureStatus::Failed(_) => {
                self.visualizer.status = CaptureStatus::Starting;
                vec![Effect::StartAudioCapture]
            }
            CaptureStatus::Starting | CaptureStatus::Running => Vec::new(),
        }
    }

    fn stop_capture(&mut self) -> Vec<Effect> {
        match self.visualizer.status {
            CaptureStatus::Starting | CaptureStatus::Running => {
                self.visualizer.status = CaptureStatus::Idle;
                vec![Effect::StopAudioCapture]
            }
            CaptureStatus::Idle | CaptureStatus::Failed(_) => Vec::new(),
        }
    }

    pub(crate) fn capture_started(&mut self) -> Vec<Effect> {
        if self.visualizer.status == CaptureStatus::Starting {
            self.visualizer.status = CaptureStatus::Running;
            Vec::new()
        } else {
            // The visualizer closed while the system was starting the stream.
            vec![Effect::StopAudioCapture]
        }
    }

    pub(crate) fn capture_failed(&mut self, reason: String) -> Vec<Effect> {
        if matches!(
            self.visualizer.status,
            CaptureStatus::Starting | CaptureStatus::Running
        ) {
            self.visualizer.status = CaptureStatus::Failed(reason);
        }
        Vec::new()
    }

    pub(crate) fn set_sensitivity(&mut self, sensitivity: f64) -> Vec<Effect> {
        let (low, high) = SENSITIVITY_RANGE;
        self.visualizer.sensitivity = sensitivity.clamp(low, high);
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use ferro_sdk::Application;

    use super::{CaptureStatus, SENSITIVITY_RANGE, VisualizerStyle};
    use crate::{Effect, Event, ProjectNotebook, Route};

    #[test]
    fn capture_follows_the_visualizer_route() {
        let mut state = ProjectNotebook::initial_state();
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::Navigate(Route::Visualizer)),
            vec![Effect::StartAudioCapture]
        );
        assert_eq!(state.visualizer.status, CaptureStatus::Starting);
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::Navigate(Route::Visualizer)),
            Vec::new()
        );
        ProjectNotebook::reduce(&mut state, Event::CaptureStarted);
        assert_eq!(state.visualizer.status, CaptureStatus::Running);
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::Navigate(Route::Notes)),
            vec![Effect::StopAudioCapture]
        );
        assert_eq!(state.visualizer.status, CaptureStatus::Idle);
    }

    #[test]
    fn a_stream_that_starts_after_leaving_is_stopped() {
        let mut state = ProjectNotebook::initial_state();
        ProjectNotebook::reduce(&mut state, Event::Navigate(Route::Visualizer));
        ProjectNotebook::reduce(&mut state, Event::Navigate(Route::Project));
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::CaptureStarted),
            vec![Effect::StopAudioCapture]
        );
        assert_eq!(state.visualizer.status, CaptureStatus::Idle);
    }

    #[test]
    fn failures_can_be_retried_and_settings_opened() {
        let mut state = ProjectNotebook::initial_state();
        ProjectNotebook::reduce(&mut state, Event::Navigate(Route::Visualizer));
        ProjectNotebook::reduce(&mut state, Event::CaptureFailed("denied".to_owned()));
        assert_eq!(
            state.visualizer.status,
            CaptureStatus::Failed("denied".to_owned())
        );
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::OpenCaptureSettings),
            vec![Effect::OpenCaptureSettings]
        );
        assert_eq!(
            ProjectNotebook::reduce(&mut state, Event::RetryCapture),
            vec![Effect::StartAudioCapture]
        );
    }

    #[test]
    fn style_and_sensitivity_are_user_choices() {
        let mut state = ProjectNotebook::initial_state();
        ProjectNotebook::reduce(
            &mut state,
            Event::SetVisualizerStyle(VisualizerStyle::Tunnel),
        );
        ProjectNotebook::reduce(&mut state, Event::SetSensitivity(99.0));
        assert_eq!(state.visualizer.style, VisualizerStyle::Tunnel);
        assert!((state.visualizer.sensitivity - SENSITIVITY_RANGE.1).abs() < f64::EPSILON);
    }
}
