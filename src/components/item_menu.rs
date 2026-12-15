//! What can be done with a title, in a sheet (Remux's `CardMenu` and `PlaylistSheet`): mark it
//! watched, favorite it, put it on the watchlist (a Remux server), add it to a playlist, go to its
//! show; and first, as in Remux, play it. Opened by a long press on a card, and by the hero's More.

use std::sync::Arc;

use nsh_core::prelude::*;
use nsh_icon_phosphor::Phosphor;

use crate::hooks::server;
use crate::media::{Media, MediaType};
use crate::nav::{self, Route};
use crate::server::JellyfinServer;
use crate::ui;

/// The title whose menu is open, if any.
#[derive(Clone, Default, PartialEq)]
struct Target(Option<Media>);

/// Opens the menu of `media`, over whatever shows.
pub fn open_item_menu(media: Media) {
    global::<Target>().set(Target(Some(media)));
}

/// The one menu of the app, for the title [`open_item_menu`] opened it for: in the shell.
pub fn item_menu_host() -> impl IntoElement {
    let target = global::<Target>();
    let open = signal(false);
    // Open while there is a title; closed (a swipe, back), the title goes.
    effect(move || open.set(target.with(|target| target.0.is_some())));
    effect(move || {
        if !open.get() {
            untracked(|| target.set(Target(None)));
        }
    });
    dynamic(move || match target.with(|target| target.0.clone()) {
        Some(media) => item_menu(media, open).into_element(),
        None => view().into_element(),
    })
}

/// The sheet of `media`, open while `open` is.
fn item_menu(media: Media, open: Signal<bool>) -> impl IntoElement {
    let picking = signal(false);
    let title = media.title.clone();
    // A remote starts on the first choice (Play), as in Remux.
    let first = element_ref();
    let playable = matches!(media.media_type, MediaType::Movie | MediaType::Episode);
    ui::sheet_focusing(open, title, playable.then_some(first), move || {
        let media = media.clone();
        dynamic(move || {
            let media = media.clone();
            if picking.get() { playlist_picker(media, open, picking).into_element() } else { choices(media, open, picking, first).into_element() }
        })
    })
}

/// Runs `change` on the server, with `value` shown at once and taken back when it fails.
fn toggle(
    value: Signal<bool>,
    media: &Media,
    change: impl Fn(Arc<JellyfinServer>, bool, Media) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>>>> + 'static,
) -> impl Fn() + Clone + 'static {
    let media = media.clone();
    let change = std::rc::Rc::new(change);
    move || {
        let next = !value.get_untracked();
        value.set(next);
        let future = change(server(), next, media.clone());
        spawn(async move {
            if let Err(error) = future.await {
                log::error!("could not change it: {error}");
                value.set(!next);
            }
        });
    }
}

/// Serialized single-flight state machine for Like/Dislike mutations on an item so overlapping
/// clicks never race on the wire and a stale failure can never revert a newer confirmed state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LikeWriteQueue {
    displayed: Option<bool>,
    confirmed: Option<bool>,
    in_flight: bool,
    pending: Option<Option<bool>>,
}

impl LikeWriteQueue {
    fn new(initial: Option<bool>) -> Self {
        Self {
            displayed: initial,
            confirmed: initial,
            in_flight: false,
            pending: None,
        }
    }

    /// Applies an optimistic toggle for `desired_button` (`true` = Like, `false` = Dislike).
    /// Returns `Some(target)` when the caller should start the worker loop, or `None` when the
    /// active worker will pick up the coalesced pending value after its current request settles.
    fn enqueue_toggle(&mut self, desired_button: bool) -> Option<Option<bool>> {
        let next = if self.displayed == Some(desired_button) { None } else { Some(desired_button) };
        self.displayed = next;
        if self.in_flight {
            self.pending = Some(next);
            None
        } else {
            self.in_flight = true;
            Some(next)
        }
    }

    /// Marks `sent` as confirmed by the server and returns the next coalesced write, if any.
    fn finish_ok(&mut self, sent: Option<bool>) -> Option<Option<bool>> {
        self.confirmed = sent;
        if let Some(next) = self.pending.take() {
            Some(next)
        } else {
            self.in_flight = false;
            None
        }
    }

    /// Handles a failed request: advances to any newer queued write, otherwise rolls `displayed`
    /// back to `last_confirmed` and clears `in_flight`.
    fn finish_err(&mut self) -> Option<Option<bool>> {
        if let Some(next) = self.pending.take() {
            Some(next)
        } else {
            self.displayed = self.confirmed;
            self.in_flight = false;
            None
        }
    }
}

