#[test]
fn opaque_claim_stops_at_the_painted_edge() {
    assert_eq!(intersect_rects((0, 0, 584, 500), (0, 0, 581, 500)), (0, 0, 581, 500));
    assert_eq!(intersect_rects((0, 0, 10, 10), (20, 0, 10, 10)).2, 0);
}

use super::regions::{claims_whole_window, corner_safe_rects, input_region, intersect_rects, opaque_bounds};
use super::*;

/// A decimal comma reaching the engine is what overlapped the Home tiles
/// (#122), and on a host with a C locale this passes either way, so it only
/// means something where the user's locale writes numbers differently.
#[test]
fn numbers_and_dates_stay_c_whatever_the_users_locale_says() {
    adopt_user_locale_for_gtk();
    for category in [libc::LC_NUMERIC, libc::LC_TIME, libc::LC_COLLATE, libc::LC_MONETARY] {
        // SAFETY: a query, with a null locale name, whose answer is read at once.
        let name = unsafe { std::ffi::CStr::from_ptr(libc::setlocale(category, std::ptr::null())) };
        assert_eq!(name, c"C");
    }
    // SAFETY: a NUL-terminated literal, and a null end pointer is allowed.
    assert_eq!(unsafe { libc::strtod(c"1.5".as_ptr(), std::ptr::null_mut()) }, 1.5);
}

/// The header bar is what makes the two coordinate spaces differ, so the
/// numbers here are a real layout: a 1280x720 surface whose content starts
/// 47px down, and an editor the engine placed 10px into that content.
fn layout() -> ((i32, i32), Rect, Rect) {
    ((1280, 720), (0, 47, 1280, 673), (332, 10, 592, 36))
}

/// **A window with no size must claim nothing opaque, not everything**: the
/// surface carries the shadow. `GtkWindow::width` reads zero while unmapped, as
/// when minimised.
#[test]
fn an_unsized_window_claims_nothing_opaque_rather_than_its_own_shadow() {
    assert_eq!(opaque_bounds(0, 0, 1636, 911, 20.0, 20.0), None);
    assert_eq!(opaque_bounds(1596, 0, 1636, 911, 20.0, 20.0), None);
    assert_eq!(opaque_bounds(0, 871, 1636, 911, 20.0, 20.0), None);
    assert_eq!(opaque_bounds(-1, -1, 1636, 911, 20.0, 20.0), None);
}

/// The measured floating case: surface 1636x911, window 1596x871, twenty
/// pixels of shadow on each side. The region is the window, offset by the
/// surface transform, so the shadow stays outside it.
#[test]
fn the_opaque_region_is_the_window_and_excludes_the_shadow() {
    assert_eq!(
        opaque_bounds(1596, 871, 1636, 911, 20.0, 20.0),
        Some((20, 20, 1596, 871)),
        "the shadow must not be inside the opaque region"
    );
}

/// The corner squares must be outside the opaque region, or the compositor
/// skips blending pixels GTK left transparent and they come out black.
#[test]
fn the_rounded_corners_are_left_out_of_the_opaque_region() {
    let rects = corner_safe_rects(20, 20, 1596, 871, 12);
    assert_eq!(
        rects,
        vec![(32, 20, 1572, 871), (20, 32, 1596, 847)],
        "two bands, each inset by the radius on one axis"
    );

    // Every corner pixel of the window falls outside both bands, and a
    // pixel just inside the radius on both axes falls within one.
    let inside = |px: i32, py: i32| rects.iter().any(|(x, y, w, h)| px >= *x && px < x + w && py >= *y && py < y + h);
    for (px, py) in [(20, 20), (1615, 20), (20, 890), (1615, 890)] {
        assert!(!inside(px, py), "corner ({px},{py}) must not be claimed opaque");
    }
    assert!(inside(32, 32), "the first pixel inside the radius is opaque");
    assert!(inside(800, 20), "the top edge between the corners is opaque");
    assert!(inside(20, 400), "the left edge between the corners is opaque");
}

/// A window narrower or shorter than two radii claims nothing, rather than
/// a band of negative width -- the same answer an unsized window gets.
#[test]
fn a_window_too_small_to_inset_claims_nothing() {
    assert!(corner_safe_rects(0, 0, 24, 400, 12).is_empty());
    assert!(corner_safe_rects(0, 0, 400, 24, 12).is_empty());
    assert_eq!(corner_safe_rects(0, 0, 400, 400, 0), vec![(0, 0, 400, 400)]);
}

