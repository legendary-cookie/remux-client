//! The video player, over the whole app (Remux's `components/player`): the stream the server
//! says, played by ExoPlayer (the native component `remux.exo`, `player/exo.rs`), on the web by a
//! `<video>` (`player/web.rs`), or by a Chromecast; Remux's controls over it, and what the server
//! is told (start, progress, stop), so Continue Watching and Next Up follow.
//!
//! On a TV, with the controls hidden: OK plays and pauses, left and right go 10 seconds (a channel
//! has no time to go along), up and down show the controls, or go to "Up next" or "Skip intro"
//! when one shows; with the controls showing the remote goes between them, and the seek bar is a
//! stop of its own. Back closes. On the web Remux's keys: space or k, j and l, the arrows, m, f, n,
//! c and the digits.

use std::collections::{HashMap, HashSet};
#[cfg(target_os = "linux")]
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use nsh_base::{SliderValue, button, slider, theme};
use nsh_core::keyboard::KeyEvent;
use nsh_core::prelude::*;
use nsh_icon::labeled_icon;
use nsh_icon_phosphor::Phosphor;
use serde_json::json;

use crate::capabilities::Capabilities;
use crate::hooks::server;
use crate::media::{Media, MediaSource, MediaStreamType, MediaType};
use crate::player::api::{self as player_api, Stage};
use crate::player::chapters::{self, Chapter, TrickplayInfo};
use crate::player::engine::{AspectMode, StreamKind, SubtitleTrack};
use crate::player::external;
use crate::player::failover::{self, DEFAULT_MAX_FAILOVER_ATTEMPTS, FailoverNext, FailoverSession};
use crate::player::reporter::Reporter;
use crate::player::selector::{self, DeviceCapabilityProfile, EngineDecision};
use crate::player::stream::{self, ResolvedStream, Segment, SegmentKind};
use crate::player::sync_room::{self, DriftAction, RemoteApplyGuard, SyncCommand};
use crate::server::RemoteSubtitle;
use crate::ui::{self, Apply, tokens::{glass, is_tv, motion, positive, rating_star, scrim, track}};

/// The web's volume, kept from one video to the next (Remux remembered it).
#[derive(Clone, Copy, PartialEq)]
struct WebVolume {
    level: f64,
    muted: bool,
}

impl Default for WebVolume {
    fn default() -> Self {
        Self { level: 1.0, muted: false }
    }
}

/// What plays, if anything.
#[derive(Clone, Default, PartialEq)]
struct Playing(Option<Request>);

/// What to play: the title, and what of it. Made again (from where it was) for what the player
/// itself cannot change: another audio track of a stream the server makes, a subtitle the server
/// draws into the picture, another version, a retry.
#[derive(Clone, PartialEq)]
struct Request {
    media: Media,
    /// Monotonic identifier for this playback attempt, guarding resolve vs playback failover.
    attempt_id: u64,
    /// The version chosen; else the server's first.
    source: Option<MediaSource>,
    /// Explicit ranked failover queue (`None` = no explicit queue supplied; `Some(vec)` = explicit
    /// filtered/ordered queue, even if `len() == 1`, never replaced by unfiltered server sources).
    queue: Option<Vec<MediaSource>>,
    audio: Option<i64>,
    /// A picture subtitle the server draws into the video.
    burned: Option<i64>,
    /// The subtitle to show from the start (`Some(None)`: none), else the stream's.
    subtitle: Option<Option<i64>>,
    /// Explicit audio language preference carried across same-item failover to another file.
    preferred_audio_lang: Option<String>,
    /// Explicit subtitle preference carried across same-item failover (`Some(None)` = explicit
    /// Off; `Some(Some(lang))` = explicit language; `None` = fall back to series memory).
    preferred_subtitle: Option<Option<String>>,
    start_ms: Option<f64>,
    /// A stream the server makes, not the file as it is: after the player failed on the file.
    transcode: bool,
    /// Preserves paused state across automatic failover transitions.
    pub start_paused: bool,
    /// Brief banner message shown once playback mounts (e.g. failover status).
    toast: Option<String>,
}

/// Shared playback-intent generation so stale async lookups (e.g. `auto_play_best`) cannot start
/// playback after a newer play, version picker, stop, or close.
static PLAYBACK_INTENT: AtomicU64 = AtomicU64::new(0);

/// Allocates a new playback intent ticket and invalidates all earlier tickets.
pub fn begin_playback_intent() -> u64 {
    PLAYBACK_INTENT.fetch_add(1, Ordering::SeqCst) + 1
}

/// Returns true iff `ticket` is still the latest playback intent.
pub fn is_playback_intent_current(ticket: u64) -> bool {
    PLAYBACK_INTENT.load(Ordering::SeqCst) == ticket
}

fn invalidate_playback_intent() -> u64 {
    begin_playback_intent()
}

/// Monotonic attempt counter + active attempt + claimed-attempt set so resolve, playback error,
/// and async remote-subtitle download handlers stay strictly scoped to the active playback attempt.
static NEXT_ATTEMPT_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_ATTEMPT_ID: AtomicU64 = AtomicU64::new(0);
static CLAIMED_FAILOVER_ATTEMPTS: LazyLock<Mutex<HashSet<u64>>> = LazyLock::new(Default::default);

fn next_attempt_id() -> u64 {
    NEXT_ATTEMPT_ID.fetch_add(1, Ordering::SeqCst)
}

fn is_attempt_active(attempt_id: u64) -> bool {
    ACTIVE_ATTEMPT_ID.load(Ordering::SeqCst) == attempt_id
}

fn try_claim_failover_attempt(attempt_id: u64) -> bool {
    let Ok(mut claimed) = CLAIMED_FAILOVER_ATTEMPTS.lock() else {
        return false;
    };
    if claimed.len() > 256 {
        claimed.clear();
    }
    claimed.insert(attempt_id)
}

impl Request {
    fn of(media: Media) -> Self {
        Self {
            media,
            attempt_id: next_attempt_id(),
            source: None,
            queue: None,
            audio: None,
            burned: None,
            subtitle: None,
            preferred_audio_lang: None,
            preferred_subtitle: None,
            start_ms: None,
            transcode: false,
            start_paused: false,
            toast: None,
        }
    }

    /// This again, from `at` (ms).
    fn from(&self, at: f64) -> Self {
        Self { attempt_id: next_attempt_id(), start_ms: Some(at), toast: None, ..self.clone() }
    }
}

/// Active automatic failover session for the currently playing item.
static FAILOVER: LazyLock<Mutex<Option<FailoverSession>>> = LazyLock::new(Default::default);

fn cancel_failover() {
    if let Ok(mut slot) = FAILOVER.lock() {
        if let Some(session) = slot.as_mut() {
            session.cancel();
        }
        *slot = None;
    }
}

fn is_failover_active_for(item_id: uuid::Uuid) -> bool {
    FAILOVER
        .lock()
        .ok()
        .is_some_and(|slot| slot.as_ref().is_some_and(|s| s.belongs_to(item_id) && !s.is_cancelled()))
}

fn arm_failover(item_id: uuid::Uuid, queue: Vec<MediaSource>, initial_source_id: Option<uuid::Uuid>) {
    if untracked(crate::settings::settings).auto_failover && queue.len() > 1 {
        if let Ok(mut slot) = FAILOVER.lock() {
            *slot = Some(FailoverSession::new(item_id, queue, initial_source_id, DEFAULT_MAX_FAILOVER_ATTEMPTS));
        }
    } else {
        cancel_failover();
    }
}

fn ensure_failover_armed(item_id: uuid::Uuid, sources: &[MediaSource], initial_source_id: Option<uuid::Uuid>) {
    if !untracked(crate::settings::settings).auto_failover || sources.len() < 2 {
        return;
    }
    if let Ok(mut slot) = FAILOVER.lock()
        && slot.as_ref().is_none_or(|session| !session.belongs_to(item_id))
    {
        *slot = Some(FailoverSession::new(item_id, sources.to_vec(), initial_source_id, DEFAULT_MAX_FAILOVER_ATTEMPTS));
    }
}

fn try_failover_inner(
    attempt_id: u64,
    item_id: uuid::Uuid,
    failed_source_id: Option<uuid::Uuid>,
    position_ms: f64,
    paused: bool,
    is_natural_eof: bool,
    auto_failover_enabled: bool,
) -> Option<FailoverNext> {
    if !auto_failover_enabled || is_natural_eof {
        return None;
    }
    let mut slot = FAILOVER.lock().ok()?;
    let session = slot.as_mut()?;
    if !session.belongs_to(item_id) || session.is_cancelled() {
        return None;
    }
    if !try_claim_failover_attempt(attempt_id) {
        return None;
    }
    session.next_on_error(failed_source_id, position_ms, paused, is_natural_eof)
}

fn try_failover(
    attempt_id: u64,
    item_id: uuid::Uuid,
    failed_source_id: Option<uuid::Uuid>,
    position_ms: f64,
    paused: bool,
    is_natural_eof: bool,
) -> Option<FailoverNext> {
    let enabled = untracked(crate::settings::settings).auto_failover;
    try_failover_inner(attempt_id, item_id, failed_source_id, position_ms, paused, is_natural_eof, enabled)
}

/// Remembered audio and subtitle language preferences per TV series for binge playback.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SeriesTrackMemory {
    audio_lang: Option<String>,
    /// `None` = not overridden; `Some(None)` = explicitly Off; `Some(Some(lang))` = preferred language.
    sub_lang: Option<Option<String>>,
}

static SERIES_TRACKS: LazyLock<Mutex<HashMap<uuid::Uuid, SeriesTrackMemory>>> = LazyLock::new(Default::default);

fn remember_series_audio(series_id: uuid::Uuid, lang: Option<String>) {
    let Some(lang) = lang.filter(|l| !l.trim().is_empty()) else { return };
    if let Ok(mut map) = SERIES_TRACKS.lock() {
        map.entry(series_id).or_default().audio_lang = Some(lang);
    }
}

/// Records an explicit subtitle language pick for `series_id`. Does nothing when the track has no
/// language metadata (so unlabeled tracks never overwrite the preference with "Off").
fn remember_series_subtitle_lang(series_id: uuid::Uuid, lang: Option<String>) {
    let Some(lang) = lang.filter(|l| !l.trim().is_empty()) else { return };
    if let Ok(mut map) = SERIES_TRACKS.lock() {
        map.entry(series_id).or_default().sub_lang = Some(Some(lang));
    }
}

/// Records that the viewer explicitly turned subtitles Off for `series_id`.
fn remember_series_subtitle_off(series_id: uuid::Uuid) {
    if let Ok(mut map) = SERIES_TRACKS.lock() {
        map.entry(series_id).or_default().sub_lang = Some(None);
    }
}

fn recalled_series_tracks(series_id: uuid::Uuid) -> Option<SeriesTrackMemory> {
    SERIES_TRACKS.lock().ok()?.get(&series_id).cloned()
}

fn match_audio_stream_by_language(source: &MediaSource, lang: &str) -> Option<i64> {
    source
        .media_streams
        .iter()
        .find(|s| {
            s.type_ == MediaStreamType::Audio
                && s.language.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(lang))
        })
        .map(|s| s.index)
}

/// Matches a subtitle track by language strictly among non-burned tracks so auto-selection never
/// selects a burn-only picture subtitle without the server burning it in.
fn match_non_burned_subtitle_by_language(tracks: &[SubtitleTrack], lang: &str) -> Option<i64> {
    tracks
        .iter()
        .find(|t| !t.burned && t.language.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(lang)))
        .map(|t| t.index)
}

/// Whether the player overlay is currently open (readable from any thread, e.g. Linux gamepad).
static PLAYER_OPEN: AtomicBool = AtomicBool::new(false);

/// Whether the video player is currently open (tracked where read).
pub fn is_open() -> bool {
    global::<Playing>().with(|playing| playing.0.is_some())
}

/// Whether the video player is currently open (untracked, UI thread).
pub fn is_open_untracked() -> bool {
    global::<Playing>().with_untracked(|playing| playing.0.is_some())
}

/// Whether the video player is currently open (thread-safe atomic flag).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn is_open_atomic() -> bool {
    PLAYER_OPEN.load(Ordering::Relaxed)
}

#[cfg(target_os = "linux")]
static GAMEPAD_ACTIONS: LazyLock<Mutex<VecDeque<MediaKeyAction>>> = LazyLock::new(Default::default);

/// Queues a gamepad media action directly inside the app (zero XTest injection to other windows).
#[cfg(target_os = "linux")]
pub fn push_gamepad_action(action: MediaKeyAction) {
    if !is_open_atomic() {
        return;
    }
    if let Ok(mut queue) = GAMEPAD_ACTIONS.lock() {
        if queue.len() < 16 {
            queue.push_back(action);
        }
    }
}

#[cfg(target_os = "linux")]
fn drain_gamepad_actions() -> Vec<MediaKeyAction> {
    GAMEPAD_ACTIONS
        .lock()
        .map(|mut q| q.drain(..).collect())
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn clear_gamepad_actions() {
    if let Ok(mut q) = GAMEPAD_ACTIONS.lock() {
        q.clear();
    }
}

/// Hardware remote media keys, keyboard shortcuts, and live TV channel keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKeyAction {
    TogglePlay,
    Play,
    Pause,
    SeekBack,
    SeekForward,
    Stop,
    ChannelUp,
    ChannelDown,
    ToggleSubtitles,
    ToggleStats,
    CycleAspect,
    SkipSegment,
    PrevChapter,
    NextChapter,
    ShowShortcuts,
}

/// Horizontal touch/click zone on the video surface for double-tap seeking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapZone {
    Left,
    Center,
    Right,
}

/// Detects double-taps (within 320 ms) and accumulates chained taps in the Left/Right zones.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct DoubleTapSeek {
    last_zone: Option<TapZone>,
    last_ms: f64,
    accumulated_steps: i32,
}

impl DoubleTapSeek {
    pub const WINDOW_MS: f64 = 320.0;

    pub fn new() -> Self {
        Self::default()
    }

    /// Processes a tap in `zone` at `now_ms`.
    /// Returns `Some(accumulated_steps)` (negative for Left, positive for Right) when a double-tap
    /// or chained tap lands within [`Self::WINDOW_MS`] in the same side zone, or `None` on a first
    /// tap, Center tap, timeout, or zone switch.
    pub fn on_tap(&mut self, zone: TapZone, now_ms: f64) -> Option<i32> {
        let dir = match zone {
            TapZone::Left => -1,
            TapZone::Right => 1,
            TapZone::Center => {
                self.reset();
                return None;
            }
        };
        let within_window = self.last_zone == Some(zone)
            && now_ms >= self.last_ms
            && (now_ms - self.last_ms) <= Self::WINDOW_MS;
        self.last_zone = Some(zone);
        self.last_ms = now_ms;
        if within_window {
            self.accumulated_steps += dir;
            Some(self.accumulated_steps)
        } else {
            self.accumulated_steps = 0;
            None
        }
    }

    pub fn reset(&mut self) {
        self.last_zone = None;
        self.last_ms = 0.0;
        self.accumulated_steps = 0;
    }
}

/// Steps playback rate through [`SPEEDS`] by `delta` (`-1` slower, `+1` faster).
pub fn step_speed(current: f64, delta: i32) -> f64 {
    let nearest = SPEEDS
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (**a - current).abs().total_cmp(&(**b - current).abs()))
        .map(|(idx, _)| idx)
        .unwrap_or(2);
    let next = (nearest as i32 + delta).clamp(0, (SPEEDS.len() - 1) as i32) as usize;
    SPEEDS[next]
}

/// Toggles quick 2× playback speed boost, saving and restoring the prior rate.
pub fn toggle_quick_boost(current: f64, previous: &mut Option<f64>) -> f64 {
    if (current - 2.0).abs() < 0.01 {
        previous.take().unwrap_or(1.0)
    } else {
        *previous = Some(current);
        2.0
    }
}

fn format_speed_label(speed: f64) -> String {
    if (speed - 1.0).abs() < 0.01 {
        "Normal".to_owned()
    } else {
        format!("{speed}×")
    }
}

/// Maps hardware remote media keys and cross-platform playback keys to actions.
pub fn map_media_key(key: &str, live: bool) -> Option<MediaKeyAction> {
    match key {
        "MediaPlayPause" | "PlayPause" => Some(MediaKeyAction::TogglePlay),
        "MediaPlay" | "Play" => Some(MediaKeyAction::Play),
        "MediaPause" | "Pause" => Some(MediaKeyAction::Pause),
        "MediaRewind" | "Rewind" => (!live).then_some(MediaKeyAction::SeekBack),
        "MediaFastForward" | "FastForward" => (!live).then_some(MediaKeyAction::SeekForward),
        "MediaStop" | "Stop" => Some(MediaKeyAction::Stop),
        "ChannelUp" => live.then_some(MediaKeyAction::ChannelUp),
        "PageUp" if live => Some(MediaKeyAction::ChannelUp),
        "ChannelDown" => live.then_some(MediaKeyAction::ChannelDown),
        "PageDown" if live => Some(MediaKeyAction::ChannelDown),
        "ClosedCaptionToggle" | "Subtitles" | "c" | "C" => Some(MediaKeyAction::ToggleSubtitles),
        "Info" | "i" | "I" => Some(MediaKeyAction::ToggleStats),
        "z" | "Z" => Some(MediaKeyAction::CycleAspect),
        "s" | "S" => (!live).then_some(MediaKeyAction::SkipSegment),
        "[" => (!live).then_some(MediaKeyAction::PrevChapter),
        "]" => (!live).then_some(MediaKeyAction::NextChapter),
        "?" => Some(MediaKeyAction::ShowShortcuts),
        _ => None,
    }
}

fn start_internal(mut request: Request) {
    invalidate_playback_intent();
    request.attempt_id = next_attempt_id();
    ACTIVE_ATTEMPT_ID.store(request.attempt_id, Ordering::SeqCst);
    // Music and video do not play together.
    crate::music::pause();
    crate::tv_focus::played();
    PLAYER_OPEN.store(true, Ordering::Relaxed);
    global::<Playing>().set(Playing(Some(request)));
}

fn start_failover(
    base: &Request,
    next: FailoverNext,
    preferred_audio_lang: Option<String>,
    preferred_subtitle: Option<Option<String>>,
) {
    start_internal(Request {
        media: base.media.clone(),
        attempt_id: next_attempt_id(),
        source: Some(next.source),
        queue: base.queue.clone(),
        // Stream indices differ between files; carry semantic language/Off preferences instead.
        audio: None,
        burned: None,
        subtitle: None,
        preferred_audio_lang: preferred_audio_lang.or_else(|| base.preferred_audio_lang.clone()),
        preferred_subtitle: preferred_subtitle.or_else(|| base.preferred_subtitle.clone()),
        start_ms: next.resume_ms,
        transcode: false,
        start_paused: next.paused,
        toast: Some(format!("Trying next version ({}/{})…", next.attempt, next.max_attempts)),
    });
}

/// Plays `media` from where it was left.
pub fn play(media: Media) {
    cancel_failover();
    start_internal(Request::of(media));
}

/// Plays this version of `media` from where it was left.
#[allow(dead_code)]
pub fn play_source(media: Media, source: MediaSource) {
    cancel_failover();
    start_internal(Request { source: Some(source), ..Request::of(media) });
}

/// Plays this version of `media` from where it was left, keeping `queue` for failover.
pub fn play_source_with_queue(media: Media, source: MediaSource, queue: Vec<MediaSource>) {
    arm_failover(media.id, queue.clone(), Some(source.id));
    start_internal(Request { source: Some(source), queue: Some(queue), ..Request::of(media) });
}

/// Closes the player when it is open (music starts).
pub fn close() {
    invalidate_playback_intent();
    ACTIVE_ATTEMPT_ID.store(0, Ordering::SeqCst);
    cancel_failover();
    PLAYER_OPEN.store(false, Ordering::Relaxed);
    #[cfg(target_os = "linux")]
    clear_gamepad_actions();
    if global::<Playing>().with_untracked(|playing| playing.0.is_some()) {
        global::<Playing>().set(Playing(None));
    }
}

