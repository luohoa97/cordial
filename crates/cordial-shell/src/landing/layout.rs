//! Where everything is on the launcher's page. There is no GTK in here.
//!
//! **There are two layouts here, and [`Layout::at`] is the only place that chooses.** The
//! shelf has the name and the buttons beside the logo, and the games played along
//! the bottom. The pocket is one column, for a window too small for that. Another
//! layout can be chosen in Settings: `others.rs` has those, and [`Layout::chosen`]
//! is asked first.

use crate::shell_config::LauncherLayout;

/// `x, y, width, height` in the page's own coordinates.
pub type Rect = (f64, f64, f64, f64);

/// The smallest page the shelf is for: a window of 700 by 600 with its header bar.
pub const SHELF_LEAST: (f64, f64) = (700.0, 554.0);
/// Between the shelf's content and the sides of the page.
pub const SIDE: f64 = 56.0;
/// The same for the pocket, whose column is never wider than this.
const POCKET_SIDE: f64 = 24.0;
const COLUMN: f64 = 400.0;

/// How wide the text may be on a page of this width. The shelf has room for all of
/// it, or is not used.
pub fn text_room(width: f64) -> f64 {
    width - 2.0 * POCKET_SIDE
}

pub const BUTTON_HEIGHT: f64 = 46.0;
/// From Play to Join, beside each other and under each other.
const APART: (f64, f64) = (12.0, 10.0);
/// Play and Join are never narrower than this, with the bar closed.
const LEAST_BUTTONS: (f64, f64) = (130.0, 112.0);
/// And Play not than this in the open bar.
const OPEN_GO: f64 = 108.0;
const FIELD_HEIGHT: f64 = 62.0;

/// From the name to the lines under it, and from those to the buttons.
pub const UNDER_TITLE: f64 = 4.0;
const GAP: f64 = 28.0;
const POCKET_GAP: f64 = 20.0;
/// The name's size in the pocket, in parts of the usual one.
const SMALL: f64 = 46.0 / 64.0;

/// How much of the logo's square is empty on each side: it stands on a corner.
const EMPTY: f64 = 0.048;
/// The shelf's logo is no smaller than this, or the pocket is the better layout.
const LOGO_LEAST: f64 = 220.0;
/// The size it was drawn for in 3D. A larger window leaves room around it.
const LOGO_MOST: f64 = 1080.0;
/// Around the shelf's logo, the first from the end of the text or the buttons.
const LOGO_APART: (f64, f64) = (16.0, 20.0);
/// How far Frostbite's reindeer reach out of the logo's square, in parts of it.
const REINDEER: f64 = 0.09;
/// The pocket's logo: the last game is there only when it can have the first size,
/// and the logo only when it can have the second.
const POCKET_LOGO: (f64, f64) = (260.0, 96.0);
const UNDER_LOGO: f64 = 12.0;
const ABOVE_ROW: f64 = 18.0;
/// Above and below the pocket's column.
const EDGES: (f64, f64) = (8.0, 24.0);

/// What the widgets ask for, which is the same in both layouts. The choice between
/// the two is made from it and must not change it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Wants {
    /// The widths of Play and Join, which large text or a long translation raises.
    pub go: f64,
    pub join: f64,
    /// The name at its usual size, and the lines under it.
    pub title: (f64, f64),
    pub text: (f64, f64),
    /// The heights of the shelf and of the row with the last game. 0 without a game.
    pub shelf: f64,
    pub row: f64,
    /// Only for `others.rs`: the width of the button for Roblox's own home page, and
    /// the heights of what is said about the chosen game, of the games as tiles and
    /// as a whole list, and of the player's name.
    pub home: f64,
    pub about: f64,
    pub tiles: f64,
    pub games: f64,
    pub who: f64,
}

impl Wants {
    pub fn buttons(&self) -> (f64, f64) {
        (self.go.max(LEAST_BUTTONS.0), self.join.max(LEAST_BUTTONS.1))
    }

