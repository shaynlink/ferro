//! Loopback-only (`127.0.0.1`) `DevTools` JSON/HTTP server and self-contained dashboard.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ferro_testkit::{UiAction, UiTree};
use serde::{Deserialize, Serialize};

use crate::debug::DebugSession;
use crate::network::{NetworkFilter, NetworkInspector};
use crate::profiler::{Profiler, render_svg_flamegraph};
use crate::telemetry::TelemetryCollector;

/// Shared mutable `DevTools` state observed by a running Ferro application and [`LocalDevToolsServer`].
#[derive(Debug)]
pub struct DevToolsState {
    /// Reducer event trace and breakpoint state.
    pub debug: DebugSession,
    /// Span and frame profiler.
    pub profiler: Profiler,
    /// HTTP/IPC network transaction recorder.
    pub network: NetworkInspector,
    /// Most recently captured UI hierarchy.
    pub ui_tree: Option<UiTree>,
    /// Application-provided structured diagnostic snapshot.
    pub app_snapshot: Option<serde_json::Value>,
    /// Most recent native file-selection result, with paths redacted to file names.
    pub file_selection: Option<FileSelectionSnapshot>,
    /// Recent application stream or binary-transfer summaries.
    pub binary_transfers: Vec<BinaryTransferSnapshot>,
    /// Count of hot-reload triggers received via `/dev/reload`.
    pub reload_requests: u64,
    /// Count of graceful shutdown requests received via `/dev/terminate`.
    pub terminate_requests: u64,
    /// Queued UI actions awaiting execution on the native UI thread.
    pub pending_actions: Vec<QueuedUiAction>,
    /// Whether successful UI actions should be retained as a portable replay scenario.
    pub replay_recording: bool,
    /// Successful UI mutations captured while [`Self::replay_recording`] is enabled.
    pub recorded_ui_actions: Vec<UiAction>,
}

/// Portable, opt-in capture of UI mutations that can be reused as a Ferro UI scenario.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplayScenario {
    /// Stable name suitable for writing directly to a `.json` scenario file.
    pub name: String,
    /// Ordered successful UI mutations submitted through the loopback `DevTools` endpoint.
    pub steps: Vec<UiAction>,
}

/// Privacy-preserving result of a native open or save panel.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FileSelectionSnapshot {
    /// Kind of panel shown (`files`, `files-multiple`, `folder`, or `save`).
    pub mode: String,
    /// Whether the panel was confirmed instead of cancelled.
    pub confirmed: bool,
    /// Basenames only; absolute local paths are deliberately not exposed to `DevTools`.
    pub selected_names: Vec<String>,
}

/// Metadata for a completed application binary transfer or buffered stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BinaryTransferSnapshot {
    /// Host-supplied operation label.
    pub label: String,
    /// Media type when known.
    pub media_type: Option<String>,
    /// Number of bytes received or processed.
    pub bytes: u64,
    /// Number of chunks represented by this summary.
    pub chunks: u64,
    /// End-to-end transfer time in milliseconds.
    pub duration_ms: f64,
    /// Whether the transfer completed successfully.
    pub succeeded: bool,
    /// Readable failure description when it did not complete.
    pub error: Option<String>,
}

/// A UI action submitted by a loopback client and its one-shot completion channel.
///
/// Native runtimes must complete a request only after they have drained the event
/// work it produced and captured the resulting UI tree. This makes `/ui/action`
/// an action transaction rather than a best-effort queue write.
#[derive(Debug)]
pub struct QueuedUiAction {
    payload: String,
    completion: SyncSender<Result<UiTree, String>>,
}

impl QueuedUiAction {
    fn new(payload: String, completion: SyncSender<Result<UiTree, String>>) -> Self {
        Self {
            payload,
            completion,
        }
    }

    /// Returns the serialized [`UiAction`](ferro_testkit::UiAction) submitted by the client.
    #[must_use]
    pub fn payload(&self) -> &str {
        &self.payload
    }

    /// Resolves the pending HTTP request with its post-action UI snapshot or error.
    pub fn complete(self, result: Result<UiTree, String>) {
        let _ = self.completion.send(result);
    }
}

impl DevToolsState {
    /// Creates shared `DevTools` state for an application.
    #[must_use]
    pub fn new(app_name: impl Into<String>, app_id: impl Into<String>) -> Self {
        Self {
            debug: DebugSession::new(app_name, app_id, 500),
            profiler: Profiler::new(2000, 1000, 60),
            network: NetworkInspector::new(500),
            ui_tree: None,
            app_snapshot: None,
            file_selection: None,
            binary_transfers: Vec::new(),
            reload_requests: 0,
            terminate_requests: 0,
            pending_actions: Vec::new(),
            replay_recording: false,
            recorded_ui_actions: Vec::new(),
        }
    }

