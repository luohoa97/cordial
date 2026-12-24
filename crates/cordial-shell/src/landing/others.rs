//! Where everything is in the layouts that can be chosen in Settings instead of the
//! shelf. Like `layout.rs`, there is no GTK in here.
//!
//! Each gives `None` where it does not fit, and the page then has the shelf or the
//! pocket.

use super::layout::{Layout, Rect, Wants, BUTTON_HEIGHT, UNDER_TITLE};
use crate::shell_config::LauncherLayout;

/// The smallest page any of them is for, the same as the shelf's.
const LEAST: (f64, f64) = super::layout::SHELF_LEAST;
/// Between buttons.
const APART: f64 = 12.0;
/// The character's picture, its width over its height.
const FIGURE: f64 = cordial_shell::character::STANDING;

/// The sidebar's width, the space inside it, and around what is beside it.
const SIDEBAR: f64 = 276.0;
const INSIDE: f64 = 18.0;
const BESIDE: f64 = 32.0;
/// The three buttons beside the character, with the usual text.
const BUTTONS: f64 = 372.0;
/// The game's picture there is no lower than this.
const COVER_LEAST: f64 = 130.0;

/// Left of everything in the backdrop, and under its games.
const EDGE: f64 = 58.0;
const UNDER_TILES: f64 = 42.0;

/// From the player card to what is beside it.
const BESIDE_CARD: f64 = 52.0;
/// A list lower than this is not worth having.
const LIST_LEAST: f64 = 150.0;

/// Cordial's name, in parts of its usual size.
fn name_size(which: LauncherLayout) -> f64 {
    match which {
        LauncherLayout::Shelf => 1.0,
        LauncherLayout::Sidebar => 25.0 / 64.0,
        LauncherLayout::Backdrop => 22.0 / 64.0,
        LauncherLayout::PlayerCard => 50.0 / 64.0,
    }
}

/// The character's width beside the sidebar's game. It is smaller where the buttons
/// would be under it, and 0 where it would be too small to look at.
fn beside_the_game(w: f64) -> f64 {
    let room = w - SIDEBAR - 2.0 * BESIDE - 14.0 - BUTTONS;
    let across = (0.255 * w).min(340.0).min(room);
    if across < 150.0 {
        0.0
    } else {
        across
    }
}

/// Its left and its width in front of the backdrop. In a window larger than the one it
/// was drawn for it is further from the edge.
fn on_the_backdrop(w: f64, h: f64) -> (f64, f64) {
    let across = (0.41 * w).min(0.73 * h * FIGURE).min(w - EDGE - BUTTONS - 12.0);
    (w - across - 12.0 - 0.2 * (w - 1024.0).max(0.0), across)
}

fn card_width(w: f64) -> f64 {
    (0.352 * w).clamp(240.0, 440.0)
}

/// Left of the player card and right of its list. Less in a small window, where the
/// list had no room for who made a game and when it was played.
fn card_edge(w: f64) -> f64 {
    (32.0 + 0.2 * (w - 700.0)).clamp(32.0, EDGE)
}

/// How wide the lines about what is installed may be.
pub fn text_room(which: LauncherLayout, w: f64) -> f64 {
    match which {
        LauncherLayout::Shelf => super::layout::text_room(w),
        LauncherLayout::Sidebar | LauncherLayout::Backdrop => SIDEBAR - 2.0 * INSIDE,
        LauncherLayout::PlayerCard => (w - 2.0 * card_edge(w) - card_width(w) - BESIDE_CARD - 92.0).max(1.0),
    }
}

/// How wide what is said about the chosen game may be, or 0 where nothing is.
pub fn about_room(which: LauncherLayout, w: f64, h: f64) -> f64 {
    let room = match which {
        LauncherLayout::Sidebar => w - SIDEBAR - 2.0 * BESIDE - beside_the_game(w) - 14.0,
        LauncherLayout::Backdrop => on_the_backdrop(w, h).0 - EDGE - 6.0,
        _ => return 0.0,
    };
    room.max(1.0)
}

/// Whether the page is large enough for any of them. Nothing has to be measured for
/// one that is not.
pub fn has_room(w: f64, h: f64) -> bool {
    w >= LEAST.0 && h >= LEAST.1
}