/// While a dialog is up the whole window takes clicks: an `AdwDialog` is drawn
/// over the canvas.
#[test]
fn a_dialog_takes_the_whole_window_rather_than_a_hole() {
    let (surface, content, editor) = layout();
    let region = input_region(surface, content, Some(editor), true);
    let (cx, cy, cw, ch) = content;
    // The middle of the canvas, which is where a centred dialog's buttons
    // land, and which is emphatically not clickable without this.
    assert!(region.contains_point(cx + cw / 2, cy + ch / 2));
    assert!(region.contains_point(cx, cy));
    assert!(region.contains_point(1, 1), "the chrome stays ours too");
}

/// A closed dialog must give the canvas back, or GTK swallows every click and the
/// game stops responding to the mouse.
#[test]
fn closing_a_dialog_gives_the_canvas_back() {
    let (surface, content, editor) = layout();
    let region = input_region(surface, content, Some(editor), false);
    let (cx, cy, cw, ch) = content;
    assert!(!region.contains_point(cx + cw / 2, cy + ch / 2));
}

#[test]
fn a_toplevel_pointer_lock_keeps_the_raised_canvas_in_the_input_region() {
    assert!(!claims_whole_window(false, false, false));
    assert!(claims_whole_window(false, true, false));
    assert!(!claims_whole_window(false, true, true));
    assert!(claims_whole_window(true, false, true));
    assert!(claims_whole_window(true, true, true));
}

#[test]
fn the_canvas_is_not_ours_to_click() {
    let (surface, content, _) = layout();
    let r = input_region(surface, content, None, false);
    assert!(r.contains_point(10, 10), "the header bar still takes input");
    assert!(!r.contains_point(640, 400), "the canvas does not");
}

#[test]
fn the_editor_is_clickable_where_it_is_drawn() {
    // The editor draws at content-relative (332, 10), on screen (332, 57).
    // A hole at (332, 10) is in the header bar and misses the field.
    let (surface, content, editor) = layout();
    let (cx, cy, _, _) = content;
    let (ex, ey, ew, eh) = editor;
    let r = input_region(surface, content, Some(editor), false);

    for (dx, dy, what) in [(1, 1, "top left"), (ew / 2, eh / 2, "middle"), (ew - 2, eh - 2, "bottom right")] {
        assert!(
            r.contains_point(cx + ex + dx, cy + ey + dy),
            "the {what} of the editor must be clickable, at surface ({}, {})",
            cx + ex + dx,
            cy + ey + dy
        );
    }
    // The unoffset position is header bar, which already takes input, so
    // adding the editor there changes nothing while the field stays
    // subtracted.
    assert!(
        r.contains_point(ex + 2, ey + 2),
        "the unoffset position is header bar, which is why adding it there was a no-op"
    );
    assert!(!r.contains_point(cx + ex - 4, cy + ey + eh / 2), "just left of the editor is canvas");
    assert!(!r.contains_point(cx + ex + ew + 4, cy + ey + eh / 2), "just right of it is canvas");
}

#[test]
fn a_surface_smaller_than_its_content_still_covers_the_canvas() {
    // A configure can leave the surface briefly behind the allocation. A
    // region that stopped at the stale width would clip the subtraction and
    // leave part of the canvas taking input.
    let (_, content, _) = layout();
    let r = input_region((320, 200), content, None, false);
    assert!(!r.contains_point(1200, 700), "still excluded, not merely off the end");
    assert!(r.contains_point(10, 10));
}

#[test]
fn app_id_matches_the_desktop_entry() {
    // GTK owns the toplevel, so this constant is what reaches the wire;
    // ADR-009 is why the two must agree.
    let desktop = include_str!("../../../../packaging/io.github.luohoa97.Cordial.desktop");
    let declared =
        desktop.lines().find_map(|l| l.strip_prefix("StartupWMClass=")).expect("desktop entry declares StartupWMClass");
    assert_eq!(declared.trim(), APP_ID);
}

#[test]
fn the_webkit_id_is_a_valid_application_id_and_is_the_flatpaks() {
    // WebKit only trusts an id GLib calls valid, and inside the Flatpak the
    // portal only accepts a11y names prefixed by the app id in
    // `/.flatpak-info`. `Cordial` fails the first, which is the bug.
    assert!(!libadwaita::gio::Application::id_is_valid(APP_ID));
    assert!(libadwaita::gio::Application::id_is_valid(WEBKIT_APP_ID));
    let manifest = include_str!("../../../../packaging/io.github.luohoa97.Cordial.yml");
    assert!(manifest.contains(&format!("app-id: {WEBKIT_APP_ID}")));
}