    /// Records a native panel result without retaining private absolute paths.
    pub fn record_file_selection(&mut self, mode: impl Into<String>, paths: Option<&[PathBuf]>) {
        self.file_selection = Some(FileSelectionSnapshot {
            mode: mode.into(),
            confirmed: paths.is_some(),
            selected_names: paths.map_or_else(Vec::new, |paths| {
                paths
                    .iter()
                    .map(|path| {
                        path.file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect()
            }),
        });
    }

    /// Retains a bounded summary of a stream or binary payload.
    pub fn record_binary_transfer(&mut self, transfer: BinaryTransferSnapshot) {
        const MAX_BINARY_TRANSFERS: usize = 100;
        if self.binary_transfers.len() == MAX_BINARY_TRANSFERS {
            self.binary_transfers.remove(0);
        }
        self.binary_transfers.push(transfer);
    }

    /// Starts a fresh opt-in UI replay recording.
    pub fn start_replay_recording(&mut self) {
        self.recorded_ui_actions.clear();
        self.replay_recording = true;
    }

    /// Stops replay recording while retaining the captured scenario for export.
    pub const fn stop_replay_recording(&mut self) {
        self.replay_recording = false;
    }

    /// Produces a scenario compatible with `ferro test ui --scenario`.
    #[must_use]
    pub fn replay_scenario(&self) -> ReplayScenario {
        ReplayScenario {
            name: format!("{}-devtools-replay", scenario_name(self.debug.app_id())),
            steps: self.recorded_ui_actions.clone(),
        }
    }
}

fn scenario_name(app_id: &str) -> String {
    app_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned()
}

/// Optional callback invoked on the main loop when `/dev/reload` or `/ui/action` arrives.
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// Running loopback `DevTools` server handle. Stops cleanly on drop or [`Self::stop`].
pub struct LocalDevToolsServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LocalDevToolsServer {
    /// Binds strictly to `127.0.0.1:<port>` (pass `0` for an ephemeral free port) and starts serving.
    ///
    /// # Errors
    ///
    /// Returns an error if the loopback TCP socket cannot bind.
    pub fn start(
        port: u16,
        state: Arc<Mutex<DevToolsState>>,
        on_wake: Option<WakeCallback>,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|error| {
            format!("could not bind DevTools server on 127.0.0.1:{port}: {error}")
        })?;
        let addr = listener
            .local_addr()
            .map_err(|error| format!("could not read DevTools socket address: {error}"))?;
        listener.set_nonblocking(true).map_err(|error| {
            format!("could not configure nonblocking DevTools listener: {error}")
        })?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let mut collector = TelemetryCollector::new();
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = handle_connection(stream, &state, &mut collector, on_wake.as_ref());
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            addr,
            stop,
            handle: Some(handle),
        })
    }

    /// Returns the bound loopback socket address (`127.0.0.1:<port>`).
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the base HTTP URL (`http://127.0.0.1:<port>`).
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Signals the background listener thread to exit and waits for it.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LocalDevToolsServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Discovery metadata written by a running Ferro app when `DevTools` are enabled.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DevToolsDiscovery {
    /// OS process identifier.
    pub pid: u32,
    /// Application name.
    pub app_name: String,
    /// Loopback `DevTools` base URL.
    pub url: String,
}

fn handle_connection(
    mut stream: TcpStream,
    state: &Arc<Mutex<DevToolsState>>,
    collector: &mut TelemetryCollector,
    on_wake: Option<&WakeCallback>,
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_nonblocking(false);
    let mut buffer = [0_u8; 8192];
    let read_len = stream.read(&mut buffer)?;
    if read_len == 0 {
        return Ok(());
    }
    let request = String::from_utf8_lossy(&buffer[..read_len]);
    let (head, body) = request.split_once("\r\n\r\n").unwrap_or((&request, ""));
    let request_line = head.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let raw_target = parts.next().unwrap_or("/");
    let path = raw_target.split('?').next().unwrap_or(raw_target);

    let (status, content_type, response_body) =
        route_request(method, path, body, state, collector, on_wake)?;

    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        response_body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(response_body.as_bytes())?;
    stream.flush()
}

