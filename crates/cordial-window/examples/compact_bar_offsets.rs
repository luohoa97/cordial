//! Measure the compact title bar's close-button offsets as GTK allocates them.
//! The compact sheet in `host_window.rs` pads the header bar and also gives the
//! control buttons a margin, so the right-hand gap can exceed the vertical one.
//!
//! `CORDIAL_PROBE_SHEET=old` measures the sheet as it shipped, `new` the
//! candidate. Run both and compare.
//!
//! ```
//! cargo run -p cordial-window --example compact_bar_offsets
//! CORDIAL_PROBE_SHEET=old cargo run -p cordial-window --example compact_bar_offsets
//! ```

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

const OLD: &str = ".probe headerbar { min-height: 30px; padding: 0 6px; } \
                   .probe headerbar windowcontrols button { \
                       min-width: 24px; min-height: 24px; padding: 0; margin: 2px; \
                   }";

const NEW: &str = ".probe headerbar { min-height: 30px; padding: 0 5px; } \
                   .probe headerbar windowcontrols button { \
                       min-width: 24px; min-height: 24px; padding: 0; margin: 2px; \
                   }";

/// The sheet shipped from 0.14.0 to 0.36.2. The right gap comes out one larger
/// than the vertical one, because the horizontal inset is a sum of paddings and
/// the vertical is what centring leaves; trimming the right margin evens them.
const TRIM: &str = ".probe headerbar { min-height: 30px; padding: 0 6px; } \
                    .probe headerbar windowcontrols button { \
                        min-width: 24px; min-height: 24px; padding: 0; \
                        margin: 2px 1px 2px 2px; \
                    }";

/// The candidate that does not rely on centring: `windowhandle` insets the bar's
/// contents, so one uniform padding there and zero elsewhere gives four equal
/// gaps. What ships does this one level in, on the `box`, whose own padding held
/// the bar at 40 px; `tests/title_bar_window.rs` checks its gaps.
const UNIFORM: &str = ".probe headerbar { min-height: 0; padding: 0; } \
                       .probe headerbar windowhandle { padding: 4px; } \
                       .probe headerbar windowcontrols button { \
                           min-width: 24px; min-height: 24px; padding: 0; margin: 0; \
                       }";

/// Third candidate: the inset lives on `windowhandle`, not `headerbar`.
const WH0: &str = ".probe headerbar windowhandle { padding: 0; } \
                   .probe headerbar windowcontrols button { \
                       min-width: 24px; min-height: 24px; padding: 0; margin: 2px; \
                   }";

/// Fourth: same place, trimmed by one so right matches the centred vertical.
const WH6: &str = ".probe headerbar { min-height: 30px; } \
                   .probe headerbar windowhandle { padding: 0 6px; } \
                   .probe headerbar windowcontrols button { \
                       min-width: 24px; min-height: 24px; padding: 0; margin: 2px; \
                   }";

/// Second candidate: put the whole inset on the button and none on the bar.
const ZERO: &str = ".probe headerbar { min-height: 30px; padding: 0; } \
                    .probe headerbar windowcontrols button { \
                        min-width: 24px; min-height: 24px; padding: 0; margin: 8px; \
                    }";

/// Depth-first walk for the close button. Match on the `close` style class: the
/// button holds a `GtkImage` child, so `icon_name()` is empty on all three.
fn find_close(w: &gtk::Widget) -> Option<gtk::Button> {
    if let Some(b) = w.downcast_ref::<gtk::Button>() {
        if b.has_css_class("close") {
            return Some(b.clone());
        }
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        if let Some(found) = find_close(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn main() {
    let app = adw::Application::builder().application_id("io.github.luohoa97.CompactBarProbe").build();

    app.connect_activate(|app| {
        let which = std::env::var("CORDIAL_PROBE_SHEET").unwrap_or_else(|_| "new".into());
        let sheet = match which.as_str() {
            "old" => OLD,
            "zero" => ZERO,
            "trim" => TRIM,
            "uniform" => UNIFORM,
            "wh0" => WH0,
            "wh6" => WH6,
            _ => NEW,
        };

        let css = gtk::CssProvider::new();
        css.load_from_string(sheet);

        let window = adw::ApplicationWindow::builder().application(app).default_width(600).default_height(200).build();
        window.add_css_class("probe");

        gtk::style_context_add_provider_for_display(
            &WidgetExt::display(&window),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );

        let header = adw::HeaderBar::new();
        let content = adw::ToolbarView::new();
        content.add_top_bar(&header);
        content.set_content(Some(&gtk::DrawingArea::new()));
        window.set_content(Some(&content));

        // Allocations are meaningless until the frame clock has laid the window
        // out at least once, so this samples after a tick rather than on map.
        let w = window.clone();
        let h = header.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(600), move || {
            let bar_h = h.height();
            match find_close(h.upcast_ref::<gtk::Widget>()) {
                Some(btn) => {
                    let (bw, bh) = (btn.width(), btn.height());
                    // Button origin in the header bar's own coordinates.
                    let p = btn
                        .compute_point(&h, &gtk::graphene::Point::new(0.0, 0.0))
                        .expect("close button and header bar share a root");
                    let (x, y) = (p.x().round() as i32, p.y().round() as i32);
                    let right = h.width() - (x + bw);
                    let bottom = bar_h - (y + bh);
                    println!("sheet             : {which}");
                    println!("header bar        : {}x{}", h.width(), bar_h);
                    println!("close button      : {bw}x{bh} at ({x},{y})");
                    println!("gap top           : {y}");
                    println!("gap bottom        : {bottom}");
                    println!("gap right         : {right}");
                    println!("equal?            : {}", if y == bottom && bottom == right { "YES" } else { "NO" });
                    // Walk up from the button naming every ancestor's right
                    // edge, so the slack can be attributed to one widget
                    // instead of guessed at from the stylesheet.
                    println!("-- right edge by ancestor --");
                    let mut cur: Option<gtk::Widget> = Some(btn.clone().upcast());
                    while let Some(node) = cur {
                        let pt = node.compute_point(&h, &gtk::graphene::Point::new(0.0, 0.0)).expect("shares a root");
                        println!(
                            "  {:22} x={:4} w={:4} right_edge={:4}",
                            node.type_().name(),
                            pt.x().round() as i32,
                            node.width(),
                            pt.x().round() as i32 + node.width()
                        );
                        if node.type_().name() == "AdwHeaderBar" {
                            break;
                        }
                        cur = node.parent();
                    }
                }
                None => {
                    println!("close button not found; tree follows");
                    fn dump(w: &gtk::Widget, d: usize) {
                        let icon = w
                            .downcast_ref::<gtk::Button>()
                            .and_then(|b| b.icon_name())
                            .map(|g| g.to_string())
                            .unwrap_or_default();
                        println!(
                            "{:indent$}{} css={:?} icon={:?} classes={:?}",
                            "",
                            w.type_().name(),
                            w.css_name(),
                            icon,
                            w.css_classes(),
                            indent = d * 2
                        );
                        let mut c = w.first_child();
                        while let Some(k) = c {
                            dump(&k, d + 1);
                            c = k.next_sibling();
                        }
                    }
                    dump(h.upcast_ref::<gtk::Widget>(), 0);
                }
            }
            w.close();
        });

        window.present();
    });

    app.run();
}
