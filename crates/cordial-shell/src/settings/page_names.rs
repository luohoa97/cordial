//! The page names along the bottom of Settings.
//!
//! libadwaita gives all seven one equal width and ellipsizes what does not fit,
//! so at twice the text size they read "Gen…", "Upd…", "Fast…". This lays the
//! same buttons out in the same equal widths, and takes a second row only when
//! one would cut a name. `AdwWrapLayout` would do it, but is libadwaita 1.7 and
//! the floor here is 1.5.

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

/// `viewswitcher`'s `border-spacing`, which only libadwaita's own layout reads.
const SPACING: i32 = 3;

/// The action bar's centre box measures its child this much wider than it then
/// allocates it (620 asked, 608 given). Measuring at the narrower width costs a
/// second row slightly early at worst, and never a row with no room to sit in.
const CENTRE_BOX: i32 = 12;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Names;

    #[glib::object_subclass]
    impl ObjectSubclass for Names {
        const NAME: &'static str = "CordialPageNames";
        type Type = super::Names;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for Names {}

    impl LayoutManagerImpl for Names {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let buttons = buttons(widget);
            let (count, widest) = (buttons.len() as i32, widest(&buttons));
            if orientation == gtk::Orientation::Horizontal {
                // The natural width stays what libadwaita asks for.
                let most = buttons.iter().map(|b| b.measure(orientation, -1).1).max().unwrap_or(0);
                return (widest, count * most + (count - 1).max(0) * SPACING, -1, -1);
            }
            // Asked for no width in particular: one row.
            let columns = if for_size < 0 { count } else { columns(for_size - CENTRE_BOX, count, widest) };
            let rows = (count + columns - 1) / columns.max(1);
            let each = if for_size < 0 { -1 } else { (for_size - (columns - 1) * SPACING) / columns.max(1) };
            let height = tallest(&buttons, each);
            let all = rows * height + (rows - 1).max(0) * SPACING;
            (all, all, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            let buttons = buttons(widget);
            let count = buttons.len() as i32;
            if count == 0 {
                return;
            }
            let columns = columns(width, count, widest(&buttons));
            let rows = (count + columns - 1) / columns;
            let room = width - (columns - 1) * SPACING;
            // As `GtkBoxLayout` shares an odd pixel: to the first ones.
            let (each, odd) = (room / columns, room % columns);
            let tall = (height - (rows - 1) * SPACING) / rows;
            for (row, line) in buttons.chunks(columns as usize).enumerate() {
                // A short last row sits in the middle, at the same widths.
                let mut x = (columns - line.len() as i32) * (each + SPACING) / 2;
                for (column, button) in line.iter().enumerate() {
                    let wide = each + i32::from((column as i32) < odd);
                    let left = if widget.direction() == gtk::TextDirection::Rtl { width - x - wide } else { x };
                    let at = gtk::Allocation::new(left, row as i32 * (tall + SPACING), wide, tall);
                    button.size_allocate(&at, -1);
                    x += wide + SPACING;
                }
            }
        }
    }

    fn buttons(switcher: &gtk::Widget) -> Vec<gtk::Widget> {
        std::iter::successors(switcher.first_child(), |child| child.next_sibling())
            .filter(|child| child.should_layout())
            .collect()
    }

    /// The width at which the longest name is whole. A button asks for more,
    /// for the icon-beside-name form its stack holds and does not show here.
    fn widest(buttons: &[gtk::Widget]) -> i32 {
        let shown = |button: &gtk::Widget| {
            let stack = button.first_child().and_downcast::<gtk::Stack>();
            stack.and_then(|s| s.visible_child()).unwrap_or_else(|| button.clone())
        };
        buttons.iter().map(|b| shown(b).measure(gtk::Orientation::Horizontal, -1).1).max().unwrap_or(0)
    }

    fn tallest(buttons: &[gtk::Widget], width: i32) -> i32 {
        buttons.iter().map(|b| b.measure(gtk::Orientation::Vertical, width).1).max().unwrap_or(0)
    }

    /// All in one row if they fit, else as few rows as will do, evenly filled.
    fn columns(width: i32, count: i32, widest: i32) -> i32 {
        let fit = ((width + SPACING) / (widest + SPACING).max(1)).clamp(1, count.max(1));
        let rows = (count + fit - 1) / fit;
        (count + rows - 1) / rows.max(1)
    }
}

glib::wrapper! {
    pub struct Names(ObjectSubclass<imp::Names>)
        @extends gtk::LayoutManager;
}

/// Give the switcher bar under `root` this layout.
pub(super) fn keep_whole(root: &gtk::Widget) {
    let mut next = root.first_child();
    while let Some(widget) = next {
        match widget.downcast_ref::<adw::ViewSwitcher>() {
            Some(switcher) if switcher.ancestor(adw::ViewSwitcherBar::static_type()).is_some() => {
                switcher.set_layout_manager(Some(glib::Object::new::<Names>()));
            }
            _ => keep_whole(&widget),
        }
        next = widget.next_sibling();
    }
}
