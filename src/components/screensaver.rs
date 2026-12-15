//! Idle ambient screensaver: dims the screen into a slideshow of already-fetched Home backdrops
//! with a subtle clock, title, and release year. Dismisses immediately on any key press or tap.

use std::cell::Cell;
use std::collections::HashSet;
use std::time::Duration;

use nsh_base::theme;
use nsh_core::keyboard::KeyEvent;
use nsh_core::prelude::*;

use crate::ui::tokens::scrim;

/// How often the screensaver checks idle time (seconds).
const IDLE_POLL_SECS: u64 = 5;
/// How long each backdrop stays visible before advancing (seconds).
const SLIDE_INTERVAL_SECS: u64 = 20;
/// Maximum number of cached Home backdrops to retain for the slideshow.
const MAX_BACKDROPS: usize = 24;

/// One backdrop slide reused from already-fetched Home items (zero extra network requests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreensaverItem {
    pub title: String,
    pub year: Option<String>,
    pub backdrop_url: String,
}

/// Pure, unit-testable screensaver activation and slide progression logic.
pub struct ScreensaverState;

impl ScreensaverState {
    /// Returns `true` when idle time has reached `threshold_mins`, no video is playing,
    /// and at least one backdrop slide is available.
    pub fn should_activate(
        idle_secs: u64,
        threshold_mins: Option<u32>,
        video_playing: bool,
        backdrop_count: usize,
    ) -> bool {
        let Some(mins) = threshold_mins.filter(|&m| m > 0) else {
            return false;
        };
        if video_playing || backdrop_count == 0 {
            return false;
        }
        idle_secs >= u64::from(mins) * 60
    }

    /// Returns the next slide index, wrapping cleanly to `0` at the end (or `0` when empty).
    pub fn next_slide_index(current: usize, count: usize) -> usize {
        if count == 0 {
            0
        } else {
            (current + 1) % count
        }
    }
}

thread_local! {
    static LAST_ACTIVITY_MS: Cell<f64> = const { Cell::new(0.0) };
}

/// Pure, deduplicated bounded backdrop cache so session switches clear cleanly and are unit-testable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackdropCache {
    items: Vec<ScreensaverItem>,
}

