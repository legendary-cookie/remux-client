//! The video player on Windows: libmpv (`libmpv-2.dll` or `mpv-2.dll` loaded strictly from
//! absolute app-owned paths beside `Remux.exe` with safe Win32 DLL search flags) as the native
//! component `remux.mpv`, drawing via libmpv's software render API (`MPV_RENDER_API_TYPE_SW`,
//! `bgr0`) into a cached Direct2D `ID2D1Bitmap1`.
//!
//! All synchronous libmpv property/command mutations and event draining run on a dedicated worker
//! thread fed by an `mpsc` channel so UI `set_prop` / `command` calls never block Direct2D drawing.
//! Frame rendering writes into a scratch staging buffer and commits atomically only on success.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use nsh_core::JsonValue;
use nsh_platform_windows::windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use nsh_platform_windows::windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_LINEAR, ID2D1Bitmap1,
    ID2D1DeviceContext,
};
use nsh_platform_windows::windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use nsh_platform_windows::windows::core::Interface;
use nsh_platform_windows::{ComponentContext, Components, NativeComponent};
use serde_json::json;

use crate::player::engine::AspectMode;

/// The native component name used by `pages/player.rs` (shared with macOS and Linux).
pub const NAME: &str = "remux.mpv";

pub(crate) const MISSING_DLL_ERROR: &str = "libmpv-2.dll was not found beside Remux.exe";

const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

// libmpv C API constants (client.h / render.h).
const FORMAT_FLAG: c_int = 3;
const FORMAT_DOUBLE: c_int = 5;
const EVENT_NONE: c_int = 0;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const END_FILE_REASON_ERROR: c_int = 4;

const RENDER_PARAM_INVALID: c_int = 0;
const RENDER_PARAM_API_TYPE: c_int = 1;
const RENDER_PARAM_SW_SIZE: c_int = 17;
const RENDER_PARAM_SW_FORMAT: c_int = 18;
const RENDER_PARAM_SW_STRIDE: c_int = 19;
const RENDER_PARAM_SW_POINTER: c_int = 20;

const MAX_RENDER_WIDTH: u32 = 3840;
const MAX_RENDER_HEIGHT: u32 = 2160;

#[repr(C)]
struct RenderParam {
    kind: c_int,
    data: *mut c_void,
}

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

/// Returns strictly app-owned candidate DLL paths rooted inside `exe_dir`.
pub(crate) fn libmpv_candidate_paths(exe_dir: &Path) -> Vec<PathBuf> {
    vec![
        exe_dir.join("lib").join("libmpv-2.dll"),
        exe_dir.join("libmpv-2.dll"),
        exe_dir.join("mpv-2.dll"),
    ]
}

/// Safely loads `libmpv-2.dll` or `mpv-2.dll` strictly from absolute app-owned paths beside
/// `Remux.exe` using `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`.
/// Never loads bare relative filenames or searches the current working directory.
pub(crate) fn load_libmpv() -> Result<libloading::Library, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .ok_or_else(|| MISSING_DLL_ERROR.to_owned())?;
    let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;

    for path in libmpv_candidate_paths(&exe_dir) {
        if !path.is_absolute() || !path.is_file() {
            continue;
        }
        // SAFETY: loading libmpv from an absolute app-owned path with safe search flags.
        match unsafe { libloading::os::windows::Library::load_with_flags(&path, flags) } {
            Ok(library) => {
                log::info!("libmpv: {}", path.display());
                return Ok(library.into());
            }
            Err(error) => {
                log::debug!("libmpv candidate {}: {error}", path.display());
            }
        }
    }
    Err(MISSING_DLL_ERROR.to_owned())
}

/// Dynamically resolved libmpv C entrypoints.
struct Api {
    _mpv: libloading::Library,
    create: unsafe extern "C" fn() -> *mut c_void,
    initialize: unsafe extern "C" fn(*mut c_void) -> c_int,
    terminate_destroy: unsafe extern "C" fn(*mut c_void),
    set_option_string: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
    command: unsafe extern "C" fn(*mut c_void, *mut *const c_char) -> c_int,
    set_property_string: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
    get_property: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut c_void) -> c_int,
    get_property_string: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
    free: unsafe extern "C" fn(*mut c_void),
    wait_event: unsafe extern "C" fn(*mut c_void, f64) -> *mut Event,
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    render_create: unsafe extern "C" fn(*mut *mut c_void, *mut c_void, *mut RenderParam) -> c_int,
    render_set_update_callback:
        unsafe extern "C" fn(*mut c_void, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void),
    render_render: unsafe extern "C" fn(*mut c_void, *mut RenderParam) -> c_int,
    render_free: unsafe extern "C" fn(*mut c_void),
}

