//! Web `<audio>` music queue (`wasm32`) implementing the same command and state contract as
//! `src/music/desktop.rs` and `MusicPlayer.java`.
//!
//! Routes HLS audio manifests through `crate::player::shaka::Player` when the browser does not
//! support native HLS (mirroring `src/player/web.rs`), and surfaces `audio.play()` Promise
//! rejections through `music::on_state`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use serde_json::{Value as JsonValue, json};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{HtmlAudioElement, HtmlMediaElement};

use crate::music::{Repeat, next_index, prev_index, repeat_from_code};
use crate::player::shaka;

#[derive(Clone)]
struct TrackItem {
    url: String,
    duration_ms: f64,
    hls: bool,
}

struct State {
    tracks: Vec<TrackItem>,
    index: usize,
    repeat: Repeat,
    loaded: bool,
    ended: bool,
    buffering: bool,
    failed_in_a_row: usize,
    error: String,
}

impl Default for State {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            index: 0,
            repeat: Repeat::Off,
            loaded: false,
            ended: false,
            buffering: false,
            failed_in_a_row: 0,
            error: String::new(),
        }
    }
}

struct WebMusic {
    audio: HtmlAudioElement,
    shaka: Rc<RefCell<Option<shaka::Player>>>,
    generation: Rc<Cell<u64>>,
    state: Rc<RefCell<State>>,
    _listeners: Vec<Closure<dyn FnMut()>>,
}

thread_local! {
    static PLAYER: RefCell<Option<WebMusic>> = const { RefCell::new(None) };
}

fn is_hls_url(url: &str) -> bool {
    let base = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    base.ends_with(".m3u8") || base.contains("/hls/")
}

fn native_hls(audio: &HtmlAudioElement) -> bool {
    let agent = web_sys::window()
        .and_then(|window| window.navigator().user_agent().ok())
        .unwrap_or_default();
    !audio.can_play_type("application/vnd.apple.mpegurl").is_empty()
        && !agent.contains("Chrome")
        && !agent.contains("Android")
}

fn snapshot_of(audio: &HtmlAudioElement, state: &State) -> JsonValue {
    let finite = |v: f64| if v.is_finite() { v } else { 0.0 };
    let position_ms = (finite(audio.current_time()) * 1000.0).max(0.0);
    let track_dur = state.tracks.get(state.index).map_or(0.0, |t| t.duration_ms);
    let audio_dur = (finite(audio.duration()) * 1000.0).max(0.0);
    let duration_ms = if track_dur > 0.0 { track_dur } else { audio_dur };
    let playing = state.loaded && !audio.paused() && !state.ended && state.error.is_empty();
    json!({
        "index": state.index,
        "position": position_ms,
        "duration": duration_ms,
        "playing": playing,
        "buffering": state.buffering && playing,
        "ended": state.ended,
        "error": state.error,
        "loaded": state.loaded,
    })
}

fn emit(audio: &HtmlAudioElement, state: &Rc<RefCell<State>>) {
    let snap = snapshot_of(audio, &state.borrow());
    crate::music::on_state(&snap);
}

fn destroy_shaka(shaka_slot: &Rc<RefCell<Option<shaka::Player>>>) {
    if let Some(player) = shaka_slot.borrow_mut().take() {
        spawn_local(async move {
            let _ = player.destroy().await;
        });
    }
}

fn start_audio(
    audio: &HtmlAudioElement,
    state: &Rc<RefCell<State>>,
    generation: &Rc<Cell<u64>>,
    expected_gen: u64,
) {
    if let Ok(promise) = audio.play() {
        let (audio, state, generation) = (audio.clone(), state.clone(), generation.clone());
        spawn_local(async move {
            if let Err(reason) = JsFuture::from(promise).await {
                if generation.get() != expected_gen {
                    return;
                }
                let name = js_sys::Reflect::get(&reason, &"name".into())
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_default();
                let msg = js_sys::Reflect::get(&reason, &"message".into())
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_default();
                if name == "AbortError" {
                    return;
                }
                let label = if name == "NotAllowedError" {
                    "Playback blocked by browser autoplay policy — press Play to start.".to_owned()
                } else if !msg.is_empty() {
                    msg
                } else {
                    "Audio playback failed.".to_owned()
                };
                {
                    let mut st = state.borrow_mut();
                    st.buffering = false;
                    st.error = label;
                }
                emit(&audio, &state);
            }
        });
    }
}

