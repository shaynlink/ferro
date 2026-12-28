# Ferro Sandbox

`Ferro Sandbox` is Ferro's end-to-end macOS integration app. It intentionally exercises several
real framework surfaces in one native application: local LiliaDB storage, asynchronous HTTP and
cache handling, native AppKit controls, Metal rendering, ScreenCaptureKit audio capture, and
DevTools-driven UI automation.

The project, directory and crates are all named **Ferro Sandbox**.

Run it from this repository on macOS:

```sh
cargo run -p ferro -- run --project examples/ferro-sandbox
```

Choose a folder with `Cmd+O`; the Sandbox creates `.ferro-notebook/data.lilia` below it. The app
is intentionally native: no shared widget tree is involved.

### DevTools-managed capabilities

With `FERRO_DEVTOOLS=1` (or via `ferro dev`), the loopback DevTools dashboard now exposes a
secret-free `/app` snapshot for the Sandbox. It reports the attached project and LiliaDB stores,
note/draft state, weather request/cache state, and visualizer capture/style state. Its reducer
trace records the concrete Sandbox events and effects, while the network inspector records each
Open-Meteo and RainViewer request with its total duration, response size, status or transport
failure. A worker receives only a cloneable recorder, never AppKit state.

For reproducible diagnostics, a live UI run can save one final artifact with GPU, RAM and process
telemetry alongside the Sandbox state, UI tree, file-picker result (file names only) and binary
transfer summaries:

```sh
cargo run -p ferro -- test ui --project examples/ferro-sandbox --launch \
  --scenario examples/ferro-sandbox/tests/native-edit.json \
  --snapshot-dir /tmp/ferro-sandbox-snapshots
```

### Native persistence smoke test

The macOS CI runs the note creation, edit, save, and relaunch path against a
fresh temporary folder. To reproduce it locally in a debug build:

```sh
sandbox_root="$(mktemp -d)"
FERRO_UI_TEST_PROJECT_ROOT="$sandbox_root" cargo run -p ferro -- test ui \
  --project examples/ferro-sandbox --launch \
  --scenario examples/ferro-sandbox/tests/native-persist.json
FERRO_UI_TEST_PROJECT_ROOT="$sandbox_root" cargo run -p ferro -- test ui \
  --project examples/ferro-sandbox --launch \
  --scenario examples/ferro-sandbox/tests/native-reopen.json
```

`FERRO_UI_TEST_PROJECT_ROOT` is read only in debug builds and bypasses the folder
picker for this automation path; normal app launches continue to use `Cmd+O`.

### Page and DevTools coverage

`native-pages.json` drives the Project, Weather, Visualizer and Notes routes through their
stable accessibility identifiers. Pass `--snapshot-every-step` to preserve the verified DevTools
state after each transition:

```sh
sandbox_root="$(mktemp -d)"
FERRO_UI_TEST_PROJECT_ROOT="$sandbox_root" cargo run -p ferro -- test ui \
  --project examples/ferro-sandbox --launch \
  --scenario examples/ferro-sandbox/tests/native-pages.json \
  --snapshot-dir /tmp/ferro-sandbox-pages --snapshot-every-step
```

`native-file-selection.json` covers the folder-selection callback and asserts that the snapshot
contains only the selected folder name. In debug builds,
`FERRO_UI_TEST_OPEN_PANEL_PATH=/path/to/folder` supplies a deterministic panel result; release
builds always show the real `NSOpenPanel`.

`native-weather-transfer.json` uses `FERRO_UI_TEST_WEATHER_FIXTURE=1` in debug builds to deliver
a deterministic city response through the normal weather request, reducer and `DevTools` binary
transfer path. It does not call an external service.
`native-weather-forecast-failure.json` uses
`FERRO_UI_TEST_WEATHER_FIXTURE=forecast-failure` to return the same deterministic city, then fail
its forecast request. It verifies the native recovery screen and failed network-transfer metadata.

`native-visualizer-capture.json` uses `FERRO_UI_TEST_AUDIO_CAPTURE=1` in debug builds to confirm
the visualizer's capture lifecycle reaches `Running`. It does not open a `ScreenCaptureKit` stream
or bypass the permission required by a normal app launch.
`native-visualizer-stop.json` starts that deterministic capture, returns to Notes, and verifies
that the final snapshot is `Idle`.
`native-visualizer-capture-failure.json` uses `FERRO_UI_TEST_AUDIO_CAPTURE=failure` to exercise
the unavailable-capture recovery screen without opening privacy settings or changing the system
permission. Both hooks are unavailable from release builds.

