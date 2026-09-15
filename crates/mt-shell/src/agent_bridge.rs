//! Opt-in local control plane for automated Metalterm runs.
//!
//! The whole module is compiled only with the `agent-bridge` feature. A feature build still
//! opens no socket until `--agent-bridge[=PATH]` is present. Requests are newline-delimited
//! JSON over a Unix-domain socket; AppKit work is dispatched onto the main run loop.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use objc2_app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSScreen, NSWindow,
};
use objc2_foundation::{MainThreadMarker, NSNotFound, NSPoint, NSRange, NSSize, NSString};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{TerminalView, current_time};

const PROTOCOL_VERSION: u16 = 1;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_BUFFER_BYTES: usize = 16 * 1024 * 1024;
const MAX_BASELINE_BYTES: usize = 2 * 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ACTION_BASELINES: usize = 64;
const MAX_CLIENTS: usize = 16;
const DEFAULT_WAIT_MS: u64 = 5_000;
const MAX_WAIT_MS: u64 = 60_000;
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(70);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
static ACTIVE_SOCKET: Mutex<Option<PathBuf>> = Mutex::new(None);
static ACTIVE_RUNTIME: Mutex<Option<PathBuf>> = Mutex::new(None);
static ACTION_BASELINES: Mutex<Vec<ActionBaseline>> = Mutex::new(Vec::new());
static ACTIVE_CLIENTS: AtomicUsize = AtomicUsize::new(0);

/// Functional automation needs a real drawable, but usually not a full desktop-sized
/// terminal. Apply this before ordering a new window so there is no large-window flash.
/// This module is absent from production builds; performance gates keep their geometry.
pub(crate) fn place_compact_window(window: &NSWindow, mtm: MainThreadMarker) {
    if !std::env::var("MT_AGENT_COMPACT_WINDOW").is_ok_and(|value| value == "1") {
        return;
    }
    let Some(screen) = window.screen().or_else(|| NSScreen::mainScreen(mtm)) else {
        return;
    };
    let visible = screen.visibleFrame();
    let inset = 12.0;
    let chrome = window.frame().size.height - window.contentLayoutRect().size.height;
    window.setContentSize(NSSize::new(
        640.0_f64.min((visible.size.width - 2.0 * inset).max(160.0)),
        360.0_f64.min((visible.size.height - chrome - 2.0 * inset).max(120.0)),
    ));
    let frame = window.frame();
    window.setFrameOrigin(NSPoint::new(
        visible.origin.x + (visible.size.width - frame.size.width - inset).max(0.0),
        visible.origin.y + inset,
    ));
}

#[derive(Clone, Debug)]
struct ActionBaseline {
    pane_id: u64,
    semantic_known: bool,
    latest_output_block: Option<u32>,
    fallback_buffer: Option<String>,
}

struct ClientSlot;