fn route_request(
    method: &str,
    path: &str,
    body: &str,
    state: &Arc<Mutex<DevToolsState>>,
    collector: &mut TelemetryCollector,
    on_wake: Option<&WakeCallback>,
) -> std::io::Result<(&'static str, &'static str, String)> {
    let reply = match (method, path) {
        ("GET", "/") => (
            "200 OK",
            "text/html; charset=utf-8",
            render_dashboard_html(),
        ),
        ("GET", "/health") => (
            "200 OK",
            "application/json",
            format!("{{\"status\":\"ok\",\"pid\":{}}}", std::process::id()),
        ),
        ("GET", "/state" | "/trace") => {
            let guard = lock_state(state)?;
            ("200 OK", "application/json", guard.debug.to_json_pretty())
        }
        ("GET", "/replay") => {
            let guard = lock_state(state)?;
            (
                "200 OK",
                "application/json",
                serde_json::to_string_pretty(&guard.replay_scenario())
                    .unwrap_or_else(|_| "{}".to_owned()),
            )
        }
        ("GET", "/performance") => {
            let telemetry = collector.collect(Some(std::process::id()), Duration::ZERO);
            let guard = lock_state(state)?;
            (
                "200 OK",
                "application/json",
                serde_json::to_string_pretty(&serde_json::json!({
                    "profile": guard.profiler.summarize(),
                    "network": guard.network.summary(),
                    "telemetry": telemetry,
                }))
                .unwrap_or_else(|_| "{}".to_owned()),
            )
        }
        ("GET", "/app") => {
            let guard = lock_state(state)?;
            (
                "200 OK",
                "application/json",
                guard.app_snapshot.as_ref().map_or_else(
                    || "{\"app_snapshot\":null}".to_owned(),
                    |snapshot| {
                        serde_json::to_string_pretty(snapshot).unwrap_or_else(|_| "{}".to_owned())
                    },
                ),
            )
        }
        ("GET", "/snapshot") => {
            let telemetry = collector.collect(Some(std::process::id()), Duration::ZERO);
            let guard = lock_state(state)?;
            (
                "200 OK",
                "application/json",
                serde_json::to_string_pretty(&serde_json::json!({
                    "app": guard.app_snapshot,
                    "ui": guard.ui_tree,
                    "file_selection": guard.file_selection,
                    "binary_transfers": guard.binary_transfers,
                    "telemetry": telemetry,
                }))
                .unwrap_or_else(|_| "{}".to_owned()),
            )
        }
        ("GET", "/profile" | "/profile/trace.json" | "/profile/flamegraph.svg") => {
            serve_profile_route(path, state)?
        }
        ("GET", "/network" | "/network/har") => serve_network_route(path, state)?,
        ("GET", "/telemetry") => {
            let snapshot = collector.collect(Some(std::process::id()), Duration::ZERO);
            (
                "200 OK",
                "application/json",
                serde_json::to_string_pretty(&snapshot).unwrap_or_else(|_| "{}".to_owned()),
            )
        }
        ("GET", "/ui")
        | (
            "POST",
            "/ui/action" | "/replay/start" | "/replay/stop" | "/dev/reload" | "/dev/terminate",
        ) => serve_control_route(method, path, body, state, on_wake)?,
        _ => (
            "404 Not Found",
            "application/json",
            "{\"error\":\"not found\"}".to_owned(),
        ),
    };
    Ok(reply)
}

fn lock_state(
    state: &Arc<Mutex<DevToolsState>>,
) -> std::io::Result<std::sync::MutexGuard<'_, DevToolsState>> {
    state
        .lock()
        .map_err(|_| std::io::Error::other("devtools lock poisoned"))
}

fn serve_profile_route(
    path: &str,
    state: &Arc<Mutex<DevToolsState>>,
) -> std::io::Result<(&'static str, &'static str, String)> {
    let guard = lock_state(state)?;
    Ok(match path {
        "/profile" => {
            let summary = guard.profiler.summarize();
            (
                "200 OK",
                "application/json",
                serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".to_owned()),
            )
        }
        "/profile/trace.json" => (
            "200 OK",
            "application/json",
            guard.profiler.to_chrome_trace_json(),
        ),
        _ => {
            let folded = guard.profiler.to_folded_stacks();
            let title = format!("{} Profiler Flamegraph", guard.debug.app_name());
            (
                "200 OK",
                "image/svg+xml",
                render_svg_flamegraph(&title, &folded),
            )
        }
    })
}