fn load_index(
    audio: &HtmlAudioElement,
    shaka_slot: &Rc<RefCell<Option<shaka::Player>>>,
    generation: &Rc<Cell<u64>>,
    state: &Rc<RefCell<State>>,
    index: usize,
    play: bool,
) {
    let track = {
        let mut s = state.borrow_mut();
        if index >= s.tracks.len() {
            return;
        }
        s.index = index;
        s.ended = false;
        s.error.clear();
        s.buffering = play;
        s.tracks[index].clone()
    };
    let next_gen = generation.get().wrapping_add(1);
    generation.set(next_gen);
    destroy_shaka(shaka_slot);

    let use_hls = track.hls || is_hls_url(&track.url);
    if !use_hls || native_hls(audio) {
        audio.set_src(&track.url);
        audio.load();
        if play {
            start_audio(audio, state, generation, next_gen);
        } else {
            let _ = audio.pause();
        }
        emit(audio, state);
        return;
    }

    let can_native_fallback = !audio.can_play_type("application/vnd.apple.mpegurl").is_empty();
    let (audio, shaka_slot, generation, state) = (
        audio.clone(),
        shaka_slot.clone(),
        generation.clone(),
        state.clone(),
    );
    emit(&audio, &state);
    spawn_local(async move {
        if shaka::ensure_loaded().await && shaka::is_browser_supported() {
            if generation.get() != next_gen {
                return;
            }
            shaka::install_polyfills();
            let player = shaka::Player::new();
            let (err_audio, err_state, err_gen) = (audio.clone(), state.clone(), generation.clone());
            let on_error = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
                if err_gen.get() != next_gen {
                    return;
                }
                let detail = js_sys::Reflect::get(&event, &"detail".into()).unwrap_or(JsValue::UNDEFINED);
                let code = js_sys::Reflect::get(&detail, &"code".into())
                    .ok()
                    .and_then(|c| c.as_f64());
                {
                    let mut st = err_state.borrow_mut();
                    st.buffering = false;
                    st.error = format!(
                        "Audio stream failed{}",
                        code.map(|c| format!(" (Shaka error {c})")).unwrap_or_default()
                    );
                }
                emit(&err_audio, &err_state);
            });
            player.add_event_listener("error", &on_error);
            on_error.forget();
            *shaka_slot.borrow_mut() = Some(player.clone().unchecked_into());
            let media: &HtmlMediaElement = audio.as_ref();
            let result = async {
                player.attach(media).await?;
                player.load(&track.url, JsValue::UNDEFINED).await
            }
            .await;
            if generation.get() != next_gen {
                let _ = player.destroy().await;
                return;
            }
            match result {
                Ok(_) => {
                    if play {
                        start_audio(&audio, &state, &generation, next_gen);
                    }
                }
                Err(_) => {
                    {
                        let mut st = state.borrow_mut();
                        st.buffering = false;
                        st.error = "The audio stream could not be loaded.".to_owned();
                    }
                    emit(&audio, &state);
                }
            }
        } else if can_native_fallback {
            if generation.get() != next_gen {
                return;
            }
            audio.set_src(&track.url);
            audio.load();
            if play {
                start_audio(&audio, &state, &generation, next_gen);
            }
        } else {
            {
                let mut st = state.borrow_mut();
                st.buffering = false;
                st.error = "This browser cannot play HLS audio.".to_owned();
            }
            emit(&audio, &state);
        }
    });
}