    /// The smallest page there can be, with nothing on it but the text and the
    /// buttons beside each other. The text may be cut short to `text` wide.
    pub fn least(&self, text: f64) -> (f64, f64) {
        let (go, join) = self.buttons();
        let words = SMALL * self.title.1 + UNDER_TITLE + self.text.1;
        let across = (go + APART.0 + join).max(SMALL * self.title.0).max(text);
        (across + 2.0 * POCKET_SIDE, EDGES.0 + words + POCKET_GAP + BUTTON_HEIGHT + EDGES.1)
    }
}

/// Where everything is, for a page of some size with the bar some of the way open.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Layout {
    pub pocket: bool,
    /// Which of the other layouts this is, or `None` for the shelf and the pocket.
    pub other: Option<LauncherLayout>,
    /// The logo's square, where there is room for the logo.
    pub art: Option<Rect>,
    /// As large as it is seen.
    pub title: Rect,
    pub text: Rect,
    pub go: Rect,
    /// Join, and the bar it grows into.
    pub field: Rect,
    pub result: Rect,
    /// The games played, and in the pocket only the last one.
    pub shelf: Option<Rect>,
    pub row: Option<Rect>,
    /// These are only in the other layouts, where `art` is a small icon.
    pub home: Option<Rect>,
    pub about: Option<Rect>,
    pub cover: Option<Rect>,
    pub games: Option<Rect>,
    /// The character, standing.
    pub figure: Option<Rect>,
    /// The sidebar, or the card with the character on it.
    pub panel: Option<Rect>,
    /// The open bar's left and its width.
    pub bar: (f64, f64),
}

impl Layout {
    /// `t` is how far the bar is open.
    pub fn at(w: f64, h: f64, t: f64, wants: &Wants) -> Layout {
        let shelf = (w >= SHELF_LEAST.0 && h >= SHELF_LEAST.1).then(|| Layout::shelf(w, h, wants)).flatten();
        let at = shelf.unwrap_or_else(|| Layout::pocket(w, h, wants));
        let side = if at.pocket { POCKET_SIDE } else { SIDE };
        let wide = (w - 2.0 * side).min(580.0);
        let left = if at.pocket { ((w - wide) / 2.0).round() } else { side };
        Layout { bar: (left, wide), ..at }.opened(h, t, wants.go.max(OPEN_GO))
    }

    /// The same for a layout chosen in Settings, on a page that goes `top` further up,
    /// under the header bar. `None` where that has no room.
    pub fn chosen(which: LauncherLayout, w: f64, h: f64, top: f64, t: f64, wants: &Wants) -> Option<Layout> {
        Some(super::others::at(which, w, h, top, wants)?.opened(h, t, wants.go.max(OPEN_GO)).lowered(top))
    }

    /// Everything `by` further down.
    pub fn lowered(self, by: f64) -> Layout {
        let down = |(x, y, w, h): Rect| (x, y + by, w, h);
        Layout {
            art: self.art.map(down),
            title: down(self.title),
            text: down(self.text),
            go: down(self.go),
            field: down(self.field),
            result: down(self.result),
            shelf: self.shelf.map(down),
            row: self.row.map(down),
            home: self.home.map(down),
            about: self.about.map(down),
            cover: self.cover.map(down),
            games: self.games.map(down),
            figure: self.figure.map(down),
            panel: self.panel.map(down),
            ..self
        }
    }

    /// `None` where it does not fit, which large text or a long line can cause at
    /// any size.
    fn shelf(w: f64, h: f64, wants: &Wants) -> Option<Layout> {
        let up = h - wants.shelf;
        let (go, join) = wants.buttons();
        let words = wants.title.1 + UNDER_TITLE + wants.text.1;
        let left = up - words - GAP - BUTTON_HEIGHT;
        // A little above the middle, where the logo looks level with it.
        let top = left * 0.45;
        let buttons = top + words + GAP;

        let taken = (go + APART.0 + join).max(wants.title.0).max(wants.text.0);
        let across = (w - 2.0 * SIDE - taken - LOGO_APART.0) / (1.0 - EMPTY + REINDEER);
        let logo = across.min((up - 2.0 * LOGO_APART.1) / (1.0 - 2.0 * EMPTY)).min(LOGO_MOST);
        if top < EDGES.0 || logo < LOGO_LEAST {
            return None;
        }
        Some(Layout {
            pocket: false,
            art: Some((w - SIDE - (1.0 - EMPTY) * logo, (up - logo) / 2.0, logo, logo)),
            title: (SIDE, top, wants.title.0, wants.title.1),
            text: (SIDE, top + wants.title.1 + UNDER_TITLE, wants.text.0, wants.text.1),
            go: (SIDE, buttons, go, BUTTON_HEIGHT),
            field: (SIDE + go + APART.0, buttons, join, BUTTON_HEIGHT),
            shelf: (wants.shelf > 0.0).then_some((0.0, up, w, wants.shelf)),
            ..Layout::default()
        })
    }