fn stop() {
    invalidate_playback_intent();
    ACTIVE_ATTEMPT_ID.store(0, Ordering::SeqCst);
    cancel_failover();
    PLAYER_OPEN.store(false, Ordering::Relaxed);
    #[cfg(target_os = "linux")]
    clear_gamepad_actions();
    global::<Playing>().set(Playing(None));
    // The remote goes back to where playing started: the play button of the page over the
    // place, or of the place's first page (`Scope::top` is the page made last: on Home that is
    // another place's).
    if crate::ui::tokens::keys_now() && !crate::tv_focus::back_from_player() {
        if crate::nav::can_go_back() {
            crate::tv_focus::Scope::top().to_play();
        } else {
            crate::tv_focus::to_first(crate::nav::place_untracked());
        }
    }
}

/// Whether the player takes Remux's keys (space, k, j, l, m, f, n, c, the digits):
/// in a browser and on a desktop, which have a keyboard (a TV's remote has keys of its own).
fn has_keyboard() -> bool {
    cfg!(any(target_arch = "wasm32", target_os = "macos", target_os = "windows", target_os = "linux"))
}

/// The window (a desktop) or the page (the web) into full screen, or out of it.
fn toggle_fullscreen() {
    #[cfg(target_arch = "wasm32")]
    crate::player::web::WebVideo::toggle_fullscreen();
    #[cfg(target_os = "macos")]
    crate::player::mpv_mac::toggle_fullscreen();
    #[cfg(target_os = "linux")]
    crate::player::mpv_linux::toggle_fullscreen();
}

/// "1:02:03" or "2:03".
fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as i64;
    let (hours, minutes, rest) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{rest:02}") } else { format!("{minutes}:{rest:02}") }
}

/// The speeds to play at (Remux's).
const SPEEDS: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
/// "Up next" shows this long before the end, or from the credits on.
const UP_NEXT_SECONDS: f64 = 30.0;
/// A channel that stops is started again this often in a row, then it is given up on.
const LIVE_RETRIES: u32 = 3;
/// A channel whose picture has stood still this long (ms) is started again.
const LIVE_STILL_MS: f64 = 15_000.0;

/// The player, once for the app: in the shell, over everything.
pub fn player_host() -> impl IntoElement {
    let playing = global::<Playing>();
    // Back closes the player, before anything under it.
    crate::back::on_back(move || {
        if playing.with_untracked(|playing| playing.0.is_none()) {
            return false;
        }
        stop();
        true
    });
    dynamic(move || match playing.with(|playing| playing.0.clone()) {
        Some(request) => untracked(move || player(request).into_element()),
        None => view().into_element(),
    })
}

fn player(request: Request) -> impl IntoElement {
    let item_id = request.media.id;
    // How fast the line is, for Automatic quality, when the last measurement is old.
    crate::profile::measure_if_stale();
    // Where it plays: here, or on the Chromecast cast to, which has a session of its own on the
    // server (being made: wait for it). Picking another plays it there from where it was.
    // (A memo: the list of devices changes now and then, which is no reason to ask again.)
    let target = computed(move || {
        let device = crate::cast::active();
        crate::cast::playback_server().map(|_| device)
    });
    // The page's own request: its versions, which the stream is asked for, by what plays it.
    let asked = request.clone();
    let stream = resource(move || target.get(), move |device: Option<crate::cast::Device>, _| {
        let asked = asked.clone();
        async move {
            let server = untracked(crate::cast::playback_server).unwrap_or_else(server);
            // Downloaded: the file on the device, also online (not to a Chromecast, which can't
            // reach it, nor when an explicit version / failover replacement or transcode was asked).
            if device.is_none() && !asked.transcode && asked.source.is_none() {
                if let Some((item, mut local)) = crate::downloads::playable(item_id) {
                    local.audio = asked.audio.or(local.audio);
                    return Ok::<_, String>((item, Rc::new(local), None::<MediaSource>, None::<EngineDecision>, device, server, true));
                }
            }
            let item = server.media_details(item_id).await.map_err(|error| error.to_string())?.ok_or("not found")?;
            // The version chosen (a version's id is its file's, the same to every session); else
            // the binge-matched version for a series, falling back to the server's first.
            let source = asked
                .source
                .clone()
                .or_else(|| failover::pick_binge_source(item.series_id, &item.media_sources));
            // Only auto-arm failover from unfiltered server sources when no explicit queue was supplied.
            if asked.queue.is_none() {
                ensure_failover_armed(item.id, &item.media_sources, source.as_ref().map(|s| s.id));
            }
            let effective_audio = asked.audio.or_else(|| {
                let lang = asked.preferred_audio_lang.clone().or_else(|| {
                    let series_id = item.series_id?;
                    recalled_series_tracks(series_id)?.audio_lang
                })?;
                match_audio_stream_by_language(source.as_ref()?, &lang)
            });
            let capabilities = match &device {
                Some(device) => Capabilities::chromecast(&device.model),
                None => Capabilities::detect(),
            };
            let engine_decision = if device.is_none() {
                source.as_ref().map(|src| {
                    let profile = DeviceCapabilityProfile::for_current_platform(&capabilities);
                    selector::select_engine(&profile, src)
                })
            } else {
                None
            };
            let resolved = stream::resolve(&server, &item, source.as_ref(), &capabilities, effective_audio, asked.burned, asked.transcode)
                .await
                .map_err(|error| error.to_string())?;
            Ok::<_, String>((item, Rc::new(resolved), source, engine_decision, device, server, false))
        }
    });
    // Where it was, when the place it plays changes.
    let resume_at = stored(request.start_ms);
    let failed_request = request.clone();
    let resolve_failover_req = request.clone();
    let mount_intent = PLAYBACK_INTENT.load(Ordering::SeqCst);
    effect(move || {
        if stream.error().is_some() {
            if let Some(next) = try_failover(
                resolve_failover_req.attempt_id,
                resolve_failover_req.media.id,
                resolve_failover_req.source.as_ref().map(|s| s.id),
                resolve_failover_req.start_ms.unwrap_or(0.0),
                resolve_failover_req.start_paused,
                false,
            ) {
                let base = resolve_failover_req.clone();
                set_timeout(Duration::from_millis(0), move || {
                    if is_playback_intent_current(mount_intent) && is_failover_active_for(base.media.id) {
                        start_failover(&base, next, None, None);
                    }
                });
            }
        }
    });
    view()
        .absolute()
        .inset_0()
        .bg(theme().background)
        .child(dynamic(move || match (stream.get(), stream.error()) {
            (Some((item, resolved, active_source, engine_decision, device, playing_server, is_local_download)), _) => {
                let request = Request { start_ms: resume_at.with(|at| *at), ..request.clone() };
                untracked(move || {
                    playback(
                        item,
                        resolved,
                        active_source,
                        engine_decision,
                        request,
                        device,
                        playing_server,
                        resume_at,
                        is_local_download,
                    )
                    .into_element()
                })
            }
            (_, Some(error)) => {
                let external_target = failed_request.source.as_ref().map(|src| {
                    (
                        server().direct_stream_url(failed_request.media.id, src.id).to_string(),
                        failed_request.media.title.clone(),
                    )
                });
                failure(format!("Could not play it: {error}"), failed_request.clone(), None, external_target).into_element()
            }
            _ => view().flex_1().items_center().justify_center().child(ui::spinner()).into_element(),
        }))
}

/// What shows when it cannot play: why, a way to try again (from where it was), another version
/// where there is a way to choose one (Remux), an external player escape hatch when a stream URL
/// is available, and a way out.
fn failure(
    message: impl IntoReactive<SharedString>,
    retry: Request,
    other_version: Option<Rc<dyn Fn()>>,
    external_target: Option<(String, String)>,
) -> impl IntoElement {
    let launch_error = signal(None::<String>);
    let external_section = external_target.and_then(|(url, title)| {
        external::validate_stream_url(&url)?;
        let players = external::available_on_current();
        if players.is_empty() {
            return None;
        }
        let has_creds = external::url_contains_credentials(&url);
        let unlocked = signal(!has_creds);
        Some(
            view()
                .items_center()
                .gap_2()
                .pt_2()
                .max_w(px(460.0))
                .child(text("Open in external player").text_sm().text_color(theme().muted_foreground))
                .child(dynamic(move || {
                    if !unlocked.get() {
                        return view()
                            .items_center()
                            .gap_2()
                            .child(ui::text_button(
                                ui::Variant::Secondary,
                                ui::Size::Regular,
                                Phosphor::Play,
                                "Unlock external player (shares session token in URL)",
                                move || unlocked.set(true),
                            ))
                            .child(
                                text("The stream URL includes your session token and may be visible to local processes or player history.")
                                    .text_xs()
                                    .text_center()
                                    .text_color(theme().muted_foreground),
                            )
                            .into_element();
                    }
                    let buttons: Vec<AnyElement> = players
                        .iter()
                        .copied()
                        .map(|player| {
                            let url = url.clone();
                            let title = title.clone();
                            ui::text_button(ui::Variant::Secondary, ui::Size::Regular, Phosphor::Play, player.label(), move || {
                                match external::launch_external(player, &url, Some(&title)) {
                                    Ok(()) => launch_error.set(None),
                                    Err(err) => {
                                        log::warn!(
                                            "external player {} launch failed for {}: {err}",
                                            player.label(),
                                            external::redact_url_credentials(&url)
                                        );
                                        launch_error.set(Some(err));
                                    }
                                }
                            })
                            .into_element()
                        })
                        .collect();
                    view().flex_row().flex_wrap().justify_center().gap_2().children(buttons).into_element()
                }))
                .child(when(
                    move || launch_error.with(Option::is_some),
                    move || {
                        text(move || SharedString::from(launch_error.get().unwrap_or_default()))
                            .text_xs()
                            .text_color(theme().muted_foreground)
                    },
                )),
        )
    });
    view()
        .test_id("player-failure")
        .absolute()
        .inset_0()
        .items_center()
        .justify_center()
        .gap_4()
        .p_6()
        .bg(theme().background.opacity(0.8))
        .child(ui::empty(message))
        .child(
            view()
                .flex_row()
                .gap_3()
                .child(ui::text_button(ui::Variant::Primary, ui::Size::Regular, Phosphor::ArrowClockwise, "Retry", move || start_internal(retry.clone())))
                .child(other_version.map(|other| ui::text_button(ui::Variant::Secondary, ui::Size::Regular, Phosphor::FilmStrip, "Other version", move || other())))
                .child(ui::text_button(ui::Variant::Secondary, ui::Size::Regular, Phosphor::X, "Close", stop)),
        )
        .child(external_section)
}