/// `h` is the height under the header bar, and `top` that bar's, which the page is
/// under as well.
pub fn at(which: LauncherLayout, w: f64, h: f64, top: f64, wants: &Wants) -> Option<Layout> {
    if !has_room(w, h) {
        return None;
    }
    let made = match which {
        LauncherLayout::Shelf => None,
        // Without a game there is nothing to put in either.
        LauncherLayout::Sidebar | LauncherLayout::Backdrop if wants.shelf <= 0.0 => None,
        LauncherLayout::Sidebar => sidebar(w, h, top, wants),
        LauncherLayout::Backdrop => backdrop(w, h, wants),
        LauncherLayout::PlayerCard => card(w, h, wants),
    }?;
    // Large text makes the buttons wider, and nobody stands on them.
    let buttons = made.home.map_or(0.0, |(x, _, across, _)| x + across);
    let figure = made.figure.filter(|figure| figure.2 > 0.0 && figure.0 >= buttons);
    Some(Layout { other: Some(which), figure, ..made })
}

/// The icon, `side` across, and Cordial's name beside it with the middle of both at
/// `middle`.
fn name(which: LauncherLayout, x: f64, middle: f64, side: f64, gap: f64, wants: &Wants) -> (Rect, Rect) {
    let (across, down) = (name_size(which) * wants.title.0, name_size(which) * wants.title.1);
    ((x, middle - side / 2.0, side, side), (x + side + gap, middle - down / 2.0, across, down))
}

fn sidebar(w: f64, h: f64, top: f64, wants: &Wants) -> Option<Layout> {
    let (go, join) = wants.buttons();
    let (left, wide) = (SIDEBAR + BESIDE, w - SIDEBAR - 2.0 * BESIDE);
    let (icon, title) = name(LauncherLayout::Sidebar, INSIDE, 35.0, 46.0, 10.0, wants);
    let text = (INSIDE, h - 16.0 - wants.text.1, SIDEBAR - 2.0 * INSIDE, wants.text.1);
    let list = 74.0;
    let games = (10.0, list, SIDEBAR - 20.0, text.1 - 14.0 - list);

    // The picture has what the words and the buttons leave it, in its own shape at
    // the most.
    let above = 18.0;
    let words = wants.about + 22.0 + BUTTON_HEIGHT;
    let room = h - above - 25.0 - words - 40.0;
    let cover = room.min(wide * 9.0 / 16.0);
    let buttons = above + cover + 25.0 + wants.about + 22.0;
    if go + join + wants.home + 2.0 * APART > wide || cover < COVER_LEAST || games.3 < LIST_LEAST {
        return None;
    }
    let figure = beside_the_game(w);
    let feet = buttons + BUTTON_HEIGHT + 36.0;
    let (x, tall) = (left, figure / FIGURE);
    Some(Layout {
        art: Some(icon),
        title,
        text,
        go: (x, buttons, go, BUTTON_HEIGHT),
        field: (x + go + APART, buttons, join, BUTTON_HEIGHT),
        home: Some((x + go + join + 2.0 * APART, buttons, wants.home, BUTTON_HEIGHT)),
        about: Some((left, above + cover + 25.0, about_room(LauncherLayout::Sidebar, w, h), wants.about)),
        cover: Some((left, above, wide, cover)),
        games: Some(games),
        figure: Some((w - 14.0 - BESIDE - figure, feet - tall, figure, tall)),
        panel: Some((0.0, -top, SIDEBAR, h + top)),
        bar: (left, wide.min(580.0)),
        ..Layout::default()
    })
}

