use cordial_window::host_window::{HostWindow, TextOverlay};
use libadwaita::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

/// The engine's caret moving under unchanged text is not the player typing.
#[test]
#[ignore = "requires a Wayland display"]
fn moving_the_caret_for_the_engine_reports_no_edit() {
    libadwaita::init().unwrap();
    let game = HostWindow::with_canvas("Cordial editor fixture", 640, 480);
    game.present();
    let edits = Rc::new(Cell::new(0));
    let seen = edits.clone();
    game.connect_editor_changed(move |_, _| seen.set(seen.get() + 1));

    let show = |caret_chars| {
        game.set_text_overlay(Some(TextOverlay {
            text: "one\ntwo",
            caret_chars,
            x: 10.0,
            y: 10.0,
            width: 200.0,
            height: 80.0,
            font_size: 14.0,
            text_color: 0,
            font_family: None,
            font_weight: 400,
            font_italic: false,
            password: false,
            multiline: true,
            text_wrapped: false,
            fallback: false,
            x_alignment: 0,
            y_alignment: 0,
        }))
    };
    show(7);
    show(2);
    assert_eq!(edits.get(), 0, "Cordial's own caret moves came back as the player's");

    // The handler is live: an edit made through the widget does arrive.
    game.editor_multiline_paste_at_caret("x");
    assert!(edits.get() > 0);
    game.window().close();
}
