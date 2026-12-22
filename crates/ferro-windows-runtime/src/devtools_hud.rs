//! Native Win32 `DevTools` HUD window displaying live telemetry, trace, profiler, and UI stats.

use ferro_sdk::{WindowDescriptor, WindowId, WindowStyle};

use crate::windows::{NativeText, NativeWindow};

/// Stable window identifier reserved for the runtime's native `DevTools` HUD.
pub const DEVTOOLS_WINDOW_ID: &str = "ferro.devtools";

/// Native Win32 `DevTools` window state.
pub struct DevToolsHud {
    text: NativeText,
}

impl DevToolsHud {
    /// Returns the window descriptor for the native `DevTools` inspector panel.
    #[must_use]
    pub fn descriptor(app_name: &str) -> WindowDescriptor {
        WindowDescriptor::new(
            WindowId::new(DEVTOOLS_WINDOW_ID),
            format!("{app_name} — Ferro DevTools"),
        )
        .size(860.0, 600.0)
        .min_size(560.0, 380.0)
        .style(WindowStyle::Standard)
    }

    /// Populates the `DevTools` window with a scrollable read-only diagnostics view.
    #[must_use]
    pub fn build(window: &NativeWindow) -> Self {
        Self {
            text: window.add_text_area("Ferro DevTools initializing…"),
        }
    }

    /// Refreshes the HUD text with a preformatted diagnostics report.
    pub fn set_text(&self, report: &str) {
        self.text.set_text(report);
    }
}