#[allow(clippy::too_many_arguments)]
fn playback(
    item: Media,
    resolved: Rc<ResolvedStream>,
    active_source: Option<MediaSource>,
    engine_decision: Option<EngineDecision>,
    request: Request,
    device: Option<crate::cast::Device>,
    playing_server: std::sync::Arc<crate::server::JellyfinServer>,
    resume_at: Stored<Option<f64>>,
    is_local_download: bool,
) -> impl IntoElement {
    let start_ms = request.start_ms.unwrap_or_else(|| item.resume_ms());
    let live = item.is_live();
    let mount_intent = PLAYBACK_INTENT.load(Ordering::SeqCst);
    let mount_attempt_id = request.attempt_id;
    let is_local_download = is_local_download || resolved.url.starts_with("file://");
    // The Chromecast, when it plays there (the session with it ends with the player).
    let casting = device.clone();
    let cast_engine = stored(device.as_ref().map(|device| Rc::new(crate::cast::CastEngine::connect(device))));
    let video_ref = element_ref();
    let paused = signal(request.start_paused);
    let position = signal(0.0f64);
    let duration = signal(resolved.duration_ms / 1000.0);
    let buffered = signal(0.0f64);
    let buffering = signal(true);
    let controls = signal(true);
    let stats_open = signal(untracked(crate::settings::settings).stats_overlay);
    let toast = signal(request.toast.clone());
    let toast_seq = stored(0u32);
    let show_toast = move |message: String| {
        let seq = toast_seq.with(|seq| {
            *seq = seq.wrapping_add(1);
            *seq
        });
        toast.set(Some(message));
        set_timeout(Duration::from_secs(3), move || {
            if toast_seq.with(|now| *now) == seq {
                toast.set(None);
            }
        });
    };
    if request.toast.is_some() {
        let seq = toast_seq.with(|seq| *seq);
        set_timeout(Duration::from_secs(3), move || {
            if toast_seq.with(|now| *now) == seq {
                toast.set(None);
            }
        });
    }
    // The last time something was done: the controls go after a while without.
    let touched = stored(0u32);
    let cues = signal(String::new());
    let failed = signal(None::<String>);
    let started = signal(false);
    let ended = signal(false);
    let seeking = signal(false);
    // Keep user's explicit playback speed separate from any temporary SyncPlay ±5% rate nudge so
    // manual speed changes / 2× boost never adopt a temporary sync nudge as the permanent rate.
    let user_base_rate = signal(1.0f64);
    let sync_nudge_rate = signal(None::<f64>);
    let rate = computed(move || sync_nudge_rate.get().unwrap_or_else(|| user_base_rate.get()));
    let aspect = signal(AspectMode::Fit);
    // The web's: a phone and a TV have keys for the volume.
    let kept = global::<WebVolume>().get_untracked();
    let volume = signal(kept.level);
    let muted = signal(kept.muted);
    effect(move || {
        let now = WebVolume { level: volume.get(), muted: muted.get() };
        untracked(|| global::<WebVolume>().set(now));
    });
    // The subtitle shown: the one asked for, else failover language/Off preference, else
    // remembered per-series preference (strictly non-burned), else the stream's.
    let initial_subtitle = request.subtitle.unwrap_or_else(|| {
        if request.burned.is_none() {
            let sub_pref = request.preferred_subtitle.clone().or_else(|| {
                let series_id = item.series_id?;
                recalled_series_tracks(series_id)?.sub_lang
            });
            if let Some(sub_pref) = sub_pref {
                return match sub_pref {
                    None => None,
                    Some(lang) => match_non_burned_subtitle_by_language(&resolved.subtitle_tracks, &lang).or(resolved.subtitle),
                };
            }
        }
        resolved.subtitle
    });
    let subtitle = signal(initial_subtitle);
    // Origin-bound user custom HTTP headers (only attached when `resolved.url` matches
    // `custom_headers_origin`). Passed to desktop `mpv` as `[[name, value], ...]`.
    let mpv_headers: Vec<(String, String)> = url::Url::parse(&resolved.url)
        .ok()
        .map(|parsed| {
            let s = untracked(crate::settings::settings);
            crate::sdks::headers_for_origin(&parsed, s.custom_headers_origin.as_deref(), &s.custom_headers)
        })
        .unwrap_or_default();
    // What to play, as `ExoView.load` / `mpv` read it: the stream, where to start, origin-scoped
    // HTTP headers, the external subtitles the server makes, and the tracks of the file in order.
    let source = json!({
        "url": resolved.url,
        "startMs": start_ms,
        "dolbyVision": resolved.dolby_vision,
        "passthrough": !crate::settings::settings().passthrough_off,
        "hls": resolved.is_playlist(),
        "headers": mpv_headers,
        "subtitles": resolved.subtitle_tracks.iter().filter(|track| !track.url.is_empty()).map(|track| json!({
            "index": track.index, "label": track.label, "language": track.language, "url": track.url,
        })).collect::<Vec<_>>(),
        "audioOrder": resolved.audio_tracks.iter().map(|track| track.index).collect::<Vec<_>>(),
        "fileSubtitles": resolved.subtitle_tracks.iter().filter(|track| track.url.is_empty() && !track.burned).map(|track| json!([track.index, track.codec])).collect::<Vec<_>>(),
    });
    // Every subtitle, the ones the server has to draw into the picture too (they take another
    // stream).
    let subtitle_tracks: Vec<(i64, String, bool)> = resolved.subtitle_tracks.iter().map(|track| (track.index, track.label.clone(), track.burned)).collect();
    let subtitles_open = signal(false);
    // The subtitles' sync (seconds, later when positive), for this playback only. mpv shifts its
    // own; for the others (ExoPlayer, the web's `<video>`, which can't) the app reads the WebVTT
    // itself and shows what is due at the film's moment less the delay.
    let delay = signal(0.0f64);
    let mpv_draws = cfg!(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "linux", target_os = "windows")));
    let subtitle_urls: Rc<Vec<(i64, String)>> =
        Rc::new(resolved.subtitle_tracks.iter().filter(|track| !track.url.is_empty()).map(|track| (track.index, track.url.clone())).collect());
    let read_cues = signal(None::<(i64, Rc<Vec<crate::player::cues::Cue>>)>);
    // The text to show: the player's, or with a sync the app's own reading of the file.
    let shown_cues = computed(move || {
        let shift = delay.get();
        if shift != 0.0 {
            let list = read_cues.with(|read| read.as_ref().filter(|(at, _)| Some(*at) == subtitle.get()).map(|(_, list)| list.clone()));
            if let Some(list) = list {
                return crate::player::cues::text_at(&list, (position.get() - shift) * 1000.0);
            }
        }
        cues.get()
    });
    let can_sync = {
        let urls = subtitle_urls.clone();
        move || mpv_draws || subtitle.get().is_some_and(|shown| urls.iter().any(|(index, _)| *index == shown))
    };
    effect({
        let urls = subtitle_urls.clone();
        move || {
            let (shown, shifted) = (subtitle.get(), delay.get() != 0.0);
            let Some(index) = shown.filter(|_| shifted && !mpv_draws) else { return };
            if untracked(|| read_cues.with(|read| read.as_ref().is_some_and(|(at, _)| *at == index))) {
                return;
            }
            let Some(url) = urls.iter().find(|(at, _)| *at == index).map(|(_, url)| url.clone()) else { return };
            spawn(async move {
                match fetch(url.as_str()).await {
                    Ok(response) if response.ok() => {
                        let cues = crate::player::cues::parse(&String::from_utf8_lossy(&response.body));
                        read_cues.set(Some((index, Rc::new(cues))));
                    }
                    // The address without its query, which has the key to the server.
                    Ok(response) => log::warn!("subtitle {} for its sync: HTTP {}", url.split('?').next().unwrap_or_default(), response.status()),
                    Err(error) => log::warn!("subtitle {} for its sync: {error}", url.split('?').next().unwrap_or_default()),
                }
            });
        }
    });
    let audio_open = signal(false);
    let (audio_chosen, subtitle_chosen) = (element_ref(), element_ref());
    let options_open = signal(false);
    let chapters_open = signal(false);
    let shortcuts_open = signal(false);
    let sync_room_open = signal(false);
    let sync_server = playing_server.clone();
    let sync_server_addr = playing_server.address();
    let sync_user_id = playing_server.user_id();
    let sync_apply_guard = stored(RemoteApplyGuard::default());
    let sync_nudge_target = stored(None::<(f64, f64)>);
    let sync_nudge_seq = stored(0u32);
    let eof_smart_server = playing_server.clone();
    let eof_smart_item = item.clone();
    // Non-blocking chapter markers & Jellyfin 10.9+ Trickplay sprite metadata for VOD playback.
    let chapters_item_id = resolved.item_id;
    let chapters_source_id = resolved.source_id;
    let chapters_server = playing_server.clone();
    let chapters_meta = resource(
        move || (!live).then_some((chapters_item_id, chapters_source_id)),
        move |(item_id, source_id), _| {
            let srv = chapters_server.clone();
            async move {
                Ok::<_, String>(
                    srv.item_chapters_and_trickplay(item_id, source_id)
                        .await
                        .unwrap_or_else(|_| (Vec::new(), None)),
                )
            }
        },
    );
    let chapters_list = computed(move || chapters_meta.get().map(|(list, _)| list).unwrap_or_default());
    let trickplay_info = computed(move || chapters_meta.get().and_then(|(_, tp)| tp));
    let trickplay_ctx = (
        playing_server.address(),
        resolved.item_id,
        resolved.source_id,
        playing_server.token().to_owned(),
    );
    let remote_sub_server = playing_server.clone();
    let remote_sub_item_id = resolved.item_id;
    let remote_sub_source_id = resolved.source_id;
    let remote_sub_active_source = active_source.clone();
    let remote_sub_prev_count = active_source
        .as_ref()
        .map(|src| src.media_streams.iter().filter(|s| s.type_ == MediaStreamType::Subtitle).count())
        .unwrap_or_else(|| resolved.subtitle_tracks.len());
    let remote_sub_default_lang = request
        .preferred_subtitle
        .clone()
        .flatten()
        .or_else(|| {
            subtitle
                .get_untracked()
                .and_then(|idx| resolved.subtitle_tracks.iter().find(|t| t.index == idx))
                .and_then(|t| t.language.clone())
        })
        .filter(|lang| {
            let trimmed = lang.trim();
            (2..=3).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_alphabetic())
        })
        .map(|lang| lang.trim().to_ascii_lowercase());
    // The audio tracks, and the one that plays: the player picks one of the file it plays as it is;
    // for another, the server makes another stream, which plays on from where this one was.
    let audio_tracks: Vec<(i64, String, String)> = resolved.audio_tracks.iter().map(|track| (track.index, track.label.clone(), track.codec.clone())).collect();
    let current_audio = signal(resolved.audio);
    let direct = resolved.kind == StreamKind::Direct;
    // This again, from where it is now, with the subtitle and the audio that play now (Remux:
    // another stream of what plays keeps them): for a retry, and what only another stream can do.
    let burned_now = request.burned;
    let resume = {
        let request = request.clone();
        move || {
            let mut next = request.from(position.get_untracked() * 1000.0);
            if burned_now.is_none() {
                next.subtitle = Some(subtitle.get_untracked());
            }
            if let Some(audio) = current_audio.get_untracked() {
                next.audio = Some(audio);
            }
            next
        }
    };
    let again = {
        let resume = resume.clone();
        move |change: &dyn Fn(&mut Request)| {
            let mut next = resume();
            change(&mut next);
            start_internal(next);
        }
    };
    let series_id = item.series_id;
    let audio_langs: Rc<HashMap<i64, Option<String>>> = Rc::new(
        resolved
            .audio_tracks
            .iter()
            .map(|track| (track.index, track.language.clone()))
            .collect(),
    );
    let subtitle_langs: Rc<HashMap<i64, Option<String>>> = Rc::new(
        resolved
            .subtitle_tracks
            .iter()
            .map(|track| (track.index, track.language.clone()))
            .collect(),
    );
    let is_casting = casting.is_some();
    let explicit_audio_lang = stored(request.preferred_audio_lang.clone());
    let explicit_subtitle_pref = stored(request.preferred_subtitle.clone());
    let pick_audio = {
        let again = again.clone();
        let audio_langs = audio_langs.clone();
        move |index: i64, codec: String| {
            audio_open.set(false);
            let lang = audio_langs.get(&index).cloned().flatten();
            if let Some(lang_val) = lang.clone().filter(|l| !l.trim().is_empty()) {
                explicit_audio_lang.with(|slot| *slot = Some(lang_val));
            }
            if let Some(series_id) = series_id {
                remember_series_audio(series_id, lang);
            }
            if !is_casting && direct && Capabilities::detect().player_picks_audio(&codec) {
                current_audio.set(Some(index));
                return;
            }
            again(&|next| next.audio = Some(index));
        }
    };
    // A subtitle: one the player shows, or one the server draws into the picture (another
    // stream; and to leave one of those, another stream again).
    let pick_subtitle = {
        let again = again.clone();
        let subtitle_langs = subtitle_langs.clone();
        move |index: Option<i64>, burned: bool| {
            subtitles_open.set(false);
            match index {
                None => {
                    explicit_subtitle_pref.with(|slot| *slot = Some(None));
                    if let Some(series_id) = series_id {
                        remember_series_subtitle_off(series_id);
                    }
                }
                Some(idx) => {
                    let lang = subtitle_langs.get(&idx).cloned().flatten();
                    if let Some(lang_val) = lang.clone().filter(|l| !l.trim().is_empty()) {
                        explicit_subtitle_pref.with(|slot| *slot = Some(Some(lang_val)));
                    }
                    if let Some(series_id) = series_id {
                        remember_series_subtitle_lang(series_id, lang);
                    }
                }
            }
            match (burned, burned_now) {
                (true, _) => again(&|next| {
                    next.burned = index;
                    next.subtitle = None;
                }),
                (false, Some(_)) => again(&|next| {
                    next.burned = None;
                    next.subtitle = Some(index);
                }),
                (false, None) => subtitle.set(index),
            }
        }
    };
    let subtitle_tracks_sheet = subtitle_tracks.clone();
    let has_audio_choice = audio_tracks.len() > 1;
    let can_search_remote = !live && !is_local_download;
    let has_subtitles = !subtitle_tracks.is_empty() || can_search_remote;
    // Where it was last, outside the player's state: the report as the player goes is made when
    // that state is gone.
    let last_at = Rc::new(std::cell::Cell::new(start_ms));
    let reporter = Rc::new(
        Reporter::new(playing_server, resolved.item_id, resolved.source_id, resolved.play_session_id.clone(), resolved.method.clone())
            .with_parents([item.season_id, item.series_id]),
    );
    // What the server is told, with the audio and the subtitle that play (its "Now playing").
    let report = {
        let reporter = reporter.clone();
        move |stage: Stage| {
            let reporter = reporter.clone();
            let (at, still) = (position.get_untracked() * 1000.0, paused.get_untracked());
            let (audio, shown) = (current_audio.get_untracked(), subtitle.get_untracked());
            spawn(async move { reporter.report(stage, at, still, audio, shown).await });
        }
    };
    // Progress every ten seconds while it plays; stopped when the player goes.
    {
        let report = report.clone();
        poll_while_live(Duration::from_secs(10), move || {
            if !paused.get_untracked() {
                report(Stage::Progress);
            }
        });
    }
    {
        let reporter = reporter.clone();
        let last_at = last_at.clone();
        cleanup(move || {
            let reporter = reporter.clone();
            let at = last_at.get();
            spawn(async move { reporter.report(Stage::Stopped, at, true, None, None).await });
        });
    }
    // The buttons the remote goes to: the play button when the controls show, the corner's button
    // ("Up next", "Skip intro").
    let root = element_ref();
    let play_button = element_ref();
    let corner_button = element_ref();
    let (close_button, audio_button, subtitles_button, options_button) = (element_ref(), element_ref(), element_ref(), element_ref());
    let (back_button, forward_button, seek_stop) = (element_ref(), element_ref(), element_ref());
    // Where a TV's remote is among the controls: the row (0 the top, 1 play, 2 the seek bar) and
    // the place in it; and whether it is on the corner ("Up next", "Skip intro").
    let at = signal((1usize, 1usize));
    let on_corner = signal(false);
    let show_controls = move || {
        let was = controls.get_untracked();
        controls.set(true);
        if !was && crate::ui::tokens::keys_now() {
            at.set((1, 1));
            on_corner.set(false);
            set_timeout(Duration::from_millis(60), move || play_button.focus());
        }
        let this = touched.with(|touched| {
            *touched += 1;
            *touched
        });
        set_timeout(Duration::from_secs(5), move || {
            if touched.with(|touched| *touched) == this
                && !paused.get_untracked()
                && !options_open.get_untracked()
                && !chapters_open.get_untracked()
                && !subtitles_open.get_untracked()
                && !sync_room_open.get_untracked()
            {
                controls.set(false);
                // The remote's (or the keyboard's) focus was in the controls, which are gone: back
                // to the picture, which takes the keys.
                if is_tv() || has_keyboard() {
                    root.focus();
                }
            }
        });
    };
    // Track segment indices already skipped (auto-skipped or manually sought into) so manual seeks
    // into an intro/recap/outro never get immediately undone by auto-skip.
    let auto_skipped: Stored<HashSet<usize>> = stored(HashSet::new());
    let segments_stored: Stored<Vec<Segment>> = stored(resolved.segments.clone());
    // The `<video>` of the web, once it is in the page (`player/web.rs`).
    #[cfg(target_arch = "wasm32")]
    let web_video = stored(None::<Rc<crate::player::web::WebVideo>>);
    // To a place in the stream (ms), on what plays it.
    let raw_seek_to = move |ms: f64| match cast_engine.with(|engine| engine.clone()) {
        Some(engine) => engine.seek(ms),
        #[cfg(target_arch = "wasm32")]
        None => {
            if let Some(video) = web_video.with(|video| video.clone()) {
                video.seek(ms);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        None => video_ref.command("seek", json!({ "ms": ms })),
    };
    let report_sync_ready = {
        let srv = sync_server.clone();
        let addr = sync_server_addr.clone();
        move |position_ms_override: Option<f64>, playlist_override: Option<String>| {
            let Some(room) = sync_room::active_room_untracked(&addr, sync_user_id) else {
                return;
            };
            let pos_ms = position_ms_override.unwrap_or_else(|| position.get_untracked() * 1000.0);
            let is_playing = !paused.get_untracked();
            let playlist_id = playlist_override.or(room.playlist_item_id);
            let srv = srv.clone();
            spawn(async move {
                if let Err(err) = srv.sync_play_ready(pos_ms, is_playing, playlist_id.as_deref()).await {
                    log::debug!("sync_room ready report failed: {err}");
                }
            });
        }
    };
    let broadcast_sync_pause = {
        let srv = sync_server.clone();
        let addr = sync_server_addr.clone();
        move |is_paused: bool| {
            if sync_apply_guard.with(|g| g.is_applying_remote()) {
                return;
            }
            if sync_room::active_room_untracked(&addr, sync_user_id).is_none() {
                return;
            }
            let srv = srv.clone();
            spawn(async move {
                let res = if is_paused {
                    srv.sync_play_pause().await
                } else {
                    srv.sync_play_unpause().await
                };
                if let Err(err) = res {
                    log::debug!("sync_room pause/unpause broadcast failed: {err}");
                }
            });
        }
    };
    let broadcast_sync_seek = {
        let srv = sync_server.clone();
        let addr = sync_server_addr.clone();
        move |ms: f64| {
            if sync_apply_guard.with(|g| g.is_applying_remote()) {
                return;
            }
            if sync_room::active_room_untracked(&addr, sync_user_id).is_none() {
                return;
            }
            let srv = srv.clone();
            spawn(async move {
                if let Err(err) = srv.sync_play_seek(ms).await {
                    log::debug!("sync_room seek broadcast failed: {err}");
                }
            });
        }
    };
    let seek_to = {
        let broadcast_sync_seek = broadcast_sync_seek.clone();
        move |ms: f64| {
            segments_stored.with(|segs| {
                auto_skipped.with(|skipped| mark_segments_containing(segs, ms, skipped));
            });
            raw_seek_to(ms);
            broadcast_sync_seek(ms);
        }
    };
    // Apply incoming WebSocket SyncPlay commands via `projected_target_ms` + `compute_drift_action`.
    {
        let last_sync_seq = stored(sync_room::latest_command_seq_untracked());
        let addr = sync_server_addr.clone();
        let report_sync_ready = report_sync_ready.clone();
        effect(move || {
            let (seq, maybe_cmd) = sync_room::latest_command();
            let already_seen = last_sync_seq.with(|prev| {
                if *prev == seq {
                    true
                } else {
                    *prev = seq;
                    false
                }
            });
            if already_seen {
                return;
            }
            let Some(cmd) = maybe_cmd else { return };
            let addr = addr.clone();
            let report_sync_ready = report_sync_ready.clone();
            untracked(move || {
                let Some(room) = sync_room::active_room_untracked(&addr, sync_user_id) else {
                    return;
                };
                if cmd.group_id() != Some(room.id.as_str()) {
                    return;
                }
                let now = nsh_core::time::unix_ms();
                let base_rate = user_base_rate.get_untracked();
                sync_apply_guard.with(RemoteApplyGuard::enter);
                let clear_nudge = || {
                    if sync_nudge_rate.get_untracked().is_some() {
                        sync_nudge_rate.set(None);
                    }
                    sync_nudge_target.with(|t| *t = None);
                };
                let apply_drift = |raw_target_ms: f64, when_ms: Option<f64>, is_playing: bool| -> Option<f64> {
                    let target_ms = sync_room::projected_target_ms(raw_target_ms, when_ms, now, base_rate, is_playing);
                    let local_ms = position.get_untracked() * 1000.0;
                    match sync_room::compute_drift_action(local_ms, target_ms, base_rate) {
                        DriftAction::InSync => {
                            clear_nudge();
                            None
                        }
                        DriftAction::NudgeRate(nudged) => {
                            sync_nudge_rate.set(Some(nudged));
                            sync_nudge_target.with(|t| *t = Some((target_ms, now)));
                            let token = sync_nudge_seq.with(|s| {
                                *s = s.wrapping_add(1);
                                *s
                            });
                            set_timeout(Duration::from_secs(4), move || {
                                if sync_nudge_seq.with(|s| *s) == token {
                                    sync_nudge_rate.set(None);
                                    sync_nudge_target.with(|t| *t = None);
                                }
                            });
                            None
                        }
                        DriftAction::HardSeek(target) => {
                            clear_nudge();
                            raw_seek_to(target);
                            position.set(target / 1000.0);
                            Some(target)
                        }
                    }
                };
                match cmd {
                    SyncCommand::Play {
                        position_ms,
                        when_ms,
                        ..
                    } => {
                        let sought = position_ms.and_then(|target_ms| apply_drift(target_ms, when_ms, true));
                        if paused.get_untracked() {
                            paused.set(false);
                        }
                        if let Some(pos) = sought {
                            report_sync_ready(Some(pos), None);
                        }
                    }
                    SyncCommand::Pause {
                        position_ms,
                        when_ms,
                        ..
                    } => {
                        clear_nudge();
                        let mut sought = None;
                        if let Some(target_ms) = position_ms {
                            let projected = sync_room::projected_target_ms(target_ms, when_ms, now, base_rate, false);
                            if (projected - position.get_untracked() * 1000.0).abs() > sync_room::DEADBAND_MS {
                                raw_seek_to(projected);
                                position.set(projected / 1000.0);
                                sought = Some(projected);
                            }
                        }
                        if !paused.get_untracked() {
                            paused.set(true);
                        }
                        if let Some(pos) = sought {
                            report_sync_ready(Some(pos), None);
                        }
                    }
                    SyncCommand::Seek {
                        position_ms,
                        when_ms,
                        ..
                    } => {
                        let is_playing = !paused.get_untracked();
                        if let Some(pos) = apply_drift(position_ms, when_ms, is_playing) {
                            report_sync_ready(Some(pos), None);
                        }
                    }
                    SyncCommand::Stop { .. } => {
                        clear_nudge();
                        if !paused.get_untracked() {
                            paused.set(true);
                        }
                    }
                }
                sync_apply_guard.with(RemoteApplyGuard::leave);
            });
        });
    }
    // Respond to SyncPlay `PlayQueue` updates by aligning position if needed and reporting Ready.
    {
        let last_queue_seq = stored(sync_room::latest_queue_seq_untracked());
        let report_sync_ready = report_sync_ready.clone();
        effect(move || {
            let (seq, playlist_item_id, position_ms) = sync_room::latest_queue_event();
            let already_seen = last_queue_seq.with(|prev| {
                if *prev == seq {
                    true
                } else {
                    *prev = seq;
                    false
                }
            });
            if already_seen {
                return;
            }
            let report_sync_ready = report_sync_ready.clone();
            untracked(move || {
                if !started.get_untracked() {
                    return;
                }
                let mut target_override = None;
                if let Some(target_ms) = position_ms
                    && (target_ms - position.get_untracked() * 1000.0).abs() > sync_room::DEADBAND_MS
                {
                    let clamped = target_ms.max(0.0);
                    raw_seek_to(clamped);
                    position.set(clamped / 1000.0);
                    target_override = Some(clamped);
                }
                report_sync_ready(target_override, playlist_item_id);
            });
        });
    }
    // Where it is, for when it goes on elsewhere, and for the report as it stops.
    {
        let last_at = last_at.clone();
        effect(move || {
            let at = position.get() * 1000.0;
            if at > 0.0 {
                last_at.set(at);
                untracked(|| resume_at.with(|resume| *resume = Some(at)));
            }
        });
    }
    let seek_by = {
        let seek_to = seek_to.clone();
        move |seconds: f64| {
            if live {
                return;
            }
            let to = (position.get_untracked() + seconds).clamp(0.0, duration.get_untracked());
            position.set(to);
            seek_to(to * 1000.0);
            show_controls();
        }
    };
    let toggle = {
        let report = report.clone();
        let broadcast_sync_pause = broadcast_sync_pause.clone();
        move || {
            let mut next_paused = false;
            paused.update(|paused| {
                *paused = !*paused;
                next_paused = *paused;
            });
            broadcast_sync_pause(next_paused);
            report(Stage::Progress);
            show_controls();
        }
    };

    // A channel: the ones before and after it, to go to (Remux's zapping).
    let channels = resource(
        move || live.then_some(()),
        |(), _| async {
            let query = crate::server::MediaQuery::builder().types(vec![MediaType::Channel]).limit(500).build();
            server().media(&query).await.map_err(|error| error.to_string())
        },
    );
    let channel_id = item.id;
    let zap = move |step: i64| {
        let Some(list) = untracked(|| channels.get()) else { return };
        let Some(at) = list.iter().position(|channel| channel.id == channel_id) else { return };
        let to = at as i64 + step;
        if to >= 0 && (to as usize) < list.len() {
            play(list[to as usize].clone());
        }
    };
    let can_zap = move |step: i64| {
        channels.get().is_some_and(|list| {
            list.iter().position(|channel| channel.id == channel_id).is_some_and(|at| {
                let to = at as i64 + step;
                to >= 0 && (to as usize) < list.len()
            })
        })
    };

    // The episode after this one, for "Up next" and for the end.
    let next = resource(
        {
            let is_episode = item.media_type == MediaType::Episode;
            move || is_episode.then_some(())
        },
        {
            let item = item.clone();
            move |(), _| {
                let item = item.clone();
                async move { Ok::<_, String>(player_api::next_episode(&server(), &item).await.ok().flatten()) }
            }
        },
    );
    // The segment the position is in, to skip (an intro, a recap, the credits); and whether "Up
    // next" shows: near the end, or from the credits on (the skip of the credits gives way to it).
    let segments = resolved.segments.clone();
    let in_outro = {
        let segments = segments.clone();
        computed(move || {
            let at = position.get() * 1000.0;
            segments.iter().any(|segment| segment.kind == SegmentKind::Outro && at >= segment.start_ms)
        })
    };
    let show_next = computed(move || {
        let near_end = duration.get() > 0.0 && duration.get() - position.get() <= UP_NEXT_SECONDS;
        started.get() && !ended.get() && next.get().flatten().is_some() && (in_outro.get() || near_end)
    });
    let skippable = computed(move || {
        let at = position.get() * 1000.0;
        segments
            .iter()
            .filter(|segment| !(show_next.get() && segment.kind == SegmentKind::Outro))
            .find(|segment| at >= segment.start_ms && at < segment.end_ms - 1000.0)
            .map(|segment| (segment.kind, segment.end_ms))
    });
    let corner = move || show_next.get() || skippable.get().is_some();
    let title = match (&item.media_type, &item.series_name) {
        (MediaType::Episode, Some(show)) => format!("{show} · {}", item.title),
        _ => item.title.clone(),
    };

    let is_episode = item.media_type == MediaType::Episode;
    let item_id_for_state = item.id;
    let attempt_id_for_state = request.attempt_id;
    let resolved_source_id = resolved.source_id;
    let active_source_for_eof = active_source.clone();
    // How it plays, from ExoPlayer's snapshot, the web's `<video>` or the Chromecast's.
    let live_retries = stored(0u32);
    // A channel whose picture stands still (its clock does not move while it plays): when, and
    // where it stood (Remux started it again).
    let still_since = stored(None::<(f64, f64)>);
    let on_state = {
        let resume = resume.clone();
        let request = request.clone();
        let report = report.clone();
        let report_sync_ready = report_sync_ready.clone();
        Rc::new(move |state: &serde_json::Value| {
            let number = |key: &str| state.get(key).and_then(serde_json::Value::as_f64).unwrap_or(0.0);
            let flag = |key: &str| state.get(key).and_then(serde_json::Value::as_bool).unwrap_or(false);
            cues.set(state.get("cues").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned());
            if let Some(error) = state.get("error").and_then(serde_json::Value::as_str).filter(|error| !error.is_empty()) {
                if failed.get_untracked().is_some() {
                    return;
                }
                // A device that says it decodes Dolby audio and then fails on it: asked again,
                // once, with the audio made into something it plays (Remux).
                let dolby = cfg!(target_os = "android")
                    && error.contains("MediaCodecAudioRenderer")
                    && (error.contains("audio/eac3") || error.contains("audio/ac3"));
                if dolby && !crate::capabilities::DOLBY_FAILED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    log::error!("this device fails on Dolby audio, asking for it transcoded: {error}");
                    start_internal(resume());
                    return;
                }
                // A channel that stops is started again (the server ends a stream when its
                // source has a hiccup).
                if live && live_retries.with(|retries| *retries) < LIVE_RETRIES {
                    live_retries.with(|retries| *retries += 1);
                    log::error!("live channel stopped, starting it again: {error}");
                    start_internal(request.clone());
                    return;
                }
                // The file as it is, which the player could not play (a codec, a container, a
                // decoder that gave up): asked again, once, as a stream the server makes of it.
                if direct && !live && !request.transcode {
                    log::error!("the player failed on the file, asking for it transcoded: {error}");
                    start_internal(Request { transcode: true, ..resume() });
                    return;
                }
                if !live
                    && let Some(next) = try_failover(
                        attempt_id_for_state,
                        item_id_for_state,
                        Some(resolved_source_id),
                        position.get_untracked() * 1000.0,
                        paused.get_untracked(),
                        false,
                    )
                {
                    log::warn!("playback error ({error}); failing over to {} ({}/{})", next.source.name, next.attempt, next.max_attempts);
                    let pref_audio = explicit_audio_lang.with(|l| l.clone());
                    let pref_sub = explicit_subtitle_pref.with(|s| s.clone());
                    start_failover(&request, next, pref_audio, pref_sub);
                    return;
                }
                failed.set(Some(error.to_owned()));
                return;
            }
            if !flag("ready") && !flag("buffering") && !flag("ended") {
                return;
            }
            // Not while the thumb is held: the player is still where it was.
            if !seeking.get_untracked() {
                position.set(number("position") / 1000.0);
            }
            if number("duration") > 0.0 {
                duration.set(number("duration") / 1000.0);
            }
            if state.get("buffered").is_some() {
                buffered.set(buffered_seconds_from_snapshot(state));
            }
            buffering.set(flag("buffering"));
            // A channel that stands still for a while is started again, as one that fails.
            if live && started.get_untracked() && !paused.get_untracked() {
                let (at, now) = (number("position"), nsh_core::time::unix_ms());
                let moved = still_since.with(|still| match *still {
                    Some((was, _)) if (was - at).abs() < 1.0 => false,
                    _ => true,
                });
                if moved {
                    still_since.with(|still| *still = Some((at, now)));
                } else if still_since.with(|still| still.is_some_and(|(_, since)| now - since > LIVE_STILL_MS)) {
                    still_since.with(|still| *still = None);
                    if live_retries.with(|retries| *retries) < LIVE_RETRIES {
                        live_retries.with(|retries| *retries += 1);
                        log::error!("live channel stands still, starting it again");
                        start_internal(request.clone());
                        return;
                    }
                }
            }
            if flag("ready") && !started.get_untracked() {
                started.set(true);
                live_retries.with(|retries| *retries = 0);
                report(Stage::Start);
                report_sync_ready(None, None);
                show_controls();
            }
            // Restore `user_base_rate` as soon as a temporary SyncPlay rate nudge converges back
            // inside the ±DEADBAND_MS deadband.
            if sync_nudge_rate.get_untracked().is_some()
                && let Some((ref_target_ms, ref_now_ms)) = sync_nudge_target.with(|t| *t)
            {
                let base_rate = user_base_rate.get_untracked();
                let projected = sync_room::projected_target_ms(
                    ref_target_ms,
                    Some(ref_now_ms),
                    nsh_core::time::unix_ms(),
                    base_rate,
                    !paused.get_untracked(),
                );
                if (projected - position.get_untracked() * 1000.0).abs() <= sync_room::DEADBAND_MS {
                    sync_nudge_rate.set(None);
                    sync_nudge_target.with(|t| *t = None);
                }
            }
            // Auto-skip configured segments once per playback, never racing Up Next on episode outros.
            if !live && started.get_untracked() && !seeking.get_untracked() && !ended.get_untracked() {
                let at_ms = position.get_untracked() * 1000.0;
                let current_settings = untracked(crate::settings::settings);
                let next_episode_state = untracked(|| next.get()).map(|ep| ep.is_some());
                let found = segments_stored.with(|segs| {
                    auto_skipped.with(|skipped| {
                        find_auto_skip_segment(segs, at_ms, &current_settings, skipped, is_episode, next_episode_state)
                    })
                });
                if let Some((idx, kind, end_ms)) = found {
                    auto_skipped.with(|set| {
                        set.insert(idx);
                    });
                    raw_seek_to(end_ms);
                    position.set(end_ms / 1000.0);
                    show_toast(skipped_toast_label(kind).to_owned());
                }
            }
            if flag("ended") && !ended.get_untracked() {
                ended.set(true);
                // A channel does not end: its stream did, and it is started again.
                if live {
                    start_internal(request.clone());
                    return;
                }
                if let (Some(series_id), Some(source)) = (series_id, active_source_for_eof.as_ref()) {
                    failover::remember_binge_signature(series_id, source);
                }
                crate::downloads::cleanup_watched_download(item_id_for_state, sync_user_id);
                if is_episode {
                    let srv = eof_smart_server.clone();
                    let finished = eof_smart_item.clone();
                    crate::account::spawn_for_app(async move {
                        crate::downloads::trigger_smart_downloads(srv, finished).await;
                    });
                }
                // The next episode of a show, else the player closes. Never fail over on EOF.
                match untracked(|| next.get()).flatten() {
                    Some(episode) => play(episode),
                    None => stop(),
                }
            }
        })
    };
    // The web: its `<video>` goes into the view drawn for it once the page has that view, and is
    // read four times a second as ExoPlayer's snapshot is.
    #[cfg(target_arch = "wasm32")]
    if cast_engine.with(|engine| engine.is_none()) {
        let (url, hls, tracks, shown, web_start_paused) = (
            resolved.url.clone(),
            resolved.is_playlist_for_browser(live),
            resolved.subtitle_tracks.clone(),
            subtitle.get_untracked(),
            request.start_paused,
        );
        let on_state = on_state.clone();
        let closing: Rc<std::cell::RefCell<Option<Rc<crate::player::web::WebVideo>>>> = Rc::default();
        let closing_at_end = closing.clone();
        let polled = closing.clone();
        // Not for a player that went before the page had its view (it started again at once):
        // its `<video>` would play on unseen.
        let owner = Owner::current();
        set_timeout(Duration::from_millis(50), move || {
            if !owner.is_live() {
                return;
            }
            let Some(video) = crate::player::web::WebVideo::attach() else {
                log::error!("the player's view is not in the page");
                return;
            };
            video.load(url.clone(), hls, start_ms, &tracks, shown, web_start_paused);
            video.set_aspect_mode(aspect.get_untracked());
            let video = Rc::new(video);
            video.on_cues(move |text| cues.set(text));
            *closing.borrow_mut() = Some(video.clone());
            web_video.with(|slot| *slot = Some(video));
        });
        // The `<video>` from the slot the cleanup empties, not from the player's state.
        poll_while_live(Duration::from_millis(250), move || {
            let Some(video) = polled.borrow().clone() else { return };
            let now = video.snapshot();
            // The browser wants a press to start (an iPhone): it waits paused, with its controls.
            if now.blocked && !paused.get_untracked() {
                paused.set(true);
                buffering.set(false);
                controls.set(true);
                return;
            }
            on_state(&json!({
                "position": now.position_ms,
                "buffered": now.buffered_ms,
                "duration": now.duration_ms,
                "ready": now.ready,
                "buffering": !now.ready && !now.ended && !now.paused && now.error.is_none(),
                "ended": now.ended,
                "cues": now.cues,
                "error": now.error.unwrap_or_default(),
            }));
        });
        let web = move || web_video.with(|slot| slot.clone());
        effect(move || {
            let still = paused.get();
            untracked(|| web().map(|video| video.set_paused(still)));
        });
        effect(move || {
            let shown = subtitle.get();
            untracked(|| web().map(|video| video.set_subtitle(shown)));
        });
        effect(move || {
            let speed = rate.get();
            untracked(|| web().map(|video| video.set_rate(speed)));
        });
        effect(move || {
            let mode = aspect.get();
            untracked(|| web().map(|video| video.set_aspect_mode(mode)));
        });
        effect(move || {
            let (level, silent) = (volume.get(), muted.get());
            untracked(|| {
                web().map(|video| {
                    video.set_volume(level);
                    video.set_muted(silent);
                })
            });
        });
        // The `<video>` goes with the player. Kept outside the player's state for this: that is
        // gone by the time the cleanup runs.
        cleanup(move || {
            if let Some(video) = closing_at_end.borrow_mut().take() {
                video.close();
            }
        });
    }
    if let Some(engine) = cast_engine.with(|engine| engine.clone()) {
        // The stream to the Chromecast, which fetches it itself; the subtitles it shows are the
        // server's WebVTT ones.
        let subtitles = resolved.subtitle_tracks.iter().filter(|track| !track.url.is_empty()).map(|track| crate::cast::Subtitle {
            index: track.index,
            label: track.label.clone(),
            language: track.language.clone(),
            url: track.url.clone(),
        }).collect();
        engine.load(resolved.url.clone(), resolved.is_playlist(), start_ms, subtitles, subtitle.get_untracked(), !request.start_paused);
        let poll = engine.clone();
        let on_state = on_state.clone();
        let cast_pause_synced = std::cell::Cell::new(!request.start_paused);
        poll_while_live(Duration::from_millis(500), move || {
            let now = poll.snapshot();
            let ready = now.playing || (now.duration_ms > 0.0 && !now.ended);
            if now.playing && paused.get_untracked() && !cast_pause_synced.get() {
                cast_pause_synced.set(true);
                poll.set_paused(true);
            }
            on_state(&json!({
                "position": now.position_ms,
                "duration": now.duration_ms,
                "ready": ready,
                "buffering": !ready && !now.ended && now.error.is_none(),
                "ended": now.ended,
                "error": now.error.unwrap_or_default(),
            }));
        });
        let (pause_engine, subtitle_engine, rate_engine) = (engine.clone(), engine.clone(), engine);
        effect(move || {
            let still = paused.get();
            untracked(|| pause_engine.set_paused(still));
        });
        effect(move || {
            let shown = subtitle.get();
            untracked(|| subtitle_engine.set_subtitle(shown));
        });
        effect(move || {
            let speed = rate.get();
            untracked(|| rate_engine.set_rate(speed));
        });
    }

    // A keyboard's own keys (Remux's), on the web and a desktop; hardware remote media keys
    // (`map_media_key`), arrows and OK work on every device.
    let seek_step = move || untracked(crate::settings::settings).seek_step_secs.max(1) as f64;
    let quick_boost_prev = stored(None::<f64>);
    let set_manual_rate = move |new_rate: f64| {
        quick_boost_prev.with(|prev| *prev = None);
        sync_nudge_rate.set(None);
        sync_nudge_target.with(|t| *t = None);
        user_base_rate.set(new_rate);
    };
    let toggle_boost = move || {
        if live {
            return;
        }
        let next_rate = quick_boost_prev.with(|prev| toggle_quick_boost(user_base_rate.get_untracked(), prev));
        sync_nudge_rate.set(None);
        sync_nudge_target.with(|t| *t = None);
        user_base_rate.set(next_rate);
        show_toast(format!("Speed: {}", format_speed_label(next_rate)));
        show_controls();
    };
    let adjust_speed = move |delta: i32| {
        if live {
            return;
        }
        let next_rate = step_speed(user_base_rate.get_untracked(), delta);
        set_manual_rate(next_rate);
        show_toast(format!("Speed: {}", format_speed_label(next_rate)));
        show_controls();
    };
    let double_tap = stored(DoubleTapSeek::new());
    let tap_seq = stored(0u32);
    let toggle_controls_tap = move || {
        if has_keyboard() && !is_tv() {
            root.focus();
        }
        if controls.get_untracked() && !is_tv() && !paused.get_untracked() {
            controls.set(false);
        } else {
            show_controls();
        }
    };
    let on_surface_tap = {
        let seek_to = seek_to.clone();
        move |zone: TapZone| {
            if has_keyboard() && !is_tv() {
                root.focus();
            }
            if live || zone == TapZone::Center {
                double_tap.with(DoubleTapSeek::reset);
                tap_seq.with(|seq| *seq = seq.wrapping_add(1));
                toggle_controls_tap();
                return;
            }
            let now = nsh_core::time::unix_ms();
            let triggered = double_tap.with(|dt| dt.on_tap(zone, now));
            let seq = tap_seq.with(|seq| {
                *seq = seq.wrapping_add(1);
                *seq
            });
            if let Some(steps) = triggered {
                let step_secs = seek_step();
                let dir = if steps < 0 { -1.0 } else { 1.0 };
                let to = (position.get_untracked() + dir * step_secs).clamp(0.0, duration.get_untracked());
                position.set(to);
                seek_to(to * 1000.0);
                let total_secs = steps * (step_secs as i32);
                show_toast(format!("{total_secs:+}s"));
            } else {
                // Use the exact same deadline as `DoubleTapSeek::WINDOW_MS` so a second tap can never
                // both toggle controls AND trigger a seek.
                set_timeout(Duration::from_millis(DoubleTapSeek::WINDOW_MS as u64), move || {
                    if tap_seq.with(|cur| *cur) == seq {
                        toggle_controls_tap();
                    }
                });
            }
        }
    };
    let next_for_key = next;
    let subtitle_cycle = subtitle_tracks.iter().filter(|(_, _, burned)| !burned).map(|(index, _, _)| *index).collect::<Vec<_>>();
    let handle_media_action = {
        let toggle = toggle.clone();
        let report = report.clone();
        let broadcast_sync_pause = broadcast_sync_pause.clone();
        let seek_to = seek_to.clone();
        let seek_by = seek_by.clone();
        let subtitle_cycle = subtitle_cycle.clone();
        move |action: MediaKeyAction| {
            match action {
                MediaKeyAction::TogglePlay => toggle(),
                MediaKeyAction::Play => {
                    if paused.get_untracked() {
                        paused.set(false);
                        broadcast_sync_pause(false);
                        report(Stage::Progress);
                    }
                    show_controls();
                }
                MediaKeyAction::Pause => {
                    if !paused.get_untracked() {
                        paused.set(true);
                        broadcast_sync_pause(true);
                        report(Stage::Progress);
                    }
                    show_controls();
                }
                MediaKeyAction::SeekBack => seek_by(-seek_step()),
                MediaKeyAction::SeekForward => seek_by(seek_step()),
                MediaKeyAction::Stop => stop(),
                MediaKeyAction::ChannelUp => {
                    zap(1);
                    show_controls();
                }
                MediaKeyAction::ChannelDown => {
                    zap(-1);
                    show_controls();
                }
                MediaKeyAction::ToggleSubtitles => {
                    let now = subtitle.get_untracked();
                    let at = now.and_then(|index| subtitle_cycle.iter().position(|other| *other == index));
                    let then = match at {
                        None => subtitle_cycle.first().copied(),
                        Some(at) => subtitle_cycle.get(at + 1).copied(),
                    };
                    subtitle.set(then);
                    show_controls();
                }
                MediaKeyAction::ToggleStats => {
                    stats_open.update(|open| *open = !*open);
                    show_controls();
                }
                MediaKeyAction::CycleAspect => {
                    let next = aspect.get_untracked().next();
                    aspect.set(next);
                    show_toast(format!("Aspect: {}", next.label()));
                    show_controls();
                }
                MediaKeyAction::SkipSegment => {
                    if let Some((kind, end)) = skippable.get_untracked() {
                        seek_to(end);
                        position.set(end / 1000.0);
                        on_corner.set(false);
                        show_toast(skipped_toast_label(kind).to_owned());
                    }
                }
                MediaKeyAction::PrevChapter => {
                    let list = chapters_list.get_untracked();
                    if let Some(target_ms) = chapters::prev_chapter_ms(&list, position.get_untracked() * 1000.0) {
                        let clamped_ms = clamp_chapter_seek_ms(target_ms, duration.get_untracked());
                        position.set(clamped_ms / 1000.0);
                        seek_to(clamped_ms);
                        if let Some((_, ch)) = chapters::current_chapter(&list, target_ms) {
                            show_toast(format!("Chapter: {}", ch.name));
                        }
                        show_controls();
                    }
                }
                MediaKeyAction::NextChapter => {
                    let list = chapters_list.get_untracked();
                    if let Some(target_ms) = chapters::next_chapter_ms(&list, position.get_untracked() * 1000.0) {
                        let clamped_ms = clamp_chapter_seek_ms(target_ms, duration.get_untracked());
                        position.set(clamped_ms / 1000.0);
                        seek_to(clamped_ms);
                        if let Some((_, ch)) = chapters::current_chapter(&list, target_ms) {
                            show_toast(format!("Chapter: {}", ch.name));
                        }
                        show_controls();
                    }
                }
                MediaKeyAction::ShowShortcuts => {
                    shortcuts_open.update(|open| *open = !*open);
                }
            }
        }
    };
    let web_key = {
        let toggle = toggle.clone();
        let seek_to = seek_to.clone();
        let seek_by = seek_by.clone();
        move |key: &str| -> bool {
            match key {
                " " | "k" | "K" => toggle(),
                "j" | "J" => seek_by(-seek_step()),
                "l" | "L" => seek_by(seek_step()),
                "m" | "M" => muted.update(|muted| *muted = !*muted),
                ">" => {
                    adjust_speed(1);
                    return true;
                }
                "<" => {
                    adjust_speed(-1);
                    return true;
                }
                "n" | "N" => {
                    if let Some(episode) = untracked(|| next_for_key.get()).flatten() {
                        play(episode);
                    }
                }
                // Escape closes the player, as in Remux (the key handler takes Escape before the
                // app's back would).
                "Escape" => {
                    stop();
                    return true;
                }
                "f" | "F" => {
                    toggle_fullscreen();
                    // The window changes its size, and the player its focus: the keys come back
                    // to it.
                    set_timeout(Duration::from_millis(500), move || root.focus());
                }
                digit if !live && digit.len() == 1 && digit.chars().all(|c| c.is_ascii_digit()) => {
                    let tenth: f64 = digit.parse().unwrap_or(0.0);
                    let to = duration.get_untracked() * tenth / 10.0;
                    position.set(to);
                    seek_to(to * 1000.0);
                }
                _ => return false,
            }
            show_controls();
            true
        }
    };

    // Drain internal Linux gamepad media actions without injecting XTest letters into other apps.
    #[cfg(target_os = "linux")]
    {
        let dispatch_gamepad = handle_media_action.clone();
        poll_while_live(Duration::from_millis(60), move || {
            for action in drain_gamepad_actions() {
                if live
                    && matches!(
                        action,
                        MediaKeyAction::SeekBack
                            | MediaKeyAction::SeekForward
                            | MediaKeyAction::SkipSegment
                            | MediaKeyAction::PrevChapter
                            | MediaKeyAction::NextChapter
                    )
                {
                    continue;
                }
                dispatch_gamepad(action);
            }
        });
    }

    // The keys (a remote's, a keyboard's) come to the player, not to the page under it.
    set_timeout(Duration::from_millis(100), move || root.focus());
    view()
        .element_ref(&root)
        // For the tests: a press on the picture.
        .test_id("player")
        .flex_1()
        .bg(theme().background)
        .focusable(true)
        // The arrows and OK, on every device (a remote's, a keyboard's): with the controls hidden
        // OK plays and pauses, left and right go 10 seconds (a channel: to the one before or
        // after), up and down show the controls or go to the corner. With the controls showing
        // the keys go between them (Remux's rows). Other keys are a keyboard's (`web_key`).
        .apply({
            let toggle = toggle.clone();
            let seek_to = seek_to.clone();
            let seek_by = seek_by.clone();
            let request = request.clone();
            let web_key = web_key.clone();
            let handle_media_action = handle_media_action.clone();
            move |v| {
                // The rows of the controls, for the remote: what is in each, and what OK does there.
                type Action = Rc<dyn Fn()>;
                let mut top: Vec<(ElementRef, Action)> = vec![(close_button, Rc::new(stop))];
                if has_audio_choice {
                    top.push((audio_button, Rc::new(move || {
                        crate::tv_focus::pressed(audio_button);
                        audio_open.set(true);
                    })));
                }
                if has_subtitles {
                    top.push((subtitles_button, Rc::new(move || {
                        crate::tv_focus::pressed(subtitles_button);
                        subtitles_open.set(true);
                    })));
                }
                top.push((options_button, Rc::new(move || {
                    crate::tv_focus::pressed(options_button);
                    options_open.set(true);
                })));
                let seek_by_back = seek_by.clone();
                let seek_by_fwd = seek_by.clone();
                let middle: Vec<(ElementRef, Action)> = vec![
                    (back_button, Rc::new(move || if live { zap(-1) } else { seek_by_back(-seek_step()) })),
                    (play_button, Rc::new({
                        let toggle = toggle.clone();
                        move || toggle()
                    })),
                    (forward_button, Rc::new(move || if live { zap(1) } else { seek_by_fwd(seek_step()) })),
                ];
                let rows = Rc::new([top, middle]);
                let corner_press = {
                    let request = request.clone();
                    let seek_to = seek_to.clone();
                    let _ = request;
                    move || {
                        if show_next.get_untracked() {
                            if let Some(episode) = untracked(|| next.get()).flatten() {
                                play(episode);
                            }
                        } else if let Some((_, end)) = skippable.get_untracked() {
                            seek_to(end);
                            position.set(end / 1000.0);
                            on_corner.set(false);
                            root.focus();
                        }
                    }
                };
                let focus_at = {
                    let rows = rows.clone();
                    move |(row, col): (usize, usize)| {
                        at.set((row, col));
                        match row {
                            2 => seek_stop.focus(),
                            row => {
                                if let Some((target, _)) = rows[row].get(col) {
                                    target.focus();
                                }
                            }
                        }
                    }
                };
                v.capture_keys(crate::tv_focus::capture(&["left", "right", "up", "down", "enter", "escape"]))
                .on_key_down(move |event: &KeyEvent| {
                    let key = event.key.as_ref();
                    // Escape closes the shortcuts overlay if open, else closes the player.
                    if key == "Escape" {
                        if shortcuts_open.get_untracked() {
                            shortcuts_open.set(false);
                        } else {
                            stop();
                        }
                        return;
                    }
                    // Hardware remote media keys & cross-platform playback shortcuts work in any state.
                    if let Some(action) = map_media_key(key, live) {
                        handle_media_action(action);
                        return;
                    }
                    // Shift+Right toggles quick 2× playback boost on VOD.
                    if !live && key == "ArrowRight" && event.modifiers.shift {
                        toggle_boost();
                        return;
                    }
                    // On the corner: OK is its own; any other key leaves it.
                    if on_corner.get_untracked() {
                        on_corner.set(false);
                        if key == "Enter" {
                            corner_press();
                            return;
                        }
                        root.focus();
                        if !matches!(key, "ArrowUp" | "ArrowDown") {
                            return;
                        }
                    }
                    if !controls.get_untracked() {
                        match key {
                            "ArrowLeft" if live => zap(-1),
                            "ArrowRight" if live => zap(1),
                            "ArrowLeft" => seek_by(-seek_step()),
                            "ArrowRight" => seek_by(seek_step()),
                            "Enter" => toggle(),
                            "ArrowUp" | "ArrowDown" if corner() => {
                                on_corner.set(true);
                                corner_button.focus();
                            }
                            "ArrowUp" | "ArrowDown" => show_controls(),
                            // A keyboard's own keys (space, k, m, f, the digits).
                            key => {
                                if !(has_keyboard() && web_key(key)) {
                                    show_controls();
                                }
                            }
                        }
                        return;
                    }
                    // The controls show: the remote goes between them (Remux's rows).
                    show_controls();
                    let (row, col) = at.get_untracked();
                    let last_row = if live { 1 } else { 2 };
                    match key {
                        "ArrowUp" if row > 0 => {
                            let col = if row == 2 { 1 } else { col.min(rows[row - 1].len().saturating_sub(1)) };
                            focus_at((row - 1, if row == 1 { rows[0].len() - 1 } else { col }));
                        }
                        "ArrowDown" if row < last_row => focus_at((row + 1, if row == 0 { 1 } else { 0 })),
                        "ArrowDown" if corner() => {
                            on_corner.set(true);
                            corner_button.focus();
                        }
                        "ArrowLeft" if row == 2 => seek_by(-seek_step()),
                        "ArrowRight" if row == 2 => seek_by(seek_step()),
                        "ArrowLeft" if col > 0 => focus_at((row, col - 1)),
                        "ArrowRight" if col + 1 < rows[row].len() => focus_at((row, col + 1)),
                        "Enter" if row < 2 => {
                            if let Some((_, action)) = rows[row].get(col) {
                                action();
                            }
                        }
                        "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown" | "Enter" => {}
                        key => {
                            if has_keyboard() {
                                web_key(key);
                            }
                        }
                    }
                })
            }
        })
        // On a TV a tap shows/hides controls; on non-TV the 3-zone surface overlay handles both
        // single-tap toggle and Left/Right double-tap seek.
        .when(is_tv(), move |v| v.on_press(toggle_controls_tap))
        .child(match casting.clone() {
            Some(device) => cast_screen(&item, device).into_element(),
            #[cfg(target_arch = "wasm32")]
            None => view().test_id(crate::player::web::HOST).absolute().inset_0().into_element(),
            #[cfg(not(target_arch = "wasm32"))]
            // ExoPlayer on Android, mpv on macOS, Linux, and Windows (`player/exo.rs`,
            // `player/mpv_mac.rs`, `player/mpv_linux.rs`, `player/mpv_win.rs`).
            None => native(if cfg!(any(target_os = "macos", target_os = "linux", target_os = "windows")) { "remux.mpv" } else { "remux.exo" })
                .element_ref(&video_ref)
                .absolute()
                .inset_0()
                .prop("source", source.clone())
                .prop("paused", move || json!(paused.get()))
                .prop("subtitle", move || json!(subtitle.get().unwrap_or(-1)))
                .prop("audio", move || json!(current_audio.get().unwrap_or(-1)))
                .prop("rate", move || json!(rate.get()))
                .prop("aspectMode", move || json!(aspect.get().prop_value()))
                .prop("matchFrameRate", move || json!(crate::settings::settings().match_frame_rate))
                // mpv's (a Mac): a phone and a TV have keys for the volume.
                .prop("volume", move || json!(volume.get()))
                .prop("muted", move || json!(muted.get()))
                // mpv's (a Mac, Linux): the subtitles' look, as its options; ExoPlayer's the app draws.
                .prop("subtitleDelay", move || json!(delay.get()))
                .prop("subtitleStyle", move || json!(crate::player::subtitle_style::mpv_options(crate::settings::settings().subtitles)))
                .on_native_event({
                    let on_state = on_state.clone();
                    move |event: &NativeEvent| {
                        if &*event.name == "state" {
                            on_state(&event.data);
                        }
                    }
                })
                .into_element(),
        })
        // Non-TV 3-zone tap overlay (Left 35% / Center 30% / Right 35%) for single-tap controls
        // toggle and double-tap ±seek_step_secs seeking.
        .child((!is_tv()).then(move || {
            let tap_left = on_surface_tap.clone();
            let tap_center = on_surface_tap.clone();
            let tap_right = on_surface_tap;
            view()
                .absolute()
                .inset_0()
                .flex_row()
                .child(
                    view()
                        .w(Length::from(nsh_core::geometry::Percentage(0.35)))
                        .h_full()
                        .on_press(move || tap_left(TapZone::Left)),
                )
                .child(
                    view()
                        .w(Length::from(nsh_core::geometry::Percentage(0.30)))
                        .h_full()
                        .on_press(move || tap_center(TapZone::Center)),
                )
                .child(
                    view()
                        .w(Length::from(nsh_core::geometry::Percentage(0.35)))
                        .h_full()
                        .on_press(move || tap_right(TapZone::Right)),
                )
        }))
        // The subtitle the player read, over the bottom of the picture, in the settings' look.
        .child(when(
            move || !shown_cues.with(String::is_empty),
            move || {
                let style = || crate::settings::settings().subtitles;
                view()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(move || px(if controls.get() { 160.0 } else { crate::components::subtitle_bottom(style()) }))
                    .items_center()
                    .px_8()
                    .child(dynamic(move || crate::components::subtitle_text(move || shown_cues.get(), style())))
            },
        ))
        .child(when(move || buffering.get() && failed.get().is_none(), || view().absolute().inset_0().items_center().justify_center().child(ui::spinner())))
        // Compact "Stats for Nerds" HUD when enabled.
        .child(when(
            move || stats_open.get(),
            {
                let resolved = resolved.clone();
                let is_casting = casting.is_some();
                move || stats_hud(resolved.clone(), engine_decision, is_casting, position, buffered)
            },
        ))
        // Unobtrusive toast banner for failover / auto-skip feedback.
        .child(when(
            move || toast.with(Option::is_some),
            move || {
                view()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .pt_safe_area_plus(px(76.0))
                    .items_center()
                    .child(
                        view()
                            .px_4()
                            .py_2()
                            .rounded_full()
                            .bg(glass())
                            .border_1()
                            .border_color(theme().border)
                            .child(
                                text(move || SharedString::from(toast.get().unwrap_or_default()))
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme().foreground),
                            ),
                    )
            },
        ))
        // The controls: the title and a way out above, playing and the time below.
        .child(when(
            move || controls.get(),
            {
                let controls_title = title.clone();
                let trickplay_ctx = trickplay_ctx.clone();
                let controls_seek_to = seek_to.clone();
                let controls_seek_by = seek_by.clone();
                let controls_sync_addr = sync_server_addr.clone();
                move || {
                    let title = controls_title.clone();
                    let toggle = toggle.clone();
                    let trickplay_ctx = trickplay_ctx.clone();
                    let seek_to = controls_seek_to.clone();
                    let seek_by_back = controls_seek_by.clone();
                    let seek_by_fwd = controls_seek_by.clone();
                    let pill_sync_addr = controls_sync_addr.clone();
                view()
                    .absolute()
                    .inset_0()
                    .justify_between()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .pt_safe_area_plus(px(12.0))
                            .px_4()
                            .pb_8()
                            .bg_linear_to_b()
                            .gradient_from(scrim())
                            .gradient_to(theme().background.opacity(0.0))
                            .child(round_button(Phosphor::CaretLeft, "Close", stop).element_ref(&close_button))
                            .child(text(title).flex_1().text_lg().font_weight(FontWeight::SEMIBOLD).number_of_lines(1).text_color(theme().foreground))
                            // Watch Together active room pill when synced with a room.
                            .child(dynamic(move || {
                                let Some(room) = sync_room::active_room(&pill_sync_addr, sync_user_id) else {
                                    return view().into_element();
                                };
                                let label = format!("Synced · {}", room.name);
                                button()
                                    .h(px(36.0))
                                    .px_3()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .rounded_full()
                                    .bg(glass())
                                    .border_1()
                                    .border_color(theme().border)
                                    .text_color(theme().foreground)
                                    .accessibility_label(label.clone())
                                    .on_press(move || sync_room_open.set(true))
                                    .child(labeled_icon(Phosphor::Users, "").size(px(15.0)).text_color(positive()))
                                    .child(text(label).text_xs().font_weight(FontWeight::SEMIBOLD).number_of_lines(1))
                                    .into_element()
                            }))
                            // The web: the volume and full screen (a phone and a TV have keys and a
                            // screen of their own).
                            .child(has_keyboard().then(|| volume_control(volume, muted)))
                            .child(has_audio_choice.then(|| round_button(Phosphor::SpeakerHigh, "Audio", move || {
                                crate::tv_focus::pressed(audio_button);
                                audio_open.set(true);
                            }).element_ref(&audio_button)))
                            .child(has_subtitles.then(|| round_button(Phosphor::Subtitles, "Subtitles", move || {
                                crate::tv_focus::pressed(subtitles_button);
                                subtitles_open.set(true);
                            }).element_ref(&subtitles_button)))
                            // Quick 2× speed boost pill for one-tap jump to 2× and back.
                            .child((!live).then(move || {
                                let boosted = move || (user_base_rate.get() - 2.0).abs() < 0.01;
                                button()
                                    .h(px(40.0))
                                    .px_3()
                                    .rounded_full()
                                    .items_center()
                                    .justify_center()
                                    .bg(move || if boosted() { theme().primary } else { scrim() })
                                    .text_color(move || if boosted() { theme().primary_foreground } else { theme().foreground })
                                    .accessibility_label("Toggle 2× speed")
                                    .transition_transform()
                                    .duration(motion::FAST)
                                    .active(|s| s.scale(motion::ICON_PRESS_SCALE))
                                    .focus_visible(|s| s.bg(theme().primary).text_color(theme().primary_foreground))
                                    .on_press(toggle_boost)
                                    .child(text("2×").text_sm().font_weight(FontWeight::BOLD))
                            }))
                            // Casting, from a phone, where there is a Chromecast to cast to.
                            .child(when(
                                crate::components::can_cast,
                                move || round_button(move || if crate::cast::active().is_some() { Phosphor::ScreencastFill.src() } else { Phosphor::Screencast.src() }, "Cast", crate::components::open_cast_sheet),
                            ))
                            .child(round_button(Phosphor::DotsThree, "Speed and version", move || {
                                crate::tv_focus::pressed(options_button);
                                options_open.set(true);
                            }).element_ref(&options_button))
                            .child(has_keyboard().then(|| {
                                round_button(Phosphor::CornersOut, "Full screen", move || {
                                    toggle_fullscreen();
                                    set_timeout(Duration::from_millis(500), move || root.focus());
                                })
                            })),
                    )
                    .child(
                        view()
                            .flex_row()
                            .justify_center()
                            .items_center()
                            .gap_8()
                            // A channel goes to the one before and after it; anything else 10 seconds.
                            .child(if live {
                                round_button(Phosphor::SkipBackFill, "Previous channel", move || zap(-1))
                                    .element_ref(&back_button)
                                    .style_when(move || !can_zap(-1), |s| s.opacity(0.4))
                                    .into_element()
                            } else {
                                round_button(Phosphor::ArrowCounterClockwise, "Back", move || seek_by_back(-seek_step())).element_ref(&back_button).into_element()
                            })
                            .child(
                                round_button(
                                    // The glyph follows the state: play while paused, pause while playing.
                                    move || if paused.get() { Phosphor::PlayFill.src() } else { Phosphor::PauseFill.src() },
                                    "Play or pause",
                                    toggle,
                                )
                                .element_ref(&play_button),
                            )
                            .child(if live {
                                round_button(Phosphor::SkipForwardFill, "Next channel", move || zap(1))
                                    .element_ref(&forward_button)
                                    .style_when(move || !can_zap(1), |s| s.opacity(0.4))
                                    .into_element()
                            } else {
                                round_button(Phosphor::ArrowClockwise, "Forward", move || seek_by_fwd(seek_step())).element_ref(&forward_button).into_element()
                            }),
                    )
                    .child(
                        view()
                            .px_4()
                            .pt_8()
                            .pb_safe_area_plus(px(16.0))
                            .gap_2()
                            .bg_linear_to_t()
                            .gradient_from(scrim())
                            .gradient_to(theme().background.opacity(0.0))
                            // A channel has no time to go along: LIVE instead.
                            .child(if live {
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(view().size(px(10.0)).rounded_full().bg(crate::ui::tokens::live()))
                                    .child(text("LIVE").text_sm().font_weight(FontWeight::BOLD).text_color(theme().foreground))
                                    .into_element()
                            } else {
                                seek_bar(
                                    position,
                                    duration,
                                    buffered,
                                    seeking,
                                    chapters_list,
                                    trickplay_info,
                                    trickplay_ctx.clone(),
                                    seek_to,
                                    seek_stop,
                                    show_controls,
                                )
                                .into_element()
                            }),
                    )
                }
            },
        ))
        // The corner: "Up next" near the end, else the skip of what plays now; also with the
        // controls hidden.
        .child(when(corner, {
            let corner_seek_to = seek_to.clone();
            move || {
                let corner_seek_to = corner_seek_to.clone();
                view()
                    .absolute()
                    .right(px(24.0))
                    .bottom(px(if is_tv() { 160.0 } else { 140.0 }))
                    .child(dynamic(move || match (show_next.get(), next.get().flatten(), skippable.get()) {
                        (true, Some(episode), _) => untracked(|| up_next(episode, corner_button, play_button).into_element()),
                        (_, _, Some((kind, end))) => {
                            let seek_to = corner_seek_to.clone();
                            ui::text_button(ui::Variant::Primary, ui::Size::Regular, Phosphor::SkipForward, kind.skip_label(), move || {
                                seek_to(end);
                                position.set(end / 1000.0);
                            })
                            .element_ref(&corner_button)
                            .into_element()
                        }
                        _ => view().into_element(),
                    }))
            }
        }))
        .child(when(
            move || failed.get().is_some(),
            {
                let resume = resume.clone();
                let external_url = resolved.url.clone();
                let external_title = title.clone();
                move || {
                    let other: Option<Rc<dyn Fn()>> = (!live).then(|| Rc::new(move || options_open.set(true)) as Rc<dyn Fn()>);
                    failure(
                        move || SharedString::from(format!("Could not play it: {}", failed.get().unwrap_or_default())),
                        resume(),
                        other,
                        Some((external_url.clone(), external_title.clone())),
                    )
                }
            },
        ))
        // The remote starts on what is chosen (Remux).
        .child(ui::sheet_focusing(audio_open, "Audio", Some(audio_chosen), move || {
            let pick = pick_audio.clone();
            ui::menu_group(
                audio_tracks
                    .iter()
                    .cloned()
                    .map(|(index, label, codec)| {
                        let pick = pick.clone();
                        let on = current_audio.get() == Some(index);
                        ui::menu_row_at(on.then_some(audio_chosen), on.then_some(Phosphor::Check), label, false, move || pick(index, codec.clone()))
                    })
                    .collect(),
            )
        }))
        .child(subtitles_sheet(
            subtitles_open,
            subtitle_chosen,
            subtitle,
            paused,
            subtitle_tracks_sheet,
            pick_subtitle,
            delay,
            can_sync,
            can_search_remote,
            remote_sub_server,
            remote_sub_item_id,
            remote_sub_source_id,
            remote_sub_active_source,
            remote_sub_prev_count,
            remote_sub_default_lang,
            mount_intent,
            mount_attempt_id,
            again.clone(),
        ))
        .child(options_sheet(
            options_open,
            stats_open,
            shortcuts_open,
            chapters_open,
            sync_room_open,
            chapters_list,
            user_base_rate,
            set_manual_rate,
            aspect,
            item.clone(),
            resolved.source_id,
            resume.clone(),
        ))
        .child(chapters_sheet(chapters_open, chapters_list, position, duration, seek_to, show_controls))
        .child(sync_room_sheet(
            sync_room_open,
            sync_server,
            sync_server_addr,
            sync_user_id,
            started,
            report_sync_ready,
        ))
        .child(shortcuts_sheet(shortcuts_open))
}

