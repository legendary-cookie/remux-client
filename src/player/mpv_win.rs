//! The video player on Windows: libmpv (`libmpv-2.dll` or `mpv-2.dll` beside `Remux.exe`, in
//! `lib/`, or on `PATH`) as the native component `remux.mpv`, drawing via libmpv's software
//! render API (`MPV_RENDER_API_TYPE_SW`, `bgr0`) into a cached Direct2D `ID2D1Bitmap1`.
//!
//! Takes the same props (`source`, `paused`, `subtitle`, `audio`, `rate`, `volume`, `muted`,
//! `subtitleStyle`, `subtitleDelay`, `aspectMode`), command (`seek`), and emits the same `state`
//! JSON event as the Linux and macOS `remux.mpv` components.

use std::cell::RefCell;
use std::ffi::{CStr, CString, OsString, c_char, c_int, c_void};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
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

const MISSING_DLL_ERROR: &str = "libmpv-2.dll was not found beside Remux.exe or in PATH";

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

fn dll_candidates() -> Vec<OsString> {
    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for path in [
            dir.join("lib").join("libmpv-2.dll"),
            dir.join("libmpv-2.dll"),
            dir.join("mpv-2.dll"),
        ] {
            if path.exists() {
                out.push(path.into_os_string());
            }
        }
    }
    out.push(OsString::from("libmpv-2.dll"));
    out.push(OsString::from("mpv-2.dll"));
    out
}

