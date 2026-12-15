//! What Play asks before it plays (Remux's `PlayButton`): which version of a film or episode,
//! also when there is one (the viewer sees what plays); and, where there are Chromecasts, a part
//! of its own to cast with (Remux's `CastSheet`).

use nsh_base::{button, theme};
use nsh_core::prelude::*;
use nsh_icon::labeled_icon;
use nsh_icon_phosphor::Phosphor;

use crate::media::{Media, MediaSource, MediaType};
use crate::player::badges::{available_filters, matches_filters, source_badges, Badge, BadgeTone, SourceFilter};
use crate::ui::{self, tokens::{glass, is_tv, motion, positive, rating_star}};

/// The title whose versions are asked about, and its versions once they are in.
#[derive(Clone, Default, PartialEq)]
struct Choosing(Option<(Media, Option<Vec<MediaSource>>)>);

/// What the version is chosen for: to play it (`false`), or to download it. While a download
/// starts the sheet waits; when it can't, why shows in it.
#[derive(Clone, Default, PartialEq)]
struct ForDownload {
    on: bool,
    starting: bool,
    error: Option<String>,
}

/// Whether the sheet of Chromecasts is open.
#[derive(Clone, Copy, Default, PartialEq)]
struct CastOpen(bool);

/// Always opens the version picker sheet for `media`, even when `auto_play_best` is enabled.
pub fn choose_version(media: Media) {
    let _ = crate::pages::player::begin_playback_intent();
    global::<ForDownload>().set(ForDownload::default());
    let choosing = global::<Choosing>();
    choosing.set(Choosing(Some((media.clone(), None))));
    // Not under what asked (the item menu closes at once, which would end it).
    crate::account::spawn_for_app(async move {
        // The device cast to is asked as itself: the server sorts the versions by what it plays.
        let server = untracked(crate::cast::playback_server).unwrap_or_else(crate::hooks::server);
        let versions = server.media_sources(media.id).await.unwrap_or_default();
        // Closed meanwhile, or another title asked about.
        if choosing.with_untracked(|choosing| choosing.0.as_ref().map(|(m, _)| m.id)) != Some(media.id) {
            return;
        }
        if versions.is_empty() {
            choosing.set(Choosing(None));
            crate::pages::player::play(media);
        } else {
            choosing.set(Choosing(Some((media, Some(versions)))));
        }
    });
}

/// Plays `media`: a film or an episode after its version is chosen (or immediately with the
/// top-ranked version when `auto_play_best` is enabled), anything else at once.
pub fn play_with_choice(media: Media) {
    // A download plays from the device: its one version, without asking the server.
    if !matches!(media.media_type, MediaType::Movie | MediaType::Episode) || crate::downloads::playable(media.id).is_some() {
        crate::pages::player::play(media);
        return;
    }
    if untracked(crate::settings::settings).auto_play_best {
        let ticket = crate::pages::player::begin_playback_intent();
        crate::account::spawn_for_app(async move {
            let server = untracked(crate::cast::playback_server).unwrap_or_else(crate::hooks::server);
            let versions = server.media_sources(media.id).await.unwrap_or_default();
            if !crate::pages::player::is_playback_intent_current(ticket) {
                return;
            }
            if let Some(first) = crate::player::failover::pick_binge_source(media.series_id, &versions) {
                if let Some(series_id) = media.series_id {
                    crate::player::failover::remember_binge_signature(series_id, &first);
                }
                crate::pages::player::play_source_with_queue(media, first, versions);
            } else {
                crate::pages::player::play(media);
            }
        });
        return;
    }
    choose_version(media);
}

/// Downloads `media` after its version is chosen, as Play asks it (`downloads`).
pub fn download_with_choice(media: Media) {
    let _ = crate::pages::player::begin_playback_intent();
    global::<ForDownload>().set(ForDownload { on: true, ..Default::default() });
    let choosing = global::<Choosing>();
    choosing.set(Choosing(Some((media.clone(), None))));
    // Not under what asked (the item menu closes at once, which would end it).
    crate::account::spawn_for_app(async move {
        let versions = crate::hooks::server().media_sources(media.id).await.unwrap_or_default();
        if choosing.with_untracked(|choosing| choosing.0.as_ref().map(|(m, _)| m.id)) != Some(media.id) {
            return;
        }
        choosing.set(Choosing(Some((media, Some(versions)))));
    });
}