/// Compact overlay listing keyboard, hardware remote, and touch playback shortcuts.
fn shortcuts_sheet(open: Signal<bool>) -> impl IntoElement {
    const ENTRIES: [(&str, &str); 13] = [
        ("Space / K / PlayPause", "Play or pause"),
        ("← / → / J / L / RW / FF", "Seek backward / forward"),
        ("Double-tap Left / Right", "Seek backward / forward on touch"),
        ("[ / ]", "Previous / next chapter"),
        ("< / >", "Decrease / increase playback speed"),
        ("Shift + → / 2× button", "Toggle 2× speed boost"),
        ("S", "Skip active intro, recap, or credits"),
        ("C / Subtitles", "Cycle subtitles"),
        ("Z", "Cycle aspect mode (Fit / Fill / Zoom)"),
        ("I / Info", "Toggle Stats for Nerds"),
        ("Ch+ / Ch- / PgUp / PgDn", "Previous / next live channel"),
        ("M / F / N / 0–9", "Mute / Fullscreen / Next / Jump 0–90%"),
        ("? / Esc / Stop", "Toggle shortcuts / Stop playback"),
    ];
    ui::sheet(open, "Shortcuts", move || {
        ui::menu_group(
            ENTRIES
                .iter()
                .map(|(keys, desc)| {
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_4()
                        .py_3()
                        .child(text(*keys).text_sm().font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
                        .child(text(*desc).text_sm().text_color(theme().muted_foreground))
                        .into_element()
                })
                .collect(),
        )
    })
}

/// Subtitles sheet: local/embedded tracks, size & sync adjustments, and inline remote subtitle
/// search & download (`GET/POST /Items/{id}/RemoteSearch/Subtitles/...`).
#[allow(clippy::too_many_arguments)]
fn subtitles_sheet(
    open: Signal<bool>,
    chosen: ElementRef,
    subtitle: Signal<Option<i64>>,
    paused: Signal<bool>,
    tracks: Vec<(i64, String, bool)>,
    pick_subtitle: impl Fn(Option<i64>, bool) + Clone + 'static,
    delay: Signal<f64>,
    can_sync: impl Fn() -> bool + Clone + 'static,
    can_search_remote: bool,
    remote_server: std::sync::Arc<crate::server::JellyfinServer>,
    item_id: uuid::Uuid,
    source_id: uuid::Uuid,
    current_source: Option<MediaSource>,
    prev_sub_count: usize,
    default_lang: Option<String>,
    mount_intent: u64,
    mount_attempt_id: u64,
    again: impl Fn(&dyn Fn(&mut Request)) + Clone + 'static,
) -> impl IntoElement {
    const LANGS: [&str; 7] = ["eng", "spa", "fra", "deu", "jpn", "zho", "rus"];

    let searching_remote = signal(false);
    let selected_lang = signal(default_lang.unwrap_or_else(|| "eng".to_owned()));
    let user_picked_lang = signal(false);
    let search_gen = signal(0u64);
    let user_lang_loaded = stored(false);
    let download_error = signal(None::<String>);
    // Kept locked across sheet close/reopen until the active POST + source poll actually settles.
    let downloading_id = signal(None::<String>);

    // Reset nested search UI when the sheet closes, but NEVER clear `downloading_id` while a POST
    // is still in flight.
    effect(move || {
        if !open.get() {
            untracked(|| {
                searching_remote.set(false);
                download_error.set(None);
            });
        }
    });

    // When opening remote search the first time, pick up the user's server subtitle language
    // preference if valid (2–3 ASCII letters) and the user has not already picked a language chip.
    {
        let srv = remote_server.clone();
        effect(move || {
            if searching_remote.get() && !user_lang_loaded.with(|done| *done) {
                user_lang_loaded.with(|done| *done = true);
                let srv = srv.clone();
                spawn(async move {
                    if let Ok((cfg, _)) = srv.me().await
                        && !user_picked_lang.get_untracked()
                        && let Some(pref) = cfg.subtitle_language_preference
                    {
                        let trimmed = pref.trim().to_ascii_lowercase();
                        if (2..=3).contains(&trimmed.len())
                            && trimmed.bytes().all(|b| b.is_ascii_alphabetic())
                            && trimmed != selected_lang.get_untracked()
                        {
                            selected_lang.set(trimmed);
                            search_gen.update(|g| *g = g.wrapping_add(1));
                        }
                    }
                });
            }
        });
    }

    // Tag every search response with `(gen, lang)` so stale results from an earlier language can
    // never be rendered or downloaded after switching chips.
    let remote_results = resource(
        move || searching_remote.get().then(|| (search_gen.get(), selected_lang.get())),
        {
            let srv = remote_server.clone();
            move |(gen_id, lang): (u64, String), _| {
                let srv = srv.clone();
                async move {
                    let list = srv
                        .search_remote_subtitles(item_id, &lang)
                        .await
                        .map_err(|error| error.to_string())?;
                    Ok::<_, String>((gen_id, lang, list))
                }
            }
        },
    );

    ui::sheet_focusing(open, "Subtitles", Some(chosen), move || {
        let pick_subtitle = pick_subtitle.clone();
        let tracks = tracks.clone();
        let can_sync = can_sync.clone();
        let remote_server = remote_server.clone();
        let current_source = current_source.clone();
        let again = again.clone();
        dynamic(move || {
            if searching_remote.get() {
                let remote_server = remote_server.clone();
                let current_source = current_source.clone();
                let again = again.clone();
                let current_lang = selected_lang.get();
                let chip_lang = current_lang.clone();
                let active_gen = search_gen.get();
                let chips = view().flex_row().flex_wrap().gap_2().children(LANGS.iter().map(move |lang| {
                    let lang_str = (*lang).to_owned();
                    let active = chip_lang.eq_ignore_ascii_case(lang);
                    button()
                        .h(px(30.0))
                        .px_3()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(if active { theme().primary } else { glass() })
                        .border_1()
                        .border_color(theme().border)
                        .accessibility_label(*lang)
                        .focus_visible(|s| s.outline(px(3.0)).outline_offset(px(2.0)).outline_color(theme().ring))
                        .on_press(move || {
                            download_error.set(None);
                            user_picked_lang.set(true);
                            selected_lang.set(lang_str.clone());
                            search_gen.update(|g| *g = g.wrapping_add(1));
                        })
                        .child(
                            text(*lang)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if active { theme().primary_foreground } else { theme().foreground }),
                        )
                }));

                let body: AnyElement = match (remote_results.get(), remote_results.error()) {
                    (_, Some(err)) => ui::menu_note(format!("Subtitle search unavailable: {err}")).into_element(),
                    (Some((res_gen, res_lang, list)), _)
                        if res_gen == active_gen && res_lang.eq_ignore_ascii_case(&current_lang) =>
                    {
                        if list.is_empty() {
                            ui::menu_note(format!("No online subtitles found for {current_lang}.")).into_element()
                        } else {
                            ui::menu_group(
                                list.into_iter()
                                    .map(|sub| {
                                        let srv = remote_server.clone();
                                        let current_source = current_source.clone();
                                        let again = again.clone();
                                        let row_gen = res_gen;
                                        let row_lang = res_lang.clone();
                                        remote_subtitle_row(sub, downloading_id, move |sub_id: String| {
                                            if downloading_id.with_untracked(Option::is_some) {
                                                return;
                                            }
                                            if search_gen.get_untracked() != row_gen
                                                || !selected_lang.get_untracked().eq_ignore_ascii_case(&row_lang)
                                            {
                                                return;
                                            }
                                            download_error.set(None);
                                            downloading_id.set(Some(sub_id.clone()));
                                            let srv = srv.clone();
                                            let current_source = current_source.clone();
                                            let again = again.clone();
                                            spawn(async move {
                                                let post_res = srv.download_remote_subtitle(item_id, &sub_id).await;
                                                if let Err(err) = post_res {
                                                    downloading_id.set(None);
                                                    if is_playback_intent_current(mount_intent)
                                                        && is_attempt_active(mount_attempt_id)
                                                    {
                                                        download_error.set(Some(format!("Could not download subtitle: {err}")));
                                                    }
                                                    return;
                                                }
                                                // Poll `media_sources` briefly (up to 4 × 400ms) so the server finishes
                                                // indexing the newly downloaded external subtitle before we reopen.
                                                let mut refreshed_source: Option<MediaSource> = None;
                                                for _ in 0..4 {
                                                    timer(Duration::from_millis(400)).await;
                                                    if !is_playback_intent_current(mount_intent)
                                                        || !is_attempt_active(mount_attempt_id)
                                                    {
                                                        downloading_id.set(None);
                                                        return;
                                                    }
                                                    if let Ok(sources) = srv.media_sources(item_id).await {
                                                        let matched = sources
                                                            .iter()
                                                            .find(|s| s.id == source_id)
                                                            .or_else(|| (sources.len() == 1).then(|| &sources[0]))
                                                            .cloned();
                                                        if let Some(src) = matched {
                                                            let count = src
                                                                .media_streams
                                                                .iter()
                                                                .filter(|s| s.type_ == MediaStreamType::Subtitle)
                                                                .count();
                                                            refreshed_source = Some(src);
                                                            if count > prev_sub_count {
                                                                break;
                                                            }
                                                        }
                                                    }
                                                }
                                                downloading_id.set(None);
                                                if !is_playback_intent_current(mount_intent)
                                                    || !is_attempt_active(mount_attempt_id)
                                                {
                                                    return;
                                                }
                                                let pinned_source = refreshed_source.or(current_source);
                                                let was_paused = paused.get_untracked();
                                                open.set(false);
                                                again(&|next| {
                                                    if let Some(src) = pinned_source.clone() {
                                                        next.source = Some(src);
                                                    }
                                                    next.start_paused = was_paused;
                                                    next.toast = Some("Subtitle downloaded — reopening stream".to_owned());
                                                });
                                            });
                                        })
                                    })
                                    .collect(),
                            )
                            .into_element()
                        }
                    }
                    _ => view().items_center().py_6().child(ui::spinner()).into_element(),
                };

                return view()
                    .gap_3()
                    .child(ui::menu_group(vec![ui::menu_row(
                        Some(Phosphor::CaretLeft),
                        "Back to tracks",
                        false,
                        move || {
                            download_error.set(None);
                            searching_remote.set(false);
                        },
                    )]))
                    .child(chips)
                    .child(when(
                        move || download_error.with(Option::is_some),
                        move || ui::menu_note(move || SharedString::from(download_error.get().unwrap_or_default())),
                    ))
                    .child(body)
                    .into_element();
            }

            let pick = pick_subtitle.clone();
            let off = pick.clone();
            let none = subtitle.get().is_none();
            let mut rows = vec![ui::menu_row_at(
                none.then_some(chosen),
                none.then_some(Phosphor::Check),
                "Off",
                false,
                move || off(None, false),
            )];
            for (index, label, burned) in tracks.clone() {
                let pick = pick.clone();
                let on = subtitle.get() == Some(index);
                rows.push(ui::menu_row_at(
                    on.then_some(chosen),
                    on.then_some(Phosphor::Check),
                    label,
                    false,
                    move || pick(Some(index), burned),
                ));
            }
            let mut content = view().gap_3().child(ui::menu_group(rows));
            if can_search_remote {
                content = content.child(ui::menu_group(vec![ui::menu_row(
                    Some(Phosphor::MagnifyingGlass),
                    "Search online subtitles…",
                    true,
                    move || {
                        download_error.set(None);
                        search_gen.update(|g| *g = g.wrapping_add(1));
                        searching_remote.set(true);
                    },
                )]));
            }
            if subtitle.get().is_some() {
                content = content.child(subtitle_adjustments(delay, can_sync.clone()));
            }
            content.into_element()
        })
    })
}

