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
    format_watch_duration, is_unsupported, DailyActivity, GenreStat, RecommendationsResponse, ShowStat, ViewingStats,
    WatchHistoryItem, WatchHistoryResponse,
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
    let recommendations = resource(
        || Some(crate::refresh::pulls()),
        |_, _| async { server().get_recommendations(RECOMMENDATION_LIMIT).await.map_err(failure) },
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
                    .child(dynamic(move || recommendations_section(recommendations)))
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
                view()
                    .flex_row()
                    .items_end()
                    .gap_1()
                    .h(px(TALL + 28.0))
                    .p_4()
                    .rounded_lg()
                    .bg(theme().card)
                    .border_1()
                    .border_color(theme().border)
                    .children(columns),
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
fn recommendation(width: f32, item: &crate::server::RecommendedItem) -> AnyElement {
    let facts = [item.year.map(|year| year.to_string()), item.rating.map(|rating| format!("★ {rating:.1}"))]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let route = route_for(&item.kind, item.id);
    let body = view()
        .w(px(width))
        .p_4()
        .gap_1()
        .rounded_lg()
        .bg(theme().card)
        .border_1()
        .border_color(theme().border)
        .child(text(item.title.clone()).number_of_lines(2).font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
        .child((!facts.is_empty()).then(|| text(facts).text_sm().text_color(theme().muted_foreground)))
        .child(text(item.match_reason.clone()).text_sm().number_of_lines(2).text_color(theme().muted_foreground));
    match route {
        Some(route) => button()
            .accessibility_label(item.title.clone())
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

/// What to watch next, and what it comes from. A server with none to give says nothing.
fn recommendations_section(recommendations: Resource<RecommendationsResponse, String>) -> AnyElement {
    if let Some(error) = recommendations.error() {
        // The server not having them is said once, by the stats; a failure of its own is said here.
        return if error == UNSUPPORTED { view().into_element() } else { failed("recommendations", error) };
    }
    let Some(found) = recommendations.get() else {
        return view().into_element();
    };
    if found.items.is_empty() {
        return view().into_element();
    }
    let columns = if is_wide() { 3.0 } else { 2.0 };
    let width = (screen().width.0 - 2.0 * inset() - (columns - 1.0) * 12.0) / columns;
    view()
        .gap_3()
        .child(heading("Recommended for you", Some(found.reason.clone())))
        .child(view().flex_row().flex_wrap().gap_3().children(found.items.iter().map(|item| recommendation(width, item))))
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
