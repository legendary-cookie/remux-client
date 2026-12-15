//! Desktop audio-only music queue (`remux.music`) on Windows and Linux via dynamically loaded
//! libmpv (`vid=no`, `vo=null`, zero GPU/render context needed).
//!
//! All libmpv calls and queue state mutations are serialized on a single dedicated worker thread
//! driven by an `mpsc::Sender<MusicCmd>`, eliminating cross-thread races and stale EOF/error
//! transitions after manual skips or `close`.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use nsh_core::JsonValue;
#[cfg(target_os = "linux")]
use nsh_platform_linux::{ComponentContext, Components, NativeComponent, gtk4 as gtk, gtk4::prelude::*};
#[cfg(target_os = "windows")]
use nsh_platform_windows::{ComponentContext, Components, NativeComponent};
use serde_json::json;

use crate::music::{Repeat, next_index, prev_index, repeat_from_code};

/// The native component name mounted by `components/music_player.rs`.
pub const NAME: &str = "remux.music";

// libmpv C API constants (client.h).
const FORMAT_FLAG: c_int = 3;
const FORMAT_DOUBLE: c_int = 5;
const EVENT_NONE: c_int = 0;
const EVENT_START_FILE: c_int = 6;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const END_FILE_REASON_EOF: c_int = 0;
const END_FILE_REASON_ERROR: c_int = 4;

#[repr(C)]
struct Event {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct EventEndFile {
    reason: c_int,
    error: c_int,
}

struct Api {
    _mpv: libloading::Library,
    create: unsafe extern "C" fn() -> *mut c_void,
    initialize: unsafe extern "C" fn(*mut c_void) -> c_int,
    terminate_destroy: unsafe extern "C" fn(*mut c_void),
    set_option_string: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
    command: unsafe extern "C" fn(*mut c_void, *mut *const c_char) -> c_int,
    set_property_string: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
    get_property: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut c_void) -> c_int,
    wait_event: unsafe extern "C" fn(*mut c_void, f64) -> *mut Event,
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
}

// SAFETY: plain C function pointers from a library loaded for the process lifetime.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

#[cfg(target_os = "windows")]
fn load_library() -> Result<libloading::Library, String> {
    crate::player::mpv_win::load_libmpv()
}

#[cfg(target_os = "linux")]
fn load_library() -> Result<libloading::Library, String> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let bundled = dir.join("lib").join("libmpv.so.2");
        if bundled.exists() {
            candidates.push(bundled.into_os_string());
        }
    }
    candidates.push(std::ffi::OsString::from("libmpv.so.2"));
    candidates.push(std::ffi::OsString::from("libmpv.so"));
    for candidate in candidates {
        // SAFETY: loading libmpv runs only library initializers.
        match unsafe { libloading::Library::new(&candidate) } {
            Ok(library) => {
                log::info!("music libmpv: {}", candidate.to_string_lossy());
                return Ok(library);
            }
            Err(error) => {
                log::debug!("music libmpv candidate {}: {error}", candidate.to_string_lossy());
            }
        }
    }
    Err("libmpv.so.2 was not found on this system".to_owned())
}