fn remote_subtitle_row(
    sub: RemoteSubtitle,
    downloading_id: Signal<Option<String>>,
    on_pick: impl Fn(String) + 'static,
) -> AnyElement {
    let sub_id = sub.id.clone();
    let busy_id = sub.id.clone();
    let title: SharedString = sub.name.clone().into();
    let mut pills: Vec<(String, bool, bool)> = Vec::new();
    if sub.is_hash_match {
        pills.push(("Hash match".to_owned(), true, false));
    }
    if let Some(fmt) = sub.format.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        pills.push((fmt.to_ascii_uppercase(), false, true));
    }
    if let Some(provider) = sub.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        pills.push((provider.to_owned(), false, false));
    }
    if let Some(dl) = sub.downloads.filter(|&n| n > 0) {
        pills.push((format!("{dl} dl"), false, false));
    }
    button()
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .min_h(px(54.0))
        .text_color(theme().foreground)
        .accessibility_label(title.clone())
        .transition_colors()
        .duration(motion::INSTANT)
        .active(|s| s.bg(theme().accent))
        .focus_visible(|s| {
            if is_tv() {
                s.bg(theme().primary).text_color(theme().primary_foreground)
            } else {
                s.bg(theme().accent)
            }
        })
        .on_press(move || on_pick(sub_id.clone()))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_1()
                .child(text(title).number_of_lines(2).text_sm().font_weight(FontWeight::MEDIUM))
                .child((!pills.is_empty()).then(move || {
                    view().flex_row().flex_wrap().gap_1().children(pills.into_iter().map(
                        |(label, is_match, is_fmt)| {
                            let (bg, fg) = if is_match {
                                (positive().opacity(0.22), positive())
                            } else if is_fmt {
                                (rating_star().opacity(0.20), rating_star())
                            } else {
                                (theme().muted, theme().muted_foreground)
                            };
                            view()
                                .px_2()
                                .py(px(2.0))
                                .rounded_full()
                                .bg(bg)
                                .child(text(label).text_xs().font_weight(FontWeight::MEDIUM).text_color(fg))
                        },
                    ))
                }))
                .child(when(
                    move || downloading_id.with(|cur| cur.as_deref() == Some(busy_id.as_str())),
                    || text("Downloading…").text_xs().text_color(theme().muted_foreground),
                )),
        )
        .into_element()
}

