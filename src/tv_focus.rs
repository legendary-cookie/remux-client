//! Where the keys (a TV's remote, a keyboard, a controller) go between the parts of a page, where
//! the platform's own search for the nearest view would go elsewhere (Remux's `TvFocus`): down
//! from the hero to the first row, up and down between rows to the first card of a row, up from
//! the first row to Play, up from the hero to the menu. Within a row and along the hero's
//! buttons, left and right are the platform's own (Android's focus search; on Linux the app's,
//! `linux/arrows.rs`). On every device: what moves the focus by itself (back to what opened a page,
//! onto a place's first element) only while keys drive the app (`ui::tokens::keys`).
//!
//! Each page has a [`Scope`] of its own, in its context, so a page opened over another does not
//! send the keys to the one under it. The parts register the views the keys jump to; the keys
//! are taken from the platform with `capture_keys` where a part sends them elsewhere.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use nsh_core::keyboard::KeyCapture;
use nsh_core::keymap::Keystroke;
use nsh_core::prelude::*;
use nsh_core::{RevealOptions, ScrollAlignment};

#[derive(Default)]
struct Targets {
    /// The play button of the hero's item in view.
    play: Option<ElementRef>,
    /// The page's scroll view, which goes back to the top with the focus on the hero, and its
    /// glides from row to row.
    page: Option<ElementRef>,
    glide: Option<crate::glide::Glide>,
    /// What is above the rows where there is no hero (Discover's chips): up from the first row.
    top: Option<ElementRef>,
    /// The first card of each row, by the row's place on the page. A row without cards (an empty
    /// library) has none, and is passed over.
    rows: BTreeMap<usize, (u64, ElementRef)>,
}

thread_local! {
    static SCOPES: RefCell<HashMap<u64, Targets>> = RefCell::default();
    static MENU: Cell<Option<ElementRef>> = const { Cell::new(None) };
    static MUSIC_BAR: Cell<Option<(u64, ElementRef)>> = const { Cell::new(None) };
    static NEXT: Cell<u64> = const { Cell::new(1) };
    /// Monotonic restore generation: incremented on every sheet open/close so delayed restore
    /// timers from obsolete closes never steal focus from a newer modal.
    static RESTORE_GEN: Cell<u64> = const { Cell::new(0) };
    /// The scopes there are, the last made last: the menu goes down into the top one.
    static STACK: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    /// Saved focus targets across nested/overlapping modal sheets, keyed by unique entry id.
    static SHEET_RETURNS: RefCell<FocusRestoreStack> = RefCell::default();
}

/// Outcome of removing a specific modal entry from [`FocusHistory`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveOutcome<T> {
    /// The removed entry was the topmost active modal: restore focus to `Some(target)` or fallback.
    RestoreTop(Option<T>),
    /// The removed entry was beneath a newer modal (or absent): do not steal focus from the top modal.
    RemovedNonTop,
}

/// Pure, keyed stack of focus return targets across nested/overlapping sheets and modals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusHistory<T> {
    stack: Vec<(u64, Option<T>)>,
}

impl<T> Default for FocusHistory<T> {
    fn default() -> Self {
        Self { stack: Vec::new() }
    }
}

impl<T> FocusHistory<T> {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::default()
    }

    /// Pushes a keyed modal entry onto the top of the stack.
    pub fn push_entry(&mut self, id: u64, target: Option<T>) {
        self.stack.push((id, target));
    }

    /// Removes the entry with `id`. Only returns [`RemoveOutcome::RestoreTop`] when `id` was the
    /// topmost active modal; closing an older obscured sheet removes only its own entry without
    /// stealing focus from a newer top sheet.
    pub fn remove_entry(&mut self, id: u64) -> RemoveOutcome<T> {
        let Some(pos) = self.stack.iter().rposition(|(entry_id, _)| *entry_id == id) else {
            return RemoveOutcome::RemovedNonTop;
        };
        let is_top = pos + 1 == self.stack.len();
        let (_, target) = self.stack.remove(pos);
        if is_top {
            RemoveOutcome::RestoreTop(target)
        } else {
            RemoveOutcome::RemovedNonTop
        }
    }

    #[allow(dead_code)]
    pub fn push(&mut self, target: Option<T>) {
        let id = self.stack.last().map_or(1, |(id, _)| id + 1);
        self.push_entry(id, target);
    }

    #[allow(dead_code)]
    pub fn pop(&mut self) -> Option<T> {
        self.stack.pop().and_then(|(_, target)| target)
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.stack.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.stack.clear();
    }
}