    /// What does not fit goes in this order: the last game, the logo's size, the
    /// logo, and Join from under Play to beside it.
    fn pocket(w: f64, h: f64, wants: &Wants) -> Layout {
        let (go, join) = wants.buttons();
        let widest = text_room(w);
        let across = widest.min(COLUMN).max(go + APART.0 + join);
        let middle = |wide: f64| (w - wide) / 2.0;
        let title = (SMALL * wants.title.0, SMALL * wants.title.1);
        let text = (wants.text.0.min(widest), wants.text.1);
        let words = title.1 + UNDER_TITLE + text.1;

        // What is left with the buttons under each other.
        let left = h - EDGES.0 - words - POCKET_GAP - 2.0 * BUTTON_HEIGHT - APART.1 - EDGES.1;
        let stacked = left >= 0.0;
        let row = ABOVE_ROW + wants.row;
        let full = POCKET_LOGO.0.min(across);
        let has_row = wants.row > 0.0 && left >= full + UNDER_LOGO + row;
        let left = left - if has_row { row } else { 0.0 };
        let logo = Some((left - UNDER_LOGO).min(across)).filter(|&logo| logo >= POCKET_LOGO.1);
        let left = left - logo.map_or(0.0, |logo| logo + UNDER_LOGO);
        let left = left + if stacked { 0.0 } else { BUTTON_HEIGHT + APART.1 };

        let top = EDGES.0 + (left / 2.0).max(0.0);
        let name = top + logo.map_or(0.0, |logo| logo + UNDER_LOGO);
        let buttons = name + words + POCKET_GAP;
        let x = middle(across);
        let (go, field) = if stacked {
            let under = buttons + BUTTON_HEIGHT + APART.1;
            ((x, buttons, across, BUTTON_HEIGHT), (x, under, across, BUTTON_HEIGHT))
        } else {
            let beside = x + go + APART.0;
            ((x, buttons, go, BUTTON_HEIGHT), (beside, buttons, x + across - beside, BUTTON_HEIGHT))
        };
        Layout {
            pocket: true,
            art: logo.map(|logo| (middle(logo), top, logo, logo)),
            title: (middle(title.0), name, title.0, title.1),
            text: (middle(text.0), name + title.1 + UNDER_TITLE, text.0, text.1),
            go,
            field,
            row: has_row.then_some((x, field.1 + BUTTON_HEIGHT + ABOVE_ROW, across, wants.row)),
            ..Layout::default()
        }
    }