fn serve_network_route(
    path: &str,
    state: &Arc<Mutex<DevToolsState>>,
) -> std::io::Result<(&'static str, &'static str, String)> {
    let guard = lock_state(state)?;
    Ok(if path == "/network/har" {
        ("200 OK", "application/json", guard.network.to_har_json())
    } else {
        let transactions = guard.network.query(&NetworkFilter::default());
        let summary = guard.network.summary();
        (
            "200 OK",
            "application/json",
            serde_json::to_string_pretty(&serde_json::json!({
                "summary": summary,
                "transactions": transactions,
            }))
            .unwrap_or_else(|_| "{}".to_owned()),
        )
    })
}

fn serve_control_route(
    method: &str,
    path: &str,
    body: &str,
    state: &Arc<Mutex<DevToolsState>>,
    on_wake: Option<&WakeCallback>,
) -> std::io::Result<(&'static str, &'static str, String)> {
    let mut guard = lock_state(state)?;
    if method == "GET" && path == "/ui" {
        let payload = guard.ui_tree.as_ref().map_or_else(
            || "{\"ui_tree\":null}".to_owned(),
            |tree| serde_json::to_string_pretty(tree).unwrap_or_else(|_| "{}".to_owned()),
        );
        return Ok(("200 OK", "application/json", payload));
    }
    if path == "/ui/action" {
        let Some(wake) = on_wake else {
            return Ok((
                "503 Service Unavailable",
                "application/json",
                "{\"error\":\"native UI runtime is unavailable\"}".to_owned(),
            ));
        };
        let (completion, response) = sync_channel(1);
        guard
            .pending_actions
            .push(QueuedUiAction::new(body.trim().to_owned(), completion));
        drop(guard);
        wake();
        return Ok(match response.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(tree)) => {
                if guard_recorded_ui_action(state, body.trim()).is_err() {
                    return Ok((
                        "500 Internal Server Error",
                        "application/json",
                        "{\"error\":\"DevTools state lock poisoned\"}".to_owned(),
                    ));
                }
                (
                    "200 OK",
                    "application/json",
                    serde_json::to_string_pretty(&tree).unwrap_or_else(|_| "{}".to_owned()),
                )
            }
            Ok(Err(error)) => (
                "422 Unprocessable Content",
                "application/json",
                serde_json::json!({ "error": error }).to_string(),
            ),
            Err(_) => (
                "504 Gateway Timeout",
                "application/json",
                "{\"error\":\"native UI action was not completed within 5 seconds\"}".to_owned(),
            ),
        });
    }
    if path == "/replay/start" {
        guard.start_replay_recording();
        return Ok((
            "200 OK",
            "application/json",
            "{\"recording\":true,\"steps\":0}".to_owned(),
        ));
    }
    if path == "/replay/stop" {
        guard.stop_replay_recording();
        let steps = guard.recorded_ui_actions.len();
        return Ok((
            "200 OK",
            "application/json",
            format!("{{\"recording\":false,\"steps\":{steps}}}"),
        ));
    }
    if path == "/dev/terminate" {
        guard.terminate_requests += 1;
        let count = guard.terminate_requests;
        drop(guard);
        if let Some(wake) = on_wake {
            wake();
        }
        return Ok((
            "200 OK",
            "application/json",
            format!("{{\"terminating\":true,\"count\":{count}}}"),
        ));
    }
    guard.reload_requests += 1;
    let count = guard.reload_requests;
    drop(guard);
    if let Some(wake) = on_wake {
        wake();
    }
    Ok((
        "200 OK",
        "application/json",
        format!("{{\"reloaded\":true,\"count\":{count}}}"),
    ))
}

fn guard_recorded_ui_action(state: &Arc<Mutex<DevToolsState>>, raw_action: &str) -> Result<(), ()> {
    let action = serde_json::from_str::<UiAction>(raw_action).map_err(|_| ())?;
    let mut guard = state.lock().map_err(|_| ())?;
    if guard.replay_recording {
        const MAX_REPLAY_ACTIONS: usize = 1_000;
        if guard.recorded_ui_actions.len() == MAX_REPLAY_ACTIONS {
            guard.recorded_ui_actions.remove(0);
        }
        guard.recorded_ui_actions.push(action);
    }
    Ok(())
}

