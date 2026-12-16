//! Watch history, viewing stats and recommendations (`HistoryAndStats`): what this user watched and
//! for how long, over a timeframe they choose, and what to watch next. Remux servers answer these
//! (`/remux/users/{id}/history`, `/stats`, `/recommendations`); a Jellyfin server does not, and the
//! page says so instead of showing nothing. Every part has its own loading, error and empty state:
//! a fetch that failed is never shown as empty.

use nsh_base::{button, theme};
use nsh_core::prelude::*;
use nsh_icon_phosphor::Phosphor;
use uuid::Uuid;

use crate::components::page_header;
use crate::hooks::server;
use crate::media::MediaType;
use crate::nav::{self, Route};
use crate::server::{
    format_watch_duration, is_unsupported, DailyActivity, GenreStat, RecommendationShelf, RecommendationsResponse,
    RecommendedItem, ShowStat, ViewingStats, WatchHistoryItem, WatchHistoryResponse,
};
use crate::ui::{
    self,
    tokens::{is_wide, motion, screen},
};

/// What the page says when the server has no history, stats or recommendations to give.
const UNSUPPORTED: &str = "Watch history and stats are available on Remux servers. This server does not offer them.";
/// What the page says when nothing has been watched.
const EMPTY: &str = "Watch a movie or episode to start tracking your history and viewing stats.";
/// How many titles of the history the page loads.
const HISTORY_LIMIT: u32 = 50;
/// How many recommendations the page asks for.
const RECOMMENDATION_LIMIT: u32 = 12;
/// How many days the activity strip shows.
const ACTIVITY_DAYS: usize = 14;
/// How many genres and shows are listed.
const TOP_LIST: usize = 6;
/// The timeframes: what each is called, and the days it covers (0 for all time).
const TIMEFRAMES: [(&str, u32); 3] = [("All time", 0), ("30 days", 30), ("7 days", 7)];
/// The moods the recommendations can be narrowed to: what each is called, and what the server is
/// asked for (`None` for no narrowing).
const MOODS: [(&str, Option<&str>); 9] = [
    ("All", None),
    ("Mind-Bending", Some("mind-bending")),
    ("Cozy", Some("cozy")),
    ("Edge of Seat", Some("edge-of-seat")),
    ("Dark & Gritty", Some("dark-gritty")),
    ("Feel-Good", Some("feel-good")),
    ("Epic Worlds", Some("epic-worlds")),
    ("Laugh Out Loud", Some("laugh-out-loud")),
    ("Tearjerker", Some("tearjerker")),
];
/// How wide a card of a shelf is.
const SHELF_CARD_WIDTH: f32 = 188.0;

/// What the recommendations come as: rows, or the one list of a server without rows (or of a mood).
#[derive(Debug, Clone, PartialEq)]
enum Recommended {
    Shelves(Vec<RecommendationShelf>),
    List(RecommendationsResponse),
}

/// Loads the recommendations. Without a mood the server's rows are asked for first, and a server
/// that has none (or has empty ones) is asked for the one list instead.
async fn load_recommendations(mood: Option<&'static str>) -> Result<Recommended, String> {
    let server = server();
    if mood.is_none() {
        match server.get_recommendation_shelves().await {
            Ok(found) if found.shelves.iter().any(|shelf| !shelf.items.is_empty()) => {
                return Ok(Recommended::Shelves(found.shelves));
            }
            Ok(_) => {}
            Err(error) => log::debug!("recommendation shelves unavailable: {error}"),
        }
    }
    server
        .get_recommendations_for_mood(RECOMMENDATION_LIMIT, mood)
        .await
        .map(Recommended::List)
        .map_err(failure)
}

/// Hides a title from the recommendations: at once here, and on the server; it comes back when
/// the server refuses. The recommendations are then asked for again, scored without it.
fn dismiss(id: Uuid, page_owner: Owner, dismissed: Signal<Vec<Uuid>>, rec_gen: Signal<u32>) {
    let mut now = dismissed.get_untracked();
    now.push(id);
    dismissed.set(now);
    // Spawn on the outer page owner so the `dynamic(...)` re-render caused by `dismissed.set`
    // does not dispose and cancel the in-flight server request.
    if page_owner.is_live() {
        page_owner.run(|| {
            spawn(async move {
                match server().set_ignored_id(id, true).await {
                    Ok(()) => rec_gen.set(rec_gen.get_untracked() + 1),
                    Err(error) => {
                        log::error!("could not hide the title: {error}");
                        dismissed.set(dismissed.get_untracked().into_iter().filter(|hidden| *hidden != id).collect());
                    }
                }
            });
        });
    }
}