/// Starts the download of `source` of `media`; the sheet closes when it started.
fn start_download(media: Media, source: MediaSource) {
    let (choosing, purpose) = (global::<Choosing>(), global::<ForDownload>());
    purpose.update(|purpose| {
        purpose.starting = true;
        purpose.error = None;
    });
    crate::account::spawn_for_app(async move {
        let result = crate::downloads::start(crate::hooks::server(), media, Some(source.id)).await;
        purpose.update(|purpose| purpose.starting = false);
        match result {
            Ok(()) => choosing.set(Choosing(None)),
            Err(why) => purpose.update(|purpose| purpose.error = Some(format!("Could not download it: {why}"))),
        }
    });
}

/// Opens the sheet of Chromecasts.
pub fn open_cast_sheet() {
    global::<CastOpen>().set(CastOpen(true));
}

/// Whether there is a Chromecast to cast to (or one cast to): Play has its cast part then.
pub fn can_cast() -> bool {
    !is_tv() && crate::cast::hub().with(|hub| !hub.devices.is_empty() || hub.active.is_some())
}

fn toggle_filter(active: Signal<Vec<SourceFilter>>, filter: SourceFilter) {
    active.update(|list| {
        if let Some(pos) = list.iter().position(|f| *f == filter) {
            list.remove(pos);
        } else {
            if filter == SourceFilter::FourK {
                list.retain(|f| *f != SourceFilter::Hd1080);
            } else if filter == SourceFilter::Hd1080 {
                list.retain(|f| *f != SourceFilter::FourK);
            }
            list.push(filter);
        }
    });
}

fn filter_chips(filters: Vec<SourceFilter>, active: Signal<Vec<SourceFilter>>) -> View {
    view().flex_row().flex_wrap().gap_2().children(filters.into_iter().map(move |filter| {
        let label = filter.label();
        let chosen = move || active.with(|list| list.contains(&filter));
        button()
            .accessibility_label(label)
            .h(px(32.0))
            .px_3()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(move || if chosen() { theme().primary } else { glass() })
            .border_1()
            .border_color(theme().border)
            .transition_colors()
            .duration(motion::INSTANT)
            .active(|s| s.scale(motion::PRESS_SCALE))
            .focus_visible(|s| s.outline(px(3.0)).outline_offset(px(2.0)).outline_color(theme().ring))
            .on_press(move || toggle_filter(active, filter))
            .child(
                text(label)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || if chosen() { theme().primary_foreground } else { theme().foreground }),
            )
    }))
}

fn badge_pill(badge: Badge) -> View {
    let (bg, fg) = match badge.tone {
        BadgeTone::Highlight => (rating_star().opacity(0.20), rating_star()),
        BadgeTone::Accent => (positive().opacity(0.22), positive()),
        BadgeTone::Warn => (theme().destructive.opacity(0.20), theme().destructive),
        BadgeTone::Neutral => (theme().accent, theme().foreground),
        BadgeTone::Muted => (theme().muted, theme().muted_foreground),
    };
    view()
        .px_2()
        .py(px(2.0))
        .rounded_full()
        .bg(bg)
        .child(text(badge.label).text_xs().font_weight(FontWeight::MEDIUM).text_color(fg))
}

fn version_row(me: Option<ElementRef>, source: &MediaSource, on_press: impl Fn() + 'static) -> AnyElement {
    let title = source.title();
    let badges = source_badges(source);
    if badges.is_empty() {
        let detail = source.subtitle().filter(|detail| *detail != title);
        return ui::menu_choice_at(me, title, detail, false, on_press);
    }
    let title: SharedString = title.into();
    let row = button();
    let row = match me {
        Some(me) => row.element_ref(&me),
        None => row,
    };
    row
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .min_h(px(56.0))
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
        .on_press(on_press)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_1()
                .child(text(title).number_of_lines(1).text_size(px(17.0)).font_weight(FontWeight::SEMIBOLD))
                .child(view().flex_row().flex_wrap().gap_1().children(badges.into_iter().map(badge_pill))),
        )
        .into_element()
}