#[test]
fn the_title_does_not_name_a_graphics_backend() {
    // A title naming the wrong backend is worse than none, so any suffix
    // has to be justified.
    let t = title();
    // Whichever face today wears -- the version has to follow the name
    // either way, and on two days a year the name is not "Cordial".
    let name = crate::branding::current().name();
    assert!(t.starts_with(&format!("{name} ")), "{t}");
    for backend in ["OpenGL", "GLES", "Vulkan"] {
        assert!(!t.contains(backend), "{t} names a graphics backend");
    }
}

#[test]
fn a_window_is_clamped_to_the_monitor_it_opens_on() {
    // A window must fit the monitor it lands on, not the union of them
    // (here 3440x1440 beside 1920x1200).
    let (w, h) = fit_within((5360, 1440), (1920, 1200));
    assert!(w <= 1920 && h <= 1200, "{w}x{h}");
    let (w, h) = fit_within((3440, 1440), (3440, 1440));
    assert!(w <= 3440 && h <= 1440, "{w}x{h}");
}

#[test]
fn a_window_that_already_fits_is_left_exactly_as_asked() {
    // The clamp must not become a resize of every window. 1280x720 plus a
    // header bar is the runtime's default and has to survive untouched, or
    // the engine renders at a resolution nobody asked for.
    assert_eq!(fit_within((1280, 767), (3440, 1440)), (1280, 767));
}

#[test]
fn a_monitor_smaller_than_the_allowance_still_yields_a_usable_size() {
    // Subtracting the panel allowance from a tiny monitor would otherwise
    // produce a zero or negative default size, which GTK reads as "no
    // default size" rather than as an error — a silently ignored clamp.
    let (w, h) = fit_within((1280, 767), (64, 48));
    assert!(w > 0 && h > 0, "{w}x{h}");
}

/// One pixel stays uncovered exactly when there is no header bar.
#[test]
fn the_host_surface_keeps_one_pixel_exactly_when_there_is_no_header_bar() {
    assert_eq!(visibility_anchor_height(true), 0);
    assert_eq!(visibility_anchor_height(false), 1);
}

/// Control for the switch the measurement uses: with it off the window goes
/// back to being fully covered, which is the behaviour under test.
#[test]
fn the_control_switch_removes_the_pixel_in_every_state() {
    // `set_var` is process-wide; every other test here leaves this one alone.
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_VISIBILITY_ANCHOR", "off") };
    let off = (anchor_height(true), anchor_height(false));
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_VISIBILITY_ANCHOR") };
    let on = (anchor_height(true), anchor_height(false));
    assert_eq!(off, (0, 0));
    assert_eq!(on, (0, 1));
}

#[test]
fn the_row_is_uncovered_only_while_gtk_needs_a_frame() {
    assert_eq!(rows_to_uncover(true, true, false, false), 0, "a quiet game covers the window");
    assert_eq!(rows_to_uncover(true, true, true, false), 1, "a text box or dialog");
    assert_eq!(rows_to_uncover(true, true, false, true), 1, "leaving fullscreen, a notice");
    assert_eq!(rows_to_uncover(true, false, true, true), 0, "a bar or notice is uncovered already");
    assert_eq!(rows_to_uncover(false, true, true, true), 0, "off, or the permanent row");
}

#[test]
fn the_permanent_row_stays_where_the_engine_cannot_be_shortened() {
    assert!(row_on_demand(None, true));
    assert!(!row_on_demand(None, false));
    assert!(!row_on_demand(Some("always"), true));
    assert!(!row_on_demand(Some("off"), true));
}

#[test]
fn gtk_inspector_is_disabled_unless_explicitly_requested() {
    assert!(should_disable_gtk_inspector(None));
    assert!(should_disable_gtk_inspector(Some("")));
    assert!(should_disable_gtk_inspector(Some("0")));
    assert!(should_disable_gtk_inspector(Some("false")));
    assert!(!should_disable_gtk_inspector(Some("1")));
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn enable_debugging_signal_is_suppressed_by_default() {
    adw::init().unwrap();
    let window = adw::Window::new();
    disable_gtk_inspector(&window);
    let before = gtk::Window::list_toplevels().len();
    let _ = window.emit_enable_debugging(true);
    assert_eq!(
        gtk::Window::list_toplevels().len(),
        before,
        "GTK Inspector or prompt dialog must not open on enable-debugging"
    );
}