fn render_dashboard_html() -> String {
    r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<title>Ferro DevTools</title>
<style>
  body { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; background: #0d1117; color: #e6edf3; margin: 24px; }
  h1 { margin: 0 0 12px 0; font-size: 20px; color: #58a6ff; }
  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(260px, 1fr)); gap: 12px; margin-bottom: 16px; }
  .card { background: #161b22; border: 1px solid #30363d; border-radius: 8px; padding: 12px; }
  .card h2 { margin: 0 0 8px 0; font-size: 13px; color: #8b949e; text-transform: uppercase; }
  pre { white-space: pre-wrap; word-break: break-word; margin: 0; font-size: 12px; color: #c9d1d9; max-height: 280px; overflow: auto; }
  button { background: #238636; color: #fff; border: 0; border-radius: 6px; padding: 6px 12px; cursor: pointer; font-family: inherit; }
</style>
</head>
<body>
<h1>Ferro DevTools Inspector</h1>
<p><button onclick="refreshAll()">Refresh</button> <button onclick="captureSnapshot()">Capture Snapshot</button> <button onclick="triggerReload()">Trigger Hot Reload</button> <button onclick="startReplay()">Start Replay Recording</button> <button onclick="stopReplay()">Stop & Download Replay</button></p>
<div class="grid">
  <div class="card"><h2>Sandbox State</h2><pre id="app">Loading…</pre></div>
  <div class="card"><h2>Unified Snapshot</h2><pre id="snapshot">Loading…</pre></div>
  <div class="card"><h2>System & Hardware Telemetry</h2><pre id="telemetry">Loading…</pre></div>
  <div class="card"><h2>State & Event Trace</h2><pre id="trace">Loading…</pre></div>
  <div class="card"><h2>Profiler Summary</h2><pre id="profile">Loading…</pre></div>
  <div class="card"><h2>Performance Lab</h2><pre id="performance">Loading…</pre></div>
  <div class="card"><h2>Network Inspector</h2><pre id="network">Loading…</pre></div>
  <div class="card"><h2>UI Tree</h2><pre id="ui">Loading…</pre></div>
</div>
<script>
async function fetchText(path, el) {
  try {
    const res = await fetch(path);
    document.getElementById(el).textContent = await res.text();
  } catch (e) {
    document.getElementById(el).textContent = String(e);
  }
}
function refreshAll() {
  fetchText('/app', 'app');
  fetchText('/telemetry', 'telemetry');
  fetchText('/trace', 'trace');
  fetchText('/profile', 'profile');
  fetchText('/performance', 'performance');
  fetchText('/network', 'network');
  fetchText('/ui', 'ui');
}
function captureSnapshot() { fetchText('/snapshot', 'snapshot'); }
async function triggerReload() {
  await fetch('/dev/reload', { method: 'POST' });
  refreshAll();
}
async function startReplay() {
  await fetch('/replay/start', { method: 'POST' });
}
async function stopReplay() {
  await fetch('/replay/stop', { method: 'POST' });
  const replay = await fetch('/replay').then((response) => response.text());
  const link = document.createElement('a');
  link.href = URL.createObjectURL(new Blob([replay], { type: 'application/json' }));
  link.download = 'ferro-devtools-replay.json';
  link.click();
  URL.revokeObjectURL(link.href);
}
refreshAll();
setInterval(refreshAll, 2000);
</script>
</body>
</html>
"#.to_owned()
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use ferro_testkit::{UiNode, UiRect, UiRole, UiTree};

    use super::{BinaryTransferSnapshot, DevToolsState, LocalDevToolsServer};
    use crate::network::NetworkTiming;

    fn http_get(addr: std::net::SocketAddr, req: &str) -> String {
        let mut stream = TcpStream::connect(addr).expect("connect devtools");
        stream.write_all(req.as_bytes()).expect("write request");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");
        response
    }

    #[test]
    fn serves_devtools_endpoints_and_triggers_reload_wake() {
        let state = Arc::new(Mutex::new(DevToolsState::new("Atlas", "dev.ferro.atlas")));
        {
            let mut guard = state.lock().expect("lock");
            guard
                .debug
                .record_dispatch("Launched", vec!["Render".to_owned()], 35, None, None);
            guard.profiler.measure("reduce", "state", || 1 + 1);
            guard.network.record(
                "GET",
                "http://localhost:8080/api",
                Some(200),
                vec![],
                vec![],
                0,
                128,
                NetworkTiming::default(),
                None,
            );
        }
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_clone = Arc::clone(&wakes);
        let mut server = LocalDevToolsServer::start(
            0,
            Arc::clone(&state),
            Some(Arc::new(move || {
                wakes_clone.fetch_add(1, Ordering::Relaxed);
            })),
        )
        .expect("start devtools server");

        let health = http_get(
            server.addr(),
            "GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(health.contains("200 OK"));
        assert!(health.contains("\"status\":\"ok\""));

        state.lock().expect("lock").app_snapshot = Some(serde_json::json!({
            "storage": { "notes": 1 },
            "weather": { "forecast_cached": true },
        }));
        {
            let mut guard = state.lock().expect("lock");
            guard.record_file_selection("files", Some(&[PathBuf::from("/tmp/report.bin")]));
            guard.record_binary_transfer(BinaryTransferSnapshot {
                label: "weather.forecast".to_owned(),
                media_type: Some("application/json".to_owned()),
                bytes: 512,
                chunks: 1,
                duration_ms: 42.0,
                succeeded: true,
                error: None,
            });
        }
        let app = http_get(
            server.addr(),
            "GET /app HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(app.contains("200 OK"));
        assert!(app.contains("\"notes\": 1"));
        assert!(app.contains("\"forecast_cached\": true"));

        let snapshot = http_get(
            server.addr(),
            "GET /snapshot HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(snapshot.contains("200 OK"));
        assert!(snapshot.contains("\"gpu\""));
        assert!(snapshot.contains("\"report.bin\""));
        assert!(snapshot.contains("\"weather.forecast\""));

        let svg = http_get(
            server.addr(),
            "GET /profile/flamegraph.svg HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(svg.contains("<svg"));

        let har = http_get(
            server.addr(),
            "GET /network/har HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(har.contains("\"version\": \"1.2\""));

        let reload = http_get(
            server.addr(),
            "POST /dev/reload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
        );
        assert!(reload.contains("\"reloaded\":true"));
        assert_eq!(wakes.load(Ordering::Relaxed), 1);

        let terminate = http_get(
            server.addr(),
            "POST /dev/terminate HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
        );
        assert!(terminate.contains("\"terminating\":true"));
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
        assert_eq!(
            state.lock().expect("lock").terminate_requests,
            1,
            "terminate endpoint must queue exactly one graceful shutdown"
        );

        server.stop();
    }

    #[test]
    fn performance_endpoint_combines_live_metrics() {
        let state = Arc::new(Mutex::new(DevToolsState::new("Atlas", "dev.ferro.atlas")));
        let mut server = LocalDevToolsServer::start(0, state, None).expect("start devtools server");
        let performance = http_get(
            server.addr(),
            "GET /performance HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(performance.contains("200 OK"));
        assert!(performance.contains("\"telemetry\""));
        assert!(performance.contains("\"profile\""));
        assert!(performance.contains("\"network\""));
        server.stop();
    }

    #[test]
    fn ui_action_returns_the_snapshot_confirmed_by_the_native_runtime() {
        let state = Arc::new(Mutex::new(DevToolsState::new("Atlas", "dev.ferro.atlas")));
        let state_for_wake = Arc::clone(&state);
        let mut server = LocalDevToolsServer::start(
            0,
            state,
            Some(Arc::new(move || {
                let actions = {
                    let mut guard = state_for_wake.lock().expect("lock action queue");
                    std::mem::take(&mut guard.pending_actions)
                };
                for action in actions {
                    assert!(action.payload().contains("set_text"));
                    action.complete(Ok(UiTree {
                        app_name: "Atlas".to_owned(),
                        window_id: "main".to_owned(),
                        root: UiNode::new(
                            "NSTextField",
                            UiRole::TextField,
                            UiRect::new(0.0, 0.0, 200.0, 32.0),
                        )
                        .with_id("editor.title")
                        .with_value("Updated"),
                    }));
                }
            })),
        )
        .expect("start devtools server");

        let body = r#"{"action":"set_text","selector":{"id":"editor.title"},"text":"Updated"}"#;
        let started = http_get(
            server.addr(),
            "POST /replay/start HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
        );
        assert!(started.contains("\"recording\":true"));
        let response = http_get(
            server.addr(),
            &format!(
                "POST /ui/action HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        );
        assert!(response.contains("200 OK"));
        assert!(response.contains("\"value\": \"Updated\""));

        let stopped = http_get(
            server.addr(),
            "POST /replay/stop HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
        );
        assert!(stopped.contains("\"recording\":false"));
        assert!(stopped.contains("\"steps\":1"));
        let replay = http_get(
            server.addr(),
            "GET /replay HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(replay.contains("\"name\": \"dev-ferro-atlas-devtools-replay\""));
        assert!(replay.contains("\"action\": \"set_text\""));

        server.stop();
    }
}