fn choices(media: Media, open: Signal<bool>, picking: Signal<bool>, first: ElementRef) -> impl IntoElement {
    let watched = signal(media.is_watched());
    let favorite = signal(media.is_favorite());
    let like_queue = signal(LikeWriteQueue::new(media.likes()));
    let watchlist = signal(media.is_watchlist());
    let ignored = signal(media.is_ignored());
    let mix_status = signal(None::<String>);
    let remux = resource(|| Some(()), |(), _| async { Ok::<_, String>(server().is_remux().await) });

    let toggle_watched = toggle(watched, &media, |server, on, media| Box::pin(async move { server.set_watched(on, &media).await }));
    let toggle_favorite = toggle(favorite, &media, |server, on, media| Box::pin(async move { server.set_favorite(on, &media).await }));
    let toggle_watchlist = toggle(watchlist, &media, |server, on, media| Box::pin(async move { server.set_watchlist(on, &media).await }));
    let toggle_ignored = toggle(ignored, &media, |server, on, media| Box::pin(async move { server.set_ignored(on, &media).await }));
    let rate_item_id = media.id;
    let set_like_state = move |desired: bool| {
        let mut start = None;
        like_queue.update(|q| start = q.enqueue_toggle(desired));
        let Some(mut to_send) = start else { return };
        spawn(async move {
            loop {
                match server().set_user_like(rate_item_id, to_send).await {
                    Ok(()) => {
                        let mut next = None;
                        like_queue.update(|q| next = q.finish_ok(to_send));
                        match next {
                            Some(n) => to_send = n,
                            None => break,
                        }
                    }
                    Err(error) => {
                        log::error!("could not update like/dislike: {error}");
                        let mut next = None;
                        like_queue.update(|q| next = q.finish_err());
                        match next {
                            Some(n) => to_send = n,
                            None => break,
                        }
                    }
                }
            }
        });
    };

    let mut rows = Vec::new();
    // Play (or Resume) a film or an episode, through the choice of its version.
    if matches!(media.media_type, MediaType::Movie | MediaType::Episode) {
        let to_play = media.clone();
        let label = if media.progress().is_some() { "Resume" } else { "Play" };
        rows.push(ui::menu_row_at(Some(first), Some(Phosphor::Play), label, false, move || {
            open.set(false);
            crate::components::play_with_choice(to_play.clone());
        }));
        let to_choose = media.clone();
        rows.push(ui::menu_row(Some(Phosphor::Stack), "Choose version", false, move || {
            open.set(false);
            crate::components::choose_version(to_choose.clone());
        }));
    }
    rows.extend([
        ui::menu_row(
            Some(Phosphor::CheckCircle),
            move || SharedString::from(if watched.get() { "Mark as unwatched" } else { "Mark as watched" }),
            false,
            toggle_watched,
        ),
        ui::menu_row(
            Some(Phosphor::Heart),
            move || SharedString::from(if favorite.get() { "Remove from favorites" } else { "Add to favorites" }),
            false,
            toggle_favorite,
        ),
        ui::menu_row(
            Some(Phosphor::ThumbsUp),
            move || SharedString::from(if like_queue.with(|q| q.displayed) == Some(true) { "Remove like" } else { "Like" }),
            false,
            move || set_like_state(true),
        ),
        ui::menu_row(
            Some(Phosphor::ThumbsDown),
            move || SharedString::from(if like_queue.with(|q| q.displayed) == Some(false) { "Remove dislike" } else { "Dislike" }),
            false,
            move || set_like_state(false),
        ),
    ]);
    if matches!(media.media_type, MediaType::Audio | MediaType::Album | MediaType::MusicArtist) && crate::music::available() {
        let mix_id = media.id;
        rows.insert(0, ui::menu_row(Some(Phosphor::Shuffle), "Instant mix", false, move || {
            mix_status.set(Some("Starting instant mix…".to_owned()));
            spawn(async move {
                match server().instant_mix(mix_id, 50).await {
                    Ok(tracks) if !tracks.is_empty() => {
                        mix_status.set(None);
                        open.set(false);
                        crate::music::play_tracks(tracks);
                    }
                    Ok(_) => {
                        log::info!("instant mix returned no tracks for {mix_id}");
                        mix_status.set(Some("No similar tracks found for an instant mix.".to_owned()));
                    }
                    Err(error) => {
                        log::warn!("instant mix failed for {mix_id}: {error}");
                        mix_status.set(Some(format!("Could not start instant mix: {error}")));
                    }
                }
            });
        }));
    }
    if media.media_type == MediaType::Audio && crate::music::available() {
        let (next, last) = (media.clone(), media.clone());
        rows.insert(0, ui::menu_row(Some(Phosphor::Queue), "Add to queue", false, move || {
            open.set(false);
            crate::music::add_to_queue(last.clone());
        }));
        rows.insert(0, ui::menu_row(Some(Phosphor::ArrowBendDownRight), "Play next", false, move || {
            open.set(false);
            crate::music::play_next(next.clone());
        }));
    }
    if matches!(media.media_type, MediaType::Movie | MediaType::Episode) {
        rows.push(ui::menu_row(Some(Phosphor::ListPlus), "Add to playlist", true, move || picking.set(true)));
    }
    let downloadable = matches!(media.media_type, MediaType::Movie | MediaType::Episode);
    let download_rows = (downloadable && (crate::downloads::available() || cfg!(target_arch = "wasm32"))).then(|| download_rows(media.clone(), open));
    if let (MediaType::Episode, Some(series)) = (&media.media_type, media.series_id) {
        let name = media.series_name.clone().unwrap_or_default();
        rows.push(ui::menu_row(Some(Phosphor::Television), "Go to show", true, move || {
            open.set(false);
            let _ = &name;
            nav::push(Route::MediaDetail { media_type: MediaType::Series, id: series });
        }));
    }
    view()
        .gap_4()
        .child(ui::menu_group(rows))
        .child(when(
            move || mix_status.with(Option::is_some),
            move || ui::menu_note(move || SharedString::from(mix_status.get().unwrap_or_default())),
        ))
        .child(download_rows)
        // Only a Remux server has a watchlist and recommendation ignore list.
        .child(when(
            move || remux.get().unwrap_or(false),
            move || {
                let toggle_watchlist = toggle_watchlist.clone();
                let toggle_ignored = toggle_ignored.clone();
                ui::menu_group(vec![
                    ui::menu_row(
                        Some(Phosphor::BookmarkSimple),
                        move || SharedString::from(if watchlist.get() { "Remove from watchlist" } else { "Add to watchlist" }),
                        false,
                        toggle_watchlist,
                    ),
                    ui::menu_row(
                        Some(Phosphor::EyeSlash),
                        move || SharedString::from(if ignored.get() { "Show in recommendations" } else { "Hide from recommendations" }),
                        false,
                        toggle_ignored,
                    ),
                ])
            },
        ))
}