fn backdrop(w: f64, h: f64, wants: &Wants) -> Option<Layout> {
    let (go, join) = wants.buttons();
    let (icon, title) = name(LauncherLayout::Backdrop, EDGE, 72.0, 52.0, 12.0, wants);
    let (aside, figure) = on_the_backdrop(w, h);
    let feet = h - UNDER_TILES + 24.0;

    let tiles = h - UNDER_TILES - wants.tiles;
    let block = wants.about + 26.0 + BUTTON_HEIGHT;
    let left = tiles - (icon.1 + icon.3) - block;
    if left < 40.0 || EDGE + go + join + wants.home + 2.0 * APART > w - EDGE {
        return None;
    }
    let about = icon.1 + icon.3 + left * 0.41;
    let buttons = about + wants.about + 26.0;
    Some(Layout {
        art: Some(icon),
        title,
        go: (EDGE, buttons, go, BUTTON_HEIGHT),
        field: (EDGE + go + APART, buttons, join, BUTTON_HEIGHT),
        home: Some((EDGE + go + join + 2.0 * APART, buttons, wants.home, BUTTON_HEIGHT)),
        about: Some((EDGE, about, about_room(LauncherLayout::Backdrop, w, h), wants.about)),
        games: Some((EDGE, tiles, aside - EDGE - 12.0, wants.tiles)),
        figure: Some((aside, feet - figure / FIGURE, figure, figure / FIGURE)),
        bar: (EDGE, (w - 2.0 * EDGE).min(580.0)),
        ..Layout::default()
    })
}

