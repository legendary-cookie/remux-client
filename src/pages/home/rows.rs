//! The rows of the home screen: Next Up and the newest of each library, or with the Music chip the
//! albums and artists (Remux: `HomeRows`, `MusicRows`).

use nsh_base::{button, theme};
use nsh_core::prelude::*;

use super::filters::{self, home_types};
use crate::components::{media_row, row_skeletons};
use crate::hooks::server;
use crate::media::{CardVariant, Catalog, CatalogId, LibraryKind, Media, MediaType, Sort};
use crate::nav::{self, Route};
use crate::pages::history_stats::route_for;
use crate::server::{self as api, MediaQuery};
use crate::ui::tokens::{is_tv, motion};

/// The cards a row asks for at first: a TV shows about seven (Remux's `ROW_PAGE`).
const ROW_PAGE: u32 = 10;

/// Whether a row is on the home screen for the chosen kinds of item: a library goes by what it is
/// for, and a mixed one is always there (Remux's `shown_for`).
fn shown_for(catalog: &Catalog, types: &[MediaType]) -> bool {
    match catalog.library {
        Some(LibraryKind::Movies) => types.contains(&MediaType::Movie),
        Some(LibraryKind::Shows) => types.contains(&MediaType::Series),
        Some(LibraryKind::Mixed) | None => true,
    }
}

/// The rows, under the hero: made again when a filter is chosen.
pub fn rows(on_open: impl Fn(Media) + Copy + 'static) -> impl IntoElement {
    let viewport = use_context::<crate::components::RowsViewport>();
    view()
        // Where the rows start on the page, for those far from the screen.
        .on_layout(move |bounds: &Bounds<Points>| {
            if let Some(viewport) = viewport {
                viewport.rows_at()(bounds);
            }
        })
        // On a TV the last row can come up to the middle of the screen too.
        .when(is_tv(), |v| v.pb(px(crate::ui::tokens::screen().height.0 / 2.0)))
        .pb(crate::ui::tokens::bottom_room(120.0))
        .child(dynamic(move || {
            let music = filters::music();
            let hide_watched = crate::settings::settings().filter_watched;
            untracked(move || if music { music_rows(on_open).into_element() } else { catalog_rows(hide_watched, on_open).into_element() })
        }))
}

/// Next Up and the libraries' rows, of the kinds chosen.
fn catalog_rows(hide_watched: bool, on_open: impl Fn(Media) + Copy + 'static) -> impl IntoElement {
    let catalogs = resource(|| Some(()), |(), _| async { api::get_catalogs_cached(server()).await.map_err(|error| error.to_string()) });
    let types = home_types();
    let shown = {
        let types = types.clone();
        move || {
            // Next Up is the home screen's Continue Watching; it can be turned off (Settings > Home).
            let continue_watching = crate::settings::settings().show_home_continue_watching;
            catalogs
                .get()
                .unwrap_or_default()
                .into_iter()
                .filter(|catalog| continue_watching || !matches!(catalog.id, CatalogId::NextUp))
                .filter(|catalog| shown_for(catalog, &types))
                .collect::<Vec<_>>()
        }
    };
    view()
        .gap_6()
        .child(when(move || catalogs.loading() && catalogs.get().is_none(), row_skeletons))
        .child(when(
            move || catalogs.error().is_some(),
            move || {
                text(move || format!("Could not load the catalogs: {}", catalogs.error().unwrap_or_default()))
                    .px_6()
                    .text_color(theme().muted_foreground)
            },
        ))
        .child(each(shown, |catalog: &Catalog| catalog.id.clone(), move |catalog, at| {
            let catalog = catalog.get_untracked();
            // A mixed library is asked for whatever it has.
            let types = match catalog.library {
                Some(LibraryKind::Mixed) => Vec::new(),
                _ => types.clone(),
            };
            let query = MediaQuery::builder()
                .limit(ROW_PAGE)
                .types(types)
                .catalog(catalog.id.clone())
                .hide_watched(hide_watched)
                .latest(true)
                .build();
            media_row(catalog.title.clone(), query, catalog.card_variant, Some(at.get_untracked()), false, on_open)
        }))
        // Remux's own sections, each its own setting; a server without them says nothing.
        .child(dynamic(move || {
            let (recommended, watched) = {
                let settings = crate::settings::settings();
                (settings.show_home_recommendations, settings.show_home_watch_history)
            };
            untracked(move || {
                view()
                    .gap_6()
                    .child(recommended.then(recommended_section))
                    .child(watched.then(watched_section))
                    .into_element()
            })
        }))
}