The window follows Apple's Liquid Glass guidance and relies on native AppKit components for it:

- a three-column `NSSplitViewController` whose sidebar floats on system glass, with the attached
  folder shown in a bottom split-item accessory;
- scroll views that run under the toolbar for the system scroll-edge effect;
- a unified toolbar where related buttons share one glass capsule, a system share picker
  (`NSSharingServicePickerToolbarItem`), and a prominent Save item shown only for unsaved edits;
- glass-bezel buttons in empty states, a context menu and trailing swipe-to-delete on notes,
  and SF Symbols on custom menu items.

## Weather

The Weather section follows one place per project. Search for a city in the toolbar (results
come from the [Open-Meteo](https://open-meteo.com) geocoding API, no key required), pick it in
the list, and the forecast page appears.

**Page.** A large summary, then Liquid Glass cards (`NSGlassEffectView`): 12 hours with an
animated Core Animation temperature chart and precipitation bars, 10 days with ranges coloured
by temperature, a MapKit map with the live [RainViewer](https://www.rainviewer.com) precipitation
radar, and nine metric tiles with native gauges (UV index, sun path, wind compass, precipitation,
feels like, humidity, visibility, barometer, European air quality).

**Animated sky.** Behind the page, a Metal shader (`sky.metal`, compiled at launch) paints the
sky for the current conditions: a gradient that follows the sun between sunrise and sunset,
raymarched volumetric clouds, depth-layered rain and snow with parallax, stars, lightning and
fog.

- Colour: the `CAMetalLayer` renders half-float pixels in extended linear Display P3, with
  extended dynamic range so the sun can exceed SDR white on EDR displays; charts and gauges use
  Display P3 colours.
- GPU: the low-power system device renders at half resolution at 30 fps (20 in Low Power
  Mode), pauses whenever the page is hidden or the window occluded, and freezes on one frame
  when Reduce Motion is on.

**Data.** Requests run on a worker thread through `ferro-services` (`ReqwestTransport`,
`execute_with_retry`, cancellation of superseded requests) and return through
`AppEventProxy`. Air quality and radar are optional: their failure never hides the forecast.
The location and last forecast are stored in `.ferro-notebook/weather.lilia`;
`CachePolicy::weather_default` decides on launch whether a cached forecast is shown as is
(under 10 minutes old), shown while it refreshes (under a day), or dropped. Quantities, hours
and weekdays are formatted by Foundation, following the user's locale and units.

## Visualizer

The Visualizer section shows the Mac's sound output live: whatever plays (music, video, calls)
drives a full-window Metal scene. Three styles are available from the floating glass bar —
**Orbit** (circular spectrum around a core that pulses on beats), **Spectrum** (mirrored bars
with an oscilloscope) and **Tunnel** (rings racing towards the viewer with the bass) — along with
a sensitivity slider and the system level meter (`NSLevelIndicator`).

- Capture uses `ScreenCaptureKit` audio, excluding this app's own sounds. macOS asks for
  *Screen & System Audio Recording* permission the first time; if it is refused, the page links
  to the right pane of System Settings.
- Capture runs only while the section is open, and stops as soon as you leave it.
- Analysis lives in the portable `ferro-sandbox-audio` crate: a 2048-point FFT every 512
  samples into 64 log-spaced bands, loudness, bass/mid/treble energy, a zero-crossing-stable
  oscilloscope trace and beat detection (spectral flux on the bass with an adaptive threshold).
  Samples flow from the capture queue to the renderer directly; only lifecycle changes go through
  the reducer.
- Rendering shares the weather sky's Metal plumbing (wide-gamut, EDR-capable output), runs at up
  to 60 fps (40 in Low Power Mode), pauses whenever the page is hidden, and calms down with Reduce
  Motion (slower motion, no beat flashes).

| Shortcut | Action |
| --- | --- |
| `Cmd+N` | New note |
| `Cmd+S` | Save the current note (also saved when switching notes or leaving the app) |
| `Cmd+O` | Open a project folder |
| `Cmd+1` … `Cmd+4` | Show Notes, Project, Weather, Visualizer |
| `Cmd+R` | Refresh the weather forecast |
| `Cmd+Option+R` | Show the project folder in Finder |