    /// With the bar `t` of the way open, and Play so wide in it. The games fade and
    /// stay where they are.
    fn opened(self, h: f64, t: f64, go: f64) -> Layout {
        let mix = |closed: f64, open: f64| closed + (open - closed) * t;
        let to = |a: Rect, b: Rect| (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2), mix(a.3, b.3));
        // Whole pixels throughout: text drawn between two of them left rows of
        // itself behind on the background as it slid.
        let round = |r: Rect| (r.0.round(), r.1.round(), r.2.round(), r.3.round());
        let (left, wide) = self.bar;
        let top = (h * 0.138).round().clamp(16.0, 104.0);
        // In the other layouts all of it stays, and fades where it is in the way.
        let (rise, aside) = if self.other.is_some() { (0.0, 0.0) } else { (120.0 * t, left + wide + 36.0) };
        Layout {
            // Out of the bar's way to the end of the page, and past it.
            art: self.art.map(|(x, y, across, down)| round((mix(x, x.max(aside)), y, across, down))),
            title: (self.title.0.round(), (self.title.1 - rise).round(), self.title.2, self.title.3),
            text: round((self.text.0, self.text.1 - rise, self.text.2, self.text.3)),
            field: round(to(self.field, (left, top, wide, FIELD_HEIGHT))),
            go: round(to(self.go, (left + wide - go - 8.0, top + 8.0, go, BUTTON_HEIGHT))),
            result: (left, top + FIELD_HEIGHT + 12.0, wide, (h - top - FIELD_HEIGHT - 24.0).max(0.0)),
            shelf: self.shelf.map(round),
            row: self.row.map(round),
            home: self.home.map(round),
            about: self.about.map(round),
            cover: self.cover.map(round),
            games: self.games.map(round),
            figure: self.figure.map(round),
            panel: self.panel.map(round),
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The widgets' sizes as GTK gives them, "Frostbite" and ten games, with the
    /// usual text and with text twice as large.
    const NOTHING: Wants = Wants {
        go: 0.0,
        join: 0.0,
        title: (0.0, 0.0),
        text: (0.0, 0.0),
        shelf: 0.0,
        row: 0.0,
        home: 0.0,
        about: 0.0,
        tiles: 0.0,
        games: 0.0,
        who: 0.0,
    };
    const USUAL: Wants =
        Wants { go: 111.0, join: 110.0, title: (262.0, 85.0), text: (230.0, 42.0), shelf: 262.0, row: 66.0, ..NOTHING };
    const LARGE: Wants =
        Wants { go: 160.0, join: 158.0, title: (262.0, 85.0), text: (460.0, 80.0), shelf: 316.0, row: 96.0, ..NOTHING };
    const NO_GAMES: Wants = Wants { shelf: 0.0, row: 0.0, ..USUAL };

    fn closed(w: f64, h: f64) -> Layout {
        Layout::at(w, h, 0.0, &USUAL)
    }

    /// Every size of page from the smallest there can be, with each of the above.
    fn everywhere(check: impl Fn(f64, f64, &Wants, &str)) {
        for (name, wants) in [("usual", USUAL), ("large", LARGE), ("no games", NO_GAMES)] {
            let (least_w, least_h) = wants.least(0.0);
            for w in (0..60).map(|i| least_w + f64::from(i) * 37.0) {
                for h in (0..60).map(|i| least_h + f64::from(i) * 23.0) {
                    check(w, h, &wants, &format!("{name} at {w}x{h}"));
                }
            }
        }
    }

    fn apart(a: Rect, b: Rect) -> bool {
        a.0 + a.2 <= b.0 || b.0 + b.2 <= a.0 || a.1 + a.3 <= b.1 || b.1 + b.3 <= a.1
    }

    /// The logo's own shape, which is inside its square.
    fn shape((x, y, side, _): Rect) -> Rect {
        (x + EMPTY * side, y + EMPTY * side, (1.0 - 2.0 * EMPTY) * side, (1.0 - 2.0 * EMPTY) * side)
    }

    #[test]
    fn nothing_overlaps_or_leaves_the_page_at_any_size() {
        everywhere(|w, h, wants, at| {
            let all = Layout::at(w, h, 0.0, wants);
            let there = [Some(all.title), Some(all.text), Some(all.go), Some(all.field)];
            let there = [&there[..], &[all.art.map(shape), all.shelf, all.row]].concat();
            let there: Vec<Rect> = there.into_iter().flatten().collect();
            for (i, a) in there.iter().enumerate() {
                assert!(a.0 >= 0.0 && a.1 >= 0.0 && a.0 + a.2 <= w + 0.5 && a.1 + a.3 <= h + 0.5, "{at}: {all:?}");
                assert!(there[i + 1..].iter().all(|b| apart(*a, *b)), "{at}: {all:?}");
            }
            // Play and Join are always whole.
            assert!(all.go.2 >= wants.go && all.field.2 >= wants.join, "{at}: {all:?}");
            assert_eq!((all.go.3, all.field.3), (BUTTON_HEIGHT, BUTTON_HEIGHT), "{at}");
        });
    }

    #[test]
    fn the_open_bar_and_what_it_finds_have_room_at_any_size() {
        everywhere(|w, h, wants, at| {
            let all = Layout::at(w, h, 1.0, wants);
            let (bar, go, found) = (all.field, all.go, all.result);
            assert!(bar.0 >= 0.0 && bar.0 + bar.2 <= w, "{at}");
            assert!(go.0 >= bar.0 && go.0 + go.2 <= bar.0 + bar.2 && go.1 >= bar.1 && go.1 + go.3 <= bar.1 + bar.3);
            assert!(apart(bar, found) && found.1 + found.3 <= h, "{at}: {all:?}");
            assert!((bar.0, bar.2) == (found.0, found.2), "{at}");
            assert!(all.art.is_none_or(|logo| logo.0 >= bar.0 + bar.2), "{at}: {all:?}");
            // The same layout as with the bar closed, and the games where they were.
            let shut = Layout::at(w, h, 0.0, wants);
            assert_eq!((all.pocket, all.shelf, all.row), (shut.pocket, shut.shelf, shut.row), "{at}");
            assert_eq!(all.art.map(|logo| logo.2), shut.art.map(|logo| logo.2), "{at}");
        });
    }

    #[test]
    fn only_the_size_chooses_until_the_text_is_large() {
        for (w, h, pocket) in [(700.0, 554.0, false), (699.0, 554.0, true), (700.0, 553.0, true), (2000.0, 553.0, true)]
        {
            for t in [0.0, 0.5, 1.0] {
                assert_eq!(Layout::at(w, h, t, &USUAL).pocket, pocket, "{w}x{h}");
                assert_eq!(Layout::at(w, h, t, &NO_GAMES).pocket, pocket, "{w}x{h}");
            }
        }
        // Large text wants a larger window before there is room for the shelf.
        assert!(Layout::at(700.0, 754.0, 0.0, &LARGE).pocket && !Layout::at(1024.0, 754.0, 0.0, &LARGE).pocket);
        everywhere(|w, h, wants, at| {
            // And never the other way round.
            assert!(!closed(w, h).pocket || Layout::at(w, h, 0.0, wants).pocket, "{at}");
        });
    }

    #[test]
    fn a_low_window_loses_the_last_game_then_the_logos_size_then_the_logo() {
        for w in [320.0, 400.0, 1024.0] {
            let least = USUAL.least(0.0).1 as i32;
            let steps = (least..700).rev().map(|h| Layout::at(w, f64::from(h), 0.0, &Wants { shelf: 1e9, ..USUAL }));
            let steps: Vec<Layout> = steps.collect();
            let size = |at: &Layout| at.art.map_or(0.0, |logo| logo.2);
            // Each stage is over before the next begins.
            let stage = |at: &Layout| match (at.row.is_some(), size(at)) {
                (true, logo) => {
                    assert!(logo >= POCKET_LOGO.0.min(w - 48.0), "{at:?}");
                    0
                }
                (_, logo) if logo >= POCKET_LOGO.0.min(w - 48.0) => 1,
                (_, logo) if logo > 0.0 => 2,
                _ if at.field.1 > at.go.1 => 3,
                _ => 4,
            };
            let stages: Vec<i32> = steps.iter().map(stage).collect();
            assert!(stages.is_sorted(), "{w}: {stages:?}");
            let mut seen = stages;
            seen.dedup();
            assert_eq!(seen, [0, 1, 2, 3, 4], "{w}");
        }
    }

    #[test]
    fn the_designed_sizes_are_the_design() {
        // A window of 1024 by 800 and one of 400 by 672, less the header bar.
        let shelf = closed(1024.0, 754.0);
        assert_eq!((shelf.shelf, shelf.row), (Some((0.0, 492.0, 1024.0, 262.0)), None));
        assert_eq!((shelf.go.0, shelf.field.0), (56.0, 198.0));
        let pocket = closed(400.0, 626.0);
        assert_eq!((pocket.go.0, pocket.go.2), (pocket.field.0, pocket.field.2));
        assert!(pocket.row.is_some() && pocket.art.is_some_and(|logo| logo.2 >= 260.0), "{pocket:?}");
    }
}