impl Drop for ClientSlot {
    fn drop(&mut self) {
        ACTIVE_CLIENTS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Keeps the pathname owned for normal returns from `NSApplication::run`.
pub(crate) struct BridgeGuard;

impl Drop for BridgeGuard {
    fn drop(&mut self) {
        cleanup_socket();
    }
}

/// AppKit normally terminates without unwinding `run`, so the delegate also calls this from
/// `applicationWillTerminate:`. Taking the path makes the two cleanup routes idempotent.
pub(crate) fn cleanup_socket() {
    let path = ACTIVE_SOCKET
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(path) = path {
        let _ = fs::remove_file(path);
    }
    let runtime = ACTIVE_RUNTIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(runtime) = runtime {
        let _ = fs::remove_dir_all(runtime);
    }
    ACTION_BASELINES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

#[derive(Debug, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
enum Request {
    Hello,
    List,
    Snapshot {
        pane_id: Option<u64>,
        #[serde(default)]
        full_buffer: bool,
    },
    TypeText {
        pane_id: Option<u64>,
        text: String,
    },
    Key {
        pane_id: Option<u64>,
        key_code: u16,
        #[serde(default)]
        characters: String,
        #[serde(default)]
        characters_ignoring_modifiers: Option<String>,
        #[serde(default)]
        modifiers: Vec<Modifier>,
        #[serde(default)]
        repeat: bool,
        #[serde(default = "default_key_event")]
        event: KeyEvent,
    },
    Scroll {
        pane_id: Option<u64>,
        lines: f64,
    },
    Resize {
        pane_id: Option<u64>,
        width_points: f64,
        height_points: f64,
    },
    Wait {
        pane_id: Option<u64>,
        condition: WaitCondition,
        #[serde(default = "default_wait_ms")]
        timeout_ms: u64,
        #[serde(default)]
        full_buffer: bool,
    },
    Shutdown,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Modifier {
    Shift,
    Option,
    Control,
    Command,
    CapsLock,
    Function,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum KeyEvent {
    Down,
    Up,
}

fn default_key_event() -> KeyEvent {
    KeyEvent::Down
}

fn default_wait_ms() -> u64 {
    DEFAULT_WAIT_MS
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WaitCondition {
    PaneAvailable,
    BufferContains {
        text: String,
        #[serde(default)]
        new_occurrence: bool,
    },
    PromptReady,
    GridSynced,
    AlternateScreen {
        value: bool,
    },
}

#[derive(Debug, Serialize)]
struct PaneSnapshot {
    pane_id: u64,
    window_number: Option<isize>,
    window_frame_points: Option<[f64; 4]>,
    screen_frame_points: Option<[f64; 4]>,
    window_key: bool,
    first_responder: bool,
    focused: bool,
    visible: bool,
    title: Option<String>,
    cwd: Option<String>,
    shell_ready: bool,
    semantic_phase: &'static str,
    current_command_block: Option<u32>,
    latest_output_block: Option<u32>,
    bounds_points: [f64; 2],
    backing_scale: f64,
    drawable_pixels: [f64; 2],
    viewport_pixels: [f64; 2],
    grid: (u16, u16),
    session_grid: Option<(u16, u16)>,
    grid_synced: bool,
    alternate: bool,
    scrollback: usize,
    view_offset: usize,
    cursor: Option<(u16, u16)>,
    scroll_position: f64,
    selected_text: Option<String>,
    application_cursor: bool,
    application_keypad: bool,
    newline_mode: bool,
    bracketed_paste: bool,
    buffer_first_line: u64,
    buffer_end_line: u64,
    full_buffer: bool,
    buffer_truncated: bool,
    buffer: String,
    submitted_frames: u64,
    display_ticks: u64,
}

#[derive(Debug, Serialize)]
struct Failure<'a> {
    ok: bool,
    error: &'a str,
}

/// Starts the listener only when the runtime flag is present.
pub(crate) fn start_from_args() -> Result<Option<BridgeGuard>, String> {
    let Some(path) = requested_path()? else {
        return Ok(None);
    };
    prepare_socket_path(&path)?;
    let listener = UnixListener::bind(&path)
        .map_err(|error| format!("binding agent bridge {}: {error}", path.display()))?;
    if let Err(error) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
        let _ = fs::remove_file(&path);
        return Err(format!(
            "protecting agent bridge {}: {error}",
            path.display()
        ));
    }

    let thread_path = path.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("mt-agent-bridge".into())
        .spawn(move || serve(listener, &thread_path))
    {
        let _ = fs::remove_file(&path);
        return Err(format!("starting agent bridge: {error}"));
    }

    *ACTIVE_SOCKET
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(path.clone());
    *ACTIVE_RUNTIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = owned_runtime_dir();

    println!("metalterm-agent-bridge {}", path.display());
    std::io::stdout().flush().ok();
    Ok(Some(BridgeGuard))
}

fn owned_runtime_dir() -> Option<PathBuf> {
    let instance = std::env::var("MT_AGENT_INSTANCE").ok()?;
    let runtime = PathBuf::from(std::env::var_os("MT_AGENT_RUNTIME_DIR")?);
    let expected = std::env::temp_dir().join(format!("metalterm-agent-{instance}"));
    (runtime == expected).then_some(runtime)
}

fn requested_path() -> Result<Option<PathBuf>, String> {
    for arg in std::env::args_os().skip(1) {
        let text = arg.to_string_lossy();
        if text == "--agent-bridge" {
            let path =
                std::env::temp_dir().join(format!("metalterm-agent-{}.sock", std::process::id()));
            return Ok(Some(path));
        }
        if let Some(path) = text.strip_prefix("--agent-bridge=") {
            if path.is_empty() {
                return Err("--agent-bridge= requires a socket path".into());
            }
            return Ok(Some(PathBuf::from(path)));
        }
    }
    Ok(None)
}

fn prepare_socket_path(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("creating {}: {error}", parent.display()))?;
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "inspecting agent bridge {}: {error}",
                path.display()
            ));
        }
    };
    if !metadata.file_type().is_socket() {
        return Err(format!(
            "agent bridge refuses to replace non-socket {}",
            path.display()
        ));
    }
    if UnixStream::connect(path).is_ok() {
        return Err(format!(
            "agent bridge socket is already live: {}",
            path.display()
        ));
    }
    fs::remove_file(path)
        .map_err(|error| format!("removing stale socket {}: {error}", path.display()))
}