/// Jump directly to any chapter marker.
fn chapters_sheet(
    open: Signal<bool>,
    chapters_list: Memo<Vec<Chapter>>,
    position: Signal<f64>,
    duration: Signal<f64>,
    seek_to: impl Fn(f64) + Clone + 'static,
    show_controls: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    ui::sheet(open, "Chapters", move || {
        let seek_to = seek_to.clone();
        dynamic(move || {
            let list = chapters_list.get();
            if list.is_empty() {
                return ui::menu_note("No chapters available.").into_element();
            }
            let current_idx = chapters::current_chapter(&list, position.get() * 1000.0).map(|(idx, _)| idx);
            let seek_to = seek_to.clone();
            ui::menu_group(
                list.into_iter()
                    .enumerate()
                    .map(|(idx, ch)| {
                        let start_ms = ch.start_ms;
                        let stamp = clock(start_ms / 1000.0);
                        let on = current_idx == Some(idx);
                        let seek_to = seek_to.clone();
                        ui::menu_choice_checked(ch.name, Some(stamp), on, move || {
                            let target_ms = clamp_chapter_seek_ms(start_ms, duration.get_untracked());
                            position.set(target_ms / 1000.0);
                            seek_to(target_ms);
                            open.set(false);
                            show_controls();
                        })
                    })
                    .collect(),
            )
            .into_element()
        })
    })
}

/// Watch Together / SyncPlay room sheet: join an active group, create a new room, or leave the
/// current synced room.
fn sync_room_sheet(
    open: Signal<bool>,
    srv: std::sync::Arc<crate::server::JellyfinServer>,
    server_addr: String,
    user_id: uuid::Uuid,
    started: Signal<bool>,
    report_sync_ready: impl Fn(Option<f64>, Option<String>) + Clone + 'static,
) -> impl IntoElement {
    let room_name = signal(String::new());
    let status_msg = signal(None::<String>);
    let refresh_gen = signal(0u64);
    let busy = signal(false);
    let sync_unsupported = signal(false);

    let groups_res = resource(
        move || open.get().then(|| refresh_gen.get()),
        {
            let srv = srv.clone();
            move |_, _| {
                let srv = srv.clone();
                async move {
                    match srv.sync_play_list().await {
                        Ok(groups) => Ok(groups),
                        Err(err) => {
                            let msg = err.to_string();
                            if msg == sync_room::SYNC_PLAY_UNAVAILABLE_MSG {
                                sync_unsupported.set(true);
                            }
                            Err(msg)
                        }
                    }
                }
            }
        },
    );

    ui::sheet(open, "Watch Together", move || {
        let srv = srv.clone();
        let server_addr = server_addr.clone();
        let report_sync_ready = report_sync_ready.clone();
        dynamic(move || {
            let srv = srv.clone();
            let server_addr = server_addr.clone();
            let report_sync_ready = report_sync_ready.clone();
            if let Some(active) = sync_room::active_room(&server_addr, user_id) {
                let leave_srv = srv.clone();
                let participants_line = if active.participants.is_empty() {
                    "You are in this room.".to_owned()
                } else {
                    format!("Watching: {}", active.participants.join(", "))
                };
                return view()
                    .gap_3()
                    .child(ui::menu_heading(active.name.clone()))
                    .child(ui::menu_note(format!("Status: {} · {participants_line}", active.state)))
                    .child(ui::text_button(
                        ui::Variant::Secondary,
                        ui::Size::Regular,
                        Phosphor::SignOut,
                        "Leave room",
                        move || {
                            if busy.get_untracked() {
                                return;
                            }
                            busy.set(true);
                            status_msg.set(None);
                            let srv = leave_srv.clone();
                            spawn(async move {
                                let res = srv.sync_play_leave().await;
                                sync_room::clear_active_room();
                                busy.set(false);
                                if let Err(err) = res {
                                    status_msg.set(Some(err.to_string()));
                                }
                                refresh_gen.update(|g| *g = g.wrapping_add(1));
                            });
                        },
                    ))
                    .child(when(
                        move || status_msg.with(Option::is_some),
                        move || ui::menu_note(move || SharedString::from(status_msg.get().unwrap_or_default())),
                    ))
                    .into_element();
            }

            let unsupported = sync_unsupported.get() || groups_res.error().as_deref() == Some(sync_room::SYNC_PLAY_UNAVAILABLE_MSG);
            if unsupported {
                return view()
                    .gap_3()
                    .child(ui::menu_note(sync_room::SYNC_PLAY_UNAVAILABLE_MSG))
                    .into_element();
            }

            let create_srv = srv.clone();
            let create_addr = server_addr.clone();
            let create_ready = report_sync_ready.clone();
            let create_room = move |raw: &str| {
                if busy.get_untracked() || sync_unsupported.get_untracked() {
                    return;
                }
                let Some(clean) = sync_room::sanitize_room_name(raw) else {
                    status_msg.set(Some("Enter a room name (1–48 characters).".to_owned()));
                    return;
                };
                busy.set(true);
                status_msg.set(None);
                let srv = create_srv.clone();
                let addr = create_addr.clone();
                let ready = create_ready.clone();
                spawn(async move {
                    match srv.sync_play_new(&clean).await {
                        Ok(created_group) => {
                            room_name.set(String::new());
                            // Prefer the exact `GroupInfoDto` returned by `POST /SyncPlay/New`
                            // (with server-assigned `GroupId`); otherwise wait for WS `GroupJoined`
                            // or match a unique list entry containing the current user.
                            let resolved = created_group.or_else(|| None);
                            let final_group = match resolved {
                                Some(group) => Some(group),
                                None => srv.sync_play_list().await.ok().and_then(|list| {
                                    let matches: Vec<_> = list
                                        .into_iter()
                                        .filter(|g| {
                                            g.name == clean
                                                && g.participants
                                                    .iter()
                                                    .any(|p| p.eq_ignore_ascii_case(&srv.username))
                                        })
                                        .collect();
                                    (matches.len() == 1).then(|| matches.into_iter().next()).flatten()
                                }),
                            };
                            if let Some(group) = final_group
                                && sync_room::active_room_untracked(&addr, user_id).is_none()
                            {
                                sync_room::set_active_room(&addr, user_id, group);
                            }
                            if started.get_untracked() {
                                ready(None, None);
                            }
                            refresh_gen.update(|g| *g = g.wrapping_add(1));
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            if msg == sync_room::SYNC_PLAY_UNAVAILABLE_MSG {
                                sync_unsupported.set(true);
                            }
                            status_msg.set(Some(msg));
                        }
                    }
                    busy.set(false);
                });
            };
            let create_from_btn = create_room.clone();

            let list_body: AnyElement = match (groups_res.get(), groups_res.error()) {
                (_, Some(err)) => ui::menu_note(err).into_element(),
                (Some(groups), _) if groups.is_empty() => {
                    let note = if crate::account::is_remux() {
                        sync_room::SYNC_PLAY_UNAVAILABLE_MSG
                    } else {
                        "No active Watch Together rooms yet. Create one below to watch in sync."
                    };
                    ui::menu_note(note).into_element()
                }
                (Some(groups), _) => {
                    let join_srv = srv.clone();
                    let join_addr = server_addr.clone();
                    let join_ready = report_sync_ready.clone();
                    view()
                        .gap_2()
                        .child(ui::menu_heading("Active rooms"))
                        .child(ui::menu_group(
                            groups
                                .into_iter()
                                .map(|group| {
                                    let srv = join_srv.clone();
                                    let addr = join_addr.clone();
                                    let ready = join_ready.clone();
                                    let detail = if group.participants.is_empty() {
                                        group.state.clone()
                                    } else {
                                        format!("{} · {}", group.state, group.participants.join(", "))
                                    };
                                    let label = format!("{} ({detail})", group.name);
                                    ui::menu_row(Some(Phosphor::Users), label, true, move || {
                                        if busy.get_untracked() || sync_unsupported.get_untracked() {
                                            return;
                                        }
                                        busy.set(true);
                                        status_msg.set(None);
                                        let srv = srv.clone();
                                        let addr = addr.clone();
                                        let ready = ready.clone();
                                        let chosen = group.clone();
                                        spawn(async move {
                                            match srv.sync_play_join(&chosen.id).await {
                                                Ok(()) => {
                                                    sync_room::set_active_room(&addr, user_id, chosen);
                                                    if started.get_untracked() {
                                                        ready(None, None);
                                                    }
                                                    open.set(false);
                                                }
                                                Err(err) => {
                                                    let msg = err.to_string();
                                                    if msg == sync_room::SYNC_PLAY_UNAVAILABLE_MSG {
                                                        sync_unsupported.set(true);
                                                    }
                                                    status_msg.set(Some(msg));
                                                }
                                            }
                                            busy.set(false);
                                        });
                                    })
                                })
                                .collect(),
                        ))
                        .into_element()
                }
                _ => view().items_center().py_4().child(ui::spinner()).into_element(),
            };

            let server_unavailable = groups_res.error().is_some() || sync_unsupported.get();
            view()
                .gap_3()
                .child(list_body)
                .child((!server_unavailable).then(move || {
                    view()
                        .gap_2()
                        .child(ui::menu_heading("Create room"))
                        .child(ui::field(room_name, "Room name (e.g. Movie Night)", create_room))
                        .child(ui::text_button(
                            ui::Variant::Primary,
                            ui::Size::Regular,
                            Phosphor::Users,
                            move || SharedString::from(if busy.get() { "Creating…" } else { "Create room" }),
                            move || create_from_btn(&room_name.get_untracked()),
                        ))
                }))
                .child(when(
                    move || status_msg.with(Option::is_some),
                    move || ui::menu_note(move || SharedString::from(status_msg.get().unwrap_or_default())),
                ))
                .into_element()
        })
    })
}