/// What a failed fetch is kept as: the server having no such page, or its own words.
fn failure(error: anyhow::Error) -> String {
    if is_unsupported(&error) {
        UNSUPPORTED.to_owned()
    } else {
        error.to_string()
    }
}

/// The page of a title the server names by `kind` (`Movie`, `Series`, `Episode`), if the app has
/// one for it.
pub(crate) fn route_for(kind: &str, id: Uuid) -> Option<Route> {
    let media_type = match kind.trim().to_ascii_lowercase().as_str() {
        "movie" => MediaType::Movie,
        "series" | "show" => MediaType::Series,
        "episode" => MediaType::Episode,
        "season" => MediaType::Season,
        _ => return None,
    };
    Some(Route::MediaDetail { media_type, id })
}

fn inset() -> f32 {
    if is_wide() { 24.0 } else { 16.0 }
}

/// `1 play`, `3 plays`.
fn counted(count: u64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The page over Media.
pub fn history_and_stats() -> AnyElement {
    // The timeframe of the stats; the history and the recommendations are not bound to it.
    let days = signal(0u32);
    let stats = resource(
        move || Some((days.get(), crate::refresh::pulls())),
        |(days, _), _| async move { server().get_viewing_stats(days).await.map_err(failure) },
    );
    let history = resource(
        || Some(crate::refresh::pulls()),
        |_, _| async { server().get_watch_history(HISTORY_LIMIT, 0).await.map_err(failure) },
    );
    // The mood the recommendations are narrowed to, the titles hidden since the page opened, and a
    // count that asks the server for the recommendations again when a title is hidden.
    let page_owner = Owner::current();
    let mood = signal(None::<&'static str>);
    let dismissed = signal(Vec::<Uuid>::new());
    let rec_gen = signal(0u32);
    let recommendations = resource(
        move || Some((mood.get(), rec_gen.get(), crate::refresh::pulls())),
        |(mood, _, _), _| async move { load_recommendations(mood).await },
    );

    crate::stack::page(
        view().flex_1().bg(theme().background).child(
            crate::refresh::refreshable(scroll()).flex_1().child(
                view()
                    .px(move || px(inset()))
                    .pb(crate::ui::tokens::bottom_room(140.0))
                    .gap_6()
                    .child(page_header("Watch history & stats", true))
                    .child(timeframes(days))
                    .child(dynamic(move || stats_section(stats, days.get())))
                    .child(dynamic(move || recommendations_section(recommendations, page_owner, mood, dismissed, rec_gen)))
                    .child(dynamic(move || history_section(history))),
            ),
        ),
    )
}

// ---- Shared pieces ------------------------------------------------------------------------

/// A section's heading, with a line under it if there is one.
fn heading(title: &str, note: Option<String>) -> View {
    view()
        .gap_1()
        .child(text(title.to_owned()).text_lg().font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
        .child(note.map(|note| text(note).text_sm().text_color(theme().muted_foreground)))
}

/// A part still on its way.
fn loading() -> AnyElement {
    view().items_center().p_6().child(ui::spinner()).into_element()
}

/// A part that failed, in the server's words, or that the server does not have.
fn failed(what: &str, error: String) -> AnyElement {
    let message = if error == UNSUPPORTED { error } else { format!("Could not load {what}: {error}") };
    ui::empty(message).into_element()
}

/// A chip of the timeframe row: what it says, chosen or not.
fn chip(label: &'static str, active: bool, on_press: impl Fn() + 'static) -> nsh_base::ButtonElement {
    button()
        .h(px(34.0))
        .px_4()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(if active { theme().primary } else { theme().card })
        .border_1()
        .border_color(theme().border)
        .transition_transform()
        .duration(motion::FAST)
        .active(|s| s.scale(motion::PRESS_SCALE))
        .focus_visible(|s| s.outline(px(3.0)).outline_offset(px(3.0)).outline_color(theme().ring))
        .accessibility_label(label)
        .on_press(on_press)
        .child(text(label).text_sm().font_weight(FontWeight::MEDIUM).text_color(if active {
            theme().primary_foreground
        } else {
            theme().foreground
        }))
}

/// The timeframe chips: All time, 30 days, 7 days.
fn timeframes(days: Signal<u32>) -> impl IntoElement {
    dynamic(move || {
        let current = days.get();
        view()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .children(TIMEFRAMES.into_iter().map(move |(label, value)| chip(label, current == value, move || days.set(value))))
            .into_element()
    })
}

// ---- Stats --------------------------------------------------------------------------------

/// The summary, the genres, the activity and the most watched shows for the timeframe.
fn stats_section(stats: Resource<ViewingStats, String>, days: u32) -> AnyElement {
    if let Some(error) = stats.error() {
        return failed("your viewing stats", error);
    }
    let Some(stats) = stats.get() else {
        return loading();
    };
    // Nothing watched at all is the history's to say (`EMPTY`); in a timeframe it is said here.
    if stats.total_plays == 0 && stats.total_watch_seconds == 0 {
        return if days == 0 {
            view().into_element()
        } else {
            text("Nothing was watched in this timeframe.").text_color(theme().muted_foreground).into_element()
        };
    }
    view()
        .gap_6()
        .child(summary(&stats))
        .child((!stats.top_genres.is_empty()).then(|| genres(&stats.top_genres)))
        .child(activity(&stats.activity_by_day))
        .child((!stats.most_watched_shows.is_empty()).then(|| shows(&stats.most_watched_shows)))
        .into_element()
}

/// One figure of the summary: what it is, its value and a line under it.
fn card(width: f32, label: &str, value: String, note: Option<String>) -> View {
    view()
        .w(px(width))
        .p_4()
        .gap_1()
        .rounded_lg()
        .bg(theme().card)
        .border_1()
        .border_color(theme().border)
        .label(format!("{label}: {value}"))
        .child(text(label.to_owned()).text_sm().text_color(theme().muted_foreground))
        .child(text(value).text_xl().font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
        .child(note.map(|note| text(note).text_sm().text_color(theme().muted_foreground)))
}

/// Total Watch Time, Movies Watched, Episodes Watched and the Current Streak.
fn summary(stats: &ViewingStats) -> View {
    let columns = if is_wide() { 4.0 } else { 2.0 };
    let width = (screen().width.0 - 2.0 * inset() - (columns - 1.0) * 12.0) / columns;
    view().flex_row().flex_wrap().gap_3().children([
        card(width, "Total watch time", format_watch_duration(stats.total_watch_seconds), None),
        card(width, "Movies watched", stats.movies_watched.to_string(), None),
        card(width, "Episodes watched", stats.episodes_watched.to_string(), None),
        card(
            width,
            "Current streak",
            counted(u64::from(stats.current_streak_days), "day", "days"),
            Some(format!("Longest: {}", counted(u64::from(stats.longest_streak_days), "day", "days"))),
        ),
    ])
}

/// A bar `fraction` of `full` wide (at least a sliver when there is something).
fn bar(full: f32, fraction: f32) -> View {
    let fraction = fraction.clamp(0.0, 1.0);
    let width = if fraction > 0.0 { (full * fraction).max(4.0) } else { 0.0 };
    view().h(px(8.0)).w(px(full)).rounded_full().bg(theme().border).overflow_hidden().child(
        view().h(px(8.0)).w(px(width)).rounded_full().bg(theme().primary),
    )
}

/// The genres watched most, each with a bar in proportion to the one watched most.
fn genres(genres: &[GenreStat]) -> View {
    let full = screen().width.0 - 2.0 * inset() - 32.0;
    let most = genres.iter().map(|genre| genre.count).max().unwrap_or(0).max(1) as f32;
    let rows = genres.iter().take(TOP_LIST).map(|genre| {
        let detail = format!("{} · {}", genre.count, format_watch_duration(genre.watch_seconds));
        view()
            .gap_1()
            .label(format!("{}: {detail}", genre.name))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(text(genre.name.clone()).flex_1().min_w(px(0.0)).number_of_lines(1).text_color(theme().foreground))
                    .child(text(detail).text_sm().text_color(theme().muted_foreground)),
            )
            .child(bar(full, genre.count as f32 / most))
    });
    view()
        .gap_3()
        .child(heading("Top genres", None))
        .child(view().p_4().gap_3().rounded_lg().bg(theme().card).border_1().border_color(theme().border).children(rows))
}

/// The last two weeks, a bar a day, in proportion to the day watched most. The days are the
/// server's: a day it does not list is not made up.
fn activity(days: &[DailyActivity]) -> Option<View> {
    let mut days: Vec<&DailyActivity> = days.iter().collect();
    days.sort_by(|a, b| a.date.cmp(&b.date));
    let days = &days[days.len().saturating_sub(ACTIVITY_DAYS)..];
    let most = days.iter().map(|day| day.watch_minutes).max().unwrap_or(0);
    if most == 0 {
        return None;
    }
    const TALL: f32 = 88.0;
    let columns = days.iter().map(|day| {
        let height = (TALL * day.watch_minutes as f32 / most as f32).max(if day.watch_minutes > 0 { 4.0 } else { 2.0 });
        let of_month = day.date.get(8..10).unwrap_or("").trim_start_matches('0').to_owned();
        view()
            .flex_1()
            .items_center()
            .justify_end()
            .gap_1()
            .label(format!("{}: {}", day.date, format_watch_duration(day.watch_minutes * 60)))
            .child(
                view()
                    .w_full()
                    .h(px(height))
                    .rounded_sm()
                    .bg(if day.watch_minutes > 0 { theme().primary } else { theme().border }),
            )
            .child(text(of_month).text_sm().text_color(theme().muted_foreground))
    });
    Some(
        view()
            .gap_3()
            .child(heading("Activity", Some(format!("Minutes watched, last {} days", days.len()))))
            .child(
                view().p_4().rounded_lg().bg(theme().card).border_1().border_color(theme().border).child(
                    // The tallest bar and its day number fit under the headroom of `pt_2`.
                    view().flex_row().items_end().gap_1().pt_2().h(px(TALL + 28.0 + 8.0)).children(columns),
                ),
            ),
    )
}

/// The shows watched most; one opens its page.
fn shows(shows: &[ShowStat]) -> View {
    let rows = shows
        .iter()
        .take(TOP_LIST)
        .map(|show| {
            let id = show.id;
            let label = format!(
                "{} · {} · {}",
                show.title,
                counted(show.episodes_watched, "episode", "episodes"),
                format_watch_duration(show.watch_seconds)
            );
            ui::menu_row(None, label, true, move || nav::push(Route::MediaDetail { media_type: MediaType::Series, id }))
        })
        .collect();
    view().gap_3().child(heading("Most watched shows", None)).child(ui::menu_group(rows))
}

// ---- Recommendations ----------------------------------------------------------------------

/// A recommended title as a card: opens its page when the app has one for its kind.
fn recommendation(width: f32, item: &RecommendedItem, on_dismiss: impl Fn() + 'static) -> AnyElement {
    let facts = [item.year.map(|year| year.to_string()), item.rating.map(|rating| format!("★ {rating:.1}"))]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let route = route_for(&item.kind, item.id);
    let text_block = view()
        .w_full()
        .p_4()
        .pb(px(8.0))
        .gap_1()
        .child(text(item.title.clone()).number_of_lines(2).font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
        .child((!facts.is_empty()).then(|| text(facts).text_sm().text_color(theme().muted_foreground)))
        .child(text(item.match_reason.clone()).text_sm().number_of_lines(2).text_color(theme().muted_foreground));
    let opener = match route {
        Some(route) => button()
            .accessibility_label(item.title.clone())
            .w_full()
            .rounded_lg()
            .transition_transform()
            .duration(motion::FAST)
            .active(|s| s.scale(motion::PRESS_SCALE))
            .focus_visible(|s| s.outline(px(3.0)).outline_offset(px(3.0)).outline_color(theme().ring))
            .on_press(move || nav::push(route.clone()))
            .child(text_block)
            .into_element(),
        None => text_block.into_element(),
    };
    // Under the title, outside the button that opens it: whether it is ready to play, and the way
    // to say it is not for this user.
    let ready = item.ready_to_play.then(|| {
        view()
            .px_2()
            .py_1()
            .rounded_full()
            .border_1()
            .border_color(theme().border)
            .child(text("Ready").text_sm().font_weight(FontWeight::MEDIUM).text_color(theme().muted_foreground))
    });
    let not_for_me = button()
        .w(px(36.0))
        .h(px(36.0))
        .items_center()
        .justify_center()
        .rounded_full()
        .transition_transform()
        .duration(motion::FAST)
        .active(|s| s.scale(motion::PRESS_SCALE))
        .focus_visible(|s| s.outline(px(3.0)).outline_offset(px(3.0)).outline_color(theme().ring))
        .accessibility_label(format!("Not for me: {}", item.title))
        .on_press(on_dismiss)
        .child(nsh_icon::icon(Phosphor::ThumbsDown).size(px(16.0)).text_color(theme().muted_foreground));
    view()
        .w(px(width))
        .rounded_lg()
        .bg(theme().card)
        .border_1()
        .border_color(theme().border)
        .child(opener)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .px_4()
                .pb(px(8.0))
                .child(view().flex_1().flex_row().child(ready))
                .child(not_for_me),
        )
        .into_element()
}

/// The moods to narrow the recommendations to: All, and one chip a mood.
fn moods(mood: Signal<Option<&'static str>>) -> impl IntoElement {
    dynamic(move || {
        let current = mood.get();
        view()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .children(MOODS.into_iter().map(move |(label, value)| chip(label, current == value, move || mood.set(value))))
            .into_element()
    })
}

/// The heading of one shelf: what it is, and what it comes from.
fn shelf_heading(shelf: &RecommendationShelf) -> View {
    view()
        .gap_1()
        .child(text(shelf.title.clone()).font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
        .child((!shelf.subtitle.is_empty()).then(|| text(shelf.subtitle.clone()).text_sm().text_color(theme().muted_foreground)))
}

/// What to watch next, and what it comes from: rows when the server has them, one list otherwise
/// or in a mood. A server that has no recommendations at all says nothing.
fn recommendations_section(
    recommendations: Resource<Recommended, String>,
    page_owner: Owner,
    mood: Signal<Option<&'static str>>,
    dismissed: Signal<Vec<Uuid>>,
    rec_gen: Signal<u32>,
) -> AnyElement {
    let error = recommendations.error();
    // The server not having them is said once, by the stats; a failure of its own is said here.
    if error.as_deref() == Some(UNSUPPORTED) {
        return view().into_element();
    }
    let hidden = dismissed.get();
    let on_dismiss = move |id: Uuid| move || dismiss(id, page_owner, dismissed, rec_gen);
    let columns = if is_wide() { 3.0 } else { 2.0 };
    let width = (screen().width.0 - 2.0 * inset() - (columns - 1.0) * 12.0) / columns;
    let mood_now = mood.get();

    let found = recommendations.get();
    let note = match &found {
        Some(Recommended::List(list)) => Some(list.reason.clone()),
        _ => None,
    };
    let body = if let Some(error) = error {
        failed("recommendations", error)
    } else {
        match found {
            None => loading(),
            Some(Recommended::List(list)) => {
                let items: Vec<&RecommendedItem> = list.items.iter().filter(|item| !hidden.contains(&item.id)).collect();
                if items.is_empty() {
                    ui::empty(if mood_now.is_some() {
                        "Nothing matches this mood yet."
                    } else {
                        "No recommendations yet. Watch something and they will show up here."
                    })
                    .into_element()
                } else {
                    view()
                        .flex_row()
                        .flex_wrap()
                        .gap_3()
                        .children(items.into_iter().map(|item| recommendation(width, item, on_dismiss(item.id))))
                        .into_element()
                }
            }
            Some(Recommended::Shelves(shelves)) => {
                let rows: Vec<AnyElement> = shelves
                    .iter()
                    .filter_map(|shelf| {
                        let items: Vec<&RecommendedItem> =
                            shelf.items.iter().filter(|item| !hidden.contains(&item.id)).collect();
                        (!items.is_empty()).then(|| {
                            view()
                                .gap_3()
                                .child(shelf_heading(shelf))
                                .child(
                                    scroll().horizontal().scrollbar(false).child(
                                        view().flex_row().gap_3().children(
                                            items
                                                .into_iter()
                                                .map(|item| recommendation(SHELF_CARD_WIDTH, item, on_dismiss(item.id))),
                                        ),
                                    ),
                                )
                                .into_element()
                        })
                    })
                    .collect();
                if rows.is_empty() {
                    ui::empty("No recommendations left. Watch something and they will show up here.").into_element()
                } else {
                    view().gap_6().children(rows).into_element()
                }
            }
        }
    };
    view()
        .gap_3()
        .child(heading("Recommended for you", note))
        .child(moods(mood))
        .child(body)
        .into_element()
}

// ---- History ------------------------------------------------------------------------------

/// What a title says of how far it was watched: Watched, or the part of it.
fn progress_badge(item: &WatchHistoryItem) -> View {
    let (label, done) = if item.completed {
        ("Watched".to_owned(), true)
    } else {
        (format!("{}%", item.progress_percent.clamp(0.0, 100.0).round()), false)
    };
    view()
        .px_2()
        .py_1()
        .rounded_full()
        .border_1()
        .border_color(if done { theme().primary } else { theme().border })
        .bg(if done { theme().primary } else { theme().card })
        .child(text(label).text_sm().font_weight(FontWeight::MEDIUM).text_color(if done {
            theme().primary_foreground
        } else {
            theme().foreground
        }))
}

/// The line under a title of the history: its show and number, how often it was played, when last.
fn history_detail(item: &WatchHistoryItem) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(show) = item.series_name.as_ref().filter(|show| !show.is_empty()) {
        parts.push(show.clone());
    }
    if let (Some(season), Some(episode)) = (item.season_number, item.episode_number) {
        parts.push(format!("S{season}E{episode}"));
    }
    parts.push(counted(item.play_count.max(0) as u64, "play", "plays"));
    if let Some(day) = item.last_played_at.as_deref().and_then(|at| at.get(..10)) {
        parts.push(day.to_owned());
    }
    parts.join(" · ")
}

fn history_row(item: &WatchHistoryItem) -> AnyElement {
    let detail = history_detail(item);
    let route = route_for(&item.kind, item.id);
    let body = || {
        view()
            .flex_row()
            .items_center()
            .gap_3()
            .px_4()
            .py_3()
            .min_h(px(56.0))
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap_1()
                    .child(text(item.title.clone()).number_of_lines(1).font_weight(FontWeight::MEDIUM).text_color(theme().foreground))
                    .child(text(detail.clone()).text_sm().number_of_lines(1).text_color(theme().muted_foreground)),
            )
            .child(item.favorite.then(|| nsh_icon::icon(Phosphor::Heart).size(px(16.0)).text_color(theme().muted_foreground)))
            .child(progress_badge(item))
    };
    match route {
        Some(route) => {
            let label = format!("{}, {detail}", item.title);
            button()
                .accessibility_label(label)
                .w_full()
                .transition_colors()
                .duration(motion::INSTANT)
                .active(|s| s.bg(theme().accent))
                .focus_visible(|s| s.bg(theme().accent))
                .on_press(move || nav::push(route.clone()))
                .child(body())
                .into_element()
        }
        None => body().into_element(),
    }
}

/// The titles watched, the latest first.
fn history_section(history: Resource<WatchHistoryResponse, String>) -> AnyElement {
    if let Some(error) = history.error() {
        if error == UNSUPPORTED {
            return view().into_element();
        }
        return failed("your watch history", error);
    }
    let Some(page) = history.get() else {
        return loading();
    };
    if page.items.is_empty() {
        return ui::empty(EMPTY).into_element();
    }
    let rows = page.items.iter().map(history_row).collect();
    view()
        .gap_3()
        .child(heading("Watch history", None))
        .child(ui::menu_group(rows))
        .child(
            text(format!("Showing {} of {}", page.items.len(), page.total_count.max(page.items.len() as i64)))
                .text_sm()
                .text_color(theme().muted_foreground),
        )
        .into_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: &str) -> WatchHistoryItem {
        WatchHistoryItem {
            id: Uuid::nil(),
            title: "Pilot".into(),
            kind: kind.into(),
            series_id: None,
            series_name: Some("Show".into()),
            season_number: Some(2),
            episode_number: Some(5),
            year: None,
            runtime_seconds: None,
            playback_position_seconds: 0,
            progress_percent: 40.0,
            play_count: 1,
            completed: false,
            favorite: false,
            last_played_at: Some("2026-12-01T20:15:00Z".into()),
        }
    }

    #[test]
    fn episode_detail_has_show_number_plays_and_day() {
        assert_eq!(history_detail(&item("Episode")), "Show · S2E5 · 1 play · 2026-12-01");
    }

    #[test]
    fn detail_without_a_number_or_date_leaves_them_out() {
        let mut movie = item("Movie");
        movie.series_name = None;
        movie.season_number = None;
        movie.play_count = 3;
        movie.last_played_at = None;
        assert_eq!(history_detail(&movie), "3 plays");
    }

    #[test]
    fn kinds_map_to_pages() {
        assert!(matches!(route_for("Movie", Uuid::nil()), Some(Route::MediaDetail { media_type: MediaType::Movie, .. })));
        assert!(matches!(route_for("Series", Uuid::nil()), Some(Route::MediaDetail { media_type: MediaType::Series, .. })));
        assert!(route_for("Nonsense", Uuid::nil()).is_none());
    }

    #[test]
    fn counted_agrees_with_one() {
        assert_eq!(counted(1, "day", "days"), "1 day");
        assert_eq!(counted(0, "day", "days"), "0 days");
    }
}