fn serve(listener: UnixListener, path: &Path) {
    for connection in listener.incoming() {
        match connection {
            Ok(stream) => {
                if ACTIVE_CLIENTS.fetch_add(1, Ordering::AcqRel) >= MAX_CLIENTS {
                    ACTIVE_CLIENTS.fetch_sub(1, Ordering::AcqRel);
                    continue;
                }
                if let Err(error) = std::thread::Builder::new()
                    .name("mt-agent-client".into())
                    .spawn(move || {
                        let _slot = ClientSlot;
                        serve_connection(stream);
                    })
                {
                    ACTIVE_CLIENTS.fetch_sub(1, Ordering::AcqRel);
                    crate::diag::log(format_args!(
                        "agent bridge could not start a client worker: {error}"
                    ));
                }
            }
            Err(error) => {
                crate::diag::log(format_args!(
                    "agent bridge {} accept failed: {error}",
                    path.display()
                ));
                break;
            }
        }
    }
}

fn serve_connection(mut stream: UnixStream) {
    let _ = stream.set_read_timeout(Some(CONNECTION_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONNECTION_TIMEOUT));
    let read = match stream.try_clone() {
        Ok(read) => read,
        Err(_) => return,
    };
    let mut reader = BufReader::new(read);
    loop {
        let mut line = Vec::new();
        let read = match reader
            .by_ref()
            .take((MAX_REQUEST_BYTES + 1) as u64)
            .read_until(b'\n', &mut line)
        {
            Ok(read) => read,
            Err(_) => return,
        };
        if read == 0 {
            return;
        }
        let oversized = line.len() > MAX_REQUEST_BYTES;
        let incomplete = !line.ends_with(b"\n");
        let response = if oversized {
            failure("request exceeds 1 MiB")
        } else if incomplete {
            failure("request must end with a newline")
        } else {
            match serde_json::from_slice::<Request>(&line) {
                Ok(Request::Wait {
                    pane_id,
                    condition,
                    timeout_ms,
                    full_buffer,
                }) => wait_for(pane_id, condition, timeout_ms, full_buffer),
                Ok(request) => on_main(move || handle(request)),
                Err(error) => failure(&format!("invalid request: {error}")),
            }
        };
        let mut bytes = match serde_json::to_vec(&response) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        if bytes.len() > MAX_RESPONSE_BYTES {
            bytes = serde_json::to_vec(&failure("response exceeds 64 MiB"))
                .unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
        }
        bytes.push(b'\n');
        if stream.write_all(&bytes).is_err() {
            return;
        }
        if oversized || incomplete {
            return;
        }
    }
}