/// Focus restoration stack for modal sheets.
pub type FocusRestoreStack = FocusHistory<ElementRef>;

fn bump_restore_gen() -> u64 {
    RESTORE_GEN.with(|slot| {
        let next = slot.get().wrapping_add(1);
        slot.set(next);
        next
    })
}

fn next_id() -> u64 {
    NEXT.with(|next| {
        let id = next.get();
        next.set(id + 1);
        id
    })
}

/// The targets of one page.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scope(u64);

impl Scope {
    /// A scope for the page being made, provided to what it makes; gone with the page.
    pub fn provide() -> Scope {
        let scope = Scope(next_id());
        SCOPES.with(|scopes| scopes.borrow_mut().insert(scope.0, Targets::default()));
        STACK.with(|stack| stack.borrow_mut().push(scope.0));
        cleanup(move || {
            SCOPES.with(|scopes| scopes.borrow_mut().remove(&scope.0));
            STACK.with(|stack| stack.borrow_mut().retain(|id| *id != scope.0));
        });
        provide_context(scope);
        scope
    }

    /// The scope of the page made last that is still there: where the menu goes down into.
    pub fn top() -> Scope {
        Scope(STACK.with(|stack| stack.borrow().last().copied().unwrap_or(0)))
    }

    /// The scope of the page being made (read while building, not in a listener).
    pub fn current() -> Scope {
        use_context::<Scope>().unwrap_or(Scope(0))
    }

    fn with<R>(self, f: impl FnOnce(&mut Targets) -> R) -> Option<R> {
        SCOPES.with(|scopes| scopes.borrow_mut().get_mut(&self.0).map(f))
    }

    /// The hero's play button is `target` (of the item in view).
    pub fn set_play(self, target: ElementRef) {
        self.with(|targets| targets.play = Some(target));
    }

    /// Up from the first row goes to `target`, on a page without a hero.
    pub fn set_top(self, target: ElementRef) {
        self.with(|targets| targets.top = Some(target));
    }

    /// The page scrolls in `target`: it calls [`Scope::page_scrolled`] as it scrolls.
    pub fn set_page(self, target: ElementRef) {
        let glide = crate::glide::Glide::new(target, false);
        self.with(|targets| {
            targets.page = Some(target);
            targets.glide = Some(glide);
        });
    }

    /// What the page's scroll view calls as it scrolls (for its glides).
    pub fn page_scrolled(self, event: &ScrollEvent) {
        if let Some(glide) = self.with(|targets| targets.glide).flatten() {
            glide.scrolled(event);
        }
    }

    /// The first card of the row at `row` is `target`, until the row goes.
    pub fn set_row(self, row: usize, target: ElementRef) {
        let id = next_id();
        self.with(|targets| targets.rows.insert(row, (id, target)));
        cleanup(move || {
            self.with(|targets| {
                if targets.rows.get(&row).is_some_and(|(kept, _)| *kept == id) {
                    targets.rows.remove(&row);
                }
            });
        });
    }

    /// To the hero's play button, with the page back at its top.
    pub fn to_play(self) -> bool {
        let Some((play, page, glide)) = self.with(|targets| (targets.play, targets.page, targets.glide)) else { return false };
        let moved = focus(play);
        // The page to its top after the focus: Android brings a focused view into view itself,
        // which cut a scroll started before it short (the hero half on screen).
        match (glide, page) {
            (Some(glide), _) if crate::ui::tokens::is_tv() => {
                // From where it was before Android's own scroll, in the same frame.
                let from = glide.offset();
                glide.center_undo(from);
                glide.to(0.0);
            }
            (_, Some(page)) => {
                page.scroll_to_offset(px(0.0), true);
                set_timeout(std::time::Duration::from_millis(300), move || page.scroll_to_offset(px(0.0), true));
            }
            _ => {}
        }
        if moved {
            // At the top at once, not when the scroll has come there: the menu over it shows,
            // for up to reach.
            mark_top(crate::nav::place_untracked());
        }
        moved
    }