/// The sheets, once for the app: in the shell.
pub fn play_choice_host() -> impl IntoElement {
    let choosing = global::<Choosing>();
    let versions_open = signal(false);
    effect(move || versions_open.set(choosing.with(|choosing| choosing.0.is_some())));
    effect(move || {
        if !versions_open.get() {
            untracked(|| {
                if choosing.with_untracked(|choosing| choosing.0.is_some()) {
                    choosing.set(Choosing(None));
                }
            });
        }
    });
    let cast_open = signal(false);
    effect(move || cast_open.set(global::<CastOpen>().get().0));
    effect(move || {
        if !cast_open.get() {
            untracked(|| global::<CastOpen>().set(CastOpen(false)));
        }
    });
    view()
        .child(ui::sheet(versions_open, "Version", move || {
            let Some((media, versions)) = choosing.with(|choosing| choosing.0.clone()) else {
                return view().into_element();
            };
            let purpose = global::<ForDownload>().get();
            let download = purpose.on;
            if purpose.starting {
                return view().items_center().gap_3().py_6().child(ui::spinner()).child(ui::menu_note("Starting the download…")).into_element();
            }
            match versions {
                None => view().items_center().py_6().child(ui::spinner()).into_element(),
                Some(versions) if versions.is_empty() && download => ui::menu_note("The server lists no version of it to download.").into_element(),
                Some(versions) => {
                    // The keys on the first version, once they are there (the sheet put them on
                    // its close button while they loaded, and the page under it took them back).
                    let first = element_ref();
                    if crate::ui::tokens::keys_now() {
                        set_timeout(std::time::Duration::from_millis(150), move || first.focus());
                    }
                    let filters = available_filters(&versions);
                    let active_filters = signal(Vec::<SourceFilter>::new());
                    let list = dynamic(move || {
                        let active = active_filters.get();
                        let filtered: Vec<MediaSource> = versions
                            .iter()
                            .filter(|source| matches_filters(source, &active))
                            .cloned()
                            .collect();
                        if filtered.is_empty() {
                            return ui::menu_note("No versions match the selected filters.").into_element();
                        }
                        let queue = filtered.clone();
                        ui::menu_group(
                            filtered
                                .into_iter()
                                .enumerate()
                                .map(|(at, source)| {
                                    let media = media.clone();
                                    let queue = queue.clone();
                                    let picked = source.clone();
                                    version_row((at == 0).then_some(first), &source, move || {
                                        if download {
                                            start_download(media.clone(), picked.clone());
                                        } else {
                                            choosing.set(Choosing(None));
                                            if let Some(series_id) = media.series_id {
                                                crate::player::failover::remember_binge_signature(series_id, &picked);
                                            }
                                            crate::pages::player::play_source_with_queue(media.clone(), picked.clone(), queue.clone());
                                        }
                                    })
                                })
                                .collect(),
                        )
                        .into_element()
                    });
                    let chips = (!filters.is_empty()).then(|| filter_chips(filters, active_filters));
                    if !download {
                        return view().gap_3().child(chips).child(list).into_element();
                    }
                    view()
                        .gap_3()
                        .child(ui::menu_note("Which version to download: the file as it is, to watch without a connection."))
                        .child(chips)
                        .child(list)
                        .child(purpose.error.map(ui::menu_note))
                        .into_element()
                }
            }
        }))
        .child(ui::sheet(cast_open, "Cast to", move || {
            let (devices, active) = crate::cast::hub().with(|hub| (hub.devices.clone(), hub.active.clone()));
            let mut content = view().gap_3();
            content = if devices.is_empty() {
                content.child(ui::menu_note("Looking for Chromecasts… Make sure one is on, and on the same network as this device."))
            } else {
                content.child(ui::menu_group(
                    devices
                        .into_iter()
                        .map(|device| {
                            let on = active.as_ref().map(|active| &active.id) == Some(&device.id);
                            let (name, model) = (device.name.clone(), Some(device.model.clone()).filter(|model| !model.is_empty()));
                            ui::menu_choice_checked(name, model, on, move || {
                                cast_open.set(false);
                                crate::cast::pick(device.clone());
                            })
                        })
                        .collect(),
                ))
            };
            if active.is_some() {
                content = content.child(ui::menu_group(vec![ui::menu_row(Some(Phosphor::X), "Stop casting", false, move || {
                    cast_open.set(false);
                    crate::cast::stop();
                })]));
            }
            content.into_element()
        }))
}

/// The cast part of Play: a round end to its right, lit while casting.
pub fn cast_part(height: f32) -> impl IntoElement {
    when(can_cast, move || {
        button()
            .h(px(height))
            .w(px(48.0))
            .items_center()
            .justify_center()
            .rounded_r(px(height / 2.0))
            .bg(theme().secondary)
            .text_color(move || if crate::cast::active().is_some() { theme().primary } else { theme().secondary_foreground })
            .accessibility_label("Cast to a Chromecast")
            .transition_transform()
            .duration(motion::FAST)
            .active(|s| s.opacity(0.8))
            .on_press(open_cast_sheet)
            .child(labeled_icon(move || if crate::cast::active().is_some() { Phosphor::ScreencastFill.src() } else { Phosphor::Screencast.src() }, "Cast").size(px(20.0)))
    })
}