fn on_main(job: impl FnOnce() -> Value + Send + 'static) -> Value {
    const QUEUED: u8 = 0;
    const STARTED: u8 = 1;
    const CANCELLED: u8 = 2;

    let Some(run_loop) = objc2_core_foundation::CFRunLoop::main() else {
        return failure("main run loop is unavailable");
    };
    let Some(mode) = (unsafe { objc2_core_foundation::kCFRunLoopCommonModes }) else {
        return failure("common run-loop mode is unavailable");
    };
    let (send, receive) = mpsc::sync_channel(1);
    let job = std::sync::Mutex::new(Some(job));
    let state = Arc::new(AtomicU8::new(QUEUED));
    let block_state = Arc::clone(&state);
    let block = block2::RcBlock::new(move || {
        if block_state
            .compare_exchange(QUEUED, STARTED, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let Some(job) = job
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        else {
            return;
        };
        let response = crate::view::guard_with(
            "agent bridge main-thread callback",
            failure("main-thread bridge callback failed"),
            job,
        );
        let _ = send.send(response);
    });
    unsafe { run_loop.perform_block(Some(mode.as_ref()), Some(&block)) };
    run_loop.wake_up();
    match receive.recv_timeout(Duration::from_secs(5)) {
        Ok(response) => response,
        Err(mpsc::RecvTimeoutError::Timeout)
            if state
                .compare_exchange(QUEUED, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
                .is_ok() =>
        {
            failure("main-thread bridge callback timed out before it started")
        }
        Err(mpsc::RecvTimeoutError::Timeout) => receive
            .recv()
            .unwrap_or_else(|_| failure("main-thread bridge callback was interrupted")),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            failure("main-thread bridge callback was interrupted")
        }
    }
}

fn handle(request: Request) -> Value {
    match request {
        Request::Hello => json!({
            "ok": true,
            "protocol": PROTOCOL_VERSION,
            "pid": std::process::id(),
            "instance": std::env::var("MT_AGENT_INSTANCE").ok(),
            "build": env!("CARGO_PKG_VERSION"),
            "capabilities": ["list", "snapshot", "type_text", "key", "scroll", "resize", "wait", "shutdown"],
        }),
        Request::List => {
            let panes = crate::app::agent_views()
                .iter()
                .map(|pane| snapshot(pane, false))
                .collect::<Vec<_>>();
            json!({ "ok": true, "panes": panes })
        }
        Request::Snapshot {
            pane_id,
            full_buffer,
        } => with_pane(
            pane_id,
            |pane| json!({ "ok": true, "pane": snapshot(pane, full_buffer) }),
        ),
        Request::TypeText { pane_id, text } => with_pane(pane_id, |pane| {
            if let Err(error) = focus_pane(pane) {
                return failure(&error);
            }
            remember_action_baseline(pane);
            let text = NSString::from_str(&text);
            let range = NSRange::new(NSNotFound as usize, 0);
            unsafe {
                let _: () = objc2::msg_send![pane, insertText: &*text, replacementRange: range];
            }
            json!({ "ok": true, "pane": snapshot(pane, false) })
        }),
        Request::Key {
            pane_id,
            key_code,
            characters,
            characters_ignoring_modifiers,
            modifiers,
            repeat,
            event,
        } => with_pane(pane_id, |pane| {
            let Some(window) = pane.window() else {
                return failure("pane has no window");
            };
            if !window.makeFirstResponder(Some(pane)) {
                return failure("pane refused first-responder focus");
            }
            let chars = NSString::from_str(&characters);
            let ignoring = NSString::from_str(
                characters_ignoring_modifiers
                    .as_deref()
                    .unwrap_or(&characters),
            );
            let flags = modifier_flags(&modifiers);
            let kind = match event {
                KeyEvent::Down => NSEventType::KeyDown,
                KeyEvent::Up => NSEventType::KeyUp,
            };
            if matches!(event, KeyEvent::Down) {
                remember_action_baseline(pane);
            }
            let Some(key) = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                kind,
                NSPoint::ZERO,
                flags,
                current_time(),
                window.windowNumber(),
                None,
                &chars,
                &ignoring,
                repeat,
                key_code,
            ) else {
                return failure("AppKit refused to create the key event");
            };
            let Some(mtm) = MainThreadMarker::new() else {
                return failure("key event did not run on the main thread");
            };
            NSApplication::sharedApplication(mtm).sendEvent(&key);
            json!({ "ok": true, "pane": snapshot(pane, false) })
        }),
        Request::Scroll { pane_id, lines } => with_pane(pane_id, |pane| {
            if !lines.is_finite() || lines.abs() > 1_000_000.0 {
                return failure("scroll lines must be finite and within +/-1000000");
            }
            let changed = pane.scroll_history_for_test(lines);
            json!({ "ok": true, "changed": changed, "pane": snapshot(pane, false) })
        }),
        Request::Resize {
            pane_id,
            width_points,
            height_points,
        } => with_pane(pane_id, |pane| {
            if !(width_points.is_finite()
                && height_points.is_finite()
                && width_points >= 160.0
                && height_points >= 120.0
                && width_points <= 16_384.0
                && height_points <= 16_384.0)
            {
                return failure(
                    "resize dimensions must be finite and between 160x120 and 16384x16384 points",
                );
            }
            let Some(window) = pane.window() else {
                return failure("pane has no window");
            };
            window.setContentSize(NSSize::new(width_points, height_points));
            json!({ "ok": true, "pane": snapshot(pane, false) })
        }),
        Request::Wait { .. } => failure("wait must run off the main thread"),
        Request::Shutdown => {
            let Some(mtm) = MainThreadMarker::new() else {
                return failure("shutdown did not run on the main thread");
            };
            crate::close::bypass_next_termination_confirmation();
            let app = NSApplication::sharedApplication(mtm);
            unsafe {
                let _: () = objc2::msg_send![
                    &*app,
                    performSelector: objc2::sel!(terminate:),
                    withObject: std::ptr::null::<objc2::runtime::AnyObject>(),
                    afterDelay: 0.05f64,
                ];
            }
            json!({ "ok": true, "shutting_down": true })
        }
    }
}