    /// To the first card of the first row after `row` (`None`: the first row of the page),
    /// or to the visible music mini-bar when already at the last row.
    pub fn to_row_after(self, row: Option<usize>) -> bool {
        let next = self
            .with(|targets| match row {
                Some(row) => targets.rows.range(row + 1..).next().map(|(_, (_, target))| *target),
                None => targets.rows.values().next().map(|(_, target)| *target),
            })
            .flatten();
        if self.focus_row(next) {
            return true;
        }
        to_music_bar()
    }

    /// To the first card of the last row on this page, falling back to Play or top.
    pub fn to_last_row(self) -> bool {
        let last = self.with(|targets| targets.rows.values().next_back().map(|(_, target)| *target)).flatten();
        self.focus_row(last) || self.to_play() || focus(self.with(|targets| targets.top).flatten())
    }

    /// To the first card of the row before `row`, or the hero's play button above the first row.
    pub fn to_row_before(self, row: usize) -> bool {
        let before = self.with(|targets| targets.rows.range(..row).next_back().map(|(_, (_, target))| *target)).flatten();
        self.focus_row(before) || self.to_play() || focus(self.with(|targets| targets.top).flatten())
    }
}

fn focus(target: Option<ElementRef>) -> bool {
    match target {
        Some(target) => {
            target.focus();
            true
        }
        None => false,
    }
}

impl Scope {
    /// The focus to the first card of a row, and the row to the middle of the screen, so the row
    /// below it shows too (Remux: `scroll-margin-block: 30vh`). Android only scrolls it into view.
    /// On a TV the page glides there (`glide`).
    fn focus_row(self, target: Option<ElementRef>) -> bool {
        let Some(target) = target else { return false };
        target.focus();
        match self.with(|targets| targets.glide).flatten() {
            Some(glide) if crate::ui::tokens::is_tv() => glide.center(target),
            _ => target.reveal(RevealOptions::default().vertical(ScrollAlignment::Center).horizontal(ScrollAlignment::Nearest)),
        }
        true
    }
}

thread_local! {
    /// What was pressed last to open a page (a card, a tile, a row), and what opened each page
    /// of each place, by depth: Back gives the focus back to it, which NSH's stack does not.
    static PRESSED: Cell<Option<(ElementRef, f64)>> = const { Cell::new(None) };
    static OPENERS: RefCell<HashMap<crate::nav::Place, Vec<Option<ElementRef>>>> = RefCell::default();
}

/// `target` was pressed: if it opens a page, Back comes back to it (when keys drive the app).
pub fn pressed(target: ElementRef) {
    crate::components::note_activity();
    PRESSED.with(|pressed| pressed.set(Some((target, nsh_core::time::unix_ms()))));
}

fn recent_pressed() -> Option<ElementRef> {
    let now = nsh_core::time::unix_ms();
    PRESSED.with(Cell::get).filter(|(_, at)| now - at < 1000.0).map(|(target, _)| target)
}

/// Saves `target` (or the most recently pressed focusable view) under a unique modal entry id
/// and cancels any pending obsolete focus-restore timers from earlier sheet closes.
pub fn push_sheet_return(target: Option<ElementRef>) -> u64 {
    let saved = target.or_else(recent_pressed);
    let entry_id = next_id();
    bump_restore_gen();
    SHEET_RETURNS.with(|stack| stack.borrow_mut().push_entry(entry_id, saved));
    entry_id
}

/// Removes the modal entry for `entry_id` and schedules focus restoration ONLY if it was the
/// topmost active modal and keys drive the app.
pub fn remove_sheet_return(entry_id: u64) -> bool {
    let outcome = SHEET_RETURNS.with(|stack| stack.borrow_mut().remove_entry(entry_id));
    match outcome {
        RemoveOutcome::RestoreTop(saved) if crate::ui::tokens::keys_now() => {
            let generation = bump_restore_gen();
            global::<SheetRestore>().set(SheetRestore(Some((saved, generation))));
            true
        }
        _ => false,
    }
}