impl BackdropCache {
    pub fn register(&mut self, incoming: Vec<ScreensaverItem>) {
        if incoming.is_empty() {
            return;
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut merged = Vec::with_capacity(MAX_BACKDROPS);
        for item in incoming.into_iter().chain(self.items.iter().cloned()) {
            if item.backdrop_url.is_empty() || !seen.insert(item.backdrop_url.clone()) {
                continue;
            }
            merged.push(item);
            if merged.len() >= MAX_BACKDROPS {
                break;
            }
        }
        self.items = merged;
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get_wrapped(&self, index: usize) -> Option<ScreensaverItem> {
        if self.is_empty() {
            None
        } else {
            Some(self.items[index % self.items.len()].clone())
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Active(bool);

fn ensure_activity_initialized() -> f64 {
    let now = nsh_core::time::unix_ms();
    LAST_ACTIVITY_MS.with(|ts| {
        if ts.get() <= 0.0 {
            ts.set(now);
            now
        } else {
            ts.get()
        }
    })
}

/// Registers already-fetched Home backdrops for the idle screensaver (deduplicated, capped).
pub fn register_backdrops(items: Vec<ScreensaverItem>) {
    if items.is_empty() {
        return;
    }
    global::<BackdropCache>().update(|cache| cache.register(items));
}

/// Clears cached backdrops and deactivates the screensaver (called on session switch / shell cleanup)
/// so another profile's titles and artwork are never shown.
pub fn clear_backdrops() {
    global::<BackdropCache>().update(BackdropCache::clear);
    let active = global::<Active>();
    if active.with_untracked(|a| a.0) {
        active.set(Active(false));
    }
    LAST_ACTIVITY_MS.with(|ts| ts.set(nsh_core::time::unix_ms()));
}

/// Records user activity (key, pointer, scroll, or navigation) and dismisses the screensaver if active.
pub fn note_activity() {
    LAST_ACTIVITY_MS.with(|ts| ts.set(nsh_core::time::unix_ms()));
    let active = global::<Active>();
    if active.with_untracked(|a| a.0) {
        active.set(Active(false));
    }
}

fn current_clock() -> String {
    chrono::Local::now().format("%H:%M").to_string()
}

/// Hosts the idle ambient screensaver in the shell. Only activates when
/// `settings().screensaver_minutes` is enabled and no video player is open.
pub fn screensaver_host() -> impl IntoElement {
    note_activity();
    // Back / Escape dismisses the screensaver without propagating to underlying navigation.
    crate::back::on_back(|| {
        if global::<Active>().with_untracked(|a| a.0) {
            note_activity();
            true
        } else {
            false
        }
    });
    // Immediately deactivate whenever disabled in settings or when the video player opens.
    effect(|| {
        let enabled = crate::settings::settings().screensaver_minutes.is_some();
        let playing = crate::pages::player::is_open();
        if !enabled || playing {
            untracked(|| {
                let active = global::<Active>();
                if active.with_untracked(|a| a.0) {
                    active.set(Active(false));
                }
                if playing {
                    LAST_ACTIVITY_MS.with(|ts| ts.set(nsh_core::time::unix_ms()));
                }
            });
        }
    });
    // Poll idle duration while the shell lives.
    let owner = Owner::current();
    spawn(async move {
        loop {
            timer(Duration::from_secs(IDLE_POLL_SECS)).await;
            if !owner.is_live() {
                break;
            }
            owner.run(|| {
                let threshold = untracked(crate::settings::settings).screensaver_minutes;
                let video_playing = crate::pages::player::is_open_untracked();
                if video_playing {
                    LAST_ACTIVITY_MS.with(|ts| ts.set(nsh_core::time::unix_ms()));
                    return;
                }
                let last = ensure_activity_initialized();
                let idle_secs = ((nsh_core::time::unix_ms() - last).max(0.0) / 1000.0) as u64;
                let count = global::<BackdropCache>().with_untracked(BackdropCache::len);
                let want = ScreensaverState::should_activate(idle_secs, threshold, video_playing, count);
                let active = global::<Active>();
                if active.with_untracked(|a| a.0) != want {
                    active.set(Active(want));
                }
            });
        }
    });

    when(
        || global::<Active>().get().0 && !crate::pages::player::is_open(),
        screensaver_overlay,
    )
}

fn screensaver_overlay() -> impl IntoElement {
    let overlay_ref = element_ref();
    let slide_index = signal(0usize);
    let clock_text = signal(current_clock());

    // Preserve TV focus target while screensaver is mounted and restore on dismiss.
    let entry_id = crate::tv_focus::push_sheet_return(None);
    cleanup(move || {
        crate::tv_focus::remove_sheet_return(entry_id);
    });

    set_timeout(Duration::from_millis(50), move || overlay_ref.focus());

    let owner = Owner::current();
    spawn(async move {
        loop {
            timer(Duration::from_secs(SLIDE_INTERVAL_SECS)).await;
            if !owner.is_live() {
                break;
            }
            owner.run(|| {
                let count = global::<BackdropCache>().with_untracked(BackdropCache::len);
                slide_index.update(|idx| *idx = ScreensaverState::next_slide_index(*idx, count));
                clock_text.set(current_clock());
            });
        }
    });

    let current_slide = computed(move || {
        let idx = slide_index.get();
        global::<BackdropCache>().with(|cache| cache.get_wrapped(idx))
    });

    view()
        .element_ref(&overlay_ref)
        .test_id("screensaver")
        .absolute()
        .inset_0()
        .bg(theme().background)
        .focusable(true)
        .pointer_events(PointerEvents::Auto)
        .capture_keys(crate::tv_focus::capture(&["up", "down", "left", "right", "enter", "escape"]))
        .on_key_down(|_: &KeyEvent| note_activity())
        .on_press(note_activity)
        .child(dynamic(move || match current_slide.get() {
            Some(slide) => view()
                .absolute()
                .inset_0()
                .child(
                    image(slide.backdrop_url)
                        .absolute()
                        .inset_0()
                        .object_fit(ResizeMode::Cover)
                        .opacity(0.55),
                )
                .child(
                    view()
                        .absolute()
                        .inset_0()
                        .bg_linear_to_t()
                        .gradient_from(theme().background.opacity(0.92))
                        .gradient_to(scrim().opacity(0.25)),
                )
                .child(
                    view()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .flex_row()
                        .items_end()
                        .justify_between()
                        .px_8()
                        .pb_safe_area_plus(px(36.0))
                        .gap_6()
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap_1()
                                .child(
                                    text(slide.title)
                                        .text_3xl()
                                        .font_weight(FontWeight::BOLD)
                                        .number_of_lines(1)
                                        .text_color(theme().foreground),
                                )
                                .child(slide.year.map(|year| {
                                    text(year)
                                        .text_lg()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme().muted_foreground)
                                })),
                        )
                        .child(
                            text(move || SharedString::from(clock_text.get()))
                                .text_4xl()
                                .font_weight(FontWeight::MEDIUM)
                                .tabular_nums()
                                .text_color(theme().foreground.opacity(0.85)),
                        ),
                )
                .into_element(),
            None => view().into_element(),
        }))
}

#[cfg(test)]
mod tests {
    use super::{BackdropCache, ScreensaverItem, ScreensaverState};

    #[test]
    fn backdrop_cache_register_deduplicates_and_clears_on_session_switch() {
        let mut cache = BackdropCache::default();
        assert!(cache.is_empty());
        assert_eq!(cache.get_wrapped(0), None);

        cache.register(vec![
            ScreensaverItem {
                title: "Movie A".into(),
                year: Some("2025".into()),
                backdrop_url: "https://server/a.jpg".into(),
            },
            ScreensaverItem {
                title: "Duplicate".into(),
                year: None,
                backdrop_url: "https://server/a.jpg".into(),
            },
            ScreensaverItem {
                title: "Empty URL".into(),
                year: None,
                backdrop_url: String::new(),
            },
        ]);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get_wrapped(0).map(|s| s.title), Some("Movie A".to_owned()));

        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.get_wrapped(0), None);
        assert!(!ScreensaverState::should_activate(900, Some(5), false, cache.len()));
    }

    #[test]
    fn screensaver_activation_threshold() {
        // Off (None) or zero never activates.
        assert!(!ScreensaverState::should_activate(600, None, false, 5));
        assert!(!ScreensaverState::should_activate(600, Some(0), false, 5));

        // Just below threshold stays off; at/above threshold activates.
        assert!(!ScreensaverState::should_activate(299, Some(5), false, 5));
        assert!(ScreensaverState::should_activate(300, Some(5), false, 5));
        assert!(ScreensaverState::should_activate(900, Some(15), false, 1));
    }

    #[test]
    fn screensaver_suppressed_while_video_playing_or_without_backdrops() {
        assert!(!ScreensaverState::should_activate(3600, Some(5), true, 10));
        assert!(!ScreensaverState::should_activate(3600, Some(5), false, 0));
        assert!(!ScreensaverState::should_activate(3600, Some(5), true, 0));
    }

    #[test]
    fn screensaver_slide_index_wraps_around() {
        assert_eq!(ScreensaverState::next_slide_index(0, 0), 0);
        assert_eq!(ScreensaverState::next_slide_index(3, 0), 0);
        assert_eq!(ScreensaverState::next_slide_index(0, 1), 0);
        assert_eq!(ScreensaverState::next_slide_index(0, 4), 1);
        assert_eq!(ScreensaverState::next_slide_index(1, 4), 2);
        assert_eq!(ScreensaverState::next_slide_index(3, 4), 0);
        assert_eq!(ScreensaverState::next_slide_index(7, 4), 0);
    }
}