fn wait_for(
    pane_id: Option<u64>,
    condition: WaitCondition,
    timeout_ms: u64,
    full_buffer: bool,
) -> Value {
    let timeout_ms = timeout_ms.min(MAX_WAIT_MS);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let condition = condition_for_poll(&condition);
    let mut occurrence_baseline = None;
    loop {
        let result = on_main({
            let condition = condition.clone();
            move || poll_once(pane_id, &condition, full_buffer, occurrence_baseline)
        });
        if result.get("ready").and_then(Value::as_bool) == Some(true) {
            return wait_snapshot(pane_id, full_buffer, true);
        }
        if result.get("ok").and_then(Value::as_bool) == Some(false)
            && result.get("pending").and_then(Value::as_bool) != Some(true)
        {
            return result;
        }
        if occurrence_baseline.is_none()
            && result.get("uses_action_baseline").and_then(Value::as_bool) != Some(true)
        {
            occurrence_baseline = result.get("occurrences").and_then(Value::as_u64);
        }
        if Instant::now() >= deadline {
            return json!({
                "ok": false,
                "error": format!("condition was not met within {timeout_ms} ms"),
                "last": wait_snapshot(pane_id, full_buffer, false),
            });
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

#[derive(Clone)]
enum PollCondition {
    PaneAvailable,
    BufferContains { text: String, new_occurrence: bool },
    PromptReady,
    GridSynced,
    AlternateScreen(bool),
}

fn condition_for_poll(condition: &WaitCondition) -> PollCondition {
    match condition {
        WaitCondition::PaneAvailable => PollCondition::PaneAvailable,
        WaitCondition::BufferContains {
            text,
            new_occurrence,
        } => PollCondition::BufferContains {
            text: text.clone(),
            new_occurrence: *new_occurrence,
        },
        WaitCondition::PromptReady => PollCondition::PromptReady,
        WaitCondition::GridSynced => PollCondition::GridSynced,
        WaitCondition::AlternateScreen { value } => PollCondition::AlternateScreen(*value),
    }
}

fn poll_once(
    pane_id: Option<u64>,
    condition: &PollCondition,
    full_buffer: bool,
    occurrence_baseline: Option<u64>,
) -> Value {
    let pane = match find_pane(pane_id) {
        Ok(pane) => pane,
        Err(error) => {
            return if matches!(condition, PollCondition::PaneAvailable) {
                json!({ "ok": true, "ready": false, "pending": true })
            } else {
                failure(&error)
            };
        }
    };
    match condition {
        PollCondition::PaneAvailable => json!({ "ok": true, "ready": true }),
        PollCondition::PromptReady => {
            json!({ "ok": true, "ready": pane.agent_shell_ready() })
        }
        PollCondition::GridSynced => {
            let resize = pane.resize_snapshot();
            json!({ "ok": true, "ready": resize.session_grid == Some(resize.grid) })
        }
        PollCondition::AlternateScreen(value) => {
            json!({ "ok": true, "ready": pane.resize_snapshot().alternate == *value })
        }
        PollCondition::BufferContains {
            text,
            new_occurrence,
        } => {
            if text.is_empty() {
                return failure("buffer condition text must not be empty");
            }
            if *new_occurrence && let Some(baseline) = action_baseline(pane.agent_id()) {
                if baseline.semantic_known {
                    let (_, _, latest_output) = pane.agent_semantic_state();
                    let output = latest_output
                        .and_then(|latest| pane.agent_command_output(latest, MAX_BUFFER_BYTES));
                    let ready = new_command_output_matches(
                        baseline.latest_output_block,
                        latest_output,
                        output.as_deref(),
                        text,
                    );
                    return json!({
                        "ok": true,
                        "ready": ready,
                        "uses_action_baseline": true,
                    });
                }
                if let Some(previous) = baseline.fallback_buffer.as_deref() {
                    let (_, _, buffer, _) = pane.agent_buffer_text(true, MAX_BASELINE_BYTES);
                    let previous_occurrences = previous.matches(text).count();
                    let occurrences = buffer.matches(text).count();
                    return json!({
                        "ok": true,
                        "ready": occurrences > previous_occurrences,
                        "uses_action_baseline": true,
                    });
                }
            }
            let (_, _, buffer, _) = pane.agent_buffer_text(full_buffer, MAX_BUFFER_BYTES);
            let occurrences = buffer.matches(text).count() as u64;
            let ready = if *new_occurrence {
                occurrence_baseline.is_some_and(|baseline| occurrences > baseline)
            } else {
                occurrences > 0
            };
            json!({ "ok": true, "ready": ready, "occurrences": occurrences })
        }
    }
}

fn new_command_output_matches(
    previous_output_block: Option<u32>,
    latest_output_block: Option<u32>,
    output: Option<&str>,
    needle: &str,
) -> bool {
    latest_output_block != previous_output_block
        && latest_output_block.is_some()
        && output.is_some_and(|output| output.contains(needle))
}

fn wait_snapshot(pane_id: Option<u64>, full_buffer: bool, ready: bool) -> Value {
    on_main(move || {
        with_pane(
            pane_id,
            |pane| json!({ "ok": true, "ready": ready, "pane": snapshot(pane, full_buffer) }),
        )
    })
}

fn with_pane(pane_id: Option<u64>, action: impl FnOnce(&TerminalView) -> Value) -> Value {
    match find_pane(pane_id) {
        Ok(pane) => action(&pane),
        Err(error) => failure(&error),
    }
}

fn focus_pane(pane: &TerminalView) -> Result<(), String> {
    let window = pane
        .window()
        .ok_or_else(|| "pane has no window".to_owned())?;
    if window.makeFirstResponder(Some(pane)) {
        Ok(())
    } else {
        Err("pane refused first-responder focus".to_owned())
    }
}

fn remember_action_baseline(pane: &TerminalView) {
    let (phase, _, latest_output_block) = pane.agent_semantic_state();
    let fallback_buffer = if phase == "unknown" {
        Some(pane.agent_buffer_text(true, MAX_BASELINE_BYTES).2)
    } else {
        None
    };
    let baseline = ActionBaseline {
        pane_id: pane.agent_id(),
        semantic_known: phase != "unknown",
        latest_output_block,
        fallback_buffer,
    };
    let mut baselines = ACTION_BASELINES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = baselines
        .iter_mut()
        .find(|existing| existing.pane_id == baseline.pane_id)
    {
        *existing = baseline;
    } else {
        if baselines.len() == MAX_ACTION_BASELINES {
            baselines.remove(0);
        }
        baselines.push(baseline);
    }
}

fn action_baseline(pane_id: u64) -> Option<ActionBaseline> {
    ACTION_BASELINES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .find(|baseline| baseline.pane_id == pane_id)
        .cloned()
}

fn find_pane(pane_id: Option<u64>) -> Result<objc2::rc::Retained<TerminalView>, String> {
    let panes = crate::app::agent_views();
    if let Some(id) = pane_id {
        return panes
            .into_iter()
            .find(|pane| pane.agent_id() == id)
            .ok_or_else(|| format!("no pane with id {id}"));
    }
    panes
        .iter()
        .find(|pane| pane_is_first_responder(pane))
        .cloned()
        .or_else(|| panes.into_iter().next())
        .ok_or_else(|| "no terminal pane is available".to_owned())
}

fn snapshot(pane: &TerminalView, full_buffer: bool) -> PaneSnapshot {
    let resize = pane.resize_snapshot();
    let window = pane.window();
    let first_responder = pane_is_first_responder(pane);
    let window_key = window.as_ref().is_some_and(|window| window.isKeyWindow());
    let (application_cursor, application_keypad, newline_mode, bracketed_paste) =
        pane.agent_session_modes();
    let (semantic_phase, current_command_block, latest_output_block) = pane.agent_semantic_state();
    let (buffer_first_line, buffer_end_line, buffer, buffer_truncated) =
        pane.agent_buffer_text(full_buffer, MAX_BUFFER_BYTES);
    PaneSnapshot {
        pane_id: pane.agent_id(),
        window_number: window.as_ref().map(|window| window.windowNumber()),
        window_frame_points: window.as_ref().map(|window| rect_points(window.frame())),
        screen_frame_points: window
            .as_ref()
            .and_then(|window| window.screen())
            .map(|screen| rect_points(screen.frame())),
        window_key,
        first_responder,
        focused: window_key && first_responder,
        visible: window.as_ref().is_some_and(|window| window.isVisible()),
        title: pane.agent_title(),
        cwd: pane.session_cwd(),
        shell_ready: pane.agent_shell_ready(),
        semantic_phase,
        current_command_block,
        latest_output_block,
        bounds_points: resize.bounds_points,
        backing_scale: resize.backing_scale,
        drawable_pixels: resize.drawable_pixels,
        viewport_pixels: resize.viewport_pixels,
        grid: resize.grid,
        session_grid: resize.session_grid,
        grid_synced: resize.session_grid == Some(resize.grid),
        alternate: resize.alternate,
        scrollback: resize.scrollback,
        view_offset: resize.view_offset,
        cursor: resize.cursor,
        scroll_position: resize.scroll_position,
        selected_text: pane.selected_text_for_test(),
        application_cursor,
        application_keypad,
        newline_mode,
        bracketed_paste,
        buffer_first_line,
        buffer_end_line,
        full_buffer,
        buffer_truncated,
        buffer,
        submitted_frames: resize.submitted_frames,
        display_ticks: resize.display_ticks,
    }
}

fn rect_points(rect: objc2_foundation::NSRect) -> [f64; 4] {
    [
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    ]
}

fn pane_is_first_responder(pane: &TerminalView) -> bool {
    let Some(window) = pane.window() else {
        return false;
    };
    window
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .is_some_and(|focused| std::ptr::eq(&*focused, pane))
}

fn modifier_flags(modifiers: &[Modifier]) -> NSEventModifierFlags {
    modifiers
        .iter()
        .fold(NSEventModifierFlags::empty(), |flags, modifier| {
            flags
                | match modifier {
                    Modifier::Shift => NSEventModifierFlags::Shift,
                    Modifier::Option => NSEventModifierFlags::Option,
                    Modifier::Control => NSEventModifierFlags::Control,
                    Modifier::Command => NSEventModifierFlags::Command,
                    Modifier::CapsLock => NSEventModifierFlags::CapsLock,
                    Modifier::Function => NSEventModifierFlags::Function,
                }
        })
}

fn failure(message: &str) -> Value {
    serde_json::to_value(Failure {
        ok: false,
        error: message,
    })
    .unwrap_or_else(|_| json!({ "ok": false, "error": "serialization failed" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_versioned_requests_without_accepting_unknown_methods() {
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"method":"hello"}"#),
            Ok(Request::Hello)
        ));
        assert!(serde_json::from_str::<Request>(r#"{"method":"destroy_everything"}"#).is_err());
    }

    #[test]
    fn production_safe_socket_cleanup_refuses_regular_files() {
        let path = std::env::temp_dir().join(format!(
            "metalterm-agent-bridge-regular-file-{}",
            std::process::id()
        ));
        fs::write(&path, b"keep").unwrap();
        let error = prepare_socket_path(&path).unwrap_err();
        assert!(error.contains("refuses to replace non-socket"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn wait_timeout_is_bounded() {
        assert_eq!(default_wait_ms(), 5_000);
        assert_eq!(MAX_WAIT_MS, 60_000);
    }

    #[test]
    fn buffer_wait_requires_output_from_a_new_command_block() {
        assert!(!new_command_output_matches(
            Some(7),
            Some(7),
            Some("ready"),
            "ready"
        ));
        assert!(!new_command_output_matches(
            Some(7),
            Some(8),
            Some("different"),
            "ready"
        ));
        assert!(new_command_output_matches(
            Some(7),
            Some(8),
            Some("ready\n"),
            "ready"
        ));
    }

    #[test]
    fn raw_buffer_wait_keeps_existing_content_semantics_by_default() {
        let request = serde_json::from_str::<Request>(
            r#"{"method":"wait","condition":{"kind":"buffer_contains","text":"ready"}}"#,
        )
        .unwrap();
        let Request::Wait { condition, .. } = request else {
            panic!("parsed the wrong request");
        };
        assert!(matches!(
            condition,
            WaitCondition::BufferContains {
                new_occurrence: false,
                ..
            }
        ));
    }
}