/// Under the subtitles to pick: their size (the setting, as Settings has it) and their sync (this
/// playback's), each a step at a time.
fn subtitle_adjustments(delay: Signal<f64>, can_sync: impl Fn() -> bool + Clone + 'static) -> impl IntoElement {
    use crate::settings::{settings, update};
    // Steps of a tenth of a second, up to ten seconds either way; rounded, so that steps back
    // come to 0 exactly.
    let step = move |by: f64| delay.update(|delay| *delay = ((*delay + by) * 10.0).round() / 10.0);
    let sync_rows = can_sync().then(|| {
        vec![
            ui::stepper_row(
                "Sync",
                move || SharedString::from(match delay.get() {
                    0.0 => "0.0 s".to_owned(),
                    later => format!("{later:+.1} s"),
                }),
                move || delay.get() > -10.0,
                move || delay.get() < 10.0,
                move || step(-0.1),
                move || step(0.1),
            ),
        ]
    });
    let size_row = ui::stepper_row(
        "Size",
        || SharedString::from(settings().subtitles.size.name()),
        || settings().subtitles.size.step(-1).is_some(),
        || settings().subtitles.size.step(1).is_some(),
        || update(|settings| settings.subtitles.size = settings.subtitles.size.step(-1).unwrap_or(settings.subtitles.size)),
        || update(|settings| settings.subtitles.size = settings.subtitles.size.step(1).unwrap_or(settings.subtitles.size)),
    );
    let mut rows = vec![size_row];
    rows.extend(sync_rows.into_iter().flatten());
    view()
        .gap_2()
        .child(ui::menu_group(rows))
        .child(match can_sync() {
            true => ui::menu_note("Sync: + shows the subtitles later, − earlier. Only for this film.").into_element(),
            false => ui::menu_note("This subtitle is in the file itself: its sync can't be changed here.").into_element(),
        })
        .child(when(move || delay.get() != 0.0, move || ui::menu_group(vec![ui::menu_row(Some(Phosphor::ArrowCounterClockwise), "Reset sync", false, move || delay.set(0.0))])))
}

/// Runs `f` every `period` while the player that calls it lives, and then ends. Not `set_interval`:
/// the player starts again from within `f` (`on_state` → `start`: a live channel that stopped,
/// a file the player could not play asked for transcoded), and its owner's cleanup can't cancel
/// the task that runs at that moment. That one went on, on a player that was gone: reading its
/// state the next time stopped the app (the web: its spinner stayed). This one looks first, and
/// ends, with what it holds.
fn poll_while_live(period: Duration, f: impl Fn() + 'static) {
    let owner = Owner::current();
    spawn(async move {
        loop {
            timer(period).await;
            if !owner.is_live() {
                break;
            }
            owner.run(&f);
        }
    });
}