// SAFETY: Plain C function pointers belonging to a library kept loaded for the process lifetime.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn api() -> Option<&'static Api> {
    static API: std::sync::OnceLock<Option<Api>> = std::sync::OnceLock::new();
    API.get_or_init(|| {
        let mpv = match load_libmpv() {
            Ok(library) => library,
            Err(error) => {
                log::error!("{error}");
                return None;
            }
        };
        macro_rules! function {
            ($library:expr, $name:literal) => {
                // SAFETY: symbol signature matches libmpv client.h / render.h.
                match unsafe { $library.get($name) } {
                    Ok(symbol) => *symbol,
                    Err(error) => {
                        log::error!("libmpv lacks a required symbol: {error}");
                        return None;
                    }
                }
            };
        }
        Some(Api {
            create: function!(mpv, b"mpv_create\0"),
            initialize: function!(mpv, b"mpv_initialize\0"),
            terminate_destroy: function!(mpv, b"mpv_terminate_destroy\0"),
            set_option_string: function!(mpv, b"mpv_set_option_string\0"),
            command: function!(mpv, b"mpv_command\0"),
            set_property_string: function!(mpv, b"mpv_set_property_string\0"),
            get_property: function!(mpv, b"mpv_get_property\0"),
            get_property_string: function!(mpv, b"mpv_get_property_string\0"),
            free: function!(mpv, b"mpv_free\0"),
            wait_event: function!(mpv, b"mpv_wait_event\0"),
            error_string: function!(mpv, b"mpv_error_string\0"),
            render_create: function!(mpv, b"mpv_render_context_create\0"),
            render_set_update_callback: function!(mpv, b"mpv_render_context_set_update_callback\0"),
            render_render: function!(mpv, b"mpv_render_context_render\0"),
            render_free: function!(mpv, b"mpv_render_context_free\0"),
            _mpv: mpv,
        })
    })
    .as_ref()
}