thread_local! {
    /// What was pressed to start the player (a channel of the guide), for its close.
    static PLAYED_FROM: Cell<Option<ElementRef>> = const { Cell::new(None) };
}

/// The player opens: what was pressed just before (within a second) gets the focus back when it
/// closes.
pub fn played() {
    let now = nsh_core::time::unix_ms();
    let from = PRESSED.with(Cell::take).filter(|(_, at)| now - at < 1000.0).map(|(target, _)| target);
    PLAYED_FROM.with(|kept| kept.set(from));
}

/// The player closed: the focus back to what started it, if that is known.
pub fn back_from_player() -> bool {
    match PLAYED_FROM.with(Cell::take) {
        Some(from) if crate::ui::tokens::keys_now() => {
            global::<GiveBack>().set(GiveBack(Some(from)));
            true
        }
        _ => false,
    }
}

/// A page was opened over `place`, at `depth`: by what was pressed last.
pub fn opened(place: crate::nav::Place, depth: usize) {
    // Only a press that opened it: one of a while ago (a row that marked something watched) did not.
    let now = nsh_core::time::unix_ms();
    let opener = PRESSED.with(Cell::take).filter(|(_, at)| now - at < 1000.0).map(|(target, _)| target);
    OPENERS.with(|openers| {
        let mut openers = openers.borrow_mut();
        let list = openers.entry(place).or_default();
        list.truncate(depth.saturating_sub(1));
        list.push(opener);
    });
}

/// The pages of `place` over `depth` closed: the focus back to what opened the lowest of them,
/// once the page under it is shown again (NSH's slide takes 300 ms).
pub fn closed(place: crate::nav::Place, depth: usize) {
    let opener = OPENERS.with(|openers| {
        let mut openers = openers.borrow_mut();
        let list = openers.entry(place).or_default();
        let opener = list.get(depth).copied().flatten();
        list.truncate(depth);
        opener
    });
    if let (true, Some(opener)) = (crate::ui::tokens::keys_now(), opener) {
        // Not a timer of this listener's: it belongs to the page that is going, and goes with it.
        // The shell's, which stays (`give_back`).
        global::<GiveBack>().set(GiveBack(Some(opener)));
    }
}

/// What gets the focus back once the page under a closed one shows again.
#[derive(Clone, Copy, Default)]
struct GiveBack(Option<ElementRef>);

/// What gets the focus back once a modal sheet closes (scheduled on the shell so it survives
/// the sheet being unmounted).
#[derive(Clone, Copy, Default, PartialEq)]
struct SheetRestore(Option<(Option<ElementRef>, u64)>);

/// The first element of `place` to get the focus once the place shows (a view that is not shown
/// takes none). Through the shell: a timer of the caller's (a row of the menu, which closes with
/// the press) would go with it.
#[derive(Clone, Copy, Default, PartialEq)]
struct FirstLater(Option<(crate::nav::Place, u64)>);

pub fn to_first_later(place: crate::nav::Place) {
    global::<FirstLater>().set(FirstLater(Some((place, next_id()))));
}

/// Gives the focus back to what opened a page or sheet that closed, and to a place's first
/// element: made once, by the shell.
pub fn give_back() {
    effect(|| {
        // Only when keys drive the app: a click on the menu leaves the focus alone.
        if let FirstLater(Some((place, _))) = global::<FirstLater>().get()
            && crate::ui::tokens::keys_now()
        {
            set_timeout(std::time::Duration::from_millis(150), move || to_first(place));
        }
    });
    effect(|| {
        if let GiveBack(Some(opener)) = global::<GiveBack>().get() {
            // Once NSH's slide has shown the page under it (300 ms).
            set_timeout(std::time::Duration::from_millis(400), move || opener.focus());
        }
    });
    effect(|| {
        if let SheetRestore(Some((saved, generation))) = global::<SheetRestore>().get()
            && crate::ui::tokens::keys_now()
        {
            // Once the sheet's dismiss animation finishes; bail out if a newer modal opened or
            // another restore superseded `generation` in the meantime.
            set_timeout(std::time::Duration::from_millis(220), move || {
                if !crate::ui::tokens::keys_now() || RESTORE_GEN.with(Cell::get) != generation {
                    return;
                }
                if let Some(target) = saved {
                    target.focus();
                } else if !crate::pages::player::is_open_untracked() && !Scope::top().to_play() {
                    to_first(crate::nav::place_untracked());
                }
            });
        }
    });
}