impl WebMusic {
    fn new() -> Option<Self> {
        let audio = HtmlAudioElement::new().ok()?;
        let shaka: Rc<RefCell<Option<shaka::Player>>> = Rc::default();
        let generation: Rc<Cell<u64>> = Rc::default();
        let state = Rc::new(RefCell::new(State::default()));
        let mut listeners: Vec<Closure<dyn FnMut()>> = Vec::new();

        let attach = |event: &str, f: Closure<dyn FnMut()>, listeners: &mut Vec<Closure<dyn FnMut()>>| {
            let _ = audio.add_event_listener_with_callback(event, f.as_ref().unchecked_ref());
            listeners.push(f);
        };

        for event in ["timeupdate", "loadedmetadata", "play", "pause"] {
            let (a, s) = (audio.clone(), state.clone());
            attach(event, Closure::new(move || emit(&a, &s)), &mut listeners);
        }
        {
            let (a, s) = (audio.clone(), state.clone());
            attach(
                "waiting",
                Closure::new(move || {
                    s.borrow_mut().buffering = true;
                    emit(&a, &s);
                }),
                &mut listeners,
            );
        }
        {
            let (a, s) = (audio.clone(), state.clone());
            attach(
                "playing",
                Closure::new(move || {
                    {
                        let mut st = s.borrow_mut();
                        st.buffering = false;
                        st.failed_in_a_row = 0;
                        st.error.clear();
                    }
                    emit(&a, &s);
                }),
                &mut listeners,
            );
        }
        {
            let (a, sh, g, s) = (audio.clone(), shaka.clone(), generation.clone(), state.clone());
            attach(
                "ended",
                Closure::new(move || {
                    let next = {
                        let st = s.borrow();
                        next_index(st.index, st.tracks.len(), st.repeat)
                    };
                    if let Some(next_idx) = next {
                        load_index(&a, &sh, &g, &s, next_idx, true);
                    } else {
                        {
                            let mut st = s.borrow_mut();
                            st.ended = true;
                            st.buffering = false;
                        }
                        emit(&a, &s);
                    }
                }),
                &mut listeners,
            );
        }
        {
            let (a, sh, g, s) = (audio.clone(), shaka.clone(), generation.clone(), state.clone());
            attach(
                "error",
                Closure::new(move || {
                    let skip = {
                        let mut st = s.borrow_mut();
                        st.error = "No stream was found for this track.".to_owned();
                        st.buffering = false;
                        st.failed_in_a_row += 1;
                        if st.failed_in_a_row < st.tracks.len() {
                            next_index(st.index, st.tracks.len(), st.repeat)
                                .filter(|&idx| idx != st.index)
                        } else {
                            st.ended = true;
                            None
                        }
                    };
                    if let Some(next_idx) = skip {
                        load_index(&a, &sh, &g, &s, next_idx, true);
                    } else {
                        emit(&a, &s);
                    }
                }),
                &mut listeners,
            );
        }

        Some(Self {
            audio,
            shaka,
            generation,
            state,
            _listeners: listeners,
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
                    let hls = item.get("hls").and_then(JsonValue::as_bool).unwrap_or(false);
                    Some(TrackItem { url, duration_ms, hls })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn command(name: &str, args: &JsonValue) {
    PLAYER.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.is_none() {
            *guard = WebMusic::new();
        }
        let Some(player) = guard.as_ref() else { return };
        let audio = &player.audio;
        let shaka_slot = &player.shaka;
        let generation = &player.generation;
        let state = &player.state;
        match name {
            "setQueue" => {
                let tracks = parse_tracks(args);
                if tracks.is_empty() {
                    generation.set(generation.get().wrapping_add(1));
                    destroy_shaka(shaka_slot);
                    let _ = audio.pause();
                    let _ = audio.remove_attribute("src");
                    *state.borrow_mut() = State::default();
                    return;
                }
                let index = (args.get("index").and_then(JsonValue::as_u64).unwrap_or(0) as usize)
                    .min(tracks.len() - 1);
                let play = args.get("play").and_then(JsonValue::as_bool).unwrap_or(true);
                {
                    let mut st = state.borrow_mut();
                    st.tracks = tracks;
                    st.loaded = true;
                    st.failed_in_a_row = 0;
                }
                load_index(audio, shaka_slot, generation, state, index, play);
            }
            "replaceQueue" => {
                let tracks = parse_tracks(args);
                if tracks.is_empty() {
                    return;
                }
                let index = (args.get("index").and_then(JsonValue::as_u64).unwrap_or(0) as usize)
                    .min(tracks.len() - 1);
                {
                    let mut st = state.borrow_mut();
                    st.tracks = tracks;
                    st.index = index;
                    st.loaded = true;
                }
                emit(audio, state);
            }
            "play" => {
                let reload = {
                    let st = state.borrow();
                    st.ended.then_some(st.index)
                };
                if let Some(idx) = reload {
                    load_index(audio, shaka_slot, generation, state, idx, true);
                } else {
                    state.borrow_mut().error.clear();
                    let cur_gen = generation.get();
                    start_audio(audio, state, generation, cur_gen);
                    emit(audio, state);
                }
            }
            "pause" => {
                let _ = audio.pause();
                emit(audio, state);
            }
            "seek" => {
                let ms = args.get("ms").and_then(JsonValue::as_f64).unwrap_or(0.0).max(0.0);
                audio.set_current_time(ms / 1000.0);
                emit(audio, state);
            }
            "skipTo" => {
                let index = args.get("index").and_then(JsonValue::as_u64).unwrap_or(0) as usize;
                load_index(audio, shaka_slot, generation, state, index, true);
            }
            "next" => {
                let next = {
                    let st = state.borrow();
                    if st.index + 1 < st.tracks.len() {
                        Some(st.index + 1)
                    } else if st.repeat != Repeat::Off && !st.tracks.is_empty() {
                        Some(0)
                    } else {
                        None
                    }
                };
                if let Some(idx) = next {
                    load_index(audio, shaka_slot, generation, state, idx, true);
                }
            }
            "previous" => {
                if audio.current_time() * 1000.0 > 3_000.0 {
                    audio.set_current_time(0.0);
                    emit(audio, state);
                    return;
                }
                let prev = {
                    let st = state.borrow();
                    prev_index(st.index, st.tracks.len(), st.repeat)
                };
                if let Some(idx) = prev {
                    load_index(audio, shaka_slot, generation, state, idx, true);
                } else {
                    audio.set_current_time(0.0);
                    emit(audio, state);
                }
            }
            "repeat" | "setRepeat" => {
                let mode = if let Some(code) = args.get("mode").and_then(JsonValue::as_i64) {
                    repeat_from_code(code)
                } else {
                    match args.get("mode").and_then(JsonValue::as_str).unwrap_or("off") {
                        "all" | "All" => Repeat::All,
                        "one" | "One" => Repeat::One,
                        _ => Repeat::Off,
                    }
                };
                state.borrow_mut().repeat = mode;
            }
            "volume" => {
                let vol = args
                    .get("volume")
                    .and_then(JsonValue::as_f64)
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0);
                audio.set_volume(vol);
            }
            "close" | "clear" => {
                generation.set(generation.get().wrapping_add(1));
                destroy_shaka(shaka_slot);
                let _ = audio.pause();
                let _ = audio.remove_attribute("src");
                audio.load();
                *state.borrow_mut() = State::default();
                emit(audio, state);
            }
            _ => {}
        }
    });
}