fn c(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

/// Shared state touched by libmpv's render update callback (never re-enters libmpv).
struct UpdateCallbackCtx {
    dirty: AtomicBool,
    context: ComponentContext,
}

unsafe extern "C" fn on_render_update(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` points to `UpdateCallbackCtx` kept alive until after
    // `mpv_render_context_set_update_callback(render, None, null)` and `render_free(render)`.
    let cb = unsafe { &*(ctx as *const UpdateCallbackCtx) };
    cb.dirty.store(true, Ordering::Release);
    cb.context.redraw();
}

/// Non-blocking commands sent from the UI thread to the dedicated libmpv worker thread.
enum VideoCmd {
    Source {
        url: String,
        start_ms: f64,
        subtitles: Vec<(i64, String, String, String)>,
        headers: Option<String>,
    },
    Paused(bool),
    Subtitle(i64),
    Audio(i64),
    Rate(f64),
    Volume(f64),
    Muted(bool),
    SubtitleDelay(f64),
    SubtitleStyle(Vec<(String, String)>),
    Aspect(AspectMode),
    Seek(f64),
    Shutdown,
}

/// Raw mpv handle wrapper sent once to the dedicated worker thread.
struct MpvHandle {
    api: &'static Api,
    mpv: *mut c_void,
}

// SAFETY: `MpvHandle` is transferred exclusively to the single video worker thread, which performs
// all property/command/event calls and destroys `mpv` only after `render` has been freed.
unsafe impl Send for MpvHandle {}

impl MpvHandle {
    fn command(&self, args: &[&str]) {
        let owned: Vec<CString> = args.iter().map(|a| c(a)).collect();
        let mut pointers: Vec<*const c_char> = owned.iter().map(|a| a.as_ptr()).collect();
        pointers.push(std::ptr::null());
        // SAFETY: NULL-terminated array of C strings valid for the call duration.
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

    fn string(&self, name: &str) -> Option<String> {
        // SAFETY: libmpv allocates the string and we free it with `mpv_free`.
        unsafe {
            let raw = (self.api.get_property_string)(self.mpv, c(name).as_ptr());
            if raw.is_null() {
                return None;
            }
            let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
            (self.api.free)(raw.cast());
            Some(text)
        }
    }
}

struct WorkerState {
    handle: MpvHandle,
    loaded: bool,
    file_loaded: bool,
    failed: Option<String>,
    wanted_subtitle: i64,
    wanted_audio: i64,
    pending_subtitles: Vec<(i64, String, String, String)>,
    rate: f64,
    volume: f64,
    muted: bool,
    aspect: AspectMode,
}

impl WorkerState {
    fn new(handle: MpvHandle) -> Self {
        Self {
            handle,
            loaded: false,
            file_loaded: false,
            failed: None,
            wanted_subtitle: -1,
            wanted_audio: -1,
            pending_subtitles: Vec::new(),
            rate: 1.0,
            volume: 1.0,
            muted: false,
            aspect: AspectMode::Fit,
        }
    }

    fn apply_cmd(&mut self, cmd: VideoCmd) -> bool {
        match cmd {
            VideoCmd::Shutdown => return false,
            VideoCmd::Source {
                url,
                start_ms,
                subtitles,
                headers,
            } => {
                self.pending_subtitles = subtitles;
                self.failed = None;
                self.file_loaded = false;
                if let Some(h) = headers {
                    self.handle.set("http-header-fields", &h);
                } else {
                    self.handle.set("http-header-fields", "");
                }
                self.handle
                    .set("volume", &format!("{}", (self.volume * 100.0).round()));
                self.handle.set("mute", if self.muted { "yes" } else { "no" });
                self.handle.set("speed", &self.rate.to_string());
                let (panscan, zoom) = self.aspect.mpv_props();
                self.handle.set("panscan", panscan);
                self.handle.set("video-zoom", zoom);
                self.handle.set(
                    "start",
                    &if start_ms > 0.0 {
                        format!("{}", start_ms / 1000.0)
                    } else {
                        "none".to_owned()
                    },
                );
                self.handle.command(&["loadfile", &url, "replace"]);
                self.loaded = true;
            }
            VideoCmd::Paused(paused) => {
                self.handle.set("pause", if paused { "yes" } else { "no" });
            }
            VideoCmd::Subtitle(idx) => {
                self.wanted_subtitle = idx;
                self.apply_tracks();
            }
            VideoCmd::Audio(idx) => {
                self.wanted_audio = idx;
                self.apply_tracks();
            }
            VideoCmd::Rate(rate) => {
                self.rate = rate.clamp(0.25, 4.0);
                self.handle.set("speed", &self.rate.to_string());
            }
            VideoCmd::Volume(vol) => {
                self.volume = vol.clamp(0.0, 1.0);
                self.handle
                    .set("volume", &format!("{}", (self.volume * 100.0).round()));
            }
            VideoCmd::Muted(muted) => {
                self.muted = muted;
                self.handle.set("mute", if muted { "yes" } else { "no" });
            }
            VideoCmd::SubtitleDelay(delay) => {
                self.handle.set("sub-delay", &delay.to_string());
            }
            VideoCmd::SubtitleStyle(pairs) => {
                for (name, value) in pairs {
                    self.handle.set(&name, &value);
                }
            }
            VideoCmd::Aspect(mode) => {
                self.aspect = mode;
                let (panscan, zoom) = mode.mpv_props();
                self.handle.set("panscan", panscan);
                self.handle.set("video-zoom", zoom);
            }
            VideoCmd::Seek(ms) => {
                self.handle
                    .command(&["seek", &format!("{}", ms / 1000.0), "absolute"]);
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
                EVENT_FILE_LOADED => {
                    self.file_loaded = true;
                    let subs = std::mem::take(&mut self.pending_subtitles);
                    for (index, label, language, url) in subs {
                        self.handle.command(&[
                            "sub-add",
                            &url,
                            "cached",
                            &format!("idx:{index} {label}"),
                            &language,
                        ]);
                    }
                    self.apply_tracks();
                }
                EVENT_END_FILE if !event.data.is_null() => {
                    // SAFETY: `event.data` points to `mpv_event_end_file` for `EVENT_END_FILE`.
                    let end = unsafe { &*(event.data as *const EventEndFile) };
                    if end.reason == END_FILE_REASON_ERROR {
                        // SAFETY: `mpv_error_string` returns a static NUL-terminated string.
                        let text =
                            unsafe { CStr::from_ptr((self.handle.api.error_string)(end.error)) }
                                .to_string_lossy()
                                .into_owned();
                        self.failed = Some(text);
                    }
                }
                _ => {}
            }
        }
    }

    fn apply_tracks(&self) {
        if !self.file_loaded {
            return;
        }
        let count = self.handle.double("track-list/count") as i64;
        if self.wanted_audio >= 0 {
            for i in 0..count {
                if self.handle.string(&format!("track-list/{i}/type")).as_deref() == Some("audio")
                    && self.handle.double(&format!("track-list/{i}/ff-index")) as i64
                        == self.wanted_audio
                    && let Some(id) = self.handle.string(&format!("track-list/{i}/id"))
                {
                    self.handle.set("aid", &id);
                    break;
                }
            }
        }
        if self.wanted_subtitle < 0 {
            self.handle.set("sid", "no");
            return;
        }
        for i in 0..count {
            if self.handle.string(&format!("track-list/{i}/type")).as_deref() != Some("sub") {
                continue;
            }
            let matches = if self.handle.flag(&format!("track-list/{i}/external")) {
                self.handle
                    .string(&format!("track-list/{i}/title"))
                    .unwrap_or_default()
                    .starts_with(&format!("idx:{} ", self.wanted_subtitle))
            } else {
                self.handle.double(&format!("track-list/{i}/ff-index")) as i64
                    == self.wanted_subtitle
            };
            if matches && let Some(id) = self.handle.string(&format!("track-list/{i}/id")) {
                self.handle.set("sid", &id);
                return;
            }
        }
    }

    fn state(&self) -> JsonValue {
        let error = self.failed.clone().unwrap_or_default();
        if !self.loaded {
            return json!({ "error": error });
        }
        let position = self.handle.double("time-pos") * 1000.0;
        let duration = self.handle.double("duration") * 1000.0;
        let buffered = (self.handle.double("demuxer-cache-time") * 1000.0).max(position);
        let ended = self.handle.flag("eof-reached");
        let ready = error.is_empty() && (duration > 0.0 || position > 0.0);
        json!({
            "position": position,
            "buffered": buffered,
            "duration": duration,
            "ready": ready,
            "buffering": error.is_empty() && !ended && (!ready || self.handle.flag("paused-for-cache")),
            "ended": ended,
            "error": error,
            "cues": "",
        })
    }
}

/// Last successfully rendered BGRA frame; never partially overwritten on render failure.
struct CommittedFrame {
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    stride: u32,
}

/// Direct2D bitmap + scratch/committed double-buffered pixel staging owned on the UI thread.
#[derive(Default)]
struct RenderSurface {
    scratch: Vec<u8>,
    committed: Option<CommittedFrame>,
    bitmap: Option<ID2D1Bitmap1>,
    bitmap_size: (u32, u32),
    dc_ptr: usize,
}

impl RenderSurface {
    fn prepare_scratch(&mut self, w: u32, h: u32) -> &mut [u8] {
        let needed = (w as usize) * (h as usize) * 4;
        if self.scratch.len() != needed {
            self.scratch.resize(needed, 0);
        }
        &mut self.scratch
    }

    /// Atomically commits `self.scratch` into `self.committed`, recycling the previous buffer to
    /// avoid per-frame allocations.
    fn commit_scratch(&mut self, w: u32, h: u32) {
        let stride = w * 4;
        let expected = (stride as usize) * (h as usize);
        if self.scratch.len() != expected {
            return;
        }
        let mut next_pixels = self
            .committed
            .take()
            .map(|frame| frame.pixels)
            .unwrap_or_default();
        std::mem::swap(&mut self.scratch, &mut next_pixels);
        self.committed = Some(CommittedFrame {
            pixels: next_pixels,
            width: w,
            height: h,
            stride,
        });
    }

    fn committed_size(&self) -> Option<(u32, u32)> {
        self.committed.as_ref().map(|f| (f.width, f.height))
    }
}

fn clamped_pixel_size(size: (f32, f32), dpi_x: f32, dpi_y: f32) -> (u32, u32) {
    let scale_x = if dpi_x.is_finite() && dpi_x > 0.0 {
        dpi_x / 96.0
    } else {
        1.0
    };
    let scale_y = if dpi_y.is_finite() && dpi_y > 0.0 {
        dpi_y / 96.0
    } else {
        1.0
    };
    let w = ((size.0.max(0.0) * scale_x).round() as u32).clamp(2, MAX_RENDER_WIDTH);
    let h = ((size.1.max(0.0) * scale_y).round() as u32).clamp(2, MAX_RENDER_HEIGHT);
    (w, h)
}

fn format_http_headers(value: Option<&JsonValue>) -> Option<String> {
    let value = value?;
    let sanitize = |s: &str| s.replace(['\0', '\r', '\n'], "");
    let mut entries = Vec::new();
    if let Some(map) = value.as_object() {
        for (k, v) in map {
            if let Some(val) = v.as_str() {
                let k = sanitize(k).trim().to_owned();
                let val = sanitize(val).trim().to_owned();
                if !k.is_empty() && !val.is_empty() {
                    entries.push(format!("{k}: {val}"));
                }
            }
        }
    } else if let Some(list) = value.as_array() {
        for item in list {
            if let Some(line) = item.as_str() {
                let line = sanitize(line).trim().to_owned();
                if !line.is_empty() {
                    entries.push(line);
                }
            } else if let Some(pair) = item.as_array()
                && let (Some(k), Some(v)) = (
                    pair.first().and_then(JsonValue::as_str),
                    pair.get(1).and_then(JsonValue::as_str),
                )
            {
                let k = sanitize(k).trim().to_owned();
                let v = sanitize(v).trim().to_owned();
                if !k.is_empty() && !v.is_empty() {
                    entries.push(format!("{k}: {v}"));
                }
            }
        }
    }
    (!entries.is_empty()).then(|| entries.join(","))
}

fn create_d2d_bitmap(
    dc: &ID2D1DeviceContext,
    w: u32,
    h: u32,
    stride: u32,
    pixels: &[u8],
) -> Option<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    let size = D2D_SIZE_U { width: w, height: h };
    // SAFETY: `pixels` holds `h` rows of `stride` bytes.
    unsafe { dc.CreateBitmap(size, Some(pixels.as_ptr().cast()), stride, &props) }.ok()
}

fn draw_black(dc: &ID2D1DeviceContext, size: (f32, f32)) {
    let black = D2D1_COLOR_F {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    let rect = D2D_RECT_F {
        left: 0.0,
        top: 0.0,
        right: size.0,
        bottom: size.1,
    };
    // SAFETY: Direct2D calls on the active drawing context.
    unsafe {
        if let Ok(brush) = dc.CreateSolidColorBrush(&black, None) {
            dc.FillRectangle(&rect, &brush);
        }
    }
}

pub fn register(components: &Components) {
    components.register(
        NAME,
        Rc::new(|context: ComponentContext| -> Box<dyn NativeComponent> {
            Box::new(Mpv::new(context))
        }),
    );
}

struct ActivePlayer {
    api: &'static Api,
    render: *mut c_void,
    update_ctx: Arc<UpdateCallbackCtx>,
    cmd_tx: Option<mpsc::Sender<VideoCmd>>,
    worker: Option<std::thread::JoinHandle<MpvHandle>>,
}

struct Mpv {
    active: Option<ActivePlayer>,
    surface: RefCell<RenderSurface>,
}

impl Mpv {
    fn new(context: ComponentContext) -> Self {
        let Some(api) = api() else {
            context.emit("state", json!({ "error": MISSING_DLL_ERROR }));
            return Self {
                active: None,
                surface: RefCell::default(),
            };
        };

        // SAFETY: libmpv initialization calls on handles returned by `mpv_create`.
        let init_result: Result<(*mut c_void, *mut c_void), String> = unsafe {
            let mpv = (api.create)();
            if mpv.is_null() {
                Err("mpv_create failed".to_owned())
            } else {
                for (name, value) in [
                    ("vo", "libmpv"),
                    ("hwdec", "auto-copy"),
                    ("keep-open", "yes"),
                    ("osc", "no"),
                    ("input-default-bindings", "no"),
                    ("sub-auto", "no"),
                    ("sub-scale-with-window", "yes"),
                    ("sub-use-margins", "no"),
                    ("tone-mapping", "auto"),
                ] {
                    (api.set_option_string)(mpv, c(name).as_ptr(), c(value).as_ptr());
                }
                for (name, value) in crate::player::mpv_config::load_user_mpv_conf() {
                    (api.set_option_string)(mpv, c(&name).as_ptr(), c(&value).as_ptr());
                }
                let init_rc = (api.initialize)(mpv);
                if init_rc < 0 {
                    let err = CStr::from_ptr((api.error_string)(init_rc))
                        .to_string_lossy()
                        .into_owned();
                    (api.terminate_destroy)(mpv);
                    Err(format!("mpv_initialize failed: {err}"))
                } else {
                    let mut params = [
                        RenderParam {
                            kind: RENDER_PARAM_API_TYPE,
                            data: c"sw".as_ptr() as *mut c_void,
                        },
                        RenderParam {
                            kind: RENDER_PARAM_INVALID,
                            data: std::ptr::null_mut(),
                        },
                    ];
                    let mut render = std::ptr::null_mut();
                    let rc = (api.render_create)(&mut render, mpv, params.as_mut_ptr());
                    if rc < 0 || render.is_null() {
                        let err = CStr::from_ptr((api.error_string)(rc))
                            .to_string_lossy()
                            .into_owned();
                        (api.terminate_destroy)(mpv);
                        Err(format!("mpv software render context failed: {err}"))
                    } else {
                        Ok((mpv, render))
                    }
                }
            }
        };

        let (mpv, render) = match init_result {
            Ok(handles) => handles,
            Err(error) => {
                log::error!("Windows mpv init failed: {error}");
                context.emit("state", json!({ "error": error }));
                return Self {
                    active: None,
                    surface: RefCell::default(),
                };
            }
        };

        let update_ctx = Arc::new(UpdateCallbackCtx {
            dirty: AtomicBool::new(true),
            context: context.clone(),
        });
        // SAFETY: `update_ctx` stays alive in `ActivePlayer` until after the callback is cleared
        // and `render_free(render)` finishes in `Mpv::drop`.
        unsafe {
            (api.render_set_update_callback)(
                render,
                Some(on_render_update),
                Arc::as_ptr(&update_ctx) as *mut c_void,
            );
        }

        let (cmd_tx, cmd_rx) = mpsc::channel::<VideoCmd>();
        let handle = MpvHandle { api, mpv };
        let worker = std::thread::Builder::new()
            .name("remux-mpv-worker".to_owned())
            .spawn(move || {
                let mut state = WorkerState::new(handle);
                let mut last = String::new();
                loop {
                    match cmd_rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(cmd) => {
                            if !state.apply_cmd(cmd) {
                                break;
                            }
                            let mut shutdown = false;
                            while let Ok(more) = cmd_rx.try_recv() {
                                if !state.apply_cmd(more) {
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
                    let snap = state.state();
                    let text = snap.to_string();
                    if text != last {
                        context.emit("state", snap);
                        last = text;
                    }
                }
                state.handle
            })
            .ok();

        Self {
            active: Some(ActivePlayer {
                api,
                render,
                update_ctx,
                cmd_tx: Some(cmd_tx),
                worker,
            }),
            surface: RefCell::default(),
        }
    }

    fn send(&self, cmd: VideoCmd) {
        if let Some(active) = &self.active
            && let Some(tx) = &active.cmd_tx
        {
            let _ = tx.send(cmd);
        }
    }
}

impl NativeComponent for Mpv {
    fn draw(&self, dc: &ID2D1DeviceContext, size: (f32, f32)) {
        if size.0 <= 0.0 || size.1 <= 0.0 {
            return;
        }
        let Some(active) = &self.active else {
            draw_black(dc, size);
            return;
        };

        let (mut dpi_x, mut dpi_y) = (96.0f32, 96.0f32);
        // SAFETY: `GetDpi` writes the context's DPI into locals.
        unsafe { dc.GetDpi(&mut dpi_x, &mut dpi_y) };
        let (w, h) = clamped_pixel_size(size, dpi_x, dpi_y);

        let mut surf = self.surface.borrow_mut();
        let dc_ptr = dc.as_raw() as usize;
        let dc_changed = surf.dc_ptr != dc_ptr;
        let size_changed = surf.committed_size() != Some((w, h));
        let dirty = active.update_ctx.dirty.swap(false, Ordering::AcqRel);

        let mut uploaded_fresh = false;
        if dirty || size_changed {
            let mut sw_size: [c_int; 2] = [w as c_int, h as c_int];
            let mut stride: usize = (w as usize) * 4;
            let scratch_ptr = surf.prepare_scratch(w, h).as_mut_ptr();
            let mut params = [
                RenderParam {
                    kind: RENDER_PARAM_SW_SIZE,
                    data: (&mut sw_size as *mut [c_int; 2]).cast(),
                },
                RenderParam {
                    kind: RENDER_PARAM_SW_FORMAT,
                    data: c"bgr0".as_ptr() as *mut c_void,
                },
                RenderParam {
                    kind: RENDER_PARAM_SW_STRIDE,
                    data: (&mut stride as *mut usize).cast(),
                },
                RenderParam {
                    kind: RENDER_PARAM_SW_POINTER,
                    data: scratch_ptr.cast(),
                },
                RenderParam {
                    kind: RENDER_PARAM_INVALID,
                    data: std::ptr::null_mut(),
                },
            ];
            // SAFETY: render params and `surf.scratch` stay valid for the duration of the call.
            let rc = unsafe { (active.api.render_render)(active.render, params.as_mut_ptr()) };
            if rc == 0 {
                surf.commit_scratch(w, h);
                uploaded_fresh = true;
            }
        }

        let RenderSurface {
            committed,
            bitmap,
            bitmap_size,
            dc_ptr: surf_dc_ptr,
            ..
        } = &mut *surf;
        if let Some(frame) = committed.as_ref() {
            let need_recreate = bitmap.is_none()
                || *bitmap_size != (frame.width, frame.height)
                || dc_changed;
            if need_recreate {
                *bitmap =
                    create_d2d_bitmap(dc, frame.width, frame.height, frame.stride, &frame.pixels);
                *bitmap_size = (frame.width, frame.height);
                *surf_dc_ptr = dc_ptr;
            } else if uploaded_fresh && let Some(bmp) = bitmap.as_ref() {
                // SAFETY: `frame.pixels` matches `bmp`'s `(width, height)` and `stride`.
                let copied = unsafe {
                    bmp.CopyFromMemory(None, frame.pixels.as_ptr().cast(), frame.stride)
                };
                if copied.is_err() {
                    *bitmap = create_d2d_bitmap(
                        dc,
                        frame.width,
                        frame.height,
                        frame.stride,
                        &frame.pixels,
                    );
                    *bitmap_size = (frame.width, frame.height);
                    *surf_dc_ptr = dc_ptr;
                }
            }
        }

        if let Some(bmp) = bitmap.as_ref() {
            let dest = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: size.0,
                bottom: size.1,
            };
            // SAFETY: Direct2D call on the active drawing context with a bitmap belonging to it.
            unsafe {
                dc.DrawBitmap(
                    bmp,
                    Some(&dest),
                    1.0,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    None,
                    None,
                );
            }
        } else {
            draw_black(dc, size);
        }
    }

    fn set_prop(&mut self, name: &str, value: Option<&JsonValue>) {
        if self.active.is_none() {
            return;
        }
        match name {
            "source" => {
                let Some(source) = value else { return };
                let url = source
                    .get("url")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let start_ms = source.get("startMs").and_then(JsonValue::as_f64).unwrap_or(0.0);
                let subtitles = source
                    .get("subtitles")
                    .and_then(JsonValue::as_array)
                    .map(|list| {
                        list.iter()
                            .map(|s| {
                                let field = |key: &str| {
                                    s.get(key)
                                        .and_then(JsonValue::as_str)
                                        .unwrap_or_default()
                                        .to_owned()
                                };
                                (
                                    s.get("index").and_then(JsonValue::as_i64).unwrap_or(-1),
                                    field("label"),
                                    field("language"),
                                    field("url"),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let headers = format_http_headers(source.get("headers"));
                self.send(VideoCmd::Source {
                    url,
                    start_ms,
                    subtitles,
                    headers,
                });
            }
            "paused" => self.send(VideoCmd::Paused(
                value.and_then(JsonValue::as_bool).unwrap_or(false),
            )),
            "subtitle" => self.send(VideoCmd::Subtitle(
                value.and_then(JsonValue::as_i64).unwrap_or(-1),
            )),
            "audio" => self.send(VideoCmd::Audio(
                value.and_then(JsonValue::as_i64).unwrap_or(-1),
            )),
            "rate" => self.send(VideoCmd::Rate(
                value.and_then(JsonValue::as_f64).unwrap_or(1.0),
            )),
            "volume" => self.send(VideoCmd::Volume(
                value.and_then(JsonValue::as_f64).unwrap_or(1.0),
            )),
            "muted" => self.send(VideoCmd::Muted(
                value.and_then(JsonValue::as_bool).unwrap_or(false),
            )),
            "subtitleDelay" => self.send(VideoCmd::SubtitleDelay(
                value.and_then(JsonValue::as_f64).unwrap_or(0.0),
            )),
            "subtitleStyle" => {
                let pairs = value
                    .and_then(JsonValue::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|pair| {
                        let k = pair.get(0).and_then(JsonValue::as_str)?.to_owned();
                        let v = pair.get(1).and_then(JsonValue::as_str)?.to_owned();
                        Some((k, v))
                    })
                    .collect();
                self.send(VideoCmd::SubtitleStyle(pairs));
            }
            "aspectMode" => self.send(VideoCmd::Aspect(AspectMode::from_prop(
                value.and_then(JsonValue::as_str).unwrap_or("fit"),
            ))),
            _ => {}
        }
    }

    fn command(&mut self, name: &str, args: &JsonValue) {
        if name == "seek" {
            let ms = args.get("ms").and_then(JsonValue::as_f64).unwrap_or(0.0);
            self.send(VideoCmd::Seek(ms));
        }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        let Some(mut active) = self.active.take() else {
            return;
        };
        // 1. Signal worker to stop and join it (returns exclusive ownership of `MpvHandle`).
        if let Some(tx) = active.cmd_tx.take() {
            let _ = tx.send(VideoCmd::Shutdown);
        }
        let handle = active.worker.take().and_then(|h| h.join().ok());
        // 2. Clear render update callback and free render context before destroying mpv.
        // SAFETY: worker has exited and `Mpv::drop` runs exclusively on the UI thread (no `draw`).
        unsafe {
            (active.api.render_set_update_callback)(active.render, None, std::ptr::null_mut());
            (active.api.render_free)(active.render);
            if let Some(handle) = handle {
                (handle.api.terminate_destroy)(handle.mpv);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamped_pixel_size_scales_dpi_and_bounds_dimensions() {
        assert_eq!(clamped_pixel_size((1280.0, 720.0), 96.0, 96.0), (1280, 720));
        assert_eq!(clamped_pixel_size((1280.0, 720.0), 144.0, 144.0), (1920, 1080));
        assert_eq!(clamped_pixel_size((5000.0, 4000.0), 192.0, 192.0), (3840, 2160));
        assert_eq!(clamped_pixel_size((0.5, 0.5), 96.0, 96.0), (2, 2));
        assert_eq!(clamped_pixel_size((640.0, 360.0), 0.0, f32::NAN), (640, 360));
    }

    #[test]
    fn format_http_headers_accepts_objects_and_arrays_and_strips_crlf() {
        let obj = json!({ "Authorization": "Bearer tok\r\nX-Injected: 1" });
        assert_eq!(
            format_http_headers(Some(&obj)).as_deref(),
            Some("Authorization: Bearer tokX-Injected: 1")
        );
        let arr = json!([["X-Test", "abc"], "User-Agent: Remux"]);
        assert_eq!(
            format_http_headers(Some(&arr)).as_deref(),
            Some("X-Test: abc,User-Agent: Remux")
        );
        assert_eq!(format_http_headers(None), None);
    }

    #[test]
    fn libmpv_candidate_paths_are_strictly_absolute_within_exe_dir() {
        let exe_dir = Path::new(r"C:\Program Files\Remux");
        let paths = libmpv_candidate_paths(exe_dir);
        assert_eq!(paths.len(), 3);
        for path in &paths {
            assert!(path.is_absolute(), "expected absolute path, got {}", path.display());
            assert!(path.starts_with(exe_dir), "expected path under exe_dir, got {}", path.display());
        }
    }

    #[test]
    fn render_surface_commits_atomically_and_preserves_last_good_frame_on_failure() {
        let mut surf = RenderSurface::default();
        let buf = surf.prepare_scratch(4, 2);
        buf.fill(0xAA);
        surf.commit_scratch(4, 2);
        assert_eq!(surf.committed_size(), Some((4, 2)));
        assert_eq!(surf.committed.as_ref().unwrap().pixels.len(), 4 * 2 * 4);
        assert!(surf.committed.as_ref().unwrap().pixels.iter().all(|&b| b == 0xAA));

        // Simulate a resized render that fails: scratch is resized & touched, but NOT committed.
        let scratch = surf.prepare_scratch(8, 4);
        scratch.fill(0x11);
        // Committed frame must still have the old valid dimensions and bytes.
        assert_eq!(surf.committed_size(), Some((4, 2)));
        assert_eq!(surf.committed.as_ref().unwrap().pixels.len(), 4 * 2 * 4);
        assert!(surf.committed.as_ref().unwrap().pixels.iter().all(|&b| b == 0xAA));

        // Now succeed at 8x4 and commit.
        surf.commit_scratch(8, 4);
        assert_eq!(surf.committed_size(), Some((8, 4)));
        assert_eq!(surf.committed.as_ref().unwrap().pixels.len(), 8 * 4 * 4);
        assert!(surf.committed.as_ref().unwrap().pixels.iter().all(|&b| b == 0x11));
    }
}