/// The seek bar, with chapter tick marks, active chapter label, optional Trickplay scrub preview,
/// and the time gone and time left. On a TV a stop of its own (`me`), where left/right seek.
#[allow(clippy::too_many_arguments)]
fn seek_bar(
    position: Signal<f64>,
    duration: Signal<f64>,
    buffered: Signal<f64>,
    seeking: Signal<bool>,
    chapters_list: Memo<Vec<Chapter>>,
    trickplay_info: Memo<Option<TrickplayInfo>>,
    trickplay_ctx: (String, uuid::Uuid, uuid::Uuid, String),
    seek_to: impl Fn(f64) + Clone + 'static,
    me: ElementRef,
    show_controls: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let (tp_base, tp_item_id, tp_source_id, tp_token) = trickplay_ctx;
    view()
        .gap_2()
        .child(when(
            move || seeking.get() && trickplay_info.with(Option::is_some),
            move || {
                let tp_base = tp_base.clone();
                let tp_token = tp_token.clone();
                dynamic(move || {
                    let Some(info) = trickplay_info.get() else {
                        return view().into_element();
                    };
                    let Some((raw_sheet_w, raw_sheet_h)) = chapters::checked_sheet_dimensions(&info) else {
                        return view().into_element();
                    };
                    let pos_ms = position.get() * 1000.0;
                    let Some(tile) = chapters::trickplay_tile_for_position(&info, pos_ms) else {
                        return view().into_element();
                    };
                    let Some(url) = chapters::trickplay_tile_url(
                        &tp_base,
                        tp_item_id,
                        tile.width,
                        tile.tile_index,
                        tp_source_id,
                        Some(&tp_token),
                    ) else {
                        return view().into_element();
                    };
                    // Raw `image(url)` cannot attach origin-scoped custom HTTP headers (e.g. Cloudflare
                    // Access); omit the raw sprite image when custom headers are bound to this origin.
                    let requires_custom_headers = url::Url::parse(&url)
                        .ok()
                        .is_some_and(|parsed| {
                            let s = untracked(crate::settings::settings);
                            !crate::sdks::headers_for_origin(
                                &parsed,
                                s.custom_headers_origin.as_deref(),
                                &s.custom_headers,
                            )
                            .is_empty()
                        });
                    let scale = if tile.width > 240 { 240.0 / tile.width as f32 } else { 1.0 };
                    let box_w = tile.width as f32 * scale;
                    let box_h = tile.height as f32 * scale;
                    let sheet_w = raw_sheet_w as f32 * scale;
                    let sheet_h = raw_sheet_h as f32 * scale;
                    let off_x = tile.offset_x as f32 * scale;
                    let off_y = tile.offset_y as f32 * scale;
                    let ch_label = chapters_list
                        .with(|list| chapters::current_chapter(list, pos_ms).map(|(_, c)| c.name.clone()));
                    view()
                        .items_center()
                        .pb_1()
                        .child(
                            view()
                                .items_center()
                                .gap_1()
                                .p_1()
                                .rounded_lg()
                                .bg(glass())
                                .border_1()
                                .border_color(theme().border)
                                .child((!requires_custom_headers).then(move || {
                                    view()
                                        .relative()
                                        .w(px(box_w))
                                        .h(px(box_h))
                                        .rounded_md()
                                        .overflow_hidden()
                                        .bg(theme().background)
                                        .child(
                                            image(url)
                                                .absolute()
                                                .left(px(-off_x))
                                                .top(px(-off_y))
                                                .w(px(sheet_w))
                                                .h(px(sheet_h)),
                                        )
                                }))
                                .child(
                                    text(match ch_label {
                                        Some(name) => format!("{} · {name}", clock(position.get())),
                                        None => clock(position.get()),
                                    })
                                    .text_xs()
                                    .tabular_nums()
                                    .number_of_lines(1)
                                    .text_color(theme().foreground),
                                ),
                        )
                        .into_element()
                })
            },
        ))
        .child(
            view()
                .rounded_full()
                .px_2()
                // A TV's stop: the player's keys go 10 seconds on it.
                .when(is_tv(), move |v| {
                    v.element_ref(&me)
                        .focusable(true)
                        .role(AccessibilityRole::Adjustable)
                        .label("Position")
                        .focus_visible(|s| s.bg(theme().foreground.opacity(0.2)))
                })
                .child(
                    view()
                        .relative()
                        .justify_center()
                        .child(
                            view()
                                .absolute()
                                .left_0()
                                .right_0()
                                .h(px(5.0))
                                .rounded_full()
                                .overflow_hidden()
                                .bg(track())
                                .child(
                                    view()
                                        .h_full()
                                        .rounded_full()
                                        .bg(theme().foreground.opacity(0.35))
                                        .w(move || Length::from(nsh_core::geometry::Percentage(buffered_fraction(buffered.get(), duration.get()) as f32))),
                                ),
                        )
                        .child(dynamic(move || {
                            let dur = duration.get();
                            let list = chapters_list.get();
                            if dur <= 0.0 || list.is_empty() {
                                return view().into_element();
                            }
                            let ticks: Vec<AnyElement> = list
                                .iter()
                                .filter_map(|ch| {
                                    let frac = (ch.start_ms / 1000.0) / dur;
                                    if frac > 0.005 && frac < 0.995 {
                                        Some(
                                            view()
                                                .absolute()
                                                .top_0()
                                                .bottom_0()
                                                .left(Length::from(nsh_core::geometry::Percentage(frac as f32)))
                                                .w(px(2.0))
                                                .bg(theme().background.opacity(0.85))
                                                .into_element(),
                                        )
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                            if ticks.is_empty() {
                                return view().into_element();
                            }
                            view()
                                .absolute()
                                .left_0()
                                .right_0()
                                .h(px(5.0))
                                .children(ticks)
                                .into_element()
                        }))
                        .child(
                            slider()
                                .value(move || SliderValue::Single(position.get()))
                                .min(0.0)
                                .max(move || duration.get().max(1.0))
                                .step(0.0)
                                .accessibility_label("Position")
                                .on_change(move |value: &SliderValue| {
                                    seeking.set(true);
                                    position.set(value.end());
                                    show_controls();
                                })
                                .on_change_end(move |value: &SliderValue| {
                                    seeking.set(false);
                                    seek_to(value.end() * 1000.0);
                                })
                                .h(px(28.0))
                                .justify_center()
                                .track_style(|s| s.h(px(5.0)).rounded_full().bg(theme().background.opacity(0.0)))
                                .indicator_style(|s| s.h_full())
                                .range_style(|s| s.rounded_full().bg(theme().foreground))
                                .thumb_style(|s| s.size(px(14.0)).rounded_full().bg(theme().foreground)),
                        ),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .child(text(move || clock(position.get())).text_sm().tabular_nums().text_color(theme().foreground))
                .child(
                    text(move || {
                        let pos_ms = position.get() * 1000.0;
                        let name = chapters_list
                            .with(|list| chapters::current_chapter(list, pos_ms).map(|(_, ch)| ch.name.clone()))
                            .unwrap_or_default();
                        SharedString::from(name)
                    })
                    .flex_1()
                    .text_center()
                    .text_xs()
                    .number_of_lines(1)
                    .text_color(theme().muted_foreground),
                )
                .child(text(move || format!("-{}", clock(duration.get() - position.get()))).text_sm().tabular_nums().text_color(theme().foreground)),
        )
}

/// "Up next": the episode after this one, to play now (Remux's `NextEpisodeCard`).
fn up_next(episode: Media, me: ElementRef, back: ElementRef) -> impl IntoElement {
    let still = server().still_url(&episode, 480);
    let label = match (episode.season_number, episode.index_number) {
        (Some(season), Some(number)) => format!("S{season} E{number} · {}", episode.title),
        _ => episode.title.clone(),
    };
    let _ = back;
    button()
        .element_ref(&me)
        .w(px(if is_tv() { 360.0 } else { 280.0 }))
        .rounded_xl()
        .overflow_hidden()
        .bg(crate::ui::tokens::sheet())
        .border_1()
        .border_color(theme().border)
        .accessibility_label(format!("Up next: {label}"))
        .focus_visible(|s| s.outline(px(3.0)).outline_offset(px(3.0)).outline_color(theme().ring))
        .on_press(move || play(episode.clone()))
        .child(view().w_full().aspect_ratio(16.0 / 9.0).bg(crate::ui::tokens::group()).child(still.map(|url| image(url).size_full().object_fit(ResizeMode::Cover))))
        .child(
            view()
                .p_3()
                .gap_1()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(labeled_icon(Phosphor::PlayFill, "").size(px(14.0)).text_color(theme().foreground))
                        .child(text("Up next").text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme().muted_foreground)),
                )
                .child(text(label).text_sm().font_weight(FontWeight::SEMIBOLD).number_of_lines(2).text_color(theme().foreground)),
        )
}

/// The web's volume: mute, and how loud.
fn volume_control(volume: Signal<f64>, muted: Signal<bool>) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(round_button(
            move || if muted.get() || volume.get() == 0.0 { Phosphor::SpeakerSlash.src() } else { Phosphor::SpeakerHigh.src() },
            "Mute",
            move || muted.update(|muted| *muted = !*muted),
        ))
        .child(
            slider()
                .value(move || SliderValue::Single(if muted.get() { 0.0 } else { volume.get() }))
                .min(0.0)
                .max(1.0)
                .step(0.0)
                .accessibility_label("Volume")
                .on_change(move |value: &SliderValue| {
                    volume.set(value.end());
                    if value.end() > 0.0 {
                        muted.set(false);
                    }
                })
                .w(px(120.0))
                .h(px(28.0))
                .justify_center()
                .track_style(|s| s.h(px(4.0)).rounded_full().bg(track()))
                .indicator_style(|s| s.h_full())
                .range_style(|s| s.rounded_full().bg(theme().foreground))
                .thumb_style(|s| s.size(px(12.0)).rounded_full().bg(theme().foreground)),
        )
}

/// Speed and version (Remux's options menu, besides the audio and the subtitles, which have
/// buttons of their own). Another version plays from where this one is.
#[allow(clippy::too_many_arguments)]
fn options_sheet(
    open: Signal<bool>,
    stats_open: Signal<bool>,
    shortcuts_open: Signal<bool>,
    chapters_open: Signal<bool>,
    sync_room_open: Signal<bool>,
    chapters_list: Memo<Vec<Chapter>>,
    rate: Signal<f64>,
    set_manual_rate: impl Fn(f64) + Copy + 'static,
    aspect: Signal<AspectMode>,
    item: Media,
    playing: uuid::Uuid,
    resume: impl Fn() -> Request + Clone + 'static,
) -> impl IntoElement {
    let item_id = item.id;
    let series_id = item.series_id;
    let chosen = element_ref();
    let versions = resource(move || open.get().then_some(()), move |(), _| async move {
        server().media_sources(item_id).await.map_err(|error| error.to_string())
    });
    // The remote starts on the speed that plays (Remux).
    ui::sheet_focusing(open, "Speed and version", Some(chosen), move || {
        let resume = resume.clone();
        view()
            .gap_3()
            .child(ui::menu_heading("Speed"))
            .child(ui::menu_group(
                SPEEDS
                    .iter()
                    .map(|speed| {
                        let speed = *speed;
                        let label = if speed == 1.0 { "Normal".to_owned() } else { format!("{speed}×") };
                        let on = (rate.get() - speed).abs() < 0.01;
                        ui::menu_row_at(on.then_some(chosen), on.then_some(Phosphor::Check), label, false, move || {
                            set_manual_rate(speed);
                            open.set(false);
                        })
                    })
                    .collect(),
            ))
            .child(dynamic(move || {
                let has_chapters = chapters_list.with(|list| !list.is_empty());
                let mut rows = vec![
                    ui::menu_row(
                        Some(Phosphor::CornersOut),
                        move || SharedString::from(format!("Aspect: {}", aspect.get().label())),
                        false,
                        move || aspect.update(|mode| *mode = mode.next()),
                    ),
                    ui::switch_row(
                        "Stats for Nerds",
                        move || stats_open.get(),
                        move |on| stats_open.set(on),
                    ),
                ];
                if has_chapters {
                    rows.push(ui::menu_row(Some(Phosphor::ListBullets), "Chapters", true, move || {
                        open.set(false);
                        chapters_open.set(true);
                    }));
                }
                rows.push(ui::menu_row(Some(Phosphor::Users), "Watch Together", true, move || {
                    open.set(false);
                    sync_room_open.set(true);
                }));
                if has_keyboard() {
                    rows.push(ui::menu_row(Some(Phosphor::Keyboard), "Keyboard shortcuts", true, move || {
                        open.set(false);
                        shortcuts_open.set(true);
                    }));
                }
                ui::menu_group(rows).into_element()
            }))
            .child(dynamic(move || {
                let list = versions.get().unwrap_or_default();
                if list.len() < 2 {
                    return view().into_element();
                }
                let resume = resume.clone();
                view()
                    .gap_3()
                    .child(ui::menu_heading("Version"))
                    .child(ui::menu_group(
                        list.into_iter()
                            .map(|source| {
                                let (title, detail) = (source.title(), source.subtitle().filter(|detail| *detail != source.title()));
                                let on = source.id == playing;
                                let resume = resume.clone();
                                ui::menu_choice_checked(title, detail, on, move || {
                                    open.set(false);
                                    if !on {
                                        cancel_failover();
                                        if let Some(series_id) = series_id {
                                            failover::remember_binge_signature(series_id, &source);
                                        }
                                        // The subtitle goes along (Remux); the audio is the version's own.
                                        let mut next = resume();
                                        next.source = Some(source.clone());
                                        next.audio = None;
                                        next.burned = None;
                                        next.transcode = false;
                                        start_internal(next);
                                    }
                                })
                            })
                            .collect(),
                    ))
                    .into_element()
            }))
    })
}

/// A round button of the controls.
fn round_button(glyph: impl IntoReactive<nsh_core::element::ImageSrc>, label: &'static str, on_press: impl Fn() + 'static) -> nsh_base::ButtonElement {
    button()
        .size(px(56.0))
        .rounded_full()
        .items_center()
        .justify_center()
        .bg(scrim())
        .text_color(theme().foreground)
        .accessibility_label(label)
        .transition_transform()
        .duration(motion::FAST)
        .active(|s| s.scale(motion::ICON_PRESS_SCALE))
        .focus_visible(|s| s.bg(theme().primary).text_color(theme().primary_foreground))
        .on_press(on_press)
        .child(labeled_icon(glyph, label).size(px(28.0)))
}

/// What shows while a Chromecast plays: the title's picture, and where it plays.
fn cast_screen(item: &Media, device: crate::cast::Device) -> impl IntoElement {
    let backdrop = server().image_url_at(item, crate::media::ImageType::Backdrop, 1280);
    view()
        .absolute()
        .inset_0()
        .items_center()
        .justify_center()
        .gap_3()
        .child(backdrop.map(|url| image(url).absolute().inset_0().object_fit(ResizeMode::Cover).opacity(0.3)))
        .child(labeled_icon(Phosphor::ScreencastFill, "").size(px(48.0)).text_color(theme().foreground))
        .child(text(format!("Playing on {}", device.name)).text_lg().font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
}

fn stats_engine_name(casting: bool) -> &'static str {
    if casting {
        "Chromecast"
    } else if cfg!(target_arch = "wasm32") {
        "Shaka"
    } else if cfg!(any(target_os = "macos", target_os = "linux", target_os = "windows")) {
        "mpv"
    } else {
        "ExoPlayer"
    }
}

fn stats_hud(
    resolved: Rc<ResolvedStream>,
    decision: Option<EngineDecision>,
    casting: bool,
    position: Signal<f64>,
    buffered: Signal<f64>,
) -> impl IntoElement {
    let engine = if casting {
        "Chromecast"
    } else if let Some(decision) = decision {
        decision.engine.label()
    } else {
        stats_engine_name(false)
    };
    let decision_note = (!casting).then_some(decision).flatten().map(|d| {
        if d.drop_dv_fel {
            format!("{} · FEL drop", d.reason)
        } else {
            d.reason.to_owned()
        }
    });
    let method = match resolved.method {
        crate::sdks::PlayMethod::DirectPlay => "Direct Play".to_owned(),
        crate::sdks::PlayMethod::DirectStream => "Direct Stream".to_owned(),
        crate::sdks::PlayMethod::Transcode => {
            if resolved.transcoding_reasons.is_empty() {
                "Transcode".to_owned()
            } else {
                format!("Transcode ({})", resolved.transcoding_reasons.join(", "))
            }
        }
    };
    let mut container_parts = Vec::new();
    if let Some(container) = &resolved.container {
        container_parts.push(container.to_string().to_ascii_uppercase());
    }
    if let Some(bps) = resolved.bitrate.filter(|&b| b > 0) {
        if bps >= 1_000_000 {
            container_parts.push(format!("{:.1} Mbps", bps as f64 / 1_000_000.0));
        } else {
            container_parts.push(format!("{} Kbps", (bps + 500) / 1_000));
        }
    }
    let container_line = (!container_parts.is_empty()).then(|| container_parts.join(" · "));
    let stat_line = |label: String| text(label).text_xs().text_color(theme().foreground);

    view()
        .absolute()
        .top_0()
        .left(px(16.0))
        .pt_safe_area_plus(px(72.0))
        .child(
            view()
                .max_w(px(340.0))
                .p_3()
                .gap_1()
                .rounded_xl()
                .bg(glass())
                .border_1()
                .border_color(theme().border)
                .child(text(format!("{engine} · {method}")).text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
                .child(decision_note.map(|note| text(note).text_xs().text_color(theme().muted_foreground)))
                .child(resolved.video_summary.as_ref().map(|v| stat_line(format!("Video: {v}"))))
                .child(resolved.audio_summary.as_ref().map(|a| stat_line(format!("Audio: {a}"))))
                .child(container_line.map(|c| stat_line(format!("Stream: {c}"))))
                .child(
                    text(move || SharedString::from(format!("Buffer: +{:.1}s", (buffered.get() - position.get()).max(0.0))))
                        .text_xs()
                        .tabular_nums()
                        .text_color(theme().muted_foreground),
                ),
        )
}

fn should_auto_skip(kind: SegmentKind, settings: &crate::settings::Settings) -> bool {
    match kind {
        SegmentKind::Intro => settings.auto_skip_intro,
        SegmentKind::Recap => settings.auto_skip_recap,
        SegmentKind::Outro => settings.auto_skip_outro,
        SegmentKind::Commercial => settings.auto_skip_commercial,
        SegmentKind::Preview => false,
    }
}

fn mark_segments_containing(segments: &[Segment], target_ms: f64, skipped: &mut HashSet<usize>) {
    for (idx, seg) in segments.iter().enumerate() {
        if target_ms >= seg.start_ms && target_ms < seg.end_ms {
            skipped.insert(idx);
        }
    }
}

/// Finds an eligible segment to auto-skip at `at_ms`.
/// `next_episode_state`: `None` = lookup still pending, `Some(true)` = next episode exists,
/// `Some(false)` = lookup finished with no next episode. Episode outros only auto-skip when
/// `next_episode_state == Some(false)` so auto-skip never races "Up next".
fn find_auto_skip_segment(
    segments: &[Segment],
    at_ms: f64,
    settings: &crate::settings::Settings,
    skipped: &HashSet<usize>,
    is_episode: bool,
    next_episode_state: Option<bool>,
) -> Option<(usize, SegmentKind, f64)> {
    segments.iter().enumerate().find_map(|(idx, seg)| {
        if skipped.contains(&idx) || !should_auto_skip(seg.kind, settings) {
            return None;
        }
        if is_episode && seg.kind == SegmentKind::Outro && next_episode_state != Some(false) {
            return None;
        }
        if at_ms >= seg.start_ms && at_ms < seg.end_ms - 1000.0 {
            Some((idx, seg.kind, seg.end_ms))
        } else {
            None
        }
    })
}

fn skipped_toast_label(kind: SegmentKind) -> &'static str {
    match kind {
        SegmentKind::Intro => "Skipped intro",
        SegmentKind::Recap => "Skipped recap",
        SegmentKind::Outro => "Skipped credits",
        SegmentKind::Commercial => "Skipped ad",
        SegmentKind::Preview => "Skipped preview",
    }
}

fn buffered_seconds_from_snapshot(state: &serde_json::Value) -> f64 {
    state.get("buffered").and_then(serde_json::Value::as_f64).unwrap_or(0.0).max(0.0) / 1000.0
}

/// Clamps a chapter seek target (ms) to `(duration_s * 1000 - 500).max(0)` ONLY when
/// `duration_s` is finite and positive; otherwise seeks directly to `start_ms.max(0.0)`.
fn clamp_chapter_seek_ms(start_ms: f64, duration_s: f64) -> f64 {
    let target = if start_ms.is_finite() { start_ms.max(0.0) } else { 0.0 };
    if duration_s.is_finite() && duration_s > 0.0 {
        target.min((duration_s * 1000.0 - 500.0).max(0.0))
    } else {
        target
    }
}

fn buffered_fraction(buffered_s: f64, duration_s: f64) -> f64 {
    if duration_s <= 0.0 || !buffered_s.is_finite() || !duration_s.is_finite() {
        return 0.0;
    }
    (buffered_s / duration_s).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaStream;

    #[test]
    fn buffered_snapshot_parser_computes_clamped_fraction() {
        let snap = json!({ "buffered": 45_000.0 });
        let secs = buffered_seconds_from_snapshot(&snap);
        assert!((secs - 45.0).abs() < 1e-6, "expected 45.0s, got {secs}");
        assert!((buffered_fraction(secs, 90.0) - 0.5).abs() < 1e-6);
        assert!((buffered_fraction(120.0, 90.0) - 1.0).abs() < 1e-6);
        assert!((buffered_fraction(-5.0, 90.0) - 0.0).abs() < 1e-6);
        assert!((buffered_fraction(10.0, 0.0) - 0.0).abs() < 1e-6);
        assert!((buffered_seconds_from_snapshot(&json!({})) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn auto_skip_respects_settings_per_segment_kind() {
        let mut settings = crate::settings::Settings::default();
        assert!(!should_auto_skip(SegmentKind::Intro, &settings));
        assert!(!should_auto_skip(SegmentKind::Recap, &settings));
        assert!(!should_auto_skip(SegmentKind::Outro, &settings));
        assert!(!should_auto_skip(SegmentKind::Commercial, &settings));
        assert!(!should_auto_skip(SegmentKind::Preview, &settings));

        settings.auto_skip_intro = true;
        settings.auto_skip_commercial = true;
        assert!(should_auto_skip(SegmentKind::Intro, &settings));
        assert!(!should_auto_skip(SegmentKind::Recap, &settings));
        assert!(should_auto_skip(SegmentKind::Commercial, &settings));
        assert_eq!(skipped_toast_label(SegmentKind::Intro), "Skipped intro");
        assert_eq!(skipped_toast_label(SegmentKind::Outro), "Skipped credits");
    }

    #[test]
    fn series_track_memory_matches_audio_and_subtitle_by_language() {
        let source = MediaSource {
            id: uuid::Uuid::new_v4(),
            name: "Ep2".to_owned(),
            media_streams: vec![
                MediaStream {
                    index: 1,
                    title: None,
                    display_title: None,
                    type_: MediaStreamType::Audio,
                    bit_rate: None,
                    dv_profile: None,
                    width: None,
                    height: None,
                    codec: Some("aac".to_owned()),
                    video_range: None,
                    video_range_type: None,
                    hdr10_plus: false,
                    channels: Some(2),
                    channel_layout: None,
                    audio_spatial_format: None,
                    language: Some("eng".to_owned()),
                    is_default: true,
                    is_forced: false,
                    is_hearing_impaired: false,
                    is_original: false,
                },
                MediaStream {
                    index: 2,
                    title: None,
                    display_title: None,
                    type_: MediaStreamType::Audio,
                    bit_rate: None,
                    dv_profile: None,
                    width: None,
                    height: None,
                    codec: Some("aac".to_owned()),
                    video_range: None,
                    video_range_type: None,
                    hdr10_plus: false,
                    channels: Some(2),
                    channel_layout: None,
                    audio_spatial_format: None,
                    language: Some("jpn".to_owned()),
                    is_default: false,
                    is_forced: false,
                    is_hearing_impaired: false,
                    is_original: true,
                },
            ],
            size: None,
            bitrate: None,
            container: Some("mkv".to_owned()),
            supports_direct_play: true,
            transcoding_reasons: vec![],
            probe_unverified: false,
            required_http_headers: vec![],
            provenance: crate::media::StreamProvenance::default(),
            media_attachments: vec![],
        };
        assert_eq!(match_audio_stream_by_language(&source, "JPN"), Some(2));
        assert_eq!(match_audio_stream_by_language(&source, "fra"), None);

        let subs = vec![
            SubtitleTrack { index: 3, label: "English PGS".into(), language: Some("eng".into()), url: String::new(), burned: true, codec: "pgs".into() },
            SubtitleTrack { index: 4, label: "English SRT".into(), language: Some("eng".into()), url: "http://sub".into(), burned: false, codec: "srt".into() },
        ];
        // Strictly selects non-burned tracks; returns None if only burned track matches.
        assert_eq!(match_non_burned_subtitle_by_language(&subs, "ENG"), Some(4));
        assert_eq!(match_non_burned_subtitle_by_language(&subs[..1], "ENG"), None);
        assert_eq!(match_non_burned_subtitle_by_language(&subs, "spa"), None);

        let series_id = uuid::Uuid::new_v4();
        remember_series_audio(series_id, Some("jpn".to_owned()));
        remember_series_subtitle_lang(series_id, Some("eng".to_owned()));
        let recalled = recalled_series_tracks(series_id).unwrap();
        assert_eq!(recalled.audio_lang.as_deref(), Some("jpn"));
        assert_eq!(recalled.sub_lang, Some(Some("eng".to_owned())));
        // Unlabeled subtitle pick must NOT overwrite preference with Off.
        remember_series_subtitle_lang(series_id, None);
        assert_eq!(recalled_series_tracks(series_id).unwrap().sub_lang, Some(Some("eng".to_owned())));
        // Explicit Off DOES record Some(None).
        remember_series_subtitle_off(series_id);
        assert_eq!(recalled_series_tracks(series_id).unwrap().sub_lang, Some(None));
    }

    #[test]
    fn playback_intent_token_invalidates_older_tickets() {
        let t1 = begin_playback_intent();
        assert!(is_playback_intent_current(t1));
        let t2 = begin_playback_intent();
        assert!(!is_playback_intent_current(t1));
        assert!(is_playback_intent_current(t2));
        let t3 = invalidate_playback_intent();
        assert!(!is_playback_intent_current(t2));
        assert!(is_playback_intent_current(t3));
    }

    #[test]
    fn claimed_attempt_id_prevents_double_failover_advance() {
        let item_id = uuid::Uuid::new_v4();
        let make_src = |name: &str| MediaSource {
            id: uuid::Uuid::new_v4(),
            name: name.to_owned(),
            media_streams: vec![],
            size: None,
            bitrate: None,
            container: None,
            supports_direct_play: true,
            transcoding_reasons: vec![],
            probe_unverified: false,
            required_http_headers: vec![],
            provenance: crate::media::StreamProvenance::default(),
            media_attachments: vec![],
        };
        let (s0, s1, s2) = (make_src("s0"), make_src("s1"), make_src("s2"));
        {
            let mut slot = FAILOVER.lock().unwrap();
            *slot = Some(FailoverSession::new(item_id, vec![s0.clone(), s1.clone(), s2.clone()], Some(s0.id), 4));
        }

        let attempt = next_attempt_id();
        let first = try_failover_inner(attempt, item_id, Some(s0.id), 5_000.0, false, false, true);
        assert_eq!(first.as_ref().map(|n| n.source.id), Some(s1.id));

        // Second call for the SAME attempt_id must be rejected without consuming s2.
        let duplicate = try_failover_inner(attempt, item_id, Some(s0.id), 5_000.0, false, false, true);
        assert!(duplicate.is_none());

        // A distinct subsequent attempt_id can advance to s2.
        let next_attempt = next_attempt_id();
        let second = try_failover_inner(next_attempt, item_id, Some(s1.id), 5_000.0, false, false, true);
        assert_eq!(second.as_ref().map(|n| n.source.id), Some(s2.id));

        cancel_failover();
    }

    #[test]
    fn manual_seek_into_segment_and_pending_outro_suppress_auto_skip() {
        let segments = vec![
            Segment { kind: SegmentKind::Intro, start_ms: 10_000.0, end_ms: 40_000.0 },
            Segment { kind: SegmentKind::Outro, start_ms: 100_000.0, end_ms: 130_000.0 },
        ];
        let mut settings = crate::settings::Settings::default();
        settings.auto_skip_intro = true;
        settings.auto_skip_outro = true;
        let mut skipped = HashSet::new();

        // Normal playback into intro triggers auto-skip.
        assert_eq!(
            find_auto_skip_segment(&segments, 15_000.0, &settings, &skipped, true, Some(true)),
            Some((0, SegmentKind::Intro, 40_000.0))
        );

        // Manual seek directly into intro marks it skipped so auto-skip won't undo the seek.
        mark_segments_containing(&segments, 20_000.0, &mut skipped);
        assert_eq!(
            find_auto_skip_segment(&segments, 20_000.0, &settings, &skipped, true, Some(true)),
            None
        );

        // Episode outro does NOT auto-skip while next-episode lookup is pending (None) or present (Some(true)).
        assert_eq!(
            find_auto_skip_segment(&segments, 105_000.0, &settings, &skipped, true, None),
            None
        );
        assert_eq!(
            find_auto_skip_segment(&segments, 105_000.0, &settings, &skipped, true, Some(true)),
            None
        );
        // Final episode (lookup finished with None -> Some(false)) and movies DO auto-skip outro.
        assert_eq!(
            find_auto_skip_segment(&segments, 105_000.0, &settings, &skipped, true, Some(false)),
            Some((1, SegmentKind::Outro, 130_000.0))
        );
        assert_eq!(
            find_auto_skip_segment(&segments, 105_000.0, &settings, &skipped, false, None),
            Some((1, SegmentKind::Outro, 130_000.0))
        );
    }

    #[test]
    fn map_media_key_handles_remote_media_channels_and_shortcuts() {
        // Hardware remote transport keys work on both VOD and live.
        assert_eq!(map_media_key("MediaPlayPause", false), Some(MediaKeyAction::TogglePlay));
        assert_eq!(map_media_key("PlayPause", true), Some(MediaKeyAction::TogglePlay));
        assert_eq!(map_media_key("MediaPlay", false), Some(MediaKeyAction::Play));
        assert_eq!(map_media_key("Play", true), Some(MediaKeyAction::Play));
        assert_eq!(map_media_key("MediaPause", false), Some(MediaKeyAction::Pause));
        assert_eq!(map_media_key("Pause", true), Some(MediaKeyAction::Pause));
        assert_eq!(map_media_key("MediaStop", false), Some(MediaKeyAction::Stop));
        assert_eq!(map_media_key("Stop", true), Some(MediaKeyAction::Stop));

        // Seek and skip are VOD-only.
        assert_eq!(map_media_key("MediaRewind", false), Some(MediaKeyAction::SeekBack));
        assert_eq!(map_media_key("Rewind", false), Some(MediaKeyAction::SeekBack));
        assert_eq!(map_media_key("MediaRewind", true), None);
        assert_eq!(map_media_key("MediaFastForward", false), Some(MediaKeyAction::SeekForward));
        assert_eq!(map_media_key("FastForward", false), Some(MediaKeyAction::SeekForward));
        assert_eq!(map_media_key("FastForward", true), None);
        assert_eq!(map_media_key("s", false), Some(MediaKeyAction::SkipSegment));
        assert_eq!(map_media_key("S", false), Some(MediaKeyAction::SkipSegment));
        assert_eq!(map_media_key("s", true), None);
        assert_eq!(map_media_key("[", false), Some(MediaKeyAction::PrevChapter));
        assert_eq!(map_media_key("]", false), Some(MediaKeyAction::NextChapter));
        assert_eq!(map_media_key("[", true), None);
        assert_eq!(map_media_key("]", true), None);

        // Channel zapping is live-only.
        assert_eq!(map_media_key("ChannelUp", true), Some(MediaKeyAction::ChannelUp));
        assert_eq!(map_media_key("PageUp", true), Some(MediaKeyAction::ChannelUp));
        assert_eq!(map_media_key("ChannelDown", true), Some(MediaKeyAction::ChannelDown));
        assert_eq!(map_media_key("PageDown", true), Some(MediaKeyAction::ChannelDown));
        assert_eq!(map_media_key("ChannelUp", false), None);
        assert_eq!(map_media_key("PageUp", false), None);
        assert_eq!(map_media_key("ChannelDown", false), None);
        assert_eq!(map_media_key("PageDown", false), None);

        // Subtitles, stats, aspect, and shortcuts work on both.
        assert_eq!(map_media_key("c", false), Some(MediaKeyAction::ToggleSubtitles));
        assert_eq!(map_media_key("ClosedCaptionToggle", true), Some(MediaKeyAction::ToggleSubtitles));
        assert_eq!(map_media_key("i", false), Some(MediaKeyAction::ToggleStats));
        assert_eq!(map_media_key("Info", true), Some(MediaKeyAction::ToggleStats));
        assert_eq!(map_media_key("z", false), Some(MediaKeyAction::CycleAspect));
        assert_eq!(map_media_key("Z", true), Some(MediaKeyAction::CycleAspect));
        assert_eq!(map_media_key("?", false), Some(MediaKeyAction::ShowShortcuts));
        assert_eq!(map_media_key("?", true), Some(MediaKeyAction::ShowShortcuts));
        assert_eq!(map_media_key("UnknownKey", false), None);
    }

    #[test]
    fn double_tap_seek_chains_resets_and_ignores_center() {
        let mut dt = DoubleTapSeek::new();

        // First left tap arms the window but does not seek.
        assert_eq!(dt.on_tap(TapZone::Left, 100.0), None);
        // Second and third left taps within 320ms accumulate -1, -2, -3.
        assert_eq!(dt.on_tap(TapZone::Left, 300.0), Some(-1));
        assert_eq!(dt.on_tap(TapZone::Left, 500.0), Some(-2));
        assert_eq!(dt.on_tap(TapZone::Left, 820.0), Some(-3));

        // Window expiry resets chain.
        assert_eq!(dt.on_tap(TapZone::Left, 1200.0), None);
        assert_eq!(dt.on_tap(TapZone::Left, 1400.0), Some(-1));

        // Switching zones resets cleanly.
        assert_eq!(dt.on_tap(TapZone::Right, 1500.0), None);
        assert_eq!(dt.on_tap(TapZone::Right, 1700.0), Some(1));
        assert_eq!(dt.on_tap(TapZone::Right, 1900.0), Some(2));

        // Center tap always returns None and clears state.
        assert_eq!(dt.on_tap(TapZone::Center, 1950.0), None);
        assert_eq!(dt.on_tap(TapZone::Right, 2000.0), None);
    }

    #[test]
    fn speed_step_and_quick_boost_round_trip() {
        assert_eq!(step_speed(1.0, 1), 1.25);
        assert_eq!(step_speed(1.0, -1), 0.75);
        assert_eq!(step_speed(2.0, 1), 2.0);
        assert_eq!(step_speed(0.5, -1), 0.5);

        let mut prev = None;
        assert_eq!(toggle_quick_boost(1.25, &mut prev), 2.0);
        assert_eq!(prev, Some(1.25));
        assert_eq!(toggle_quick_boost(2.0, &mut prev), 1.25);
        assert_eq!(prev, None);
        // If already at 2.0 with no prior saved rate, falls back to 1.0.
        assert_eq!(toggle_quick_boost(2.0, &mut prev), 1.0);
    }

    #[test]
    fn clamp_chapter_seek_ms_only_clamps_when_duration_is_positive() {
        // Unknown / zero / NaN duration must NOT clamp the chapter target down to 0.
        assert_eq!(clamp_chapter_seek_ms(120_000.0, 0.0), 120_000.0);
        assert_eq!(clamp_chapter_seek_ms(120_000.0, -5.0), 120_000.0);
        assert_eq!(clamp_chapter_seek_ms(120_000.0, f64::NAN), 120_000.0);
        // Negative / NaN target floors at 0.
        assert_eq!(clamp_chapter_seek_ms(-100.0, 0.0), 0.0);
        assert_eq!(clamp_chapter_seek_ms(f64::NAN, 100.0), 0.0);
        // Positive duration clamps 500ms before EOF while leaving earlier chapters exact.
        assert_eq!(clamp_chapter_seek_ms(60_000.0, 120.0), 60_000.0);
        assert_eq!(clamp_chapter_seek_ms(125_000.0, 120.0), 119_500.0);
    }
}
