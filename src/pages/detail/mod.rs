//! A title's page (Remux's `MediaDetailView`): its hero, what it is about, its seasons and
//! episodes for a show, and its cast. It opens with what a list loaded of the title, and the page's
//! own request (with the cast) replaces that when it is there.

pub mod seasons;

use nsh_base::{button, theme};
use nsh_core::prelude::*;
use nsh_icon::labeled_icon;
use nsh_icon_phosphor::Phosphor;
use uuid::Uuid;

use crate::components::{cast_row, hero_item, media_info, story_teaser, trailers_row, HeroKind};
use crate::hooks::server;
use crate::media::{self, CardVariant, Media, MediaType};
use crate::nav;
use crate::tv_focus;
use crate::ui::{self, tokens::{is_tv, is_wide, motion, scrim}};

/// The height of the page's hero: a phone shows the story just below it (Remux: 60% of the screen,
/// `lg:min-h-140` on a wide one).
fn hero_height() -> f32 {
    if is_wide() { 560.0 } else { crate::ui::tokens::screen().height.0 * 0.6 }
}

/// The page of the title `id`.
pub fn detail(id: Uuid) -> AnyElement {
    let focus = tv_focus::Scope::provide();
    let page = element_ref();
    focus.set_page(page);
    // Loaded again when the title was watched, marked or favorited, or pulled to refresh: not on
    // another title's change (a trailer that played), which would make the page again and leave the
    // remote's focus on Play, not on what started it (a resource loads again on each change of
    // what it reads, the same value or not).
    let changes = computed(move || {
        let last = crate::user_data::last();
        (last.ids.contains(&id).then_some(last.seq), crate::refresh::pulls())
    });
    let details = resource(
        move || Some(changes.get()),
        move |_, _| async move { server().media_details(id).await.map_err(|error| error.to_string()) },
    );
    let item = move || details.get().flatten().or_else(|| media::recent(id));
    crate::stack::page(
        view()
            .flex_1()
            .bg(theme().background)
            .child(
                crate::refresh::refreshable(scroll()).flex_1().scrollbar(false).element_ref(&page).on_scroll(move |event: &ScrollEvent| focus.page_scrolled(event)).child(dynamic(move || match item() {
                    Some(item) => untracked(move || content(item, details.get().flatten().is_some()).into_element()),
                    None => match details.error() {
                        Some(error) => ui::empty(format!("Could not load it: {error}")).pt(px(120.0)).into_element(),
                        None if details.loading() => view().h(px(400.0)).items_center().justify_center().child(ui::spinner()).into_element(),
                        None => ui::empty("Not found").pt(px(120.0)).into_element(),
                    },
                })),
            )
            // The way back on a phone; a TV has its remote's Back.
            .child((!is_tv()).then(back_button)),
    )
}

/// A round glass Back at the top left, over the hero.
fn back_button() -> impl IntoElement {
    view().absolute().top_0().left_0().pt_safe_area_plus(px(12.0)).pl(px(16.0)).child(
        button()
            .size(px(40.0))
            .rounded_full()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(theme().border)
            .bg(scrim())
            .text_color(theme().foreground)
            .test_id("page-back")
            .accessibility_label("Back")
            .transition_transform()
            .duration(motion::FAST)
            .active(|s| s.scale(motion::ICON_PRESS_SCALE))
            .on_press(|| { crate::stack::back(); })
            .child(labeled_icon(Phosphor::CaretLeft, "Back").size(px(22.0))),
    )
}

/// The page of `item`: `full` once its own request is in (which brings the cast).
fn content(item: Media, full: bool) -> impl IntoElement {
    let open = nav::open_media;
    let series = item.is_series();
    view()
        .pb(crate::ui::tokens::bottom_room(140.0))
        .child(view().w_full().h(px(hero_height())).child(hero_item(item.clone(), HeroKind::Page, true, open)))
        // A phone's hero has no room for the story: its start under it, with More.
        .child((!is_wide()).then(|| story_teaser(&item)).flatten())
        // What to watch first (a show's episodes, the trailers, the cast); what it is about at
        // the bottom, as the hero's More info has it. The remote's rows: the seasons (0), their
        // episodes (1), the trailers (2), the cast (3), about it (4), more like this (5),
        // special features (6).
        .child(series.then(|| seasons::seasons(item.clone(), 0)))
        .child(full.then(|| trailers_row(&item, 2)).flatten())
        .child(full.then(|| cast_row(&item, 3)).flatten())
        .child(media_info(&item, 4))
        .child((full && matches!(item.media_type, MediaType::Movie | MediaType::Series)).then(|| similar_row(item.id, 5)))
        .child((full && matches!(item.media_type, MediaType::Movie | MediaType::Series)).then(|| special_features_row(item.id, 6)))
        .child((item.media_type == MediaType::Episode).then(|| view()))
}