/// Registers the music mini-bar button target for TV remote reachability until unmounted.
pub fn set_music_bar(target: ElementRef) {
    let id = next_id();
    MUSIC_BAR.with(|bar| bar.set(Some((id, target))));
    cleanup(move || {
        MUSIC_BAR.with(|bar| {
            if bar.get().is_some_and(|(kept, _)| kept == id) {
                bar.set(None);
            }
        });
    });
}

/// Moves focus to the music mini-bar when it is visible.
pub fn to_music_bar() -> bool {
    focus(MUSIC_BAR.with(Cell::get).map(|(_, target)| target))
}

/// The menu is `target`: one for the app.
pub fn set_menu(target: ElementRef) {
    MENU.with(|menu| menu.set(Some(target)));
}

/// To the menu (shown first: a hidden view takes no focus).
pub fn to_menu() -> bool {
    mark_top(crate::nav::place_untracked());
    focus(MENU.with(Cell::get))
}

/// The first page of `place` is at its top.
fn mark_top(place: crate::nav::Place) {
    let scrolled = global::<Scrolled>();
    if scrolled.with_untracked(|scrolled| scrolled.0[place.index()]) {
        scrolled.update(|scrolled| scrolled.0[place.index()] = false);
    }
}

/// What a row of cards takes of the arrow keys on a TV: up and down, to the rows around it
/// ([`row_keys`]), and right on its last card (`at_end`), which then stays where it is: Android
/// would go on to the nearest card, in another row.
pub fn row_capture(at_end: impl Fn() -> bool + 'static) -> impl Fn() -> KeyCapture + 'static {
    move || if at_end() { capture(&["up", "down", "right"]) } else { capture(&["up", "down"]) }
}

/// The keys [`row_capture`] takes, for the row at `place` of `scope`: up and down to the first
/// card of the row above or below.
pub fn row_keys(scope: Scope, place: usize) -> impl Fn(&nsh_core::keyboard::KeyEvent) + 'static {
    move |event: &nsh_core::keyboard::KeyEvent| match event.key.as_ref() {
        "ArrowDown" => {
            scope.to_row_after(Some(place));
        }
        "ArrowUp" => {
            scope.to_row_before(place);
        }
        _ => {}
    }
}

/// The arrow keys a part takes from Android, to send the focus itself.
pub fn capture(directions: &[&str]) -> KeyCapture {
    let keys: Vec<Keystroke> = directions.iter().filter_map(|key| Keystroke::parse(key, os()).ok()).collect();
    KeyCapture::Keys(Arc::from(keys))
}

/// Whether the first page of each place is scrolled away from its top (by place), and the scroll
/// view of each, for Back on a TV: away from the top it goes back up, at the top it opens the
/// menu, which only shows there.
#[derive(Clone, Copy, Default, PartialEq)]
struct Scrolled([bool; 4]);

thread_local! {
    static ROOT_SCROLLS: RefCell<HashMap<crate::nav::Place, ElementRef>> = RefCell::default();
}

/// The first page of `place` scrolls in `target`: what its scroll view calls as it scrolls.
pub fn root_scroll(place: crate::nav::Place, target: ElementRef) -> impl Fn(&ScrollEvent) + Copy + 'static {
    ROOT_SCROLLS.with(|scrolls| scrolls.borrow_mut().insert(place, target));
    move |event: &ScrollEvent| {
        crate::components::note_activity();
        let down = event.offset.y.0 > 24.0;
        let scrolled = global::<Scrolled>();
        if scrolled.with_untracked(|scrolled| scrolled.0[place.index()] != down) {
            scrolled.update(|scrolled| scrolled.0[place.index()] = down);
        }
    }
}

/// Whether the first page of `place` is at its top (tracked where it is read).
pub fn at_top(place: crate::nav::Place) -> bool {
    !global::<Scrolled>().with(|scrolled| scrolled.0[place.index()])
}