/// A compact card of the home sections: a title, a line under it, and the page it opens.
fn compact_card(title: String, line: String, route: Option<Route>) -> AnyElement {
    let body = view()
        .w(px(176.0))
        .p_3()
        .gap_1()
        .rounded_lg()
        .bg(theme().card)
        .border_1()
        .border_color(theme().border)
        .child(text(title.clone()).number_of_lines(2).font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
        .child(text(line).text_sm().number_of_lines(2).text_color(theme().muted_foreground));
    match route {
        Some(route) => button()
            .accessibility_label(title)
            .rounded_lg()
            .transition_transform()
            .duration(motion::FAST)
            .active(|s| s.scale(motion::PRESS_SCALE))
            .focus_visible(|s| s.outline(px(3.0)).outline_offset(px(3.0)).outline_color(theme().ring))
            .on_press(move || nav::push(route.clone()))
            .child(body)
            .into_element(),
        None => body.into_element(),
    }
}

/// A section's heading, with a button at its end when it has one.
fn section_header(title: &'static str, end: Option<AnyElement>) -> View {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_3()
        .px_6()
        .child(text(title).text_lg().font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
        .child(end)
}

/// "Recommended for you": the server's picks, in a row. Left out while it loads, when there are none
/// and when the server is not a Remux one or has no such page.
fn recommended_section() -> impl IntoElement {
    let found = resource(
        || Some(crate::refresh::pulls()),
        |_, _| async {
            let server = server();
            if !server.is_remux().await {
                return Ok(None);
            }
            server.get_recommendations(12).await.map(Some).map_err(|error| error.to_string())
        },
    );
    dynamic(move || {
        if let Some(error) = found.error() {
            log::debug!("recommendations unavailable: {error}");
            return view().into_element();
        }
        let Some(Some(found)) = found.get() else {
            return view().into_element();
        };
        if found.items.is_empty() {
            return view().into_element();
        }
        let cards = found.items.iter().map(|item| {
            let line = [item.year.map(|year| year.to_string()), Some(item.match_reason.clone())]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
            compact_card(item.title.clone(), line, route_for(&item.kind, item.id))
        });
        view()
            .gap_3()
            .child(section_header("Recommended for you", None))
            .child(scroll().horizontal().scrollbar(false).child(view().flex_row().gap_3().px_6().children(cards)))
            .into_element()
    })
}

/// "Recently watched": the last titles played, in a row, and a button to all of it with the stats.
/// Left out like the recommendations.
fn watched_section() -> impl IntoElement {
    let found = resource(
        || Some(crate::refresh::pulls()),
        |_, _| async {
            let server = server();
            if !server.is_remux().await {
                return Ok(None);
            }
            server.get_watch_history(12, 0).await.map(Some).map_err(|error| error.to_string())
        },
    );
    dynamic(move || {
        if let Some(error) = found.error() {
            log::debug!("watch history unavailable: {error}");
            return view().into_element();
        }
        let Some(Some(found)) = found.get() else {
            return view().into_element();
        };
        if found.items.is_empty() {
            return view().into_element();
        }
        let cards = found.items.iter().map(|item| {
            let mut line: Vec<String> = Vec::new();
            if let Some(show) = item.series_name.as_ref().filter(|show| !show.is_empty()) {
                line.push(show.clone());
            }
            if let (Some(season), Some(episode)) = (item.season_number, item.episode_number) {
                line.push(format!("S{season}E{episode}"));
            }
            line.push(if item.completed { "Watched".to_owned() } else { format!("{}%", item.progress_percent.clamp(0.0, 100.0).round()) });
            compact_card(item.title.clone(), line.join(" · "), route_for(&item.kind, item.id))
        });
        let see_all = button()
            .accessibility_label("See all and stats")
            .px_3()
            .h(px(34.0))
            .items_center()
            .justify_center()
            .rounded_full()
            .focus_visible(|s| s.outline(px(3.0)).outline_offset(px(3.0)).outline_color(theme().ring))
            .on_press(|| nav::push(Route::HistoryAndStats))
            .child(text("See all & stats").text_sm().font_weight(FontWeight::MEDIUM).text_color(theme().primary))
            .into_element();
        view()
            .gap_3()
            .child(section_header("Recently watched", Some(see_all)))
            .child(scroll().horizontal().scrollbar(false).child(view().flex_row().gap_3().px_6().children(cards)))
            .into_element()
    })
}

/// The rows for music: the newest and the most played albums, and the artists (Remux's
/// `MusicRows`).
fn music_rows(on_open: impl Fn(Media) + Copy + 'static) -> impl IntoElement {
    let rows = [
        ("Recently added", MediaType::Album, Sort::Added),
        ("Popular albums", MediaType::Album, Sort::Popular),
        ("New releases", MediaType::Album, Sort::Released),
        ("Artists", MediaType::MusicArtist, Sort::Popular),
    ];
    view().gap_6().pt(px(80.0)).children(rows.into_iter().enumerate().map(move |(at, (title, kind, sort))| {
        let query = MediaQuery::builder().limit(15).types(vec![kind]).sort(sort).descending(true).build();
        media_row(title.into(), query, CardVariant::Square, Some(at), false, on_open)
    }))
}