fn api() -> Result<&'static Api, String> {
    static API: std::sync::OnceLock<Result<Api, String>> = std::sync::OnceLock::new();
    API.get_or_init(|| {
        let mpv = load_library()?;
        macro_rules! function {
            ($library:expr, $name:literal) => {
                // SAFETY: symbol signatures match libmpv client.h.
                match unsafe { $library.get($name) } {
                    Ok(symbol) => *symbol,
                    Err(error) => {
                        return Err(format!("libmpv lacks a required symbol: {error}"));
                    }
                }
            };
        }
        Ok(Api {
            create: function!(mpv, b"mpv_create\0"),
            initialize: function!(mpv, b"mpv_initialize\0"),
            terminate_destroy: function!(mpv, b"mpv_terminate_destroy\0"),
            set_option_string: function!(mpv, b"mpv_set_option_string\0"),
            command: function!(mpv, b"mpv_command\0"),
            set_property_string: function!(mpv, b"mpv_set_property_string\0"),
            get_property: function!(mpv, b"mpv_get_property\0"),
            wait_event: function!(mpv, b"mpv_wait_event\0"),
            error_string: function!(mpv, b"mpv_error_string\0"),
            _mpv: mpv,
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn c(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq)]
struct TrackItem {
    url: String,
    duration_ms: f64,
}

#[derive(Debug, PartialEq, Eq)]
enum QueueAction {
    None,
    Load { url: String, play: bool },
    Stop,
    SeekZero,
}

/// Pure, single-threaded desktop music queue state machine.
///
/// Tracks `pending_loads` (incremented on every `loadfile`, decremented on `EVENT_START_FILE`)
/// and `closed` so delayed `MPV_EVENT_END_FILE` events from a superseded or stopped track can
/// never erroneously advance the queue or overwrite error state.
#[derive(Default)]
struct DesktopQueueState {
    tracks: Vec<TrackItem>,
    index: usize,
    repeat: Repeat,
    loaded: bool,
    closed: bool,
    playing_wanted: bool,
    ended: bool,
    failed_in_a_row: usize,
    error: String,
    generation: u64,
    pending_loads: usize,
}

impl DesktopQueueState {
    fn set_queue(&mut self, tracks: Vec<TrackItem>, index: usize, play: bool) -> QueueAction {
        if tracks.is_empty() {
            return self.close();
        }
        let index = index.min(tracks.len() - 1);
        let url = tracks[index].url.clone();
        self.tracks = tracks;
        self.index = index;
        self.loaded = true;
        self.closed = false;
        self.playing_wanted = play;
        self.ended = false;
        self.failed_in_a_row = 0;
        self.error.clear();
        self.generation += 1;
        self.pending_loads += 1;
        QueueAction::Load { url, play }
    }

    fn replace_queue(&mut self, tracks: Vec<TrackItem>, index: usize) {
        if tracks.is_empty() {
            return;
        }
        self.tracks = tracks;
        self.index = index.min(self.tracks.len() - 1);
        self.loaded = true;
        self.closed = false;
    }

    fn play(&mut self) -> QueueAction {
        self.playing_wanted = true;
        if self.ended && !self.closed && !self.tracks.is_empty() {
            self.ended = false;
            self.error.clear();
            self.generation += 1;
            self.pending_loads += 1;
            let url = self.tracks[self.index.min(self.tracks.len() - 1)].url.clone();
            return QueueAction::Load { url, play: true };
        }
        QueueAction::None
    }

    fn pause(&mut self) {
        self.playing_wanted = false;
    }

    fn skip_to(&mut self, target: usize) -> QueueAction {
        if target >= self.tracks.len() {
            return QueueAction::None;
        }
        self.index = target;
        self.closed = false;
        self.ended = false;
        self.playing_wanted = true;
        self.failed_in_a_row = 0;
        self.error.clear();
        self.generation += 1;
        self.pending_loads += 1;
        QueueAction::Load {
            url: self.tracks[target].url.clone(),
            play: true,
        }
    }

    fn next(&mut self) -> QueueAction {
        if self.tracks.is_empty() {
            return QueueAction::None;
        }
        let target = if self.index + 1 < self.tracks.len() {
            Some(self.index + 1)
        } else if self.repeat != Repeat::Off {
            Some(0)
        } else {
            None
        };
        match target {
            Some(idx) => self.skip_to(idx),
            None => QueueAction::None,
        }
    }

    fn previous(&mut self, position_ms: f64) -> QueueAction {
        if position_ms > 3_000.0 || self.tracks.is_empty() {
            return QueueAction::SeekZero;
        }
        match prev_index(self.index, self.tracks.len(), self.repeat) {
            Some(idx) => self.skip_to(idx),
            None => QueueAction::SeekZero,
        }
    }

    fn set_repeat(&mut self, mode: Repeat) {
        self.repeat = mode;
    }

    fn close(&mut self) -> QueueAction {
        self.tracks.clear();
        self.index = 0;
        self.loaded = false;
        self.closed = true;
        self.playing_wanted = false;
        self.ended = false;
        self.failed_in_a_row = 0;
        self.error.clear();
        self.generation += 1;
        self.pending_loads = 0;
        QueueAction::Stop
    }

    fn on_start_file(&mut self) {
        self.pending_loads = self.pending_loads.saturating_sub(1);
    }

    fn on_file_loaded(&mut self) {
        if self.closed || self.pending_loads > 0 {
            return;
        }
        self.failed_in_a_row = 0;
        self.error.clear();
        self.ended = false;
    }

    fn on_end_file(&mut self, reason: c_int, error_text: Option<String>) -> QueueAction {
        if self.closed || !self.loaded || self.tracks.is_empty() || self.pending_loads > 0 {
            return QueueAction::None;
        }
        match reason {
            END_FILE_REASON_EOF => {
                if let Some(next_idx) = next_index(self.index, self.tracks.len(), self.repeat) {
                    self.index = next_idx;
                    self.ended = false;
                    self.playing_wanted = true;
                    self.generation += 1;
                    self.pending_loads += 1;
                    QueueAction::Load {
                        url: self.tracks[next_idx].url.clone(),
                        play: true,
                    }
                } else {
                    self.ended = true;
                    self.playing_wanted = false;
                    QueueAction::None
                }
            }
            END_FILE_REASON_ERROR => {
                self.error = error_text
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "No stream was found for this track.".to_owned());
                self.failed_in_a_row += 1;
                if self.failed_in_a_row < self.tracks.len()
                    && let Some(next_idx) = next_index(self.index, self.tracks.len(), self.repeat)
                    && next_idx != self.index
                {
                    self.index = next_idx;
                    self.generation += 1;
                    self.pending_loads += 1;
                    QueueAction::Load {
                        url: self.tracks[next_idx].url.clone(),
                        play: true,
                    }
                } else {
                    self.ended = true;
                    self.playing_wanted = false;
                    QueueAction::None
                }
            }
            _ => QueueAction::None,
        }
    }

    fn current_duration_ms(&self) -> f64 {
        self.tracks.get(self.index).map_or(0.0, |t| t.duration_ms)
    }
}

enum MusicCmd {
    SetQueue {
        tracks: Vec<TrackItem>,
        index: usize,
        play: bool,
    },
    ReplaceQueue {
        tracks: Vec<TrackItem>,
        index: usize,
    },
    Play,
    Pause,
    Seek(f64),
    SkipTo(usize),
    Next,
    Previous,
    Repeat(Repeat),
    Volume(f64),
    Close,
    Shutdown,
}

/// Exclusive libmpv handle owned solely by the dedicated music worker thread.
struct AudioHandle {
    api: &'static Api,
    mpv: *mut c_void,
}

// SAFETY: Transferred once to the single music worker thread and destroyed there on shutdown.
unsafe impl Send for AudioHandle {}

impl AudioHandle {
    fn create(api: &'static Api) -> Result<Self, String> {
        // SAFETY: libmpv lifecycle calls on handles returned by `mpv_create`.
        unsafe {
            #[cfg(target_os = "linux")]
            libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
            let mpv = (api.create)();
            if mpv.is_null() {
                return Err("mpv_create failed".to_owned());
            }
            for (name, value) in [
                ("vid", "no"),
                ("vo", "null"),
                ("osc", "no"),
                ("input-default-bindings", "no"),
                ("keep-open", "no"),
                ("audio-display", "no"),
            ] {
                (api.set_option_string)(mpv, c(name).as_ptr(), c(value).as_ptr());
            }
            let init_rc = (api.initialize)(mpv);
            if init_rc < 0 {
                let err = CStr::from_ptr((api.error_string)(init_rc))
                    .to_string_lossy()
                    .into_owned();
                (api.terminate_destroy)(mpv);
                return Err(format!("mpv_initialize failed: {err}"));
            }
            Ok(Self { api, mpv })
        }
    }

    fn command(&self, args: &[&str]) {
        let owned: Vec<CString> = args.iter().map(|a| c(a)).collect();
        let mut pointers: Vec<*const c_char> = owned.iter().map(|a| a.as_ptr()).collect();
        pointers.push(std::ptr::null());
        // SAFETY: NULL-terminated array of C strings valid through the call.
        unsafe { (self.api.command)(self.mpv, pointers.as_mut_ptr()) };
    }

    fn set(&self, name: &str, value: &str) {
        // SAFETY: valid C strings on an active mpv handle.
        unsafe { (self.api.set_property_string)(self.mpv, c(name).as_ptr(), c(value).as_ptr()) };
    }

    fn double(&self, name: &str) -> f64 {
        let mut value = 0f64;
        // SAFETY: reading a double property into `value`.
        let ok = unsafe {
            (self.api.get_property)(
                self.mpv,
                c(name).as_ptr(),
                FORMAT_DOUBLE,
                (&mut value as *mut f64).cast(),
            )
        } >= 0;
        if ok && value.is_finite() { value } else { 0.0 }
    }

    fn flag(&self, name: &str) -> bool {
        let mut value: c_int = 0;
        // SAFETY: reading a flag property into `value`.
        let ok = unsafe {
            (self.api.get_property)(
                self.mpv,
                c(name).as_ptr(),
                FORMAT_FLAG,
                (&mut value as *mut c_int).cast(),
            )
        } >= 0;
        ok && value != 0
    }

    fn execute_action(&self, action: QueueAction) {
        match action {
            QueueAction::None => {}
            QueueAction::Load { url, play } => {
                self.set("pause", if play { "no" } else { "yes" });
                self.command(&["loadfile", &url, "replace"]);
            }
            QueueAction::Stop => self.command(&["stop"]),
            QueueAction::SeekZero => self.command(&["seek", "0", "absolute"]),
        }
    }
}

impl Drop for AudioHandle {
    fn drop(&mut self) {
        // SAFETY: `AudioHandle` is exclusively owned by the worker thread and dropped on exit.
        unsafe { (self.api.terminate_destroy)(self.mpv) };
    }
}

struct MusicWorker {
    handle: AudioHandle,
    queue: DesktopQueueState,
}

impl MusicWorker {
    fn handle_cmd(&mut self, cmd: MusicCmd) -> bool {
        match cmd {
            MusicCmd::Shutdown => return false,
            MusicCmd::SetQueue {
                tracks,
                index,
                play,
            } => {
                let action = self.queue.set_queue(tracks, index, play);
                self.handle.execute_action(action);
            }
            MusicCmd::ReplaceQueue { tracks, index } => {
                self.queue.replace_queue(tracks, index);
            }
            MusicCmd::Play => {
                let action = self.queue.play();
                match action {
                    QueueAction::None => self.handle.set("pause", "no"),
                    other => self.handle.execute_action(other),
                }
            }
            MusicCmd::Pause => {
                self.queue.pause();
                self.handle.set("pause", "yes");
            }
            MusicCmd::Seek(ms) => {
                self.handle
                    .command(&["seek", &format!("{}", ms.max(0.0) / 1000.0), "absolute"]);
            }
            MusicCmd::SkipTo(index) => {
                let action = self.queue.skip_to(index);
                self.handle.execute_action(action);
            }
            MusicCmd::Next => {
                let action = self.queue.next();
                self.handle.execute_action(action);
            }
            MusicCmd::Previous => {
                let pos_ms = self.handle.double("time-pos") * 1000.0;
                let action = self.queue.previous(pos_ms);
                self.handle.execute_action(action);
            }
            MusicCmd::Repeat(mode) => self.queue.set_repeat(mode),
            MusicCmd::Volume(vol) => {
                self.handle
                    .set("volume", &format!("{}", (vol.clamp(0.0, 1.0) * 100.0).round()));
            }
            MusicCmd::Close => {
                let action = self.queue.close();
                self.handle.execute_action(action);
            }
        }
        true
    }

    fn drain_events(&mut self) {
        loop {
            // SAFETY: event pointer is valid until the next `mpv_wait_event` call on this handle.
            let event_ptr = unsafe { (self.handle.api.wait_event)(self.handle.mpv, 0.0) };
            if event_ptr.is_null() {
                return;
            }
            let event = unsafe { &*event_ptr };
            match event.event_id {
                EVENT_NONE => return,
                EVENT_START_FILE => self.queue.on_start_file(),
                EVENT_FILE_LOADED => self.queue.on_file_loaded(),
                EVENT_END_FILE if !event.data.is_null() => {
                    // SAFETY: `event.data` points to `mpv_event_end_file`.
                    let end = unsafe { &*(event.data as *const EventEndFile) };
                    let err_text = if end.reason == END_FILE_REASON_ERROR {
                        // SAFETY: `mpv_error_string` returns a static NUL-terminated string.
                        Some(
                            unsafe { CStr::from_ptr((self.handle.api.error_string)(end.error)) }
                                .to_string_lossy()
                                .into_owned(),
                        )
                    } else {
                        None
                    };
                    let action = self.queue.on_end_file(end.reason, err_text);
                    self.handle.execute_action(action);
                }
                _ => {}
            }
        }
    }

    fn snapshot(&self) -> JsonValue {
        if !self.queue.loaded {
            return json!({
                "index": 0,
                "position": 0.0,
                "duration": 0.0,
                "playing": false,
                "buffering": false,
                "ended": false,
                "error": self.queue.error,
                "loaded": false,
            });
        }
        let position_ms = (self.handle.double("time-pos") * 1000.0).max(0.0);
        let mpv_duration_ms = (self.handle.double("duration") * 1000.0).max(0.0);
        let track_duration_ms = self.queue.current_duration_ms();
        let duration_ms = if track_duration_ms > 0.0 {
            track_duration_ms
        } else {
            mpv_duration_ms
        };
        let paused = self.handle.flag("pause");
        let paused_for_cache = self.handle.flag("paused-for-cache");
        let idle = self.handle.flag("core-idle");
        let playing = self.queue.playing_wanted && !paused && !self.queue.ended;
        let buffering =
            playing && (paused_for_cache || (idle && position_ms <= 0.0 && self.queue.error.is_empty()));
        json!({
            "index": self.queue.index,
            "position": position_ms,
            "duration": duration_ms,
            "playing": playing,
            "buffering": buffering,
            "ended": self.queue.ended,
            "error": self.queue.error,
            "loaded": true,
        })
    }
}

fn parse_tracks(args: &JsonValue) -> Vec<TrackItem> {
    args.get("tracks")
        .and_then(JsonValue::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|item| {
                    let url = item.get("url").and_then(JsonValue::as_str)?.to_owned();
                    let duration_ms = item.get("durationMs").and_then(JsonValue::as_f64).unwrap_or(0.0);
                    Some(TrackItem { url, duration_ms })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_repeat_mode(args: &JsonValue) -> Repeat {
    if let Some(code) = args.get("mode").and_then(JsonValue::as_i64) {
        return repeat_from_code(code);
    }
    match args.get("mode").and_then(JsonValue::as_str).unwrap_or("off") {
        "all" | "All" => Repeat::All,
        "one" | "One" => Repeat::One,
        _ => Repeat::Off,
    }
}

pub fn register(components: &Components) {
    components.register(
        NAME,
        Rc::new(|context: ComponentContext| -> Box<dyn NativeComponent> {
            Box::new(DesktopMusic::new(context))
        }),
    );
}

struct DesktopMusic {
    #[cfg(target_os = "linux")]
    widget: gtk::Box,
    context: ComponentContext,
    init_error: Option<String>,
    cmd_tx: Option<mpsc::Sender<MusicCmd>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl DesktopMusic {
    fn new(context: ComponentContext) -> Self {
        #[cfg(target_os = "linux")]
        let widget = {
            let box_ = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            box_.set_can_target(false);
            box_.set_focusable(false);
            box_
        };

        let handle = match api().and_then(AudioHandle::create) {
            Ok(handle) => handle,
            Err(error) => {
                log::warn!("music: {error}");
                return Self {
                    #[cfg(target_os = "linux")]
                    widget,
                    context,
                    init_error: Some(error),
                    cmd_tx: None,
                    worker: None,
                };
            }
        };

        let (cmd_tx, cmd_rx) = mpsc::channel::<MusicCmd>();
        let worker_ctx = context.clone();
        let worker = std::thread::Builder::new()
            .name("remux-music-worker".to_owned())
            .spawn(move || {
                let mut state = MusicWorker {
                    handle,
                    queue: DesktopQueueState::default(),
                };
                let mut last = String::new();
                loop {
                    match cmd_rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(cmd) => {
                            if !state.handle_cmd(cmd) {
                                break;
                            }
                            let mut shutdown = false;
                            while let Ok(more) = cmd_rx.try_recv() {
                                if !state.handle_cmd(more) {
                                    shutdown = true;
                                    break;
                                }
                            }
                            if shutdown {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    state.drain_events();
                    let snap = state.snapshot();
                    let text = snap.to_string();
                    if text != last {
                        worker_ctx.emit("state", snap);
                        last = text;
                    }
                }
                // `state.handle` drops here on the worker thread, calling `mpv_terminate_destroy`.
            })
            .ok();

        Self {
            #[cfg(target_os = "linux")]
            widget,
            context,
            init_error: None,
            cmd_tx: Some(cmd_tx),
            worker,
        }
    }

    fn emit_init_error(&self) {
        if let Some(msg) = &self.init_error {
            self.context.emit(
                "state",
                json!({
                    "index": 0,
                    "position": 0.0,
                    "duration": 0.0,
                    "playing": false,
                    "buffering": false,
                    "ended": false,
                    "error": msg,
                    "loaded": false,
                }),
            );
        }
    }
}

impl NativeComponent for DesktopMusic {
    #[cfg(target_os = "linux")]
    fn widget(&self) -> gtk::Widget {
        self.widget.clone().upcast()
    }

    fn set_prop(&mut self, _name: &str, _value: Option<&JsonValue>) {}

    fn command(&mut self, name: &str, args: &JsonValue) {
        let Some(tx) = &self.cmd_tx else {
            if matches!(name, "setQueue" | "play") {
                self.emit_init_error();
            }
            return;
        };
        let cmd = match name {
            "setQueue" => MusicCmd::SetQueue {
                tracks: parse_tracks(args),
                index: args.get("index").and_then(JsonValue::as_u64).unwrap_or(0) as usize,
                play: args.get("play").and_then(JsonValue::as_bool).unwrap_or(true),
            },
            "replaceQueue" => MusicCmd::ReplaceQueue {
                tracks: parse_tracks(args),
                index: args.get("index").and_then(JsonValue::as_u64).unwrap_or(0) as usize,
            },
            "play" => MusicCmd::Play,
            "pause" => MusicCmd::Pause,
            "seek" => MusicCmd::Seek(args.get("ms").and_then(JsonValue::as_f64).unwrap_or(0.0)),
            "skipTo" => MusicCmd::SkipTo(
                args.get("index").and_then(JsonValue::as_u64).unwrap_or(0) as usize,
            ),
            "next" => MusicCmd::Next,
            "previous" => MusicCmd::Previous,
            "repeat" | "setRepeat" => MusicCmd::Repeat(parse_repeat_mode(args)),
            "volume" => MusicCmd::Volume(
                args.get("volume").and_then(JsonValue::as_f64).unwrap_or(1.0),
            ),
            "close" | "clear" => MusicCmd::Close,
            _ => return,
        };
        let _ = tx.send(cmd);
    }
}

impl Drop for DesktopMusic {
    fn drop(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(MusicCmd::Shutdown);
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tracks() -> Vec<TrackItem> {
        vec![
            TrackItem { url: "https://example.test/0.flac".to_owned(), duration_ms: 180_000.0 },
            TrackItem { url: "https://example.test/1.flac".to_owned(), duration_ms: 200_000.0 },
            TrackItem { url: "https://example.test/2.flac".to_owned(), duration_ms: 220_000.0 },
        ]
    }

    #[test]
    fn manual_skip_invalidates_stale_eof_until_new_start_file() {
        let mut q = DesktopQueueState::default();
        assert_eq!(
            q.set_queue(sample_tracks(), 0, true),
            QueueAction::Load { url: "https://example.test/0.flac".to_owned(), play: true }
        );
        q.on_start_file();
        q.on_file_loaded();

        // User skips to track 2; pending_loads becomes 1.
        assert_eq!(
            q.skip_to(2),
            QueueAction::Load { url: "https://example.test/2.flac".to_owned(), play: true }
        );
        // A stale EOF from track 0 arriving before track 2's START_FILE must be ignored.
        assert_eq!(q.on_end_file(END_FILE_REASON_EOF, None), QueueAction::None);
        assert_eq!(q.index, 2);
        assert!(!q.ended);

        // Once track 2 starts and later finishes with Repeat::Off, queue ends cleanly.
        q.on_start_file();
        q.on_file_loaded();
        assert_eq!(q.on_end_file(END_FILE_REASON_EOF, None), QueueAction::None);
        assert!(q.ended);
        assert!(!q.playing_wanted);
    }

    #[test]
    fn close_suppresses_auto_advance_on_delayed_end_file() {
        let mut q = DesktopQueueState::default();
        q.set_queue(sample_tracks(), 0, true);
        q.on_start_file();
        q.on_file_loaded();

        assert_eq!(q.close(), QueueAction::Stop);
        assert!(q.closed);
        assert!(!q.loaded);
        assert_eq!(q.on_end_file(END_FILE_REASON_EOF, None), QueueAction::None);
        assert_eq!(
            q.on_end_file(END_FILE_REASON_ERROR, Some("aborted".to_owned())),
            QueueAction::None
        );
        assert!(q.error.is_empty());
    }

    #[test]
    fn repeat_modes_control_eof_auto_advance() {
        let mut q = DesktopQueueState::default();
        q.set_queue(sample_tracks(), 2, true);
        q.on_start_file();
        q.on_file_loaded();

        // Repeat::One replays track 2.
        q.set_repeat(Repeat::One);
        assert_eq!(
            q.on_end_file(END_FILE_REASON_EOF, None),
            QueueAction::Load { url: "https://example.test/2.flac".to_owned(), play: true }
        );
        q.on_start_file();

        // Repeat::All wraps track 2 -> track 0.
        q.set_repeat(Repeat::All);
        assert_eq!(
            q.on_end_file(END_FILE_REASON_EOF, None),
            QueueAction::Load { url: "https://example.test/0.flac".to_owned(), play: true }
        );
        q.on_start_file();

        // Repeat::Off advances 0 -> 1.
        q.set_repeat(Repeat::Off);
        assert_eq!(
            q.on_end_file(END_FILE_REASON_EOF, None),
            QueueAction::Load { url: "https://example.test/1.flac".to_owned(), play: true }
        );
    }
}