/// Downloading `media`, where the server lets the user: on a phone to watch it without a
/// connection (and its season, for an episode), or taking the download away again; on the web the
/// file itself, saved by the browser.
fn download_rows(media: Media, open: Signal<bool>) -> impl IntoElement {
    let allowed = resource(|| Some(()), |(), _| async { Ok::<_, String>(server().can_download().await) });
    let error = signal(None::<String>);
    when(
        move || allowed.get().unwrap_or(false),
        move || {
            let media = media.clone();
            let id = media.id;
            // Made again when the download starts, finishes or goes; how far it is changes the
            // row's text only.
            let stage = computed(move || crate::downloads::of(id).map(|download| std::mem::discriminant(&download.state)));
            view()
                .gap_3()
                .child(dynamic(move || {
                    stage.get();
                    let media = media.clone();
                    untracked(|| ui::menu_group(download_choices(media, error, open)).into_element())
                }))
                .child(dynamic(move || match error.get() {
                    Some(message) => ui::menu_note(message).into_element(),
                    None => view().into_element(),
                }))
        },
    )
}

fn download_choices(media: Media, error: Signal<Option<String>>, close: Signal<bool>) -> Vec<AnyElement> {
    let id = media.id;
    // The web: the server's Download, which the browser saves.
    if cfg!(target_arch = "wasm32") {
        return vec![ui::menu_row(Some(Phosphor::DownloadSimple), "Download file", false, move || {
            let _ = open_url(server().download_url(id).to_string());
        })];
    }
    use crate::downloads::State;
    let mut rows = Vec::new();
    match crate::downloads::of(id) {
        None | Some(crate::downloads::Download { state: State::Failed(_), .. }) => {
            // The version first, as Play asks it.
            let media = media.clone();
            rows.push(ui::menu_row(Some(Phosphor::DownloadSimple), "Download", false, move || {
                close.set(false);
                crate::components::download_with_choice(media.clone());
            }));
        }
        Some(download) if download.state == State::Done => {
            rows.push(ui::menu_row(Some(Phosphor::Trash), format!("Remove download ({})", download.status()), false, move || crate::downloads::remove(id)));
        }
        Some(_) => {
            // How far it is, as it comes.
            rows.push(ui::menu_row(
                Some(Phosphor::XCircle),
                move || SharedString::from(match crate::downloads::of(id) {
                    Some(download) => format!("Cancel download · {}", download.status()),
                    None => "Cancel download".to_owned(),
                }),
                false,
                move || crate::downloads::remove(id),
            ));
        }
    }
    if let (MediaType::Episode, Some(season)) = (&media.media_type, media.season_id) {
        let label = media.season_number.map_or("Download season".to_owned(), |number| format!("Download season {number}"));
        rows.push(ui::menu_row(Some(Phosphor::Stack), label, false, move || {
            error.set(None);
            crate::account::spawn_for_app(async move {
                match crate::downloads::start_season(server(), season).await {
                    Ok(0) => error.set(Some("Every episode of the season is downloaded already.".into())),
                    Ok(started) => error.set(Some(format!("Downloading {started} {}.", if started == 1 { "episode" } else { "episodes" }))),
                    Err(why) => error.set(Some(format!("Could not download the season: {why}"))),
                }
            });
        }));
    }
    rows
}