/// Similar movies or series ("More like this") from `GET /Items/{id}/Similar`.
/// Hidden when empty; supports TV remote focus at row `place`.
fn similar_row(id: Uuid, place: usize) -> impl IntoElement {
    let similar = resource(move || Some(id), move |id, _| async move {
        server().similar(id, 18).await.map_err(|error| error.to_string())
    });
    let focus = tv_focus::Scope::current();
    dynamic(move || {
        let items = similar.get().unwrap_or_default();
        if items.is_empty() {
            return view().into_element();
        }
        untracked(move || {
            media_cards_row("More like this", "similar", items, CardVariant::Poster, place, focus, nav::open_media)
                .into_element()
        })
    })
}

/// Special features / extras from `GET /Users/{uid}/Items/{id}/SpecialFeatures`.
/// Hidden when empty; supports TV remote focus at row `place`.
fn special_features_row(id: Uuid, place: usize) -> impl IntoElement {
    let extras = resource(move || Some(id), move |id, _| async move {
        server().special_features(id).await.map_err(|error| error.to_string())
    });
    let focus = tv_focus::Scope::current();
    dynamic(move || {
        let items = extras.get().unwrap_or_default();
        if items.is_empty() {
            return view().into_element();
        }
        untracked(move || {
            media_cards_row(
                "Special features",
                "special-features",
                items,
                CardVariant::Landscape,
                place,
                focus,
                crate::components::play_with_choice,
            )
            .into_element()
        })
    })
}

fn media_cards_row(
    title: &'static str,
    test_id: &'static str,
    items: Vec<Media>,
    variant: CardVariant,
    place: usize,
    focus: tv_focus::Scope,
    on_press: fn(Media),
) -> View {
    let count = items.len();
    let (width, height) = ui::card_size(variant);
    let gap = ui::card_gap();
    let top_room = if is_tv() { 12.0 } else { 6.0 };
    let row_space = if is_tv() { 32.0 } else { 24.0 };
    let row = element_ref();
    let arrows = ui::RowArrows::new(row);
    let focused = signal(0usize);
    let glide = crate::glide::Glide::new(row, true);
    let cards = items.into_iter().enumerate().map(move |(at, item)| {
        let me = element_ref();
        if at == 0 {
            focus.set_row(place, me);
        }
        let media = stored(item);
        ui::media_card(me, move || Some(media.with(|m| m.clone())), variant, on_press)
            .on_focus(move || {
                if focused.with_untracked(|focused| *focused != at) {
                    focused.set(at);
                }
                if is_tv() {
                    glide.show_neighbours(at, count, width, gap, 24.0);
                } else if crate::ui::tokens::keys_now() {
                    me.reveal(RevealOptions::default().horizontal(ScrollAlignment::Nearest).vertical(ScrollAlignment::Nearest));
                }
            })
    });
    let scroll = scroll()
        .element_ref(&row)
        .horizontal()
        .scrollbar(false)
        .on_scroll(move |event: &ScrollEvent| {
            arrows.scrolled(event);
            glide.scrolled(event);
        })
        .h(px(height + top_room + 16.0))
        .child(view().flex_row().gap(px(gap)).px_6().pt(px(top_room)).pb(px(16.0)).children(cards));
    view()
        .pt(px(row_space))
        .gap_3()
        .test_id(test_id)
        .child(text(title).px_6().text_xl().font_weight(FontWeight::SEMIBOLD).text_color(theme().foreground))
        .child(arrows.around(
            scroll,
            move || count as f32 * (width + gap) - gap + 48.0,
            (top_room, height),
            width + gap,
            |_| {},
        ))
        .capture_keys(tv_focus::row_capture(move || focused.get() + 1 >= count))
        .on_key_down(tv_focus::row_keys(focus, place))
}