/// The first page of `place` back at its top: the focus on the hero's play button where it has
/// one, else on the menu.
pub fn to_top(place: crate::nav::Place) {
    if let Some(page) = ROOT_SCROLLS.with(|scrolls| scrolls.borrow().get(&place).copied()) {
        page.scroll_to_offset(px(0.0), true);
    }
    global::<Scrolled>().update(|scrolled| scrolled.0[place.index()] = false);
    to_first(place);
}

thread_local! {
    /// What the remote starts on in each place's first page: Home's Play, Discover's search
    /// field, Media's first tile, Live TV's Channels.
    static FIRSTS: RefCell<HashMap<crate::nav::Place, Rc<dyn Fn() -> bool>>> = RefCell::default();
}

/// The first page of `place` starts on what `focus` gives the focus to (whether it could).
pub fn set_first(place: crate::nav::Place, focus: impl Fn() -> bool + 'static) {
    FIRSTS.with(|firsts| firsts.borrow_mut().insert(place, Rc::new(focus)));
}

/// The first page of `place` starts on `target`.
pub fn set_first_view(place: crate::nav::Place, target: ElementRef) {
    set_first(place, move || {
        target.focus();
        true
    });
}

/// The focus to the first element of `place`'s first page (else the menu).
pub fn to_first(place: crate::nav::Place) {
    let first = FIRSTS.with(|firsts| firsts.borrow().get(&place).cloned());
    if !first.is_some_and(|first| first()) {
        to_menu();
    }
}

#[cfg(test)]
mod tests {
    use super::{FocusHistory, RemoveOutcome};

    #[test]
    fn focus_history_push_pop_and_empty_fallback() {
        let mut history = FocusHistory::<u32>::new();
        assert!(history.is_empty());
        assert_eq!(history.len(), 0);
        assert_eq!(history.pop(), None);

        history.push(Some(42));
        assert!(!history.is_empty());
        assert_eq!(history.len(), 1);
        assert_eq!(history.pop(), Some(42));
        assert!(history.is_empty());
        assert_eq!(history.pop(), None);
    }

    #[test]
    fn focus_history_preserves_nested_sheet_order_with_missing_targets() {
        let mut history = FocusHistory::<&'static str>::default();
        history.push_entry(1, Some("hero-play"));
        history.push_entry(2, None);
        history.push_entry(3, Some("settings-playback"));
        assert_eq!(history.len(), 3);

        // Innermost sheet restores its own target.
        assert_eq!(history.remove_entry(3), RemoveOutcome::RestoreTop(Some("settings-playback")));
        // Middle sheet had no saved target -> RestoreTop(None) triggers fallback without losing outer target.
        assert_eq!(history.remove_entry(2), RemoveOutcome::RestoreTop(None));
        // Outermost sheet still restores its original target.
        assert_eq!(history.remove_entry(1), RemoveOutcome::RestoreTop(Some("hero-play")));
        assert!(history.is_empty());
    }

    #[test]
    fn focus_history_out_of_order_close_does_not_steal_focus_from_newer_top_sheet() {
        let mut history = FocusHistory::<&'static str>::new();
        history.push_entry(10, Some("card-1"));
        history.push_entry(20, Some("item-menu-row"));
        assert_eq!(history.len(), 2);

        // Older sheet (10) closes underneath newer top sheet (20): remove only 10, do NOT restore.
        assert_eq!(history.remove_entry(10), RemoveOutcome::RemovedNonTop);
        assert_eq!(history.len(), 1);

        // Closing already-removed id is a safe no-op.
        assert_eq!(history.remove_entry(10), RemoveOutcome::RemovedNonTop);

        // Newer top sheet (20) still restores its own target when it later closes.
        assert_eq!(history.remove_entry(20), RemoveOutcome::RestoreTop(Some("item-menu-row")));
        assert!(history.is_empty());
    }

    #[test]
    fn focus_history_clear_resets_stack() {
        let mut history = FocusHistory::<usize>::new();
        history.push(Some(1));
        history.push(Some(2));
        history.clear();
        assert!(history.is_empty());
        assert_eq!(history.pop(), None);
    }
}