/// The user's playlists to add `media` to, and a new one (Remux's `PlaylistPicker`).
fn playlist_picker(media: Media, open: Signal<bool>, picking: Signal<bool>) -> impl IntoElement {
    let playlists = resource(|| Some(()), |(), _| async { server().playlists().await.map_err(|error| error.to_string()) });
    let name = signal(String::new());
    let error = signal(None::<String>);
    let add = {
        let media = media.clone();
        move |playlist: uuid::Uuid| {
            let media = media.clone();
            spawn(async move {
                match server().add_to_playlist(playlist, &media).await {
                    Ok(()) => open.set(false),
                    Err(failure) => error.set(Some(failure.to_string())),
                }
            });
        }
    };
    let create = {
        let media = media.clone();
        move |wanted: &str| {
            let wanted = wanted.trim().to_owned();
            if wanted.is_empty() {
                return;
            }
            let media = media.clone();
            spawn(async move {
                match server().create_playlist(&wanted, &media).await {
                    Ok(()) => open.set(false),
                    Err(failure) => error.set(Some(failure.to_string())),
                }
            });
        }
    };
    view()
        .gap_4()
        .child(ui::menu_group(vec![ui::menu_row(Some(Phosphor::CaretLeft), "Back", false, move || picking.set(false))]))
        .child(when(move || playlists.get().is_none(), || view().items_center().py_6().child(ui::spinner())))
        .child(dynamic(move || {
            let add = add.clone();
            let lists = playlists.get().unwrap_or_default();
            if lists.is_empty() {
                return view().into_element();
            }
            ui::menu_group(
                lists
                    .into_iter()
                    .map(|(id, title)| {
                        let add = add.clone();
                        ui::menu_row(Some(Phosphor::Playlist), title, false, move || add(id))
                    })
                    .collect(),
            )
            .into_element()
        }))
        .child(ui::field(name, "New playlist", create))
        .child(when(
            move || error.get().is_some(),
            move || ui::menu_note(error.get().unwrap_or_default()),
        ))
}

#[cfg(test)]
mod tests {
    use super::LikeWriteQueue;

    #[test]
    fn like_write_queue_serializes_overlapping_clicks_and_rolls_back_to_confirmed() {
        let mut q = LikeWriteQueue::new(None);
        // First click: Like starts immediately.
        assert_eq!(q.enqueue_toggle(true), Some(Some(true)));
        assert_eq!(q.displayed, Some(true));
        // Second click while first is in flight: Dislike is queued, does not start a parallel call.
        assert_eq!(q.enqueue_toggle(false), None);
        assert_eq!(q.displayed, Some(false));
        // Even if the older Like request fails, the newer Dislike proceeds without reverting UI.
        assert_eq!(q.finish_err(), Some(Some(false)));
        assert_eq!(q.displayed, Some(false));
        assert_eq!(q.confirmed, None);
        // Dislike succeeds -> confirmed becomes Some(false), queue goes idle.
        assert_eq!(q.finish_ok(Some(false)), None);
        assert_eq!(q.confirmed, Some(false));
        assert!(!q.in_flight);

        // Next click removes Dislike -> None; if that fails with nothing queued, rolls back to Some(false).
        assert_eq!(q.enqueue_toggle(false), Some(None));
        assert_eq!(q.displayed, None);
        assert_eq!(q.finish_err(), None);
        assert_eq!(q.displayed, Some(false));
        assert_eq!(q.confirmed, Some(false));
    }
}