fn card(w: f64, h: f64, wants: &Wants) -> Option<Layout> {
    let (go, join) = wants.buttons();
    // In the middle of a page with more room than the two sides use.
    let across = card_width(w);
    let wide = (w - 2.0 * card_edge(w) - across - BESIDE_CARD).min(680.0);
    let aside = (w - across - BESIDE_CARD - wide) / 2.0;
    let tall = (h - 72.0).min(2.0 * across);
    let above = 32.0 + (h - 72.0 - tall) / 2.0;
    let panel = (aside, above, across, tall);
    // Of the card, less the player's name under it.
    let scene = panel.3 - wants.who;
    let figure = (0.98 * panel.2).min(0.95 * scene * FIGURE);
    let tall = figure / FIGURE;

    let left = aside + across + BESIDE_CARD;
    let which = LauncherLayout::PlayerCard;
    let words = name_size(which) * wants.title.1 + UNDER_TITLE + wants.text.1;
    let (icon, title) = name(which, left, above + words / 2.0, 76.0, 16.0, wants);
    let title = (title.0, above, title.2, title.3);
    let text_y = above + title.3 + UNDER_TITLE;
    let buttons = above + words.max(76.0) + 22.0;
    let games = buttons + BUTTON_HEIGHT + 30.0;
    // Down to where the card ends.
    let list = wants.games.min(panel.1 + panel.3 - games);
    let short = wants.games > 0.0 && list < LIST_LEAST.min(wants.games);
    if go + APART + join > wide || 92.0 + title.2 > wide || scene < 200.0 || short {
        return None;
    }
    Some(Layout {
        art: Some(icon),
        title,
        text: (title.0, text_y, wants.text.0.min(wide - 92.0), wants.text.1),
        go: (left, buttons, go, BUTTON_HEIGHT),
        field: (left + go + APART, buttons, join, BUTTON_HEIGHT),
        games: (wants.games > 0.0).then_some((left, games, wide, list)),
        figure: Some((aside + (panel.2 - figure) / 2.0, above + (scene - tall) * 0.6, figure, tall)),
        panel: Some(panel),
        bar: (left, wide.min(580.0)),
        ..Layout::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use LauncherLayout::{Backdrop, PlayerCard, Sidebar};

    const USUAL: Wants = Wants {
        go: 111.0,
        join: 110.0,
        title: (262.0, 85.0),
        text: (230.0, 42.0),
        shelf: 262.0,
        row: 66.0,
        home: 104.0,
        about: 128.0,
        tiles: 92.0,
        games: 480.0,
        who: 88.0,
    };
    const LARGE: Wants = Wants { go: 160.0, join: 158.0, text: (460.0, 80.0), home: 190.0, about: 220.0, ..USUAL };
    const TOP: f64 = 46.0;

    fn everywhere(check: impl Fn(Layout, f64, f64, &str)) {
        for which in [Sidebar, Backdrop, PlayerCard] {
            let mut fits = 0;
            for wants in [USUAL, LARGE, Wants { games: 66.0, ..USUAL }] {
                for w in (0..70).map(|i| 700.0 + f64::from(i) * 31.0) {
                    for h in (0..50).map(|i| 554.0 + f64::from(i) * 23.0) {
                        for t in [0.0, 1.0] {
                            if let Some(at) = Layout::chosen(which, w, h, TOP, t, &wants) {
                                check(at, w, h, &format!("{which:?} {w}x{h} at {t}: {at:?}"));
                                fits += 1;
                            }
                        }
                    }
                }
            }
            assert!(fits > 5000, "{which:?} fits {fits} times");
        }
    }

    fn apart(a: Rect, b: Rect) -> bool {
        a.0 + a.2 <= b.0 || b.0 + b.2 <= a.0 || a.1 + a.3 <= b.1 || b.1 + b.3 <= a.1
    }

    #[test]
    fn nothing_overlaps_or_leaves_the_page() {
        everywhere(|at, w, h, what| {
            if at.go.1 != at.field.1 {
                return;
            }
            let there = [at.art, Some(at.title), Some(at.go), Some(at.field), at.home, at.about, at.cover, at.games];
            let text = Some(at.text).filter(|text| text.3 > 0.0);
            let there: Vec<Rect> = there.into_iter().chain([text]).flatten().collect();
            for (i, a) in there.iter().enumerate() {
                assert!(a.0 >= 0.0 && a.1 >= TOP - 1.0 && a.0 + a.2 <= w + 1.0 && a.1 + a.3 <= h + TOP + 1.0, "{what}");
                assert!(there[i + 1..].iter().all(|b| apart(*a, *b)), "{what}");
            }
        });
    }

    #[test]
    fn the_character_is_whole_and_beside_the_words() {
        everywhere(|at, w, h, what| {
            let Some(figure) = at.figure else {
                assert!(at.other == Some(Sidebar) && w < 900.0 || at.go.2 > 150.0, "{what}");
                return;
            };
            if at.go.1 == at.field.1 {
                assert!(
                    [Some(at.go), Some(at.field), at.home].into_iter().flatten().all(|b| apart(figure, b)),
                    "{what}"
                );
            }
            assert!((figure.2 / figure.3 - FIGURE).abs() < 0.02, "{what}");
            assert!(figure.1 >= 0.0 && figure.0 + figure.2 <= w && figure.1 + figure.3 <= h + TOP, "{what}");
            // Its raised hand may be over the end of the picture, not over a word.
            for words in [at.about, at.games].into_iter().flatten() {
                assert!(apart(figure, words), "{what}");
            }
            if at.other == Some(PlayerCard) {
                let card = at.panel.unwrap();
                assert!(figure.0 >= card.0 && figure.0 + figure.2 <= card.0 + card.2, "{what}");
                assert!(figure.1 >= card.1 && figure.1 + figure.3 <= card.1 + card.3 - USUAL.who + 1.0, "{what}");
            }
        });
    }

    #[test]
    fn the_open_bar_has_room_and_leaves_the_sidebar_and_the_card_free() {
        everywhere(|at, w, h, what| {
            if at.go.1 == at.field.1 {
                return;
            }
            let (bar, go, found) = (at.field, at.go, at.result);
            assert!(go.0 >= bar.0 && go.0 + go.2 <= bar.0 + bar.2 && go.1 + go.3 <= bar.1 + bar.3, "{what}");
            assert!(apart(bar, found) && found.1 + found.3 <= h + TOP && bar.0 + bar.2 <= w, "{what}");
            assert!(at.panel.is_none_or(|panel| apart(panel, bar) && apart(panel, found)), "{what}");
            assert!(bar.2 >= 300.0, "{what}");
        });
    }

    #[test]
    fn a_small_page_or_one_without_games_has_another_layout() {
        for which in [Sidebar, Backdrop, PlayerCard] {
            let at = |w, h, wants| Layout::chosen(which, w, h, TOP, 0.0, wants);
            assert!(at(1024.0, 754.0, &USUAL).is_some(), "{which:?}");
            assert!(at(699.0, 754.0, &USUAL).is_none() && at(1024.0, 553.0, &USUAL).is_none(), "{which:?}");
            let none = Wants { shelf: 0.0, row: 0.0, games: 0.0, tiles: 0.0, ..USUAL };
            assert_eq!(at(1024.0, 754.0, &none).is_some(), which == PlayerCard, "{which:?}");
        }
        assert!(Layout::chosen(LauncherLayout::Shelf, 1024.0, 754.0, TOP, 0.0, &USUAL).is_none());
    }
}