fn api() -> Option<&'static Api> {
    static API: std::sync::OnceLock<Option<Api>> = std::sync::OnceLock::new();
    API.get_or_init(|| {
        let mpv = dll_candidates().into_iter().find_map(|candidate| {
            // SAFETY: loading libmpv runs only its DLL entrypoints.
            match unsafe { libloading::Library::new(&candidate) } {
                Ok(library) => {
                    log::info!("libmpv: {}", candidate.to_string_lossy());
                    Some(library)
                }
                Err(error) => {
                    log::debug!("libmpv candidate {}: {error}", candidate.to_string_lossy());
                    None
                }
            }
        })?;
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
    // SAFETY: `ctx` points to `UpdateCallbackCtx` owned by `PlayerInner`, which clears this
    // callback and frees `render` before `UpdateCallbackCtx` can be dropped.
    let cb = unsafe { &*(ctx as *const UpdateCallbackCtx) };
    cb.dirty.store(true, Ordering::Release);
    cb.context.redraw();
}

/// Shared libmpv handle and tracked playback metadata.
struct PlayerInner {
    api: &'static Api,
    mpv: *mut c_void,
    render: *mut c_void,
    update_ctx: Arc<UpdateCallbackCtx>,
    loaded: AtomicBool,
    file_loaded: AtomicBool,
    failed: Mutex<Option<String>>,
    wanted_subtitle: AtomicI64,
    wanted_audio: AtomicI64,
    pending_subtitles: Mutex<Vec<(i64, String, String, String)>>,
    destroyed: AtomicBool,
}

// SAFETY: libmpv handle methods are internally thread-safe while alive; `Mpv::drop` joins the
// background poller thread before invoking `shutdown()`, ensuring exclusive teardown.
unsafe impl Send for PlayerInner {}
unsafe impl Sync for PlayerInner {}

impl PlayerInner {
    fn new(api: &'static Api, context: ComponentContext) -> Result<Arc<Self>, String> {
        // SAFETY: libmpv lifecycle calls on handles returned by `mpv_create`.
        unsafe {
            let mpv = (api.create)();
            if mpv.is_null() {
                return Err("mpv_create failed".to_owned());
            }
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
                let err = CStr::from_ptr((api.error_string)(init_rc)).to_string_lossy().into_owned();
                (api.terminate_destroy)(mpv);
                return Err(format!("mpv_initialize failed: {err}"));
            }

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
                let err = CStr::from_ptr((api.error_string)(rc)).to_string_lossy().into_owned();
                (api.terminate_destroy)(mpv);
                return Err(format!("mpv software render context failed: {err}"));
            }

            let update_ctx = Arc::new(UpdateCallbackCtx {
                dirty: AtomicBool::new(true),
                context,
            });
            let inner = Arc::new(Self {
                api,
                mpv,
                render,
                update_ctx,
                loaded: AtomicBool::new(false),
                file_loaded: AtomicBool::new(false),
                failed: Mutex::new(None),
                wanted_subtitle: AtomicI64::new(-1),
                wanted_audio: AtomicI64::new(-1),
                pending_subtitles: Mutex::new(Vec::new()),
                destroyed: AtomicBool::new(false),
            });
            (api.render_set_update_callback)(
                inner.render,
                Some(on_render_update),
                Arc::as_ptr(&inner.update_ctx) as *mut c_void,
            );
            Ok(inner)
        }
    }

    fn command(&self, args: &[&str]) {
        if self.destroyed.load(Ordering::Acquire) {
            return;
        }
        let owned: Vec<CString> = args.iter().map(|a| c(a)).collect();
        let mut pointers: Vec<*const c_char> = owned.iter().map(|a| a.as_ptr()).collect();
        pointers.push(std::ptr::null());
        // SAFETY: NULL-terminated array of C strings valid for the call duration.
        unsafe { (self.api.command)(self.mpv, pointers.as_mut_ptr()) };
    }

    fn set(&self, name: &str, value: &str) {
        if self.destroyed.load(Ordering::Acquire) {
            return;
        }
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

    fn drain_events(&self) {
        loop {
            // SAFETY: `mpv_wait_event` returns a pointer valid until the next call on this handle.
            let event_ptr = unsafe { (self.api.wait_event)(self.mpv, 0.0) };
            if event_ptr.is_null() {
                return;
            }
            let event = unsafe { &*event_ptr };
            match event.event_id {
                EVENT_NONE => return,
                EVENT_FILE_LOADED => {
                    self.file_loaded.store(true, Ordering::Release);
                    let subs = self
                        .pending_subtitles
                        .lock()
                        .map(|mut list| std::mem::take(&mut *list))
                        .unwrap_or_default();
                    for (index, label, language, url) in subs {
                        self.command(&[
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
                        let text = unsafe { CStr::from_ptr((self.api.error_string)(end.error)) }
                            .to_string_lossy()
                            .into_owned();
                        if let Ok(mut failed) = self.failed.lock() {
                            *failed = Some(text);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn apply_tracks(&self) {
        if !self.file_loaded.load(Ordering::Acquire) {
            return;
        }
        let count = self.double("track-list/count") as i64;
        let audio = self.wanted_audio.load(Ordering::Acquire);
        if audio >= 0 {
            for i in 0..count {
                if self.string(&format!("track-list/{i}/type")).as_deref() == Some("audio")
                    && self.double(&format!("track-list/{i}/ff-index")) as i64 == audio
                    && let Some(id) = self.string(&format!("track-list/{i}/id"))
                {
                    self.set("aid", &id);
                    break;
                }
            }
        }
        let subtitle = self.wanted_subtitle.load(Ordering::Acquire);
        if subtitle < 0 {
            self.set("sid", "no");
            return;
        }
        for i in 0..count {
            if self.string(&format!("track-list/{i}/type")).as_deref() != Some("sub") {
                continue;
            }
            let matches = if self.flag(&format!("track-list/{i}/external")) {
                self.string(&format!("track-list/{i}/title"))
                    .unwrap_or_default()
                    .starts_with(&format!("idx:{subtitle} "))
            } else {
                self.double(&format!("track-list/{i}/ff-index")) as i64 == subtitle
            };
            if matches && let Some(id) = self.string(&format!("track-list/{i}/id")) {
                self.set("sid", &id);
                return;
            }
        }
    }

    fn state(&self) -> JsonValue {
        let error = self
            .failed
            .lock()
            .ok()
            .and_then(|failed| failed.clone())
            .unwrap_or_default();
        if !self.loaded.load(Ordering::Acquire) {
            return json!({ "error": error });
        }
        let position = self.double("time-pos") * 1000.0;
        let duration = self.double("duration") * 1000.0;
        let buffered = (self.double("demuxer-cache-time") * 1000.0).max(position);
        let ended = self.flag("eof-reached");
        let ready = error.is_empty() && (duration > 0.0 || position > 0.0);
        json!({
            "position": position,
            "buffered": buffered,
            "duration": duration,
            "ready": ready,
            "buffering": error.is_empty() && !ended && (!ready || self.flag("paused-for-cache")),
            "ended": ended,
            "error": error,
            "cues": "",
        })
    }

    /// Destroys the render context and mpv handle in the required order.
    /// Must only be called after the background poller thread has been joined.
    fn shutdown(&self) {
        if self.destroyed.swap(true, Ordering::AcqRel) {
            return;
        }
        // SAFETY: poller thread has already exited and no concurrent draw/prop call runs during
        // `Mpv::drop`. Clear the update callback before freeing `render`, and free `render` before
        // destroying `mpv`.
        unsafe {
            (self.api.render_set_update_callback)(self.render, None, std::ptr::null_mut());
            (self.api.render_free)(self.render);
            (self.api.terminate_destroy)(self.mpv);
        }
    }
}

/// Direct2D bitmap + CPU staging buffer owned exclusively on the UI thread.
#[derive(Default)]
struct RenderSurface {
    pixels: Vec<u8>,
    bitmap: Option<ID2D1Bitmap1>,
    size: (u32, u32),
    dc_raw: usize,
    has_frame: bool,
}

fn clamped_pixel_size(size: (f32, f32), dpi_x: f32, dpi_y: f32) -> (u32, u32) {
    let scale_x = if dpi_x.is_finite() && dpi_x > 0.0 { dpi_x / 96.0 } else { 1.0 };
    let scale_y = if dpi_y.is_finite() && dpi_y > 0.0 { dpi_y / 96.0 } else { 1.0 };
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
    // SAFETY: `pixels` holds `h` rows of `w * 4` bytes.
    unsafe { dc.CreateBitmap(size, Some(pixels.as_ptr().cast()), w * 4, &props) }.ok()
}

fn draw_black(dc: &ID2D1DeviceContext, size: (f32, f32)) {
    let black = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };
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

struct Mpv {
    player: Option<Arc<PlayerInner>>,
    alive: Arc<AtomicBool>,
    wake_tx: Option<mpsc::Sender<()>>,
    poller: Option<std::thread::JoinHandle<()>>,
    surface: RefCell<RenderSurface>,
    rate: f64,
    volume: f64,
    muted: bool,
    aspect: AspectMode,
}

impl Mpv {
    fn new(context: ComponentContext) -> Self {
        let alive = Arc::new(AtomicBool::new(true));
        let Some(api) = api() else {
            log::error!("{MISSING_DLL_ERROR}");
            context.emit("state", json!({ "error": MISSING_DLL_ERROR }));
            return Self {
                player: None,
                alive,
                wake_tx: None,
                poller: None,
                surface: RefCell::default(),
                rate: 1.0,
                volume: 1.0,
                muted: false,
                aspect: AspectMode::Fit,
            };
        };
        let player = match PlayerInner::new(api, context.clone()) {
            Ok(player) => player,
            Err(error) => {
                log::error!("Windows mpv init failed: {error}");
                context.emit("state", json!({ "error": error }));
                return Self {
                    player: None,
                    alive,
                    wake_tx: None,
                    poller: None,
                    surface: RefCell::default(),
                    rate: 1.0,
                    volume: 1.0,
                    muted: false,
                    aspect: AspectMode::Fit,
                };
            }
        };

        let (wake_tx, wake_rx) = mpsc::channel::<()>();
        let poll_player = player.clone();
        let poll_alive = alive.clone();
        let poller = std::thread::Builder::new()
            .name("remux-mpv-poll".to_owned())
            .spawn(move || {
                let mut last = String::new();
                while poll_alive.load(Ordering::Acquire) {
                    poll_player.drain_events();
                    let state = poll_player.state();
                    let text = state.to_string();
                    if text != last {
                        context.emit("state", state);
                        last = text;
                    }
                    match wake_rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            })
            .ok();

        Self {
            player: Some(player),
            alive,
            wake_tx: Some(wake_tx),
            poller,
            surface: RefCell::default(),
            rate: 1.0,
            volume: 1.0,
            muted: false,
            aspect: AspectMode::Fit,
        }
    }
}

impl NativeComponent for Mpv {
    fn draw(&self, dc: &ID2D1DeviceContext, size: (f32, f32)) {
        if size.0 <= 0.0 || size.1 <= 0.0 {
            return;
        }
        let Some(player) = &self.player else {
            draw_black(dc, size);
            return;
        };

        let (mut dpi_x, mut dpi_y) = (96.0f32, 96.0f32);
        // SAFETY: `GetDpi` writes the context's DPI into locals.
        unsafe { dc.GetDpi(&mut dpi_x, &mut dpi_y) };
        let (w, h) = clamped_pixel_size(size, dpi_x, dpi_y);

        let mut surf = self.surface.borrow_mut();
        let dc_raw = dc.as_raw() as usize;
        let size_changed = surf.size != (w, h);
        let dc_changed = surf.dc_raw != dc_raw;
        let dirty = player.update_ctx.dirty.swap(false, Ordering::AcqRel);

        if dirty || size_changed || !surf.has_frame {
            let needed = (w as usize) * (h as usize) * 4;
            if surf.pixels.len() != needed {
                surf.pixels.resize(needed, 0);
            }
            let mut sw_size: [c_int; 2] = [w as c_int, h as c_int];
            let mut stride: usize = (w as usize) * 4;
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
                    data: surf.pixels.as_mut_ptr().cast(),
                },
                RenderParam {
                    kind: RENDER_PARAM_INVALID,
                    data: std::ptr::null_mut(),
                },
            ];
            // SAFETY: render params and `surf.pixels` stay valid for the call.
            let rc = unsafe { (player.api.render_render)(player.render, params.as_mut_ptr()) };
            if rc >= 0 {
                surf.size = (w, h);
                surf.has_frame = true;
                let need_new_bitmap = surf.bitmap.is_none() || size_changed || dc_changed;
                if need_new_bitmap {
                    surf.bitmap = create_d2d_bitmap(dc, w, h, &surf.pixels);
                    surf.dc_raw = dc_raw;
                } else if let Some(bitmap) = &surf.bitmap {
                    // SAFETY: `surf.pixels` matches `bitmap`'s `(w, h)` and stride `w * 4`.
                    let copied = unsafe {
                        bitmap.CopyFromMemory(None, surf.pixels.as_ptr().cast(), w * 4)
                    };
                    if copied.is_err() {
                        surf.bitmap = create_d2d_bitmap(dc, w, h, &surf.pixels);
                        surf.dc_raw = dc_raw;
                    }
                }
            }
        } else if dc_changed && surf.has_frame {
            let (bw, bh) = surf.size;
            surf.bitmap = create_d2d_bitmap(dc, bw, bh, &surf.pixels);
            surf.dc_raw = dc_raw;
        }

        if surf.has_frame
            && let Some(bitmap) = &surf.bitmap
        {
            let dest = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: size.0,
                bottom: size.1,
            };
            // SAFETY: Direct2D call on the active drawing context with a bitmap belonging to it.
            unsafe {
                dc.DrawBitmap(
                    bitmap,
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
        let Some(player) = self.player.clone() else { return };
        match name {
            "source" => {
                let Some(source) = value else { return };
                let url = source.get("url").and_then(JsonValue::as_str).unwrap_or_default();
                let start = source.get("startMs").and_then(JsonValue::as_f64).unwrap_or(0.0);
                let subs = source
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
                if let Ok(mut pending) = player.pending_subtitles.lock() {
                    *pending = subs;
                }
                if let Ok(mut failed) = player.failed.lock() {
                    *failed = None;
                }
                player.file_loaded.store(false, Ordering::Release);
                if let Some(headers) = format_http_headers(source.get("headers")) {
                    player.set("http-header-fields", &headers);
                } else {
                    player.set("http-header-fields", "");
                }
                player.set("volume", &format!("{}", (self.volume * 100.0).round()));
                player.set("mute", if self.muted { "yes" } else { "no" });
                player.set("speed", &self.rate.to_string());
                let (panscan, zoom) = self.aspect.mpv_props();
                player.set("panscan", panscan);
                player.set("video-zoom", zoom);
                player.set(
                    "start",
                    &if start > 0.0 {
                        format!("{}", start / 1000.0)
                    } else {
                        "none".to_owned()
                    },
                );
                player.command(&["loadfile", url, "replace"]);
                player.loaded.store(true, Ordering::Release);
            }
            "paused" => player.set(
                "pause",
                if value.and_then(JsonValue::as_bool).unwrap_or(false) {
                    "yes"
                } else {
                    "no"
                },
            ),
            "subtitle" => {
                player
                    .wanted_subtitle
                    .store(value.and_then(JsonValue::as_i64).unwrap_or(-1), Ordering::Release);
                player.apply_tracks();
            }
            "audio" => {
                player
                    .wanted_audio
                    .store(value.and_then(JsonValue::as_i64).unwrap_or(-1), Ordering::Release);
                player.apply_tracks();
            }
            "rate" => {
                self.rate = value.and_then(JsonValue::as_f64).unwrap_or(1.0).clamp(0.25, 4.0);
                player.set("speed", &self.rate.to_string());
            }
            "volume" => {
                self.volume = value.and_then(JsonValue::as_f64).unwrap_or(1.0).clamp(0.0, 1.0);
                player.set("volume", &format!("{}", (self.volume * 100.0).round()));
            }
            "muted" => {
                self.muted = value.and_then(JsonValue::as_bool).unwrap_or(false);
                player.set("mute", if self.muted { "yes" } else { "no" });
            }
            "subtitleDelay" => {
                player.set(
                    "sub-delay",
                    &value.and_then(JsonValue::as_f64).unwrap_or(0.0).to_string(),
                );
            }
            "subtitleStyle" => {
                for pair in value.and_then(JsonValue::as_array).into_iter().flatten() {
                    if let (Some(name), Some(value)) = (
                        pair.get(0).and_then(JsonValue::as_str),
                        pair.get(1).and_then(JsonValue::as_str),
                    ) {
                        player.set(name, value);
                    }
                }
            }
            "aspectMode" => {
                self.aspect = AspectMode::from_prop(
                    value.and_then(JsonValue::as_str).unwrap_or("fit"),
                );
                let (panscan, zoom) = self.aspect.mpv_props();
                player.set("panscan", panscan);
                player.set("video-zoom", zoom);
            }
            _ => {}
        }
    }

    fn command(&mut self, name: &str, args: &JsonValue) {
        let Some(player) = &self.player else { return };
        if name == "seek" {
            let ms = args.get("ms").and_then(JsonValue::as_f64).unwrap_or(0.0);
            player.command(&["seek", &format!("{}", ms / 1000.0), "absolute"]);
        }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // 1. Stop and join the background poller thread first.
        self.alive.store(false, Ordering::Release);
        drop(self.wake_tx.take());
        if let Some(handle) = self.poller.take() {
            let _ = handle.join();
        }
        // 2-4. Clear update callback, free render context, then terminate_destroy mpv.
        if let Some(player) = self.player.take() {
            player.shutdown();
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
}
